/**
 * Real headless Chrome CDP behavioral & Tier-A craft verification for M4-A V0 layout & shell components:
 * <imp-shell>, <imp-split>, <imp-pane>, <imp-stack>, <imp-grid>, <imp-scroll>, <imp-toolbar>, <imp-statusbar>, <imp-section>,
 * and all 9 dev-only gallery fixtures.
 */
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { inflateSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  for (const c of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

function resolveTmpRoot(): string {
  const custom = process.env['SWARM_TMP_ROOT'];
  return custom && existsSync(custom) ? custom : tmpdir();
}

const PAGE_HTML = `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M4-A Layout &amp; Shell Verification</title>
<script>
(() => {
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  let seq = 1;
  const cap = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
  const blocked = [];
  const SCROLL = new Set(['touchstart', 'touchmove', 'wheel', 'mousewheel']);

  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (!fn) return origAdd.call(this, type, fn, opts);
    const c = cap(opts);
    const passive = Boolean(opts && typeof opts === 'object' && opts.passive === true);
    const isGlobal = this === window || this === document || this === document.documentElement || this === document.body;
    if (isGlobal && SCROLL.has(type) && !passive) blocked.push(type);
    const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
    if (sig && sig.aborted) return origAdd.call(this, type, fn, opts);
    for (const e of live.values()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) return origAdd.call(this, type, fn, opts);
    }
    const id = seq++;
    live.set(id, { t: this, type, fn, c });
    if (sig) origAdd.call(sig, 'abort', () => { live.delete(id); }, { once: true });
    if (opts && typeof opts === 'object' && opts.once) {
      const wrapped = function(...a) { live.delete(id); return typeof fn === 'function' ? fn.apply(this, a) : fn.handleEvent(...a); };
      live.get(id).wrapped = wrapped;
      return origAdd.call(this, type, wrapped, opts);
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const c = cap(opts);
    for (const [id, e] of live.entries()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
        live.delete(id);
        return origRem.call(this, type, e.wrapped || fn, opts);
      }
    }
    return origRem.call(this, type, fn, opts);
  };

  const OrigRO = window.ResizeObserver;
  const activeRO = new Set();
  window.ResizeObserver = class extends OrigRO {
    observe(t, o) { activeRO.add(this); return super.observe(t, o); }
    disconnect() { activeRO.delete(this); return super.disconnect(); }
  };

  const OrigMO = window.MutationObserver;
  const activeMO = new Set();
  window.MutationObserver = class extends OrigMO {
    observe(t, o) { activeMO.add(this); return super.observe(t, o); }
    disconnect() { activeMO.delete(this); return super.disconnect(); }
  };

  const origRaf = window.requestAnimationFrame.bind(window);
  const origCaf = window.cancelAnimationFrame.bind(window);
  const pendingRaf = new Set();
  window.requestAnimationFrame = (cb) => {
    const id = origRaf((ts) => { pendingRaf.delete(id); cb(ts); });
    pendingRaf.add(id);
    return id;
  };
  window.cancelAnimationFrame = (id) => { pendingRaf.delete(id); origCaf(id); };

  window.__AUDIT = {
    listeners: () => live.size,
    globalListeners: () => [...live.values()].filter((e) => e.t === window || e.t === document || e.t === document.documentElement || e.t === document.body).length,
    leakedDetails: () => [...live.values()].map((e) => (e.t === window ? 'win' : e.t === document ? 'doc' : (e.t.tagName || 'obj')) + ':' + e.type),
    ro: () => activeRO.size,
    mo: () => activeMO.size,
    raf: () => pendingRaf.size,
    scrollBlockers: () => blocked.slice(),
  };
})();
</script>
<link rel="stylesheet" href="/ui/theme/index.css">
<link rel="stylesheet" href="/ui/components/shell.css">
<link rel="stylesheet" href="/ui/components/split.css">
<link rel="stylesheet" href="/ui/components/pane.css">
<link rel="stylesheet" href="/ui/components/stack.css">
<link rel="stylesheet" href="/ui/components/grid.css">
<link rel="stylesheet" href="/ui/components/scroll.css">
<link rel="stylesheet" href="/ui/components/toolbar.css">
<link rel="stylesheet" href="/ui/components/statusbar.css">
<link rel="stylesheet" href="/ui/components/section.css">
<link rel="stylesheet" href="/ui/components/plot.css">
<style>
  html, body { margin: 0; padding: 0; background: var(--imp-bg); color: var(--imp-fg); font-family: var(--imp-font-sans); }
  #stage { min-inline-size: 0; min-block-size: 0; }
</style>
</head>
<body>
<div id="stage"></div>
<script type="module">
  import * as shell from '/ui/components/shell.js';
  import * as split from '/ui/components/split.js';
  import * as pane from '/ui/components/pane.js';
  import * as stack from '/ui/components/stack.js';
  import * as grid from '/ui/components/grid.js';
  import * as scroll from '/ui/components/scroll.js';
  import * as toolbar from '/ui/components/toolbar.js';
  import * as statusbar from '/ui/components/statusbar.js';
  import * as section from '/ui/components/section.js';
  import * as drivable from '/ui/core/drivable.js';
  import * as doors from '/ui/core/doors.js';
  window.__frames = async (n = 2) => {
    for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r));
  };
  window.__M4A = { shell, split, pane, stack, grid, scroll, toolbar, statusbar, section, drivable, doors };
  window.__READY = true;
</script>
</body>
</html>`;

function serveRequest(urlPath: string): { status: number; type: string; body: string } {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/' || clean === '/index.html') return { status: 200, type: 'text/html; charset=utf-8', body: PAGE_HTML };
  if (clean === '/favicon.ico') return { status: 204, type: 'text/plain', body: '' };
  if (!clean.startsWith('/ui/')) return { status: 404, type: 'text/plain', body: 'not found' };
  const rel = normalize(clean.slice('/ui/'.length));
  if (rel.startsWith('..') || rel.includes('/..')) return { status: 403, type: 'text/plain', body: 'forbidden' };
  const ext = extname(rel);
  if (ext === '.css') {
    const p = join(UI_DIR, rel);
    if (existsSync(p)) return { status: 200, type: 'text/css; charset=utf-8', body: readFileSync(p, 'utf8') };
  } else if (ext === '.js') {
    const slash = rel.lastIndexOf('/');
    const dir = slash >= 0 ? rel.slice(0, slash) : '';
    const base = slash >= 0 ? rel.slice(slash + 1) : rel;
    const distPath = join(UI_DIR, dir, 'dist', base);
    if (existsSync(distPath)) return { status: 200, type: 'text/javascript; charset=utf-8', body: readFileSync(distPath, 'utf8') };
    const tsPath = join(UI_DIR, rel.slice(0, -3) + '.ts');
    if (existsSync(tsPath)) {
      const stripped = stripTypeScriptTypes(readFileSync(tsPath, 'utf8')).replace(
        /(\bfrom\s+['"])(\.\.?\/[^'"]+)(['"])/g,
        (_m, a: string, spec: string, b: string) => (spec.endsWith('.js') ? `${a}${spec}${b}` : `${a}${spec}.js${b}`),
      );
      return { status: 200, type: 'text/javascript; charset=utf-8', body: stripped };
    }
  }
  return { status: 404, type: 'text/plain', body: `missing ${clean}` };
}

class Cdp {
  private ws: WebSocket;
  private id = 1;
  private pending = new Map<number, { ok: (v: Record<string, unknown>) => void; err: (e: Error) => void }>();
  readonly errors: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number; result?: Record<string, unknown>; error?: { message: string };
        method?: string; params?: Record<string, unknown>;
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.err(new Error(msg.error.message)); else p.ok(msg.result ?? {});
      } else if (msg.method === 'Runtime.exceptionThrown') {
        this.errors.push(JSON.stringify(msg.params));
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        this.errors.push(JSON.stringify(msg.params['args']));
      } else if (msg.method === 'Log.entryAdded' && (msg.params?.['entry'] as { level?: string } | undefined)?.level === 'error') {
        this.errors.push(JSON.stringify(msg.params['entry']));
      }
    });
  }

  static async connect(wsUrl: string): Promise<Cdp> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((ok, err) => {
      ws.addEventListener('open', () => ok(), { once: true });
      ws.addEventListener('error', () => err(new Error(`CDP connect failed: ${wsUrl}`)), { once: true });
    });
    return new Cdp(ws);
  }

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = this.id++;
    return new Promise((ok, err) => {
      this.pending.set(id, { ok, err });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const res = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (res['exceptionDetails']) throw new Error(`Eval error: ${JSON.stringify(res['exceptionDetails'])}`);
    return (res['result'] as { value: T }).value;
  }

  async setViewport(width: number, height: number, opts?: { mobile?: boolean; coarse?: boolean; dpr?: number }): Promise<void> {
    await this.send('Emulation.setDeviceMetricsOverride', {
      width, height, deviceScaleFactor: opts?.dpr ?? 1, mobile: opts?.mobile ?? false,
    });
    if (opts?.coarse !== undefined) {
      await this.send('Emulation.setTouchEmulationEnabled', opts.coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    }
  }

  async pressKey(key: string, code: string, vk: number, modifiers = 0): Promise<void> {
    await this.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
  }

  close(): void { try { this.ws.close(); } catch { /* ignore */ } }
}

async function launchChrome(chromeBin: string, profileDir: string): Promise<{ proc: ChildProcess; browserWs: string }> {
  const proc = spawn(chromeBin, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  const browserWs = await new Promise<string>((ok, err) => {
    let buf = '';
    const timer = setTimeout(() => err(new Error(`Chrome launch timeout: ${buf}`)), 20000);
    proc.stderr?.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
      if (m) { clearTimeout(timer); ok(m[1]!); }
    });
    proc.once('exit', (code) => { clearTimeout(timer); err(new Error(`Chrome exited ${code}: ${buf}`)); });
  });
  const port = new URL(browserWs).port;
  for (let i = 0; i < 40; i++) {
    try {
      const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as { type: string; webSocketDebuggerUrl?: string }[];
      const page = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
      if (page?.webSocketDebuggerUrl) return { proc, browserWs: page.webSocketDebuggerUrl };
    } catch { /* retry */ }
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error('No page target found');
}

const chromeBin = findChrome();
if (!chromeBin && REQUIRE_CDP) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');

describe('M4-A V0 layout & shell — real headless Chrome CDP suite', { skip: !chromeBin }, () => {
  let server: Server | null = null;
  let proc: ChildProcess | null = null;
  let cdp: Cdp;
  let profileDir = '';
  let baseUrl = '';

  const cleanup = (): void => {
    try { cdp?.close(); } catch { /* ignore */ }
    if (proc && proc.exitCode === null) { try { proc.kill('SIGKILL'); } catch { /* ignore */ } }
    try { server?.close(); } catch { /* ignore */ }
    if (profileDir && existsSync(profileDir)) { try { rmSync(profileDir, { recursive: true, force: true }); } catch { /* ignore */ } }
  };

  before(async () => {
    profileDir = mkdtempSync(join(resolveTmpRoot(), 'imp-m4a-cdp-'));
    process.once('exit', cleanup);
    server = createServer((req, res) => {
      const r = serveRequest(req.url ?? '/');
      res.writeHead(r.status, { 'Content-Type': r.type, 'Cache-Control': 'no-store' });
      res.end(r.body);
    });
    await new Promise<void>((ok) => server!.listen(0, '127.0.0.1', ok));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    const launched = await launchChrome(chromeBin!, profileDir);
    proc = launched.proc;
    cdp = await Cdp.connect(launched.browserWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    await cdp.setViewport(1440, 900);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    for (let i = 0; i < 100; i++) {
      if (await cdp.eval<boolean>('Boolean(window.__READY)')) break;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.equal(await cdp.eval<boolean>('Boolean(window.__READY)'), true, `page failed to initialize: ${cdp.errors.join(' | ')}`);
  });

  after(async () => {
    const dir = profileDir;
    if (proc && proc.exitCode === null) {
      const exited = new Promise<void>((ok) => proc!.once('exit', () => ok()));
      proc.kill('SIGTERM');
      await Promise.race([exited, new Promise<void>((ok) => setTimeout(() => { proc?.kill('SIGKILL'); ok(); }, 1500))]);
    }
    cleanup();
    assert.equal(existsSync(dir), false, `leaked tmpdir: ${dir}`);
  });

  it('Edge Case #1a: <imp-shell> chromeless Omni-Chat, hardware first-Tab skip-to-main & F6/Shift+F6 cycle ring', async () => {
    await cdp.setViewport(1280, 800);
    const chromeless = await cdp.eval<{ mainW: number; shellW: number; mainLeft: number; topH: number; botH: number }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const shell = document.createElement('imp-shell');
      const top = document.createElement('imp-statusbar');
      top.dataset.slot = 'topbar'; top.compact = true;
      top.items = [{ id: 'ok', ariaLabel: 'Healthy', tone: 'ok', slot: 'end', onAction: () => {} }];
      const main = document.createElement('main'); main.dataset.slot = 'main';
      const mainBtn = document.createElement('button'); mainBtn.id = 'main-btn'; mainBtn.textContent = 'Stream action';
      main.appendChild(mainBtn);
      const bot = document.createElement('imp-toolbar'); bot.dataset.slot = 'bottombar'; bot.distribute = 'even'; bot.label = 'Actions';
      for (const n of ['Chat', 'Files', 'Run', 'Menu']) {
        const b = document.createElement('button'); b.id = 'bot-' + n.toLowerCase(); b.textContent = n; bot.appendChild(b);
      }
      shell.append(top, main, bot); st.appendChild(shell);
      await window.__frames(2);
      const sr = shell.getBoundingClientRect(), mr = main.getBoundingClientRect();
      return { mainW: mr.width, shellW: sr.width, mainLeft: mr.left, topH: top.getBoundingClientRect().height, botH: bot.getBoundingClientRect().height };
    })()`);
    // Chromeless-first: zero dead rails/gutters when rail & drawer are omitted.
    assert.equal(chromeless.shellW, 1280);
    assert.equal(chromeless.mainW, 1280);
    assert.equal(chromeless.mainLeft, 0);
    assert.ok(chromeless.topH >= 20 && chromeless.botH >= 32);

    // Real hardware Tab lands on skip-link first; skip-link is visually unclipped; Enter focuses main.
    await cdp.pressKey('Tab', 'Tab', 9);
    const skip = await cdp.eval<{ part: string; w: number; h: number; inView: boolean }>(`(() => {
      const a = document.activeElement;
      const r = a.getBoundingClientRect();
      return { part: a?.dataset?.part || '', w: r.width, h: r.height, inView: r.left >= 0 && r.top >= 0 && r.right <= 1280 && r.bottom <= 800 };
    })()`);
    assert.equal(skip.part, 'skip-link');
    assert.ok(skip.w >= 80 && skip.h >= 32 && skip.inView, `skip link clipped: ${JSON.stringify(skip)}`);

    await cdp.pressKey('Enter', 'Enter', 13);
    assert.equal(await cdp.eval<string>('document.activeElement?.id || ""'), 'main-btn');

    // Real hardware F6 & Shift+F6 cycle across main -> bottombar -> topbar -> main, and reverse.
    await cdp.pressKey('F6', 'F6', 117);
    assert.equal(await cdp.eval<string>('document.activeElement?.closest("[data-slot]")?.dataset.slot || ""'), 'bottombar');
    await cdp.pressKey('F6', 'F6', 117);
    assert.equal(await cdp.eval<string>('document.activeElement?.closest("[data-slot]")?.dataset.slot || ""'), 'topbar');
    await cdp.pressKey('F6', 'F6', 117);
    assert.equal(await cdp.eval<string>('document.activeElement?.id || ""'), 'main-btn');
    await cdp.pressKey('F6', 'F6', 117, 8); // Shift+F6
    assert.equal(await cdp.eval<string>('document.activeElement?.closest("[data-slot]")?.dataset.slot || ""'), 'topbar');

    // F6 must NOT leak focus out of an active [aria-modal="true"] dialog.
    await cdp.eval(`(() => {
      const dlg = document.createElement('div'); dlg.id = 'm-dlg'; dlg.setAttribute('role', 'dialog'); dlg.setAttribute('aria-modal', 'true');
      const db = document.createElement('button'); db.id = 'dlg-btn'; db.textContent = 'Close'; dlg.appendChild(db);
      document.getElementById('stage').appendChild(dlg); db.focus();
    })()`);
    await cdp.pressKey('F6', 'F6', 117);
    assert.equal(await cdp.eval<string>('const id = document.activeElement?.id || ""; document.getElementById("m-dlg")?.remove(); id'), 'dlg-btn');
  });

  it('Edge Case #1b: <imp-shell> + <imp-pane> safeWorkRect 0-overlap collision across desktop/tablet/flip/mobile/200%/RTL/300px VK & >=8px PiP clamp', async () => {
    await cdp.eval(`(() => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const shell = document.createElement('imp-shell'); shell.id = 'sh';
      const top = document.createElement('div'); top.dataset.slot = 'topbar'; top.style.blockSize = '36px'; top.textContent = 'Top';
      const railS = document.createElement('aside'); railS.dataset.slot = 'rail'; railS.id = 'rail-s'; railS.style.inlineSize = '56px';
      const railE = document.createElement('aside'); railE.dataset.slot = 'rail'; railE.id = 'rail-e'; railE.dataset.side = 'end'; railE.style.inlineSize = '44px';
      const main = document.createElement('main'); main.dataset.slot = 'main';
      const bot = document.createElement('div'); bot.dataset.slot = 'bottombar'; bot.style.minBlockSize = '40px';
      const kbRow = document.createElement('div'); kbRow.id = 'kb-icons'; kbRow.dataset.hideOnKb = ''; kbRow.style.blockSize = '24px'; kbRow.textContent = 'Icons';
      const omni = document.createElement('div'); omni.style.blockSize = '40px'; omni.textContent = 'Input';
      bot.append(kbRow, omni);
      const dock = document.createElement('imp-pane'); dock.id = 'dock'; dock.dataset.slot = 'float';
      dock.anchor = 'bottom-center'; dock.offset = [0, 10]; dock.label = 'Command dock';
      const dBody = document.createElement('div'); dBody.style.inlineSize = '200px'; dBody.style.blockSize = '36px'; dock.appendChild(dBody);
      // 3 adversarial free-floating PiP panes: bottom-right extreme, negative extreme, and oversized.
      const mkPip = (id, off, w, h, mini = false) => {
        const p = document.createElement('imp-pane'); p.id = id; p.dataset.slot = 'float'; p.pin = 'float'; p.label = id;
        p.offset = off; p.width = w; p.height = h; p.minimized = mini;
        const c = document.createElement('div'); c.textContent = id; c.style.blockSize = '80px'; p.appendChild(c);
        return p;
      };
      shell.append(top, railS, railE, main, bot, dock, mkPip('pip1', [9999, 9999], 280, 180), mkPip('pip2', [-400, -400], 240, 150), mkPip('pip3', [600, 500], 820, 620, true));
      st.appendChild(shell);
    })()`);

    const cases: readonly { name: string; w: number; h: number; rtl?: boolean; scale?: string; kb?: number; rails?: boolean }[] = [
      { name: 'desktop-1440x900', w: 1440, h: 900, rails: true },
      { name: 'tablet-portrait-820x1180', w: 820, h: 1180, rails: true },
      { name: 'tablet-flip-1180x820', w: 1180, h: 820, rails: true },
      { name: 'mobile-390x844', w: 390, h: 844, rails: false },
      { name: 'mobile-390x844-vk300', w: 390, h: 844, kb: 300, rails: false },
      { name: 'zoom200-compact-320x568', w: 320, h: 568, scale: '2', rails: false },
      { name: 'rtl-desktop-1440x900', w: 1440, h: 900, rtl: true, rails: true },
      { name: 'rtl-mobile-390x844-vk300', w: 390, h: 844, rtl: true, kb: 300, rails: false },
      { name: 'desktop-restore-1440x900', w: 1440, h: 900, rails: true },
    ];

    for (const c of cases) {
      await cdp.setViewport(c.w, c.h, { mobile: c.w < 600 });
      const res = await cdp.eval<{
        safe: { left: number; top: number; right: number; bottom: number; width: number; height: number };
        reserves: Record<string, number>;
        kbOpen: boolean; kbAttr: boolean; kbIconsHidden: boolean;
        overlaps: string[];
        pipViolations: string[];
      }>(`(async () => {
        const root = document.documentElement, sh = document.getElementById('sh');
        root.dir = ${JSON.stringify(c.rtl ? 'rtl' : 'ltr')};
        if (${JSON.stringify(c.scale ?? '')}) root.dataset.textScale = ${JSON.stringify(c.scale ?? '')}; else delete root.dataset.textScale;
        document.getElementById('rail-s').hidden = !${Boolean(c.rails)};
        document.getElementById('rail-e').hidden = !${Boolean(c.rails)};
        const kb = ${c.kb ?? 0};
        if (kb > 0) {
          const et = new EventTarget();
          const mockVv = Object.assign(et, { width: ${c.w}, height: ${c.h} - kb, offsetTop: 0, offsetLeft: 0, pageTop: 0, pageLeft: 0, scale: 1 });
          Object.defineProperty(window, 'visualViewport', { configurable: true, value: mockVv });
          window.dispatchEvent(new Event('resize'));
          mockVv.dispatchEvent(new Event('resize'));
        } else {
          const et = new EventTarget();
          Object.defineProperty(window, 'visualViewport', { configurable: true, value: Object.assign(et, { width: ${c.w}, height: ${c.h}, offsetTop: 0, offsetLeft: 0, pageTop: 0, pageLeft: 0, scale: 1 }) });
          window.dispatchEvent(new Event('resize'));
        }
        // Must converge within 1 animation frame!
        await window.__frames(1);
        const s = sh.safeWorkRect.value;
        const cs = getComputedStyle(sh);
        const reserves = {
          top: parseFloat(cs.getPropertyValue('--imp-reserve-top')),
          bottom: parseFloat(cs.getPropertyValue('--imp-reserve-bottom')),
          start: parseFloat(cs.getPropertyValue('--imp-reserve-start')),
          end: parseFloat(cs.getPropertyValue('--imp-reserve-end')),
        };
        const overlapArea = (a, b) => Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)) * Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
        const overlaps = [];
        for (const ch of sh.children) {
          const sl = ch.dataset.slot;
          if (ch.hidden || !sl || sl === 'main' || sl === 'drawer') continue;
          if (sl === 'float' && !ch.hasAttribute('data-anchored-float')) continue;
          const r = ch.getBoundingClientRect();
          const area = overlapArea(s, r);
          if (area > 0.01) overlaps.push(sl + ':' + area.toFixed(2));
          if (kb > 0) {
            const kbRect = { left: 0, right: ${c.w}, top: ${c.h} - kb, bottom: ${c.h} };
            const ka = overlapArea(kbRect, r);
            if (ka > 0.01) overlaps.push(sl + '-vs-kb:' + ka.toFixed(2));
          }
        }
        if (kb > 0) {
          const ka = overlapArea(s, { left: 0, right: ${c.w}, top: ${c.h} - kb, bottom: ${c.h} });
          if (ka > 0.01) overlaps.push('safe-vs-kb:' + ka.toFixed(2));
        }
        const pipViolations = [];
        for (const id of ['pip1', 'pip2', 'pip3']) {
          const p = document.getElementById(id);
          const bar = p.querySelector('[data-part="grab-bar"]').getBoundingClientRect();
          const dL = bar.left - s.left, dR = s.right - bar.right, dT = bar.top - s.top, dB = s.bottom - bar.bottom;
          if (bar.width <= 0 || bar.height <= 0 || dL < 7.99 || dR < 7.99 || dT < 7.99 || dB < 7.99) {
            pipViolations.push(id + ':' + JSON.stringify({ dL: +dL.toFixed(2), dR: +dR.toFixed(2), dT: +dT.toFixed(2), dB: +dB.toFixed(2), bw: +bar.width.toFixed(1), bh: +bar.height.toFixed(1) }));
          }
        }
        return {
          safe: { left: s.left, top: s.top, right: s.right, bottom: s.bottom, width: s.width, height: s.height },
          reserves, kbOpen: sh.keyboardOpen.value, kbAttr: sh.hasAttribute('data-kb-open'),
          kbIconsHidden: getComputedStyle(document.getElementById('kb-icons')).display === 'none',
          overlaps, pipViolations,
        };
      })()`);

      assert.deepEqual(res.overlaps, [], `${c.name}: safeWorkRect overlap`);
      assert.deepEqual(res.pipViolations, [], `${c.name}: PiP header < 8px from safeWorkRect`);
      assert.equal(res.kbOpen, Boolean(c.kb), `${c.name}: keyboardOpen mismatch`);
      assert.equal(res.kbAttr, Boolean(c.kb), `${c.name}: data-kb-open mismatch`);
      assert.equal(res.kbIconsHidden, Boolean(c.kb), `${c.name}: data-hide-on-kb mismatch`);
      assert.ok(res.safe.width > 0 && res.safe.height > 0, `${c.name}: empty safeWorkRect`);
      assert.equal(res.reserves['top'], res.safe.top, `${c.name}: --imp-reserve-top`);
      assert.equal(res.reserves['bottom'], c.h - res.safe.bottom, `${c.name}: --imp-reserve-bottom`);
      assert.equal(res.reserves['start'], c.rtl ? c.w - res.safe.right : res.safe.left, `${c.name}: --imp-reserve-start`);
      assert.equal(res.reserves['end'], c.rtl ? res.safe.left : c.w - res.safe.right, `${c.name}: --imp-reserve-end`);
    }

    // Exercise pane keyboard move (LTR & RTL), dock action, and two-way drivable undo/redo.
    const paneOps = await cdp.eval<{ movedX: number; dockedPin: string; afterCmd: string; afterUndo: string }>(`(async () => {
      document.documentElement.dir = 'ltr'; delete document.documentElement.dataset.textScale;
      const p = document.getElementById('pip2');
      const grab = p.querySelector('[data-part="grab"]');
      const before = p.appliedOffset[0];
      grab.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const movedX = p.appliedOffset[0] - before;
      p.querySelector('[data-part="dock"]').click();
      const dockedPin = p.pin;
      const flat = (nodes) => nodes.flatMap((n) => [n, ...(n.children ? flat(n.children) : [])]);
      const snap = flat(window.__M4A.drivable.enumerateDrivables()).find((n) => n.kind === 'pane' && n.label === 'pip2');
      if (!snap || snap.state.floating !== false) throw new Error('unexpected docked snap: ' + JSON.stringify(snap));
      const caller = { source: 'webmcp', actorLabel: 'test', manifest: window.__M4A.doors.FIRST_PARTY_MANIFEST, batchId: 'm4a-b1' };
      const res = await window.__M4A.drivable.actOnDrivable({ ref: snap.ref, expectEpoch: snap.stateEpoch, command: 'pane.set_pin', args: { pin: 'float' }, batchId: 'm4a-b1' }, caller);
      if (!res.ok) throw new Error('actOnDrivable failed: ' + JSON.stringify(res));
      const afterCmd = p.pin;
      await window.__M4A.doors.undoAgentBatch('m4a-b1');
      return { movedX, dockedPin, afterCmd, afterUndo: p.pin };
    })()`);
    assert.equal(paneOps.movedX, 16);
    assert.equal(paneOps.dockedPin, 'docked');
    assert.equal(paneOps.afterCmd, 'float');
    assert.equal(paneOps.afterUndo, 'docked');

    // Verify <imp-shell> scopes --imp-reserve-bottom inside [data-slot='main'] / [data-slot='drawer']
    // to only unabsorbed local overlap (0px when docked bottombar already claims grid row 3; float
    // delta when a bottom-anchored float overlays main; safe-area chin when chromeless) so nested
    // <imp-feed>/<imp-scroll> never double-pad above a docked composer/bottombar.
    const scoped = await cdp.eval<{
      dockedShell: number; dockedMain: number; dockedDrawer: number;
      dockedPlusFloatShell: number; dockedPlusFloatMain: number;
      overlayShell: number; overlayMain: number; overlayDrawer: number;
      overlayPlusFloatShell: number; overlayPlusFloatMain: number; overlayPlusFloatDrawer: number;
      overlayVkShell: number; overlayVkMain: number;
      chromelessShell: number; chromelessMain: number;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      document.documentElement.style.setProperty('--imp-inset-bottom', '34px');
      const shell = document.createElement('imp-shell');
      const main = document.createElement('div'); main.dataset.slot = 'main';
      const drawer = document.createElement('div'); drawer.dataset.slot = 'drawer';
      const bot = document.createElement('div'); bot.dataset.slot = 'bottombar'; bot.style.minHeight = '72px'; bot.textContent = 'bar';
      shell.append(main, drawer, bot); st.appendChild(shell);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const rd = (el) => parseFloat(getComputedStyle(el).getPropertyValue('--imp-reserve-bottom')) || 0;
      const dockedShell = rd(shell), dockedMain = rd(main), dockedDrawer = rd(drawer);
      const fl = document.createElement('div');
      fl.dataset.slot = 'float'; fl.setAttribute('anchor', 'bottom-center');
      fl.style.height = '44px'; fl.style.width = '200px';
      shell.appendChild(fl);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const dockedPlusFloatShell = rd(shell), dockedPlusFloatMain = rd(main);
      bot.style.gridRow = '2'; bot.style.alignSelf = 'end';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const overlayPlusFloatShell = rd(shell), overlayPlusFloatMain = rd(main), overlayPlusFloatDrawer = rd(drawer);
      fl.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const overlayShell = rd(shell), overlayMain = rd(main), overlayDrawer = rd(drawer);
      document.documentElement.style.setProperty('--imp-inset-kb', '200px');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const overlayVkShell = rd(shell), overlayVkMain = rd(main);
      document.documentElement.style.removeProperty('--imp-inset-kb');
      bot.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      shell.measure();
      const chromelessShell = rd(shell), chromelessMain = rd(main);
      document.documentElement.style.removeProperty('--imp-inset-bottom');
      return {
        dockedShell, dockedMain, dockedDrawer, dockedPlusFloatShell, dockedPlusFloatMain,
        overlayShell, overlayMain, overlayDrawer, overlayPlusFloatShell, overlayPlusFloatMain, overlayPlusFloatDrawer,
        overlayVkShell, overlayVkMain, chromelessShell, chromelessMain,
      };
    })()`);
    assert.ok(scoped.dockedShell >= 72, `shell root keeps full viewport reserve (${scoped.dockedShell}px)`);
    assert.equal(scoped.dockedMain, 0, `main slot must not double-pad docked bottombar (${scoped.dockedMain}px)`);
    assert.equal(scoped.dockedDrawer, 0, `drawer slot must not double-pad docked bottombar (${scoped.dockedDrawer}px)`);
    assert.ok(scoped.dockedPlusFloatShell > scoped.dockedShell, 'bottom float expands shell viewport reserve');
    assert.equal(scoped.dockedPlusFloatMain, scoped.dockedPlusFloatShell - scoped.dockedShell, 'main slot reserves exact float overlap');
    assert.equal(scoped.overlayMain, scoped.overlayShell, 'overlaying bottombar reserves full overlap inside main');
    assert.equal(scoped.overlayDrawer, 0, 'drawer anchored above --_shell-bottom must not double-pad overlaying bottombar');
    assert.equal(scoped.overlayPlusFloatMain, scoped.overlayPlusFloatShell, 'overlaying bottombar + float reserves combined overlap in main');
    assert.equal(scoped.overlayPlusFloatDrawer, scoped.overlayPlusFloatShell - scoped.overlayShell, 'drawer reserves only float delta above overlaying bottombar');
    assert.equal(scoped.overlayVkMain, scoped.overlayVkShell - 200, 'overlaying bottombar subtracts VK inset already absorbed by shell');
    assert.equal(scoped.chromelessShell, 34, 'chromeless shell reserves safe-area chin');
    assert.equal(scoped.chromelessMain, 34, 'chromeless main preserves safe-area chin');
  });

  it('Edge Case #2: <imp-split> 0-reparent breakpoint reflow, fine/coarse halo, LTR/RTL/vertical resize, minPx/sum, zoom, peek & pointercancel', async () => {
    await cdp.setViewport(1280, 800);
    await cdp.eval(`(async () => {
      document.documentElement.dir = 'ltr';
      const st = document.getElementById('stage'); st.replaceChildren();
      const sp = document.createElement('imp-split'); sp.id = 'sp';
      sp.style.inlineSize = '100%'; sp.style.blockSize = '400px';
      sp.sizes = [0.25, 0.5, 0.25]; sp.minPx = [160, 240, 150];
      sp.collapsible = [true, false, true];
      sp.breakpoints = [{ belowPx: 700, mode: 'drawer-trail', primary: 'p-mid' }];
      const mk = (id, label) => { const p = document.createElement('imp-pane'); p.id = id; p.label = label; return p; };
      const p0 = mk('p-lead', 'Nav'), p1 = mk('p-mid', 'Editor'), p2 = mk('p-trail', 'Inspector');
      const b0 = document.createElement('button'); b0.textContent = 'Nav item'; p0.appendChild(b0);
      const inp = document.createElement('input'); inp.id = 'ed-in'; inp.value = 'hello world'; p1.appendChild(inp);
      const b2 = document.createElement('button'); b2.textContent = 'Inspect'; p2.appendChild(b2);
      sp.append(p0, p1, p2); st.appendChild(sp);
      await window.__frames(2);
      inp.focus(); inp.setSelectionRange(2, 7);
      let reparents = 0;
      const mo = new MutationObserver((rs) => {
        for (const r of rs) for (const n of [...r.addedNodes, ...r.removedNodes]) if (n === p0 || n === p1 || n === p2) reparents++;
      });
      mo.observe(sp, { childList: true });
      window.__SP_REF = { sp, p0, p1, p2, inp, getReparents: () => reparents, stopMo: () => mo.disconnect() };
    })()`);

    // Desktop -> mobile -> desktop 0-reparent reflow preserving DOM identity, focus, value & selection.
    await cdp.setViewport(390, 844);
    const mob = await cdp.eval<{ mode: string; p0Inert: boolean; p1Inert: boolean; p2Inert: boolean; active: boolean; sel: [number, number] }>(`(async () => {
      await window.__frames(2);
      const { sp, p0, p1, p2, inp } = window.__SP_REF;
      return { mode: sp.mode, p0Inert: p0.inert, p1Inert: p1.inert, p2Inert: p2.inert, active: document.activeElement === inp, sel: [inp.selectionStart, inp.selectionEnd] };
    })()`);
    assert.equal(mob.mode, 'drawer-trail');
    assert.equal(mob.p0Inert, true);
    assert.equal(mob.p1Inert, false);
    assert.equal(mob.p2Inert, true);
    assert.equal(mob.active, true);
    assert.deepEqual(mob.sel, [2, 7]);

    await cdp.setViewport(1280, 800);
    const desk = await cdp.eval<{
      mode: string; sameNodes: boolean; reparents: number; active: boolean; val: string; sel: [number, number];
      sepW: number; haloW: number; ariaOri: string;
    }>(`(async () => {
      await window.__frames(2);
      const { sp, p0, p1, p2, inp, getReparents, stopMo } = window.__SP_REF;
      stopMo();
      const panes = [...sp.querySelectorAll('imp-pane')];
      const sep = sp.querySelector('[data-part="separator"]');
      const before = getComputedStyle(sep, '::before');
      const haloW = sep.getBoundingClientRect().width - parseFloat(before.left) - parseFloat(before.right);
      return {
        mode: sp.mode,
        sameNodes: panes[0] === p0 && panes[1] === p1 && panes[2] === p2 && document.getElementById('ed-in') === inp,
        reparents: getReparents(),
        active: document.activeElement === inp, val: inp.value, sel: [inp.selectionStart, inp.selectionEnd],
        sepW: sep.getBoundingClientRect().width, haloW, ariaOri: sep.getAttribute('aria-orientation'),
      };
    })()`);
    assert.equal(desk.mode, 'split');
    assert.equal(desk.sameNodes, true);
    assert.equal(desk.reparents, 0);
    assert.equal(desk.active, true);
    assert.equal(desk.val, 'hello world');
    assert.deepEqual(desk.sel, [2, 7]);
    assert.equal(desk.sepW, 1);
    assert.ok(desk.haloW >= 12, `expected >=12px fine separator grab zone, got ${desk.haloW}`);
    assert.equal(desk.ariaOri, 'vertical');

    // LTR keyboard, RTL mirrored keyboard, Home/End minPx, Enter collapse/restore, pointer drag, pointercancel, zoom & edge-peek, vertical split.
    const splitProof = await cdp.eval<{
      ltrDelta: number; rtlDelta: number; homeW0: number; endW1: number;
      sumConserved: boolean; allFiniteNonNeg: boolean;
      collapsed0: boolean; peekOpened: boolean; peekReparented: boolean; peekClosed: boolean; restoredW0: number;
      dragDelta: number; cancelRestored: boolean; draggingAfterCancel: boolean;
      zoomInert: boolean; zoomRestoredExact: boolean;
      vertDelta: number; vertAriaOri: string;
    }>(`(async () => {
      const sp = document.getElementById('sp');
      const sep0 = sp.querySelector('[data-part="separator"][data-index="0"]');
      const key = (el, k, shift = false) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, shiftKey: shift, bubbles: true }));
      const checkInv = () => {
        const s = sp.sizes;
        const okF = s.every((x) => typeof x === 'number' && Number.isFinite(x) && x >= 0);
        const sum = s.reduce((a, b) => a + Number(b), 0);
        return { okF, okSum: Math.abs(sum - 1) < 1e-4 };
      };
      let sumConserved = true, allFiniteNonNeg = true;
      const rec = () => { const c = checkInv(); sumConserved &&= c.okSum; allFiniteNonNeg &&= c.okF; };

      const w0a = sp.paneSizesPx[0];
      key(sep0, 'ArrowRight'); rec();
      const ltrDelta = Math.round(sp.paneSizesPx[0] - w0a);

      // RTL flips ArrowRight (shrinks leading pane) & ArrowLeft (grows leading pane).
      document.documentElement.dir = 'rtl';
      const w0r = sp.paneSizesPx[0];
      key(sep0, 'ArrowRight'); rec();
      const rtlDelta = Math.round(sp.paneSizesPx[0] - w0r);
      key(sep0, 'ArrowLeft', true); rec(); // +96px in RTL
      document.documentElement.dir = 'ltr';

      key(sep0, 'Home'); rec();
      const homeW0 = Math.round(sp.paneSizesPx[0]);
      key(sep0, 'End'); rec();
      const endW1 = Math.round(sp.paneSizesPx[1]);
      sp.resetSizes(); rec();

      // Pointer drag (+60px after slop lock) and pointercancel exact rollback with dragging=false.
      const sr = sep0.getBoundingClientRect(), sx = sr.left, sy = sr.top + 40;
      const preDrag = sp.paneSizesPx[0];
      const pe = (type, id, x, btns = 1) => new PointerEvent(type, { pointerId: id, pointerType: 'mouse', button: 0, buttons: btns, clientX: x, clientY: sy, isPrimary: true, bubbles: true });
      sep0.dispatchEvent(pe('pointerdown', 1, sx));
      window.dispatchEvent(pe('pointermove', 1, sx + 4));   // crosses FINE_SLOP_PX (3px), locks at sx+4
      window.dispatchEvent(pe('pointermove', 1, sx + 64));  // +60px from lock point
      window.dispatchEvent(pe('pointerup', 1, sx + 64, 0));
      rec();
      const dragDelta = Math.round(sp.paneSizesPx[0] - preDrag);

      const preCancelSizes = [...sp.sizes];
      sep0.dispatchEvent(pe('pointerdown', 2, sx + 64));
      window.dispatchEvent(pe('pointermove', 2, sx + 68));
      window.dispatchEvent(pe('pointermove', 2, sx + 220));
      window.dispatchEvent(pe('pointercancel', 2, sx + 220, 0));
      rec();
      const cancelRestored = JSON.stringify(sp.sizes) === JSON.stringify(preCancelSizes);
      const draggingAfterCancel = sp.dragging || sp.hasAttribute('data-dragging');

      // Single-pane zoom preserves & restores exact pre-zoom ratios.
      const preZoom = [...sp.sizes];
      sp.toggleZoom(1);
      const zoomInert = document.getElementById('p-lead').inert && !document.getElementById('p-mid').inert && document.getElementById('p-trail').inert;
      sp.querySelector('[data-part="zoom-chip"]').click();
      const zoomRestoredExact = sp.zoomedIndex === null && JSON.stringify(sp.sizes) === JSON.stringify(preZoom);

      // Enter collapses collapsible leading pane -> edge-peek dwell reveals live pane in-place -> Escape closes -> Enter restores.
      const preColW = Math.round(sp.paneSizesPx[0]);
      const pLead = document.getElementById('p-lead');
      key(sep0, 'Enter');
      const collapsed0 = sp.collapsed[0] && pLead.inert;
      const edge = sp.querySelector('[data-part="peek-edge"][data-side="start"]');
      edge.dispatchEvent(new PointerEvent('pointerenter', { buttons: 0, bubbles: false }));
      await new Promise((r) => setTimeout(r, 170));
      const peekOpened = sp.peekingIndex === 0 && pLead.hasAttribute('data-peeking') && !pLead.inert;
      const peekReparented = pLead.parentElement !== sp || sp.firstElementChild !== pLead;
      sp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      const peekClosed = sp.peekingIndex === null && !pLead.hasAttribute('data-peeking') && pLead.inert;
      key(sep0, 'Enter');
      const restoredW0 = Math.round(sp.paneSizesPx[0]) - preColW;
      // Double-click: (1) resets non-default sizes to [0.25, 0.5, 0.25], (2) collapses collapsible pane 0, (3) restores pane 0.
      sep0.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      if (Math.abs(sp.sizes[0] - 0.25) > 1e-4) throw new Error('expected dblclick reset to defaults');
      sep0.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      if (!sp.collapsed[0]) throw new Error('expected dblclick collapse');
      sep0.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      if (sp.collapsed[0]) throw new Error('expected dblclick restore');
      // Reflecting collapsed lets setAttribute('collapsed', '') clear programmatic collapse and inert.
      sp.setAttribute('collapsed', '');
      sp.setCollapsed(0, true);
      if (sp.getAttribute('collapsed') !== '0' || !pLead.inert) throw new Error('expected reflected collapsed="0"');
      sp.setAttribute('collapsed', '');
      if (sp.collapsed[0] || pLead.inert) throw new Error('expected setAttribute collapsed="" to clear inert');
      sp.removeAttribute('collapsed');
      sp.resetSizes();
      if (sp.hasAttribute('collapsed')) throw new Error('expected resetSizes not to add collapsed attr');

      // Vertical split orientation & ArrowDown/ArrowUp.
      sp.style.blockSize = '680px';
      sp.orientation = 'vertical';
      await window.__frames(2);
      const vsep = sp.querySelector('[data-part="separator"][data-index="0"]');
      const vh0 = sp.paneSizesPx[0];
      key(vsep, 'ArrowDown'); rec();
      const vertDelta = Math.round(sp.paneSizesPx[0] - vh0);
      return {
        ltrDelta, rtlDelta, homeW0, endW1, sumConserved, allFiniteNonNeg,
        collapsed0, peekOpened, peekReparented, peekClosed, restoredW0,
        dragDelta, cancelRestored, draggingAfterCancel, zoomInert, zoomRestoredExact,
        vertDelta, vertAriaOri: vsep.getAttribute('aria-orientation'),
      };
    })()`);

    assert.equal(splitProof.ltrDelta, 24);
    assert.equal(splitProof.rtlDelta, -24);
    assert.equal(splitProof.homeW0, 160);
    assert.equal(splitProof.endW1, 240);
    assert.equal(splitProof.sumConserved, true);
    assert.equal(splitProof.allFiniteNonNeg, true);
    assert.equal(splitProof.dragDelta, 60);
    assert.equal(splitProof.cancelRestored, true);
    assert.equal(splitProof.draggingAfterCancel, false);
    assert.equal(splitProof.zoomInert, true);
    assert.equal(splitProof.zoomRestoredExact, true);
    assert.equal(splitProof.collapsed0, true);
    assert.equal(splitProof.peekOpened, true);
    assert.equal(splitProof.peekReparented, false);
    assert.equal(splitProof.peekClosed, true);
    assert.equal(splitProof.restoredW0, 0);
    assert.equal(splitProof.vertDelta, 24);
    assert.equal(splitProof.vertAriaOri, 'horizontal');
  });

  it('Edge Case #3: <imp-scroll pin="bottom"> sticky 50-item stream, scroll-back disengagement, jump pill, scroll-padding & PTR guards', async () => {
    await cdp.setViewport(800, 600);
    const res = await cdp.eval<{
      pinnedDist: number; atBottomAfter50: boolean;
      atBottomAfterUp: boolean; scrollJumpOnAppend: number; unread: number; jumpVisible: boolean;
      atBottomAfterManual: boolean; atBottomAfterMethod: boolean; pinEvents: boolean[];
      scrollPadBottom: number;
      ptrRoot: number; ptrUp: number; ptrBot: number; ptrScrolled: number; ptrNested: number; ptrBlocked: number; ptrModal: number; ptrAfterClear: number;
      ptrTopPrevented: boolean; ptrUpPrevented: boolean; ptrBotPrevented: boolean; ptrClearedPrevented: boolean;
      overscrollBehaviorY: string; inlineTransform: string; inlineWillChange: string;
      plainTouchOrWheel: number; plainNonPassive: number;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const sc = document.createElement('imp-scroll');
      sc.pin = 'bottom'; sc.fade = true;
      sc.style.blockSize = '200px'; sc.style.inlineSize = '360px';
      sc.style.setProperty('--imp-reserve-bottom', '28px');
      const pinEvents = [];
      sc.addEventListener('imp-pin-change', (ev) => pinEvents.push(ev.detail.pinned));
      let refreshes = 0;
      sc.onRefresh = async () => { refreshes++; };
      const addRow = (txt) => {
        const d = document.createElement('div'); d.style.blockSize = '32px'; d.textContent = txt; sc.appendChild(d); return d;
      };
      st.appendChild(sc);
      for (let i = 0; i < 50; i++) addRow('Row ' + i);
      await window.__frames(2);
      const pinnedDist = Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop);
      const atBottomAfter50 = sc.atBottom.value;

      // User scrolls up > threshold (24px): disengages immediately, 10 appended items cause 0px scroll jump.
      sc.scrollTop = 300;
      sc.dispatchEvent(new Event('scroll'));
      await window.__frames(1);
      const atBottomAfterUp = sc.atBottom.value;
      const savedTop = sc.scrollTop;
      for (let i = 50; i < 60; i++) addRow('Row ' + i);
      await window.__frames(2);
      const scrollJumpOnAppend = Math.abs(sc.scrollTop - savedTop);
      const unread = sc.unreadCount.value;
      const jumpVisible = !sc.querySelector('[data-part="jump"]').hidden;

      // Manual scroll back within threshold re-engages atBottom.
      sc.scrollTop = sc.scrollHeight - sc.clientHeight - 4;
      sc.dispatchEvent(new Event('scroll'));
      const atBottomAfterManual = sc.atBottom.value && sc.unreadCount.value === 0;

      // Disengage again, then re-engage via scrollToBottom().
      sc.scrollTop = 120; sc.dispatchEvent(new Event('scroll'));
      addRow('Row 60'); await window.__frames(1);
      sc.scrollToBottom();
      const atBottomAfterMethod = sc.atBottom.value && Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop) <= 2;
      const recordedPinEvents = [...pinEvents];
      const scrollPadBottom = parseFloat(getComputedStyle(sc).scrollPaddingBottom);

      // Pull-to-refresh touch simulation helper returning whether any touchmove was defaultPrevented.
      const touchDrag = async (target, y0, y1) => {
        let prevented = false;
        const mkT = (y) => new Touch({ identifier: 1, target, clientX: 120, clientY: y, pageX: 120, pageY: y });
        target.dispatchEvent(new TouchEvent('touchstart', { touches: [mkT(y0)], targetTouches: [mkT(y0)], changedTouches: [mkT(y0)], bubbles: true, cancelable: true }));
        for (let s = 1; s <= 4; s++) {
          const y = y0 + ((y1 - y0) * s) / 4;
          const mv = new TouchEvent('touchmove', { touches: [mkT(y)], targetTouches: [mkT(y)], changedTouches: [mkT(y)], bubbles: true, cancelable: true });
          target.dispatchEvent(mv);
          if (mv.defaultPrevented) prevented = true;
        }
        target.dispatchEvent(new TouchEvent('touchend', { touches: [], targetTouches: [], changedTouches: [mkT(y1)], bubbles: true, cancelable: true }));
        await Promise.resolve(); await Promise.resolve();
        return prevented;
      };

      const first = sc.firstElementChild;
      sc.scrollToTop();
      const ptrTopPrevented = await touchDrag(first, 60, 260); // valid downward pull at scrollTop === 0 -> triggers once, 0 preventDefault
      const ptrRoot = refreshes;

      const ptrUpPrevented = await touchDrag(first, 220, 60); // upward drag -> must NOT trigger, 0 preventDefault
      const ptrUp = refreshes;

      sc.scrollTop = sc.scrollHeight - sc.clientHeight; sc.dispatchEvent(new Event('scroll'));
      const ptrBotPrevented = await touchDrag(first, 260, 60); // bottom upward pull -> 0 preventDefault, native stretch unimpeded
      const ptrBot = refreshes;

      sc.scrollTop = 80; sc.dispatchEvent(new Event('scroll'));
      await touchDrag(first, 60, 260); // scrollTop > 0 -> must NOT trigger
      const ptrScrolled = refreshes;

      // Nested overflow scroller, [data-ptr-block], and [role="dialog"][aria-modal="true"] child -> must NOT trigger.
      const nested = document.createElement('div');
      nested.style.overflowY = 'auto'; nested.style.blockSize = '40px';
      const inner = document.createElement('div'); inner.style.blockSize = '120px'; nested.appendChild(inner);
      const blk = document.createElement('div'); blk.dataset.ptrBlock = ''; blk.style.blockSize = '20px';
      const modal = document.createElement('div'); modal.setAttribute('role', 'dialog'); modal.setAttribute('aria-modal', 'true'); modal.style.blockSize = '20px';
      sc.prepend(nested, blk, modal);
      sc.scrollToTop();
      await touchDrag(inner, 60, 260); const ptrNested = refreshes;
      await touchDrag(blk, 60, 260); const ptrBlocked = refreshes;
      await touchDrag(modal, 60, 260); const ptrModal = refreshes;

      // Clearing onRefresh = null tears down PTR listener cleanly; top pull no longer fires refresh().
      sc.onRefresh = null;
      const ptrClearedPrevented = await touchDrag(first, 60, 260);
      const ptrAfterClear = refreshes;

      // Native OS overscroll: zero synthetic JS transform/willChange and overscrollBehaviorY === 'contain'.
      const overscrollBehaviorY = getComputedStyle(sc).overscrollBehaviorY;
      const inlineTransform = sc.style.transform;
      const inlineWillChange = sc.style.willChange;

      // Fresh <imp-scroll> without onRefresh attaches ZERO touchstart/touchmove/wheel listeners.
      const plain = document.createElement('imp-scroll');
      const attached = [];
      const origAdd = plain.addEventListener.bind(plain);
      plain.addEventListener = (type, fn, opts) => {
        attached.push({ type, passive: typeof opts === 'object' ? opts?.passive : undefined });
        return origAdd(type, fn, opts);
      };
      st.appendChild(plain);
      const plainTouchOrWheel = attached.filter((e) => e.type.startsWith('touch') || e.type === 'wheel').length;
      const plainNonPassive = attached.filter((e) => e.passive === false).length;
      plain.remove();

      return {
        pinnedDist, atBottomAfter50, atBottomAfterUp, scrollJumpOnAppend, unread, jumpVisible,
        atBottomAfterManual, atBottomAfterMethod, pinEvents: recordedPinEvents, scrollPadBottom,
        ptrRoot, ptrUp, ptrBot, ptrScrolled, ptrNested, ptrBlocked, ptrModal, ptrAfterClear,
        ptrTopPrevented, ptrUpPrevented, ptrBotPrevented, ptrClearedPrevented,
        overscrollBehaviorY, inlineTransform, inlineWillChange, plainTouchOrWheel, plainNonPassive,
      };
    })()`);

    assert.ok(res.pinnedDist <= 2, `pinned stream drift ${res.pinnedDist}px > 2px`);
    assert.equal(res.atBottomAfter50, true);
    assert.equal(res.atBottomAfterUp, false);
    assert.equal(res.scrollJumpOnAppend, 0);
    assert.equal(res.unread, 10);
    assert.equal(res.jumpVisible, true);
    assert.equal(res.atBottomAfterManual, true);
    assert.equal(res.atBottomAfterMethod, true);
    assert.deepEqual(res.pinEvents, [false, true, false, true]);
    assert.equal(res.scrollPadBottom, 28);
    assert.equal(res.ptrRoot, 1);
    assert.equal(res.ptrUp, 1);
    assert.equal(res.ptrBot, 1);
    assert.equal(res.ptrScrolled, 1);
    assert.equal(res.ptrNested, 1);
    assert.equal(res.ptrBlocked, 1);
    assert.equal(res.ptrModal, 1);
    assert.equal(res.ptrAfterClear, 1);
    assert.equal(res.ptrTopPrevented, false);
    assert.equal(res.ptrUpPrevented, false);
    assert.equal(res.ptrBotPrevented, false);
    assert.equal(res.ptrClearedPrevented, false);
    assert.equal(res.overscrollBehaviorY, 'contain');
    assert.equal(res.inlineTransform, '');
    assert.equal(res.inlineWillChange, '');
    assert.equal(res.plainTouchOrWheel, 0);
    assert.equal(res.plainNonPassive, 0);
  });

  it('Edge Case #4: <imp-toolbar> overflow+Esc+RTL roving, <imp-statusbar> priority+live, <imp-section group> scoped accordion+lazy+0ms reduce & <imp-stack>', async () => {
    await cdp.setViewport(900, 700);
    const tbOpen = await cdp.eval<{
      wideOverflow: number; narrowOverflow: number; narrowClipped: boolean; expanded: boolean;
      ltrNext: string; rtlNext: string;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const wrap = document.createElement('div'); wrap.id = 'tb-wrap'; wrap.style.inlineSize = '640px';
      const tb = document.createElement('imp-toolbar'); tb.id = 'tb'; tb.label = 'Editor actions';
      const defs = [['save', 'Save', 0, false], ['dis', 'Disabled', 0, true], ['fmt', 'Format', 1, false], ['lint', 'Verify', 2, false], ['share', 'Share', 3, false], ['exp', 'Export', 4, false]];
      for (const [id, lbl, pr, dis] of defs) {
        const b = document.createElement('button'); b.type = 'button'; b.id = 'tb-' + id; b.textContent = lbl;
        b.style.inlineSize = '88px'; if (pr) b.dataset.priority = String(pr); b.disabled = dis; tb.appendChild(b);
      }
      wrap.appendChild(tb); st.appendChild(wrap);
      await window.__frames(2);
      const wideOverflow = tb.overflowCount;

      // LTR roving skips disabled #tb-dis (save -> fmt).
      const save = document.getElementById('tb-save'); save.focus();
      save.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const ltrNext = document.activeElement?.id || '';

      // RTL roving flips ArrowRight/ArrowLeft (from save, ArrowLeft moves to fmt; ArrowRight wraps to exp).
      document.documentElement.dir = 'rtl';
      save.focus();
      save.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
      const rtlNext = document.activeElement?.id || '';
      document.documentElement.dir = 'ltr';

      // Shrink toolbar to force low-priority/trailing overflow with 0 horizontal clipping.
      wrap.style.inlineSize = '240px';
      await window.__frames(2);
      const narrowOverflow = tb.overflowCount;
      const narrowClipped = tb.scrollWidth > tb.clientWidth + 1;
      tb.querySelector('[data-part="overflow-trigger"]').click();
      await window.__frames(1);
      const expanded = tb.querySelector('[data-part="overflow-trigger"]').getAttribute('aria-expanded') === 'true';
      return { wideOverflow, narrowOverflow, narrowClipped, expanded, ltrNext, rtlNext };
    })()`);
    assert.equal(tbOpen.wideOverflow, 0);
    assert.equal(tbOpen.ltrNext, 'tb-fmt');
    assert.equal(tbOpen.rtlNext, 'tb-fmt');
    assert.ok(tbOpen.narrowOverflow >= 3, `expected >=3 overflowed items, got ${tbOpen.narrowOverflow}`);
    assert.equal(tbOpen.narrowClipped, false);
    assert.equal(tbOpen.expanded, true);

    // Real hardware Escape closes overflow popover and restores focus to overflow trigger; widen restores all items.
    await cdp.pressKey('Escape', 'Escape', 27);
    const tbAfter = await cdp.eval<{ closed: boolean; focusOnTrigger: boolean; restoredCount: number; triggerHidden: boolean; order: string[] }>(`(async () => {
      const tb = document.getElementById('tb'), trig = tb.querySelector('[data-part="overflow-trigger"]');
      const closed = !tb.overflowOpen && trig.getAttribute('aria-expanded') === 'false';
      const focusOnTrigger = document.activeElement === trig && trig.matches(':focus-visible') && parseFloat(getComputedStyle(trig).outlineWidth) >= 2;
      document.getElementById('tb-wrap').style.inlineSize = '640px';
      await window.__frames(2);
      const order = [...tb.children].filter((c) => !c.dataset.part).map((c) => c.id);
      return { closed, focusOnTrigger, restoredCount: tb.overflowCount, triggerHidden: trig.hidden, order };
    })()`);
    assert.equal(tbAfter.closed, true);
    assert.equal(tbAfter.focusOnTrigger, true);
    assert.equal(tbAfter.restoredCount, 0);
    assert.equal(tbAfter.triggerHidden, true);
    assert.deepEqual(tbAfter.order, ['tb-save', 'tb-dis', 'tb-fmt', 'tb-lint', 'tb-share', 'tb-exp']);

    // <imp-section group> container-scoped accordion, lazy mount + 0-reparent keep-alive, 0ms reduced-motion, <imp-statusbar>, <imp-stack>.
    const rest = await cdp.eval<{
      aClosedOnB: boolean; otherGroupStaysOpen: boolean;
      lazyBefore: number; lazyAfter1: number; lazyAfter2: number; sameLazyNode: boolean;
      reducedImmediate: boolean; reducedDur: string;
      sbHidden: string[]; sbRestored: number; sbLive: string; sbCompactA11y: string;
      stackRowRtl: boolean;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const box1 = document.createElement('div'), box2 = document.createElement('div');
      let lazyMounts = 0, lazyEl = null;
      const sA = document.createElement('imp-section'); sA.title = 'A'; sA.group = 'g'; sA.open = true; sA.append('Body A');
      const sB = document.createElement('imp-section'); sB.title = 'B'; sB.group = 'g'; sB.lazy = true;
      sB.renderBody = () => { lazyMounts++; lazyEl = document.createElement('span'); lazyEl.id = 'lazy-node'; lazyEl.textContent = 'Lazy B'; return lazyEl; };
      const sOther = document.createElement('imp-section'); sOther.title = 'Other'; sOther.group = 'g'; sOther.open = true; sOther.append('Other box');
      box1.append(sA, sB); box2.append(sOther); st.append(box1, box2);
      const lazyBefore = lazyMounts;
      sB.querySelector('[data-part="trigger"]').click();
      const aClosedOnB = !sA.open && sA.querySelector('[data-part="trigger"]').getAttribute('aria-expanded') === 'false' && sB.open;
      const otherGroupStaysOpen = sOther.open;
      const lazyAfter1 = lazyMounts, firstNode = lazyEl;

      // Reduced-motion collapses in 0ms and keeps lazy body mounted on close/reopen.
      document.documentElement.dataset.motion = 'reduce';
      const panelB = sB.querySelector('[data-part="panel"]');
      const reducedDur = getComputedStyle(panelB).transitionDuration;
      sB.toggle(false);
      const reducedImmediate = panelB.dataset.state === 'closed' && panelB.hidden && panelB.inert && panelB.getBoundingClientRect().height === 0 && panelB.contains(firstNode);
      sB.toggle(true);
      const lazyAfter2 = lazyMounts, sameLazyNode = document.getElementById('lazy-node') === firstNode;
      delete document.documentElement.dataset.motion;

      // <imp-statusbar> priority shedding + polite live + compact icon-only.
      const sbWrap = document.createElement('div'); sbWrap.style.inlineSize = '150px';
      const sb = document.createElement('imp-statusbar');
      sb.items = [
        { id: 'must', label: 'Online', tone: 'ok', slot: 'start', priority: 0 },
        { id: 'warn', label: 'Degraded latency', tone: 'warn', slot: 'center', priority: 1, live: true },
        { id: 'low', label: 'Encoding UTF-8 LF', slot: 'end', priority: 3 },
      ];
      sbWrap.appendChild(sb); st.appendChild(sbWrap);
      await window.__frames(2);
      const sbHidden = [...sb.hiddenIds];
      const sbLive = sb.querySelector('[data-part="live"]').textContent;
      sbWrap.style.inlineSize = '640px';
      await window.__frames(2);
      const sbRestored = sb.hiddenIds.length;
      const sbMini = document.createElement('imp-statusbar'); sbMini.compact = true;
      sbMini.items = [{ id: 'dot', ariaLabel: 'All clear', tone: 'ok', slot: 'end' }];
      st.appendChild(sbMini);
      const sbCompactA11y = sbMini.querySelector('[data-part="item"]').getAttribute('aria-label');

      // <imp-stack direction="row"> flips inline flow in RTL.
      const stk = document.createElement('imp-stack'); stk.direction = 'row'; stk.gap = '3'; stk.setAttribute('dir', 'rtl');
      const c1 = document.createElement('span'); c1.textContent = 'First';
      const c2 = document.createElement('span'); c2.textContent = 'Second';
      stk.append(c1, c2); st.appendChild(stk);
      const stackRowRtl = c1.getBoundingClientRect().left > c2.getBoundingClientRect().left;

      return {
        aClosedOnB, otherGroupStaysOpen, lazyBefore, lazyAfter1, lazyAfter2, sameLazyNode,
        reducedImmediate, reducedDur, sbHidden, sbRestored, sbLive, sbCompactA11y, stackRowRtl,
      };
    })()`);

    assert.equal(rest.aClosedOnB, true);
    assert.equal(rest.otherGroupStaysOpen, true);
    assert.equal(rest.lazyBefore, 0);
    assert.equal(rest.lazyAfter1, 1);
    assert.equal(rest.lazyAfter2, 1);
    assert.equal(rest.sameLazyNode, true);
    assert.equal(rest.reducedImmediate, true);
    assert.equal(rest.reducedDur, '0s');
    assert.ok(rest.sbHidden.includes('low') && !rest.sbHidden.includes('must'), `unexpected shed: ${JSON.stringify(rest.sbHidden)}`);
    assert.equal(rest.sbRestored, 0);
    assert.equal(rest.sbLive, 'Degraded latency');
    assert.equal(rest.sbCompactA11y, 'All clear');
    assert.equal(rest.stackRowRtl, true);
  });

  it('Edge Case #5a: <imp-grid> 360px span clamp, all 9 fixtures, 3-theme x light/dark AA + AAA, forced-colors, reduced-motion & >=44px coarse', async () => {
    await cdp.setViewport(900, 700);
    const gridRes = await cdp.eval<{ narrowCols: number; narrowOverflow: boolean; childFits: boolean; wideCols: number; wideSpanW: number; unitW: number }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const box = document.createElement('div'); box.style.inlineSize = '360px';
      const g = document.createElement('imp-grid'); g.minColWidth = '180px'; g.gap = '3';
      const hero = document.createElement('div'); hero.dataset.colSpan = '4'; hero.textContent = 'Span-4 hero';
      const a = document.createElement('div'); a.textContent = 'A';
      const b = document.createElement('div'); b.textContent = 'B';
      g.append(hero, a, b); box.appendChild(g); st.appendChild(box);
      await window.__frames(2);
      const gr = g.getBoundingClientRect(), hr = hero.getBoundingClientRect();
      const narrowCols = g.activeColumns;
      const narrowOverflow = g.scrollWidth > g.clientWidth;
      const childFits = hr.right <= gr.right + 0.5 && hr.width <= gr.width + 0.5;
      box.style.inlineSize = '840px';
      await window.__frames(2);
      return { narrowCols, narrowOverflow, childFits, wideCols: g.activeColumns, wideSpanW: hero.getBoundingClientRect().width, unitW: a.getBoundingClientRect().width };
    })()`);
    assert.equal(gridRes.narrowCols, 1);
    assert.equal(gridRes.narrowOverflow, false);
    assert.equal(gridRes.childFits, true);
    assert.equal(gridRes.wideCols, 4);
    assert.ok(gridRes.wideSpanW > gridRes.unitW * 3.5);

    // Mount every scenario across all 9 dev-only gallery fixtures.
    const fixCount = await cdp.eval<number>(`(async () => {
      const names = ['shell', 'split', 'pane', 'stack', 'grid', 'scroll', 'toolbar', 'statusbar', 'section'];
      const st = document.getElementById('stage');
      let count = 0;
      for (const n of names) {
        const mod = await import('/ui/gallery/fixtures/' + n + '.fixture.js');
        const fx = mod.default;
        if (!fx || fx.id !== n || fx.tag !== 'imp-' + n || !fx.scenarios.length) throw new Error('bad fixture ' + n);
        for (const sc of fx.scenarios) {
          st.replaceChildren();
          const el = sc.render(st);
          if (!(el instanceof HTMLElement)) throw new Error('scenario failed ' + n + ':' + sc.id);
          await window.__frames(1);
          count++;
        }
      }
      st.replaceChildren();
      return count;
    })()`);
    assert.ok(fixCount >= 14, `expected >=14 fixture scenarios, got ${fixCount}`);

    // 3 themes x light/dark x standard (AA >= 4.5) & more (AAA >= 7.0) contrast across all interactive/text parts.
    const contrastFailures = await cdp.eval<string[]>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const shell = document.createElement('imp-shell'); shell.style.blockSize = '380px';
      const tb = document.createElement('imp-toolbar'); tb.dataset.slot = 'topbar'; tb.style.inlineSize = '180px';
      for (const n of ['Alpha', 'Beta', 'Gamma', 'Delta']) { const b = document.createElement('button'); b.textContent = n; b.style.inlineSize = '72px'; tb.appendChild(b); }
      const sp = document.createElement('imp-split'); sp.dataset.slot = 'main';
      const p1 = document.createElement('imp-pane'); p1.label = 'Left';
      const sec = document.createElement('imp-section'); sec.title = 'Section Heading'; sec.open = true;
      const sc = document.createElement('imp-scroll'); sc.pin = 'bottom'; sc.style.blockSize = '120px';
      for (let i = 0; i < 8; i++) { const d = document.createElement('div'); d.style.blockSize = '28px'; d.textContent = 'Item ' + i; sc.appendChild(d); }
      sec.appendChild(sc); p1.appendChild(sec);
      const p2 = document.createElement('imp-pane'); p2.label = 'Right'; p2.textContent = 'Right content';
      sp.append(p1, p2);
      const pip = document.createElement('imp-pane'); pip.dataset.slot = 'float'; pip.pin = 'float'; pip.label = 'Float PiP'; pip.width = 220; pip.height = 110;
      const sb = document.createElement('imp-statusbar'); sb.dataset.slot = 'bottombar';
      sb.items = [
        { id: 'ok', label: 'Ready', tone: 'ok', slot: 'start' },
        { id: 'warn', label: 'Warning', tone: 'warn', slot: 'center' },
        { id: 'err', label: 'Fault', tone: 'danger', slot: 'end' },
        { id: 'act', label: 'Retry', slot: 'end', onAction: () => {} },
      ];
      shell.append(tb, sp, pip, sb); st.appendChild(shell);
      await window.__frames(2);
      sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll'));
      const add = document.createElement('div'); add.textContent = 'New'; sc.appendChild(add);
      sp.toggleZoom(0);
      await window.__frames(1);

      const parseRgba = (s) => {
        const c = document.createElement('canvas'); c.width = c.height = 1;
        const ctx = c.getContext('2d'); ctx.fillStyle = s; ctx.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
        return [r / 255, g / 255, b / 255, a / 255];
      };
      const blend = (fg, bg) => {
        const a = fg[3] + bg[3] * (1 - fg[3]);
        return a <= 0 ? [0, 0, 0, 0] : [(fg[0]*fg[3] + bg[0]*bg[3]*(1-fg[3]))/a, (fg[1]*fg[3] + bg[1]*bg[3]*(1-fg[3]))/a, (fg[2]*fg[3] + bg[2]*bg[3]*(1-fg[3]))/a, a];
      };
      const effBg = (el) => {
        const layers = [];
        for (let cur = el; cur; cur = cur.parentElement) {
          const rgba = parseRgba(getComputedStyle(cur).backgroundColor);
          if (rgba[3] > 0) layers.push(rgba);
          if (rgba[3] >= 0.999) break;
        }
        let acc = [1, 1, 1, 1];
        for (let i = layers.length - 1; i >= 0; i--) acc = blend(layers[i], acc);
        return acc;
      };
      const lum = ([r, g, b]) => {
        const f = (v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
        return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
      };
      const ratio = (c1, c2) => { const l1 = lum(c1), l2 = lum(c2); return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05); };

      const probes = [
        ['skip', shell.querySelector('[data-part="skip-link"]')],
        ['tb-more', tb.querySelector('[data-part="overflow-trigger"]')],
        ['sec-trig', sec.querySelector('[data-part="trigger"]')],
        ['scroll-jump', sc.querySelector('[data-part="jump"]')],
        ['zoom-chip', sp.querySelector('[data-part="zoom-chip"]')],
        ['pip-title', pip.querySelector('[data-part="grab"]')],
        ['pip-dock', pip.querySelector('[data-part="dock"]')],
        ['sb-ok', sb.querySelector('[data-item-id="ok"]')],
        ['sb-warn', sb.querySelector('[data-item-id="warn"]')],
        ['sb-err', sb.querySelector('[data-item-id="err"]')],
        ['sb-act', sb.querySelector('[data-item-id="act"]')],
      ];
      const fails = [], root = document.documentElement;
      for (const theme of ['default', 'ink', 'atelier']) {
        for (const scheme of ['light', 'dark']) {
          for (const contrast of ['standard', 'more']) {
            root.dataset.theme = theme; root.dataset.scheme = scheme;
            if (contrast === 'more') root.dataset.contrast = 'more'; else delete root.dataset.contrast;
            const min = contrast === 'more' ? 7.0 : 4.5;
            for (const [name, el] of probes) {
              const bg = effBg(el), fg = blend(parseRgba(getComputedStyle(el).color), bg);
              const cr = ratio(fg, bg);
              if (cr + 0.02 < min) fails.push(theme + '/' + scheme + '/' + contrast + '/' + name + ':' + cr.toFixed(2));
            }
          }
        }
      }
      root.dataset.theme = 'default'; root.dataset.scheme = 'light'; delete root.dataset.contrast;
      return fails;
    })()`);
    assert.deepEqual(contrastFailures, [], `WCAG AA/AAA contrast failures: ${contrastFailures.join(', ')}`);

    // Emulate forced-colors: active, prefers-reduced-motion: reduce, and coarse touch pointer >= 44x44px targets.
    await cdp.setViewport(900, 700, { mobile: true, coarse: true });
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'forced-colors', value: 'active' },
        { name: 'prefers-reduced-motion', value: 'reduce' },
      ],
    });
    const mediaProof = await cdp.eval<{ forcedMatched: boolean; reduceZero: boolean; coarseViolations: string[] }>(`(async () => {
      const forcedMatched = matchMedia('(forced-colors: active)').matches && matchMedia('(prefers-reduced-motion: reduce)').matches && matchMedia('(any-pointer: coarse)').matches;
      const st = document.getElementById('stage');
      const sec = st.querySelector('imp-section');
      const reduceZero = getComputedStyle(sec.querySelector('[data-part="panel"]')).transitionDuration === '0s';
      const sp = st.querySelector('imp-split'); sp.toggleZoom(); // exit zoom so separator is visible
      const evenTb = document.createElement('imp-toolbar'); evenTb.distribute = 'even'; evenTb.style.inlineSize = '360px';
      for (const n of ['A', 'B', 'C', 'D']) { const b = document.createElement('button'); b.textContent = n; evenTb.appendChild(b); }
      st.appendChild(evenTb);
      await window.__frames(1);
      const targets = [
        ['tb-more', st.querySelector('imp-toolbar [data-part="overflow-trigger"]')],
        ['sec-trig', sec.querySelector('[data-part="trigger"]')],
        ['pip-grab', st.querySelector('imp-pane[data-free-float] [data-part="grab"]')],
        ['pip-dock', st.querySelector('imp-pane[data-free-float] [data-part="dock"]')],
        ['sb-act', st.querySelector('imp-statusbar [data-item-id="act"]')],
        ['scroll-jump', st.querySelector('imp-scroll [data-part="jump"]')],
        ['even-btn', evenTb.querySelector('button')],
      ];
      const coarseViolations = [];
      for (const [name, el] of targets) {
        const r = el.getBoundingClientRect();
        if (r.width < 43.9 || r.height < 43.9) coarseViolations.push(name + ':' + r.width.toFixed(1) + 'x' + r.height.toFixed(1));
      }
      const sep = sp.querySelector('[data-part="separator"]');
      const bf = getComputedStyle(sep, '::before');
      const sepHalo = sep.getBoundingClientRect().width - parseFloat(bf.left) - parseFloat(bf.right);
      if (sepHalo < 43.9) coarseViolations.push('sep-halo:' + sepHalo.toFixed(1));
      return { forcedMatched, reduceZero, coarseViolations };
    })()`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    assert.equal(mediaProof.forcedMatched, true);
    assert.equal(mediaProof.reduceZero, true);
    assert.deepEqual(mediaProof.coarseViolations, []);
  });

  it('Edge Case #5b: 30x mount/unmount zero-leak teardown (0 listeners/RO/MO/rAF/errors)', async () => {
    await cdp.setViewport(1280, 800);
    const result = await cdp.eval<{
      dListeners: number; dGlobal: number; dRo: number; dMo: number; raf: number;
      scrollBlockers: string[]; details: string[];
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      await window.__frames(2);

      const base = { l: window.__AUDIT.listeners(), g: window.__AUDIT.globalListeners(), ro: window.__AUDIT.ro(), mo: window.__AUDIT.mo() };
      for (let i = 0; i < 30; i++) {
        const shell = document.createElement('imp-shell');
        const tb = document.createElement('imp-toolbar'); tb.dataset.slot = 'topbar'; tb.style.inlineSize = '160px';
        for (let k = 0; k < 4; k++) { const b = document.createElement('button'); b.textContent = 'Act ' + k; b.style.inlineSize = '64px'; tb.appendChild(b); }
        const sp = document.createElement('imp-split'); sp.dataset.slot = 'main'; sp.sizes = [0.4, 0.6]; sp.collapsible = [true, false];
        const p1 = document.createElement('imp-pane'); p1.label = 'One';
        const stk = document.createElement('imp-stack'); stk.gap = '2';
        const g = document.createElement('imp-grid'); g.minColWidth = '120px';
        const gc = document.createElement('div'); gc.dataset.colSpan = '3'; gc.textContent = 'G'; g.appendChild(gc);
        const sec = document.createElement('imp-section'); sec.title = 'Sec'; sec.group = 'grp'; sec.lazy = true;
        sec.renderBody = () => document.createTextNode('Body');
        stk.append(g, sec); p1.appendChild(stk);
        const p2 = document.createElement('imp-pane'); p2.label = 'Two';
        const sc = document.createElement('imp-scroll'); sc.pin = 'bottom'; sc.style.blockSize = '100px';
        sc.onRefresh = async () => {};
        const row = document.createElement('div'); row.textContent = 'Item'; sc.appendChild(row);
        p2.appendChild(sc);
        sp.append(p1, p2);
        const pip = document.createElement('imp-pane'); pip.dataset.slot = 'float'; pip.pin = 'float'; pip.label = 'PiP';
        const dock = document.createElement('imp-pane'); dock.dataset.slot = 'float'; dock.anchor = 'bottom-end'; dock.label = 'Dock';
        const sb = document.createElement('imp-statusbar'); sb.dataset.slot = 'bottombar';
        sb.items = [{ id: 's', label: 'OK', tone: 'ok', onAction: () => {} }];
        shell.append(tb, sp, pip, dock, sb);
        st.appendChild(shell);
        sec.toggle(true);
        tb.openOverflow();
        sp.setCollapsed(0, true);
        sp.openPeek(0);
        sc.appendChild(document.createElement('div'));
        shell.remove();
      }
      await window.__frames(2);
      return {
        dListeners: window.__AUDIT.listeners() - base.l,
        dGlobal: window.__AUDIT.globalListeners() - base.g,
        dRo: window.__AUDIT.ro() - base.ro,
        dMo: window.__AUDIT.mo() - base.mo,
        raf: window.__AUDIT.raf(),
        scrollBlockers: window.__AUDIT.scrollBlockers(),
        details: window.__AUDIT.leakedDetails(),
      };
    })()`);

    assert.equal(result.dGlobal, 0, `leaked global listeners: ${result.details.join(', ')}`);
    assert.equal(result.dListeners, 0, `leaked listeners: ${result.details.join(', ')}`);
    assert.equal(result.dRo, 0, `leaked ResizeObservers: ${result.dRo}`);
    assert.equal(result.dMo, 0, `leaked MutationObservers: ${result.dMo}`);
    assert.equal(result.raf, 0, `leaked rAFs: ${result.raf}`);
    assert.deepEqual(result.scrollBlockers, []);
    assert.deepEqual(cdp.errors, [], `console/page errors: ${cdp.errors.join('\n')}`);
  });

  it('R2 regressions: P1.1-P1.5, P2.2-P2.6 & P3.1-P3.4 end-to-end behavioral proofs', async () => {
    await cdp.setViewport(1000, 700, { mobile: false, coarse: false });
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      document.documentElement.dir = 'ltr';
      const st = document.getElementById('stage'); st.replaceChildren();

      // [P1.1] <imp-split> disconnect + reconnect keeps separator keyboard, drag & dblclick alive.
      const sp = document.createElement('imp-split');
      sp.style.inlineSize = '600px'; sp.style.blockSize = '200px'; sp.sizes = [0.5, 0.5]; sp.collapsible = [true, false];
      const pa = document.createElement('imp-pane'); pa.label = 'A';
      const pb = document.createElement('imp-pane'); pb.label = 'B';
      sp.append(pa, pb); st.appendChild(sp); await window.__frames(1);
      sp.remove(); st.appendChild(sp); await window.__frames(1);
      const sep = sp.querySelector('[data-part="separator"]');
      const w0 = sp.paneSizesPx[0];
      sep.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const p11Key = Math.round(sp.paneSizesPx[0] - w0);
      const sx = sep.getBoundingClientRect().left;
      sep.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 9, pointerType: 'mouse', button: 0, buttons: 1, clientX: sx, clientY: 40, isPrimary: true, bubbles: true }));
      window.dispatchEvent(new PointerEvent('pointermove', { pointerId: 9, pointerType: 'mouse', buttons: 1, clientX: sx + 4, clientY: 40, isPrimary: true, bubbles: true }));
      window.dispatchEvent(new PointerEvent('pointermove', { pointerId: 9, pointerType: 'mouse', buttons: 1, clientX: sx + 44, clientY: 40, isPrimary: true, bubbles: true }));
      window.dispatchEvent(new PointerEvent('pointerup', { pointerId: 9, pointerType: 'mouse', buttons: 0, clientX: sx + 44, clientY: 40, isPrimary: true, bubbles: true }));
      const p11Drag = Math.round(sp.paneSizesPx[0] - w0);
      sep.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      const p11Reset = Math.abs(sp.sizes[0] - 0.5) < 1e-4;

      // [P1.2] + [P1.3] + [P1.5.3]: unpinned anchored floats (offset + width on *-end), RTL safe-area no double-flip, float chrome="none".
      st.replaceChildren();
      const sh = document.createElement('imp-shell'); sh.setAttribute('dir', 'rtl');
      sh.style.setProperty('--imp-inset-left', '44px'); sh.style.setProperty('--imp-inset-right', '12px');
      const main = document.createElement('main'); main.dataset.slot = 'main';
      const dock = document.createElement('imp-pane'); dock.dataset.slot = 'float'; dock.anchor = 'bottom-center'; dock.offset = [0, 12]; dock.label = 'Dock';
      const dIn = document.createElement('div'); dIn.style.inlineSize = '120px'; dIn.style.blockSize = '30px'; dock.appendChild(dIn);
      const corner = document.createElement('imp-pane'); corner.dataset.slot = 'float'; corner.anchor = 'top-end'; corner.width = 180; corner.label = 'Corner';
      const cIn = document.createElement('div'); cIn.style.blockSize = '24px'; corner.appendChild(cIn);
      const chromelessPip = document.createElement('imp-pane'); chromelessPip.dataset.slot = 'float'; chromelessPip.pin = 'float'; chromelessPip.chrome = 'none'; chromelessPip.label = 'NoChrome';
      sh.append(main, dock, corner, chromelessPip); st.appendChild(sh);
      await window.__frames(2);
      const safe = sh.safeWorkRect.value, ins = sh.reservedInsets.value;
      const p12 = dock.isAnchoredFloat && dock.hasAttribute('data-anchored-float') && getComputedStyle(dock.querySelector('[data-part="grab-bar"]')).display === 'none'
        && Math.round(700 - dock.getBoundingClientRect().bottom) === 12 && safe.bottom <= dock.getBoundingClientRect().top
        && Math.round(corner.getBoundingClientRect().width) === 180;
      const p13 = Math.round(safe.left) === 44 && Math.round(safe.right) === 988 && ins.start === 12 && ins.end === 44;
      const p15FloatNoChrome = getComputedStyle(chromelessPip.querySelector('[data-part="grab-bar"]')).display === 'none';

      // [P2.6] Native <dialog>.showModal() without aria-modal does NOT get F6 swallowed.
      const ndlg = document.createElement('dialog');
      const nb = document.createElement('button'); nb.textContent = 'OK'; ndlg.appendChild(nb); st.appendChild(ndlg); ndlg.showModal(); nb.focus();
      const f6Ev = new KeyboardEvent('keydown', { key: 'F6', bubbles: true, cancelable: true });
      document.dispatchEvent(f6Ev);
      const p26 = !f6Ev.defaultPrevented && document.activeElement === nb;
      ndlg.close(); ndlg.remove();

      // [P1.4] + [P1.5.2] + [P2.2] + [P3.1] + [P3.4]: <imp-toolbar> spacer, outside-click focus, single tabindex=0, dynamic append, gap=0, clip-margin, distribute=even hidden.
      st.replaceChildren();
      const ext = document.createElement('button'); ext.id = 'ext'; ext.textContent = 'Outside';
      const box = document.createElement('div'); box.style.inlineSize = '500px';
      const tb = document.createElement('imp-toolbar'); tb.label = 'Bar';
      const b1 = document.createElement('button'); b1.textContent = 'One'; b1.style.inlineSize = '50.4px';
      const spc = document.createElement('span'); spc.dataset.slot = 'spacer';
      const b2 = document.createElement('button'); b2.textContent = 'Two'; b2.style.inlineSize = '50.4px';
      tb.append(b1, spc, b2); box.appendChild(tb); st.append(ext, box);
      await window.__frames(2);
      const p14Wide = tb.overflowCount === 0 && b2.getBoundingClientRect().left - b1.getBoundingClientRect().right > 300;
      box.style.inlineSize = '100px'; await window.__frames(2);
      const p14Narrow = tb.overflowCount === 1 && spc.parentElement === tb && b2.parentElement === tb.querySelector('[data-part="overflow-popover"]');
      const trig = tb.querySelector('[data-part="overflow-trigger"]');
      trig.focus(); tb.openOverflow();
      ext.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true }));
      const noTrigSteal = !tb.overflowOpen && document.activeElement !== trig;
      trig.focus(); tb.openOverflow(); tb.closeOverflow(false);
      const p22Outside = noTrigSteal && document.activeElement !== trig;
      box.style.inlineSize = '500px'; await window.__frames(2);
      const b3 = document.createElement('button'); b3.textContent = 'Three'; tb.appendChild(b3); await window.__frames(1);
      const barBtns = [b1, b2, b3];
      const p14Restore = tb.overflowCount === 0 && barBtns.filter((x) => x.getAttribute('tabindex') === '0').length === 1 && Boolean(b3.compareDocumentPosition(trig) & 4);
      const tb0 = document.createElement('imp-toolbar'); tb0.gap = '0'; tb0.style.inlineSize = '200px';
      for (const n of ['L', 'R']) { const b = document.createElement('button'); b.textContent = n; b.style.inlineSize = '100px'; tb0.appendChild(b); }
      tb0.hidden = true; tb0.distribute = 'even'; st.appendChild(tb0);
      const p15TbHidden = getComputedStyle(tb0).display === 'none';
      tb0.hidden = false; tb0.distribute = 'start'; await window.__frames(2);
      const p31Gap0 = tb0.overflowCount === 0 && getComputedStyle(tb0).columnGap === '0px' && getComputedStyle(tb0).overflowClipMargin.endsWith('4px');

      // [P1.5.1] + [P1.5.4]: <imp-statusbar> start/center intrinsic shedding & slotted [hidden] specificity.
      const sbBox = document.createElement('div'); sbBox.style.inlineSize = '140px';
      const sb = document.createElement('imp-statusbar');
      sb.items = [
        { id: 's0', label: 'Ready', slot: 'start', priority: 0 },
        { id: 's2', label: 'Workspace index synced', slot: 'start', priority: 2 },
        { id: 'c1', label: 'Branch main clean', slot: 'center', priority: 1 },
      ];
      const slEnd = document.createElement('span'); slEnd.id = 'sl-end'; slEnd.dataset.slot = 'end'; slEnd.dataset.priority = '3'; slEnd.textContent = 'UTF-8';
      sb.appendChild(slEnd); sbBox.appendChild(sb); st.appendChild(sbBox); await window.__frames(2);
      const p15Sb = sb.hiddenIds.includes('sl-end') && sb.hiddenIds.includes('s2') && !sb.hiddenIds.includes('s0')
        && getComputedStyle(slEnd).display === 'none' && getComputedStyle(sb.querySelector('[data-item-id="s2"]')).display === 'none';
      sbBox.style.inlineSize = '700px'; await window.__frames(2);
      const p15SbRestore = sb.hiddenIds.length === 0 && getComputedStyle(slEnd).display !== 'none' && slEnd.getBoundingClientRect().width > 20;

      // [P2.3] + [P3.2]: <imp-scroll> wrapper-list unread + pin='none' hides jump pill + axis='x' horizontal fade.
      const sc = document.createElement('imp-scroll'); sc.pin = 'bottom'; sc.style.blockSize = '100px'; sc.style.inlineSize = '240px';
      const list = document.createElement('div'); sc.appendChild(list); st.appendChild(sc);
      for (let i = 0; i < 10; i++) { const d = document.createElement('div'); d.style.blockSize = '28px'; d.textContent = 'M' + i; list.appendChild(d); }
      await window.__frames(1);
      sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll'));
      const card = document.createElement('div'); card.style.blockSize = '28px'; list.appendChild(card);
      const row = document.createElement('div'); card.appendChild(row); row.appendChild(document.createElement('span'));
      await window.__frames(1);
      const jump = sc.querySelector('[data-part="jump"]');
      const p23Wrap = sc.unreadCount.value === 1 && !jump.hidden;
      sc.pin = 'none'; await new Promise((res) => setTimeout(res, 220));
      const p23Unpin = jump.hidden && jump.dataset.state === 'closed' && sc.unreadCount.value === 0;
      const scx = document.createElement('imp-scroll'); scx.axis = 'x'; scx.fade = true; scx.style.inlineSize = '100px';
      const wide = document.createElement('div'); wide.style.inlineSize = '300px'; wide.style.blockSize = '20px'; scx.appendChild(wide); st.appendChild(scx);
      await window.__frames(1);
      const p32XFade = getComputedStyle(scx).maskImage.includes('270deg');

      // [P2.4]: <imp-section disabled> blocks drivable toggle; whitespace text doesn't suppress post-connect renderBody.
      const sDis = document.createElement('imp-section'); sDis.title = 'Locked'; sDis.disabled = true; st.appendChild(sDis);
      const sSnap = window.__M4A.drivable.enumerateDrivables().find((n) => n.kind === 'section' && n.label === 'Locked');
      await window.__M4A.drivable.actOnDrivable({ ref: sSnap.ref, expectEpoch: sSnap.stateEpoch, command: 'section.toggle', args: { open: true } }, { source: 'webmcp', manifest: window.__M4A.doors.FIRST_PARTY_MANIFEST });
      const sWs = document.createElement('imp-section'); sWs.title = 'WS'; sWs.appendChild(document.createTextNode('   \\n  ')); st.appendChild(sWs);
      sWs.renderBody = () => { const b = document.createElement('b'); b.id = 'ws-b'; b.textContent = 'Mounted'; return b; };
      sWs.toggle(true);
      const p24 = !sDis.open && Boolean(sWs.querySelector('#ws-b'));

      // [P2.5] + [P3.3]: <imp-grid min-col-width="50%"> clamps span at 360px & columns=NaN rejected.
      const gb = document.createElement('div'); gb.style.inlineSize = '360px';
      const gr = document.createElement('imp-grid'); gr.minColWidth = '50%'; gr.gap = '3'; gr.columns = Number.NaN;
      const gh = document.createElement('div'); gh.dataset.colSpan = '3'; gh.textContent = 'Hero';
      gr.append(gh, document.createElement('div')); gb.appendChild(gr); st.appendChild(gb); await window.__frames(2);
      const p25 = gr.columns === undefined && !gr.hasAttribute('columns') && gr.activeColumns === 1 && gr.scrollWidth <= gr.clientWidth;

      st.replaceChildren();
      return { p11Key, p11Drag, p11Reset, p12, p13, p15FloatNoChrome, p26, p14Wide, p14Narrow, p22Outside, p14Restore, p15TbHidden, p31Gap0, p15Sb, p15SbRestore, p23Wrap, p23Unpin, p32XFade, p24, p25 };
    })()`);

    assert.deepEqual(r, {
      p11Key: 24, p11Drag: 64, p11Reset: true,
      p12: true, p13: true, p15FloatNoChrome: true, p26: true,
      p14Wide: true, p14Narrow: true, p22Outside: true, p14Restore: true, p15TbHidden: true, p31Gap0: true,
      p15Sb: true, p15SbRestore: true,
      p23Wrap: true, p23Unpin: true, p32XFade: true,
      p24: true, p25: true,
    });
    assert.deepEqual(cdp.errors, []);
  });

  it('Edge Case #7: <imp-shell> normalizes slot="topbar|main|bottombar" and enforces notched LTR/RTL & VK edge-to-edge safe-area', async () => {
    await cdp.setViewport(844, 390);
    const r = await cdp.eval<{
      ltrOk: boolean;
      rtlOk: boolean;
      vkDropOk: boolean;
      safeRectOk: boolean;
    }>(`(async () => {
      const root = document.documentElement;
      const st = document.getElementById('stage');
      st.replaceChildren();
      root.style.setProperty('--imp-inset-top', '24px');
      root.style.setProperty('--imp-inset-right', '16px');
      root.style.setProperty('--imp-inset-bottom', '21px');
      root.style.setProperty('--imp-inset-left', '47px');

      const sh = document.createElement('imp-shell');
      const top = document.createElement('header'); top.setAttribute('slot', 'topbar');
      const topBtn = document.createElement('button'); topBtn.textContent = 'Top'; top.appendChild(topBtn);
      const main = document.createElement('main'); main.setAttribute('slot', 'main');
      const mainBox = document.createElement('div'); mainBox.style.blockSize = '40px'; main.appendChild(mainBox);
      const bot = document.createElement('footer'); bot.setAttribute('slot', 'bottombar');
      const botInner = document.createElement('div');
      const botBtn = document.createElement('button'); botBtn.textContent = 'Act'; botInner.appendChild(botBtn);
      bot.appendChild(botInner);
      sh.append(top, main, bot);
      st.appendChild(sh);
      await window.__frames(2);
      sh.measure();

      const check = () => {
        const tr = top.getBoundingClientRect(), br = bot.getBoundingClientRect();
        const tcs = getComputedStyle(top), bcs = getComputedStyle(bot);
        const tbr = topBtn.getBoundingClientRect(), bbr = botBtn.getBoundingClientRect(), mbr = mainBox.getBoundingClientRect();
        return (
          top.dataset.slot === 'topbar' && main.dataset.slot === 'main' && bot.dataset.slot === 'bottombar' &&
          Math.round(tr.top) === 0 && Math.round(tr.left) === 0 && Math.round(tr.right) === 844 &&
          Math.round(br.bottom) === 390 && Math.round(br.left) === 0 && Math.round(br.right) === 844 &&
          parseFloat(tcs.paddingTop) === 24 && parseFloat(tcs.paddingLeft) === 47 && parseFloat(tcs.paddingRight) === 16 &&
          parseFloat(bcs.paddingBottom) === 21 && parseFloat(bcs.paddingLeft) === 47 && parseFloat(bcs.paddingRight) === 16 &&
          tbr.top >= 23.5 && tbr.left >= 46.5 && tbr.right <= 828.5 &&
          bbr.bottom <= 369.5 && bbr.left >= 46.5 && bbr.right <= 828.5 &&
          mbr.left >= 46.5 && mbr.right <= 828.5
        );
      };
      const ltrOk = check();
      const sw = sh.safeWorkRect.value;
      const safeRectOk = Math.round(sw.left) === 47 && Math.round(sw.right) === 828 && sw.top >= Math.floor(top.getBoundingClientRect().bottom) && sw.bottom <= Math.ceil(bot.getBoundingClientRect().top);

      root.dir = 'rtl';
      await window.__frames(2);
      sh.measure();
      const rtlOk = check();

      // Inner [data-kb-open='true'] (interactive-widget=resizes-content path) drops bottom safe-area pad to 0px.
      botInner.dataset.kbOpen = 'true';
      await window.__frames(1);
      const vkDropOk = parseFloat(getComputedStyle(bot).paddingBottom) === 0;

      root.dir = 'ltr';
      for (const p of ['--imp-inset-top', '--imp-inset-right', '--imp-inset-bottom', '--imp-inset-left']) root.style.removeProperty(p);
      st.replaceChildren();
      return { ltrOk, rtlOk, vkDropOk, safeRectOk };
    })()`);
    assert.deepEqual(r, { ltrOk: true, rtlOk: true, vkDropOk: true, safeRectOk: true });
    assert.deepEqual(cdp.errors, []);
  });

  it('task-47: <imp-scroll> direction-aware progressive load-more, anchor retention, dedup, error/retry, exhaustion & non-overflow fallback', async () => {
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const st = document.getElementById('stage');
      st.replaceChildren();
      const mkRow = (id, h = 40) => {
        const d = document.createElement('div');
        d.dataset.key = id;
        d.style.blockSize = h + 'px';
        d.textContent = id;
        return d;
      };

      // 1. Upward (pin="bottom" -> default loadDir="start"): non-overflowing initial page exposes clickable fallback button.
      const sc = document.createElement('imp-scroll');
      sc.pin = 'bottom';
      sc.hasMore = true;
      sc.style.blockSize = '200px';
      sc.style.inlineSize = '300px';
      sc.setAttribute('aria-label', 'History');
      sc.append(mkRow('m-10', 48), mkRow('m-11', 48));
      const events = [];
      sc.addEventListener('imp-load-more', (e) => events.push(e.detail.direction));
      let calls = 0, gateResolve = null, mode = 'fill';
      sc.onLoadMore = async () => {
        calls++;
        if (mode === 'fill') {
          const frag = document.createDocumentFragment();
          for (let i = 0; i < 10; i++) frag.appendChild(mkRow('m-' + i, 44));
          sc.prepend(frag);
        } else if (mode === 'gated') {
          await new Promise((res) => { gateResolve = res; });
          const frag = document.createDocumentFragment();
          for (let i = -6; i < 0; i++) frag.appendChild(mkRow('m-' + i, i % 2 === 0 ? 72 : 36));
          sc.prepend(frag);
        } else if (mode === 'fail') {
          throw new Error('transient');
        } else if (mode === 'last') {
          sc.prepend(mkRow('m-oldest', 90));
          sc.hasMore = false;
        }
      };
      st.appendChild(sc);
      await window.__frames(2);
      const defaultDir = sc.loadDir;
      const idleState = sc.getAttribute('data-load-state');
      const fallbackBtn = sc.querySelector('[data-part="load-more-btn"]');
      const fallbackVisible = Boolean(
        fallbackBtn && !fallbackBtn.hidden && fallbackBtn.getBoundingClientRect().height > 0
        && getComputedStyle(sc.querySelector('[data-part="load-more-status"]')).display === 'none',
      );
      const nonOverflow = sc.scrollHeight <= sc.clientHeight;
      fallbackBtn.click();
      await window.__frames(2);
      const afterFillCalls = calls;
      const afterFillOverflow = sc.scrollHeight > sc.clientHeight;

      // 2. Scroll near top triggers once, deduplicates rapid scroll/loadMore(), keeps anchor <= 1px, 0 unread bump, no cascade.
      sc.scrollToBottom();
      await window.__frames(1);
      mode = 'gated';
      sc.scrollTop = 20;
      sc.dispatchEvent(new Event('scroll'));
      sc.scrollTop = 8;
      sc.dispatchEvent(new Event('scroll'));
      const dupP = sc.loadMore();
      const loadingState = sc.getAttribute('data-load-state');
      const loadingSig = sc.loadingMore.value;
      const statusEl = sc.querySelector('[data-part="load-more-status"]');
      const spinnerVisible = !statusEl.hidden && getComputedStyle(statusEl).display !== 'none' && getComputedStyle(fallbackBtn).display === 'none';
      await Promise.resolve();
      const callsWhileGated = calls;
      // Anchor captured when loadMore started was m-0 (at scrollTop=20).
      const anchorEl = sc.querySelector('[data-key="m-0"]');
      const beforeRel = anchorEl.getBoundingClientRect().top - sc.getBoundingClientRect().top + (sc.scrollTop - 20);
      gateResolve();
      await dupP;
      await window.__frames(3);
      const afterRel = anchorEl.getBoundingClientRect().top - sc.getBoundingClientRect().top;
      const anchorDriftPx = Math.abs(afterRel - beforeRel);
      const callsAfterPrepend = calls; // no infinite cascade
      const unreadAfterPrepend = sc.unreadCount.value;
      const stillUnpinned = !sc.atBottom.value;
      const barStillFirst = sc.firstElementChild === sc.querySelector('[data-part="load-more"]');

      // 3. Transient error clears loading, surfaces retry state, and clicking retry recovers + exhausts cleanly.
      mode = 'fail';
      sc.scrollTop = 10;
      sc.dispatchEvent(new Event('scroll'));
      await window.__frames(2);
      const errState = sc.getAttribute('data-load-state');
      const errLoading = sc.loadingMore.value;
      const retryLabel = fallbackBtn.textContent;
      mode = 'last';
      const anchor2 = sc.querySelector('[data-key="m--6"]');
      const beforeRel2 = anchor2.getBoundingClientRect().top - sc.getBoundingClientRect().top;
      fallbackBtn.click();
      await window.__frames(2);
      const afterRel2 = anchor2.getBoundingClientRect().top - sc.getBoundingClientRect().top;
      const exhaustDriftPx = Math.abs(afterRel2 - beforeRel2);
      const exhaustedState = sc.getAttribute('data-load-state');
      const barHidden = sc.querySelector('[data-part="load-more"]').hidden;
      const callsBeforeNoop = calls;
      sc.scrollTop = 0;
      sc.dispatchEvent(new Event('scroll'));
      await sc.loadMore();
      const callsAfterNoop = calls;

      // 4. Downward (pin="none" -> default loadDir="end") + drivable scroll.load_more.
      const down = document.createElement('imp-scroll');
      down.hasMore = true;
      down.style.blockSize = '120px';
      down.style.inlineSize = '240px';
      down.setAttribute('aria-label', 'Down');
      for (let i = 0; i < 8; i++) down.appendChild(mkRow('d-' + i, 40));
      let downCalls = 0;
      down.onLoadMore = async () => {
        downCalls++;
        down.appendChild(mkRow('d-more-' + downCalls, 40));
        if (downCalls >= 2) down.hasMore = false;
      };
      st.appendChild(down);
      await window.__frames(1);
      const downDir = down.loadDir;
      const downBarLast = down.lastElementChild === down.querySelector('[data-part="load-more"]');
      down.scrollTop = down.scrollHeight - down.clientHeight - 12;
      down.dispatchEvent(new Event('scroll'));
      await window.__frames(2);
      const downAfterScroll = downCalls;
      const flat = (xs) => xs.flatMap((x) => [x, ...flat(x.children ?? [])]);
      const snap = flat(window.__M4A.drivable.enumerateDrivables()).find((n) => n.kind === 'scroll' && n.label === 'Down');
      const cmdRes = await window.__M4A.drivable.actOnDrivable(
        { ref: snap.ref, expectEpoch: snap.stateEpoch, command: 'scroll.load_more', args: {} },
        { source: 'webmcp', actorLabel: 'test', manifest: window.__M4A.doors.FIRST_PARTY_MANIFEST },
      );
      if (!cmdRes.ok) throw new Error('scroll.load_more failed: ' + JSON.stringify(cmdRes));
      await window.__frames(1);
      const downAfterCmd = downCalls;
      const downExhausted = down.getAttribute('data-load-state');

      st.replaceChildren();
      return {
        defaultDir, idleState, fallbackVisible, nonOverflow, afterFillCalls, afterFillOverflow,
        loadingState, loadingSig, spinnerVisible, callsWhileGated, anchorDriftPx, callsAfterPrepend,
        unreadAfterPrepend, stillUnpinned, barStillFirst, errState, errLoading, retryLabel,
        exhaustDriftPx, exhaustedState, barHidden, noopDelta: callsAfterNoop - callsBeforeNoop,
        events, downDir, downBarLast, downAfterScroll, downAfterCmd, downExhausted,
      };
    })()`);
    assert.equal(r['defaultDir'], 'start');
    assert.equal(r['idleState'], 'idle');
    assert.equal(r['fallbackVisible'], true);
    assert.equal(r['nonOverflow'], true);
    assert.equal(r['afterFillCalls'], 1);
    assert.equal(r['afterFillOverflow'], true);
    assert.equal(r['loadingState'], 'loading');
    assert.equal(r['loadingSig'], true);
    assert.equal(r['spinnerVisible'], true);
    assert.equal(r['callsWhileGated'], 2);
    assert.ok((r['anchorDriftPx'] as number) <= 1, `expected <= 1px anchor drift, got ${r['anchorDriftPx']}`);
    assert.equal(r['callsAfterPrepend'], 2);
    assert.equal(r['unreadAfterPrepend'], 0);
    assert.equal(r['stillUnpinned'], true);
    assert.equal(r['barStillFirst'], true);
    assert.equal(r['errState'], 'error');
    assert.equal(r['errLoading'], false);
    assert.equal(r['retryLabel'], 'Retry loading earlier');
    assert.ok((r['exhaustDriftPx'] as number) <= 1, `expected <= 1px exhaust drift, got ${r['exhaustDriftPx']}`);
    assert.equal(r['exhaustedState'], 'exhausted');
    assert.equal(r['barHidden'], true);
    assert.equal(r['noopDelta'], 0);
    assert.deepEqual(r['events'], ['start', 'start', 'start', 'start']);
    assert.equal(r['downDir'], 'end');
    assert.equal(r['downBarLast'], true);
    assert.equal(r['downAfterScroll'], 1);
    assert.equal(r['downAfterCmd'], 2);
    assert.equal(r['downExhausted'], 'exhausted');
    assert.deepEqual(cdp.errors, []);
  });

  it('task-58: <imp-shell> + <imp-scroll> rise and settle with mobile keyboard (iOS visualViewport + Android layout resize) with 0 spurious load-more/pin flip/leaks', async () => {
    await cdp.setViewport(443, 862, { mobile: true });
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const root = document.documentElement;
      const realVv = window.visualViewport;
      const vvListeners = { resize: new Set(), scroll: new Set() };
      const mockVv = {
        width: 443, height: 862, offsetTop: 0, offsetLeft: 0, pageTop: 0, pageLeft: 0, scale: 1,
        addEventListener(t, fn, opts) {
          vvListeners[t]?.add(fn);
          opts?.signal?.addEventListener('abort', () => vvListeners[t]?.delete(fn), { once: true });
        },
        removeEventListener(t, fn) { vvListeners[t]?.delete(fn); },
      };
      const fireVv = () => {
        for (const fn of [...vvListeners.resize]) fn(new Event('resize'));
        for (const fn of [...vvListeners.scroll]) fn(new Event('scroll'));
      };
      Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => mockVv });
      root.style.setProperty('--imp-inset-bottom', '34px');
      try {
        const sh = document.createElement('imp-shell');
        const main = document.createElement('main'); main.dataset.slot = 'main';
        main.style.cssText = 'display:flex;flex-direction:column;block-size:100%;min-block-size:0;';
        const sc = document.createElement('imp-scroll');
        sc.pin = 'bottom'; sc.hasMore = true; sc.loadDir = 'start';
        sc.style.cssText = 'flex:1 1 auto;min-block-size:0;';
        let loadMoreCalls = 0;
        const pinEvents = [];
        sc.onLoadMore = () => { loadMoreCalls++; };
        sc.addEventListener('imp-pin-change', (e) => pinEvents.push(e.detail.pinned));
        for (let i = 0; i < 40; i++) {
          const row = document.createElement('div');
          row.dataset.key = 'r-' + i;
          row.style.blockSize = '60px';
          row.textContent = 'Row ' + i;
          sc.appendChild(row);
        }
        main.appendChild(sc);
        const bot = document.createElement('footer'); bot.dataset.slot = 'bottombar';
        const inp = document.createElement('input'); inp.style.blockSize = '40px';
        bot.appendChild(inp);
        sh.append(main, bot);
        st.appendChild(sh);
        await window.__frames(2);
        sh.measure();
        await window.__frames(2);

        const baseCh = sc.clientHeight;
        const baseBotPad = parseFloat(getComputedStyle(bot).paddingBottom);
        const dist = () => Math.max(0, sc.scrollHeight - sc.clientHeight - sc.scrollTop);

        // 1. Bottom-pinned through iOS visualViewport shrink + offsetTop=28 -> dismiss.
        inp.focus();
        mockVv.offsetTop = 28; mockVv.height = 534; // bottom inset = 300
        fireVv();
        await window.__frames(2);
        const pinnedOpenDist = dist();
        const pinnedOpenKb = sh.keyboardOpen.value;
        const pinnedOpenBotBottom = Math.round(bot.getBoundingClientRect().bottom);
        const pinnedOpenBotPad = parseFloat(getComputedStyle(bot).paddingBottom);
        const pinnedOpenMainTop = Math.round(main.getBoundingClientRect().top);
        const pinnedOpenUnread = sc.unreadCount.value;
        const pinnedPinEvents = pinEvents.length;

        inp.blur();
        mockVv.offsetTop = 0; mockVv.height = 862;
        fireVv();
        await window.__frames(2);
        const pinnedCloseDist = dist();
        const restoredBotPad = parseFloat(getComputedStyle(bot).paddingBottom);

        // 2. Near-bottom mid-history (dist ~100px): stays unpinned & restores exact scrollTop.
        const nearBotStart = Math.max(0, sc.scrollHeight - sc.clientHeight - 100);
        sc.scrollTop = nearBotStart;
        await window.__frames(2);
        pinEvents.length = 0;
        const nearBotLine = sc.scrollTop + sc.clientHeight;
        inp.focus();
        for (const h of [780, 620, 562, 518]) { mockVv.height = h; fireVv(); await window.__frames(1); }
        await window.__frames(1);
        const nearBotOpenDrift = Math.abs((sc.scrollTop + sc.clientHeight) - nearBotLine);
        inp.blur();
        for (const h of [650, 810, 862]) { mockVv.height = h; fireVv(); await window.__frames(1); }
        await window.__frames(2);
        const nearBotCloseDrift = Math.abs(sc.scrollTop - nearBotStart);
        const nearBotPinEvents = pinEvents.length;
        const nearBotAtBottom = sc.atBottom.value;

        // 3. Near-top (scrollTop=40 <= LOAD_MORE_THRESHOLD_PX): open & dismiss without triggering loadMore.
        sc.scrollToOffset(40);
        await window.__frames(2);
        loadMoreCalls = 0;
        inp.focus();
        mockVv.height = 562; fireVv();
        await window.__frames(2);
        const nearTopOpen = sc.scrollTop;
        const nearTopOpenCh = sc.clientHeight;
        inp.blur();
        mockVv.height = 862; fireVv();
        await window.__frames(2);
        const nearTopClose = sc.scrollTop;
        const nearTopLoadMore = loadMoreCalls;

        // 4. Address-bar micro-resize (36px, unfocused): zero jitter.
        sc.scrollToOffset(500);
        await window.__frames(2);
        mockVv.height = 826; fireVv();
        await window.__frames(2);
        const microTop = sc.scrollTop;
        const microCh = sc.clientHeight;
        mockVv.height = 862; fireVv();
        await window.__frames(2);

        // 5. Disconnect leaks 0 visualViewport listeners.
        st.replaceChildren();
        await window.__frames(1);
        const leakedVv = vvListeners.resize.size + vvListeners.scroll.size;

        return {
          baseCh, baseBotPad, pinnedOpenDist, pinnedOpenKb, pinnedOpenBotBottom, pinnedOpenBotPad,
          pinnedOpenMainTop, pinnedOpenUnread, pinnedPinEvents, pinnedCloseDist, restoredBotPad,
          nearBotOpenDrift, nearBotCloseDrift, nearBotPinEvents, nearBotAtBottom,
          nearTopOpenDrift: Math.abs((nearTopOpen + nearTopOpenCh) - (40 + baseCh)),
          nearTopClose, nearTopLoadMore, microTop, microChDiff: Math.abs(microCh - baseCh), leakedVv,
        };
      } finally {
        root.style.removeProperty('--imp-inset-bottom');
        Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => realVv });
      }
    })()`);
    assert.equal(r['baseBotPad'], 34);
    assert.ok((r['pinnedOpenDist'] as number) <= 1, `pinned open dist=${r['pinnedOpenDist']}`);
    assert.equal(r['pinnedOpenKb'], true);
    assert.equal(r['pinnedOpenBotBottom'], 562);
    assert.equal(r['pinnedOpenBotPad'], 0);
    assert.equal(r['pinnedOpenMainTop'], 28);
    assert.equal(r['pinnedOpenUnread'], 0);
    assert.equal(r['pinnedPinEvents'], 0);
    assert.ok((r['pinnedCloseDist'] as number) <= 1, `pinned close dist=${r['pinnedCloseDist']}`);
    assert.equal(r['restoredBotPad'], 34);
    assert.ok((r['nearBotOpenDrift'] as number) <= 1, `near-bottom open drift=${r['nearBotOpenDrift']}`);
    assert.ok((r['nearBotCloseDrift'] as number) <= 1, `near-bottom close drift=${r['nearBotCloseDrift']}`);
    assert.equal(r['nearBotPinEvents'], 0);
    assert.equal(r['nearBotAtBottom'], false);
    assert.ok((r['nearTopOpenDrift'] as number) <= 1, `near-top open drift=${r['nearTopOpenDrift']}`);
    assert.ok(Math.abs((r['nearTopClose'] as number) - 40) <= 1, `near-top close=${r['nearTopClose']}`);
    assert.equal(r['nearTopLoadMore'], 0);
    assert.equal(r['microTop'], 500);
    assert.equal(r['microChDiff'], 0);
    assert.equal(r['leakedVv'], 0);

    // 6. Android Chrome interactive-widget=resizes-content (layout + visualViewport both shrink, 0 double-shrink).
    await cdp.eval(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      document.documentElement.style.setProperty('--imp-inset-bottom', '24px');
      const sh = document.createElement('imp-shell'); sh.id = 'andr-sh';
      const main = document.createElement('main'); main.dataset.slot = 'main';
      main.style.cssText = 'display:flex;flex-direction:column;block-size:100%;min-block-size:0;';
      const sc = document.createElement('imp-scroll'); sc.id = 'andr-sc';
      sc.style.cssText = 'flex:1 1 auto;min-block-size:0;';
      const box = document.createElement('div'); box.style.blockSize = '2400px';
      sc.appendChild(box); main.appendChild(sc);
      const bot = document.createElement('footer'); bot.id = 'andr-bot'; bot.dataset.slot = 'bottombar';
      const inp = document.createElement('input'); inp.id = 'andr-inp'; inp.style.blockSize = '40px';
      bot.appendChild(inp); sh.append(main, bot); st.appendChild(sh);
      await window.__frames(2);
      sc.scrollTop = 600;
      await window.__frames(2);
      window.__andrLine = sc.scrollTop + sc.clientHeight;
      inp.focus();
    })()`);
    await cdp.setViewport(443, 562, { mobile: true });
    const andrOpen = await cdp.eval<{ kbOpen: boolean; insetKb: string; botBottom: number; botPad: number; drift: number }>(`(async () => {
      await window.__frames(3);
      const sh = document.getElementById('andr-sh'), sc = document.getElementById('andr-sc'), bot = document.getElementById('andr-bot');
      return {
        kbOpen: sh.keyboardOpen.value,
        insetKb: sh.style.getPropertyValue('--imp-inset-kb'),
        botBottom: Math.round(bot.getBoundingClientRect().bottom),
        botPad: parseFloat(getComputedStyle(bot).paddingBottom),
        drift: Math.abs((sc.scrollTop + sc.clientHeight) - window.__andrLine),
      };
    })()`);
    assert.equal(andrOpen.kbOpen, true);
    assert.equal(andrOpen.insetKb, '0px');
    assert.equal(andrOpen.botBottom, 562);
    assert.equal(andrOpen.botPad, 0);
    assert.ok(andrOpen.drift <= 1, `android open drift=${andrOpen.drift}`);
    await cdp.eval(`document.getElementById('andr-inp').blur()`);
    await cdp.setViewport(443, 862, { mobile: true });
    const andrClose = await cdp.eval<{ kbOpen: boolean; top: number; botPad: number }>(`(async () => {
      await window.__frames(3);
      const sh = document.getElementById('andr-sh'), sc = document.getElementById('andr-sc'), bot = document.getElementById('andr-bot');
      const out = { kbOpen: sh.keyboardOpen.value, top: sc.scrollTop, botPad: parseFloat(getComputedStyle(bot).paddingBottom) };
      document.documentElement.style.removeProperty('--imp-inset-bottom');
      delete window.__andrLine;
      document.getElementById('stage').replaceChildren();
      return out;
    })()`);
    assert.equal(andrClose.kbOpen, false);
    assert.ok(Math.abs(andrClose.top - 600) <= 1, `android close top=${andrClose.top}`);
    assert.equal(andrClose.botPad, 24);
    assert.deepEqual(cdp.errors, []);
  });

  it('hierarchical sticky <imp-section sticky>: 0 trapping ancestors, 3-level desktop stack, mobile 2-level folding trail, ResizeObserver, collapse anchor & forced-colors', async () => {
    await cdp.setViewport(1440, 900, { mobile: false });
    const res = await cdp.eval<{
      openPanelTransform: string;
      openBodyOverflow: string;
      closedBodyOverflow: string;
      desktopTops: [number, number, number];
      desktopHeights: [number, number, number];
      desktopZs: [number, number, number];
      zRaised: number;
      zChrome: number;
      desktopStuck: [string, string, string];
      desktopOpaque: boolean;
      desktopBorderChanged: boolean;
      l3RaisedOverlaps: boolean;
      l3AboveRaisedChild: boolean;
      l2AboveRaisedChild: boolean;
      l1AboveRaisedChild: boolean;
      scaledL2Top: number;
      scaledL1Height: number;
      collapseAnchored: boolean;
      collapseHeaderVisible: boolean;
      collapseExpanded: string;
      collapseStickyPos: string;
      chromeAboveSticky: boolean;
      overlayAboveSticky: boolean;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const sc = document.createElement('div');
      sc.id = 'sticky-sc';
      sc.style.cssText = 'position:fixed;inset:0;overflow-y:auto;overflow-x:hidden;--imp-sticky-base:20px;background:var(--imp-surface-2);';
      const filler = (n, lbl, raised = false) => {
        const d = document.createElement('div');
        for (let i = 0; i < n; i++) {
          const r = document.createElement('div');
          r.style.cssText = (raised ? 'position:relative;z-index:1;' : '') + 'height:64px;border-bottom:1px solid var(--imp-border-subtle);padding:8px;';
          if (raised) r.dataset.raisedRow = '1';
          r.textContent = lbl + ' row ' + i;
          d.appendChild(r);
        }
        return d;
      };
      const s1 = document.createElement('imp-section'); s1.title = 'Category One'; s1.sticky = true; s1.open = true;
      const s2 = document.createElement('imp-section'); s2.title = 'Section Two'; s2.sticky = true; s2.open = true;
      const s3 = document.createElement('imp-section'); s3.title = 'Group Three'; s3.sticky = true; s3.open = true;
      const sClosed = document.createElement('imp-section'); sClosed.title = 'Collapsed Four'; sClosed.sticky = true; sClosed.open = false;
      s3.append(filler(14, 'L3', true));
      s2.append(filler(4, 'L2-pre'), s3, filler(4, 'L2-post'));
      s1.append(filler(4, 'L1-pre'), s2, filler(4, 'L1-post'));
      sClosed.append(filler(4, 'Closed'));
      sc.append(s1, sClosed, filler(10, 'Tail'));
      st.appendChild(sc);
      const ac = new AbortController();
      const handle = window.__M4A.section.attachStickySections(sc, { signal: ac.signal });
      await window.__frames(3);
      handle.measure();
      const h1 = s1.querySelector(':scope > [data-part="header"]');
      const h2 = s2.querySelector(':scope > [data-part="header"]');
      const h3 = s3.querySelector(':scope > [data-part="header"]');
      const p1 = s1.querySelector(':scope > [data-part="panel"]');
      const b1 = p1.querySelector(':scope > [data-part="body"]');
      const bClosed = sClosed.querySelector(':scope > [data-part="panel"] > [data-part="body"]');
      const openPanelTransform = getComputedStyle(p1).transform;
      const openBodyOverflow = getComputedStyle(b1).overflowY;
      const closedBodyOverflow = getComputedStyle(bClosed).overflowY;
      const borderAtTop = getComputedStyle(h1).borderBottomColor;

      // Scroll deep into L3 so L1, L2, and L3 are all stuck below --imp-sticky-base=20px.
      sc.scrollTop = 760;
      await window.__frames(3);
      const r1 = h1.getBoundingClientRect(), r2 = h2.getBoundingClientRect(), r3 = h3.getBoundingClientRect();
      const c1 = getComputedStyle(h1), c2 = getComputedStyle(h2), c3 = getComputedStyle(h3);
      const desktopZs = [Number(c1.zIndex) || 0, Number(c2.zIndex) || 0, Number(c3.zIndex) || 0];
      const rootCs = getComputedStyle(document.documentElement);
      const zRaised = Number(rootCs.getPropertyValue('--imp-z-raised').trim());
      const zChrome = Number(rootCs.getPropertyValue('--imp-z-chrome').trim());
      const desktopStuck = [h1.dataset.impStickyStuck || '', h2.dataset.impStickyStuck || '', h3.dataset.impStickyStuck || ''];
      const desktopOpaque = c1.backgroundColor !== 'rgba(0, 0, 0, 0)' && c2.backgroundColor !== 'rgba(0, 0, 0, 0)' && c3.backgroundColor !== 'rgba(0, 0, 0, 0)';
      const desktopBorderChanged = c1.borderBottomColor !== borderAtTop;
      const px = r3.left + 80;
      const py3 = r3.top + r3.height / 2;
      const l3RaisedOverlaps = [...s3.querySelectorAll('[data-raised-row="1"]')].some((row) => {
        const rr = row.getBoundingClientRect();
        return px >= rr.left && px <= rr.right && py3 >= rr.top && py3 <= rr.bottom;
      });
      const l3AboveRaisedChild = h3.contains(document.elementFromPoint(px, py3));
      const l2AboveRaisedChild = h2.contains(document.elementFromPoint(px, r2.top + r2.height / 2));
      const l1AboveRaisedChild = h1.contains(document.elementFromPoint(px, r1.top + r1.height / 2));

      // Text scale 125% -> ResizeObserver remeasures and keeps L2 aligned with taller L1.
      document.documentElement.style.setProperty('--imp-text-scale', '1.25');
      await window.__frames(4);
      const scaledL1Height = h1.getBoundingClientRect().height;
      const scaledL2Top = h2.getBoundingClientRect().top;
      document.documentElement.style.removeProperty('--imp-text-scale');
      await window.__frames(3);

      // Chrome (--imp-z-chrome) and overlay (--imp-z-sheet) inside the same stacking context sit strictly above stuck headers.
      const ov = document.createElement('div');
      ov.id = 'test-overlay';
      ov.style.cssText = 'position:fixed;inset:0;z-index:var(--imp-z-chrome);background:rgba(0,0,0,0.2);';
      sc.appendChild(ov);
      const chromeAboveSticky = document.elementFromPoint(r1.left + 20, r1.top + 10) === ov;
      ov.style.zIndex = 'var(--imp-z-sheet)';
      const overlayAboveSticky = document.elementFromPoint(r1.left + 20, r1.top + 10) === ov;
      ov.remove();

      // Deep-scroll collapse of stuck L1 anchors scrollTop so L1 stays visible at top.
      const beforeScroll = sc.scrollTop;
      s1.querySelector(':scope > [data-part="header"] [data-part="trigger"]').click();
      await window.__frames(3);
      const afterScroll = sc.scrollTop;
      const r1After = h1.getBoundingClientRect();
      const collapseAnchored = afterScroll < beforeScroll - 100;
      const collapseHeaderVisible = r1After.top >= -1 && r1After.top <= 40;
      const collapseExpanded = s1.querySelector(':scope > [data-part="header"] [data-part="trigger"]').getAttribute('aria-expanded');
      const collapseStickyPos = getComputedStyle(h1).position;

      ac.abort();
      st.replaceChildren();
      return {
        openPanelTransform, openBodyOverflow, closedBodyOverflow,
        desktopTops: [r1.top, r2.top, r3.top],
        desktopHeights: [r1.height, r2.height, r3.height],
        desktopZs, zRaised, zChrome,
        desktopStuck,
        desktopOpaque, desktopBorderChanged,
        l3RaisedOverlaps, l3AboveRaisedChild, l2AboveRaisedChild, l1AboveRaisedChild,
        scaledL2Top, scaledL1Height,
        collapseAnchored, collapseHeaderVisible, collapseExpanded, collapseStickyPos, chromeAboveSticky, overlayAboveSticky,
      };
    })()`);

    assert.equal(res.openPanelTransform, 'none');
    assert.equal(res.openBodyOverflow, 'visible');
    assert.equal(res.closedBodyOverflow, 'hidden');
    assert.ok(Math.abs(res.desktopTops[0] - 20) <= 1.5, `L1 top=${res.desktopTops[0]}`);
    assert.ok(Math.abs(res.desktopTops[1] - (20 + res.desktopHeights[0])) <= 1.5, `L2 top=${res.desktopTops[1]} vs ${20 + res.desktopHeights[0]}`);
    assert.ok(Math.abs(res.desktopTops[2] - (20 + res.desktopHeights[0] + res.desktopHeights[1])) <= 1.5, `L3 top=${res.desktopTops[2]}`);
    assert.deepEqual(res.desktopZs, [4, 3, 2], `z=${JSON.stringify(res.desktopZs)}`);
    assert.ok(res.desktopZs[2] > res.zRaised && res.desktopZs[0] < res.zChrome, `z=${JSON.stringify(res.desktopZs)} outside (${res.zRaised}, ${res.zChrome})`);
    assert.equal(res.l3RaisedOverlaps, true, 'expected position:relative;z-index:1 row directly beneath stuck L3');
    assert.equal(res.l3AboveRaisedChild, true, 'stuck L3 must paint above position:relative;z-index:1 child');
    assert.equal(res.l2AboveRaisedChild, true, 'stuck L2 must paint above position:relative;z-index:1 child');
    assert.equal(res.l1AboveRaisedChild, true, 'stuck L1 must paint above position:relative;z-index:1 child');
    assert.deepEqual(res.desktopStuck, ['true', 'true', 'true']);
    assert.equal(res.desktopOpaque, true);
    assert.equal(res.desktopBorderChanged, true);
    assert.ok(Math.abs(res.scaledL2Top - (20 + res.scaledL1Height)) <= 2, `RO scaled L2=${res.scaledL2Top} vs ${20 + res.scaledL1Height}`);
    assert.equal(res.collapseAnchored, true);
    assert.equal(res.collapseHeaderVisible, true);
    assert.equal(res.collapseExpanded, 'false');
    assert.equal(res.collapseStickyPos, 'static');
    assert.equal(res.chromeAboveSticky, true);
    assert.equal(res.overlayAboveSticky, true);

    // Mobile 375x812: 3-level stack caps at 2 stuck rows, folds L2, shows trail on L3.
    await cdp.setViewport(375, 812, { mobile: true });
    const mob = await cdp.eval<{
      l1Stuck: string; l2Folded: string; l2Pos: string; l3Stuck: string; l3Trail: string; l3Top: number; l1Bottom: number; stuckTotalH: number;
    }>(`(async () => {
      const st = document.getElementById('stage'); st.replaceChildren();
      const sc = document.createElement('div');
      sc.style.cssText = 'position:fixed;inset:0;overflow-y:auto;overflow-x:hidden;background:var(--imp-surface-2);';
      const filler = (n) => { const d = document.createElement('div'); for (let i = 0; i < n; i++) { const r = document.createElement('div'); r.style.height = '64px'; r.textContent = 'Row ' + i; d.appendChild(r); } return d; };
      const s1 = document.createElement('imp-section'); s1.title = 'Outer'; s1.sticky = true; s1.open = true;
      const s2 = document.createElement('imp-section'); s2.title = 'Middle'; s2.sticky = true; s2.open = true;
      const s3 = document.createElement('imp-section'); s3.title = 'Inner'; s3.sticky = true; s3.open = true;
      s3.append(filler(14)); s2.append(filler(3), s3, filler(3)); s1.append(filler(3), s2, filler(3));
      sc.append(s1, filler(8)); st.appendChild(sc);
      const ac = new AbortController();
      window.__M4A.section.attachStickySections(sc, { signal: ac.signal }).measure();
      await window.__frames(2);
      sc.scrollTop = 620;
      await window.__frames(3);
      const h1 = s1.querySelector(':scope > [data-part="header"]');
      const h2 = s2.querySelector(':scope > [data-part="header"]');
      const h3 = s3.querySelector(':scope > [data-part="header"]');
      const r1 = h1.getBoundingClientRect(), r3 = h3.getBoundingClientRect();
      const out = {
        l1Stuck: h1.dataset.impStickyStuck || '',
        l2Folded: h2.dataset.impStickyFolded || '',
        l2Pos: getComputedStyle(h2).position,
        l3Stuck: h3.dataset.impStickyStuck || '',
        l3Trail: h3.dataset.impStickyTrail || '',
        l3Top: r3.top,
        l1Bottom: r1.bottom,
        stuckTotalH: r1.height + r3.height,
      };
      window.__stickyMobCleanup = () => { ac.abort(); st.replaceChildren(); delete window.__stickyMobCleanup; };
      return out;
    })()`);
    try {
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fc = await cdp.eval<{ matched: boolean; bg: string; bw: number; bc: string }>(`(() => {
        const h1 = document.querySelector('#stage imp-section[sticky] > [data-part="header"][data-imp-sticky-stuck="true"]');
        const cs = getComputedStyle(h1);
        return { matched: matchMedia('(forced-colors: active)').matches, bg: cs.backgroundColor, bw: parseFloat(cs.borderBottomWidth || '0'), bc: cs.borderBottomColor };
      })()`);
      assert.equal(fc.matched, true);
      assert.notEqual(fc.bg, 'rgba(0, 0, 0, 0)');
      assert.ok(fc.bw > 0, `forced-colors stuck borderBottomWidth=${fc.bw}`);
      assert.notEqual(fc.bc, 'rgba(0, 0, 0, 0)', 'forced-colors stuck divider must be visible');
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp.eval(`window.__stickyMobCleanup?.()`);
    }
    assert.equal(mob.l1Stuck, 'true');
    assert.equal(mob.l2Folded, 'true');
    assert.equal(mob.l2Pos, 'static');
    assert.equal(mob.l3Stuck, 'true');
    assert.equal(mob.l3Trail, 'Middle');
    assert.ok(Math.abs(mob.l3Top - mob.l1Bottom) <= 1.5, `mobile L3 top=${mob.l3Top} vs L1 bottom=${mob.l1Bottom}`);
    assert.ok((812 - mob.stuckTotalH) / 812 >= 0.65, `mobile content ratio >= 65% (stuckH=${mob.stuckTotalH})`);
    assert.deepEqual(cdp.errors, []);
  });

  it('task-901: seals fractional-DPR (443x862 dpr:2.44) sticky-section subpixel seam, keeps parent divider visible & clears shadow when unstuck/folded/forced-colors', async () => {
    const decodePng = (base64: string): { width: number; height: number; bpp: number; data: Buffer } => {
      const buf = Buffer.from(base64, 'base64');
      let off = 8;
      let width = 0;
      let height = 0;
      let colorType = 0;
      const idats: Buffer[] = [];
      while (off + 8 <= buf.length) {
        const len = buf.readUInt32BE(off);
        const type = buf.subarray(off + 4, off + 8).toString('ascii');
        const chunk = buf.subarray(off + 8, off + 8 + len);
        off += 12 + len;
        if (type === 'IHDR') {
          width = chunk.readUInt32BE(0);
          height = chunk.readUInt32BE(4);
          colorType = chunk[9]!;
        } else if (type === 'IDAT') {
          idats.push(chunk);
        } else if (type === 'IEND') {
          break;
        }
      }
      const bpp = colorType === 6 ? 4 : 3;
      const stride = width * bpp;
      const raw = inflateSync(Buffer.concat(idats));
      const data = Buffer.allocUnsafe(height * stride);
      for (let y = 0; y < height; y++) {
        const filter = raw[y * (stride + 1)]!;
        const src = y * (stride + 1) + 1;
        const dst = y * stride;
        for (let x = 0; x < stride; x++) {
          const v = raw[src + x]!;
          const a = x >= bpp ? data[dst + x - bpp]! : 0;
          const b = y > 0 ? data[dst - stride + x]! : 0;
          const c = x >= bpp && y > 0 ? data[dst - stride + x - bpp]! : 0;
          let pred = 0;
          if (filter === 1) pred = a;
          else if (filter === 2) pred = b;
          else if (filter === 3) pred = (a + b) >> 1;
          else if (filter === 4) {
            const p = a + b - c;
            const pa = Math.abs(p - a);
            const pb = Math.abs(p - b);
            const pc = Math.abs(p - c);
            pred = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
          }
          data[dst + x] = (v + pred) & 0xff;
        }
      }
      return { width, height, bpp, data };
    };

    await cdp.setViewport(443, 862, { mobile: true, coarse: true, dpr: 2.44 });
    try {
      const probe = await cdp.eval<{
        dpr: number;
        headRect: { bottom: number };
        l1Rect: { top: number; bottom: number };
        l2Rect: { top: number; bottom: number };
        l1Shadow: string;
        l2Shadow: string;
        l1BgRgb: [number, number, number];
        headBorderRgb: [number, number, number];
        unstuckHeadShadow: string;
        unstuckSecShadow: string;
        foldedShadow: string;
        zOrder: [number, number, number];
      }>(`(async () => {
        document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
        document.documentElement.setAttribute('data-mode', 'dark');
        document.documentElement.setAttribute('data-scheme', 'dark');
        const st = document.getElementById('stage');
        st.replaceChildren();

        const sc = document.createElement('div');
        sc.id = 'seam-sc';
        sc.style.cssText = 'position:fixed;inset:0;overflow-y:auto;overflow-x:hidden;background:var(--imp-surface-2);';

        // Higher-z sticky chrome header with fractional height (mirrors .imp-wb-settings-head at dpr:2.44).
        const chrome = document.createElement('div');
        chrome.id = 'seam-chrome';
        chrome.style.cssText = 'position:sticky;inset-block-start:0;z-index:calc(var(--imp-z-sticky) + 3);block-size:165.34px;box-sizing:border-box;background:var(--imp-surface-2);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle);padding:12px 16px;color:var(--imp-fg);font-weight:600;';
        chrome.textContent = 'Settings Chrome';
        sc.appendChild(chrome);

        const makeBrightRows = (n, label) => {
          const wrap = document.createElement('div');
          for (let i = 0; i < n; i++) {
            const r = document.createElement('div');
            r.style.cssText = 'box-sizing:border-box;block-size:28px;padding:4px 16px;background:var(--imp-fg);color:var(--imp-bg);font-weight:700;border-block-end:1px solid var(--imp-fg);';
            r.textContent = label + ' BRIGHT ROW ' + i;
            wrap.appendChild(r);
          }
          return wrap;
        };

        // L1: .imp-section-sticky-head with fractional height (mirrors Settings category head).
        const cat = document.createElement('section');
        cat.setAttribute('data-imp-sticky-section', '1');
        const l1Head = document.createElement('div');
        l1Head.id = 'seam-l1';
        l1Head.className = 'imp-section-sticky-head';
        l1Head.setAttribute('data-imp-sticky-head', '1');
        l1Head.style.cssText = 'box-sizing:border-box;block-size:44.34px;padding:12px 16px;color:var(--imp-fg);font-weight:600;display:flex;align-items:center;';
        l1Head.textContent = 'PLUGINS';

        // L2: <imp-section sticky> nested inside L1 (tests both sticky selectors).
        const sec2 = document.createElement('imp-section');
        sec2.id = 'seam-s2';
        sec2.title = 'Offline cache & app shell';
        sec2.sticky = true;
        sec2.open = true;

        // L3: nested inside L2 so on mobile (maxMobileLevels=2) L2 folds when L3 sticks.
        const sec3 = document.createElement('imp-section');
        sec3.id = 'seam-s3';
        sec3.title = 'Deep Group';
        sec3.sticky = true;
        sec3.open = true;
        sec3.append(makeBrightRows(24, 'L3'));

        sec2.append(makeBrightRows(10, 'L2'), sec3, makeBrightRows(8, 'L2-tail'));
        cat.append(l1Head, makeBrightRows(6, 'L1'), sec2, makeBrightRows(8, 'L1-tail'));

        // Unstuck sibling section & .imp-section-sticky-head further down.
        const unstuckCat = document.createElement('section');
        unstuckCat.setAttribute('data-imp-sticky-section', '1');
        const unstuckHead = document.createElement('div');
        unstuckHead.id = 'seam-unstuck-head';
        unstuckHead.className = 'imp-section-sticky-head';
        unstuckHead.setAttribute('data-imp-sticky-head', '1');
        unstuckHead.style.cssText = 'box-sizing:border-box;block-size:44px;padding:12px 16px;color:var(--imp-fg);';
        unstuckHead.textContent = 'UNSTUCK';
        unstuckCat.append(unstuckHead, makeBrightRows(6, 'U'));

        const unstuckSec = document.createElement('imp-section');
        unstuckSec.id = 'seam-unstuck-sec';
        unstuckSec.title = 'Unstuck Section';
        unstuckSec.sticky = true;
        unstuckSec.open = true;
        unstuckSec.append(makeBrightRows(6, 'US'));

        sc.append(cat, unstuckCat, unstuckSec);
        st.appendChild(sc);

        // Mirror settings.ts:3685 0.1px rounding + a worst-case +0.4px fractional rounding step.
        const headH = chrome.getBoundingClientRect().height;
        const basePx = Math.round((headH + 0.4) * 10) / 10;
        sc.style.setProperty('--imp-sticky-base', basePx + 'px');

        const ac = new AbortController();
        const handle = window.__M4A.section.attachStickySections(sc, { signal: ac.signal, maxMobileLevels: 2 });
        await window.__frames(3);
        handle.measure();

        // Scroll deep into L3 first to verify folded L2 clears box-shadow.
        sc.scrollTop = 640;
        await window.__frames(3);
        const l2Head = sec2.querySelector(':scope > [data-part="header"]');
        const foldedShadow = l2Head.dataset.impStickyFolded === 'true' ? getComputedStyle(l2Head).boxShadow : 'NOT_FOLDED';

        // Now scroll so L1 (.imp-section-sticky-head) and L2 (<imp-section sticky>) are both stuck
        // right over bright scrolled rows (L3 not yet stuck).
        sc.scrollTop = 260;
        await window.__frames(3);

        const toRgb = (cssColor) => {
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const ctx = cv.getContext('2d', { willReadFrequently: true });
          ctx.fillStyle = cssColor;
          ctx.fillRect(0, 0, 1, 1);
          const d = ctx.getImageData(0, 0, 1, 1).data;
          return [d[0], d[1], d[2]];
        };
        const cChrome = getComputedStyle(chrome);
        const c1 = getComputedStyle(l1Head);
        const c2 = getComputedStyle(l2Head);
        const unstuckSecHead = unstuckSec.querySelector(':scope > [data-part="header"]');

        window.__seamCleanup = () => {
          ac.abort();
          st.replaceChildren();
          document.documentElement.setAttribute('data-theme', 'default');
          document.documentElement.setAttribute('data-mode', 'light');
          document.documentElement.setAttribute('data-scheme', 'light');
          delete window.__seamCleanup;
        };

        return {
          dpr: window.devicePixelRatio,
          headRect: { bottom: chrome.getBoundingClientRect().bottom },
          l1Rect: { top: l1Head.getBoundingClientRect().top, bottom: l1Head.getBoundingClientRect().bottom },
          l2Rect: { top: l2Head.getBoundingClientRect().top, bottom: l2Head.getBoundingClientRect().bottom },
          l1Shadow: c1.boxShadow,
          l2Shadow: c2.boxShadow,
          l1BgRgb: toRgb(c1.backgroundColor),
          headBorderRgb: toRgb(cChrome.borderBottomColor),
          unstuckHeadShadow: getComputedStyle(unstuckHead).boxShadow,
          unstuckSecShadow: getComputedStyle(unstuckSecHead).boxShadow,
          foldedShadow,
          zOrder: [Number(cChrome.zIndex) || 0, Number(c1.zIndex) || 0, Number(c2.zIndex) || 0],
        };
      })()`);

      assert.ok(Math.abs(probe.dpr - 2.44) < 0.05, `expected dpr~2.44, got ${probe.dpr}`);
      assert.ok(probe.zOrder[0] > probe.zOrder[1] && probe.zOrder[1] > probe.zOrder[2], `z-index ladder broken: ${JSON.stringify(probe.zOrder)}`);
      assert.notEqual(probe.l1Shadow, 'none', 'stuck .imp-section-sticky-head must declare upward seam-seal box-shadow');
      assert.notEqual(probe.l2Shadow, 'none', 'stuck <imp-section sticky> header must declare upward seam-seal box-shadow');
      assert.match(probe.l1Shadow, /0px\s+-[12]px\s+0px/, `expected upward -1px..-2px box-shadow on L1, got ${probe.l1Shadow}`);
      assert.match(probe.l2Shadow, /0px\s+-[12]px\s+0px/, `expected upward -1px..-2px box-shadow on L2, got ${probe.l2Shadow}`);
      assert.equal(probe.unstuckHeadShadow, 'none', 'unstuck .imp-section-sticky-head must have box-shadow: none');
      assert.equal(probe.unstuckSecShadow, 'none', 'unstuck <imp-section sticky> header must have box-shadow: none');
      assert.equal(probe.foldedShadow, 'none', 'folded sticky header must have box-shadow: none');

      // Capture compositor PNG at dpr:2.44 and assert 0 bright scrolled-text bleed pixels across both seams,
      // while parent border-block-end remains visible on top of the lower header's upward shadow.
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      const png = decodePng(shot.data);
      const scale = png.width / 443;
      const bgRgb = probe.l1BgRgb;
      const borderRgb = probe.headBorderRgb;
      const maxSurfaceOrBorder = Math.max(bgRgb[0], bgRgb[1], bgRgb[2], borderRgb[0], borderRgb[1], borderRgb[2]);

      const checkSeam = (label: string, upperBottomCss: number, lowerTopCss: number): void => {
        const y0 = Math.max(0, Math.floor((upperBottomCss - 2.5) * scale));
        const y1 = Math.min(png.height - 1, Math.ceil((lowerTopCss + 2.5) * scale));
        const x0 = Math.floor(24 * scale);
        const x1 = Math.floor(400 * scale);
        let brightBleed = 0;
        let sawBorderRow = false;
        const borderDelta = Math.abs(borderRgb[0] - bgRgb[0]) + Math.abs(borderRgb[1] - bgRgb[1]) + Math.abs(borderRgb[2] - bgRgb[2]);
        for (let y = y0; y <= y1; y++) {
          let rowBorderMatch = 0;
          for (let x = x0; x < x1; x++) {
            const i = (y * png.width + x) * png.bpp;
            const r = png.data[i]!;
            const g = png.data[i + 1]!;
            const b = png.data[i + 2]!;
            const lum = Math.max(r, g, b);
            // Catch even 1-device-px anti-aliased bright text bleed (> surface/border + 12).
            if (lum > maxSurfaceOrBorder + 12) brightBleed++;
            const dBg = Math.abs(r - bgRgb[0]) + Math.abs(g - bgRgb[1]) + Math.abs(b - bgRgb[2]);
            if (borderDelta >= 12 && dBg >= 8 && lum <= maxSurfaceOrBorder + 12) rowBorderMatch++;
          }
          if (rowBorderMatch >= (x1 - x0) * 0.5) sawBorderRow = true;
        }
        assert.equal(brightBleed, 0, `${label}: detected ${brightBleed} bright scrolled-content bleed pixels across dpr:2.44 seam (y=${y0}..${y1})`);
        assert.equal(sawBorderRow, true, `${label}: parent border-block-end divider must remain visible above lower header seam shadow`);
      };

      checkSeam('chrome->L1', probe.headRect.bottom, probe.l1Rect.top);
      checkSeam('L1->L2', probe.l1Rect.bottom, probe.l2Rect.top);

      // forced-colors: active clears box-shadow on both sticky header types while preserving dividers.
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fc = await cdp.eval<{ matched: boolean; l1Shadow: string; l2Shadow: string; l1Bw: number; l2Bw: number }>(`(() => {
        const l1 = document.getElementById('seam-l1');
        const l2 = document.querySelector('#seam-s2 > [data-part="header"]');
        const c1 = getComputedStyle(l1);
        const c2 = getComputedStyle(l2);
        return {
          matched: matchMedia('(forced-colors: active)').matches,
          l1Shadow: c1.boxShadow,
          l2Shadow: c2.boxShadow,
          l1Bw: parseFloat(c1.borderBottomWidth || '0'),
          l2Bw: parseFloat(c2.borderBottomWidth || '0'),
        };
      })()`);
      assert.equal(fc.matched, true);
      assert.equal(fc.l1Shadow, 'none', 'forced-colors stuck .imp-section-sticky-head must clear box-shadow');
      assert.equal(fc.l2Shadow, 'none', 'forced-colors stuck <imp-section sticky> header must clear box-shadow');
      assert.ok(fc.l1Bw > 0 && fc.l2Bw > 0, `forced-colors dividers must stay visible: ${JSON.stringify(fc)}`);
      assert.deepEqual(cdp.errors, []);
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp.eval(`window.__seamCleanup?.()`);
      await cdp.setViewport(1280, 800, { mobile: false, coarse: false, dpr: 1 });
    }
  });
});
