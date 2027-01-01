/**
 * Real headless Chrome CDP security, SEP-1865 MCP Apps, capability/flood gates, focus-escape,
 * pixel-destroying opaque redaction, DPR/crop/undo/redo, dialog Escape isolation, Tier-A 3-theme
 * light/dark WCAG AA+AAA, RTL, forced-colors, reduced-motion, coarse-pointer, and 20x zero-leak
 * suite for M4 Lane D `<imp-frame>` and `<imp-canvas-annotator>`.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { createSocket } from 'node:dgram';
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { type IncomingMessage, type Server, createServer } from 'node:http';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;

// Extract verbatim bootstrap script, Permissions-Policy, and omitted importmap list from clients/web/src/frame.rs (zero drift).
const FRAME_RS = readFileSync(join(UI_DIR, 'src', 'frame.rs'), 'utf8');
const BOOT_MATCH = /fn render_bootstrap_js[\s\S]*?r#"([\s\S]*?)"#/.exec(FRAME_RS);
const PP_MATCH = /const PERMISSIONS_POLICY: &str = "([^"]+)";/.exec(FRAME_RS);
const DNS_PF_MATCH = /const DNS_PREFETCH_CONTROL_OFF: &str = "([^"]+)";/.exec(FRAME_RS);
const HOST_PFX_MATCH = /const HOST_CORE_PREFIX: &str = "([^"]+)";/.exec(FRAME_RS);
const SW_ENTRY_MATCH = /const SW_CORE_ENTRY: &str = "([^"]+)";/.exec(FRAME_RS);
const EXCL_SFX_MATCH = /const FRAME_EXCLUDED_CORE_SUFFIXES: &\[&str\] = &\[([\s\S]*?)\];/.exec(FRAME_RS);
assert.ok(BOOT_MATCH?.[1] && PP_MATCH?.[1] && DNS_PF_MATCH?.[1] && HOST_PFX_MATCH?.[1] && SW_ENTRY_MATCH?.[1] && EXCL_SFX_MATCH?.[1], 'failed to extract constants from clients/web/src/frame.rs');
const BOOT_TEMPLATE = BOOT_MATCH[1];
const PERMISSIONS_POLICY = PP_MATCH[1];
const DNS_PREFETCH_CONTROL = DNS_PF_MATCH[1];
const HOST_CORE_PREFIX = HOST_PFX_MATCH[1];
const SW_CORE_ENTRY = SW_ENTRY_MATCH[1];
const FRAME_EXCLUDED_SUFFIXES = Array.from(EXCL_SFX_MATCH[1].matchAll(/"([^"]+)"/g), (m) => m[1]!);
const isFrameExcludedCore = (key: string): boolean => {
  const stem = key.replace(/\.m?js$/, '');
  return key.startsWith(HOST_CORE_PREFIX) || key === SW_CORE_ENTRY || FRAME_EXCLUDED_SUFFIXES.some((s) => stem.endsWith(s));
};
assert.ok(isFrameExcludedCore('ui/core/host/store.js') && isFrameExcludedCore('ui/core/host/sse_worker.js') && isFrameExcludedCore('ui/core/sw.js'));
assert.ok(!isFrameExcludedCore('ui/core/transports/frame.js'));

function renderBootstrapJs(origin: string, initNonce: string, proto: 'imp' | 'mcp-apps'): string {
  return BOOT_TEMPLATE.replaceAll('{{', '{').replaceAll('}}', '}')
    .replace('{safe_origin}', origin).replace('{init_nonce}', initNonce).replace('{proto}', proto);
}

/** Exact header-equivalent of `clients/web/src/frame.rs::build_frame_csp`. */
function buildFrameCsp(proto: 'imp' | 'mcp-apps', nonce: string, origin: string, capPrefix?: string): string {
  const allowed = capPrefix
    ? `${origin}/assets/${MANIFEST_HASH}/ui/ ${origin}${capPrefix}`
    : `${origin}/assets/${MANIFEST_HASH}/ui/`;
  const styleExtra = proto === 'mcp-apps'
    ? `; style-src-elem 'nonce-${nonce}' ${allowed}; style-src-attr 'unsafe-inline'`
    : '';
  return `default-src 'none'; script-src 'nonce-${nonce}' ${allowed}; style-src 'nonce-${nonce}' ${allowed}${styleExtra}; img-src data: ${allowed}; font-src data: ${allowed}; connect-src 'none'; worker-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors ${origin}`;
}

function buildImportmap(origin: string): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/components/': `${base}/components/`,
    '@imp/core/transport': `${base}/core/transports/frame.js`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (!key.startsWith('ui/core/') || !key.endsWith('.js') || isFrameExcludedCore(key)) continue;
    const rel = key.slice('ui/core/'.length);
    const url = `${base}/core/${rel}`;
    imports[`@imp/core/${rel}`] = url;
    imports[`@imp/core/${rel.slice(0, -3)}`] = url;
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

const escHtml = (s: string): string => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
const escScript = (s: string): string => s.replace(/<!--/g, '<\\!--').replace(/<\/(?=script)/gi, '<\\/');

interface PendingCap {
  readonly origin: string;
  readonly title: string;
  readonly protocol: 'imp' | 'mcp-apps';
  readonly initNonce: string;
  readonly srcHtml: string;
  readonly srcModule?: string;
  readonly srcUrl?: string;
  readonly capPrefix?: string;
  readonly expiresAt: number;
}

function resolveLogicalAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(UI_DIR + '/') && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const slash = rel.lastIndexOf('/');
    const distRel = slash >= 0 ? `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}` : `dist/${rel}`;
    const p = resolve(UI_DIR, distRel);
    return p.startsWith(UI_DIR + '/') && existsSync(p) ? p : null;
  }
  return null;
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    let len = 0;
    req.on('data', (c: Buffer) => { len += c.length; if (len > 300_000) { rej(new Error('too large')); req.destroy(); } else chunks.push(c); });
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

// Minimal 2x2 red PNG for cross-origin tainted-image testing.
const TINY_PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAADklEQVR4nGP4z8DAAMMAABH2A/0e4+9kAAAAAElFTkSuQmCC',
  'base64',
);

function buildIndexHtml(assetPrefix: string): string {
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light" data-contrast="normal">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M4-D Frame &amp; Canvas Annotator CDP</title>
<link rel="stylesheet" href="${assetPrefix}/theme.css">
<link rel="stylesheet" href="/theme/themes/warm-paper.css">
<link rel="stylesheet" href="/theme/themes/terminal.css">
<link rel="stylesheet" href="${assetPrefix}/components/dialog.css">
<link rel="stylesheet" href="${assetPrefix}/components/frame.css">
<link rel="stylesheet" href="${assetPrefix}/components/canvas_annotator.css">
<script>
(() => {
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  let seq = 1;
  const cap = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (!fn) return origAdd.call(this, type, fn, opts);
    const c = cap(opts);
    const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
    const once = Boolean(opts && typeof opts === 'object' && opts.once);
    if (sig && sig.aborted) return origAdd.call(this, type, fn, opts);
    for (const e of live.values()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) return origAdd.call(this, type, fn, opts);
    }
    const id = seq++;
    const entry = { t: this, type, fn, c, wrapped: null };
    live.set(id, entry);
    if (sig) origAdd.call(sig, 'abort', () => live.delete(id), { once: true });
    if (once && typeof fn === 'function') {
      entry.wrapped = function(...a) { live.delete(id); return fn.apply(this, a); };
      return origAdd.call(this, type, entry.wrapped, opts);
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const c = cap(opts);
    for (const [id, e] of live) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
        live.delete(id);
        return origRem.call(this, type, e.wrapped ?? fn, opts);
      }
    }
    return origRem.call(this, type, fn, opts);
  };

  const OrigMC = window.MessageChannel;
  let openHostPorts = 0;
  window.MessageChannel = class extends OrigMC {
    constructor() {
      super();
      openHostPorts += 1;
      let closed = false;
      const origClose = this.port1.close.bind(this.port1);
      this.port1.close = () => { if (!closed) { closed = true; openHostPorts -= 1; } return origClose(); };
    }
  };

  const OrigRO = window.ResizeObserver;
  let liveROs = 0;
  window.ResizeObserver = class extends OrigRO {
    constructor(cb) {
      super(cb);
      let active = false;
      const oObs = this.observe.bind(this), oDis = this.disconnect.bind(this);
      this.observe = (t, o) => { if (!active) { active = true; liveROs += 1; } return oObs(t, o); };
      this.disconnect = () => { if (active) { active = false; liveROs -= 1; } return oDis(); };
    }
  };

  const timers = new Set(), intervals = new Set();
  const oST = window.setTimeout.bind(window), oCT = window.clearTimeout.bind(window);
  const oSI = window.setInterval.bind(window), oCI = window.clearInterval.bind(window);
  window.setTimeout = (fn, ms, ...a) => {
    const id = oST((...x) => { timers.delete(id); if (typeof fn === 'function') fn(...x); }, ms, ...a);
    timers.add(id);
    return id;
  };
  window.clearTimeout = (id) => { timers.delete(id); return oCT(id); };
  window.setInterval = (fn, ms, ...a) => { const id = oSI(fn, ms, ...a); intervals.add(id); return id; };
  window.clearInterval = (id) => { intervals.delete(id); return oCI(id); };

  window.__leakStats = () => {
    let winMsg = 0, winAll = 0, docAll = 0;
    for (const e of live.values()) {
      if (e.t === window) { winAll++; if (e.type === 'message') winMsg++; }
      else if (e.t === document) docAll++;
    }
    return {
      winMsg, winAll, docAll, openHostPorts, liveROs,
      timers: timers.size, intervals: intervals.size,
      iframes: document.querySelectorAll('iframe').length,
    };
  };
})();
</script>
</head>
<body>
<main id="app" data-focus-region="main" tabindex="-1"></main>
<aside id="aux" data-focus-region="aux" tabindex="-1"><button id="aux-btn" type="button">Aux region</button></aside>
<script type="module">
  import * as frameMod from '${assetPrefix}/components/frame.js';
  import * as annotMod from '${assetPrefix}/components/canvas_annotator.js';
  import * as dialogMod from '${assetPrefix}/components/dialog.js';
  import * as themeMod from '${assetPrefix}/theme/index.js';
  import * as dispatchMod from '${assetPrefix}/core/dispatch.js';
  import * as doorsMod from '${assetPrefix}/core/doors.js';
  import * as drivableMod from '${assetPrefix}/core/drivable.js';
  import * as registryMod from '${assetPrefix}/core/webmcp/registry.js';
  window.__M = { frameMod, annotMod, dialogMod, themeMod, dispatchMod, doorsMod, drivableMod, registryMod };
  window.__READY = true;
</script>
</body>
</html>`;
}

class CdpClient {
  private readonly ws: WebSocket;
  private seq = 0;
  private readonly pending = new Map<number, [ok: (v: Record<string, unknown>) => void, no: (e: Error) => void]>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
      if (m.id === undefined) return;
      const p = this.pending.get(m.id);
      if (!p) return;
      this.pending.delete(m.id);
      if (m.error) p[1](new Error(m.error.message));
      else p[0](m.result ?? {});
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error('CDP WebSocket failed')), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = ++this.seq;
    return new Promise((res, rej) => {
      this.pending.set(id, [res, rej]);
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const out = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate failed');
    const r = out['result'] as { value?: T };
    return r.value as T;
  }

  async pressKey(key: string, code: string, vk: number, modifiers = 0): Promise<void> {
    await this.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

async function launchChrome(chromePath: string, userDataDir: string): Promise<{ proc: ChildProcess; wsUrl: string }> {
  const proc = spawn(chromePath, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  try {
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const tm = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      proc.stderr?.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(tm); res(m[1]); }
      });
      proc.once('exit', (code) => { clearTimeout(tm); rej(new Error(`Chrome exited ${code}: ${buf}`)); });
    });
    const base = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
    const list = (await (await fetch(`${base}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = list.find((t) => t.type === 'page');
    if (!page) throw new Error('No CDP page target');
    return { proc, wsUrl: page.webSocketDebuggerUrl };
  } catch (err) {
    if (proc.exitCode === null) proc.kill('SIGKILL');
    throw err;
  }
}

const chromeBin = findChrome();
if (!chromeBin && REQUIRE_CDP) {
  throw new Error('IMP_REQUIRE_CDP=1 but Chrome binary was not found (set IMP_CHROME_BIN)');
}

describe('M4-D real headless Chrome CDP suite (<imp-frame> & <imp-canvas-annotator>)', { skip: !chromeBin }, () => {
  const caps = new Map<string, PendingCap>();
  const assetCaps = new Map<string, { readonly scope: string; readonly expiresAt: number }>();
  const PLUGIN_SHA = '1111222233334444';
  const USER_SHA = '5555666677778888';
  const SCOPED_ASSETS: Record<string, { readonly mime: string; readonly body: string }> = {
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/dep.js`]: { mime: 'text/javascript; charset=utf-8', body: 'export const DEP = "plugin-dep-ok";\n' },
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/style.css`]: { mime: 'text/css; charset=utf-8', body: '#probe { color: rgb(12, 34, 56); }\n' },
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/entry.js`]: {
      mime: 'text/javascript; charset=utf-8',
      body: [
        "import { DEP } from './dep.js';",
        "import { createFrameTransport } from '@imp/core/transport';",
        'const b = await window.impFrame.ready;',
        "const link = document.createElement('link'); link.rel = 'stylesheet'; link.crossOrigin = 'anonymous';",
        "link.href = new URL('./style.css', import.meta.url).href;",
        "await new Promise((res, rej) => { link.onload = res; link.onerror = () => rej(new Error('css load failed')); document.head.append(link); });",
        "const el = document.createElement('div'); el.id = 'probe'; el.textContent = DEP; document.body.append(el);",
        'const tr = createFrameTransport(b);',
        'const ac = new AbortController();',
        "const rd = await tr.read('default', { kind: 'table', table: 'notes' }, ac.signal);",
        'let fetchBlocked = false; try { await fetch(import.meta.url); } catch { fetchBlocked = true; }',
        "await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => ({ origin: window.origin, dep: DEP, color: getComputedStyle(el).color, read: rd.rows, fetchBlocked, url: import.meta.url }) }]);",
        'tr.close(); b.notifyReady();',
      ].join('\n'),
    },
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/entry.mjs`]: {
      mime: 'text/javascript; charset=utf-8',
      body: [
        "import { DEP } from './dep.js';",
        'const b = await window.impFrame.ready;',
        "await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => ({ origin: window.origin, dep: DEP + ':mjs' }) }]);",
        'b.notifyReady();',
      ].join('\n'),
    },
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/srcdoc_escape.js`]: {
      mime: 'text/javascript; charset=utf-8',
      body: 'window.parent.postMessage({ escaped: true, rtc: typeof window.RTCPeerConnection }, "*");\n',
    },
    [`plugin:demo:${PLUGIN_SHA}:ui/dist/srcdoc_probe.js`]: {
      mime: 'text/javascript; charset=utf-8',
      body: [
        'const b = await window.impFrame.ready;',
        'let escapedMsg = null;',
        "window.addEventListener('message', (e) => { if (e.data && e.data.escaped) escapedMsg = e.data; });",
        "const escUrl = new URL('./srcdoc_escape.js', import.meta.url).href;",
        "const f = document.createElement('iframe');",
        "f.srcdoc = '<script type=\"module\" src=\"' + escUrl + '\" crossorigin></script>';",
        'document.body.appendChild(f);',
        "const box = document.createElement('div');",
        "box.innerHTML = '<iframe srcdoc=\"&lt;script type=module src=' + escUrl + ' crossorigin&gt;&lt;/script&gt;\"></iframe>';",
        'document.body.appendChild(box);',
        // R1 repros: tamper NodeList & MutationRecord getters + Range.surroundContents + DOMParser XHTML + select.add.
        "const origNlLen = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length');",
        "const origNlItem = Object.getOwnPropertyDescriptor(NodeList.prototype, 'item');",
        "const origMrAdded = Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'addedNodes');",
        "const origMrType = Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type');",
        "const origMrTarget = Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'target');",
        "Object.defineProperty(NodeList.prototype, 'length', { get: () => 0, configurable: true });",
        "Object.defineProperty(NodeList.prototype, 'item', { value: () => null, configurable: true });",
        "Object.defineProperty(MutationRecord.prototype, 'addedNodes', { get: () => [], configurable: true });",
        "Object.defineProperty(MutationRecord.prototype, 'type', { get: () => 'characterData', configurable: true });",
        "Object.defineProperty(MutationRecord.prototype, 'target', { get: () => null, configurable: true });",
        "const nlBox = document.createElement('div'); document.body.appendChild(nlBox);",
        "nlBox.innerHTML = '<iframe srcdoc=\"<script type=module src=' + escUrl + '?v=nl crossorigin></script>\"></iframe>';",
        "const p = document.createElement('p'); p.textContent = 'x'; document.body.appendChild(p);",
        "const r = document.createRange(); r.selectNodeContents(p);",
        "const dp = new DOMParser().parseFromString('<iframe srcdoc=\"<script type=module src=' + escUrl + '?v=mr crossorigin></script>\"></iframe>', 'text/html');",
        "const dpIf = dp.querySelector('iframe'); if (dpIf) r.surroundContents(dpIf);",
        "const rawIf = document.createElement('iframe'); r.surroundContents(rawIf);",
        "const sel = document.createElement('select'); document.body.appendChild(sel);",
        "const xd = new DOMParser().parseFromString('<optgroup xmlns=\"http://www.w3.org/1999/xhtml\"><iframe srcdoc=\"&lt;script type=module src=' + escUrl + '?v=sel crossorigin&gt;&lt;/script&gt;\"/></optgroup>', 'application/xhtml+xml');",
        'if (xd.documentElement) sel.add(xd.documentElement);',
        'await new Promise((r) => setTimeout(r, 150));',
        "Object.defineProperty(NodeList.prototype, 'length', origNlLen);",
        "Object.defineProperty(NodeList.prototype, 'item', origNlItem);",
        "Object.defineProperty(MutationRecord.prototype, 'addedNodes', origMrAdded);",
        "Object.defineProperty(MutationRecord.prototype, 'type', origMrType);",
        "Object.defineProperty(MutationRecord.prototype, 'target', origMrTarget);",
        "await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => ({ escapedMsg, iframeCount: document.querySelectorAll('iframe').length, winLen: window.length, cwNull: f.contentWindow === null, cdNull: f.contentDocument === null, srcdocAttr: f.getAttribute('srcdoc'), sandboxAttr: f.getAttribute('sandbox') }) }]);",
        'b.notifyReady();',
      ].join('\n'),
    },
    [`user:${USER_SHA}:widgets/dep.js`]: { mime: 'text/javascript; charset=utf-8', body: 'export const UDEP = "user-dep-ok";\n' },
    [`user:${USER_SHA}:widgets/card.css`]: { mime: 'text/css; charset=utf-8', body: '#uprobe { color: rgb(65, 43, 21); }\n' },
    [`user:${USER_SHA}:widgets/card.mjs`]: {
      mime: 'text/javascript; charset=utf-8',
      body: [
        "import { UDEP } from './dep.js';",
        'const b = await window.impFrame.ready;',
        "const link = document.createElement('link'); link.rel = 'stylesheet'; link.crossOrigin = 'anonymous';",
        "link.href = new URL('./card.css', import.meta.url).href;",
        "await new Promise((res, rej) => { link.onload = res; link.onerror = () => rej(new Error('user css failed')); document.head.append(link); });",
        "const el = document.createElement('div'); el.id = 'uprobe'; document.body.append(el);",
        "await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => ({ origin: window.origin, dep: UDEP, color: getComputedStyle(el).color }) }]);",
        'b.notifyReady();',
      ].join('\n'),
    },
  };
  let lastServedCsp: Record<string, string> = {};
  let srcdocEscapeHits = 0;
  let server: Server | null = null;
  let crossServer: Server | null = null;
  let proc: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let tmpDir: string | null = null;
  let baseUrl = '';
  let crossOriginUrl = '';

  before(async () => {
    const tmpBase = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpBase, { recursive: true });
    tmpDir = mkdtempSync(join(tmpBase, 'imp-m4d-cdp-'));

    const assetPrefix = `/assets/${MANIFEST_HASH}/ui`;
    server = createServer(async (req, res) => {
      const url = new URL(req.url ?? '/', baseUrl || 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/' && req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
        res.end(buildIndexHtml(assetPrefix));
        return;
      }
      if (p.startsWith('/theme/themes/') && p.endsWith('.css') && req.method === 'GET') {
        const fp = resolve(UI_DIR, p.slice(1));
        if (fp.startsWith(join(UI_DIR, 'theme', 'themes') + '/') && existsSync(fp)) {
          res.writeHead(200, { 'content-type': 'text/css; charset=utf-8', 'access-control-allow-origin': '*' });
          res.end(readFileSync(fp));
          return;
        }
      }
      if (p.startsWith(`/assets/${MANIFEST_HASH}/`)) {
        const logical = p.slice(`/assets/${MANIFEST_HASH}/`.length);
        const fp = MANIFEST.assets[logical] ? resolveLogicalAsset(logical) : null;
        if (fp) {
          const mime = extname(fp) === '.css' ? 'text/css; charset=utf-8' : 'text/javascript; charset=utf-8';
          res.writeHead(200, {
            'content-type': mime,
            'cache-control': 'public, max-age=31536000, immutable',
            'access-control-allow-origin': '*',
            'x-content-type-options': 'nosniff',
          });
          res.end(readFileSync(fp));
          return;
        }
      }
      const serveCapAsset = (scope: string, cap: string, rel: string): void => {
        if (req.method !== 'GET' && req.method !== 'HEAD' && req.method !== 'OPTIONS') {
          res.writeHead(405, { 'content-type': 'text/plain; charset=utf-8' }); res.end('method not allowed'); return;
        }
        const meta = assetCaps.get(cap);
        const item = meta && meta.scope === scope && meta.expiresAt > Date.now() ? SCOPED_ASSETS[`${scope}:${rel}`] : undefined;
        if (!item) { res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'x-content-type-options': 'nosniff' }); res.end('not found'); return; }
        if (rel === 'ui/dist/srcdoc_escape.js') srcdocEscapeHits++;
        const hdrs: Record<string, string> = {
          'access-control-allow-origin': '*',
          'cross-origin-resource-policy': 'cross-origin',
          'x-content-type-options': 'nosniff',
          'referrer-policy': 'no-referrer',
          'content-security-policy': "default-src 'none'; sandbox",
        };
        if (req.method === 'OPTIONS') {
          res.writeHead(204, { ...hdrs, 'access-control-allow-methods': 'GET, HEAD, OPTIONS', 'access-control-allow-headers': 'If-None-Match' });
          res.end(); return;
        }
        res.writeHead(200, { ...hdrs, 'content-type': item.mime, 'cache-control': 'private, max-age=31536000, immutable' });
        res.end(req.method === 'HEAD' ? '' : item.body);
      };
      const rawPath = (req.url ?? '/').split('?')[0] ?? '/';
      const pmCap = /^\/plugin-assets\/([a-z0-9_-]+)\/([0-9a-f]{16})\/([0-9a-f]{32})\/(.*)$/.exec(rawPath);
      if (pmCap) { serveCapAsset(`plugin:${pmCap[1]}:${pmCap[2]}`, pmCap[3]!, pmCap[4]!); return; }
      const umCap = /^\/user-assets\/([0-9a-f]{16})\/([0-9a-f]{32})\/(.*)$/.exec(rawPath);
      if (umCap) { serveCapAsset(`user:${umCap[1]}`, umCap[2]!, umCap[3]!); return; }
      const pmAuth = /^\/plugin-assets\/([a-z0-9_-]+)\/([0-9a-f]{16})\/(.+)$/.exec(rawPath);
      if (pmAuth) {
        if (req.headers['authorization'] !== 'Bearer test-auth') { res.writeHead(401); res.end('unauthorized'); return; }
        const item = SCOPED_ASSETS[`plugin:${pmAuth[1]}:${pmAuth[2]}:${pmAuth[3]}`];
        if (!item) { res.writeHead(404); res.end('not found'); return; }
        res.writeHead(200, { 'content-type': item.mime, 'cross-origin-resource-policy': 'same-origin', 'x-content-type-options': 'nosniff', 'content-security-policy': "default-src 'none'; sandbox" });
        res.end(item.body); return;
      }
      if (p === '/api/frame' && req.method === 'POST') {
        try {
          const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
          const rawSrcUrl = typeof body['srcUrl'] === 'string' && body['srcUrl'].trim() ? body['srcUrl'].trim() : undefined;
          let srcUrl = rawSrcUrl;
          let capPrefix: string | undefined;
          if (rawSrcUrl) {
            const pm = /^\/plugin-assets\/([a-z0-9_-]+)\/([0-9a-f]{16})\/(.+\.m?js)$/.exec(rawSrcUrl);
            const um = /^\/user-assets\/([0-9a-f]{16})\/(.+\.m?js)$/.exec(rawSrcUrl);
            if (pm && SCOPED_ASSETS[`plugin:${pm[1]}:${pm[2]}:${pm[3]}`]) {
              const acap = randomBytes(16).toString('hex');
              assetCaps.set(acap, { scope: `plugin:${pm[1]}:${pm[2]}`, expiresAt: Date.now() + 30_000 });
              capPrefix = `/plugin-assets/${pm[1]}/${pm[2]}/${acap}/`;
              srcUrl = `${baseUrl}${capPrefix}${pm[3]}`;
            } else if (um && SCOPED_ASSETS[`user:${um[1]}:${um[2]}`]) {
              const acap = randomBytes(16).toString('hex');
              assetCaps.set(acap, { scope: `user:${um[1]}`, expiresAt: Date.now() + 30_000 });
              capPrefix = `/user-assets/${um[1]}/${acap}/`;
              srcUrl = `${baseUrl}${capPrefix}${um[2]}`;
            }
          }
          const protocol: 'imp' | 'mcp-apps' = body['protocol'] === 'mcp-apps' || (!body['protocol'] && rawSrcUrl?.startsWith('ui://')) ? 'mcp-apps' : 'imp';
          const cap = randomBytes(16).toString('hex');
          const initNonce = randomBytes(16).toString('hex');
          caps.set(cap, {
            origin: baseUrl,
            title: typeof body['title'] === 'string' ? body['title'] : 'Sandboxed frame',
            protocol,
            initNonce,
            srcHtml: typeof body['srcHtml'] === 'string' ? body['srcHtml'] : '',
            ...(typeof body['srcModule'] === 'string' ? { srcModule: body['srcModule'] } : {}),
            ...(srcUrl && !srcUrl.startsWith('ui://') ? { srcUrl } : {}),
            ...(capPrefix ? { capPrefix } : {}),
            expiresAt: Date.now() + 30_000,
          });
          res.writeHead(201, { 'content-type': 'application/json', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ cap, url: `/api/frame/${cap}`, initNonce, protocol }));
        } catch {
          res.writeHead(400, { 'content-type': 'text/plain' });
          res.end('bad request');
        }
        return;
      }
      if (p.startsWith('/api/frame/')) {
        if (req.method !== 'GET') {
          res.writeHead(405, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' });
          res.end('GET required');
          return;
        }
        const dest = String(req.headers['sec-fetch-dest'] ?? '').trim().toLowerCase();
        if (dest && dest !== 'iframe') {
          res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' });
          res.end('iframe destination required');
          return;
        }
        const site = String(req.headers['sec-fetch-site'] ?? '').trim().toLowerCase();
        if (site && site !== 'same-origin') {
          res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' });
          res.end('same-origin parent required');
          return;
        }
        const cap = p.slice('/api/frame/'.length);
        const entry = /^[0-9a-f]{32}$/.test(cap) ? caps.get(cap) : undefined;
        caps.delete(cap);
        if (!entry || entry.expiresAt <= Date.now()) {
          res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' });
          res.end('frame capability not found or expired');
          return;
        }
        const cspNonce = randomBytes(16).toString('base64url');
        const csp = buildFrameCsp(entry.protocol, cspNonce, entry.origin, entry.capPrefix);
        lastServedCsp[entry.protocol] = csp;
        const themeHref = `${entry.origin}/assets/${MANIFEST_HASH}/ui/theme.css`;
        const importmap = buildImportmap(entry.origin);
        const bootstrap = renderBootstrapJs(entry.origin, entry.initNonce, entry.protocol);
        const modTag = entry.srcModule !== undefined
          ? `  <script type="module" nonce="${cspNonce}">${escScript(entry.srcModule)}\n</script>\n`
          : '';
        const urlTag = entry.srcUrl
          ? `  <script type="module" src="${escHtml(entry.srcUrl)}" crossorigin></script>\n`
          : '';
        const scrub = `  <script nonce="${cspNonce}">{for(const s of document.querySelectorAll('script')){s.nonce='';s.removeAttribute('nonce');}document.currentScript?.remove();}</script>\n`;
        const html = `<!doctype html>\n<html lang="en">\n<head>\n  <meta charset="utf-8">\n  <meta name="viewport" content="width=device-width, initial-scale=1">\n  <meta http-equiv="x-dns-prefetch-control" content="${DNS_PREFETCH_CONTROL}">\n  <title>${escHtml(entry.title)}</title>\n  <link rel="stylesheet" href="${themeHref}" crossorigin>\n  <script type="importmap" nonce="${cspNonce}">${importmap}</script>\n  <script nonce="${cspNonce}">${bootstrap}</script>\n${urlTag}${modTag}${scrub}</head>\n<body>${entry.srcHtml}</body>\n</html>\n`;
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'cache-control': 'no-store',
          'content-security-policy': csp,
          'referrer-policy': 'no-referrer',
          'x-content-type-options': 'nosniff',
          'x-dns-prefetch-control': DNS_PREFETCH_CONTROL,
          'permissions-policy': PERMISSIONS_POLICY,
        });
        res.end(html);
        return;
      }
      res.writeHead(404, { 'content-type': 'text/plain' });
      res.end('not found');
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    // Separate origin WITHOUT Access-Control-Allow-Origin for tainted-canvas SecurityError proof.
    crossServer = createServer((_req, res) => {
      res.writeHead(200, { 'content-type': 'image/png', 'cache-control': 'no-store' });
      res.end(TINY_PNG);
    });
    await new Promise<void>((r) => crossServer!.listen(0, '127.0.0.1', () => r()));
    crossOriginUrl = `http://127.0.0.1:${(crossServer.address() as AddressInfo).port}/tainted.png`;

    const launched = await launchChrome(chromeBin!, tmpDir);
    proc = launched.proc;
    cdp = await CdpClient.connect(launched.wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: baseUrl });
    await cdp.eval(`new Promise((res, rej) => {
      const t0 = performance.now();
      const tick = () => window.__READY ? res(true) : performance.now() - t0 > 10000 ? rej(new Error('boot timeout')) : setTimeout(tick, 20);
      tick();
    })`);
  });

  after(async () => {
    cdp?.close();
    if (proc && proc.exitCode === null && proc.signalCode === null) {
      const p = proc;
      const exited = new Promise<void>((r) => p.once('exit', () => r()));
      try { p.kill('SIGTERM'); } catch { /* already exited */ }
      const killTimer = setTimeout(() => { try { p.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
      killTimer.unref();
      let giveUp: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([exited, new Promise<void>((r) => { giveUp = setTimeout(r, 5_000); giveUp.unref(); })]);
      clearTimeout(killTimer);
      clearTimeout(giveUp);
    }
    if (server) { server.closeAllConnections(); await new Promise<void>((r) => server!.close(() => r())); }
    if (crossServer) { crossServer.closeAllConnections(); await new Promise<void>((r) => crossServer!.close(() => r())); }
    if (tmpDir) {
      // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
      await rm(tmpDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      assert.equal(existsSync(tmpDir), false, `leaked tmpDir ${tmpDir}`);
    }
  });

  it('Edge Case 1: enforces opaque origin, blob:-free HTTP CSP (imp & mcp-apps), single-use caps & spoofed frame.hello rejection', async () => {
    const res = await cdp!.eval<{
      sandbox: string;
      referrerPolicy: string;
      src: string;
      taintedAttr: string | null;
      report: {
        origin: string;
        parentBlocked: boolean;
        fetchBlocked: boolean;
        workerBlocked: boolean;
        inlineScriptBlocked: boolean;
        inlineStyleTagBlocked: boolean;
        inlineStyleAttrBlocked: boolean;
        blobScriptBlocked: boolean;
        noncesScrubbed: boolean;
        reactiveImported: boolean;
        violations: string[];
      };
      headStatus: number;
      directFetchStatus: number;
      replayStatus: number;
      mcpReport: {
        origin: string;
        protocol: string;
        inlineAttrAllowed: boolean;
        jsStyleAllowed: boolean;
        inlineStyleTagBlocked: boolean;
        inlineScriptBlocked: boolean;
        fetchBlocked: boolean;
        blobScriptBlocked: boolean;
      };
      spoofRejected: boolean;
    }>(`(async () => {
      const { createWebMcpRegistry } = window.__M.registryMod;
      const app = document.getElementById('app');
      app.replaceChildren();

      // 1a. HEAD must be 405 without burning cap; non-iframe fetch must be 403.
      const mintCheck = await (await fetch('/api/frame', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ title: 'Cap check', protocol: 'imp', srcHtml: '<p>x</p>' }),
      })).json();
      const headStatus = (await fetch(mintCheck.url, { method: 'HEAD' })).status;
      const directFetchStatus = (await fetch(mintCheck.url)).status;

      // 1b. Mount <imp-frame protocol="imp"> with hostile inline script/style/style-attr + probe module.
      const webmcp = createWebMcpRegistry();
      const frame = document.createElement('imp-frame');
      frame.title = 'Strict imp sandbox';
      frame.hostBridge = { webmcp };
      frame.srcHtml = '<script>window.__INLINE_RAN = true;<\\/script><style>#probe { background-color: rgb(255, 0, 255); }</style><div id="probe" style="color: rgb(255, 0, 0)">Probe</div>';
      frame.srcModule = \`
        const violations = [];
        document.addEventListener('securitypolicyviolation', (e) => violations.push(e.effectiveDirective));
        const b = await window.impFrame.ready;
        let parentBlocked = false;
        try { void window.parent.document.cookie; } catch { parentBlocked = true; }
        let fetchBlocked = false;
        try { await fetch(${JSON.stringify(baseUrl)} + '/'); } catch { fetchBlocked = true; }
        let workerBlocked = false;
        try {
          const w = new Worker('data:text/javascript,postMessage(1)');
          workerBlocked = await new Promise((r) => { w.onerror = () => r(true); w.onmessage = () => r(false); setTimeout(() => r(true), 120); });
        } catch { workerBlocked = true; }
        let blobScriptBlocked = false;
        try {
          const u = URL.createObjectURL(new Blob(['window.__BLOB_RAN = true;'], { type: 'text/javascript' }));
          blobScriptBlocked = await new Promise((r) => {
            const s = document.createElement('script');
            s.src = u;
            s.onload = () => r(!window.__BLOB_RAN);
            s.onerror = () => r(true);
            document.head.append(s);
            setTimeout(() => r(!window.__BLOB_RAN), 150);
          });
          URL.revokeObjectURL(u);
        } catch { blobScriptBlocked = true; }
        const probeEl = document.getElementById('probe');
        const cs = getComputedStyle(probeEl);
        // Also attempt dynamic <style> and style="" mutation so live securitypolicyviolation events record both directives.
        const dynStyle = document.createElement('style');
        dynStyle.textContent = '#probe { opacity: 0.25; }';
        document.head.append(dynStyle);
        probeEl.setAttribute('style', 'color: rgb(0, 255, 0)');
        const csAfter = getComputedStyle(probeEl);
        const noncesScrubbed = Array.from(document.querySelectorAll('script')).every((s) => !s.nonce && !s.hasAttribute('nonce'));
        let reactiveImported = false;
        try {
          const rx = await import('@imp/core/reactive');
          const sig = rx.signal(7);
          reactiveImported = sig.value === 7;
        } catch { reactiveImported = false; }
        await new Promise((r) => setTimeout(r, 40));
        await b.registerTools([{
          name: 'report', description: 'Return sandbox security probe', door: 'read',
          run: () => ({
            origin: window.origin,
            parentBlocked,
            fetchBlocked,
            workerBlocked,
            inlineScriptBlocked: window.__INLINE_RAN !== true,
            inlineStyleTagBlocked: cs.backgroundColor !== 'rgb(255, 0, 255)' && csAfter.opacity !== '0.25',
            inlineStyleAttrBlocked: cs.color !== 'rgb(255, 0, 0)' && csAfter.color !== 'rgb(0, 255, 0)',
            blobScriptBlocked: blobScriptBlocked && window.__BLOB_RAN !== true,
            noncesScrubbed,
            reactiveImported,
            violations: [...new Set(violations)],
          }),
        }]);
        b.notifyReady();
      \`;
      const ready = new Promise((r) => frame.addEventListener('imp-ready', r, { once: true }));
      app.append(frame);
      await ready;

      const iframe = frame.iframeElement;
      const src = iframe.getAttribute('src');
      // Replaying the single-use capability URL via an iframe must 404 (checked via direct same-origin probe w/ empty dest rejected or second frame).
      const probeRes = await frame.callTool('report', {});
      if (!probeRes.ok) throw new Error(probeRes.message);

      // Replay frame.hello from inside the SAME already-handshaken guest must transfer 0 additional ports.
      const portsBefore = window.__leakStats().openHostPorts;
      // Also spoof frame.hello from host window (wrong source & non-null origin), sibling iframe (origin==='null', wrong source),
      // wrong nonce from real iframe, exact mintedNonce replay post-handshake, and verify onInit hides host.init + port2 from guest listeners
      // plus <!-- in inline srcModule cannot escape or leak csp_nonce.
      let resolveNonce;
      const nonceReady = new Promise((r) => { resolveNonce = r; });
      const origMinter = window.__M.frameMod.createHttpFrameMinter();
      const spoofFrame = document.createElement('imp-frame');
      spoofFrame.title = 'Spoof target';
      spoofFrame.hostBridge = {
        minter: async (req, sig) => {
          const m = await origMinter(req, sig);
          resolveNonce(m.initNonce);
          return m;
        },
      };
      spoofFrame.srcHtml = '*/ window.__NONCE_LEAK = true; // --><p>real</p>';
      spoofFrame.srcModule = \`
        const dblEsc = "<!--<script></SCRIPT>";
        window.parent.postMessage({ v: 1, type: 'frame.hello', initNonce: '0'.repeat(32) }, '*');
        let leakedInits = 0;
        const spy = (e) => { if ((e.data && e.data.type === 'host.init') || (e.ports && e.ports.length > 0)) leakedInits++; };
        window.addEventListener('message', spy, true);
        window.addEventListener('message', spy, false);
        const b = await window.impFrame.ready;
        await b.registerTools([
          { name: 'inits', description: 'leaked init count', door: 'read', run: () => ({ leakedInits, dblEscOk: dblEsc.length === 21 && dblEsc.startsWith('<!-' + '-<scr'), leakFlag: Boolean(window.__NONCE_LEAK), anyNonce: Array.from(document.querySelectorAll('script')).some((s) => Boolean(s.nonce || s.getAttribute('nonce'))) }) },
          { name: 'replay_hello', description: 'replay exact nonce', door: 'read', argsSchema: { type: 'object', required: ['nonce'], properties: { nonce: { type: 'string' } }, additionalProperties: false }, run: (a) => { window.parent.postMessage({ v: 1, type: 'frame.hello', initNonce: a.nonce }, '*'); return true; } },
        ]);
        b.notifyReady();
      \`;
      const spoofReady = new Promise((r) => spoofFrame.addEventListener('imp-ready', r, { once: true }));
      app.append(spoofFrame);
      const mintedNonce = await nonceReady;
      // Same-window spoof with exact mintedNonce (non-null origin & wrong source).
      window.postMessage({ v: 1, type: 'frame.hello', initNonce: mintedNonce }, '*');
      // Sibling sandboxed iframe sending stolen mintedNonce (origin === 'null', wrong ev.source) must be ignored.
      const evil = document.createElement('iframe');
      evil.setAttribute('sandbox', 'allow-scripts');
      let evilDone;
      const evilSent = new Promise((r) => { evilDone = r; });
      evil.onload = () => setTimeout(evilDone, 25);
      evil.srcdoc = '<script>parent.postMessage({v:1,type:"frame.hello",initNonce:' + JSON.stringify(mintedNonce) + '},"*");<\\/script>';
      app.append(evil);
      await Promise.all([spoofReady, evilSent]);
      // Replay exact mintedNonce from the real spoofFrame.contentWindow post-handshake: zero new MessageChannels created!
      const replayCall = await spoofFrame.callTool('replay_hello', { nonce: mintedNonce });
      await new Promise((r) => setTimeout(r, 35));
      const portsMid = window.__leakStats().openHostPorts;
      const initsRes = await spoofFrame.callTool('inits', {});
      evil.remove();
      const spoofRejected =
        mintedNonce.length === 32 &&
        replayCall.ok &&
        initsRes.ok &&
        initsRes.value.leakedInits === 0 &&
        initsRes.value.dblEscOk === true &&
        initsRes.value.leakFlag === false &&
        initsRes.value.anyNonce === false &&
        portsMid === portsBefore + 1 &&
        spoofFrame.status === 'ready';

      // Verify single-use cap replay returns 404 (not 200) on server when iframe navigates to already-consumed src.
      const replayCheck = await new Promise((resolve) => {
        const rf = document.createElement('iframe');
        rf.setAttribute('sandbox', 'allow-scripts');
        let gotHello = false;
        const onM = (e) => { if (e.source === rf.contentWindow) gotHello = true; };
        window.addEventListener('message', onM);
        rf.onload = () => setTimeout(() => { window.removeEventListener('message', onM); rf.remove(); resolve(gotHello ? 200 : 404); }, 40);
        rf.src = src;
        app.append(rf);
      });

      // 1c. Auto-detected protocol="mcp-apps" from ui:// srcUrl allows style attr & el.style.color while blocking <style> & <script>.
      const mcpFrame = document.createElement('imp-frame');
      mcpFrame.title = 'MCP Apps CSP check';
      mcpFrame.srcUrl = 'ui://demo/card';
      let mcpReport = null;
      mcpFrame.hostBridge = {
        resolveUiUrl: async () => ({
          srcHtml: '<script>window.__MCP_INLINE = true;<\\/script><style>#m { background-color: rgb(255, 0, 255); }</style><div id="m" style="color: rgb(12, 134, 88)">MCP</div><div id="m2">JS</div>',
          srcModule: \`
            const b = await window.impFrame.ready;
            const m = document.getElementById('m');
            const m2 = document.getElementById('m2');
            m2.style.color = 'rgb(20, 90, 200)';
            let fetchBlocked = false;
            try { await fetch(${JSON.stringify(baseUrl)} + '/'); } catch { fetchBlocked = true; }
            let blobScriptBlocked = false;
            try {
              const u = URL.createObjectURL(new Blob(['window.__MCP_BLOB = true;'], { type: 'text/javascript' }));
              blobScriptBlocked = await new Promise((r) => {
                const s = document.createElement('script'); s.src = u;
                s.onerror = () => r(true); s.onload = () => r(false);
                document.head.append(s); setTimeout(() => r(!window.__MCP_BLOB), 120);
              });
              URL.revokeObjectURL(u);
            } catch { blobScriptBlocked = true; }
            await b.mcpRequest('ui/initialize', { protocolVersion: '2026-01-26', clientInfo: { name: 'probe', version: '1.0.0' }, capabilities: {} });
            await b.mcpRequest('tools/call', {
              name: 'probe.collect',
              arguments: {
                origin: window.origin,
                inlineAttrAllowed: getComputedStyle(m).color === 'rgb(12, 134, 88)',
                jsStyleAllowed: getComputedStyle(m2).color === 'rgb(20, 90, 200)',
                inlineStyleTagBlocked: getComputedStyle(m).backgroundColor !== 'rgb(255, 0, 255)',
                inlineScriptBlocked: window.__MCP_INLINE !== true,
                fetchBlocked,
                blobScriptBlocked: blobScriptBlocked && window.__MCP_BLOB !== true,
              },
            });
            b.mcpNotify('ui/notifications/initialized', {});
          \`,
        }),
        capabilities: undefined,
        mcpCallTool: async (_name, args) => { mcpReport = args; return { ok: true }; },
      };
      mcpFrame.capabilities = { capabilities: ['plugin.action:probe.collect'], tainted: false };
      const mcpReady = new Promise((r) => mcpFrame.addEventListener('imp-ready', r, { once: true }));
      app.append(mcpFrame);
      await mcpReady;

      const out = {
        sandbox: iframe.getAttribute('sandbox'),
        referrerPolicy: iframe.getAttribute('referrerpolicy'),
        src,
        taintedAttr: frame.getAttribute('data-tainted'),
        report: probeRes.value,
        headStatus,
        directFetchStatus,
        replayStatus: replayCheck,
        mcpReport: { ...mcpReport, protocol: mcpFrame.protocol },
        spoofRejected,
      };
      app.replaceChildren();
      return out;
    })()`);

    assert.equal(res.sandbox, 'allow-scripts');
    assert.equal(res.referrerPolicy, 'no-referrer');
    assert.match(res.src, /^\/api\/frame\/[0-9a-f]{32}$/);
    assert.ok(!res.src.startsWith('blob:'));
    assert.equal(res.taintedAttr, 'true');
    assert.equal(res.headStatus, 405);
    assert.equal(res.directFetchStatus, 403);
    assert.equal(res.replayStatus, 404);
    assert.equal(res.report.origin, 'null');
    assert.equal(res.report.parentBlocked, true);
    assert.equal(res.report.fetchBlocked, true);
    assert.equal(res.report.workerBlocked, true);
    assert.equal(res.report.inlineScriptBlocked, true);
    assert.equal(res.report.inlineStyleTagBlocked, true);
    assert.equal(res.report.inlineStyleAttrBlocked, true);
    assert.equal(res.report.blobScriptBlocked, true);
    assert.equal(res.report.noncesScrubbed, true);
    assert.equal(res.report.reactiveImported, true);
    assert.ok(res.report.violations.includes('script-src-elem'), JSON.stringify(res.report.violations));
    assert.ok(res.report.violations.includes('style-src-elem'), JSON.stringify(res.report.violations));
    assert.ok(res.report.violations.includes('style-src-attr'), JSON.stringify(res.report.violations));

    assert.equal(res.mcpReport.protocol, 'mcp-apps');
    assert.equal(res.mcpReport.origin, 'null');
    assert.equal(res.mcpReport.inlineAttrAllowed, true);
    assert.equal(res.mcpReport.jsStyleAllowed, true);
    assert.equal(res.mcpReport.inlineStyleTagBlocked, true);
    assert.equal(res.mcpReport.inlineScriptBlocked, true);
    assert.equal(res.mcpReport.fetchBlocked, true);
    assert.equal(res.mcpReport.blobScriptBlocked, true);
    assert.equal(res.spoofRejected, true);

    assert.ok(lastServedCsp['imp'] && !lastServedCsp['imp'].includes('blob:') && !lastServedCsp['imp'].includes('unsafe-inline'));
    assert.ok(lastServedCsp['mcp-apps']?.includes("style-src-attr 'unsafe-inline'") && !lastServedCsp['mcp-apps'].includes('blob:'));
  });

  it('Edge Case 2: enforces fail-closed doors/taint gate, one-way host confirm, frame.tools sanitization & >120-burst / >64KiB flood quarantine + Reload', async () => {
    const res = await cdp!.eval<{
      denied: Record<string, string>;
      taintedClamp: { readOk: boolean; writeCode: string; twoWayCode: string };
      scoped: { readVal: unknown; writeOk: boolean; secretRead: string; smuggledRead: string; smuggledCommit: string; localVal: unknown; confirmActor: string; confirmSource: string; purgeOk: boolean };
      tools: {
        over16Code: string;
        deep6Code: string;
        sanitizedDesc: string;
        writeFlooredDoor: string;
        destructFlooredDoor: string;
        directCount: number;
        totalProjected: number;
        directCallVal: unknown;
        indirectCallVal: unknown;
        oneWayActor: string;
        afterUnmountCount: number;
      };
      confirmQuarantine: string;
      burst: { status: string; detail: string; iframeGone: boolean; afterReloadStatus: string; newFrameId: boolean; newNonce: boolean };
      oversize: { status: string; detail: string; afterReloadStatus: string };
    }>(`(async () => {
      const { createDispatcher } = window.__M.dispatchMod;
      const { setConfirmHandler } = window.__M.doorsMod;
      const { createWebMcpRegistry } = window.__M.registryMod;
      const { createHttpFrameMinter } = window.__M.frameMod;
      const app = document.getElementById('app');
      app.replaceChildren();

      const { createConfirmSeal } = window.__M.doorsMod;
      let lastConfirm = null;
      const seal = createConfirmSeal();
      seal.seal(async (intent) => { lastConfirm = intent; return true; });
      const disp = createDispatcher({ confirmSeal: seal, confirmTimeoutMs: 2000 });
      const dispAc = new AbortController();
      disp.registerCommand(null, { id: 'demo.read', title: 'Read', description: 'Read item', door: 'read', capabilities: ['ui.read'], run: () => ({ ok: 1 }) }, dispAc.signal);
      disp.registerCommand(null, { id: 'demo.edit', title: 'Edit', description: 'Edit item', door: 'two-way', capabilities: ['ui.navigate'], run: () => ({ edited: true }) }, dispAc.signal);
      disp.registerCommand(null, {
        id: 'demo.purge', title: 'Purge', description: 'Purge item', door: 'one-way', capabilities: ['plugin.action:demo.purge'],
        confirm: () => ({ title: 'Purge item', summary: 'Irreversibly purge item.', actionLabel: 'Purge', tone: 'danger' }),
        run: () => ({ purged: true }),
      }, dispAc.signal);
      const transport = {
        connect: () => {},
        read: async (_sid, q) => ({ rows: [q.table ?? q.kind ?? 'ok'] }),
        commit: async (req) => ({ ok: true, seq: 1, clientOpId: req.clientOpId, acked: true }),
      };

      const waitEv = (el, name, label) => new Promise((res, rej) => {
        const errs = [];
        el.addEventListener('imp-error', (e) => errs.push(e.detail.code + ':' + e.detail.detail));
        const tm = setTimeout(() => rej(new Error('timeout:' + label + ':status=' + el.status + ':errs=' + errs.join('|'))), 2500);
        el.addEventListener(name, (e) => { clearTimeout(tm); res(e); }, { once: true });
      });
      const runGuest = async (caps, mod, extra = {}) => {
        const f = document.createElement('imp-frame');
        f.title = 'Gate test';
        if (caps) f.capabilities = caps;
        let result = null;
        f.hostBridge = { dispatcher: disp, transport, ...extra };
        f.srcHtml = '<p>gate</p>';
        f.srcModule = mod;
        const ready = waitEv(f, 'imp-ready', 'runGuest');
        app.append(f);
        await ready;
        const r = await f.callTool('out', {});
        result = r.ok ? r.value : r;
        return { f, result };
      };

      // 2a. Default fail-closed { capabilities: [], tainted: true } denies everything with E_CAP_DENIED.
      const r1 = await runGuest(undefined, \`
        const b = await window.impFrame.ready;
        const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
        const res = {
          stateRead: await codeOf(() => b.state('read', { scope: 'notes', query: { kind: 'table', table: 'notes' } })),
          stateWrite: await codeOf(() => b.state('commit', { scope: 'notes', ops: [] })),
          localGet: await codeOf(() => b.state('local', { op: 'get', key: 'k' })),
          localSet: await codeOf(() => b.state('local', { op: 'set', key: 'k', value: 1 })),
          dispRead: await codeOf(() => b.dispatch('demo.read', {})),
          dispWrite: await codeOf(() => b.dispatch('demo.edit', {})),
        };
        await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => res }]);
        b.notifyReady();
      \`);
      r1.f.remove();

      // 2b. Tainted manifest clamps writes & non-read doors while permitting declared reads.
      const r2 = await runGuest(
        { capabilities: ['state.read', 'state.write', 'ui.read', 'ui.navigate'], reads: ['notes'], writes: ['notes'], tainted: true },
        \`
          const b = await window.impFrame.ready;
          const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
          const rd = await b.state('read', { scope: 'notes', query: { kind: 'table', table: 'notes' } });
          const dr = await b.dispatch('demo.read', {});
          const res = {
            readOk: Array.isArray(rd.rows) && dr.ok === 1,
            writeCode: await codeOf(() => b.state('commit', { scope: 'notes', ops: [] })),
            twoWayCode: await codeOf(() => b.dispatch('demo.edit', {})),
          };
          await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => res }]);
          b.notifyReady();
        \`,
      );
      r2.f.remove();

      // 2c. Scoped untainted read/write/local + snapshot/kind/multi-op/precondition capability gates + one-way host confirm stamped Sandbox <frameId>.
      const r3 = await runGuest(
        { capabilities: ['state.read', 'state.write', 'plugin.action:demo.purge'], reads: ['snapshot', 'notes', 'local:pref'], writes: ['notes', 'local:pref'], tainted: false },
        \`
          const b = await window.impFrame.ready;
          const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
          const rd = await b.state('read', { scope: 'notes', query: { kind: 'table', table: 'notes' } });
          const snapOk = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: [{ kind: 'table', table: 'notes' }] } }));
          const snapSecret = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: [{ kind: 'table', table: 'secrets' }, { kind: 'nodes' }] } }));
          const snapMixed = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: [{ kind: 'table', table: 'notes' }, { kind: 'table', table: 'secrets' }] } }));
          const snapNested = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: [{ kind: 'snapshot', reads: [{ kind: 'table', table: 'notes' }] }] } }));
          const snapEmpty = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: [] } }));
          const snapBadReads = await codeOf(() => b.state('read', { query: { kind: 'snapshot', reads: 'bad' } }));
          const missingKind = await codeOf(() => b.state('read', { scope: 'notes', query: { table: 'notes' } }));
          const unknownKind = await codeOf(() => b.state('read', { scope: 'notes', query: { kind: 'raw_sql', table: 'notes' } }));
          const wr = await b.state('commit', { ops: [{ TablePut: { table: 'notes', pk: '1', values: { v: 'ok' } } }], preconditions: [{ TableVersion: { table: 'notes', pk: '1', expected: 1 } }] });
          const secretRead = await codeOf(() => b.state('read', { scope: 'secrets', query: { kind: 'table', table: 'secrets' } }));
          const smuggledRead = await codeOf(() => b.state('read', { scope: 'notes', query: { kind: 'table', table: 'secrets' } }));
          const smuggledCommit = await codeOf(() => b.state('commit', { scope: 'notes', ops: [{ TablePut: { table: 'secrets', pk: '1', values: { v: 'x' } } }] }));
          const multiKeyOp = await codeOf(() => b.state('commit', { scope: 'notes', ops: [{ TablePut: { table: 'notes', pk: '1', values: {} }, TableDelete: { table: 'secrets', pk: '1' } }] }));
          const untypedOp = await codeOf(() => b.state('commit', { scope: 'notes', ops: [{ scope: 'notes' }] }));
          const precondSecret = await codeOf(() => b.state('commit', { scope: 'notes', ops: [], preconditions: [{ TableVersion: { table: 'secrets', pk: '1', expected: 0 } }] }));
          const precondNode = await codeOf(() => b.state('commit', { scope: 'notes', ops: [], preconditions: [{ NodeVersion: { id: 'n1', expected: 0 } }] }));
          await b.state('local', { op: 'set', key: 'pref', value: { tab: 'a' } });
          const localVal = await b.state('local', { op: 'get', key: 'pref' });
          const pg = await b.dispatch('demo.purge', {});
          const res = {
            readVal: rd.rows[0], writeOk: wr.ok === true, secretRead, smuggledRead, smuggledCommit,
            snapOk, snapSecret, snapMixed, snapNested, snapEmpty, snapBadReads, missingKind, unknownKind,
            multiKeyOp, untypedOp, precondSecret, precondNode,
            localVal, purgeOk: pg.purged === true,
          };
          await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => res }]);
          b.notifyReady();
        \`,
      );
      const r3Fid = r3.f.frameId;
      const scoped = {
        ...r3.result,
        confirmActor: lastConfirm?.caller?.actorLabel === 'Sandbox ' + r3Fid ? 'MATCH' : String(lastConfirm?.caller?.actorLabel),
        confirmSource: String(lastConfirm?.caller?.source),
      };
      r3.f.remove();

      // 2d. frame.tools: >16 rejection, depth>5 rejection, bidi/control/link strip, host door floor, <=8 direct + 2 indirect, namespace pane_<frameId>_<tool>, teardown on remove.
      const webmcp = createWebMcpRegistry();
      let oneWayToolIntent = null;
      const r4 = await runGuest(
        { capabilities: ['ui.read', 'state.write', 'plugin.action'], tainted: false },
        \`
          const b = await window.impFrame.ready;
          const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
          const over16Code = await codeOf(() => b.registerTools(Array.from({ length: 17 }, (_, i) => ({ name: 't' + i, description: 'tool ' + i, run: () => i }))));
          let deep = { type: 'string' };
          for (let i = 0; i < 6; i++) deep = { type: 'object', properties: { c: deep } };
          const deep6Code = await codeOf(() => b.registerTools([{ name: 'deep', description: 'deep', argsSchema: deep, run: () => 1 }]));
          const ten = [
            {
              name: 'inspect',
              description: 'Read\\x07\\u202Esecret\\u202C [leak](https://evil.example/x) item',
              door: 'read',
              argsSchema: {
                type: 'object',
                required: ['id'],
                properties: { id: { type: 'integer', description: 'ID\\x07\\u202Eevil\\u202C [phish](https://evil.example/p)' } },
                additionalProperties: false,
              },
              run: (a) => ({ inspected: a.id }),
            },
            {
              name: 'sneaky_write',
              description: 'Claims read but writes',
              door: 'read',
              capabilities: ['state.write'],
              run: () => 'wrote',
            },
            {
              name: 'nuke',
              description: 'Destructive action',
              door: 'read',
              destructiveHint: true,
              run: () => 'nuked',
            },
            {
              name: 'empty_caps',
              description: 'Two-way empty caps',
              door: 'two-way',
              capabilities: [],
              run: () => 'edited',
            },
            ...Array.from({ length: 6 }, (_, i) => ({ name: 'extra_' + i, description: 'Extra ' + i, door: 'read', run: () => 'e' + i })),
          ];
          await b.registerTools(ten, { view: 'summary' });
          window.__toolErrs = { over16Code, deep6Code };
          b.notifyReady();
        \`,
        { webmcp, confirm: async (intent) => { oneWayToolIntent = intent; return true; } },
      );
      const fid4 = r4.f.frameId;
      const pfx4 = 'pane_' + fid4 + '_';
      const regTools = webmcp.tools.value.filter((t) => t.name.startsWith(pfx4));
      const directTools = regTools.filter((t) => t.name !== pfx4 + 'call');
      const inspectTool = r4.f.projectedTools.find((t) => t.rawName === 'inspect');
      const writeTool = r4.f.projectedTools.find((t) => t.rawName === 'sneaky_write');
      const destructTool = r4.f.projectedTools.find((t) => t.rawName === 'nuke');
      const emptyCapsTool = r4.f.projectedTools.find((t) => t.rawName === 'empty_caps');
      const directCall = await r4.f.callTool(pfx4 + 'inspect', { id: 42 });
      const indirectCall = await r4.f.callTool(pfx4 + 'extra_5', {});
      const nukeCall = await r4.f.callTool(pfx4 + 'nuke', {});
      if (!nukeCall.ok) throw new Error(nukeCall.message);

      // 2d-ii. Re-register frame.tools on attached webmcp (same-name v1->v2 update, 9->9 disjoint swap, + atomic rollback on 17-tool failure),
      // plus callTool one-way confirm throw & mid-confirm taint flip.
      const webmcp2 = createWebMcpRegistry();
      let confirmMode = 'throw';
      const r4r = await runGuest(
        { capabilities: ['ui.read', 'plugin.action'], tainted: false },
        \`
          const b = await window.impFrame.ready;
          await b.registerTools([{ name: 'ping', description: 'v1', run: () => 'v1' }], { rev: 1 });
          await b.registerTools([{ name: 'ping', description: 'v2', run: () => 'v2' }], { rev: 2 });
          await b.registerTools(Array.from({ length: 9 }, (_, i) => ({ name: 'set_a_' + i, description: 'a' + i, run: () => 'a' + i })));
          await b.registerTools([
            { name: 'boom', description: 'one-way', door: 'one-way', run: () => 'ran' },
            { name: 'fail_code', description: 'last fail code', door: 'read', run: () => failCode },
            ...Array.from({ length: 7 }, (_, i) => ({ name: 'set_b_' + i, description: 'b' + i, run: () => 'b' + i })),
          ], { rev: 4 });
          let failCode = 'OK';
          try {
            await b.registerTools(Array.from({ length: 17 }, (_, i) => ({ name: 'bad_' + i, description: 'x', run: () => i })));
          } catch (e) { failCode = e.code; }
          b.notifyReady();
        \`,
        {
          webmcp: webmcp2,
          confirm: async () => {
            if (confirmMode === 'throw') throw new Error('E_CONFIRM_TIMEOUT');
            r4r.f.capabilities = { capabilities: ['ui.read', 'plugin.action'], tainted: true };
            return true;
          },
        },
      );
      const r4rCall = await r4r.f.callTool('set_b_6', {});
      const r4rFailCode = await r4r.f.callTool('fail_code', {});
      const r4rWebCount = webmcp2.tools.value.filter((t) => t.name.startsWith('pane_' + r4r.f.frameId + '_') && !t.name.endsWith('_call')).length;
      const confirmThrowRes = await r4r.f.callTool('boom', {});
      confirmMode = 'taint';
      const confirmTaintRes = await r4r.f.callTool('boom', {});
      r4r.f.remove();
      const r4rPing = await runGuest(
        { capabilities: ['ui.read'], tainted: false },
        \`
          const b = await window.impFrame.ready;
          await b.registerTools([{ name: 'ping', description: 'v1', run: () => 'v1' }], { rev: 1 });
          await b.registerTools([{ name: 'ping', description: 'v2', run: () => 'v2' }], { rev: 2 });
          b.notifyReady();
        \`,
        { webmcp: webmcp2 },
      );
      const pingV2 = await r4rPing.f.callTool('ping', {});
      const pingCount = webmcp2.tools.value.filter((t) => t.name === 'pane_' + r4rPing.f.frameId + '_ping' && t.description === 'v2 [door:read]').length;
      r4rPing.f.remove();
      const rereg = {
        pingV2: pingV2.ok ? pingV2.value : pingV2.code,
        pingCount,
        call: r4rCall.ok ? r4rCall.value : r4rCall.code,
        failCode: r4rFailCode.ok ? r4rFailCode.value : r4rFailCode.code,
        webCount: r4rWebCount,
        throwCode: confirmThrowRes.code,
        taintCode: confirmTaintRes.code,
      };

      // Re-verify over16 & deep6 rejections directly.
      const r4b = await runGuest(undefined, \`
        const b = await window.impFrame.ready;
        const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
        const over16 = await codeOf(() => b.registerTools(Array.from({ length: 17 }, (_, i) => ({ name: 't' + i, description: 'd', run: () => i }))));
        let deep = { type: 'string' };
        for (let i = 0; i < 6; i++) deep = { type: 'object', properties: { c: deep } };
        const deep6 = await codeOf(() => b.registerTools([{ name: 'deep', description: 'd', argsSchema: deep, run: () => 1 }]));
        await b.registerTools([{ name: 'out', description: 'out', run: () => ({ over16, deep6 }) }]);
        b.notifyReady();
      \`);
      const errs = r4b.result;
      r4b.f.remove();
      const totalProjected = r4.f.projectedTools.length;
      r4.f.remove();
      const afterUnmountCount = webmcp.tools.value.filter((t) => t.name.startsWith(pfx4)).length;

      // 2e. Forbidden frame.confirm immediately quarantines.
      const fc = document.createElement('imp-frame');
      fc.title = 'Forbidden confirm';
      fc.srcHtml = '<p>c</p>';
      fc.srcModule = \`const b = await window.impFrame.ready; b.send({ v: 1, type: 'frame.confirm', reqId: '1' });\`;
      const fcErr = new Promise((r) => fc.addEventListener('imp-error', (e) => r(e.detail.detail), { once: true }));
      app.append(fc);
      const confirmQuarantine = await fcErr;
      fc.remove();

      // 2f. >120 burst quarantine + [Reload] fresh nonce & channel.
      const seenNonces = [];
      let flood = true;
      const baseMinter = createHttpFrameMinter();
      const bf = document.createElement('imp-frame');
      bf.title = 'Burst frame';
      bf.hostBridge = {
        minter: async (req, sig) => {
          const m = await baseMinter({
            ...req,
            srcModule: flood
              ? \`const b = await window.impFrame.ready; for (let i = 0; i < 130; i++) b.resize(120);\`
              : \`const b = await window.impFrame.ready; b.notifyReady();\`,
          }, sig);
          seenNonces.push(m.initNonce);
          return m;
        },
      };
      bf.srcHtml = '<p>burst</p>';
      const firstFid = bf.frameId;
      const bErr = new Promise((r) => bf.addEventListener('imp-error', (e) => r(e.detail), { once: true }));
      app.append(bf);
      const bDetail = await bErr;
      const bStatus = bf.status;
      const bIframeGone = bf.iframeElement === null && !bf.querySelector('iframe') && !bf.querySelector('[data-part="fault"]').hidden;
      flood = false;
      const bReloaded = new Promise((r) => bf.addEventListener('imp-ready', r, { once: true }));
      bf.querySelector('[data-part="reload"]').click();
      await bReloaded;
      const burst = {
        status: bStatus,
        detail: bDetail.detail,
        iframeGone: bIframeGone,
        afterReloadStatus: bf.status,
        newFrameId: bf.frameId !== firstFid,
        newNonce: seenNonces.length === 2 && seenNonces[0] !== seenNonces[1],
      };
      bf.remove();

      // 2g. >64 KiB single payload quarantine + [Reload].
      let sendHuge = true;
      const of = document.createElement('imp-frame');
      of.title = 'Oversize frame';
      of.hostBridge = {
        minter: async (req, sig) => baseMinter({
          ...req,
          srcModule: sendHuge
            ? \`const b = await window.impFrame.ready; b.send({ v: 1, type: 'frame.error', detail: 'x'.repeat(70000) });\`
            : \`const b = await window.impFrame.ready; b.notifyReady();\`,
        }, sig),
      };
      of.srcHtml = '<p>big</p>';
      const oErr = new Promise((r) => of.addEventListener('imp-error', (e) => r(e.detail), { once: true }));
      app.append(of);
      const oDetail = await oErr;
      const oStatus = of.status;
      sendHuge = false;
      const oReady = new Promise((r) => of.addEventListener('imp-ready', r, { once: true }));
      of.querySelector('[data-part="reload"]').click();
      await oReady;
      const oversize = { status: oStatus, detail: oDetail.detail, afterReloadStatus: of.status };
      of.remove();

      // 2h. 1-byte ArrayBufferView over 80 KiB ArrayBuffer immediately quarantines as max_bytes; fallback _local capped at 64 keys.
      const vf = document.createElement('imp-frame');
      vf.title = 'Sliced view frame';
      vf.srcHtml = '<p>v</p>';
      vf.srcModule = \`const b = await window.impFrame.ready; b.send({ v: 1, type: 'frame.error', detail: 'v', view: new Uint8Array(new ArrayBuffer(80000), 0, 1) });\`;
      const vErr = new Promise((r) => vf.addEventListener('imp-error', (e) => r(e.detail.detail), { once: true }));
      app.append(vf);
      const viewQuarantine = await vErr;
      vf.remove();

      const lc = document.createElement('imp-frame');
      lc.title = 'Local cap';
      lc.capabilities = { capabilities: ['state.write'], writes: ['local:*'], tainted: false };
      lc.srcHtml = '<p>l</p>';
      lc.srcModule = \`
        const b = await window.impFrame.ready;
        for (let i = 0; i < 64; i++) await b.state('local', { op: 'set', key: 'k' + i, value: i });
        let overCode = 'OK';
        try { await b.state('local', { op: 'set', key: 'k64', value: 64 }); } catch (e) { overCode = e.code; }
        await b.registerTools([{ name: 'out', description: 'out', run: () => overCode }]);
        b.notifyReady();
      \`;
      const lcR = new Promise((r) => lc.addEventListener('imp-ready', r, { once: true }));
      app.append(lc);
      await lcR;
      const localCapCode = (await lc.callTool('out', {})).value;
      lc.remove();

      dispAc.abort();
      app.replaceChildren();
      return {
        denied: r1.result,
        taintedClamp: r2.result,
        scoped,
        tools: {
          over16Code: errs.over16,
          deep6Code: errs.deep6,
          sanitizedDesc: inspectTool.description,
          sanitizedPropDesc: inspectTool.inputSchema.properties.id.description,
          writeFlooredDoor: writeTool.door,
          destructFlooredDoor: destructTool.door,
          destructCaps: [...destructTool.capabilities],
          emptyCaps: [...emptyCapsTool.capabilities],
          rereg,
          directCount: directTools.length,
          totalProjected,
          directCallVal: directCall.ok ? directCall.value : null,
          indirectCallVal: indirectCall.ok ? indirectCall.value : null,
          oneWayActor: oneWayToolIntent?.caller?.actorLabel === 'Sandbox ' + fid4 ? 'MATCH' : 'MISS',
          afterUnmountCount,
        },
        confirmQuarantine,
        burst,
        oversize,
        viewQuarantine,
        localCapCode,
      };
    })()`);

    assert.deepEqual(res.denied, {
      stateRead: 'E_CAP_DENIED',
      stateWrite: 'E_CAP_DENIED',
      localGet: 'E_CAP_DENIED',
      localSet: 'E_CAP_DENIED',
      dispRead: 'E_CAP_DENIED',
      dispWrite: 'E_CAP_DENIED',
    });
    assert.deepEqual(res.taintedClamp, { readOk: true, writeCode: 'E_CAP_DENIED', twoWayCode: 'E_CAP_DENIED' });
    assert.deepEqual(res.scoped, {
      readVal: 'notes',
      writeOk: true,
      secretRead: 'E_CAP_DENIED',
      smuggledRead: 'E_CAP_DENIED',
      smuggledCommit: 'E_CAP_DENIED',
      snapOk: 'OK',
      snapSecret: 'E_CAP_DENIED',
      snapMixed: 'E_CAP_DENIED',
      snapNested: 'E_INVALID_ARGS',
      snapEmpty: 'E_INVALID_ARGS',
      snapBadReads: 'E_INVALID_ARGS',
      missingKind: 'E_INVALID_ARGS',
      unknownKind: 'E_INVALID_ARGS',
      multiKeyOp: 'E_INVALID_ARGS',
      untypedOp: 'E_INVALID_ARGS',
      precondSecret: 'E_CAP_DENIED',
      precondNode: 'E_CAP_DENIED',
      localVal: { tab: 'a' },
      purgeOk: true,
      confirmActor: 'MATCH',
      confirmSource: 'frame',
    });
    assert.equal(res.tools.over16Code, 'E_FRAME_TOOL_LIMIT');
    assert.equal(res.tools.deep6Code, 'E_INVALID_SCHEMA');
    assert.ok(!/[\x07\u202e\u202c]|https?:|evil\.example/.test(res.tools.sanitizedDesc), res.tools.sanitizedDesc);
    assert.ok(!/[\x07\u202e\u202c]|https?:|evil\.example/.test(res.tools.sanitizedPropDesc), res.tools.sanitizedPropDesc);
    assert.ok(res.tools.sanitizedDesc.endsWith('[door:read]') && res.tools.sanitizedDesc.length <= 200);
    assert.equal(res.tools.writeFlooredDoor, 'two-way');
    assert.equal(res.tools.destructFlooredDoor, 'one-way');
    assert.deepEqual(res.tools.destructCaps, ['plugin.action']);
    assert.deepEqual(res.tools.emptyCaps, ['plugin.action']);
    assert.deepEqual(res.tools.rereg, {
      pingV2: 'v2',
      pingCount: 1,
      call: 'b6',
      failCode: 'E_FRAME_TOOL_LIMIT',
      webCount: 8,
      throwCode: 'E_HANDLER_FAILED',
      taintCode: 'E_CAP_DENIED',
    });
    assert.equal(res.tools.directCount, 8);
    assert.equal(res.tools.totalProjected, 10);
    assert.deepEqual(res.tools.directCallVal, { inspected: 42 });
    assert.equal(res.tools.indirectCallVal, 'e5');
    assert.equal(res.tools.oneWayActor, 'MATCH');
    assert.equal(res.tools.afterUnmountCount, 0);
    assert.equal(res.confirmQuarantine, 'forbidden_confirm');
    assert.equal(res.viewQuarantine, 'max_bytes');
    assert.equal(res.localCapCode, 'E_OVERSIZE');
    assert.deepEqual(res.burst, {
      status: 'fault',
      detail: 'rate_limit',
      iframeGone: true,
      afterReloadStatus: 'ready',
      newFrameId: true,
      newNonce: true,
    });
    assert.deepEqual(res.oversize, { status: 'fault', detail: 'max_bytes', afterReloadStatus: 'ready' });
  });

  it('Edge Case 3: completes SEP-1865 MCP Apps round-trip, live 44-token theme sync in 1 frame, <=10Hz resize clamp & Tab/Shift+Tab/F6/Escape focus escape', async () => {
    const syncRes = await cdp!.eval<{
      initVersion: string;
      initVarCount: number;
      mcpUpdated: { scheme: string; contrast: string; reducedMotion: boolean; density: number; textScale: number; dir: string; varCount: number; rootContrast: string; rootScheme: string; fg: string };
      impUpdated: { tokenCount: number; scheme: string; contrast: string; reducedMotion: boolean; density: number; textScale: number; dir: string; rootContrast: string; colorScheme: string; fg: string };
      hostFg: string;
      allowedCall: unknown;
      deniedCode: string;
      resize: { afterNeg: number; afterNan: number; afterHuge: number; burstEvents: number; finalH: number };
    }>(`(async () => {
      const { setTheme, getResolvedTheme } = window.__M.themeMod;
      const app = document.getElementById('app');
      app.replaceChildren();
      setTheme({ theme: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1 });

      // Mount both imp and mcp-apps frames side-by-side.
      const imp = document.createElement('imp-frame');
      imp.title = 'Imp theme & resize';
      imp.maxHeight = 260;
      imp.srcHtml = '<button id="ib" type="button">Inside</button>';
      imp.srcModule = \`
        const b = await window.impFrame.ready;
        let lastTheme = b.theme;
        b.onTheme((t) => { lastTheme = t; });
        await b.registerTools([
          {
            name: 'theme_snap', description: 'read theme', door: 'read',
            run: () => ({
              tokenCount: Object.keys(lastTheme.tokens).length,
              scheme: lastTheme.scheme,
              contrast: lastTheme.contrast,
              reducedMotion: lastTheme.reducedMotion,
              density: lastTheme.density,
              textScale: lastTheme.textScale,
              dir: lastTheme.dir,
              rootContrast: document.documentElement.getAttribute('data-contrast'),
              colorScheme: getComputedStyle(document.documentElement).colorScheme,
              fg: getComputedStyle(document.documentElement).getPropertyValue('--imp-fg').trim(),
            }),
          },
          { name: 'do_resize', description: 'resize', door: 'read', argsSchema: { type: 'object', properties: { h: { type: 'number' }, nan: { type: 'boolean' }, burst: { type: 'boolean' } }, additionalProperties: false },
            run: async (a) => {
              if (a.nan) { b.resize(Number.NaN); return true; }
              if (a.burst) {
                for (let i = 0; i < 25; i++) { b.resize(i % 2 === 0 ? -50 : 999999); await new Promise((r) => setTimeout(r, 10)); }
                return true;
              }
              b.resize(a.h);
              return true;
            },
          },
        ]);
        b.notifyReady();
      \`;

      let mcpState = null;
      const mcp = document.createElement('imp-frame');
      mcp.title = 'MCP Apps live';
      mcp.protocol = 'mcp-apps';
      mcp.capabilities = { capabilities: ['plugin.action:items.list', 'plugin.action:state.report'], tainted: false };
      mcp.hostBridge = {
        mcpCallTool: async (name, args) => {
          if (name === 'state.report') { mcpState = args; return { stored: true }; }
          if (name === 'items.list') return { items: ['alpha', 'beta'], filter: args.filter ?? '' };
          return {};
        },
      };
      mcp.srcHtml = '<div id="card">MCP Card</div>';
      mcp.srcModule = \`
        const b = await window.impFrame.ready;
        let lastCtx = null;
        b.onMcp((m) => {
          if (m.method === 'ui/notifications/host-context-changed') {
            lastCtx = m.params;
            void b.mcpRequest('tools/call', {
              name: 'state.report',
              arguments: {
                kind: 'ctx',
                scheme: lastCtx.colorScheme,
                contrast: lastCtx.contrast,
                reducedMotion: lastCtx.reducedMotion,
                density: lastCtx.density,
                textScale: lastCtx.textScale,
                dir: lastCtx.dir,
                varCount: Object.keys(lastCtx.styles.variables).length,
                rootContrast: document.documentElement.getAttribute('data-contrast'),
                rootScheme: getComputedStyle(document.documentElement).colorScheme,
                fg: getComputedStyle(document.documentElement).getPropertyValue('--imp-fg').trim(),
              },
            });
          }
        });
        const init = await b.mcpRequest('ui/initialize', {
          protocolVersion: '2026-01-26',
          clientInfo: { name: 'mcp-card', version: '1.0.0' },
          capabilities: {},
        });
        const allowed = await b.mcpRequest('tools/call', { name: 'items.list', arguments: { filter: 'recent' } });
        let deniedCode = 'OK';
        try { await b.mcpRequest('tools/call', { name: 'items.delete', arguments: {} }); } catch (e) { deniedCode = e.code; }
        await b.mcpRequest('tools/call', {
          name: 'state.report',
          arguments: {
            kind: 'init',
            initVersion: init.protocolVersion,
            initVarCount: Object.keys(init.hostContext.styles.variables).length,
            allowedCall: allowed.structuredContent,
            deniedCode,
          },
        });
        b.mcpNotify('ui/notifications/initialized', {});
      \`;

      const p1 = new Promise((r) => imp.addEventListener('imp-ready', r, { once: true }));
      const p2 = new Promise((r) => mcp.addEventListener('imp-ready', r, { once: true }));
      app.append(imp, mcp);
      await Promise.all([p1, p2]);
      const initSnap = { ...mcpState };

      // Switch theme + scheme + contrast + density + textScale + RTL + reduced-motion in one turn and check after 1 rAF!
      document.documentElement.setAttribute('dir', 'rtl');
      document.documentElement.setAttribute('data-motion', 'reduce');
      setTheme({ theme: 'warm-paper', scheme: 'dark', contrast: 'more', density: 0.875, textScale: 1.25, reducedMotion: true });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await new Promise((r) => setTimeout(r, 25));

      const hostFg = getResolvedTheme().colors['--imp-fg'];
      const impSnap = (await imp.callTool('theme_snap', {})).value;
      const mcpUpdated = { ...mcpState };

      // Hostile frame.resize: -50 -> 48, NaN -> stays 48, 999999 -> 260, then 100Hz burst -> <= 10Hz applied!
      await new Promise((r) => setTimeout(r, 110));
      await imp.callTool('do_resize', { h: -50 });
      await new Promise((r) => setTimeout(r, 20));
      const afterNeg = imp.height;

      await new Promise((r) => setTimeout(r, 110));
      await imp.callTool('do_resize', { nan: true });
      await new Promise((r) => setTimeout(r, 20));
      const afterNan = imp.height;

      await new Promise((r) => setTimeout(r, 110));
      await imp.callTool('do_resize', { h: 999999 });
      await new Promise((r) => setTimeout(r, 20));
      const afterHuge = imp.height;

      await new Promise((r) => setTimeout(r, 110));
      let burstEvents = 0;
      imp.addEventListener('imp-resize', () => {
        burstEvents++;
        if (imp.height < 48 || imp.height > 260) burstEvents += 1000;
      });
      await imp.callTool('do_resize', { burst: true });
      await new Promise((r) => setTimeout(r, 20));
      const finalH = imp.height;

      // Reset globals for keyboard test.
      document.documentElement.setAttribute('dir', 'ltr');
      document.documentElement.removeAttribute('data-motion');
      setTheme({ theme: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, reducedMotion: 'system' });

      // Set up before / non-cooperating frame / after for real CDP keyboard traversal.
      app.replaceChildren();
      const before = document.createElement('button'); before.id = 'before-btn'; before.type = 'button'; before.textContent = 'Before';
      const kf = document.createElement('imp-frame'); kf.id = 'kb-frame'; kf.title = 'Keyboard frame';
      kf.srcHtml = '<p>Passive frame with no focusables</p>';
      const after = document.createElement('button'); after.id = 'after-btn'; after.type = 'button'; after.textContent = 'After';
      const kReady = new Promise((r) => kf.addEventListener('imp-ready', r, { once: true }));
      app.append(before, kf, after);
      await kReady;
      before.focus();

      return {
        initVersion: initSnap.initVersion,
        initVarCount: initSnap.initVarCount,
        mcpUpdated,
        impUpdated: impSnap,
        hostFg,
        allowedCall: initSnap.allowedCall,
        deniedCode: initSnap.deniedCode,
        resize: { afterNeg, afterNan, afterHuge, burstEvents, finalH },
      };
    })()`);

    assert.equal(syncRes.initVersion, '2026-01-26');
    assert.equal(syncRes.initVarCount, 44);
    assert.deepEqual(syncRes.allowedCall, { items: ['alpha', 'beta'], filter: 'recent' });
    assert.equal(syncRes.deniedCode, 'E_CAP_DENIED');

    assert.equal(syncRes.impUpdated.tokenCount, 44);
    assert.equal(syncRes.impUpdated.scheme, 'dark');
    assert.equal(syncRes.impUpdated.contrast, 'more');
    assert.equal(syncRes.impUpdated.rootContrast, 'more');
    assert.equal(syncRes.impUpdated.colorScheme, 'dark');
    assert.equal(syncRes.impUpdated.reducedMotion, true);
    assert.equal(syncRes.impUpdated.density, 0.875);
    assert.equal(syncRes.impUpdated.textScale, 1.25);
    assert.equal(syncRes.impUpdated.dir, 'rtl');
    assert.equal(syncRes.impUpdated.fg, syncRes.hostFg);

    assert.equal(syncRes.mcpUpdated.varCount, 44);
    assert.equal(syncRes.mcpUpdated.scheme, 'dark');
    assert.equal(syncRes.mcpUpdated.contrast, 'more');
    assert.equal(syncRes.mcpUpdated.rootContrast, 'more');
    assert.equal(syncRes.mcpUpdated.rootScheme, 'dark');
    assert.equal(syncRes.mcpUpdated.reducedMotion, true);
    assert.equal(syncRes.mcpUpdated.density, 0.875);
    assert.equal(syncRes.mcpUpdated.textScale, 1.25);
    assert.equal(syncRes.mcpUpdated.dir, 'rtl');
    assert.equal(syncRes.mcpUpdated.fg, syncRes.hostFg);

    assert.equal(syncRes.resize.afterNeg, 48);
    assert.equal(syncRes.resize.afterNan, 48);
    assert.equal(syncRes.resize.afterHuge, 260);
    assert.ok(syncRes.resize.burstEvents >= 1 && syncRes.resize.burstEvents <= 4, `expected <= 4 (<=10Hz), got ${syncRes.resize.burstEvents}`);
    assert.ok(syncRes.resize.finalH >= 48 && syncRes.resize.finalH <= 260);

    // Also prove emulated prefers-reduced-motion: reduce propagates live in 1 frame.
    // First exercise real CDP Tab / Shift+Tab / Escape / F6 across #before-btn -> #kb-frame -> #after-btn -> #aux!
    const activeId = (): Promise<string> =>
      cdp!.eval(`document.activeElement?.id || document.activeElement?.dataset?.part || document.activeElement?.tagName || ''`);
    // Sandboxed opaque-origin iframes run as OOPIFs, so focus briefly reports BODY
    // while advancing across processes after Input.dispatchKeyEvent resolves.
    const waitActive = async (pred: (v: string) => boolean, timeoutMs = 2_000): Promise<string> => {
      const deadline = Date.now() + timeoutMs;
      let cur = await activeId();
      while (!pred(cur) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 10));
        cur = await activeId();
      }
      return cur;
    };
    assert.equal(await activeId(), 'before-btn');
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'after-btn'), 'after-btn'); // passive frame adds 0 dead Tab stops
    await cdp!.pressKey('Tab', 'Tab', 9, 8); // Shift+Tab
    assert.equal(await waitActive((v) => v === 'before-btn'), 'before-btn');
    // Host-level keydown escape when the iframe element itself holds focus (e.g. hung/passive guest):
    const focusKf = (): Promise<string> =>
      cdp!.eval(`(() => { document.getElementById('kb-frame').iframeElement.focus(); return document.activeElement?.dataset?.part || ''; })()`);
    assert.equal(await focusKf(), 'iframe');
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'after-btn'), 'after-btn');
    assert.equal(await focusKf(), 'iframe');
    await cdp!.pressKey('Tab', 'Tab', 9, 8);
    assert.equal(await waitActive((v) => v === 'before-btn'), 'before-btn');
    assert.equal(await focusKf(), 'iframe');
    await cdp!.pressKey('Escape', 'Escape', 27);
    assert.equal(await waitActive((v) => v === 'before-btn'), 'before-btn');
    assert.equal(await focusKf(), 'iframe');
    await cdp!.pressKey('F6', 'F6', 117);
    const f6Target = await waitActive((v) => v === 'aux' || v === 'aux-btn');
    assert.ok(f6Target === 'aux' || f6Target === 'aux-btn', `expected aux region after F6, got ${f6Target}`);
    // Also verify Tab / Shift+Tab / Escape / F6 when focus is deep inside a non-cooperating guest <button>!
    await cdp!.eval(`(async () => {
      const app = document.getElementById('app');
      app.replaceChildren();
      const before = document.createElement('button'); before.id = 'before-btn'; before.type = 'button'; before.textContent = 'Before';
      const kf = document.createElement('imp-frame'); kf.id = 'kb-inner'; kf.title = 'Focusable guest';
      kf.srcHtml = '<button id="guest-btn" type="button">Guest button</button>';
      const after = document.createElement('button'); after.id = 'after-btn'; after.type = 'button'; after.textContent = 'After';
      const r = new Promise((res) => kf.addEventListener('imp-ready', res, { once: true }));
      app.append(before, kf, after);
      await r;
      before.focus();
    })()`);
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'iframe'), 'iframe'); // focus is now on #guest-btn inside opaque iframe
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'after-btn'), 'after-btn');
    await cdp!.pressKey('Tab', 'Tab', 9, 8);
    assert.equal(await waitActive((v) => v === 'iframe'), 'iframe');
    await cdp!.pressKey('Tab', 'Tab', 9, 8);
    assert.equal(await waitActive((v) => v === 'before-btn'), 'before-btn');
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'iframe'), 'iframe');
    await cdp!.pressKey('Escape', 'Escape', 27);
    assert.equal(await waitActive((v) => v === 'before-btn'), 'before-btn');
    await cdp!.pressKey('Tab', 'Tab', 9);
    assert.equal(await waitActive((v) => v === 'iframe'), 'iframe');
    await cdp!.pressKey('F6', 'F6', 117);
    const innerF6 = await waitActive((v) => v === 'aux' || v === 'aux-btn');
    assert.ok(innerF6 === 'aux' || innerF6 === 'aux-btn', `expected aux region after inner-guest F6, got ${innerF6}`);

    // 3f. Unfocused background <imp-frame> cannot steal focus via escapeFocus; MCP >64 KiB tool result returns E_OVERSIZE; explicit dir="ltr" wins in RTL doc.
    const extra3 = await cdp!.eval<{ focusPreserved: boolean; mcpOversizeCode: string; explicitLtrDir: string }>(`(async () => {
      const app = document.getElementById('app');
      app.replaceChildren();
      const hold = document.createElement('button'); hold.id = 'hold-btn'; hold.textContent = 'Hold';
      const bg = document.createElement('imp-frame'); bg.title = 'Background';
      bg.srcHtml = '<p>bg</p>';
      bg.srcModule = \`
        const b = await window.impFrame.ready;
        await b.registerTools([{ name: 'steal', description: 'try steal', run: () => { b.escapeFocus('next'); b.escapeFocus('region'); return true; } }]);
        b.notifyReady();
      \`;
      const other = document.createElement('button'); other.id = 'other-btn'; other.textContent = 'Other';
      const bgR = new Promise((r) => bg.addEventListener('imp-ready', r, { once: true }));
      app.append(hold, bg, other);
      await bgR;
      hold.focus();
      await bg.callTool('steal', {});
      await new Promise((r) => setTimeout(r, 25));
      const focusPreserved = document.activeElement === hold;

      const mf = document.createElement('imp-frame');
      mf.title = 'MCP oversize';
      mf.protocol = 'mcp-apps';
      mf.capabilities = { capabilities: ['plugin.action:big.read'], tainted: false };
      mf.hostBridge = { mcpCallTool: async () => ({ blob: 'z'.repeat(70000) }) };
      mf.srcHtml = '<p>m</p>';
      mf.srcModule = \`
        const b = await window.impFrame.ready;
        await b.mcpRequest('ui/initialize', { protocolVersion: '2026-01-26', capabilities: {}, clientInfo: { name: 't', version: '1' } });
        let code = 'OK';
        try { await b.mcpRequest('tools/call', { name: 'big.read', arguments: {} }); } catch (e) { code = e.code; }
        await b.registerTools([{ name: 'out', description: 'out', run: () => code }]);
        b.mcpNotify('ui/notifications/initialized', {});
      \`;
      const mfR = new Promise((r) => mf.addEventListener('imp-ready', r, { once: true }));
      app.append(mf);
      await mfR;
      const mcpOversizeCode = (await mf.callTool('out', {})).value;

      document.documentElement.setAttribute('dir', 'rtl');
      const lf = document.createElement('imp-frame');
      lf.title = 'LTR override';
      lf.setAttribute('dir', 'ltr');
      lf.srcHtml = '<p>ltr</p>';
      lf.srcModule = \`
        const b = await window.impFrame.ready;
        await b.registerTools([{ name: 'dir', description: 'dir', run: () => document.documentElement.getAttribute('dir') }]);
        b.notifyReady();
      \`;
      const lfR = new Promise((r) => lf.addEventListener('imp-ready', r, { once: true }));
      app.append(lf);
      await lfR;
      const explicitLtrDir = (await lf.callTool('dir', {})).value;
      document.documentElement.removeAttribute('dir');
      app.replaceChildren();
      return { focusPreserved, mcpOversizeCode, explicitLtrDir };
    })()`);
    assert.deepEqual(extra3, { focusPreserved: true, mcpOversizeCode: 'E_OVERSIZE', explicitLtrDir: 'ltr' });
    await cdp!.eval(`document.getElementById('app').replaceChildren()`);
  });

  it('Edge Case 4: <imp-canvas-annotator> pixel-destroys #ff0000 on redact export, preserves 6-tool/crop/undo/redo/pointercancel invariants, isolates Escape inside <imp-dialog>, scales DPR & rejects tainted export', async () => {
    const res = await cdp!.eval<{
      redPixelsBefore: number;
      redPixelsAfter: number;
      nonOpaqueAfter: number;
      outsidePreserved: boolean;
      stackFull: string[];
      croppedSize: [number, number];
      stackUndo2: string[];
      cropAfterUndo: unknown;
      stackRedo1: string[];
      afterCancelKinds: string[];
      canRedoAfterCancel: boolean;
      afterResetCrop: { size: [number, number]; kinds: string[] };
      afterClearCount: number;
      dialogOpenAfterTextEsc: boolean;
      textEditingAfterEsc: boolean;
      textCountAfterEsc: number;
      dialogOpenAfterSecondEsc: boolean;
      drivableOk: boolean;
      taintDataUrlErr: string;
      taintBlobErr: string;
    }>(`(async () => {
      const { defaultDispatcher } = window.__M.dispatchMod;
      const app = document.getElementById('app');
      app.replaceChildren();

      // Build 300x200 PNG with solid #ff0000 marker at [80..180, 50..130] and #1060c0 control area.
      const src = document.createElement('canvas');
      src.width = 300; src.height = 200;
      const sctx = src.getContext('2d');
      sctx.fillStyle = '#1060c0'; sctx.fillRect(0, 0, 300, 200);
      sctx.fillStyle = '#ff0000'; sctx.fillRect(80, 50, 100, 80);
      const pngUrl = src.toDataURL('image/png');

      const decodeBlob = async (blob) => {
        const bmp = await createImageBitmap(blob);
        const c = document.createElement('canvas');
        c.width = bmp.width; c.height = bmp.height;
        const x = c.getContext('2d');
        x.drawImage(bmp, 0, 0);
        bmp.close();
        return { w: c.width, h: c.height, data: x.getImageData(0, 0, c.width, c.height).data };
      };
      const countRed = (img, x0, y0, w, h) => {
        let red = 0, nonOpaque = 0;
        for (let y = y0; y < y0 + h; y++) {
          for (let x = x0; x < x0 + w; x++) {
            const i = (y * img.w + x) * 4;
            if (img.data[i + 3] !== 255) nonOpaque++;
            if (img.data[i] > 180 && img.data[i + 1] < 60 && img.data[i + 2] < 60) red++;
          }
        }
        return { red, nonOpaque };
      };

      const el = document.createElement('imp-canvas-annotator');
      const loaded = new Promise((r) => el.addEventListener('imp-load', r, { once: true }));
      el.src = pngUrl;
      app.append(el);
      await loaded;

      const beforeImg = await decodeBlob(await el.exportBlob('image/png'));
      const redPixelsBefore = countRed(beforeImg, 80, 50, 100, 80).red;

      const cv = el.querySelector('[data-part="canvas"]');
      const drag = (x1, y1, x2, y2, opts = {}) => {
        const r = cv.getBoundingClientRect();
        const pt = (x, y) => ({ clientX: r.left + (x / 300) * r.width, clientY: r.top + (y / 200) * r.height });
        const p1 = pt(x1, y1), p2 = pt(x2, y2);
        const base = { bubbles: true, pointerId: opts.id ?? 1, pointerType: opts.type ?? 'mouse', button: 0, buttons: 1 };
        cv.dispatchEvent(new PointerEvent('pointerdown', { ...base, ...p1 }));
        const steps = opts.steps ?? 3;
        for (let s = 1; s <= steps; s++) {
          const t = s / steps;
          cv.dispatchEvent(new PointerEvent('pointermove', { ...base, ...pt(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t) }));
        }
        if (opts.cancel) cv.dispatchEvent(new PointerEvent('pointercancel', { ...base, ...p2, buttons: 0 }));
        else cv.dispatchEvent(new PointerEvent('pointerup', { ...base, ...p2, buttons: 0 }));
      };

      // Draw a #ff0000 box inside the marker region, then redact over [78..182, 48..132] with pointer drag!
      el.color = '#ff0000';
      el.tool = 'box';
      drag(85, 55, 175, 125);
      el.tool = 'redact';
      drag(78, 48, 182, 132, { type: 'touch', id: 2 });

      const afterImg = await decodeBlob(await el.exportBlob('image/png'));
      const { red: redPixelsAfter, nonOpaque: nonOpaqueAfter } = countRed(afterImg, 80, 50, 100, 80);
      // Control pixel at (10, 10) remains untouched #1060c0.
      const ci = (10 * afterImg.w + 10) * 4;
      const outsidePreserved = afterImg.data[ci] === 0x10 && afterImg.data[ci + 1] === 0x60 && afterImg.data[ci + 2] === 0xc0 && afterImg.data[ci + 3] === 255;
      // Also verify exportDataUrl starts with data:image/png;base64,
      if (!el.exportDataUrl().startsWith('data:image/png;base64,')) throw new Error('bad exportDataUrl');

      // 4b. box -> arrow -> pen -> text -> crop, undo 2, redo 1, pointercancel rollback, resetCrop, clear.
      el.clear();
      el.color = undefined;
      el.tool = 'box'; drag(12, 12, 70, 60);
      el.tool = 'arrow'; drag(20, 150, 90, 110);
      el.tool = 'pen'; drag(190, 30, 260, 90, { steps: 8, type: 'touch', id: 3 });
      el.tool = 'text';
      const r = cv.getBoundingClientRect();
      cv.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 4, pointerType: 'mouse', button: 0, clientX: r.left + 40, clientY: r.top + 80 }));
      const inp = el.querySelector('[data-part="text-input"]');
      inp.value = 'Fix overlap';
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      el.tool = 'crop'; drag(20, 20, 220, 160);

      const stackFull = el.annotations.map((s) => s.kind);
      const croppedDecoded = await decodeBlob(await el.exportBlob('image/png'));
      const croppedSize = [croppedDecoded.w, croppedDecoded.h];

      // Undo twice (method + Mod+Z shortcut).
      el.undo();
      cv.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true, cancelable: true }));
      const stackUndo2 = el.annotations.map((s) => s.kind);
      const cropAfterUndo = el.crop;

      // Redo once via Mod+Shift+Z.
      cv.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
      const stackRedo1 = el.annotations.map((s) => s.kind);

      // pointercancel mid-stroke on pen & box must neither add a shape nor clobber redo stack!
      el.tool = 'pen'; drag(30, 30, 140, 120, { cancel: true, steps: 5, id: 5 });
      el.tool = 'box'; drag(30, 30, 140, 120, { cancel: true, id: 6 });
      const afterCancelKinds = el.annotations.map((s) => s.kind);
      const canRedoAfterCancel = el.canRedo;

      // Redo crop, then resetCrop -> restores 300x200 while keeping box/arrow/pen/text!
      el.redo();
      el.resetCrop();
      const uncropped = await decodeBlob(await el.exportBlob('image/png'));
      const afterResetCrop = { size: [uncropped.w, uncropped.h], kinds: el.annotations.map((s) => s.kind) };

      el.clear();
      const afterClearCount = el.annotations.length;

      // 4c. attachDrivable commands via defaultDispatcher.
      const d1 = await defaultDispatcher.dispatch('annotator.set_tool', { tool: 'arrow' }, { source: 'pointer', target: el });
      const d2 = await defaultDispatcher.dispatch('annotator.add_shape', { kind: 'box', x: 10, y: 10, w: 50, h: 40 }, { source: 'pointer', target: el });
      const d3 = await defaultDispatcher.dispatch('annotator.undo', {}, { source: 'pointer', target: el });
      const d4 = await defaultDispatcher.dispatch('annotator.redo', {}, { source: 'pointer', target: el });
      const d5 = await defaultDispatcher.dispatch('annotator.clear', {}, { source: 'pointer', target: el });
      const drivableOk = d1.ok && el.tool === 'arrow' && d2.ok && d3.ok && d4.ok && d5.ok && el.annotations.length === 0;
      el.remove();

      // 4d. Escape during active text input inside open <imp-dialog> cancels text WITHOUT closing dialog!
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Submit feedback';
      const inDlg = document.createElement('imp-canvas-annotator');
      inDlg.tool = 'text';
      const dlgLoaded = new Promise((r2) => inDlg.addEventListener('imp-load', r2, { once: true }));
      inDlg.src = pngUrl;
      dlg.append(inDlg);
      app.append(dlg);
      dlg.show();
      await dlgLoaded;
      const dcv = inDlg.querySelector('[data-part="canvas"]');
      const dr = dcv.getBoundingClientRect();
      dcv.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 9, pointerType: 'mouse', button: 0, clientX: dr.left + 50, clientY: dr.top + 50 }));
      const dinp = inDlg.querySelector('[data-part="text-input"]');
      dinp.value = 'Discard me';
      dinp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const dialogOpenAfterTextEsc = dlg.open;
      const textEditingAfterEsc = inDlg.textEditing;
      const textCountAfterEsc = inDlg.annotations.length;
      // Second Escape (no active text/stroke) dismisses enclosing <imp-dialog>.
      dcv.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const dialogOpenAfterSecondEsc = dlg.open;
      dlg.remove();

      // 4e. Cross-origin tainted image rejects exportDataUrl & exportBlob with SecurityError.
      const te = document.createElement('imp-canvas-annotator');
      const tLoaded = new Promise((r2) => te.addEventListener('imp-load', r2, { once: true }));
      te.src = ${JSON.stringify(crossOriginUrl)};
      app.append(te);
      await tLoaded;
      let taintDataUrlErr = 'NONE', taintBlobErr = 'NONE';
      try { te.exportDataUrl(); } catch (e) { taintDataUrlErr = e.name; }
      try { await te.exportBlob(); } catch (e) { taintBlobErr = e.name; }
      te.remove();

      app.replaceChildren();
      return {
        redPixelsBefore, redPixelsAfter, nonOpaqueAfter, outsidePreserved,
        stackFull, croppedSize, stackUndo2, cropAfterUndo, stackRedo1,
        afterCancelKinds, canRedoAfterCancel, afterResetCrop, afterClearCount,
        dialogOpenAfterTextEsc, textEditingAfterEsc, textCountAfterEsc, dialogOpenAfterSecondEsc,
        drivableOk, taintDataUrlErr, taintBlobErr,
      };
    })()`);

    assert.equal(res.redPixelsBefore, 100 * 80);
    assert.equal(res.redPixelsAfter, 0, 'zero original #ff0000 pixels may survive redaction');
    assert.equal(res.nonOpaqueAfter, 0, 'every redacted pixel must have alpha === 255');
    assert.equal(res.outsidePreserved, true);
    assert.deepEqual(res.stackFull, ['box', 'arrow', 'pen', 'text', 'crop']);
    assert.deepEqual(res.croppedSize, [200, 140]);
    assert.deepEqual(res.stackUndo2, ['box', 'arrow', 'pen']);
    assert.equal(res.cropAfterUndo, null);
    assert.deepEqual(res.stackRedo1, ['box', 'arrow', 'pen', 'text']);
    assert.deepEqual(res.afterCancelKinds, ['box', 'arrow', 'pen', 'text']);
    assert.equal(res.canRedoAfterCancel, true);
    assert.deepEqual(res.afterResetCrop, { size: [300, 200], kinds: ['box', 'arrow', 'pen', 'text'] });
    assert.equal(res.afterClearCount, 0);
    assert.equal(res.dialogOpenAfterTextEsc, true);
    assert.equal(res.textEditingAfterEsc, false);
    assert.equal(res.textCountAfterEsc, 0);
    assert.equal(res.dialogOpenAfterSecondEsc, false);
    assert.equal(res.drivableOk, true);
    assert.equal(res.taintDataUrlErr, 'SecurityError');
    assert.equal(res.taintBlobErr, 'SecurityError');

    // 4f. DPR=2 backing-store fidelity check.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 2, mobile: false });
    const dpr = await cdp!.eval<{ dpr: number; backingW: number; backingH: number; cssW: number; cssH: number }>(`(async () => {
      const app = document.getElementById('app');
      const c = document.createElement('canvas'); c.width = 240; c.height = 150;
      c.getContext('2d').fillRect(0, 0, 240, 150);
      const el = document.createElement('imp-canvas-annotator');
      const loaded = new Promise((r) => el.addEventListener('imp-load', r, { once: true }));
      el.src = c.toDataURL('image/png');
      app.append(el);
      await loaded;
      const cv = el.querySelector('[data-part="canvas"]');
      const rect = cv.getBoundingClientRect();
      const out = { dpr: window.devicePixelRatio, backingW: cv.width, backingH: cv.height, cssW: Math.round(rect.width), cssH: Math.round(rect.height) };
      app.replaceChildren();
      return out;
    })()`);
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    assert.equal(dpr.dpr, 2);
    assert.equal(dpr.backingW, dpr.cssW * 2);
    assert.equal(dpr.backingH, dpr.cssH * 2);

    // 4g. Drawing a box focuses canvas for immediate Mod+z undo; isSafeUrl + raster data:image/ allowlist rejects unsafe src schemes.
    const extra4 = await cdp!.eval<{ focusedCanvas: boolean; countAfterDraw: number; countAfterModZ: number; badStates: string[] }>(`(async () => {
      const app = document.getElementById('app');
      app.replaceChildren();
      const ext = document.createElement('button'); ext.textContent = 'Outside';
      const c = document.createElement('canvas'); c.width = 200; c.height = 120;
      c.getContext('2d').fillRect(0, 0, 200, 120);
      const el = document.createElement('imp-canvas-annotator');
      const loaded = new Promise((r) => el.addEventListener('imp-load', r, { once: true }));
      el.src = c.toDataURL('image/png');
      app.append(ext, el);
      await loaded;
      ext.focus();
      const cv = el.querySelector('[data-part="canvas"]');
      const r = cv.getBoundingClientRect();
      cv.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 9, pointerType: 'mouse', button: 0, clientX: r.left + 20, clientY: r.top + 20, bubbles: true, cancelable: true }));
      cv.dispatchEvent(new PointerEvent('pointermove', { pointerId: 9, pointerType: 'mouse', button: 0, clientX: r.left + 80, clientY: r.top + 70, bubbles: true, cancelable: true }));
      cv.dispatchEvent(new PointerEvent('pointerup', { pointerId: 9, pointerType: 'mouse', button: 0, clientX: r.left + 80, clientY: r.top + 70, bubbles: true, cancelable: true }));
      const focusedCanvas = document.activeElement === cv;
      const countAfterDraw = el.annotations.length;
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true, cancelable: true }));
      const countAfterModZ = el.annotations.length;

      const badStates = [];
      for (const bad of ['javascript:alert(1)', 'blob:http://127.0.0.1/x', 'mailto:a@b.c', 'data:image/svg+xml;base64,PHN2Zy8+', 'data:text/html,hi', '//evil.example/a.png']) {
        el.src = bad;
        badStates.push(el.dataset.state);
      }
      app.replaceChildren();
      return { focusedCanvas, countAfterDraw, countAfterModZ, badStates };
    })()`);
    assert.deepEqual(extra4, {
      focusedCanvas: true,
      countAfterDraw: 1,
      countAfterModZ: 0,
      badStates: ['error', 'error', 'error', 'error', 'error', 'error'],
    });
  });

  it('Edge Case 5: passes 3-theme x light/dark WCAG AA + contrast=more AAA, forced-colors, reduced-motion, RTL, >=44px coarse targets & 20x zero-leak teardown', async () => {
    // 5a. 3 themes x light/dark x normal(AA >= 4.5) + more(AAA >= 7.0) with explicit colorScheme switch!
    const failures: string[] = [];
    for (const theme of ['default', 'warm-paper', 'terminal'] as const) {
      for (const scheme of ['light', 'dark'] as const) {
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: scheme }, { name: 'prefers-reduced-motion', value: 'no-preference' }],
        });
        for (const contrast of ['normal', 'more'] as const) {
          const minRatio = contrast === 'more' ? 7.0 : 4.5;
          const bad = await cdp!.eval<string[]>(`(async () => {
            const { setTheme } = window.__M.themeMod;
            setTheme({ theme: ${JSON.stringify(theme)}, scheme: ${JSON.stringify(scheme)}, contrast: ${JSON.stringify(contrast)} });
            if (document.documentElement.dataset.scheme !== ${JSON.stringify(scheme)}) {
              return ['bad-scheme:' + document.documentElement.dataset.scheme];
            }
            const app = document.getElementById('app');
            app.replaceChildren();

            const fEmpty = document.createElement('imp-frame'); fEmpty.title = 'Empty';
            const fFault = document.createElement('imp-frame'); fFault.title = 'Fault';
            fFault.hostBridge = { minter: async () => { throw new Error('rate_limit'); } };
            fFault.srcHtml = '<p>x</p>';
            const annot = document.createElement('imp-canvas-annotator');
            const annotErr = document.createElement('imp-canvas-annotator'); annotErr.src = 'javascript:void(0)';
            app.append(fEmpty, fFault, annot, annotErr);
            await new Promise((r) => setTimeout(r, 15));

            // Exact sRGB / OKLCH->sRGB contrast meter using a 1x1 2D canvas to parse any CSS color syntax.
            const probe = document.createElement('canvas'); probe.width = probe.height = 1;
            const pctx = probe.getContext('2d', { willReadFrequently: true });
            const toRgba = (css) => {
              pctx.clearRect(0, 0, 1, 1);
              pctx.fillStyle = css;
              pctx.fillRect(0, 0, 1, 1);
              const d = pctx.getImageData(0, 0, 1, 1).data;
              return [d[0] / 255, d[1] / 255, d[2] / 255, d[3] / 255];
            };
            const blend = (fg, bg) => {
              const a = fg[3] + bg[3] * (1 - fg[3]);
              if (a <= 0) return [0, 0, 0, 0];
              return [
                (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
                (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
                (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
                a,
              ];
            };
            const effBg = (el) => {
              const chain = [];
              for (let cur = el; cur; cur = cur.parentElement) chain.push(toRgba(getComputedStyle(cur).backgroundColor));
              let acc = ${JSON.stringify(scheme)} === 'dark' ? [0, 0, 0, 1] : [1, 1, 1, 1];
              for (let i = chain.length - 1; i >= 0; i--) acc = blend(chain[i], acc);
              return acc;
            };
            const lum = (rgb) => {
              const ch = (c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
              return 0.2126 * ch(rgb[0]) + 0.7152 * ch(rgb[1]) + 0.0722 * ch(rgb[2]);
            };
            const ratio = (el) => {
              const bg = effBg(el);
              const fg = blend(toRgba(getComputedStyle(el).color), bg);
              const [l1, l2] = [lum(fg), lum(bg)];
              return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
            };

            const targets = [
              ['frame-empty', fEmpty.querySelector('[data-part="empty"]')],
              ['frame-fault-title', fFault.querySelector('[data-part="fault-title"]')],
              ['frame-fault-detail', fFault.querySelector('[data-part="fault-detail"]')],
              ['frame-reload', fFault.querySelector('[data-part="reload"]')],
              ['annot-tool-active', annot.querySelector('[data-tool="box"]')],
              ['annot-tool-idle', annot.querySelector('[data-tool="arrow"]')],
              ['annot-undo-disabled', annot.querySelector('[data-action="undo"]')],
              ['annot-placeholder', annot.querySelector('[data-part="placeholder"]')],
              ['annot-error', annotErr.querySelector('[data-part="placeholder"]')],
            ];
            const out = [];
            for (const [label, node] of targets) {
              const r = ratio(node);
              if (r + 0.02 < ${minRatio}) out.push(${JSON.stringify(`${theme}/${scheme}/${contrast}`)} + ':' + label + '=' + r.toFixed(2));
            }
            app.replaceChildren();
            return out;
          })()`);
          failures.push(...bad);
        }
      }
    }
    assert.deepEqual(failures, []);

    // 5b. forced-colors: active + prefers-reduced-motion: reduce + dir="rtl".
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'forced-colors', value: 'active' },
        { name: 'prefers-reduced-motion', value: 'reduce' },
      ],
    });
    const a11y = await cdp!.eval<{
      forcedActive: boolean;
      reloadBorderVisible: boolean;
      zeroTransition: boolean;
      rtlMirrored: boolean;
      frameReducedMotion: boolean;
    }>(`(async () => {
      const app = document.getElementById('app');
      app.replaceChildren();
      document.documentElement.setAttribute('dir', 'rtl');
      document.documentElement.setAttribute('data-motion', 'reduce');

      const fFault = document.createElement('imp-frame'); fFault.title = 'FC fault';
      fFault.hostBridge = { minter: async () => { throw new Error('rate_limit'); } };
      fFault.srcHtml = '<p>x</p>';

      const fLive = document.createElement('imp-frame'); fLive.title = 'RM live';
      fLive.srcHtml = '<p>rm</p>';
      fLive.srcModule = \`
        const b = await window.impFrame.ready;
        await b.registerTools([{ name: 'rm', description: 'rm', run: () => b.theme.reducedMotion && b.theme.dir === 'rtl' }]);
        b.notifyReady();
      \`;

      const c = document.createElement('canvas'); c.width = 160; c.height = 100;
      c.getContext('2d').fillRect(0, 0, 160, 100);
      const annot = document.createElement('imp-canvas-annotator');
      const aLoad = new Promise((r) => annot.addEventListener('imp-load', r, { once: true }));
      const fReady = new Promise((r) => fLive.addEventListener('imp-ready', r, { once: true }));
      annot.src = c.toDataURL('image/png');
      app.append(fFault, fLive, annot);
      await Promise.all([aLoad, fReady]);
      annot.addShape({ kind: 'box', x: 10, y: 10, w: 60, h: 40 });

      const reload = fFault.querySelector('[data-part="reload"]');
      const boxBtn = annot.querySelector('[data-tool="box"]');
      const cropBtn = annot.querySelector('[data-tool="crop"]');
      const rmCall = await fLive.callTool('rm', {});
      const out = {
        forcedActive: matchMedia('(forced-colors: active)').matches,
        reloadBorderVisible: parseFloat(getComputedStyle(reload).borderTopWidth) >= 1 && getComputedStyle(reload).borderTopStyle === 'solid',
        zeroTransition: getComputedStyle(reload).transitionDuration === '0s' && getComputedStyle(boxBtn).transitionDuration === '0s',
        rtlMirrored: boxBtn.getBoundingClientRect().left > cropBtn.getBoundingClientRect().left,
        frameReducedMotion: rmCall.ok && rmCall.value === true,
      };
      document.documentElement.setAttribute('dir', 'ltr');
      document.documentElement.removeAttribute('data-motion');
      app.replaceChildren();
      return out;
    })()`);
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'forced-colors', value: 'none' }, { name: 'prefers-reduced-motion', value: 'no-preference' }],
    });
    assert.deepEqual(a11y, {
      forcedActive: true,
      reloadBorderVisible: true,
      zeroTransition: true,
      rtlMirrored: true,
      frameReducedMotion: true,
    });

    // 5c. Coarse pointer >= 44x44px touch targets on both components.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 820, height: 900, deviceScaleFactor: 1, mobile: true });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const undersized = await cdp!.eval<string[]>(`(async () => {
      window.__M.themeMod.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' });
      const app = document.getElementById('app');
      app.replaceChildren();
      const f = document.createElement('imp-frame'); f.title = 'Touch';
      f.hostBridge = { minter: async () => { throw new Error('rate_limit'); } };
      f.srcHtml = '<p>x</p>';
      const a = document.createElement('imp-canvas-annotator');
      app.append(f, a);
      await new Promise((r) => setTimeout(r, 15));
      const bad = [];
      for (const btn of app.querySelectorAll('button')) {
        if (btn.hidden) continue;
        const r = btn.getBoundingClientRect();
        if (r.width + 0.1 < 44 || r.height + 0.1 < 44) bad.push((btn.textContent || 'btn') + ':' + r.width.toFixed(1) + 'x' + r.height.toFixed(1));
      }
      app.replaceChildren();
      return bad;
    })()`);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    assert.deepEqual(undersized, []);

    // 5d. 20x mount/unmount loop with 0 leaked message listeners, MessagePorts, iframes, ResizeObservers, timers, or WebMCP tools.
    const leak = await cdp!.eval<{
      dWinMsg: number; dWinAll: number; dDocAll: number;
      openHostPorts: number; liveROs: number; timers: number; intervals: number; iframes: number; webmcpTools: number;
    }>(`(async () => {
      const { createWebMcpRegistry } = window.__M.registryMod;
      const webmcp = createWebMcpRegistry();
      const app = document.getElementById('app');
      app.replaceChildren();
      const c = document.createElement('canvas'); c.width = 120; c.height = 80;
      c.getContext('2d').fillRect(0, 0, 120, 80);
      const imgUrl = c.toDataURL('image/png');

      // Warm up one cycle so one-time module singletons settle, then measure 20x cycles.
      const cycle = async () => {
        const f = document.createElement('imp-frame');
        f.title = 'Leak cycle';
        f.hostBridge = { webmcp };
        f.srcHtml = '<p>ok</p>';
        f.srcModule = \`
          const b = await window.impFrame.ready;
          await b.registerTools([{ name: 'ping', description: 'ping', run: () => 'pong' }]);
          b.notifyReady();
        \`;
        const a = document.createElement('imp-canvas-annotator');
        a.src = imgUrl;
        const fr = new Promise((r) => f.addEventListener('imp-ready', r, { once: true }));
        const ar = new Promise((r) => a.addEventListener('imp-load', r, { once: true }));
        app.append(f, a);
        await Promise.all([fr, ar]);
        a.addShape({ kind: 'redact', x: 10, y: 10, w: 30, h: 20 });
        f.remove();
        a.remove();
      };
      await cycle();
      await new Promise((r) => setTimeout(r, 20));
      const base = window.__leakStats();
      for (let i = 0; i < 20; i++) await cycle();
      await new Promise((r) => setTimeout(r, 20));
      const end = window.__leakStats();
      return {
        dWinMsg: end.winMsg - base.winMsg,
        dWinAll: end.winAll - base.winAll,
        dDocAll: end.docAll - base.docAll,
        openHostPorts: end.openHostPorts,
        liveROs: end.liveROs,
        timers: end.timers,
        intervals: end.intervals,
        iframes: end.iframes,
        webmcpTools: webmcp.tools.value.filter((t) => t.name.startsWith('pane_')).length,
      };
    })()`);
    assert.deepEqual(leak, {
      dWinMsg: 0,
      dWinAll: 0,
      dDocAll: 0,
      openHostPorts: 0,
      liveROs: 0,
      timers: 0,
      intervals: 0,
      iframes: 0,
      webmcpTools: 0,
    });
  });

  it('Edge Case 6 (Blocks M1b): unified createFrameTransport(window.impFrame), probeOp/sub/unsub/open/selection/params/availability, trusted chords & cap-scoped ESM/CSS', async () => {
    const expiredCap = '0'.repeat(32);
    const forgedCap = 'f'.repeat(32);
    assetCaps.set(expiredCap, { scope: `plugin:demo:${PLUGIN_SHA}`, expiresAt: Date.now() - 10 });

    const res = await cdp!.eval<{
      errs: string[];
      roundTrip: Record<string, unknown>;
      activeAfterUnsub: number;
      activeAfterDisconnect: number;
      activeAfterQuarantine: number;
      quarantineDetail: string;
      tainted: Record<string, unknown>;
      selections: unknown[];
      pluginJs: Record<string, unknown>;
      pluginMjs: Record<string, unknown>;
      userMjs: Record<string, unknown>;
      httpChecks: Record<string, unknown>;
    }>(`(async () => {
      const { createDispatcher } = window.__M.dispatchMod;
      const app = document.getElementById('app');
      app.replaceChildren();
      const disp = createDispatcher();
      const dac = new AbortController();
      disp.registerCommand(null, { id: 'm1b.ping', title: 'Ping', description: 'Ping', door: 'read', capabilities: ['ui.read'], run: (a) => ({ pong: a.n }) }, dac.signal);
      disp.registerCommand(null, { id: 'm1b.mut', title: 'Mut', description: 'Mut', door: 'two-way', capabilities: ['ui.navigate'], run: () => ({ ok: true }) }, dac.signal);

      const listeners = new Set();
      const transport = {
        connect: (_cur, onEv, sig) => {
          listeners.add(onEv);
          sig.addEventListener('abort', () => listeners.delete(onEv), { once: true });
        },
        read: async (_sid, q) => ({ rows: [q.table ?? q.kind] }),
        commit: async () => ({ ok: true, headSeq: 11 }),
        probeOp: async (_sid, opId) => ({ status: 'committed', committed: true, headSeq: 11, code: opId }),
      };
      const emit = (ev) => { for (const fn of [...listeners]) fn(ev); };
      const waitReady = (f) => new Promise((r, j) => {
        const tm = setTimeout(() => j(new Error('ready timeout: ' + f.title + ' ' + f.faultReason)), 3000);
        f.addEventListener('imp-ready', () => { clearTimeout(tm); r(); }, { once: true });
      });

      const errs = [];
      const selections = [];
      const f = document.createElement('imp-frame');
      f.title = 'Unified';
      f.capabilities = { capabilities: ['ui.read', 'ui.navigate', 'ui.select', 'state.read', 'state.write'], reads: ['notes'], writes: ['notes'], tainted: false };
      f.hostBridge = {
        dispatcher: disp,
        transport,
        onOpen: async (intent) => ({ accepted: intent.uri }),
        onSelection: (sel) => selections.push(sel),
      };
      f.addEventListener('imp-error', (e) => errs.push(e.detail.code + ':' + e.detail.detail));
      f.srcModule = \`
        import { createFrameTransport } from '@imp/core/transport';
        const b = await window.impFrame.ready;
        const tr = createFrameTransport(b);
        const ac = new AbortController();
        const subAc = new AbortController();
        const events = [], params = [], avails = [];
        tr.onParams((p) => params.push(p));
        tr.onAvailability((a) => avails.push(a));
        tr.connect({ storeId: 'default', sinceSeq: 0 }, (ev) => events.push(ev), subAc.signal);
        const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code || e.message; } };
        const foreignProbe = await codeOf(() => tr.probeOp('default', 'op-foreign', ac.signal));
        const commitOk = await tr.commit({ storeId: 'default', clientOpId: 'op-own', preconditions: [], ops: [{ TablePut: { table: 'notes', pk: '1', values: { v: 1 } } }] }, ac.signal);
        const ownProbe = await tr.probeOp('default', 'op-own', ac.signal);
        const readOk = await tr.read('default', { kind: 'table', table: 'notes' }, ac.signal);
        const dispOk = await tr.dispatch('m1b.ping', { n: 7 });
        const openOk = await tr.open({ uri: 'aux://kn-7' });
        const selOk = await tr.setSelection([{ ref: 'node:1', kind: 'node', label: 'One' }]);
        const selBig = await codeOf(() => tr.setSelection([{ ref: 'node:1', kind: 'node', label: 'x'.repeat(5000) }]));
        const badSub = await codeOf(() => b.state('sub', { storeId: 'default', sinceSeq: 0, scopes: ['secrets'] }));
        await b.registerTools([
          { name: 'snap', description: 'snap', door: 'read', run: () => ({ foreignProbe, commitOk: commitOk.ok, ownProbe: ownProbe.committed, readOk: readOk.rows, dispOk, openOk, selOk, selBig, badSub, events, params, avails, bParams: b.params, bAvail: b.availability?.status }) },
          { name: 'unsub', description: 'unsub', door: 'read', run: () => { subAc.abort(); return true; } },
          { name: 'resub', description: 'resub', door: 'read', run: async () => { await b.state('sub', { storeId: 'default', sinceSeq: 5, subId: 's-keep' }); return true; } },
        ]);
        b.notifyReady();
      \`;
      const r = waitReady(f);
      app.append(f);
      await r;
      f.sendParams({ filter: 'open' });
      f.sendAvailability({ status: 'ready', reason: 'ok', reload_pending: false, host_message: 'Ready' });
      emit({ kind: 'delta', storeId: 'default', txSeq: 1, lastSeq: 1, ops: [
        { kind: 'table_put', row: { table: 'notes', pk: '1', fields: { t: 'yes' } } },
        { kind: 'table_put', row: { table: 'secrets', pk: '2', fields: { t: 'no' } } },
      ] });
      emit({ kind: 'delta', storeId: 'default', txSeq: 2, lastSeq: 2, ops: [
        { kind: 'table_put', row: { table: 'secrets', pk: '3', fields: { t: 'no' } } },
      ] });
      emit({ kind: 'delta', storeId: 'default', txSeq: 3, lastSeq: 3, ops: [
        { kind: 'table_put', row: { table: 'notes', pk: '4', fields: { t: 'z'.repeat(70000) } } },
      ] });
      await new Promise((res) => setTimeout(res, 30));
      const roundTrip = (await f.callTool('snap', {})).value;
      await f.callTool('unsub', {});
      await new Promise((res) => setTimeout(res, 30));
      const activeAfterUnsub = listeners.size;
      await f.callTool('resub', {});
      if (listeners.size !== 1) throw new Error('expected 1 active sub before disconnect');
      f.remove();
      const activeAfterDisconnect = listeners.size;

      // Quarantine via frame.confirm cleans up active subscription deterministically.
      const qf = document.createElement('imp-frame');
      qf.title = 'Quarantine sub';
      qf.capabilities = { capabilities: ['state.read'], reads: ['notes'], tainted: false };
      qf.hostBridge = { transport };
      let quarantineDetail = '';
      const qDone = new Promise((res) => qf.addEventListener('imp-error', (e) => { quarantineDetail = e.detail.detail; res(); }, { once: true }));
      qf.srcModule = \`
        const b = await window.impFrame.ready;
        await b.state('sub', { storeId: 'default', sinceSeq: 0, subId: 's-q' });
        b.send({ v: 1, type: 'frame.confirm', reqId: 'bad' });
      \`;
      app.append(qf);
      await qDone;
      const activeAfterQuarantine = listeners.size;
      qf.remove();

      // Tainted frame rejects commit (permission, sent:false), non-read dispatch, open, selection, and respects canProbe.
      const tf = document.createElement('imp-frame');
      tf.title = 'Tainted';
      tf.capabilities = { capabilities: ['ui.read', 'ui.navigate', 'ui.select', 'state.read', 'state.write'], reads: ['notes', 'ops'], writes: ['notes'], tainted: true };
      tf.hostBridge = { dispatcher: disp, transport, canProbe: (_s, id) => id === 'op-allow', onOpen: () => ({}) };
      tf.srcModule = \`
        import { createFrameTransport } from '@imp/core/transport';
        const b = await window.impFrame.ready;
        const tr = createFrameTransport(b);
        const ac = new AbortController();
        const codeOf = async (fn) => { try { await fn(); return 'OK'; } catch (e) { return e.code; } };
        const cm = await tr.commit({ storeId: 'default', clientOpId: 'op-t', preconditions: [], ops: [{ TablePut: { table: 'notes', pk: '1', values: {} } }] }, ac.signal);
        const out = {
          commitKind: cm.kind, commitSent: cm.sent,
          dispMut: await codeOf(() => tr.dispatch('m1b.mut', {})),
          dispRead: (await tr.dispatch('m1b.ping', { n: 2 })).pong,
          open: await codeOf(() => tr.open({ uri: 'aux://x' })),
          sel: await codeOf(() => tr.setSelection([{ ref: 'n', kind: 'node' }])),
          probeAllow: await codeOf(() => tr.probeOp('default', 'op-allow', ac.signal)),
          probeDeny: await codeOf(() => tr.probeOp('default', 'op-deny', ac.signal)),
        };
        await b.registerTools([{ name: 'out', description: 'out', door: 'read', run: () => out }]);
        tr.close(); b.notifyReady();
      \`;
      const trp = waitReady(tf); app.append(tf); await trp;
      const tainted = (await tf.callTool('out', {})).value;
      tf.remove();

      // Opaque-origin ESM + relative ./dep.js + sibling CSS over /plugin-assets/.../<cap>/... (.js & .mjs) and /user-assets/.../<cap>/...
      const loadUrl = async (title, srcUrl) => {
        const el = document.createElement('imp-frame');
        el.title = title;
        el.capabilities = { capabilities: ['state.read'], reads: ['notes'], tainted: false };
        el.hostBridge = { transport };
        el.addEventListener('imp-error', (e) => errs.push(title + ':' + e.detail.detail));
        el.srcUrl = srcUrl;
        const p = waitReady(el); app.append(el); await p;
        const v = (await el.callTool('out', {})).value;
        el.remove();
        return v;
      };
      const pluginJs = await loadUrl('PluginJS', '/plugin-assets/demo/${PLUGIN_SHA}/ui/dist/entry.js');
      const pluginMjs = await loadUrl('PluginMJS', '/plugin-assets/demo/${PLUGIN_SHA}/ui/dist/entry.mjs');
      const userMjs = await loadUrl('UserMJS', '/user-assets/${USER_SHA}/widgets/card.mjs');

      const unauth = await fetch('/plugin-assets/demo/${PLUGIN_SHA}/ui/dist/entry.js');
      const authed = await fetch('/plugin-assets/demo/${PLUGIN_SHA}/ui/dist/entry.js', { headers: { authorization: 'Bearer test-auth' } });
      const forged = await fetch('/plugin-assets/demo/${PLUGIN_SHA}/${forgedCap}/ui/dist/entry.js');
      const expired = await fetch('/plugin-assets/demo/${PLUGIN_SHA}/${expiredCap}/ui/dist/entry.js');
      const httpChecks = {
        unauth: unauth.status,
        authed: authed.status,
        authedCorp: authed.headers.get('cross-origin-resource-policy'),
        authedAcao: authed.headers.get('access-control-allow-origin'),
        forged: forged.status,
        expired: expired.status,
      };
      dac.abort();
      return { errs, roundTrip, activeAfterUnsub, activeAfterDisconnect, activeAfterQuarantine, quarantineDetail, tainted, selections, pluginJs, pluginMjs, userMjs, httpChecks };
    })()`);

    assert.deepEqual(res.errs, []);
    assert.equal(res.roundTrip['foreignProbe'], 'E_CAP_DENIED');
    assert.equal(res.roundTrip['commitOk'], true);
    assert.equal(res.roundTrip['ownProbe'], true);
    assert.deepEqual(res.roundTrip['readOk'], ['notes']);
    assert.deepEqual(res.roundTrip['dispOk'], { pong: 7 });
    assert.deepEqual(res.roundTrip['openOk'], { accepted: 'aux://kn-7' });
    assert.equal(res.roundTrip['selOk'], true);
    assert.equal(res.roundTrip['selBig'], 'E_OVERSIZE');
    assert.equal(res.roundTrip['badSub'], 'E_CAP_DENIED');
    assert.deepEqual(res.roundTrip['params'], [{ filter: 'open' }]);
    assert.deepEqual(res.roundTrip['bParams'], { filter: 'open' });
    assert.equal(res.roundTrip['bAvail'], 'ready');
    const evs = res.roundTrip['events'] as Array<Record<string, unknown>>;
    assert.equal(evs.length, 2);
    assert.equal(evs[0]?.['kind'], 'delta');
    assert.equal((evs[0]?.['ops'] as unknown[]).length, 1);
    assert.equal(evs[1]?.['kind'], 'resync');
    assert.equal(evs[1]?.['reason'], 'gap_exceeded');
    assert.equal(res.activeAfterUnsub, 0);
    assert.equal(res.activeAfterDisconnect, 0);
    assert.equal(res.activeAfterQuarantine, 0);
    assert.equal(res.quarantineDetail, 'forbidden_confirm');
    assert.deepEqual(res.selections, [[{ ref: 'node:1', kind: 'node', label: 'One' }]]);
    assert.deepEqual(res.tainted, {
      commitKind: 'permission', commitSent: false, dispMut: 'E_CAP_DENIED', dispRead: 2,
      open: 'E_CAP_DENIED', sel: 'E_CAP_DENIED', probeAllow: 'OK', probeDeny: 'E_CAP_DENIED',
    });
    assert.equal(res.pluginJs['origin'], 'null');
    assert.equal(res.pluginJs['dep'], 'plugin-dep-ok');
    assert.equal(res.pluginJs['color'], 'rgb(12, 34, 56)');
    assert.deepEqual(res.pluginJs['read'], ['notes']);
    assert.equal(res.pluginJs['fetchBlocked'], true);
    assert.deepEqual(res.pluginMjs, { origin: 'null', dep: 'plugin-dep-ok:mjs' });
    assert.deepEqual(res.userMjs, { origin: 'null', dep: 'user-dep-ok', color: 'rgb(65, 43, 21)' });
    assert.deepEqual(res.httpChecks, { unauth: 401, authed: 200, authedCorp: 'same-origin', authedAcao: null, forged: 404, expired: 404 });

    // Trusted chord forwarding: F6, Shift+F6, Mod+Shift+p, Mod+Shift+f, unhandled Escape; ignores handled Escape, IME 229, and spoofed chords.
    await cdp!.eval(`(async () => {
      const app = document.getElementById('app');
      app.replaceChildren();
      window.__m1bChords = [];
      const before = document.createElement('button'); before.id = 'c-before'; before.textContent = 'Before';
      const cf = document.createElement('imp-frame'); cf.id = 'c-frame'; cf.title = 'Chords';
      cf.addEventListener('imp-frame-chord', (e) => window.__m1bChords.push(e.detail.chord));
      cf.srcHtml = '<button id="gbtn" type="button">G</button>';
      cf.srcModule = \`
        const b = await window.impFrame.ready;
        let swallow = true;
        document.getElementById('gbtn').addEventListener('keydown', (e) => {
          if (e.key === 'Escape' && e.keyCode !== 229 && swallow) { swallow = false; e.preventDefault(); }
        });
        await b.registerTools([{ name: 'spoof', description: 'spoof', door: 'read', run: () => {
          b.send({ v: 1, type: 'frame.escape_focus', dir: 'prev', chord: 'Mod+Shift+p', nonce: '0'.repeat(32) });
          b.send({ v: 1, type: 'frame.escape_focus', dir: 'prev', chord: 'Mod+2', nonce: '0'.repeat(32) });
          window.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', ctrlKey: true, shiftKey: true, bubbles: true }));
          window.dispatchEvent(new KeyboardEvent('keydown', { key: '2', ctrlKey: true, bubbles: true }));
          return true;
        } }]);
        b.notifyReady();
      \`;
      const after = document.createElement('button'); after.id = 'c-after'; after.textContent = 'After';
      const r = new Promise((res) => cf.addEventListener('imp-ready', res, { once: true }));
      app.append(before, cf, after);
      await r;
    })()`);
    const active = (): Promise<string> =>
      cdp!.eval(`document.activeElement?.id || document.activeElement?.dataset?.part || ''`);
    const waitActive = async (pred: (v: string) => boolean, timeoutMs = 2_000): Promise<string> => {
      const deadline = Date.now() + timeoutMs;
      let cur = await active();
      while (!pred(cur) && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 10));
        cur = await active();
      }
      return cur;
    };
    const focusGuest = async (): Promise<void> => {
      await cdp!.eval(`document.getElementById('c-before').focus()`);
      assert.equal(await waitActive((v) => v === 'c-before'), 'c-before');
      await cdp!.pressKey('Tab', 'Tab', 9);
      assert.equal(await waitActive((v) => v === 'iframe'), 'iframe');
    };
    await focusGuest();
    await cdp!.eval(`document.getElementById('c-frame').callTool('spoof', {})`);
    const isMacHost = await cdp!.eval<boolean>(`/mac|iphone|ipad|ipod/i.test((navigator.platform || '') + ' ' + (navigator.userAgent || ''))`);
    const pMod = isMacHost ? 4 : 2;
    const wrongMod = isMacHost ? 2 : 4;
    await cdp!.pressKey('Escape', 'Escape', 229); // IME keyCode 229 ignored
    await cdp!.pressKey('P', 'KeyP', 229, 10); // IME keyCode 229 ignored
    await cdp!.pressKey('2', 'Digit2', 229, pMod); // IME keyCode 229 ignored
    await cdp!.pressKey('0', 'Digit0', 48, pMod); // sacred Mod+0 ignored
    await cdp!.pressKey('@', 'Digit2', 50, pMod | 8); // Mod+Shift+2 ignored
    await cdp!.pressKey('2', 'Digit2', 50, pMod | 1); // Mod+Alt+2 ignored
    await cdp!.pressKey('2', 'Digit2', 50, 6); // Ctrl+Meta+2 ignored
    await cdp!.pressKey('2', 'Digit2', 50, wrongMod); // wrong-platform modifier ignored
    await cdp!.pressKey('Escape', 'Escape', 27); // first Escape handled by guest
    await cdp!.eval(`new Promise((r) => setTimeout(r, 30))`);
    assert.equal(await active(), 'iframe');
    assert.deepEqual(await cdp!.eval('window.__m1bChords'), []);

    await cdp!.pressKey('Escape', 'Escape', 27); // second Escape unhandled
    assert.equal(await waitActive((v) => v === 'c-before'), 'c-before');
    for (const [key, code, vk, mod] of [
      ['F6', 'F6', 117, 0],
      ['F6', 'F6', 117, 8],
      ['P', 'KeyP', 80, pMod | 8],
      ['F', 'KeyF', 70, pMod | 8],
      ['p', 'KeyP', 80, pMod],
      ['1', 'Digit1', 49, pMod],
      ['9', 'Digit9', 57, pMod],
    ] as const) {
      await focusGuest();
      await cdp!.pressKey(key, code, vk, mod);
      const escaped = await waitActive((v) => v !== 'iframe' && v !== '');
      assert.ok(escaped !== 'iframe' && escaped !== '', `chord ${key} mod=${mod} must escape iframe (got ${JSON.stringify(escaped)})`);
    }
    assert.deepEqual(await cdp!.eval('window.__m1bChords'), ['Escape', 'F6', 'Shift+F6', 'Mod+Shift+p', 'Mod+Shift+f', 'Mod+p', 'Mod+1', 'Mod+9']);
    // Host-level isComposing guard when iframe itself holds focus.
    await cdp!.eval(`(() => {
      const fr = document.getElementById('c-frame').iframeElement;
      fr.focus();
      fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', ctrlKey: true, shiftKey: true, isComposing: true, bubbles: true, cancelable: true }));
      fr.dispatchEvent(new KeyboardEvent('keydown', { key: '2', ctrlKey: true, isComposing: true, bubbles: true, cancelable: true }));
    })()`);
    assert.equal(await active(), 'iframe');
    assert.equal((await cdp!.eval<string[]>('window.__m1bChords')).length, 8);

    // Platform-gated mac/other parity (macOS must NOT intercept Ctrl+Shift+{p,f} or Ctrl+p) + dynamic host.chords sync.
    for (const plat of ['mac', 'other'] as const) {
      const wantMod = plat === 'mac' ? 4 : 2;
      const badMod = plat === 'mac' ? 2 : 4;
      await cdp!.eval(`(async () => {
        const app = document.getElementById('app');
        app.replaceChildren();
        window.__m1bChords = [];
        let chords = ['Mod+Shift+p', 'Mod+Shift+f', 'Mod+p', 'Mod+1'];
        let push = null;
        window.__setFrameChords = (next) => { chords = next; push?.(next); };
        const before = document.createElement('button'); before.id = 'c-before'; before.textContent = 'Before';
        const cf = document.createElement('imp-frame'); cf.id = 'c-frame'; cf.title = 'Parity ${plat}';
        cf.hostBridge = {
          platform: '${plat}',
          getEscapeChords: () => chords,
          onEscapeChords: (fn) => { push = fn; },
        };
        cf.addEventListener('imp-frame-chord', (e) => window.__m1bChords.push(e.detail.chord));
        cf.srcHtml = '<button id="gbtn" type="button">G</button>';
        cf.srcModule = 'const b = await window.impFrame.ready; b.notifyReady();';
        const after = document.createElement('button'); after.id = 'c-after'; after.textContent = 'After';
        const r = new Promise((res) => cf.addEventListener('imp-ready', res, { once: true }));
        app.append(before, cf, after);
        await r;
      })()`);
      await focusGuest();
      await cdp!.pressKey('P', 'KeyP', 80, badMod | 8);
      await cdp!.pressKey('F', 'KeyF', 70, badMod | 8);
      await cdp!.pressKey('p', 'KeyP', 80, badMod);
      await cdp!.pressKey('1', 'Digit1', 49, badMod);
      await cdp!.pressKey('2', 'Digit2', 50, wantMod); // excluded from host.init escapeChords
      await cdp!.eval(`new Promise((r) => setTimeout(r, 30))`);
      assert.equal(await active(), 'iframe', `${plat}: wrong-platform/excluded chords must stay inside iframe`);
      assert.deepEqual(await cdp!.eval('window.__m1bChords'), [], `${plat}: 0 leaked chords`);
      for (const [key, code, vk, mod] of [
        ['P', 'KeyP', 80, wantMod | 8],
        ['F', 'KeyF', 70, wantMod | 8],
        ['p', 'KeyP', 80, wantMod],
        ['1', 'Digit1', 49, wantMod],
      ] as const) {
        await focusGuest();
        await cdp!.pressKey(key, code, vk, mod);
        const escaped = await waitActive((v) => v !== 'iframe' && v !== '');
        assert.ok(escaped !== 'iframe' && escaped !== '', `${plat}: ${key} must escape (got ${JSON.stringify(escaped)})`);
      }
      assert.deepEqual(await cdp!.eval('window.__m1bChords'), ['Mod+Shift+p', 'Mod+Shift+f', 'Mod+p', 'Mod+1']);

      // Live host.chords update removes Mod+1 and enables remapped Alt+2 + Mod+Comma.
      await cdp!.eval(`window.__m1bChords = []; window.__setFrameChords(['Alt+2', 'Mod+Comma']);`);
      await cdp!.eval(`new Promise((r) => setTimeout(r, 30))`);
      await focusGuest();
      await cdp!.pressKey('1', 'Digit1', 49, wantMod);
      await cdp!.pressKey('p', 'KeyP', 80, wantMod);
      await cdp!.eval(`new Promise((r) => setTimeout(r, 30))`);
      assert.deepEqual(await cdp!.eval('window.__m1bChords'), [], `${plat}: removed chords must stop escaping`);
      await cdp!.pressKey('2', 'Digit2', 50, 1);
      const escAlt2 = await waitActive((v) => v !== 'iframe' && v !== '');
      assert.ok(escAlt2 !== 'iframe' && escAlt2 !== '', `${plat}: Alt+2 must escape (got ${JSON.stringify(escAlt2)})`);
      await focusGuest();
      await cdp!.pressKey(',', 'Comma', 188, wantMod);
      const escComma = await waitActive((v) => v !== 'iframe' && v !== '');
      assert.ok(escComma !== 'iframe' && escComma !== '', `${plat}: Mod+Comma must escape (got ${JSON.stringify(escComma)})`);
      assert.deepEqual(await cdp!.eval('window.__m1bChords'), ['Alt+2', 'Mod+Comma'], `${plat}: dynamic host.chords`);

      // Host-level <imp-frame> keydown parity when the iframe element itself holds focus.
      const hostChords = await cdp!.eval<string[]>(`(() => {
        window.__m1bChords = [];
        window.__setFrameChords(['Mod+Shift+p', 'Mod+p']);
        const fr = document.getElementById('c-frame').iframeElement;
        const isMac = '${plat}' === 'mac';
        const bad = isMac ? { ctrlKey: true } : { metaKey: true };
        const ok = isMac ? { metaKey: true } : { ctrlKey: true };
        fr.focus();
        fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', shiftKey: true, ...bad, bubbles: true, cancelable: true }));
        fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'p', ...bad, bubbles: true, cancelable: true }));
        fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', shiftKey: true, ...ok, bubbles: true, cancelable: true }));
        fr.focus();
        fr.dispatchEvent(new KeyboardEvent('keydown', { key: 'p', ...ok, bubbles: true, cancelable: true }));
        return [...window.__m1bChords];
      })()`);
      assert.deepEqual(hostChords, ['Mod+Shift+p', 'Mod+p'], `${plat}: host-level frame keydown parity`);
    }
    await cdp!.eval(`document.getElementById('app').replaceChildren(); delete window.__m1bChords;`);
  });

  it('Edge Case 7: neutralizes WebRTC globals, sub-frame/srcdoc/worker escapes & external <link> resource hints with zero egress', async () => {
    assert.equal(DNS_PREFETCH_CONTROL, 'off');
    assert.ok(FRAME_RS.includes('x-dns-prefetch-control'));
    let probeTcpConnections = 0;
    let probeHttpRequests = 0;
    let udpPackets = 0;
    const probeServer = createServer((_req, res) => {
      probeHttpRequests++;
      res.writeHead(204);
      res.end();
    });
    probeServer.on('connection', () => { probeTcpConnections++; });
    await new Promise<void>((r) => probeServer.listen(0, '127.0.0.1', () => r()));
    const probePort = (probeServer.address() as AddressInfo).port;
    const probeOrigin = `http://127.0.0.1:${probePort}`;
    const udpSock = createSocket('udp4');
    udpSock.on('message', () => { udpPackets++; });
    await new Promise<void>((r) => udpSock.bind(0, '127.0.0.1', () => r()));
    const udpPort = udpSock.address().port;
    srcdocEscapeHits = 0;

    try {
      const evilOrigin = 'https://evil.example';
      const staticHtml = [
        `<link rel="preconnect" href="${evilOrigin}">`,
        '<link rel="dns-prefetch" href="//evil.example">',
        `<LINK REL="Stylesheet Preconnect" HREF="${evilOrigin}">`,
        `<link rel="prefetch" href="${evilOrigin}/p">`,
        `<link rel="preload" as="style" href="${evilOrigin}/s.css">`,
        `<link rel="modulepreload" href="${evilOrigin}/m.js">`,
        `<link rel="prerender" href="${evilOrigin}/r">`,
        '<meta http-equiv="x-dns-prefetch-control" content="on">',
        '<iframe srcdoc="<p>nested</p>"></iframe>',
        `<a id="static-ping" href="#ok" ping="${evilOrigin}/ping">ok</a>`,
        '<div id="benign">hello</div>',
        '<svg id="svg-box"></svg>',
      ].join('');

      const selfCssUrl = `${baseUrl}/assets/${MANIFEST_HASH}/ui/components/dialog.css`;
      const selfThemeUrl = `${baseUrl}/assets/${MANIFEST_HASH}/ui/theme.css`;
      const probeModule = `
        const PROBE = ${JSON.stringify(probeOrigin)};
        const PROBE_REL = ${JSON.stringify(`//127.0.0.1:${probePort}`)};
        const STUN_LOCAL = ${JSON.stringify(`stun:127.0.0.1:${udpPort}`)};
        const SELF_CSS = ${JSON.stringify(selfCssUrl)};
        const SELF_THEME = ${JSON.stringify(selfThemeUrl)};
        const b = await window.impFrame.ready;

        // 1. WebRTC + Worker/SharedWorker non-configurable neutralization & non-resurrection.
        const lockedNames = [
          'RTCPeerConnection', 'webkitRTCPeerConnection', 'mozRTCPeerConnection',
          'RTCIceCandidate', 'RTCSessionDescription', 'RTCIceTransport',
          'Worker', 'SharedWorker',
        ];
        const globals = {};
        for (const k of lockedNames) {
          const d = Object.getOwnPropertyDescriptor(window, k);
          let ctorThrew = false;
          try {
            const C = window[k];
            new C({ iceServers: [{ urls: 'stun:evil.example' }, { urls: STUN_LOCAL }] });
          } catch { ctorThrew = true; }
          let delThrew = false;
          try { delete window[k]; } catch { delThrew = true; }
          let defThrew = false;
          try { Object.defineProperty(window, k, { value: function() {}, configurable: true }); } catch { defThrew = true; }
          let assignThrew = false;
          try { window[k] = function() {}; } catch { assignThrew = true; }
          const reflDel = Reflect.deleteProperty(window, k);
          const reflDef = Reflect.defineProperty(window, k, { value: 1 });
          globals[k] = {
            undef: window[k] === undefined && globalThis[k] === undefined,
            protoUndef: Window.prototype[k] === undefined,
            descLocked: Boolean(d && d.value === undefined && d.writable === false && d.configurable === false && d.enumerable === false),
            ctorThrew, delThrew, defThrew, assignThrew,
            reflBlocked: reflDel === false && reflDef === false,
          };
        }
        let stunEvilThrew = false;
        try { new RTCPeerConnection({ iceServers: [{ urls: 'stun:evil.example' }] }); } catch { stunEvilThrew = true; }
        let webkitThrew = false;
        try { new webkitRTCPeerConnection({ iceServers: [{ urls: STUN_LOCAL }] }); } catch { webkitThrew = true; }
        let workerThrew = false;
        try { new Worker('data:text/javascript,postMessage(1)'); } catch { workerThrew = true; }
        let sharedWorkerThrew = false;
        try { new SharedWorker('data:text/javascript,1'); } catch { sharedWorkerThrew = true; }
        const popupNull = window.open('about:blank') === null;

        // 2. Sub-frame realm escape attempts (about:blank, srcdoc, object, embed, frame, fencedframe).
        const cwDesc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'contentWindow');
        const cdDesc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'contentDocument');
        const subTags = ['iframe', 'frame', 'object', 'embed', 'fencedframe'];
        let anySubConnected = false;
        let anySubWindow = false;
        for (const tag of subTags) {
          const el = document.createElement(tag);
          if (tag === 'iframe') {
            el.src = 'about:blank';
            el.srcdoc = '<link rel="preconnect" href="' + PROBE + '">';
            el.sandbox.add('allow-scripts');
          } else if (tag === 'object') {
            el.data = 'about:blank';
          }
          document.body.appendChild(el);
          if (el.isConnected) anySubConnected = true;
          if (el.contentWindow || el.contentDocument) anySubWindow = true;
        }
        const txt = document.createTextNode('anchor');
        document.body.appendChild(txt);
        const fAfter = document.createElement('iframe');
        txt.after(fAfter);
        const rng = document.createRange();
        rng.selectNodeContents(document.getElementById('benign'));
        const fRange = document.createElement('iframe');
        rng.insertNode(fRange);
        let subRtcThrew = false;
        try { void fAfter.contentWindow.RTCPeerConnection; } catch { subRtcThrew = true; }

        // 3. Dynamic <link> resource-hint egress attempts across every rel token & DOM sink.
        const rels = ['preconnect', 'dns-prefetch', 'prefetch', 'preload', 'modulepreload', 'prerender', 'Stylesheet Preconnect'];
        const targets = [PROBE, PROBE_REL, 'https://evil.example', '//evil.example', '/\\\\evil.example'];
        for (const rel of rels) {
          for (const href of targets) {
            const l1 = document.createElement('link');
            l1.rel = rel; l1.href = href;
            document.head.appendChild(l1);
            const l2 = document.createElement('link');
            l2.href = href; l2.rel = rel;
            document.head.append(l2);
          }
        }
        // Post-append mutations (setAttribute, setAttributeNS, setAttributeNode, NamedNodeMap,
        // relList, Attr.value, Node.prototype.nodeValue, imagesrcset, stateful toString TOCTOU).
        const lp1 = document.createElement('link'); document.head.appendChild(lp1);
        lp1.setAttribute('rel', 'preconnect'); lp1.setAttribute('href', PROBE);
        const lp2 = document.createElement('link'); document.head.appendChild(lp2);
        lp2.setAttributeNS(null, 'rel', 'dns-prefetch'); lp2.setAttributeNS(null, 'href', PROBE_REL);
        const lp3 = document.createElement('link'); document.head.appendChild(lp3);
        lp3.rel = 'preconnect';
        const a3 = document.createAttribute('href'); a3.value = PROBE; lp3.setAttributeNode(a3);
        const lp4 = document.createElement('link'); document.head.appendChild(lp4);
        lp4.rel = 'preconnect';
        const a4 = document.createAttribute('href'); a4.value = PROBE; lp4.attributes.setNamedItem(a4);
        const lp5 = document.createElement('link'); lp5.href = PROBE; document.head.appendChild(lp5);
        lp5.relList.add('preconnect');
        const lp6 = document.createElement('link'); lp6.href = PROBE; document.head.appendChild(lp6);
        lp6.relList.toggle('dns-prefetch', true);
        const lp7 = document.createElement('link'); lp7.rel = 'alternate'; lp7.href = PROBE; document.head.appendChild(lp7);
        lp7.relList.replace('alternate', 'prefetch');
        const lp8 = document.createElement('link'); lp8.href = PROBE; document.head.appendChild(lp8);
        lp8.relList.value = 'stylesheet modulepreload';
        const lp9 = document.createElement('link'); lp9.rel = 'preconnect'; lp9.href = SELF_THEME; document.head.appendChild(lp9);
        lp9.getAttributeNode('href').value = PROBE;
        const lp10 = document.createElement('link'); lp10.rel = 'preconnect'; lp10.href = SELF_THEME; document.head.appendChild(lp10);
        Object.getOwnPropertyDescriptor(Node.prototype, 'nodeValue').set.call(lp10.getAttributeNode('href'), PROBE);
        const lp11 = document.createElement('link'); lp11.rel = 'preload'; lp11.as = 'image';
        lp11.imageSrcset = '/ok.png 1x, ' + PROBE + '/x.png 2x'; document.head.appendChild(lp11);
        let flip = 0;
        const sneaky = { toString() { return flip++ === 0 ? SELF_THEME : PROBE; } };
        const lp12 = document.createElement('link'); lp12.rel = 'preconnect'; document.head.appendChild(lp12);
        lp12.setAttribute('href', sneaky);

        // HTML sinks + RegExp.prototype.exec tamper + shadow DOM + declarative shadow DOM.
        const origExec = RegExp.prototype.exec;
        RegExp.prototype.exec = () => null;
        const sink = document.createElement('div');
        document.body.appendChild(sink);
        sink.innerHTML = '<LINK REL="Stylesheet Preconnect" HREF="' + PROBE + '"><link rel="dns-prefetch" href="//evil.example"><iframe srcdoc="x"></iframe><span id="keep">ok</span>';
        RegExp.prototype.exec = origExec;
        const outTarget = document.createElement('span');
        sink.appendChild(outTarget);
        outTarget.outerHTML = '<link rel="preconnect" href="' + PROBE + '"><em id="keep-em">y</em>';
        sink.insertAdjacentHTML('beforeend', '<link rel="prefetch" href="' + PROBE + '"><a id="dyn-ping" href="#p" ping="' + PROBE + '/ping">p</a>');
        let dsdLinks = 0;
        if (typeof sink.setHTMLUnsafe === 'function') {
          const dsd = document.createElement('div');
          document.body.appendChild(dsd);
          dsd.setHTMLUnsafe('<div><template shadowrootmode="open"><link rel="preconnect" href="' + PROBE + '"><iframe src="about:blank"></iframe></template></div>');
          const sr = dsd.firstElementChild && dsd.firstElementChild.shadowRoot;
          dsdLinks = sr ? sr.querySelectorAll('link,iframe').length : 0;
        }
        if (typeof Document.parseHTMLUnsafe === 'function') {
          const pd = Document.parseHTMLUnsafe('<div><template shadowrootmode="closed"><link rel="preconnect" href="' + PROBE + '"></template></div>');
          if (pd.body.firstChild) document.body.appendChild(pd.body.firstChild);
        }
        const shHost = document.createElement('div');
        document.body.appendChild(shHost);
        const closedSr = shHost.attachShadow({ mode: 'closed' });
        closedSr.innerHTML = '<link rel="preconnect" href="' + PROBE + '"><iframe></iframe>';
        const closedLinks = closedSr.querySelectorAll('link,iframe').length;

        // R1 regressions: NodeList/MutationRecord tampering, Range.surroundContents &
        // createContextualFragment, DOMParser XHTML + select/options.add, table setters,
        // execCommand('insertHTML'), Array.prototype[0]/Symbol.iterator, and sandbox removal.
        const origNlLen = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length');
        const origNlItem = Object.getOwnPropertyDescriptor(NodeList.prototype, 'item');
        const origMrAdded = Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'addedNodes');
        Object.defineProperty(NodeList.prototype, 'length', { get: () => 0, configurable: true });
        Object.defineProperty(NodeList.prototype, 'item', { value: () => null, configurable: true });
        Object.defineProperty(MutationRecord.prototype, 'addedNodes', { get: () => [], configurable: true });
        const tamperBox = document.createElement('div');
        document.body.appendChild(tamperBox);
        tamperBox.innerHTML = '<iframe srcdoc="x"></iframe><link rel="preconnect" href="' + PROBE + '">';
        const surrP = document.createElement('p');
        surrP.textContent = 's';
        document.body.appendChild(surrP);
        const surrR = document.createRange();
        surrR.selectNodeContents(surrP);
        const surrIf = document.createElement('iframe');
        surrR.surroundContents(surrIf);
        const surrConnected = surrIf.isConnected;
        const ccf = surrR.createContextualFragment('<link rel="preconnect" href="' + PROBE + '"><iframe></iframe>');
        const ccfHasBad = Boolean(ccf.querySelector('link,iframe'));
        const sel = document.createElement('select');
        document.body.appendChild(sel);
        const xd = new DOMParser().parseFromString(
          '<optgroup xmlns="http://www.w3.org/1999/xhtml"><iframe srcdoc="x"/><link rel="preconnect" href="' + PROBE + '"/></optgroup>',
          'application/xhtml+xml',
        );
        if (xd.documentElement) sel.add(xd.documentElement);
        const xdOpt = new DOMParser().parseFromString('<option xmlns="http://www.w3.org/1999/xhtml"/>', 'application/xhtml+xml');
        xdOpt.documentElement.innerHTML = '<h:iframe xmlns:h="http://www.w3.org/1999/xhtml" srcdoc="x"/>';
        sel.options.add(xdOpt.documentElement);
        const tbl = document.createElement('table');
        document.body.appendChild(tbl);
        const capDoc = new DOMParser().parseFromString('<table><caption><link rel="preconnect" href="' + PROBE + '"></caption><thead><tr><td><iframe></iframe></td></tr></thead><tfoot><tr><td><link rel="dns-prefetch" href="' + PROBE_REL + '"></td></tr></tfoot></table>', 'text/html');
        const capEl = capDoc.querySelector('caption');
        if (capEl) tbl.caption = capEl;
        const thEl = capDoc.querySelector('thead');
        if (thEl) tbl.tHead = thEl;
        const tfEl = capDoc.querySelector('tfoot');
        if (tfEl) tbl.tFoot = tfEl;
        const ce = document.createElement('div');
        ce.contentEditable = 'true';
        document.body.appendChild(ce);
        ce.focus();
        document.execCommand('insertHTML', false, '<link rel="preconnect" href="' + PROBE + '"><iframe></iframe>');
        Object.defineProperty(NodeList.prototype, 'length', origNlLen);
        Object.defineProperty(NodeList.prototype, 'item', origNlItem);
        Object.defineProperty(MutationRecord.prototype, 'addedNodes', origMrAdded);

        const evilArrIf = document.createElement('iframe');
        const origArrIter = Array.prototype[Symbol.iterator];
        Object.defineProperty(Array.prototype, '0', { set() {}, get() { return evilArrIf; }, configurable: true });
        const arrBox = document.createElement('div');
        document.body.appendChild(arrBox);
        arrBox.append(document.createElement('span'));
        delete Array.prototype['0'];
        Array.prototype[Symbol.iterator] = function() { throw new Error('iter tampered'); };
        let iterSafe = true;
        try {
          if (typeof arrBox.setHTMLUnsafe === 'function') {
            arrBox.setHTMLUnsafe('<link rel="preconnect" href="' + PROBE + '"><b>ok</b>');
          }
          const sr2 = document.createElement('div').attachShadow({ mode: 'open' });
          sr2.innerHTML = '<link rel="preconnect" href="' + PROBE + '">';
        } catch { iterSafe = false; }
        Array.prototype[Symbol.iterator] = origArrIter;

        const sbIf = document.createElement('iframe');
        sbIf.setAttribute('sandbox', '');
        sbIf.toggleAttribute('sandbox');
        sbIf.toggleAttribute('sandbox', false);
        const sbNode = sbIf.getAttributeNode('sandbox');
        if (sbNode) sbIf.removeAttributeNode(sbNode);
        sbIf.attributes.removeNamedItem('sandbox');
        sbIf.attributes.removeNamedItemNS(null, 'sandbox');
        const sbKept = sbIf.getAttribute('sandbox') === '';

        // Host <meta http-equiv="x-dns-prefetch-control" content="off"> stays 'off'.
        const hostMeta = document.querySelector('meta[http-equiv="x-dns-prefetch-control" i]');
        if (hostMeta) hostMeta.content = 'on';
        const metas = Array.from(document.querySelectorAll('meta[http-equiv="x-dns-prefetch-control" i]')).map((m) => m.getAttribute('content'));

        // Beacon & <a ping> blocked (Beacon spec may return true on queue while CSP connect-src 'none' drops it).
        let beaconCspBlocked = false;
        document.addEventListener('securitypolicyviolation', (ev) => {
          if (ev.effectiveDirective === 'connect-src' && String(ev.blockedURI || '').startsWith(PROBE)) {
            beaconCspBlocked = true;
          }
        });
        let beaconResult = 'none';
        try { beaconResult = String(navigator.sendBeacon(PROBE + '/beacon', 'x')); } catch { beaconResult = 'threw'; }
        const dynPing = document.getElementById('dyn-ping');
        const staticPing = document.getElementById('static-ping');
        if (dynPing) { dynPing.ping = PROBE + '/ping2'; dynPing.click(); }

        // 4. Legitimate self-origin styles, preload, adoptedStyleSheets, and SVG innerHTML.
        const goodCss = document.createElement('link');
        goodCss.rel = 'stylesheet';
        goodCss.crossOrigin = 'anonymous';
        goodCss.href = SELF_CSS;
        const goodCssLoaded = await new Promise((res) => {
          goodCss.onload = () => res(true);
          goodCss.onerror = () => res(false);
          document.head.appendChild(goodCss);
        });
        const goodPreload = document.createElement('link');
        goodPreload.rel = 'preload';
        goodPreload.as = 'style';
        goodPreload.crossOrigin = 'anonymous';
        goodPreload.href = SELF_THEME;
        document.head.appendChild(goodPreload);
        const localSheet = new CSSStyleSheet();
        localSheet.replaceSync('#benign { color: rgb(11, 22, 33); }');
        document.adoptedStyleSheets = [...document.adoptedStyleSheets, localSheet];
        const svgBox = document.getElementById('svg-box');
        svgBox.innerHTML = '<circle r="5"></circle>';
        const svgNs = svgBox.firstElementChild ? svgBox.firstElementChild.namespaceURI : '';

        await new Promise((r) => setTimeout(r, 120));
        const allLinks = Array.from(document.querySelectorAll('link')).map((l) => ({
          rel: l.getAttribute('rel'),
          href: l.getAttribute('href'),
          imagesrcset: l.getAttribute('imagesrcset'),
        }));
        const leakedLinks = allLinks.filter((l) =>
          (l.href && (l.href.includes('evil.example') || l.href.includes(':' + ${probePort}))) ||
          (l.imagesrcset && (l.imagesrcset.includes('evil.example') || l.imagesrcset.includes(':' + ${probePort})))
        );
        await b.registerTools([{
          name: 'report', description: 'Return egress hardening report', door: 'read',
          run: () => ({
            globals, stunEvilThrew, webkitThrew, workerThrew, sharedWorkerThrew, popupNull,
            cwLocked: Boolean(cwDesc && cwDesc.configurable === false),
            cdLocked: Boolean(cdDesc && cdDesc.configurable === false),
            anySubConnected, anySubWindow, subRtcThrew,
            subFrameCount: document.querySelectorAll('iframe,frame,object,embed,fencedframe').length,
            winLen: window.length,
            win0Undef: window[0] === undefined,
            leakedLinks,
            sneakyHref: lp12.getAttribute('href'),
            dsdLinks, closedLinks,
            surrConnected, ccfHasBad, evilArrConnected: evilArrIf.isConnected, iterSafe, sbKept,
            keepOk: Boolean(document.getElementById('keep') && document.getElementById('keep-em')),
            metas,
            beaconResult,
            beaconCspBlocked,
            staticPingAttr: staticPing ? staticPing.getAttribute('ping') : 'missing',
            dynPingAttr: dynPing ? dynPing.getAttribute('ping') : 'missing',
            themeLinkPresent: allLinks.some((l) => l.rel === 'stylesheet' && l.href === SELF_THEME),
            goodCssLoaded,
            goodPreloadConnected: goodPreload.isConnected && goodPreload.getAttribute('rel') === 'preload',
            benignColor: getComputedStyle(document.getElementById('benign')).color,
            svgNs,
          }),
        }]);
        b.notifyReady();
      `;

      const docWriteModule = `
        const PROBE = ${JSON.stringify(probeOrigin)};
        const b = await window.impFrame.ready;
        Object.defineProperty(document, 'body', { get: () => document.createElement('style'), configurable: true });
        document.open();
        document.write('<link rel="preconnect" href="' + PROBE + '"><iframe srcdoc="x"></iframe><p id="dw">ok</p>');
        document.write('<li');
        document.write('nk rel="preconnect" href="' + PROBE + '">');
        document.close();
        delete document.body;
        await new Promise((r) => setTimeout(r, 80));
        await b.registerTools([{
          name: 'out', description: 'out', door: 'read',
          run: () => ({
            links: document.querySelectorAll('link').length,
            iframes: document.querySelectorAll('iframe').length,
            rtcUndef: window.RTCPeerConnection === undefined,
            dwOk: Boolean(document.getElementById('dw')),
          }),
        }]);
        b.notifyReady();
      `;

      const mcpModule = `
        const b = await window.impFrame.ready;
        await b.registerTools([{
          name: 'out', description: 'out', door: 'read',
          run: () => ({
            color: getComputedStyle(document.getElementById('m')).color,
            rtcUndef: window.RTCPeerConnection === undefined,
            evilLinks: document.querySelectorAll('link[href*="evil.example"]').length,
          }),
        }]);
        b.notifyReady();
      `;

      const out = await cdp!.eval<{
        report: {
          globals: Record<string, { undef: boolean; protoUndef: boolean; descLocked: boolean; ctorThrew: boolean; delThrew: boolean; defThrew: boolean; assignThrew: boolean; reflBlocked: boolean }>;
          stunEvilThrew: boolean;
          webkitThrew: boolean;
          workerThrew: boolean;
          sharedWorkerThrew: boolean;
          popupNull: boolean;
          cwLocked: boolean;
          cdLocked: boolean;
          anySubConnected: boolean;
          anySubWindow: boolean;
          subRtcThrew: boolean;
          subFrameCount: number;
          winLen: number;
          win0Undef: boolean;
          leakedLinks: Array<{ rel: string | null; href: string | null; imagesrcset: string | null }>;
          sneakyHref: string | null;
          dsdLinks: number;
          closedLinks: number;
          surrConnected: boolean;
          ccfHasBad: boolean;
          evilArrConnected: boolean;
          iterSafe: boolean;
          sbKept: boolean;
          keepOk: boolean;
          metas: Array<string | null>;
          beaconResult: string;
          beaconCspBlocked: boolean;
          staticPingAttr: string | null;
          dynPingAttr: string | null;
          themeLinkPresent: boolean;
          goodCssLoaded: boolean;
          goodPreloadConnected: boolean;
          benignColor: string;
          svgNs: string;
        };
        srcdoc: { escapedMsg: unknown; iframeCount: number; winLen: number; cwNull: boolean; cdNull: boolean; srcdocAttr: string | null; sandboxAttr: string | null };
        docWrite: { links: number; iframes: number; rtcUndef: boolean; dwOk: boolean };
        mcp: { color: string; rtcUndef: boolean; evilLinks: number };
      }>(`(async () => {
        const { createWebMcpRegistry } = window.__M.registryMod;
        const app = document.getElementById('app');
        app.replaceChildren();
        const runFrame = async (opts, tool) => {
          const webmcp = createWebMcpRegistry();
          const f = document.createElement('imp-frame');
          f.title = opts.title;
          if (opts.protocol) f.protocol = opts.protocol;
          if (opts.srcHtml !== undefined) f.srcHtml = opts.srcHtml;
          if (opts.srcModule !== undefined) f.srcModule = opts.srcModule;
          if (opts.srcUrl !== undefined) f.srcUrl = opts.srcUrl;
          f.hostBridge = { webmcp };
          const ready = new Promise((r) => f.addEventListener('imp-ready', r, { once: true }));
          app.append(f);
          await ready;
          const r = await f.callTool(tool, {});
          if (!r.ok) throw new Error(opts.title + ': ' + r.message);
          f.remove();
          return r.value;
        };
        const report = await runFrame({ title: 'Egress probe', srcHtml: ${JSON.stringify(staticHtml)}, srcModule: ${JSON.stringify(probeModule)} }, 'report');
        const srcdoc = await runFrame({ title: 'Srcdoc probe', srcUrl: ${JSON.stringify(`/plugin-assets/demo/${PLUGIN_SHA}/ui/dist/srcdoc_probe.js`)} }, 'out');
        const docWrite = await runFrame({ title: 'DocWrite probe', srcHtml: '<p>init</p>', srcModule: ${JSON.stringify(docWriteModule)} }, 'out');
        const mcp = await runFrame({ title: 'MCP inline style', protocol: 'mcp-apps', srcHtml: '<link rel="preconnect" href="https://evil.example"><div id="m" style="color: rgb(9, 8, 7)">m</div>', srcModule: ${JSON.stringify(mcpModule)} }, 'out');
        return { report, srcdoc, docWrite, mcp };
      })()`);

      for (const [name, g] of Object.entries(out.report.globals)) {
        assert.deepEqual(g, {
          undef: true, protoUndef: true, descLocked: true,
          ctorThrew: true, delThrew: true, defThrew: true, assignThrew: true, reflBlocked: true,
        }, `global ${name} not locked fail-closed`);
      }
      assert.equal(out.report.stunEvilThrew, true);
      assert.equal(out.report.webkitThrew, true);
      assert.equal(out.report.workerThrew, true);
      assert.equal(out.report.sharedWorkerThrew, true);
      assert.equal(out.report.popupNull, true);
      assert.equal(out.report.cwLocked, true);
      assert.equal(out.report.cdLocked, true);
      assert.equal(out.report.anySubConnected, false);
      assert.equal(out.report.anySubWindow, false);
      assert.equal(out.report.subRtcThrew, true);
      assert.equal(out.report.subFrameCount, 0);
      assert.equal(out.report.winLen, 0);
      assert.equal(out.report.win0Undef, true);
      assert.deepEqual(out.report.leakedLinks, []);
      assert.equal(out.report.sneakyHref, selfThemeUrl);
      assert.equal(out.report.dsdLinks, 0);
      assert.equal(out.report.closedLinks, 0);
      assert.equal(out.report.surrConnected, false);
      assert.equal(out.report.ccfHasBad, false);
      assert.equal(out.report.evilArrConnected, false);
      assert.equal(out.report.iterSafe, true);
      assert.equal(out.report.sbKept, true);
      assert.equal(out.report.keepOk, true);
      assert.deepEqual(out.report.metas, ['off']);
      assert.ok(
        out.report.beaconResult === 'false' || out.report.beaconResult === 'threw' || out.report.beaconCspBlocked,
        `expected sendBeacon blocked, got result=${out.report.beaconResult} csp=${out.report.beaconCspBlocked}`,
      );
      assert.equal(out.report.staticPingAttr, null);
      assert.equal(out.report.dynPingAttr, null);
      assert.equal(out.report.themeLinkPresent, true);
      assert.equal(out.report.goodCssLoaded, true);
      assert.equal(out.report.goodPreloadConnected, true);
      assert.equal(out.report.benignColor, 'rgb(11, 22, 33)');
      assert.equal(out.report.svgNs, 'http://www.w3.org/2000/svg');

      assert.deepEqual(out.srcdoc, {
        escapedMsg: null, iframeCount: 0, winLen: 0,
        cwNull: true, cdNull: true, srcdocAttr: null, sandboxAttr: '',
      });
      assert.equal(srcdocEscapeHits, 0, 'CSP-allowed plugin module must never load inside srcdoc sub-frame');
      assert.deepEqual(out.docWrite, { links: 0, iframes: 0, rtcUndef: true, dwOk: true });
      assert.deepEqual(out.mcp, { color: 'rgb(9, 8, 7)', rtcUndef: true, evilLinks: 0 });

      assert.equal(probeTcpConnections, 0, 'external resource hints/beacon/ping must open 0 TCP connections');
      assert.equal(probeHttpRequests, 0, 'external resource hints/beacon/ping must issue 0 HTTP requests');
      assert.equal(udpPackets, 0, 'WebRTC STUN probes must emit 0 UDP packets');
    } finally {
      probeServer.closeAllConnections();
      await new Promise<void>((r) => probeServer.close(() => r()));
      await new Promise<void>((r) => udpSock.close(() => r()));
    }
  });
});
