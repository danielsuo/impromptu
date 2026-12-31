// Headless CDP regression tests for desktop omnibox/composer submit focus retention,
// mobile post-send virtual keyboard dismissal (task-488), and mobile touch-scroll
// keyboard dismissal across 1440x900, 1024x768, 443x862, and 375x812 (task-394).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const SHA = '2222222222222222';
const NONCE = 'omni-kb-nonce-01';
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SHOT_DIR = process.env['IMP_SHOTS_DIR']?.trim() || '';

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

async function saveShot(client: CdpClient | null, name: string): Promise<void> {
  if (!SHOT_DIR || !client) return;
  mkdirSync(SHOT_DIR, { recursive: true });
  const res = await client.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
  if (typeof res['data'] === 'string' && res['data']) {
    writeFileSync(join(SHOT_DIR, name), Buffer.from(res['data'], 'base64'));
  }
}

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

describe('Omnibox desktop focus retention & mobile post-send / scroll keyboard dismissal CDP (task-394, task-488)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : false }, () => {
  it('retains desktop focus/caret across sends, blurs on mobile send (incl. markdown, attachments, thread, RTL & lazy replay), dismisses smoothly on touch scroll, and preserves Escape/unfocused invariants', async () => {
    assert.ok(CHROME, 'headless Chromium required (IMP_REQUIRE_CDP=1)');

    const port = await allocPort();
    const origin = `http://127.0.0.1:${port}`;
    let blobSeq = 0;
    let holdUploads = false;
    const heldUploads: Array<() => void> = [];
    let holdOmniboxJs = true;
    const heldOmniboxJs: Array<() => void> = [];
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css' && f !== 'diff_view.css')
      .sort();

    const pluginModules: Record<string, string> = {
      comm: `export function registerWorkbenchPlugin(wb) {
        window.__sent = [];
        window.__ptrCount = 0;
        const appendRow = (text) => {
          const sc = document.getElementById('stream-scroll');
          if (!sc) return;
          const r = document.createElement('div');
          r.className = 'kb-row';
          r.textContent = text;
          sc.appendChild(r);
          sc.scrollTop = sc.scrollHeight;
        };
        window.__appendStreamRow = appendRow;
        wb.registerPlugin({
          plugin: 'comm',
          commands: [{
            id: 'comm.send', title: 'Send', description: 'Send message', category: 'Comm', door: 'two-way', capabilities: [],
            run: (args) => {
              window.__sent.push(args);
              appendRow('sent: ' + (args.body || '[att]'));
              return { ok: true };
            },
          }],
          composer: { commandId: 'comm.send', targetPageId: 'stream', detailParam: 'thread', supportsAttachments: true },
          widgets: {
            'comm.feed': (el) => {
              const sc = document.createElement('imp-scroll');
              sc.id = 'stream-scroll';
              sc.pin = 'bottom';
              sc.className = 'kb-scroller';
              sc.onRefresh = async () => { window.__ptrCount++; };
              for (let i = 0; i < 40; i++) {
                const r = document.createElement('div');
                r.className = 'kb-row';
                r.textContent = 'Stream item ' + i;
                sc.appendChild(r);
              }
              el.appendChild(sc);
            },
            'comm.thread': (el) => {
              const d = document.createElement('div');
              d.id = 'stream-thread';
              d.textContent = 'Thread detail';
              el.appendChild(d);
            },
          },
        });
      }`,
      work: `export function registerWorkbenchPlugin(wb) {
        wb.registerPlugin({
          plugin: 'work',
          pageHooks: [{ id: 'board', getContextPrefill: (p) => p.tab === 'prefill' ? '@helper ' : '' }],
          widgets: {
            'work.list': (el) => {
              const sc = document.createElement('imp-scroll');
              sc.id = 'board-scroll';
              sc.className = 'kb-scroller';
              for (let i = 0; i < 40; i++) {
                const r = document.createElement('div');
                r.className = 'kb-row';
                r.textContent = 'Board item ' + i;
                sc.appendChild(r);
              }
              el.appendChild(sc);
            },
          },
        });
      }`,
    };

    const manifest = {
      ok: true,
      ui_version: 'omni-kb-v1',
      asset_manifest_hash: SHA,
      user_name: 'alice',
      disabled: [],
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
        {
          name: 'comm', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/comm/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'stream', plugin: 'comm', title: 'Stream', description: 'Stream page',
            icon: 'message-circle', ariaLabel: 'Stream', nav: 'primary', navOrder: 10, defaultPriority: 10,
            mode: 'module', layout: 'split', widget: 'comm.feed', detailWidget: 'comm.thread',
            detailParam: 'thread', params: ['thread', 'q'], filterParams: ['q'], unwindParams: ['thread'],
            slash: 'stream', omnibox: true, focus: true,
          }],
        },
        {
          name: 'work', sha16: SHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/work/${SHA}/ui/dist/index.js`,
          omnibox: { enabled: true },
          pages: [{
            id: 'board', plugin: 'work', title: 'Board', description: 'Board page',
            icon: 'check-square', ariaLabel: 'Board', nav: 'primary', navOrder: 20, defaultPriority: 20,
            mode: 'module', layout: 'pane', widget: 'work.list',
            params: ['tab', 'q'], filterParams: ['tab', 'q'], slash: 'board', omnibox: true, focus: true,
          }],
        },
      ],
    };

    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };

    const html = `<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="imp-ui-build-id" content="omni-kb-v1">
<meta name="imp-asset-manifest" content="${SHA}">
<meta name="imp-instance-id" content="omni-kb-inst">
<meta name="imp-user-name" content="alice">
<link rel="stylesheet" href="/ui/dist/theme.css">
<link rel="stylesheet" href="/ui/dist/boot.css">
${compCss.map((c) => `<link rel="stylesheet" href="/ui/components/${c}">`).join('\n')}
${['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'].map((c) => `<link rel="stylesheet" href="/packages/workbench/ui/${c}.css">`).join('\n')}
<style nonce="${NONCE}">
  .kb-scroller { display: block; inline-size: 100%; block-size: 100%; min-block-size: 0; }
  .kb-row { block-size: 56px; padding-inline: 16px; display: flex; align-items: center; }
  .kb-test-overlay { position: fixed; inset-block-start: 80px; inset-inline: 40px; block-size: 140px; overflow-y: auto; z-index: 999; background: var(--imp-surface-overlay); }
  .kb-test-tall { block-size: 400px; }
</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify(importMap)}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(manifest)}</script>
<script nonce="${NONCE}">
window.__cls = 0;
new PerformanceObserver((l) => {
  for (const e of l.getEntries()) if (!e.hadRecentInput) window.__cls += e.value;
}).observe({ type: 'layout-shift', buffered: true });
</script>
</head><body><div id="imp-root"></div>
<script type="module" nonce="${NONCE}" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body></html>`;

    const sseClients = new Set<ServerResponse>();
    const httpSrv: Server = createHttpServer((req, res) => {
      const u = new URL(req.url ?? '/', origin);
      const p = u.pathname;
      if (p === '/') {
        res.writeHead(200, {
          'content-type': MIME['.html']!,
          'cache-control': 'no-store',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' blob: data:; connect-src 'self'`,
        });
        res.end(html);
        return;
      }
      if (p.startsWith('/api/')) {
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-kb', seq: 1, schema_version: 1, ui_version: 'omni-kb-v1' })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (p === '/api/blobs' && req.method === 'POST') {
          const chunks: Buffer[] = [];
          req.on('data', (c: Buffer) => chunks.push(c));
          req.on('end', () => {
            const name = u.searchParams.get('filename') || 'file.txt';
            const size = Buffer.concat(chunks).byteLength;
            const id = `blob-kb-${++blobSeq}`;
            const finish = () => {
              res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
              res.end(JSON.stringify({ id, filename: name, mime_type: 'text/plain', size_bytes: size }));
            };
            if (holdUploads) heldUploads.push(finish);
            else finish();
          });
          return;
        }
        res.setHeader('content-type', MIME['.json']!);
        res.setHeader('cache-control', 'no-store');
        if (p === '/api/mvp/plugins') res.end(JSON.stringify(manifest));
        else if (p === '/api/settings') res.end(JSON.stringify({ file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 }, sections: [], pendingRestartKeys: [], allowRestart: false, unmodeledSections: [] }));
        else if (p === '/api/hello') res.end(JSON.stringify({ ok: true, capabilities: [], auth_required: true, principal: 'alice', instance_id: 'omni-kb-inst' }));
        else if (p === '/api/version') res.end(JSON.stringify({ ui_version: 'omni-kb-v1', asset_manifest_hash: SHA, build_id: 'omni-kb-v1', schema_version: 1, min_client_schema_version: 1 }));
        else res.end(JSON.stringify({ ok: true, seq: 1, results: [], nodes: [], edges: [], items: [], messages: [], channels: [], stores: [], has_more: false }));
        return;
      }
      const coreM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components)/(.+)$`).exec(p);
      if (coreM) {
        let sub = coreM[2]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const slash = sub.lastIndexOf('/');
        const fp = slash >= 0
          ? resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, sub.slice(0, slash), 'dist', sub.slice(slash + 1))
          : resolve(REPO_ROOT, 'clients', 'web', coreM[1]!, 'dist', sub);
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); return; }
      }
      const wbM = /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
      if (wbM) {
        let sub = wbM[1]!;
        if (!sub.endsWith('.js')) sub += '.js';
        const fp = resolve(WB_UI, 'dist', sub);
        if (existsSync(fp)) {
          const sendJs = () => { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(readFileSync(fp)); };
          if (sub === 'omnibox.js' && holdOmniboxJs) heldOmniboxJs.push(sendJs);
          else sendJs();
          return;
        }
      }
      const plugM = /^\/plugin-assets\/([a-z0-9_]+)\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.exec(p);
      if (plugM && plugM[1]! in pluginModules) {
        res.writeHead(200, { 'content-type': MIME['.js']! });
        res.end(pluginModules[plugM[1]!]!);
        return;
      }
      if (p.startsWith('/ui/') || p.startsWith('/packages/workbench/ui/')) {
        const fp = resolve(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
        if (existsSync(fp)) { res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' }); res.end(readFileSync(fp)); return; }
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((res) => httpSrv.listen(port, '127.0.0.1', res));

    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-omni-kb-cdp-'));
    const chr: ChildProcess = spawn(
      CHROME,
      [
        '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
        '--no-first-run', '--no-default-browser-check', '--no-proxy-server',
        '--disable-background-networking', '--disable-extensions', '--disable-sync',
        '--disable-dbus', '--password-store=basic',
        '--remote-debugging-port=0', `--user-data-dir=${userDir}`, 'about:blank',
      ],
      {
        stdio: ['ignore', 'ignore', 'pipe'],
        env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: userDir },
      },
    );
    let chromeStderr = '';
    const appendStderr = (chunk: Buffer): void => {
      chromeStderr = (chromeStderr + chunk.toString('utf8')).slice(-4096);
    };
    chr.stderr?.on('data', appendStderr);
    const chromeDiag = (): string =>
      `exit=${String(chr.exitCode)} signal=${String(chr.signalCode)} stderr=${chromeStderr.trim()}`;
    let cdp: CdpClient | null = null;
    let cleanupErr: unknown = null;
    const errors: string[] = [];
    const cspErrors: string[] = [];

    try {
      const browserWs = await new Promise<string>((res, rej) => {
        let settled = false;
        const finish = (fn: () => void): void => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          chr.stderr?.off('data', onData);
          chr.off('exit', onExit);
          chr.off('error', onError);
          fn();
        };
        const check = (): void => {
          const m = /DevTools listening on (ws:\/\/[^\s]+)\s/.exec(chromeStderr);
          if (m?.[1]) finish(() => res(m[1]!));
        };
        const onData = (): void => check();
        const onExit = (): void => finish(() => rej(new Error(`chrome exited before debugger ready: ${chromeDiag()}`)));
        const onError = (err: Error): void => finish(() => rej(new Error(`chrome spawn failed: ${err.message} (${chromeDiag()})`)));
        const timer = setTimeout(() => finish(() => rej(new Error(`timed out waiting for chrome debugger: ${chromeDiag()}`))), 30_000);
        chr.stderr?.on('data', onData);
        chr.once('exit', onExit);
        chr.once('error', onError);
        check();
      });
      const cPort = new URL(browserWs).port;
      let wsUrl = '';
      await waitUntil(async () => {
        if (chr.exitCode !== null || chr.signalCode !== null) {
          throw new Error(`chrome exited before page target ready: ${chromeDiag()}`);
        }
        try {
          const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
          wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
          return Boolean(wsUrl);
        } catch { return false; }
      }, 'chrome debugger', 30_000, chromeDiag);
      cdp = await openCdp(wsUrl);
      const c = cdp;
      await c.send('Page.enable');
      await c.send('Runtime.enable');
      c.on('Runtime.exceptionThrown', (p) => errors.push(JSON.stringify(p['exceptionDetails'])));
      c.on('Runtime.consoleAPICalled', (p) => {
        if (p['type'] !== 'error') return;
        const txt = ((p['args'] as Array<{ value?: unknown }>) ?? []).map((a) => String(a.value ?? '')).join(' ');
        if (/Content Security Policy|CSP/i.test(txt)) cspErrors.push(txt);
      });

      const raf2 = () => evalJs<void>(c, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      const setVp = async (width: number, height: number, mobile: boolean) => {
        await c.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
        await c.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        await raf2();
      };
      const centerOf = (sel: string) => evalJs<{ x: number; y: number; w: number; h: number; left: number; top: number; right: number; bottom: number }>(c, `(() => {
        const el = document.querySelector(${JSON.stringify(sel)});
        if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
        const r = el.getBoundingClientRect();
        return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), w: r.width, h: r.height, left: r.left, top: r.top, right: r.right, bottom: r.bottom };
      })()`);
      const mouseClickAt = async (x: number, y: number, button: 'left' | 'right' = 'left') => {
        await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button, clickCount: 1 });
        await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button, clickCount: 1 });
      };
      const mouseClick = async (sel: string) => {
        const pt = await centerOf(sel);
        await mouseClickAt(pt.x, pt.y);
      };
      const touchTapAt = async (x: number, y: number) => {
        await c.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id: 1 }] });
        await c.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      };
      const touchTap = async (sel: string) => {
        const pt = await centerOf(sel);
        await touchTapAt(pt.x, pt.y);
      };
      const touchDrag = async (x0: number, y0: number, x1: number, y1: number, steps = 6) => {
        await c.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: x0, y: y0, id: 1 }] });
        for (let i = 1; i <= steps; i++) {
          const x = Math.round(x0 + ((x1 - x0) * i) / steps);
          const y = Math.round(y0 + ((y1 - y0) * i) / steps);
          await c.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y, id: 1 }] });
          await sleep(12);
        }
        await c.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      };
      const pressKey = async (key: string, code: string, vk: number, modifiers = 0) => {
        await c.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, modifiers });
        await c.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers });
      };
      const readFocus = () => evalJs<{ focused: boolean; caretInside: boolean; collapsed: boolean; s: number; e: number; val: string; blurs: number; draft: string }>(c, `(() => {
        const wb = window.__impWorkbench;
        const inp = wb.omnibox.element.inputElement;
        const sel = window.getSelection();
        return {
          focused: document.activeElement === inp,
          caretInside: Boolean(sel && sel.rangeCount > 0 && inp.contains(sel.anchorNode)),
          collapsed: Boolean(sel && sel.isCollapsed),
          s: inp.selectionStart ?? -1,
          e: inp.selectionEnd ?? -1,
          val: inp.value,
          blurs: window.__omniBlurs,
          draft: wb.drafts.get(wb.omnibox.getActiveDraftKey()).text,
        };
      })()`);
      const pasteFile = (name: string) => evalJs<void>(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        const dt = new DataTransfer();
        dt.items.add(new File(['hello'], ${JSON.stringify(name)}, { type: 'text/plain' }));
        inp.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: dt }));
      })()`);

      // === 1. Desktop 1440x900 ===
      await setVp(1440, 900, false);
      await c.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(c, `Boolean(window.__impWorkbench && document.getElementById('stream-scroll') && document.querySelector('#workbench-omnibox [data-part="send"]'))`), 'workbench mounted');
      await raf2();

      await evalJs(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        window.__omniBlurs = 0;
        inp.addEventListener('blur', () => { window.__omniBlurs++; });
        inp.focus();
      })()`);

      // Submit queued in lazy omnibox_bar stub before omnibox.js upgrades replays cleanly with 0 blurs.
      await c.send('Input.insertText', { text: 'lazy-first' });
      await pressKey('Enter', 'Enter', 13);
      await waitUntil(() => heldOmniboxJs.length >= 1, 'omnibox.js lazy fetch queued');
      assert.equal(await evalJs<number>(c, `window.__sent.length`), 0, 'submit waits for lazy omnibox upgrade');
      holdOmniboxJs = false;
      while (heldOmniboxJs.length) heldOmniboxJs.shift()!();
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 1 && window.__impWorkbench.omnibox.element.inputElement.value === ''`), 'lazy pendingSubmit replayed');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'lazy omnibox_bar pendingSubmit replay keeps focus & caret with 0 blur frames');
      await evalJs(c, `window.__sent.length = 0;`);

      // Disabled send on desktop 1440x900: empty, whitespace (preserving caret/selection), loading/busy,
      // explicit disabled, fine-pointer pointer-events:auto, secondary click, unfocused no-steal, and modal overlay.
      await evalJs(c, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        om.inputElement.value = '';
        om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        window.__sent.length = 0;
        window.__omniBlurs = 0;
        om.inputElement.focus();
      })()`);
      await raf2();
      const sendBox = await centerOf('#workbench-omnibox [data-part="send"]');
      const sendMeta = await evalJs<{ disabled: boolean; cursor: string; hitCursor: string; tabIndex: number }>(c, `(() => {
        const s = document.querySelector('#workbench-omnibox [data-part="send"]');
        const hit = document.elementFromPoint(${sendBox.x}, ${sendBox.y});
        return {
          disabled: s.disabled,
          cursor: getComputedStyle(s).cursor,
          hitCursor: hit ? getComputedStyle(hit).cursor : '',
          tabIndex: s.tabIndex,
        };
      })()`);
      assert.equal(sendMeta.disabled, true, 'empty omnibox send is natively disabled');
      assert.equal(sendMeta.cursor, 'not-allowed', 'disabled omnibox send preserves cursor: not-allowed');
      assert.equal(sendMeta.hitCursor, 'not-allowed', 'fine-pointer hit target over disabled omnibox send shows cursor: not-allowed');

      // Empty click (center + outer corner) keeps focus with 0 blurs and 0 submits.
      await mouseClickAt(sendBox.x, sendBox.y);
      await mouseClickAt(Math.ceil(sendBox.left + 1), Math.ceil(sendBox.top + 1));
      await raf2();
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'desktop click on empty disabled send keeps focus with 0 blurs');
      assert.equal(await evalJs<number>(c, `window.__sent.length`), 0);

      // Whitespace-only input: preserves non-empty whitespace and selection range across disabled send click.
      await evalJs(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        inp.value = '   ';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.setSelectionRange(1, 2);
      })()`);
      await raf2();
      assert.equal(await evalJs<boolean>(c, `document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), true, 'whitespace-only send stays disabled');
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await raf2();
      const wsDesk = await readFocus();
      assert.equal(wsDesk.focused, true, 'desktop whitespace disabled send keeps focus');
      assert.equal(wsDesk.blurs, 0, 'desktop whitespace disabled send causes 0 blurs');
      assert.equal(wsDesk.val, '   ', 'desktop whitespace draft preserved');
      assert.equal(wsDesk.s, 1, 'desktop whitespace selectionStart preserved');
      assert.equal(wsDesk.e, 2, 'desktop whitespace selectionEnd preserved');

      // Loading/aria-busy="true" (with text) and pointer-events:auto fine-pointer override keep focus with 0 blurs.
      await evalJs(c, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        const s = om.querySelector('[data-part="send"]');
        om.inputElement.value = 'busy text';
        om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        om.loading = true;
        s.style.pointerEvents = 'auto';
      })()`);
      await raf2();
      assert.equal(await evalJs<boolean>(c, `document.querySelector('#workbench-omnibox [data-part="send"]').disabled && document.querySelector('#workbench-omnibox [data-part="send"]').getAttribute('aria-busy') === 'true'`), true);
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await raf2();
      assert.equal((await readFocus()).blurs, 0, 'desktop loading/busy + pointer-events:auto disabled send causes 0 blurs');
      assert.equal(await evalJs<number>(c, `window.__sent.length`), 0, 'loading disabled send submits 0 messages');

      // Secondary (right) click on disabled send is ignored (not preventDefault'd by focus guard) and never submits.
      const rcPrevented = await evalJs<boolean>(c, `(() => {
        const s = document.querySelector('#workbench-omnibox [data-part="send"]');
        const ev = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 2 });
        s.dispatchEvent(ev);
        return ev.defaultPrevented;
      })()`);
      assert.equal(rcPrevented, false, 'secondary button mousedown on disabled send is not prevented');
      assert.equal(await evalJs<number>(c, `window.__sent.length`), 0);

      // Unfocused disabled send click never steals focus into omnibox input.
      await evalJs(c, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        const s = om.querySelector('[data-part="send"]');
        s.style.pointerEvents = '';
        om.loading = false;
        om.inputElement.value = '';
        om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        const other = document.createElement('button');
        other.id = 'kb-other-btn';
        other.textContent = 'Other';
        document.getElementById('shell').appendChild(other);
        other.focus();
        window.__deskDisFocuses = 0;
        window.__onDeskDisF = () => { window.__deskDisFocuses++; };
        om.inputElement.addEventListener('focus', window.__onDeskDisF);
      })()`);
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await raf2();
      assert.deepEqual(
        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.removeEventListener('focus', window.__onDeskDisF);
          document.getElementById('kb-other-btn')?.remove();
          return { focused: document.activeElement === inp, focuses: window.__deskDisFocuses };
        })()`),
        { focused: false, focuses: 0 },
        'unfocused disabled send click never steals focus into omnibox',
      );

      // Modal overlay omnibox with disabled send keeps focus on disabled click (0 blurs, 0 submits).
      await evalJs(c, `(() => {
        const m = document.createElement('imp-omnibox');
        m.id = 'kb-modal-omni';
        m.mode = 'modal';
        window.__modalBlurs = 0;
        window.__modalSubmits = 0;
        m.addEventListener('imp-action', (e) => { if (e.detail?.id === 'submit') window.__modalSubmits++; });
        document.getElementById('shell').appendChild(m);
        m.openAndFocus();
        m.inputElement.addEventListener('blur', () => { window.__modalBlurs++; });
      })()`);
      await raf2();
      await mouseClick('#kb-modal-omni [data-part="send"]');
      await raf2();
      assert.deepEqual(
        await evalJs(c, `(() => {
          const m = document.getElementById('kb-modal-omni');
          const res = { focused: document.activeElement === m.inputElement, blurs: window.__modalBlurs, submits: window.__modalSubmits };
          m.closeModal(false);
          m.remove();
          return res;
        })()`),
        { focused: true, blurs: 0, submits: 0 },
        'modal overlay omnibox disabled send click keeps focus with 0 blurs and 0 submits',
      );
      await evalJs(c, `window.__impWorkbench.omnibox.element.inputElement.focus(); window.__omniBlurs = 0;`);

      // Consecutive rapid sends: Enter, Ctrl+Enter, Meta+Enter, and real mouse click on Send.
      await c.send('Input.insertText', { text: 'one' });
      await pressKey('Enter', 'Enter', 13);
      await c.send('Input.insertText', { text: 'two' });
      await pressKey('Enter', 'Enter', 13, 2); // Ctrl
      await c.send('Input.insertText', { text: 'three' });
      await pressKey('Enter', 'Enter', 13, 4); // Meta
      await c.send('Input.insertText', { text: 'four' });
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await raf2();

      const deskBodies = await evalJs<string[]>(c, `window.__sent.map((m) => m.body)`);
      assert.deepEqual(deskBodies, ['one', 'two', 'three', 'four'], 'rapid consecutive sends preserve text & order');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'desktop consecutive sends keep focus & caret with 0 blur frames');

      // Simulated incoming SSE append + desktop wheel scroll keep focus.
      await evalJs(c, `window.__appendStreamRow('sse-1'); window.__appendStreamRow('sse-2');`);
      const feedPt = await centerOf('#stream-scroll');
      await c.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: feedPt.x, y: feedPt.y, deltaX: 0, deltaY: -240 });
      await c.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: feedPt.x, y: feedPt.y, deltaX: 0, deltaY: 240 });
      await raf2();
      assert.equal((await readFocus()).blurs, 0, 'SSE auto-scroll & desktop wheel scroll preserve focus');

      // Attachment-only send via Enter and via Send mouse click keeps focus (0 blurs).
      await pasteFile('a1.txt');
      await waitUntil(() => evalJs<boolean>(c, `document.querySelectorAll('[data-part="attachment-chip"]').length === 1 && !document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), 'a1 ready');
      await pressKey('Enter', 'Enter', 13);
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 5`), 'a1 sent');
      await pasteFile('a2.txt');
      await waitUntil(() => evalJs<boolean>(c, `document.querySelectorAll('[data-part="attachment-chip"]').length === 1 && !document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), 'a2 ready');
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 6`), 'a2 sent');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'attachment-only sends keep focus & caret with 0 blur frames');

      // Flushed pending send while focused keeps focus & caret; while blurred does NOT steal focus.
      holdUploads = true;
      await c.send('Input.insertText', { text: 'pending focused' });
      await pasteFile('p1.txt');
      await waitUntil(() => heldUploads.length === 1, 'p1 held');
      await mouseClick('#workbench-omnibox [data-part="send"]');
      await waitUntil(() => evalJs<boolean>(c, `!document.querySelector('[data-part="send-pending"]').hidden`), 'p1 pending banner');
      heldUploads.shift()!();
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 7 && window.__impWorkbench.omnibox.getDraftValue() === ''`), 'p1 flushed');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'flushed pending send keeps focus & caret when focused');

      await c.send('Input.insertText', { text: 'pending blurred' });
      await pasteFile('p2.txt');
      await waitUntil(() => heldUploads.length === 1, 'p2 held');
      await pressKey('Enter', 'Enter', 13);
      await waitUntil(() => evalJs<boolean>(c, `!document.querySelector('[data-part="send-pending"]').hidden`), 'p2 pending banner');
      await evalJs(c, `window.__impWorkbench.omnibox.element.inputElement.blur();`);
      holdUploads = false;
      heldUploads.shift()!();
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 8 && window.__impWorkbench.omnibox.getDraftValue() === ''`), 'p2 flushed');
      assert.equal((await readFocus()).focused, false, 'flushed pending send stays unfocused when user blurred');

      // Programmatic omnibox.submit while unfocused stays unfocused.
      const progDesk = await evalJs<{ ok: boolean; focused: boolean }>(c, `(async () => {
        const { defaultDispatcher } = await import('@imp/core/dispatch.js');
        const om = window.__impWorkbench.omnibox.element;
        om.inputElement.blur();
        const r = await defaultDispatcher.dispatch('omnibox.submit', { value: 'prog-desk' }, {
          target: om, source: 'webmcp', manifest: { capabilities: ['ui.select'] },
        });
        return { ok: r.ok, focused: document.activeElement === om.inputElement };
      })()`);
      assert.deepEqual(progDesk, { ok: true, focused: false }, 'programmatic unfocused submit never steals focus');

      // Contextual desiredPrefill(): restores '@helper ' with caret at end & empty draft; does not clobber sync rapid typing.
      await evalJs(c, `window.__impWorkbench.setParams({ view: 'board', tab: 'prefill' });`);
      await waitUntil(() => evalJs<boolean>(c, `window.__impWorkbench.omnibox.element.inputElement.value === '@helper '`), 'prefill applied');
      await evalJs(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        window.__omniBlurs = 0;
        inp.focus();
        inp.setSelectionRange(inp.value.length, inp.value.length);
      })()`);
      await c.send('Input.insertText', { text: 'ping' });
      await pressKey('Enter', 'Enter', 13);
      await raf2();
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 8, e: 8, val: '@helper ', blurs: 0, draft: '',
      }, 'post-send prefill keeps focus, caret at end, and empty draft');
      await c.send('Input.insertText', { text: 'pong' });
      assert.equal((await readFocus()).val, '@helper pong');
      const rapidVal = await evalJs<string>(c, `(async () => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        inp.value = 'fast';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await Promise.resolve();
        await Promise.resolve();
        return inp.value;
      })()`);
      assert.equal(rapidVal, 'fast', 'post-send prefill microtask must not clobber synchronous rapid input');
      await evalJs(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        window.__impWorkbench.setParams({ view: 'stream', thread: 't-1' });
      })()`);
      await waitUntil(() => evalJs<boolean>(c, `Boolean(document.getElementById('stream-thread'))`), 'thread open');

      // Escape in open detail with empty focused omnibox unwinds detail first; at root Escape preserves & blurs a prose draft, and blurs an empty omnibox.
      await evalJs(c, `window.__impWorkbench.omnibox.element.openAndFocus();`);
      await pressKey('Escape', 'Escape', 27);
      await waitUntil(() => evalJs<boolean>(c, `!window.__impWorkbench.params.peek().thread`), 'empty Escape closes detail');
      await evalJs(c, `window.__impWorkbench.omnibox.element.openAndFocus();`);
      await c.send('Input.insertText', { text: 'draft' });
      await pressKey('Escape', 'Escape', 27);
      const afterEsc1 = await readFocus();
      assert.equal(afterEsc1.val, 'draft');
      assert.equal(afterEsc1.focused, false, 'Escape blurs non-empty docked omnibox without erasing prose draft');
      await evalJs(c, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        const inp = om.inputElement;
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        om.openAndFocus();
      })()`);
      await pressKey('Escape', 'Escape', 27);
      assert.equal((await readFocus()).focused, false, 'Escape blurs empty omnibox at root');

      // <imp-composer> alignment: disabled submit (empty, whitespace, loading, unfocused) + enabled Enter & click.
      await evalJs(c, `(async () => {
        await import('@imp/components/composer.js');
        const comp = document.createElement('imp-composer');
        comp.id = 'test-comp';
        comp.className = 'kb-test-overlay';
        window.__compSent = [];
        window.__compBlurs = 0;
        comp.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') window.__compSent.push(e.detail.value); });
        document.getElementById('shell').appendChild(comp);
        comp.inputElement.addEventListener('blur', () => { window.__compBlurs++; });
        comp.inputElement.focus();
      })()`);
      await raf2();
      const compSendBox = await centerOf('#test-comp [data-part="submit"]');
      assert.equal(await evalJs<string>(c, `getComputedStyle(document.querySelector('#test-comp [data-part="submit"]')).cursor`), 'not-allowed', 'disabled composer send has cursor: not-allowed');
      assert.equal(await evalJs<string>(c, `getComputedStyle(document.elementFromPoint(${compSendBox.x}, ${compSendBox.y})).cursor`), 'not-allowed', 'fine-pointer hit target over disabled composer send shows cursor: not-allowed');
      await mouseClick('#test-comp [data-part="submit"]');
      await evalJs(c, `(() => {
        const comp = document.getElementById('test-comp');
        comp.inputElement.value = '  ';
        comp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        comp.inputElement.setSelectionRange(1, 1);
      })()`);
      await mouseClick('#test-comp [data-part="submit"]');
      await evalJs(c, `(() => {
        const comp = document.getElementById('test-comp');
        comp.value = 'busy';
        comp.loading = true;
      })()`);
      await mouseClick('#test-comp [data-part="submit"]');
      await raf2();
      assert.deepEqual(
        await evalJs(c, `(() => {
          const comp = document.getElementById('test-comp');
          return { focused: document.activeElement === comp.inputElement, blurs: window.__compBlurs, sent: window.__compSent.length };
        })()`),
        { focused: true, blurs: 0, sent: 0 },
        'desktop <imp-composer> disabled send clicks keep focus with 0 blurs and 0 submits',
      );
      await evalJs(c, `(() => {
        const comp = document.getElementById('test-comp');
        comp.loading = false;
        comp.value = '';
        comp.inputElement.blur();
      })()`);
      await mouseClick('#test-comp [data-part="submit"]');
      assert.equal(await evalJs<boolean>(c, `document.activeElement === document.getElementById('test-comp').inputElement`), false, 'unfocused <imp-composer> disabled submit click does not steal focus');
      await evalJs(c, `(() => { const comp = document.getElementById('test-comp'); window.__compBlurs = 0; comp.inputElement.focus(); })()`);
      await c.send('Input.insertText', { text: 'c1' });
      await pressKey('Enter', 'Enter', 13);
      await c.send('Input.insertText', { text: 'c2' });
      await mouseClick('#test-comp [data-part="submit"]');
      const compDesk = await evalJs<{ sent: string[]; blurs: number; focused: boolean; unfFocused: boolean }>(c, `(() => {
        const comp = document.getElementById('test-comp');
        const focused = document.activeElement === comp.inputElement;
        const blurs = window.__compBlurs;
        comp.inputElement.blur();
        comp.value = 'c3';
        comp.submit();
        const unfFocused = document.activeElement === comp.inputElement;
        comp.remove();
        return { sent: window.__compSent, blurs, focused, unfFocused };
      })()`);
      assert.deepEqual(compDesk, { sent: ['c1', 'c2', 'c3'], blurs: 0, focused: true, unfFocused: false });
      assert.ok(await evalJs<boolean>(c, `document.documentElement.scrollWidth <= document.documentElement.clientWidth`), '1440x900 0px overflow');

      // === 2. Mobile 443x862 and 375x812 ===
      await evalJs(c, `(() => {
        const listeners = { resize: new Set(), scroll: new Set() };
        const vv = {
          width: window.innerWidth, height: window.innerHeight, offsetTop: 0, offsetLeft: 0, pageTop: 0, pageLeft: 0, scale: 1,
          addEventListener(t, fn, opts) {
            listeners[t]?.add(fn);
            opts?.signal?.addEventListener('abort', () => listeners[t]?.delete(fn), { once: true });
          },
          removeEventListener(t, fn) { listeners[t]?.delete(fn); },
        };
        Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => vv });
        window.__setVvKb = (kb) => {
          vv.width = window.innerWidth;
          vv.height = Math.max(100, window.innerHeight - kb);
          for (const fn of [...listeners.resize]) fn(new Event('resize'));
          for (const fn of [...listeners.scroll]) fn(new Event('scroll'));
        };
      })()`);

      for (const vp of [{ w: 443, h: 862 }, { w: 375, h: 812 }] as const) {
        const tag = `${vp.w}x${vp.h}`;
        await setVp(vp.w, vp.h, true);
        await evalJs(c, `(() => {
          document.documentElement.style.setProperty('--imp-inset-bottom', '34px');
          window.__setVvKb(0);
          document.getElementById('shell').measure();
          window.__impWorkbench.navigateView('stream');
        })()`);
        await raf2();
        assert.equal((await readFocus()).focused, false, `${tag}: no auto-focus on mobile`);

        // Tap omnibox -> open keyboard (300px).
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: tap focuses omnibox`);
        await evalJs(c, `(() => {
          window.__setVvKb(300);
          document.getElementById('shell').measure();
          window.__omniBlurs = 0;
          window.__sent.length = 0;
        })()`);
        await raf2();

        const kbOpenState = await evalJs<{ kbOpen: boolean; inset: string; navHidden: boolean; botBottom: number; overflow: number }>(c, `(() => {
          const sh = document.getElementById('shell');
          const bb = document.getElementById('pane-bottombar');
          const nav = document.querySelector('[data-widget="workbench.nav"]');
          return {
            kbOpen: window.__impWorkbench.keyboardOpen.peek(),
            inset: sh.style.getPropertyValue('--imp-inset-kb'),
            navHidden: nav?.dataset.kbHidden === 'true',
            botBottom: Math.round(bb.getBoundingClientRect().bottom),
            overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          };
        })()`);
        assert.deepEqual(kbOpenState, { kbOpen: true, inset: '300px', navHidden: true, botBottom: vp.h - 300, overflow: 0 }, `${tag}: keyboard open state`);

        // 2.0. Disabled send touch taps (empty, whitespace w/ caret, loading/busy, explicit disabled)
        // on center AND outer 44x44px hit-slop corners keep focus & keyboard open with 0 blurs & 0 submits.
        const mobSendBox = await centerOf('#workbench-omnibox [data-part="send"]');
        assert.ok(mobSendBox.w >= 44 && mobSendBox.h >= 44, `${tag}: coarse send hit target >= 44x44 (got ${mobSendBox.w}x${mobSendBox.h})`);
        assert.equal(
          await evalJs<string>(c, `getComputedStyle(document.querySelector('#workbench-omnibox [data-part="send"]')).pointerEvents`),
          'none',
          `${tag}: coarse disabled omnibox send passes touch through to parent guard`,
        );
        await touchTapAt(mobSendBox.x, mobSendBox.y);
        await touchTapAt(Math.ceil(mobSendBox.left + 2), Math.ceil(mobSendBox.top + 2));
        await touchTapAt(Math.floor(mobSendBox.right - 2), Math.floor(mobSendBox.bottom - 2));
        await raf2();
        assert.deepEqual(await readFocus(), {
          focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
        }, `${tag}: tapping empty disabled send (center + 44x44 corners) keeps focus & keyboard open`);
        assert.equal(await evalJs<number>(c, `window.__sent.length`), 0, `${tag}: disabled empty tap sends 0 messages`);

        // Whitespace-only draft preserves whitespace & caret.
        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.value = '  ';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.setSelectionRange(1, 1);
        })()`);
        await raf2();
        await touchTapAt(mobSendBox.x, mobSendBox.y);
        await touchTapAt(Math.ceil(mobSendBox.left + 2), Math.floor(mobSendBox.bottom - 2));
        await raf2();
        const mobWs = await readFocus();
        assert.equal(mobWs.focused, true, `${tag}: whitespace disabled send tap keeps focus`);
        assert.equal(mobWs.blurs, 0, `${tag}: whitespace disabled send tap causes 0 blurs`);
        assert.equal(mobWs.val, '  ', `${tag}: whitespace draft preserved`);
        assert.equal(mobWs.s, 1, `${tag}: whitespace caret preserved`);

        // Loading / aria-busy="true" & explicit disabled keep focus with 0 blurs and 0 submits.
        await evalJs(c, `(() => {
          const om = window.__impWorkbench.omnibox.element;
          om.inputElement.value = 'loading-draft';
          om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
          om.loading = true;
        })()`);
        await raf2();
        await touchTapAt(mobSendBox.x, mobSendBox.y);
        await raf2();
        assert.equal((await readFocus()).blurs, 0, `${tag}: loading disabled send tap causes 0 blurs`);
        assert.equal(await evalJs<number>(c, `window.__sent.length`), 0, `${tag}: loading disabled send sends 0 messages`);
        await evalJs(c, `(() => {
          const om = window.__impWorkbench.omnibox.element;
          om.loading = false;
          om.inputElement.value = '';
          om.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
          const actions = om.querySelector('[data-part="actions"]');
          const send = om.querySelector('[data-part="send"]');
          const sib = document.createElement('button');
          sib.id = 'kb-sib-mic';
          sib.type = 'button';
          sib.style.cssText = 'inline-size:44px;block-size:44px';
          window.__sibClicks = 0;
          sib.addEventListener('click', () => { window.__sibClicks++; });
          actions.insertBefore(sib, send);
        })()`);
        await raf2();
        await touchTap('#kb-sib-mic');
        await waitUntil(() => evalJs<boolean>(c, `window.__sibClicks === 1`), `${tag}: sibling mic tap works while send is disabled`);
        await evalJs(c, `(() => {
          document.getElementById('kb-sib-mic')?.remove();
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.blur();
          window.__omniFocuses = 0;
          window.__onDisF = () => { window.__omniFocuses++; };
          inp.addEventListener('focus', window.__onDisF);
        })()`);
        await touchTap('#workbench-omnibox [data-part="send"]');
        await raf2();
        assert.deepEqual(
          await evalJs(c, `(() => {
            const inp = window.__impWorkbench.omnibox.element.inputElement;
            inp.removeEventListener('focus', window.__onDisF);
            return { focused: document.activeElement === inp, focuses: window.__omniFocuses };
          })()`),
          { focused: false, focuses: 0 },
          `${tag}: tapping disabled send while unfocused never steals focus`,
        );
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: re-focus after disabled-send checks`);
        await evalJs(c, `(() => { window.__setVvKb(300); document.getElementById('shell').measure(); window.__omniBlurs = 0; })()`);
        await raf2();

        // 2a. Bare Enter inserts newline & keeps focus; autocomplete pick keeps focus; rejected submit keeps draft & focus.
        await c.send('Input.insertText', { text: '**bold** line1' });
        await pressKey('Enter', 'Enter', 13);
        await c.send('Input.insertText', { text: 'line2' });
        const afterNl = await readFocus();
        assert.equal(afterNl.val, '**bold** line1\nline2', `${tag}: bare Enter inserts newline in markdown editor`);
        assert.equal(afterNl.focused, true, `${tag}: bare Enter keeps focus`);
        assert.equal(afterNl.blurs, 0, `${tag}: bare Enter causes 0 blurs`);

        // Rejected/blocked submit (ok === false) preserves draft and focus with 0 blurs.
        await evalJs(c, `(() => {
          const om = window.__impWorkbench.omnibox.element;
          window.__blockOnce = (e) => { if (e.detail?.id === 'submit') { e.preventDefault(); e.stopImmediatePropagation(); } };
          om.addEventListener('imp-action', window.__blockOnce, { capture: true });
        })()`);
        await touchTap('#workbench-omnibox [data-part="send"]');
        await raf2();
        await evalJs(c, `window.__impWorkbench.omnibox.element.removeEventListener('imp-action', window.__blockOnce, { capture: true });`);
        const afterBlocked = await readFocus();
        assert.equal(await evalJs<number>(c, `window.__sent.length`), 0, `${tag}: blocked submit sends 0 messages`);
        assert.equal(afterBlocked.val, '**bold** line1\nline2', `${tag}: blocked submit preserves draft`);
        assert.equal(afterBlocked.focused, true, `${tag}: blocked submit preserves focus`);
        assert.equal(afterBlocked.blurs, 0, `${tag}: blocked submit causes 0 blurs`);

        // 2b. Real touch tap on Send with rich markdown submits, clears draft, blurs input once (never focusing Send),
        // restores #pane-bottombar (data-kb-hidden="false"), updates --imp-reserve-bottom, and keeps feed pinned cleanly.
        await touchTap('#workbench-omnibox [data-part="send"]');
        await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 1`), `${tag}: touch Send submitted`);
        const afterMobSend = await evalJs<{
          focused: boolean; activeIsSend: boolean; activeTag: string; val: string; blurs: number; draft: string;
        }>(c, `(() => {
          const wb = window.__impWorkbench;
          const om = wb.omnibox.element;
          const inp = om.inputElement;
          const send = om.querySelector('[data-part="send"]');
          const ae = document.activeElement;
          return {
            focused: ae === inp,
            activeIsSend: Boolean(send && ae && (ae === send || send.contains(ae))),
            activeTag: ae?.tagName ?? 'NONE',
            val: inp.value,
            blurs: window.__omniBlurs,
            draft: wb.drafts.get(wb.omnibox.getActiveDraftKey()).text,
          };
        })()`);
        assert.deepEqual(afterMobSend, {
          focused: false, activeIsSend: false, activeTag: 'BODY', val: '', blurs: 1, draft: '',
        }, `${tag}: mobile Send tap blurs markdown input cleanly without focusing Send button`);

        // Simulate OS keyboard dismissal following blur -> bottombar & feed settle cleanly above omnibox.
        const settledSend = await evalJs<{
          kbOpen: boolean; navHidden: boolean; reserveBottom: string;
          pinnedDist: number; clippedPx: number; overflow: number;
        }>(c, `(async () => {
          window.__setVvKb(0);
          document.getElementById('shell').measure();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sh = document.getElementById('shell');
          const bb = document.getElementById('pane-bottombar');
          const nav = document.querySelector('[data-widget="workbench.nav"]');
          const sc = document.getElementById('stream-scroll');
          const lastRow = sc.lastElementChild;
          const bbR = bb.getBoundingClientRect();
          const lastR = lastRow ? lastRow.getBoundingClientRect() : null;
          return {
            kbOpen: window.__impWorkbench.keyboardOpen.peek(),
            navHidden: nav?.dataset.kbHidden === 'true',
            reserveBottom: sh.style.getPropertyValue('--imp-reserve-bottom'),
            pinnedDist: Math.max(0, Math.round(sc.scrollHeight - sc.clientHeight - sc.scrollTop)),
            clippedPx: lastR ? Math.max(0, Math.round(lastR.bottom - bbR.top)) : 0,
            overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          };
        })()`);
        assert.equal(settledSend.kbOpen, false, `${tag}: mobile send dismiss clears keyboardOpen`);
        assert.equal(settledSend.navHidden, false, `${tag}: mobile send dismiss clears data-kb-hidden`);
        assert.ok(parseFloat(settledSend.reserveBottom) > 0, `${tag}: --imp-reserve-bottom updated (${settledSend.reserveBottom})`);
        assert.ok(settledSend.pinnedDist <= 2, `${tag}: feed stays pinned to newly sent message (dist=${settledSend.pinnedDist})`);
        assert.ok(settledSend.clippedPx <= 2, `${tag}: newly sent message not clipped behind bottombar (clipped=${settledSend.clippedPx})`);
        assert.equal(settledSend.overflow, 0, `${tag}: 0px horizontal overflow after mobile send dismiss`);

        // 2c. Immediate 1-tap re-focus right after mobile send raises focus on first tap (0 swallowed taps),
        // SSE append keeps focus, and Ctrl+Enter submit blurs cleanly.
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: 1-tap re-focus right after mobile send`);
        await evalJs(c, `(() => { window.__setVvKb(300); document.getElementById('shell').measure(); window.__omniBlurs = 0; window.__appendStreamRow('mobile-sse'); })()`);
        await raf2();
        assert.equal((await readFocus()).blurs, 0, `${tag}: SSE auto-scroll keeps focus on mobile`);
        await c.send('Input.insertText', { text: 'mod-send' });
        await pressKey('Enter', 'Enter', 13, 2); // Ctrl+Enter
        await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 2`), `${tag}: Ctrl+Enter submitted`);
        const afterModSend = await readFocus();
        assert.equal(afterModSend.focused, false, `${tag}: mobile Ctrl+Enter blurs input`);
        assert.equal(afterModSend.blurs, 1, `${tag}: mobile Ctrl+Enter blurs strictly once`);
        assert.equal(afterModSend.val, '', `${tag}: mobile Ctrl+Enter clears input`);

        // 2d. Mobile thread/detail reply blurs cleanly on Send tap.
        await evalJs(c, `window.__impWorkbench.setParams({ view: 'stream', thread: 't-mob-1' });`);
        await waitUntil(() => evalJs<boolean>(c, `Boolean(document.getElementById('stream-thread'))`), `${tag}: thread open`);
        await raf2();
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: 1-tap focus in thread`);
        await evalJs(c, `window.__omniBlurs = 0;`);
        await c.send('Input.insertText', { text: 'thread-reply' });
        await touchTap('#workbench-omnibox [data-part="send"]');
        await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 3`), `${tag}: mobile thread reply submitted`);
        const afterThreadSend = await evalJs<{ focused: boolean; blurs: number; replyTo: string; activeIsSend: boolean }>(c, `(() => {
          const om = window.__impWorkbench.omnibox.element;
          const send = om.querySelector('[data-part="send"]');
          return {
            focused: document.activeElement === om.inputElement,
            blurs: window.__omniBlurs,
            replyTo: window.__sent[window.__sent.length - 1]?.replyTo ?? '',
            activeIsSend: document.activeElement === send,
          };
        })()`);
        assert.deepEqual(afterThreadSend, { focused: false, blurs: 1, replyTo: 't-mob-1', activeIsSend: false }, `${tag}: mobile thread reply blurs cleanly`);
        await evalJs(c, `window.__impWorkbench.setParams({ view: 'stream', thread: '' });`);
        await raf2();

        // 2e. Mobile attachment-only send: drag inside attachment tray preserves focus (0 blurs), then Send tap blurs once.
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: 1-tap focus before attachment`);
        await evalJs(c, `window.__omniBlurs = 0;`);
        await pasteFile(`mob-${vp.w}.txt`);
        await waitUntil(() => evalJs<boolean>(c, `document.querySelectorAll('[data-part="attachment-chip"]').length === 1 && !document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), `${tag}: mob att ready`);
        const attPt = await centerOf('[data-part="attachments"]');
        await touchDrag(attPt.x, attPt.y, attPt.x, attPt.y + 40, 4);
        assert.equal((await readFocus()).blurs, 0, `${tag}: attachment tray drag keeps focus`);
        await touchTap('#workbench-omnibox [data-part="send"]');
        await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 4`), `${tag}: att-only touch Send submitted`);
        const afterAttSend = await readFocus();
        assert.equal(afterAttSend.focused, false, `${tag}: mobile attachment-only Send blurs input`);
        assert.equal(afterAttSend.blurs, 1, `${tag}: mobile attachment-only Send blurs strictly once`);
        assert.equal(afterAttSend.val, '', `${tag}: mobile attachment-only Send clears input`);

        // 2f. Unfocused mobile send (voice dictation parity): stays unfocused with 0 focus flash.
        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          window.__omniFocuses = 0;
          const onF = () => { window.__omniFocuses++; };
          window.__onOmniF = onF;
          inp.addEventListener('focus', onF);
          inp.value = 'dictated-mobile';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await raf2();
        await touchTap('#workbench-omnibox [data-part="send"]');
        await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 5`), `${tag}: unfocused mobile send submitted`);
        const afterDict = await evalJs<{ focused: boolean; focuses: number; activeIsSend: boolean; val: string }>(c, `(() => {
          const om = window.__impWorkbench.omnibox.element;
          om.inputElement.removeEventListener('focus', window.__onOmniF);
          return {
            focused: document.activeElement === om.inputElement,
            focuses: window.__omniFocuses,
            activeIsSend: document.activeElement === om.querySelector('[data-part="send"]'),
            val: om.inputElement.value,
          };
        })()`);
        assert.deepEqual(afterDict, { focused: false, focuses: 0, activeIsSend: false, val: '' }, `${tag}: unfocused mobile send stays unfocused with 0 focus flash`);

        // Re-focus input and open keyboard (300px) to verify non-dismissing gestures & scroll-to-dismiss.
        await touchTap('#workbench-omnibox [data-part="input"]');
        await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), `${tag}: re-focus before gesture checks`);
        await evalJs(c, `(() => { window.__setVvKb(300); document.getElementById('shell').measure(); window.__omniBlurs = 0; })()`);
        await raf2();

        // Non-dismissing gestures: sub-slop touchmove jitter (touchCancel avoids Chromium synthesizing a native tap click),
        // horizontal swipe, OS edges, multi-line omnibox scroll, popup scroll, dialog scroll.
        const scPt = await centerOf('#stream-scroll');
        await c.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: scPt.x, y: scPt.y, id: 1 }] });
        await c.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: scPt.x, y: scPt.y + 8, id: 1 }] });
        await sleep(12);
        await c.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: scPt.x, y: scPt.y + 14, id: 1 }] });
        await sleep(12);
        assert.equal((await readFocus()).blurs, 0, `${tag}: sub-slop touchmove jitter keeps focus`);
        await c.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
        assert.equal((await readFocus()).blurs, 0, `${tag}: cancelled jitter keeps focus`);
        await touchDrag(scPt.x - 40, scPt.y, scPt.x + 60, scPt.y + 6, 5);
        assert.equal((await readFocus()).blurs, 0, `${tag}: horizontal swipe keeps focus`);
        await touchDrag(12, scPt.y, 12, scPt.y + 80, 5);
        assert.equal((await readFocus()).blurs, 0, `${tag}: left OS edge swipe keeps focus`);
        await touchDrag(vp.w - 12, scPt.y, vp.w - 12, scPt.y + 80, 5);
        assert.equal((await readFocus()).blurs, 0, `${tag}: right OS edge swipe keeps focus`);

        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.value = Array.from({ length: 14 }, (_, i) => 'L' + i).join('\\n');
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await raf2();
        const inpPt = await centerOf('#workbench-omnibox [data-part="input"]');
        await touchDrag(inpPt.x, inpPt.y - 20, inpPt.x, inpPt.y + 50, 5);
        assert.equal((await readFocus()).blurs, 0, `${tag}: omnibox internal scroll keeps focus`);

        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.value = '/';
          inp.setSelectionRange(1, 1);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await waitUntil(() => evalJs<boolean>(c, `window.__impWorkbench.omnibox.element.popupOpen`), `${tag}: / popup open`);
        const popPt = await centerOf('#workbench-omnibox [data-part="popup"]');
        await touchDrag(popPt.x, popPt.y - 10, popPt.x, popPt.y + 40, 4);
        assert.equal((await readFocus()).blurs, 0, `${tag}: popup scroll keeps focus`);
        await evalJs(c, `(() => {
          const inp = window.__impWorkbench.omnibox.element.inputElement;
          inp.value = '';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          const dlg = document.createElement('div');
          dlg.id = 'kb-dlg';
          dlg.setAttribute('role', 'dialog');
          dlg.className = 'kb-test-overlay';
          const tall = document.createElement('div');
          tall.className = 'kb-test-tall';
          dlg.appendChild(tall);
          document.getElementById('shell').appendChild(dlg);
        })()`);
        await raf2();
        const dlgPt = await centerOf('#kb-dlg');
        await touchDrag(dlgPt.x, dlgPt.y - 20, dlgPt.x, dlgPt.y + 50, 4);
        await evalJs(c, `document.getElementById('kb-dlg').remove();`);
        assert.equal((await readFocus()).blurs, 0, `${tag}: dialog scroll keeps focus`);

        // Downward touch drag at max scroll blurs once & smoothly collapses --imp-inset-kb / keyboardOpen.
        await evalJs(c, `(() => {
          const sc = document.getElementById('stream-scroll');
          sc.scrollTop = sc.scrollHeight;
          window.__cls = 0;
          window.__omniBlurs = 0;
        })()`);
        await raf2();
        const dragPt = await centerOf('#stream-scroll');
        await touchDrag(dragPt.x, dragPt.y - 30, dragPt.x, dragPt.y + 70, 6);
        const afterDrag = await readFocus();
        assert.equal(afterDrag.focused, false, `${tag}: downward drag blurs omnibox`);
        assert.equal(afterDrag.blurs, 1, `${tag}: downward drag blurs strictly once`);

        // Step visualViewport down across 80->79 threshold immediately (within user-input window) & verify no snap-back.
        const collapse = await evalJs<{ steps: Array<{ kb: number; barBot: number; bbBot: number; overflow: number }>; maxUpJump: number; kbOpen: boolean; inset: string; botPad: number; navOk: boolean; cls: number }>(c, `(async () => {
          const sh = document.getElementById('shell');
          const bb = document.getElementById('pane-bottombar');
          const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
          const steps = [];
          for (const kb of [300, 220, 140, 80, 79, 60, 40, 20, 0]) {
            window.__setVvKb(kb);
            steps.push({
              kb,
              barBot: bar.getBoundingClientRect().bottom,
              bbBot: Math.round(bb.getBoundingClientRect().bottom),
              overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            });
          }
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          let maxUpJump = 0;
          for (let i = 1; i < steps.length; i++) {
            const up = steps[i - 1].barBot - steps[i].barBot;
            if (up > maxUpJump) maxUpJump = up;
          }
          const btns = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')];
          return {
            steps,
            maxUpJump,
            kbOpen: window.__impWorkbench.keyboardOpen.peek(),
            inset: sh.style.getPropertyValue('--imp-inset-kb'),
            botPad: parseFloat(getComputedStyle(bb).paddingBottom),
            navOk: btns.length > 0 && btns.every((b) => b.getBoundingClientRect().height >= 44 && !b.inert),
            cls: window.__cls,
          };
        })()`);
        assert.equal(collapse.kbOpen, false, `${tag}: keyboardOpen collapsed`);
        assert.equal(collapse.inset, '0px', `${tag}: --imp-inset-kb collapsed`);
        assert.equal(collapse.botPad, 34, `${tag}: safe-area chin restored`);
        assert.equal(collapse.navOk, true, `${tag}: nav row restored >=44px & non-inert`);
        assert.ok(collapse.maxUpJump <= 2.5, `${tag}: expected no upward snap-back across 80->79, got ${collapse.maxUpJump}px (${JSON.stringify(collapse.steps)})`);
        assert.ok(collapse.steps.every((s) => s.bbBot === vp.h - s.kb && s.overflow <= 0), `${tag}: bottombar tracks keyboard & 0px overflow: ${JSON.stringify(collapse.steps)}`);
        assert.ok(collapse.cls <= 0.01, `${tag}: CLS ${collapse.cls} > 0.01`);

        // Programmatic unfocused submit on mobile stays unfocused.
        const progMob = await evalJs<boolean>(c, `(async () => {
          const { defaultDispatcher } = await import('@imp/core/dispatch.js');
          const om = window.__impWorkbench.omnibox.element;
          await defaultDispatcher.dispatch('omnibox.submit', { value: 'prog-mob' }, {
            target: om, source: 'webmcp', manifest: { capabilities: ['ui.select'] },
          });
          return document.activeElement === om.inputElement;
        })()`);
        assert.equal(progMob, false, `${tag}: programmatic unfocused submit stays unfocused`);

        // PTR guard: downward pull at scrollTop=0 while focused dismisses keyboard with 0 PTR; next pull fires PTR.
        await evalJs(c, `(() => {
          window.__ptrCount = 0;
          window.__impWorkbench.omnibox.element.inputElement.focus();
          window.__setVvKb(300);
          document.getElementById('shell').measure();
        })()`);
        await raf2();
        await evalJs(c, `document.getElementById('stream-scroll').scrollTop = 0;`);
        await raf2();
        assert.equal(await evalJs<number>(c, `document.getElementById('stream-scroll').scrollTop`), 0, `${tag}: PTR guard starts at scrollTop=0`);
        const ptrPt = await centerOf('#stream-scroll');
        await touchDrag(ptrPt.x, ptrPt.y - 40, ptrPt.x, ptrPt.y + 100, 6);
        await raf2();
        assert.equal((await readFocus()).focused, false, `${tag}: PTR-position drag dismisses keyboard`);
        assert.equal(await evalJs<number>(c, `window.__ptrCount`), 0, `${tag}: keyboard-dismiss gesture must not trigger PTR`);
        await evalJs(c, `(() => { window.__setVvKb(0); document.getElementById('stream-scroll').scrollTop = 0; })()`);
        await raf2();
        const ptrPt2 = await centerOf('#stream-scroll');
        await touchDrag(ptrPt2.x, ptrPt2.y - 40, ptrPt2.x, ptrPt2.y + 100, 6);
        await raf2();
        assert.equal(await evalJs<number>(c, `window.__ptrCount`), 1, `${tag}: subsequent unfocused pull triggers PTR`);

        // Scrollable view (board, no prefill tab): upward touch drag (scrollTop increasing) dismisses keyboard once.
        await evalJs(c, `window.__impWorkbench.setParams({ view: 'board', tab: '' });`);
        await waitUntil(() => evalJs<boolean>(c, `Boolean(document.getElementById('board-scroll'))`), `${tag}: board mounted`);
        await evalJs(c, `(() => {
          document.getElementById('board-scroll').scrollTop = 0;
          window.__impWorkbench.omnibox.element.inputElement.focus();
          window.__setVvKb(300);
          document.getElementById('shell').measure();
          document.getElementById('board-scroll').scrollTop = 0;
          window.__omniBlurs = 0;
        })()`);
        await raf2();
        const bPt = await centerOf('#board-scroll');
        await touchDrag(bPt.x, bPt.y + 50, bPt.x, bPt.y - 70, 6);
        await raf2();
        const boardAfter = await evalJs<{ top: number; focused: boolean; blurs: number }>(c, `({
          top: document.getElementById('board-scroll').scrollTop,
          focused: document.activeElement === window.__impWorkbench.omnibox.element.inputElement,
          blurs: window.__omniBlurs,
        })`);
        assert.ok(boardAfter.top > 0, `${tag}: board scrolled down (scrollTop=${boardAfter.top})`);
        assert.equal(boardAfter.focused, false, `${tag}: downward scrollTop advance blurs omnibox`);
        assert.equal(boardAfter.blurs, 1, `${tag}: downward scrollTop advance blurs once`);

        // Escape on empty focused omnibox blurs on mobile.
        await evalJs(c, `window.__impWorkbench.omnibox.element.inputElement.focus();`);
        assert.equal((await readFocus()).val, '', `${tag}: omnibox empty before Escape`);
        await pressKey('Escape', 'Escape', 27);
        assert.equal((await readFocus()).focused, false, `${tag}: Escape blurs empty omnibox`);
        await evalJs(c, `window.__setVvKb(0);`);
      }

      // 375x812 sa=0 strict monotonicity + reduced-motion / [data-motion="none"] 0ms settle + <imp-composer> touch tap.
      const sa0Jump = await evalJs<number>(c, `(() => {
        document.documentElement.style.setProperty('--imp-inset-bottom', '0px');
        const bar = document.querySelector('#workbench-omnibox [data-part="bar"]');
        let prev = -Infinity, maxUp = 0;
        for (const kb of [300, 160, 80, 79, 60, 48, 24, 0]) {
          window.__setVvKb(kb);
          const cur = bar.getBoundingClientRect().bottom;
          if (prev !== -Infinity && prev - cur > maxUp) maxUp = prev - cur;
          prev = cur;
        }
        return maxUp;
      })()`);
      assert.ok(sa0Jump <= 0.5, `375x812 sa=0 expected monotonic collapse, got ${sa0Jump}px`);

      await c.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
      const checkMotion = (mode: string | null) => evalJs<{ durs: string[]; openBot: number; closeBot: number }>(c, `(() => {
        const r = document.documentElement;
        if (${JSON.stringify(mode)}) r.setAttribute('data-motion', ${JSON.stringify(mode)});
        else r.removeAttribute('data-motion');
        const sels = ['#shell', '#pane-bottombar', '#workbench-omnibox [data-part="bar"]', '#workbench-omnibox [data-part="send"]'];
        const durs = sels.map((s) => getComputedStyle(document.querySelector(s)).transitionDuration);
        const bb = document.getElementById('pane-bottombar');
        window.__setVvKb(260);
        const openBot = Math.round(bb.getBoundingClientRect().bottom);
        window.__setVvKb(0);
        const closeBot = Math.round(bb.getBoundingClientRect().bottom);
        return { durs, openBot, closeBot };
      })()`);
      assert.deepEqual(await checkMotion(null), { durs: ['0s', '0s', '0s', '0s'], openBot: 812 - 260, closeBot: 812 });
      await c.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
      assert.deepEqual(await checkMotion('none'), { durs: ['0s', '0s', '0s', '0s'], openBot: 812 - 260, closeBot: 812 });
      await evalJs(c, `document.documentElement.removeAttribute('data-motion');`);

      // RTL (dir="rtl") on mobile 375x812: Send tap blurs cleanly with 0px overflow and 1-tap re-focus works.
      await evalJs(c, `(() => {
        document.documentElement.setAttribute('dir', 'rtl');
        window.__impWorkbench.navigateView('stream');
        window.__sent.length = 0;
      })()`);
      await raf2();
      await touchTap('#workbench-omnibox [data-part="input"]');
      await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), 'rtl mobile tap focuses');
      await evalJs(c, `(() => { window.__setVvKb(280); document.getElementById('shell').measure(); window.__omniBlurs = 0; })()`);
      await raf2();
      await c.send('Input.insertText', { text: 'rtl-msg' });
      await touchTap('#workbench-omnibox [data-part="send"]');
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 1`), 'rtl mobile Send submitted');
      const rtlAfter = await evalJs<{ focused: boolean; blurs: number; activeIsSend: boolean; overflow: number }>(c, `(() => {
        window.__setVvKb(0);
        document.getElementById('shell').measure();
        const om = window.__impWorkbench.omnibox.element;
        return {
          focused: document.activeElement === om.inputElement,
          blurs: window.__omniBlurs,
          activeIsSend: document.activeElement === om.querySelector('[data-part="send"]'),
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.deepEqual(rtlAfter, { focused: false, blurs: 1, activeIsSend: false, overflow: 0 }, 'RTL mobile send blurs cleanly with 0px overflow');
      // Wait for the P1 rAF effects to restore the nav bar (data-kb-hidden="false") and let
      // ResizeObserver/compositor commit the shifted omnibox rect before sampling centerOf()
      // (otherwise centerOf() captures the pre-restore bottom position and taps a nav button).
      await waitUntil(
        () => evalJs<boolean>(c, `document.querySelector('[data-widget="workbench.nav"]')?.dataset.kbHidden === 'false'`),
        'rtl mobile nav restored after keyboard dismiss',
      );
      await raf2();
      assert.deepEqual(
        await evalJs<{ kbHidden: string; overflow: number }>(c, `({
          kbHidden: document.querySelector('[data-widget="workbench.nav"]')?.dataset.kbHidden ?? '',
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        })`),
        { kbHidden: 'false', overflow: 0 },
        'RTL mobile nav restores with 0px overflow after keyboard dismiss settles',
      );
      await touchTap('#workbench-omnibox [data-part="input"]');
      await waitUntil(
        () => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`),
        'rtl 1-tap re-focus after send',
        10_000,
        () => evalJs<string>(c, `(() => {
          const inp = document.querySelector('#workbench-omnibox [data-part="input"]');
          const r = inp?.getBoundingClientRect();
          const x = r ? Math.round(r.left + r.width / 2) : -1;
          const y = r ? Math.round(r.top + r.height / 2) : -1;
          const hit = r ? document.elementFromPoint(x, y) : null;
          const ae = document.activeElement;
          return JSON.stringify({ x, y, top: r?.top, bot: r?.bottom, ae: ae?.tagName, aePart: ae?.getAttribute('data-part'), hit: hit?.tagName, hitPart: hit?.getAttribute('data-part'), hitId: hit?.id });
        })()`),
      );
      await evalJs(c, `(() => { window.__impWorkbench.omnibox.element.inputElement.blur(); document.documentElement.removeAttribute('dir'); })()`);
      await raf2();

      // <imp-composer> on mobile 375x812: rejected submit keeps draft & focus; touch tap & Ctrl+Enter blur cleanly; 1-tap re-focus & content drag dismiss work.
      await evalJs(c, `(() => {
        const comp = document.createElement('imp-composer');
        comp.id = 'mob-comp';
        comp.className = 'kb-test-overlay';
        window.__mobCompBlurs = 0;
        window.__mobCompSent = 0;
        window.__mobCompBlock = true;
        comp.addEventListener('imp-action', (e) => {
          if (e.detail.id !== 'submit') return;
          if (window.__mobCompBlock) { e.preventDefault(); return; }
          window.__mobCompSent++;
        });
        document.getElementById('shell').appendChild(comp);
        comp.inputElement.addEventListener('blur', () => { window.__mobCompBlurs++; });
        comp.inputElement.focus();
      })()`);
      await raf2();
      // Disabled <imp-composer> submit taps (empty center + 44x44 corner, whitespace, loading) keep focus with 0 blurs.
      const mobCompBox = await centerOf('#mob-comp [data-part="submit"]');
      assert.ok(mobCompBox.w >= 44 && mobCompBox.h >= 44, `mobile <imp-composer> submit hit target >= 44x44 (got ${mobCompBox.w}x${mobCompBox.h})`);
      assert.equal(
        await evalJs<string>(c, `getComputedStyle(document.querySelector('#mob-comp [data-part="submit"]')).pointerEvents`),
        'none',
        'mobile coarse disabled <imp-composer> submit passes touch through to parent guard',
      );
      await touchTapAt(mobCompBox.x, mobCompBox.y);
      await touchTapAt(Math.ceil(mobCompBox.left + 2), Math.ceil(mobCompBox.top + 2));
      await evalJs(c, `(() => {
        const comp = document.getElementById('mob-comp');
        comp.inputElement.value = '  ';
        comp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        comp.inputElement.setSelectionRange(1, 1);
      })()`);
      await touchTapAt(mobCompBox.x, mobCompBox.y);
      await evalJs(c, `(() => { const comp = document.getElementById('mob-comp'); comp.loading = true; })()`);
      await touchTapAt(mobCompBox.x, mobCompBox.y);
      await raf2();
      assert.deepEqual(
        await evalJs(c, `(() => {
          const comp = document.getElementById('mob-comp');
          return { focused: document.activeElement === comp.inputElement, blurs: window.__mobCompBlurs, sent: window.__mobCompSent, val: comp.value };
        })()`),
        { focused: true, blurs: 0, sent: 0, val: '  ' },
        'mobile <imp-composer> disabled send taps keep focus & whitespace with 0 blurs and 0 submits',
      );
      await evalJs(c, `(() => { const comp = document.getElementById('mob-comp'); comp.loading = false; comp.value = ''; })()`);
      await c.send('Input.insertText', { text: 'tap reply' });
      await touchTap('#mob-comp [data-part="submit"]');
      await raf2();
      assert.deepEqual(
        await evalJs(c, `({ focused: document.activeElement === document.getElementById('mob-comp').inputElement, blurs: window.__mobCompBlurs, val: document.getElementById('mob-comp').value, sent: window.__mobCompSent })`),
        { focused: true, blurs: 0, val: 'tap reply', sent: 0 },
        'mobile <imp-composer> rejected submit preserves draft and focus',
      );
      await evalJs(c, `window.__mobCompBlock = false;`);
      await touchTap('#mob-comp [data-part="submit"]');
      await waitUntil(() => evalJs<boolean>(c, `window.__mobCompSent === 1`), 'mob composer sent');
      assert.deepEqual(
        await evalJs(c, `({ focused: document.activeElement === document.getElementById('mob-comp').inputElement, blurs: window.__mobCompBlurs, activeIsSend: document.activeElement === document.querySelector('#mob-comp [data-part="submit"]') })`),
        { focused: false, blurs: 1, activeIsSend: false },
        'mobile <imp-composer> Send tap blurs input once without focusing Send button',
      );
      await touchTap('#mob-comp [data-part="input"]');
      await waitUntil(() => evalJs<boolean>(c, `document.activeElement === document.getElementById('mob-comp').inputElement`), 'mob composer 1-tap re-focus');
      await evalJs(c, `window.__mobCompBlurs = 0;`);
      await c.send('Input.insertText', { text: 'ctrl reply' });
      await pressKey('Enter', 'Enter', 13, 2); // Ctrl+Enter
      await waitUntil(() => evalJs<boolean>(c, `window.__mobCompSent === 2`), 'mob composer Ctrl+Enter sent');
      assert.deepEqual(
        await evalJs(c, `({ focused: document.activeElement === document.getElementById('mob-comp').inputElement, blurs: window.__mobCompBlurs })`),
        { focused: false, blurs: 1 },
        'mobile <imp-composer> Ctrl+Enter blurs input once',
      );
      await evalJs(c, `document.getElementById('mob-comp').inputElement.focus();`);
      await touchDrag(180, 320, 180, 400, 5);
      assert.equal(await evalJs<boolean>(c, `document.activeElement === document.getElementById('mob-comp').inputElement`), false, 'content drag blurs <imp-composer>');
      await evalJs(c, `document.getElementById('mob-comp').remove();`);

      // Tablet / hardware-keyboard width (1024x768 coarse): submitting via Send tap and Ctrl+Enter retains focus & caret with 0 blurs.
      await setVp(1024, 768, true);
      await sleep(250);
      await evalJs(c, `(() => {
        window.__setVvKb(0);
        document.getElementById('shell').measure();
        window.__sent.length = 0;
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        window.__omniBlurs = 0;
        inp.focus();
      })()`);
      await raf2();
      await c.send('Input.insertText', { text: 'tablet-send' });
      await waitUntil(() => evalJs<boolean>(c, `!document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), 'tablet send enabled');
      await raf2();
      await touchTap('#workbench-omnibox [data-part="send"]');
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 1`), 'tablet Send tap submitted');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'tablet 1024x768 coarse Send tap retains focus & caret with 0 blur frames');
      await c.send('Input.insertText', { text: 'tablet-enter' });
      await pressKey('Enter', 'Enter', 13, 2); // Ctrl+Enter
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 2`), 'tablet Ctrl+Enter submitted');
      assert.deepEqual(await readFocus(), {
        focused: true, caretInside: true, collapsed: true, s: 0, e: 0, val: '', blurs: 0, draft: '',
      }, 'tablet 1024x768 coarse Ctrl+Enter retains focus & caret with 0 blur frames');

      // Mobile pre-upgrade omnibox_bar pending-submit replay (375x812 coarse) blurs input cleanly on replay.
      holdOmniboxJs = true;
      await setVp(375, 812, true);
      await c.send('Page.navigate', { url: `${origin}/` });
      await waitUntil(() => evalJs<boolean>(c, `Boolean(window.__impWorkbench && document.querySelector('#workbench-omnibox [data-part="send"]'))`), 'mobile lazy workbench mounted');
      await raf2();
      await evalJs(c, `(() => {
        const inp = window.__impWorkbench.omnibox.element.inputElement;
        window.__omniBlurs = 0;
        inp.addEventListener('blur', () => { window.__omniBlurs++; });
      })()`);
      await touchTap('#workbench-omnibox [data-part="input"]');
      await waitUntil(() => evalJs<boolean>(c, `document.activeElement === window.__impWorkbench.omnibox.element.inputElement`), 'mobile lazy input focused');
      // Pre-upgrade lazy stub: tapping disabled send keeps focus with 0 blurs before typing.
      const lazySendBox = await centerOf('#workbench-omnibox [data-part="send"]');
      await touchTapAt(lazySendBox.x, lazySendBox.y);
      await touchTapAt(Math.ceil(lazySendBox.left + 2), Math.ceil(lazySendBox.top + 2));
      await raf2();
      assert.deepEqual(
        await evalJs(c, `({ focused: document.activeElement === window.__impWorkbench.omnibox.element.inputElement, blurs: window.__omniBlurs, sent: window.__sent.length })`),
        { focused: true, blurs: 0, sent: 0 },
        'mobile pre-upgrade stub disabled send tap keeps focus with 0 blurs',
      );
      await c.send('Input.insertText', { text: 'lazy-mobile' });
      await touchTap('#workbench-omnibox [data-part="send"]');
      await waitUntil(() => heldOmniboxJs.length >= 1, 'mobile omnibox.js lazy fetch queued');
      holdOmniboxJs = false;
      while (heldOmniboxJs.length) heldOmniboxJs.shift()!();
      await waitUntil(() => evalJs<boolean>(c, `window.__sent.length === 1 && window.__impWorkbench.omnibox.element.inputElement.value === ''`), 'mobile lazy pendingSubmit replayed');
      const lazyMob = await evalJs<{ focused: boolean; activeIsSend: boolean; blurs: number; val: string }>(c, `(() => {
        const om = window.__impWorkbench.omnibox.element;
        return {
          focused: document.activeElement === om.inputElement,
          activeIsSend: document.activeElement === om.querySelector('[data-part="send"]'),
          blurs: window.__omniBlurs,
          val: om.inputElement.value,
        };
      })()`);
      assert.deepEqual(lazyMob, { focused: false, activeIsSend: false, blurs: 1, val: '' }, 'mobile lazy omnibox_bar pendingSubmit replay blurs input cleanly');

      // iOS Zone B WKWebView 390x844 keyboard raise/resize/dismiss parity with PWA (task-7725):
      // Inject the real BridgeEnvelope.swift bootstrap script and wait for lazy ios_shell_warm.js,
      // then run 3 cycles of resizes-content AND 3 cycles of visualViewport shrink/pan + silent dismiss.
      {
        const bridgeSwift = readFileSync(
          resolve(REPO_ROOT, 'clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'),
          'utf8',
        );
        const m1 = '        return """\n';
        const m2 = '\n        """\n    }\n\n    private static func jsonLiteral';
        const s1 = bridgeSwift.indexOf(m1);
        const s2 = bridgeSwift.indexOf(m2, s1);
        assert.ok(s1 >= 0 && s2 > s1, 'expected ImpHost bootstrap literal in BridgeEnvelope.swift');
        const iosBootstrap = bridgeSwift
          .slice(s1 + m1.length, s2)
          .split('\n')
          .map((l) => (l.startsWith('        ') ? l.slice(8) : l))
          .join('\n')
          .replaceAll('\\(originJSON)', JSON.stringify(origin))
          .replaceAll('\\(basePathJSON)', '""')
          .replaceAll('\\(channelJSON)', '"__imp_kb_cdp_ev"')
          .replaceAll('\\(tokenJSON)', '"imp_kb_cdp_tok"')
          .replaceAll('\\(guardFlag)', 'false')
          .replaceAll('\\(bootGenJSON)', 'null')
          .replaceAll('\\(capsJSON)', JSON.stringify(['insets.v1', 'lifecycle.v1', 'haptics.v1', 'switcher.v1']))
          .replaceAll('\\(isDemoContext ? "true" : "false")', 'false')
          .replaceAll('\\(insetsJSON)', JSON.stringify({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0 }))
          .replace(/\\\\/g, '\\');
        const injected = await c.send('Page.addScriptToEvaluateOnNewDocument', {
          source: `window.webkit={messageHandlers:{impHost:{postMessage:()=>Promise.resolve({ok:true})}}};${iosBootstrap}`,
        });
        try {
          await setVp(390, 844, true);
          await c.send('Page.navigate', { url: `${origin}/` });
          await waitUntil(() => evalJs<boolean>(c, `Boolean(
            window.__impWorkbench
            && document.getElementById('pane-topbar')
            && document.getElementById('pane-bottombar')
            && document.getElementById('stream-scroll')
            && document.querySelector('#workbench-omnibox [data-part="input"]')
            && performance.getEntriesByType('resource').some((e) => e.name.includes('ios_shell_warm'))
          )`), 'iOS Zone B workbench + ios_shell_warm mounted');
          // Wait for lazy ios_shell_warm module evaluation and upgrade omnibox once so baseline rects are stable.
          await raf2();
          await touchTap('#workbench-omnibox [data-part="input"]');
          await waitUntil(() => evalJs<boolean>(c, `performance.getEntriesByType('resource').some((e) => e.name.includes('/omnibox.js'))`), 'iOS omnibox upgraded');
          await evalJs(c, `document.activeElement?.blur()`);
          await sleep(100);
          await raf2();
          await raf2();

          interface Box { x: number; y: number; width: number; height: number; top: number; bottom: number; left: number; right: number; }
          interface IosSnap {
            scrollX: number;
            scrollY: number;
            docH: number;
            bodyH: number;
            innerH: number;
            rootKb: string;
            shellKb: string;
            shellVvTop: string;
            kbOpen: boolean;
            navHidden: boolean;
            bbPadBottom: string;
            insetBottom: string;
            mainPadTop: number;
            mainTop: number;
            tbBf: string;
            bbBf: string;
            header: Box;
            bottombar: Box;
            omnibox: Box;
          }
          const emitIos = (keyboard: number, hostHeight = 844) => evalJs<void>(c, `
            window.dispatchEvent(new CustomEvent('__imp_kb_cdp_ev', {
              detail: {
                token: 'imp_kb_cdp_tok',
                kind: 'insets',
                payload: { top: 59, right: 0, bottom: 34, left: 0, keyboard: ${keyboard}, hostHeight: ${hostHeight} },
              },
            }));
          `);
          const snapIos = () => evalJs<IosSnap>(c, `(() => {
            const box = (el) => {
              const r = el.getBoundingClientRect();
              return { x: r.x, y: r.y, width: r.width, height: r.height, top: r.top, bottom: r.bottom, left: r.left, right: r.right };
            };
            const sh = document.getElementById('shell');
            const tb = document.getElementById('pane-topbar');
            const bb = document.getElementById('pane-bottombar');
            const om = document.getElementById('workbench-omnibox');
            const nav = document.querySelector('.imp-wb-nav');
            const slotChild = document.querySelector('[data-slot="main"] .imp-wb-slot > *');
            return {
              scrollX: window.scrollX,
              scrollY: window.scrollY,
              docH: document.documentElement.clientHeight,
              bodyH: document.body.getBoundingClientRect().height,
              innerH: window.innerHeight,
              rootKb: document.documentElement.style.getPropertyValue('--imp-inset-kb').trim(),
              shellKb: sh.style.getPropertyValue('--imp-inset-kb').trim(),
              shellVvTop: sh.style.getPropertyValue('--_shell-vv-top').trim(),
              kbOpen: sh.hasAttribute('data-kb-open'),
              navHidden: !nav || getComputedStyle(nav).display === 'none',
              bbPadBottom: getComputedStyle(bb).paddingBlockEnd,
              insetBottom: getComputedStyle(document.documentElement).getPropertyValue('--imp-inset-bottom').trim(),
              mainPadTop: slotChild ? parseFloat(getComputedStyle(slotChild).paddingBlockStart) : -1,
              mainTop: document.querySelector('[data-slot="main"]')?.getBoundingClientRect().top ?? -1,
              tbBf: getComputedStyle(tb).backdropFilter,
              bbBf: getComputedStyle(bb).backdropFilter,
              header: box(tb),
              bottombar: box(bb),
              omnibox: box(om),
            };
          })()`);

          await emitIos(0, 844);
          await raf2();
          // Thin-PWA contract: ImpHost + ios_shell_warm never inject inline :root --imp-inset-* or
          // host keyboard attributes; safe-area edges come purely from CSS env(safe-area-inset-*).
          const injectedRoot = await evalJs<Record<string, string | null>>(c, `(() => {
            const r = document.documentElement;
            return {
              top: r.style.getPropertyValue('--imp-inset-top'),
              bottom: r.style.getPropertyValue('--imp-inset-bottom'),
              kb: r.style.getPropertyValue('--imp-inset-kb'),
              host: r.getAttribute('data-imp-host'),
              hostKb: r.getAttribute('data-imp-host-kb'),
              hostH: r.getAttribute('data-imp-host-height'),
            };
          })()`);
          assert.deepEqual(injectedRoot, { top: '', bottom: '', kb: '', host: null, hostKb: null, hostH: null });
          // Emulate OS safe-area insets (59/34pt) via CDP (headless Chrome defaults env() to 0px).
          await c.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 59, right: 0, bottom: 34, left: 0 } });
          await evalJs(c, `document.getElementById('shell').measure()`);
          await raf2();
          await raf2();
          const baseline = await snapIos();
          await saveShot(c, '390x844-kb-baseline.png');
          assert.equal(baseline.header.y, 0, 'iOS 390x844 baseline header pinned at y=0');
          assert.equal(baseline.bottombar.bottom, 844, 'iOS 390x844 baseline bottombar at 844');
          assert.equal(baseline.docH, 844);
          assert.equal(baseline.scrollY, 0);
          assert.equal(baseline.kbOpen, false);
          assert.equal(baseline.navHidden, false);
          assert.equal(baseline.insetBottom, '34px');
          assert.equal(baseline.bbPadBottom, '34px', 'iOS matches canonical PWA safe-area bottom chin');
          assert.equal(baseline.mainTop, baseline.header.bottom, 'iOS main sits in canonical PWA grid-row 2 below topbar');
          assert.equal(baseline.mainPadTop, 0, 'iOS main slot child has no reserve-top padding fork');
          assert.equal(baseline.tbBf, 'none', 'iOS topbar matches canonical opaque PWA chrome');
          assert.equal(baseline.bbBf, 'none', 'iOS bottombar matches canonical opaque PWA chrome');

          // Mode A: 3 cycles of interactive-widget=resizes-content (844 -> 508, partial 608, emoji 380).
          for (let cycle = 1; cycle <= 3; cycle++) {
            await evalJs(c, `window.__impWorkbench.omnibox.element.inputElement.focus()`);
            if (cycle % 2 === 1) {
              // resize arrives BEFORE native insets(336) (catches ios_shell_warm raw-336 clobber).
              await setVp(390, 508, true);
              await emitIos(336, 844);
            } else {
              // native insets(336) arrives BEFORE resize, plus partial shrink 608 -> 508.
              await emitIos(336, 844);
              await setVp(390, 608, true);
              await emitIos(336, 844);
              await raf2();
              const partial = await snapIos();
              assert.equal(partial.header.y, 0, `resizes-content c${cycle} partial header y=0`);
              assert.equal(partial.rootKb, '', `resizes-content c${cycle} partial: :root --imp-inset-kb stays unset`);
              assert.equal(
                await evalJs<number>(c, `window.ImpHost.insets.get().keyboard`),
                0,
                `resizes-content c${cycle} partial: passive ImpHost.insets reports keyboard=0`,
              );
              assert.equal(Math.round(partial.bottombar.bottom), 608, `resizes-content c${cycle} partial bottombar tracks 100dvh (608)`);
              await setVp(390, 508, true);
            }
            await raf2();
            const open = await snapIos();
            if (cycle === 1) await saveShot(c, '390x844-kb-open.png');
            assert.equal(open.header.y, 0, `resizes-content c${cycle}: header stays at y=0`);
            assert.equal(open.rootKb, '', `resizes-content c${cycle}: :root --imp-inset-kb stays unset`);
            assert.equal(open.shellKb, '0px', `resizes-content c${cycle}: zero double-shrink on shell --imp-inset-kb`);
            assert.equal(open.bodyH, 508, `resizes-content c${cycle}: body height matches 100dvh (508)`);
            assert.equal(Math.round(open.bottombar.bottom), 508, `resizes-content c${cycle}: bottombar flush above keyboard`);
            assert.ok(open.omnibox.top >= open.header.bottom && open.omnibox.bottom <= 508, `resizes-content c${cycle}: omnibox visible above keyboard`);
            assert.equal(open.kbOpen, true, `resizes-content c${cycle}: data-kb-open active`);
            assert.equal(open.bbPadBottom, '0px', `resizes-content c${cycle}: 0px bottom chin while keyboard open`);

            // Emoji keyboard resize (336 -> 380): passive ImpHost stays keyboard=0,
            // and layout viewport shrink to 464 keeps bottombar flush at 464 (legacy-host compat).
            await emitIos(380, 844);
            assert.equal(await evalJs<number>(c, `window.ImpHost.insets.get().keyboard`), 0);
            await setVp(390, 464, true);
            await raf2();
            const emoji = await snapIos();
            if (cycle === 1) await saveShot(c, '390x844-kb-emoji-resize.png');
            assert.equal(emoji.header.y, 0, `resizes-content c${cycle} emoji: header y=0`);
            assert.equal(emoji.rootKb, '', `resizes-content c${cycle} emoji: :root --imp-inset-kb stays unset`);
            assert.equal(Math.round(emoji.bottombar.bottom), 464, `resizes-content c${cycle} emoji: bottombar at 464`);

            // Dismiss: blur + keyboardWillChangeFrame(0) before viewport restores, then restore + keyboardDidHide(0).
            await evalJs(c, `document.activeElement?.blur()`);
            await emitIos(0, 844);
            await setVp(390, 844, true);
            await emitIos(0, 844);
            await raf2();
            await raf2();
            const closed = await snapIos();
            if (cycle === 1) await saveShot(c, '390x844-kb-dismissed.png');
            assert.deepEqual(closed, baseline, `resizes-content c${cycle}: post-dismiss matches baseline bit-for-bit`);
          }

          // Mode B: 3 cycles of unshrunk 390x844 visualViewport shrink, outer scrollY pan, offsetTop pan,
          // and silent visualViewport restore between keyboardWillChangeFrame(0) and keyboardDidHide(0).
          await evalJs(c, `(() => {
            window.__realVv = window.visualViewport;
            const st = { width: 390, height: 844, offsetTop: 0, offsetLeft: 0, scale: 1 };
            const et = new EventTarget();
            Object.defineProperties(et, {
              width: { get: () => st.width },
              height: { get: () => st.height },
              offsetTop: { get: () => st.offsetTop },
              offsetLeft: { get: () => st.offsetLeft },
              pageTop: { get: () => st.offsetTop + window.scrollY },
              pageLeft: { get: () => st.offsetLeft + window.scrollX },
              scale: { get: () => st.scale },
            });
            window.__vvState = st;
            window.__vvTarget = et;
            Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => et });
            window.dispatchEvent(new Event('resize'));
          })()`);
          await raf2();

          for (let cycle = 1; cycle <= 3; cycle++) {
            await evalJs(c, `window.__impWorkbench.omnibox.element.inputElement.focus()`);
            // Full-bleed thin-PWA visualViewport shrink (outer WKScrollView is pinned natively by
            // PinnedWebViewScrollDelegate; <imp-shell> must move in 1 atomic transition with 0 bounce).
            const openTrace = await evalJs<number[]>(c, `(async () => {
              const om = document.getElementById('workbench-omnibox');
              const tops = [Math.round(om.getBoundingClientRect().top)];
              const rec = () => { const t = Math.round(om.getBoundingClientRect().top); if (tops[tops.length - 1] !== t) tops.push(t); };
              window.__vvState.height = 508;
              window.__vvState.offsetTop = 0;
              window.__vvTarget.dispatchEvent(new Event('resize'));
              rec();
              await new Promise((r) => requestAnimationFrame(() => { rec(); requestAnimationFrame(() => { rec(); r(true); }); }));
              return tops;
            })()`);
            assert.equal(openTrace.length, 2, `vv c${cycle}: open must be 1 atomic transition, got ${JSON.stringify(openTrace)}`);
            await emitIos(336, 844);
            await raf2();
            const open = await snapIos();
            assert.equal(open.scrollY, 0, `vv c${cycle}: outer scrollY stays 0 while keyboard open`);
            assert.equal(open.header.y, 0, `vv c${cycle}: header pinned at y=0 while keyboard open`);
            assert.equal(Math.round(open.bottombar.bottom), 508, `vv c${cycle}: bottombar flush at 508`);
            assert.ok(open.omnibox.top >= open.header.bottom && open.omnibox.bottom <= 508, `vv c${cycle}: omnibox visible above keyboard`);
            assert.equal(open.kbOpen, true, `vv c${cycle}: data-kb-open active`);

            // Emoji keyboard height change (508 -> 464): 1 atomic transition, nav stays hidden.
            const emojiTrace = await evalJs<number[]>(c, `(async () => {
              const om = document.getElementById('workbench-omnibox');
              const tops = [Math.round(om.getBoundingClientRect().top)];
              const rec = () => { const t = Math.round(om.getBoundingClientRect().top); if (tops[tops.length - 1] !== t) tops.push(t); };
              window.__vvState.height = 464;
              window.__vvTarget.dispatchEvent(new Event('resize'));
              rec();
              await new Promise((r) => requestAnimationFrame(() => { rec(); requestAnimationFrame(() => { rec(); r(true); }); }));
              return tops;
            })()`);
            assert.equal(emojiTrace.length, 2, `vv c${cycle}: emoji must be 1 atomic transition, got ${JSON.stringify(emojiTrace)}`);
            assert.equal(Math.round((await snapIos()).bottombar.bottom), 464, `vv c${cycle}: emoji bottombar flush at 464`);

            // Simulate transient visualViewport.offsetTop = 200 pan: main must NOT double-count vvTop in padding-block-start.
            await evalJs(c, `(() => {
              window.__vvState.height = 508;
              window.__vvState.offsetTop = 200;
              window.__vvTarget.dispatchEvent(new Event('scroll'));
            })()`);
            await raf2();
            const panned = await snapIos();
            assert.equal(panned.header.y, 200, `vv c${cycle} pan: header anchored to visualViewport top (screen y=0)`);
            assert.equal(Math.round(panned.bottombar.bottom), 708, `vv c${cycle} pan: bottombar anchored to visualViewport bottom`);
            assert.equal(panned.mainPadTop, 0, `vv c${cycle} pan: main padding-block-start stays 0 (canonical grid-row 2)`);
            assert.equal(panned.mainTop, panned.header.bottom, `vv c${cycle} pan: main stays flush below header without double-counting vvTop`);

            // Dismiss: cycle 3 types char-by-char and sends a message (asserting 0 newlines & 1 line).
            if (cycle === 3) {
              for (const ch of 'hello world') {
                await c.send('Input.insertText', { text: ch });
              }
              const typed = await evalJs<{ val: string; pCount: number; h: number; w: number }>(c, `(() => {
                const inp = window.__impWorkbench.omnibox.element.inputElement;
                const r = inp.getBoundingClientRect();
                return { val: inp.value, pCount: inp.querySelectorAll('p').length, h: r.height, w: r.width };
              })()`);
              assert.equal(typed.val, 'hello world', 'iOS char-by-char typing must produce zero newlines');
              assert.equal(typed.pCount, 1, 'iOS char-by-char typing must stay in a single <p>');
              assert.ok(typed.w >= 200, `iOS omnibox input must stay full-width, got ${typed.w}`);
              await waitUntil(() => evalJs<boolean>(c, `!document.querySelector('#workbench-omnibox [data-part="send"]').disabled`), 'iOS send enabled');
              await touchTap('#workbench-omnibox [data-part="send"]');
              await waitUntil(() => evalJs<boolean>(c, `document.activeElement !== window.__impWorkbench.omnibox.element.inputElement`), 'iOS send blurred input');
            } else {
              await evalJs(c, `document.activeElement?.blur()`);
            }
            const closeTrace = await evalJs<number[]>(c, `(async () => {
              const om = document.getElementById('workbench-omnibox');
              const tops = [Math.round(om.getBoundingClientRect().top)];
              const rec = () => { const t = Math.round(om.getBoundingClientRect().top); if (tops[tops.length - 1] !== t) tops.push(t); };
              window.__vvState.height = 844;
              window.__vvState.offsetTop = 0;
              window.__vvTarget.dispatchEvent(new Event('resize'));
              rec();
              await new Promise((r) => requestAnimationFrame(() => { rec(); requestAnimationFrame(() => { rec(); r(true); }); }));
              return tops;
            })()`);
            assert.equal(closeTrace.length, 2, `vv c${cycle}: dismiss must be 1 atomic transition, got ${JSON.stringify(closeTrace)}`);
            await emitIos(0, 844);
            await raf2();
            const closed = await snapIos();
            assert.deepEqual(closed, baseline, `vv c${cycle}: post-dismiss matches baseline bit-for-bit`);
          }
          // iOS 27 rotation: window.resize can fire with stale portrait innerWidth (402) and only
          // visualViewport.resize fires once innerWidth reaches 874; bottombar must switch to rail,
          // and a short landscape keyboard-open viewport (874x402, vv=110) must keep the floating
          // omnibox strictly below the topbar and above the keyboard without occlusion.
          const rotModes = await evalJs<{ stale: string; afterVv: string; back: string }>(c, `(() => {
            const bb = document.querySelector('.imp-wb-bottombar');
            const origDesc = Object.getOwnPropertyDescriptor(window, 'innerWidth');
            const setIw = (v) => Object.defineProperty(window, 'innerWidth', { configurable: true, get: () => v });
            const restoreIw = () => { if (origDesc) Object.defineProperty(window, 'innerWidth', origDesc); else delete window.innerWidth; };
            const vv = window.__realVv || window.visualViewport;
            try {
              setIw(402);
              window.dispatchEvent(new Event('resize'));
              const stale = bb.dataset.navMode;
              setIw(874);
              vv.dispatchEvent(new Event('resize'));
              const afterVv = bb.dataset.navMode;
              setIw(390);
              vv.dispatchEvent(new Event('resize'));
              return { stale, afterVv, back: bb.dataset.navMode };
            } finally {
              restoreIw();
              window.dispatchEvent(new Event('resize'));
            }
          })()`);
          assert.deepEqual(rotModes, { stale: 'bottom', afterVv: 'rail', back: 'bottom' }, 'bottombar must track visualViewport.resize-only innerWidth rotation');

          await c.send('Emulation.setDeviceMetricsOverride', { width: 874, height: 402, deviceScaleFactor: 2, mobile: true });
          await c.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, right: 62, bottom: 20, left: 62 } });
          await evalJs(c, `(() => {
            window.__vvState.width = 874;
            window.__vvState.height = 110;
            window.__vvState.offsetTop = 0;
            window.dispatchEvent(new Event('resize'));
            window.__vvTarget.dispatchEvent(new Event('resize'));
          })()`);
          await raf2();
          const landKb = await evalJs<{ kbOpen: boolean; navMode: string; tbBot: number; bbTop: number; barTop: number; barBot: number; hitOk: boolean }>(c, `(() => {
            const sh = document.getElementById('shell');
            const tb = document.getElementById('pane-topbar').getBoundingClientRect();
            const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
            const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
            const topEl = document.elementFromPoint(bar.left + bar.width / 2, bar.top + bar.height / 2);
            return {
              kbOpen: sh.hasAttribute('data-kb-open'),
              navMode: document.querySelector('.imp-wb-bottombar').dataset.navMode,
              tbBot: Math.round(tb.bottom),
              bbTop: Math.round(bb.top),
              barTop: Math.round(bar.top),
              barBot: Math.round(bar.bottom),
              hitOk: Boolean(topEl && topEl.closest('#workbench-omnibox')),
            };
          })()`);
          assert.equal(landKb.kbOpen, true, 'landscape 874x402 vv=110 sets data-kb-open');
          assert.equal(landKb.navMode, 'rail', 'landscape 874x402 uses rail nav');
          assert.ok(landKb.barTop >= landKb.tbBot, `landscape kb omnibox must not overlap topbar: ${JSON.stringify(landKb)}`);
          assert.ok(landKb.barBot <= 110, `landscape kb omnibox must stay above keyboard: ${JSON.stringify(landKb)}`);
          assert.equal(landKb.hitOk, true, `landscape kb omnibox must not be occluded: ${JSON.stringify(landKb)}`);

          await evalJs(c, `(() => { if (window.__realVv) Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => window.__realVv }); })()`);
          await c.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, right: 0, bottom: 0, left: 0 } });
        } finally {
          if (typeof injected['identifier'] === 'string') {
            await c.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: injected['identifier'] });
          }
        }
      }

      assert.deepEqual(errors, [], `unexpected runtime errors: ${errors.join('\n')}`);
      assert.deepEqual(cspErrors, [], `unexpected CSP errors: ${cspErrors.join('\n')}`);
    } catch (err) {
      try { await saveShot(cdp, 'FAIL__omnibox-keyboard.png'); } catch { /* preserve original failure */ }
      throw err;
    } finally {
      cdp?.close();
      while (heldOmniboxJs.length) heldOmniboxJs.shift()!();
      while (heldUploads.length) heldUploads.shift()!();
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      httpSrv.closeAllConnections?.();
      await new Promise<void>((res) => httpSrv.close(() => res()));
      try {
        await stopChromeAndCleanProfile(chr, userDir);
      } catch (rmErr) {
        cleanupErr = rmErr;
      }
    }
    if (cleanupErr !== null) throw cleanupErr;
  });
});
