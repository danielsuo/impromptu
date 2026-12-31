/**
 * Real headless Chrome CDP integration, motion, accessibility, performance, and leak-audit suite
 * for all 6 M1a modules: `ui/core/{press,gesture,motion,floating,virtual,format}.ts`.
 *
 * Serves compiled `clients/web/core/dist/*.js` on an ephemeral `127.0.0.1:0` server, instruments
 * `EventTarget.prototype.addEventListener/removeEventListener` and `ResizeObserver` before any
 * module runs, and verifies zero global/resting non-passive scroll blockers, all 5 press
 * modalities, 0..16px OS edge-back guard, boundary-armed gestures, inertia filtering, 4-state
 * `presence()` + frame-1 `inert` + 0ms/hidden/detached safety + boot suppression + <= 2px 50%
 * mid-flight reversal + `prefers-reduced-motion` + `spring().retarget()` + compositor-only
 * `glide()`, Top-Layer `popover="manual"` `floating.ts` (flip/shift/arrow/safeWorkRect/origin/RTL),
 * 100k-row variable-height `virtual.ts` (<= 16.6 ms p95 + 0px anchor shift + pinned focus/edit),
 * `format.ts` browser parity, and zero leaked listeners or observers on `AbortController.abort()`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { type Server, createServer } from 'node:http';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const DIST_DIR = resolve(TEST_DIR, '..', 'core', 'dist');
const ALLOWED_MODULES = new Set([
  'press.js',
  'gesture.js',
  'motion.js',
  'floating.js',
  'virtual.js',
  'format.js',
]);

function findChromeBinary(): string | null {
  const candidates = [
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ];
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const TEST_PAGE_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M1a Core Verification</title>
<script>
(() => {
  // Instrument listener + ResizeObserver lifecycle BEFORE any module imports.
  const origAdd = EventTarget.prototype.addEventListener;
  const origRemove = EventTarget.prototype.removeEventListener;
  const live = new Map();
  let nextId = 1;
  const globalNonPassiveViolations = [];
  const SCROLL_BLOCKING = new Set(['touchstart', 'touchmove', 'wheel', 'mousewheel']);

  function isPassiveOption(type, opts) {
    if (opts && typeof opts === 'object' && typeof opts.passive === 'boolean') {
      return opts.passive;
    }
    return false;
  }

  function captureFlag(opts) {
    return typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
  }

  EventTarget.prototype.addEventListener = function(type, listener, options) {
    if (!listener) return origAdd.call(this, type, listener, options);
    const cap = captureFlag(options);
    const passive = isPassiveOption(type, options);
    const isGlobal = this === window || this === document || this === document.documentElement || this === document.body;
    if (isGlobal && SCROLL_BLOCKING.has(type) && !passive) {
      globalNonPassiveViolations.push({ type, target: this === window ? 'window' : 'document' });
    }
    const signal = options && typeof options === 'object' ? options.signal : undefined;
    if (signal && signal.aborted) {
      return origAdd.call(this, type, listener, options);
    }
    const id = nextId++;
    const entry = { target: this, type, listener, capture: cap, passive, once: Boolean(options && options.once) };
    // Deduplicate identical (target, type, listener, capture) per DOM spec.
    for (const existing of live.values()) {
      if (existing.target === this && existing.type === type && existing.listener === listener && existing.capture === cap) {
        return origAdd.call(this, type, listener, options);
      }
    }
    live.set(id, entry);
    if (signal) {
      origAdd.call(signal, 'abort', () => { live.delete(id); }, { once: true });
    }
    if (entry.once && typeof listener === 'function') {
      const wrapped = function(...args) {
        live.delete(id);
        return listener.apply(this, args);
      };
      entry.wrapped = wrapped;
      return origAdd.call(this, type, wrapped, options);
    }
    return origAdd.call(this, type, listener, options);
  };

  EventTarget.prototype.removeEventListener = function(type, listener, options) {
    const cap = captureFlag(options);
    for (const [id, entry] of live.entries()) {
      if (entry.target === this && entry.type === type && entry.listener === listener && entry.capture === cap) {
        live.delete(id);
        return origRemove.call(this, type, entry.wrapped || listener, options);
      }
    }
    return origRemove.call(this, type, listener, options);
  };

  const OrigRO = window.ResizeObserver;
  const activeObservers = new Set();
  window.ResizeObserver = class TrackedResizeObserver extends OrigRO {
    constructor(cb) {
      super(cb);
      this.__observed = 0;
    }
    observe(target, opts) {
      this.__observed += 1;
      activeObservers.add(this);
      return super.observe(target, opts);
    }
    disconnect() {
      this.__observed = 0;
      activeObservers.delete(this);
      return super.disconnect();
    }
  };

  window.__AUDIT = {
    liveCount() {
      let n = 0;
      for (const e of live.values()) {
        if (!(e.target instanceof AbortSignal)) n += 1;
      }
      return n;
    },
    nonPassiveScrollCount() {
      let n = 0;
      for (const e of live.values()) {
        if (SCROLL_BLOCKING.has(e.type) && !e.passive) n += 1;
      }
      return n;
    },
    globalNonPassiveViolations() {
      return globalNonPassiveViolations.slice();
    },
    activeObserverCount() {
      return activeObservers.size;
    },
  };
})();
</script>
<style>
  * { box-sizing: border-box; }
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; font-family: system-ui, sans-serif; }
  #stage { position: relative; width: 100%; height: 100%; }
  .anim-box {
    width: 140px;
    height: 48px;
    opacity: 1;
    transform: translateY(0px);
    transition: opacity 200ms linear, transform 200ms linear;
  }
  .anim-box[data-state="closed"],
  .anim-box[data-state="exiting"] {
    opacity: 0;
    transform: translateY(40px);
  }
  .anim-enter {
    width: 120px;
    height: 40px;
    opacity: 0;
    transform: translateY(20px);
    transition: opacity 120ms linear, transform 120ms linear;
  }
  .anim-enter[data-state="entering"],
  .anim-enter[data-state="open"] {
    opacity: 1;
    transform: translateY(0px);
  }
  .instant-box {
    width: 100px;
    height: 32px;
    transition-duration: 0s;
  }
  @keyframes spin-forever {
    from { transform: rotate(0deg); }
    to { transform: rotate(360deg); }
  }
  .infinite-box {
    width: 60px;
    height: 60px;
    animation: spin-forever 1s linear infinite;
  }
  .stalled-box {
    width: 80px;
    height: 32px;
    opacity: 1;
    transition: opacity 5000ms linear;
  }
  .stalled-box[data-state="exiting"] {
    opacity: 0;
  }
</style>
</head>
<body>
<div id="stage"></div>
<script type="module">
  import * as press from '/dist/press.js';
  import * as gesture from '/dist/gesture.js';
  import * as motion from '/dist/motion.js';
  import * as floating from '/dist/floating.js';
  import * as virtual from '/dist/virtual.js';
  import * as format from '/dist/format.js';
  window.__M1A = { press, gesture, motion, floating, virtual, format };
  window.__READY = true;
</script>
</body>
</html>`;

class CdpClient {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<
    number,
    { resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void }
  >();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: Record<string, unknown>;
        error?: { message: string };
      };
      if (msg.id !== undefined) {
        const slot = this.pending.get(msg.id);
        if (!slot) return;
        this.pending.delete(msg.id);
        if (msg.error) slot.reject(new Error(msg.error.message));
        else slot.resolve(msg.result ?? {});
      }
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((resolve, reject) => {
      ws.addEventListener('open', () => resolve(), { once: true });
      ws.addEventListener('error', () => reject(new Error(`CDP connect failed: ${url}`)), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    const details = res['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (details) {
      throw new Error(details.exception?.description ?? details.text ?? 'CDP evaluation failed');
    }
    const result = res['result'] as { value?: T } | undefined;
    return result?.value as T;
  }

  close(): void {
    for (const slot of this.pending.values()) {
      slot.reject(new Error('CDP closed'));
    }
    this.pending.clear();
    this.ws.close();
  }
}

async function launchChrome(chromeBin: string, userDataDir: string): Promise<{ proc: ChildProcess; wsUrl: string }> {
  const proc = spawn(
    chromeBin,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--disable-background-timer-throttling',
      '--disable-renderer-backgrounding',
      '--window-size=1024,768',
      '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`,
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );

  const browserWs = await new Promise<string>((resolve, reject) => {
    let stderr = '';
    const timeout = setTimeout(() => reject(new Error(`Chrome startup timed out: ${stderr}`)), 15_000);
    proc.stderr?.on('data', (chunk: Buffer) => {
      stderr += chunk.toString('utf8');
      const match = /DevTools listening on (ws:\/\/127\.0\.0\.1:(\d+)\/[^\s]+)/.exec(stderr);
      if (match) {
        clearTimeout(timeout);
        resolve(match[1]!);
      }
    });
    proc.once('exit', (code) => {
      clearTimeout(timeout);
      reject(new Error(`Chrome exited early (${code}): ${stderr}`));
    });
  });

  const portMatch = /:(\d+)\//.exec(browserWs);
  const port = portMatch![1]!;
  const targetsRes = await fetch(`http://127.0.0.1:${port}/json/list`);
  const targets = (await targetsRes.json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
  const page = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
  if (!page?.webSocketDebuggerUrl) {
    throw new Error('No page target exposed by headless Chrome');
  }
  return { proc, wsUrl: page.webSocketDebuggerUrl };
}

describe('M1a headless Chrome CDP suite', () => {
  const chromeBin = findChromeBinary();
  let server: Server | null = null;
  let chromeProc: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let profileDir: string | null = null;

  before(async () => {
    if (!chromeBin) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') {
        assert.fail('IMP_REQUIRE_CDP=1 but Chrome binary was not found');
      }
      return;
    }

    server = createServer((req, res) => {
      const url = (req.url ?? '/').split('?')[0]!;
      if (url === '/') {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(TEST_PAGE_HTML);
        return;
      }
      if (url.startsWith('/dist/')) {
        const name = url.slice('/dist/'.length);
        if (ALLOWED_MODULES.has(name)) {
          const body = readFileSync(join(DIST_DIR, name));
          res.writeHead(200, { 'Content-Type': 'application/javascript; charset=utf-8' });
          res.end(body);
          return;
        }
      }
      res.writeHead(404).end('not found');
    });

    await new Promise<void>((resolve) => server!.listen(0, '127.0.0.1', resolve));
    const port = (server.address() as AddressInfo).port;

    const tmpBase = process.env['TEST_TMPDIR'] || process.env['SWARM_TMP_ROOT'] || tmpdir();
    profileDir = mkdtempSync(join(tmpBase, 'imp-m1a-cdp-'));
    const launched = await launchChrome(chromeBin, profileDir);
    chromeProc = launched.proc;
    cdp = await CdpClient.connect(launched.wsUrl);

    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1024,
      height: 768,
      deviceScaleFactor: 2,
      mobile: false,
    });
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/` });

    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      const ready = await cdp.eval<boolean>('Boolean(window.__READY)');
      if (ready) break;
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.equal(await cdp.eval<boolean>('Boolean(window.__READY)'), true);
  });

  after(async () => {
    cdp?.close();
    if (chromeProc && chromeProc.exitCode === null && chromeProc.signalCode === null) {
      const p = chromeProc;
      const exited = new Promise<void>((r) => p.once('exit', () => r()));
      try { p.kill('SIGTERM'); } catch { /* already exited */ }
      const killTimer = setTimeout(() => { try { p.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
      killTimer.unref();
      let giveUp: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([exited, new Promise<void>((r) => { giveUp = setTimeout(r, 5_000); giveUp.unref(); })]);
      clearTimeout(killTimer);
      clearTimeout(giveUp);
    }
    if (server) {
      await new Promise<void>((resolve) => server!.close(() => resolve()));
    }
    if (profileDir) {
      // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
      await rm(profileDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    }
  });

  it('press.ts: all 5 modalities, trusted Enter/Space parity without double-fire, slop/outside/cancel abort, long-press, and 0 leaked listeners', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');

    // Part 1: Setup button & non-button role="button" and test trusted CDP keyboard Enter, Space, and Space+Escape.
    await cdp.eval<void>(`(() => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__pressBaseline = window.__AUDIT.liveCount();
      window.__pressAc = new AbortController();
      window.__pressLog = [];
      window.__pressChanges = [];

      const btn = document.createElement('button');
      btn.id = 'p-btn';
      btn.textContent = 'Run';
      btn.style.cssText = 'position:absolute;left:40px;top:40px;width:100px;height:36px;';
      stage.appendChild(btn);

      const custom = document.createElement('div');
      custom.id = 'p-div';
      custom.tabIndex = 0;
      custom.setAttribute('role', 'button');
      custom.textContent = 'Custom';
      custom.style.cssText = 'position:absolute;left:180px;top:40px;width:100px;height:36px;';
      stage.appendChild(custom);

      window.__M1A.press.attachPress(btn, {
        signal: window.__pressAc.signal,
        onPress: (ev) => window.__pressLog.push({ id: 'btn', modality: ev.modality, shift: ev.shiftKey }),
        onLongPress: (ev) => window.__pressLog.push({ id: 'btn-long', modality: ev.modality }),
        onPressChange: (p) => window.__pressChanges.push(p),
      });
      window.__M1A.press.attachPress(custom, {
        signal: window.__pressAc.signal,
        onPress: (ev) => window.__pressLog.push({ id: 'div', modality: ev.modality, shift: ev.shiftKey }),
      });
      btn.focus();
    })()`);

    // Trusted Enter on native <button> -> fires once with modality 'keyboard' (never double-fires).
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown',
      key: 'Enter',
      code: 'Enter',
      text: '\r',
      unmodifiedText: '\r',
      windowsVirtualKeyCode: 13,
    });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });

    // Trusted Space on native <button> -> data-pressed while held, commits once on keyUp.
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    assert.equal(await cdp.eval<boolean>(`document.getElementById('p-btn').hasAttribute('data-pressed')`), true);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    assert.equal(await cdp.eval<boolean>(`document.getElementById('p-btn').hasAttribute('data-pressed')`), false);

    // Trusted Space + Escape on native <button> -> canceled, 0 fire.
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });

    // Focus non-button role="button" and send trusted Enter, Space, and Space+Escape.
    await cdp.eval<void>(`document.getElementById('p-div').focus()`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    assert.equal(await cdp.eval<boolean>(`document.getElementById('p-div').hasAttribute('data-pressed')`), true);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });

    // Trusted CDP mouse click on <button> -> fires once with modality 'mouse'.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 70, y: 55, button: 'left', clickCount: 1 });
    assert.equal(await cdp.eval<boolean>(`document.getElementById('p-btn').hasAttribute('data-pressed')`), true);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 70, y: 55, button: 'left', clickCount: 1 });

    // Remaining modalities (touch w/ 45ms highlight delay, pen, virtual AT click), drag-outside, slop, pointercancel, long-press, abort teardown.
    const report = await cdp.eval<{
      log: Array<{ id: string; modality: string; shift?: boolean }>;
      touchImmediatePressed: boolean;
      touchDelayedPressed: boolean;
      contextMenuAllowed: boolean;
      abortedMidPressCleared: boolean;
      leakedListeners: number;
      globalViolations: number;
    }>(`(async () => {
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const btn = document.getElementById('p-btn');

      // Touch modality + 45ms highlight delay verification.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 11, pointerType: 'touch', clientX: 70, clientY: 55, button: 0 }));
      const touchImmediatePressed = btn.hasAttribute('data-pressed');
      await sleep(60);
      const touchDelayedPressed = btn.hasAttribute('data-pressed');
      btn.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 11, pointerType: 'touch', clientX: 72, clientY: 56, button: 0 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 72, clientY: 56 }));

      // Pen modality with Shift modifier.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 12, pointerType: 'pen', clientX: 70, clientY: 55, button: 0, shiftKey: true }));
      btn.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 12, pointerType: 'pen', clientX: 70, clientY: 55, button: 0, shiftKey: true }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, shiftKey: true }));

      // Virtual AT click (VoiceOver/TalkBack/NVDA detail === 0 with no key/pointer press).
      btn.click();

      // Drag past slop / outside element cancels press; releasing outside must NOT swallow an immediate AT click.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 13, pointerType: 'mouse', clientX: 70, clientY: 55, button: 0 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 13, pointerType: 'mouse', clientX: 220, clientY: 55 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 13, pointerType: 'mouse', clientX: 220, clientY: 55 }));
      btn.click(); // immediate virtual AT click must NOT be swallowed

      // pointerdown -> pointerup inside el past slop with zero intervening pointermove -> must NOT fire (R1 P1-1).
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 18, pointerType: 'mouse', clientX: 48, clientY: 55, button: 0 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 18, pointerType: 'mouse', clientX: 130, clientY: 55, button: 0 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 130, clientY: 55 }));

      // Drag past slop, hold > 400ms, then release inside el -> trailing click is STILL suppressed (R1 P1-2).
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 19, pointerType: 'mouse', clientX: 70, clientY: 55, button: 0 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 19, pointerType: 'mouse', clientX: 90, clientY: 55 }));
      await sleep(450);
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 19, pointerType: 'mouse', clientX: 75, clientY: 55 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 75, clientY: 55 }));

      // Unrelated sibling scroll does NOT cancel active press, while ancestor scroll DOES cancel (R1 P1-3).
      const siblingPane = document.createElement('div');
      stage.appendChild(siblingPane);
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 20, pointerType: 'mouse', clientX: 70, clientY: 55, button: 0 }));
      siblingPane.dispatchEvent(new Event('scroll'));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 20, pointerType: 'mouse', clientX: 70, clientY: 55 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 70, clientY: 55 }));

      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 21, pointerType: 'mouse', clientX: 70, clientY: 55, button: 0 }));
      stage.dispatchEvent(new Event('scroll'));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 21, pointerType: 'mouse', clientX: 70, clientY: 55 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 70, clientY: 55 }));

      // Nested interactive <button> inside pressable [role="button"] does NOT bubble-fire parent onPress (R1 P2-2).
      const custom = document.getElementById('p-div');
      const nestedBtn = document.createElement('button');
      custom.appendChild(nestedBtn);
      nestedBtn.click();
      nestedBtn.remove();

      // pointercancel cancels press and suppresses stray click.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 14, pointerType: 'touch', clientX: 70, clientY: 55, button: 0 }));
      window.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true, isPrimary: true, pointerId: 14, pointerType: 'touch' }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));

      // Secondary button ignored.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 15, pointerType: 'mouse', clientX: 70, clientY: 55, button: 2 }));

      // Disabled suppression.
      btn.setAttribute('aria-disabled', 'true');
      btn.click();
      btn.removeAttribute('aria-disabled');

      // Coarse long-press fires at 500ms, never blocks contextmenu, and suppresses release click.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 16, pointerType: 'touch', clientX: 70, clientY: 55, button: 0 }));
      const ctxEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
      btn.dispatchEvent(ctxEv);
      const contextMenuAllowed = !ctxEv.defaultPrevented;
      await sleep(525);
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 16, pointerType: 'touch', clientX: 70, clientY: 55 }));
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));

      // Abort mid-press clears [data-pressed] and leaves 0 listeners.
      btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 17, pointerType: 'mouse', clientX: 70, clientY: 55, button: 0 }));
      window.__pressAc.abort();
      const abortedMidPressCleared = !btn.hasAttribute('data-pressed');
      btn.click(); // must not fire after abort

      return {
        log: window.__pressLog,
        touchImmediatePressed,
        touchDelayedPressed,
        contextMenuAllowed,
        abortedMidPressCleared,
        leakedListeners: window.__AUDIT.liveCount() - window.__pressBaseline,
        globalViolations: window.__AUDIT.globalNonPassiveViolations().length,
      };
    })()`);

    assert.deepEqual(
      report.log.map((e) => `${e.id}:${e.modality}`),
      [
        'btn:keyboard', // Enter
        'btn:keyboard', // Space
        'div:keyboard', // Enter on div[role=button]
        'div:keyboard', // Space on div[role=button]
        'btn:mouse',
        'btn:touch',
        'btn:pen',
        'btn:virtual',
        'btn:virtual', // immediate AT click after outside release
        'btn:mouse', // survived unrelated sibling scroll
        'btn-long:touch',
      ],
    );
    assert.equal(report.log.find((e) => e.modality === 'pen')?.shift, true);
    assert.equal(report.touchImmediatePressed, false);
    assert.equal(report.touchDelayedPressed, true);
    assert.equal(report.contextMenuAllowed, true);
    assert.equal(report.abortedMidPressCleared, true);
    assert.equal(report.leakedListeners, 0);
    assert.equal(report.globalViolations, 0);
  });

  it('gesture.ts: 0 global/resting non-passive listeners, 0..16px OS edge guard, boundary-armed overscroll/PTR, sheet no-handoff, swipe+velocity, pinch preempt, inertia filter, long-press, and 0 leaks', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');

    const res = await cdp.eval<{
      restingNonPassive: number;
      armedNonPassiveAtTop: number;
      midScrollNonPassive: number;
      postEndNonPassive: number;
      ptrCountAfterTouch: number;
      ptrCountInsideDialog: number;
      ptrCountAfterInertia: number;
      ptrCountAfterDirectWheel: number;
      edgeBlockedCount: number;
      edgeBackLtrFrames: number;
      edgeBackRtlInlineDx: number;
      swipeVelocityPositive: boolean;
      verticalScrollDidNotSwipe: boolean;
      sheetMidScrollIgnored: boolean;
      sheetAtTopCollapsed: boolean;
      sheetUpwardNoHandoff: boolean;
      pinchPreemptedDrag: boolean;
      pinchZoomed: boolean;
      longPressFired: number;
      longPressCanceledOnSlop: number;
      touchActionScroller: string;
      overscrollScroller: string;
      leakedListeners: number;
      globalViolations: number;
    }>(`(async () => {
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const baseListeners = window.__AUDIT.liveCount();
      const ac = new AbortController();
      const G = window.__M1A.gesture;

      const makeTouch = (target, id, x, y) => new Touch({ identifier: id, target, clientX: x, clientY: y });
      const fireTouch = (target, type, touches) => {
        const ev = new TouchEvent(type, {
          bubbles: true,
          cancelable: true,
          touches,
          targetTouches: touches,
          changedTouches: touches,
        });
        target.dispatchEvent(ev);
        return ev;
      };

      // 1. Overscroll + boundary-armed PTR + trackpad inertia filter.
      const scroller = document.createElement('div');
      scroller.style.cssText = 'width:320px;height:200px;overflow-y:auto;';
      const content = document.createElement('div');
      content.style.height = '800px';
      scroller.appendChild(content);
      stage.appendChild(scroller);

      let ptrCount = 0;
      G.attachOverscroll(scroller, {
        signal: ac.signal,
        pullToRefresh: { threshold: 50, onRefresh: async () => { ptrCount += 1; } },
      });

      const cs = getComputedStyle(scroller);
      const touchActionScroller = cs.touchAction;
      const overscrollScroller = cs.overscrollBehaviorY;
      const restingNonPassive = window.__AUDIT.nonPassiveScrollCount();

      // At scrollTop === 0: arms scoped non-passive touchmove and triggers PTR past threshold.
      fireTouch(scroller, 'touchstart', [makeTouch(scroller, 1, 120, 60)]);
      const armedNonPassiveAtTop = window.__AUDIT.nonPassiveScrollCount();
      fireTouch(scroller, 'touchmove', [makeTouch(scroller, 1, 120, 80)]);
      fireTouch(scroller, 'touchmove', [makeTouch(scroller, 1, 120, 140)]);
      fireTouch(scroller, 'touchend', []);
      await sleep(10);
      const postEndNonPassive = window.__AUDIT.nonPassiveScrollCount();
      const ptrCountAfterTouch = ptrCount;

      // Mid-scroll (scrollTop = 100): zero non-passive touchmove armed.
      scroller.scrollTop = 100;
      fireTouch(scroller, 'touchstart', [makeTouch(scroller, 2, 120, 100)]);
      const midScrollNonPassive = window.__AUDIT.nonPassiveScrollCount();
      fireTouch(scroller, 'touchend', []);
      scroller.scrollTop = 0;

      // Root PTR disabled inside dialog/sheet/drawer.
      const dlg = document.createElement('dialog');
      const innerScroll = document.createElement('div');
      innerScroll.style.cssText = 'width:200px;height:150px;overflow-y:auto;';
      dlg.appendChild(innerScroll);
      stage.appendChild(dlg);
      let dlgPtr = 0;
      G.attachOverscroll(innerScroll, {
        signal: ac.signal,
        pullToRefresh: { threshold: 30, onRefresh: async () => { dlgPtr += 1; } },
      });
      fireTouch(innerScroll, 'touchstart', [makeTouch(innerScroll, 3, 80, 40)]);
      fireTouch(innerScroll, 'touchmove', [makeTouch(innerScroll, 3, 80, 130)]);
      fireTouch(innerScroll, 'touchend', []);
      await sleep(5);

      // Trackpad inertia tail crossing scrollTop === 0 must NOT trigger PTR.
      ptrCount = 0;
      scroller.scrollTop = 40;
      const dispatchWheelAt = (dy, delay) => new Promise((resolve) => {
        setTimeout(() => {
          scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: dy, bubbles: true }));
          resolve();
        }, delay);
      });
      await dispatchWheelAt(-80, 0);
      await dispatchWheelAt(-58, 12);
      scroller.scrollTop = 0; // hits boundary during decaying tail
      await dispatchWheelAt(-40, 12);
      await dispatchWheelAt(-28, 12);
      await dispatchWheelAt(-18, 12);
      await dispatchWheelAt(-10, 12);
      await sleep(10);
      const ptrCountAfterInertia = ptrCount;

      // After > 140ms pause, a single discrete -100px wheel notch does NOT trigger PTR (R1 P2-1),
      // while a sustained 2-step direct trackpad pull past threshold DOES trigger PTR.
      await sleep(160);
      scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -100, bubbles: true }));
      if (ptrCount !== 0) throw new Error('single wheel notch must not fire PTR');
      await sleep(160);
      scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -35, bubbles: true }));
      await sleep(12);
      scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -45, bubbles: true }));
      await sleep(10);
      const ptrCountAfterDirectWheel = ptrCount;

      // 2. 0..16px OS edge-back pass-through + 16..32px edge-back in LTR & RTL.
      const nav = document.createElement('div');
      nav.style.cssText = 'width:400px;height:200px;';
      stage.appendChild(nav);
      const edgeFrames = [];
      G.attachDrag(nav, {
        signal: ac.signal,
        role: 'edge-back',
        axis: 'x',
        onFrame: (f) => edgeFrames.push(f),
      });
      // Touch at x = 8px (inside 0..16px OS guard) -> completely ignored.
      nav.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 20, pointerType: 'touch', clientX: 8, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 20, pointerType: 'touch', clientX: 90, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 20, pointerType: 'touch', clientX: 90, clientY: 100 }));
      // Touch at x = 1020px (within 16px of right edge of 1024px viewport) -> ignored.
      nav.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: 1020, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: 900, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: 900, clientY: 100 }));
      const edgeBlockedCount = edgeFrames.length;

      // Touch at x = 22px (inside 16..32px LTR edge-back band) -> fires!
      nav.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 22, pointerType: 'touch', clientX: 22, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 22, pointerType: 'touch', clientX: 40, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 22, pointerType: 'touch', clientX: 120, clientY: 102 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 22, pointerType: 'touch', clientX: 120, clientY: 102 }));
      const edgeBackLtrFrames = edgeFrames.length;

      // RTL edge-back from right inline-start (1024 - 22 = 1002px) pulling left -> inlineDx > 0.
      nav.dir = 'rtl';
      edgeFrames.length = 0;
      nav.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 23, pointerType: 'touch', clientX: 1002, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 23, pointerType: 'touch', clientX: 980, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 23, pointerType: 'touch', clientX: 900, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 23, pointerType: 'touch', clientX: 900, clientY: 100 }));
      const edgeBackRtlInlineDx = edgeFrames.at(-1)?.inlineDx ?? 0;

      // 3. swipe-row horizontal lock + velocity tracking vs vertical scroll release.
      const row = document.createElement('div');
      row.style.cssText = 'width:320px;height:48px;';
      stage.appendChild(row);
      const swipeFrames = [];
      G.attachDrag(row, { signal: ac.signal, role: 'swipe-row', axis: 'x', onFrame: (f) => swipeFrames.push(f) });
      // Vertical movement -> releases to scroll without locking.
      row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 30, pointerType: 'touch', clientX: 100, clientY: 20 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 30, pointerType: 'touch', clientX: 104, clientY: 50 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 30, pointerType: 'touch', clientX: 104, clientY: 50 }));
      const verticalScrollDidNotSwipe = swipeFrames.length === 0;
      // Horizontal flick -> locks and reports positive vx.
      row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 31, pointerType: 'touch', clientX: 80, clientY: 20 }));
      await sleep(10);
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 31, pointerType: 'touch', clientX: 100, clientY: 21 }));
      await sleep(16);
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 31, pointerType: 'touch', clientX: 180, clientY: 22 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 31, pointerType: 'touch', clientX: 180, clientY: 22 }));
      const swipeVelocityPositive = (swipeFrames.at(-1)?.vx ?? 0) > 0.5;

      // 4. Sheet attached while display:none preserves touch-action: pan-y (R1 P1-4), and no mid-gesture handoff.
      const sheet = document.createElement('div');
      sheet.style.cssText = 'display:none;width:320px;height:180px;overflow-y:auto;';
      const sheetBody = document.createElement('div');
      sheetBody.style.height = '600px';
      sheet.appendChild(sheetBody);
      stage.appendChild(sheet);
      const sheetFrames = [];
      G.attachDrag(sheet, { signal: ac.signal, role: 'sheet', axis: 'y', onFrame: (f) => sheetFrames.push(f) });
      sheet.style.display = 'block';
      if (getComputedStyle(sheet).touchAction !== 'pan-y') {
        throw new Error('hidden-at-attach sheet broke touch-action: ' + getComputedStyle(sheet).touchAction);
      }

      sheet.scrollTop = 50;
      sheet.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 40, pointerType: 'touch', clientX: 120, clientY: 60 }));
      sheet.scrollTop = 0;
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 40, pointerType: 'touch', clientX: 120, clientY: 160 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 40, pointerType: 'touch', clientX: 120, clientY: 160 }));
      const sheetMidScrollIgnored = sheetFrames.length === 0;

      // Starting at scrollTop === 0 pulling upward (into content) then reversing down mid-gesture -> no handoff.
      sheet.scrollTop = 0;
      sheet.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: 120, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: 120, clientY: 70 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: 120, clientY: 180 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: 120, clientY: 180 }));
      const sheetUpwardNoHandoff = sheetFrames.length === 0;

      // Starting at scrollTop === 0 pulling straight down -> collapses sheet cleanly.
      sheet.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 42, pointerType: 'touch', clientX: 120, clientY: 60 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 42, pointerType: 'touch', clientX: 120, clientY: 80 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 42, pointerType: 'touch', clientX: 120, clientY: 150 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 42, pointerType: 'touch', clientX: 120, clientY: 150 }));
      const sheetAtTopCollapsed = sheetFrames.length >= 3 && (sheetFrames.at(-1)?.dy ?? 0) > 50;

      // 5. Two-finger pinch-pan preempts uncommitted single-finger drag.
      const canvas = document.createElement('div');
      canvas.style.cssText = 'width:300px;height:300px;';
      stage.appendChild(canvas);
      const dragOnCanvas = [];
      const pinchLog = [];
      G.attachDrag(canvas, { signal: ac.signal, role: 'sortable', axis: 'both', onFrame: (f) => dragOnCanvas.push(f) });
      G.attachPinchPan(canvas, { signal: ac.signal, minScale: 0.5, maxScale: 4, onTransform: (t) => pinchLog.push(t) });
      canvas.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 50, pointerType: 'touch', clientX: 100, clientY: 100 }));
      canvas.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: false, pointerId: 51, pointerType: 'touch', clientX: 200, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 50, pointerType: 'touch', clientX: 50, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: false, pointerId: 51, pointerType: 'touch', clientX: 250, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: false, pointerId: 51, pointerType: 'touch', clientX: 250, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 50, pointerType: 'touch', clientX: 50, clientY: 100 }));
      const pinchPreemptedDrag = dragOnCanvas.length === 0;
      const pinchZoomed = Math.abs((pinchLog.at(-1)?.scale ?? 1) - 2) < 0.05 && pinchLog.at(-1)?.active === false;

      // 6. Long-press with move-slop cancel.
      const lpEl = document.createElement('div');
      lpEl.style.cssText = 'width:100px;height:40px;';
      stage.appendChild(lpEl);
      let longPressFired = 0;
      let longPressCanceledOnSlop = 0;
      G.attachLongPress(lpEl, {
        signal: ac.signal,
        delayMs: 60,
        onLongPress: () => { longPressFired += 1; },
        onCancel: () => { longPressCanceledOnSlop += 1; },
      });
      // Slop exit cancels.
      lpEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 60, pointerType: 'touch', clientX: 50, clientY: 20 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 60, pointerType: 'touch', clientX: 80, clientY: 20 }));
      await sleep(80);
      // Stationary hold survives unrelated sibling scroll and fires; ancestor scroll cancels (R1 P1-3).
      const sibling = document.createElement('div');
      stage.appendChild(sibling);
      lpEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 61, pointerType: 'touch', clientX: 50, clientY: 20 }));
      sibling.dispatchEvent(new Event('scroll'));
      await sleep(80);
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 61, pointerType: 'touch', clientX: 50, clientY: 20 }));
      lpEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 62, pointerType: 'touch', clientX: 50, clientY: 20 }));
      stage.dispatchEvent(new Event('scroll'));
      await sleep(80);
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 62, pointerType: 'touch', clientX: 50, clientY: 20 }));

      // Full teardown.
      ac.abort();

      return {
        restingNonPassive,
        armedNonPassiveAtTop,
        midScrollNonPassive,
        postEndNonPassive,
        ptrCountAfterTouch,
        ptrCountInsideDialog: dlgPtr,
        ptrCountAfterInertia,
        ptrCountAfterDirectWheel,
        edgeBlockedCount,
        edgeBackLtrFrames,
        edgeBackRtlInlineDx,
        swipeVelocityPositive,
        verticalScrollDidNotSwipe,
        sheetMidScrollIgnored,
        sheetAtTopCollapsed,
        sheetUpwardNoHandoff,
        pinchPreemptedDrag,
        pinchZoomed,
        longPressFired,
        longPressCanceledOnSlop,
        touchActionScroller,
        overscrollScroller,
        leakedListeners: window.__AUDIT.liveCount() - baseListeners,
        globalViolations: window.__AUDIT.globalNonPassiveViolations().length,
      };
    })()`);

    assert.equal(res.globalViolations, 0);
    assert.equal(res.restingNonPassive, 0);
    assert.equal(res.armedNonPassiveAtTop, 1);
    assert.equal(res.midScrollNonPassive, 0);
    assert.equal(res.postEndNonPassive, 0);
    assert.equal(res.touchActionScroller, 'pan-y');
    assert.equal(res.overscrollScroller, 'contain');
    assert.equal(res.ptrCountAfterTouch, 1);
    assert.equal(res.ptrCountInsideDialog, 0);
    assert.equal(res.ptrCountAfterInertia, 0);
    assert.equal(res.ptrCountAfterDirectWheel, 1);
    assert.equal(res.edgeBlockedCount, 0);
    assert.ok(res.edgeBackLtrFrames >= 3);
    assert.equal(res.edgeBackRtlInlineDx, 80);
    assert.equal(res.verticalScrollDidNotSwipe, true);
    assert.equal(res.swipeVelocityPositive, true);
    assert.equal(res.sheetMidScrollIgnored, true);
    assert.equal(res.sheetUpwardNoHandoff, true);
    assert.equal(res.sheetAtTopCollapsed, true);
    assert.equal(res.pinchPreemptedDrag, true);
    assert.equal(res.pinchZoomed, true);
    assert.equal(res.longPressFired, 1);
    assert.equal(res.longPressCanceledOnSlop, 2); // slop cancel + ancestor scroll cancel
    assert.equal(res.leakedListeners, 0);
  });

  it('motion.ts: presence() 4 states, frame-1 inert, 0ms/hidden/detached/infinite/stalled safety, boot suppression, <=2px 50% reversal, reduced-motion, spring.retarget, and compositor-only glide()', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');

    const res = await cdp.eval<{
      bootSuppressedState: string;
      hydratedSuppressedState: string;
      seenStates: string[];
      frame1Inert: boolean;
      frame1PointerEvents: string;
      frame1FocusCleared: boolean;
      removedOnClose: boolean;
      exitedCalls: number;
      keepAliveHiddenAndInert: boolean;
      zeroMsState: string;
      displayNoneState: string;
      detachedState: string;
      infiniteAnimState: string;
      stalledClosedByCeiling: boolean;
      structuralSignalWorked: boolean;
      structuralSignalCleanAfterAbort: boolean;
      reversalMidOffset: number;
      reversalSyncDeltaPx: number;
      reversalNextFrameDeltaPx: number;
      reversalClearedInert: boolean;
      reversalSettledOffset: number;
      motionScaleZeroInstant: boolean;
      springReversalDeltaPx: number;
      springSettled: number;
      glideCompositorOnly: boolean;
      glideReversalDeltaPx: number;
      glideWillChangeCleared: boolean;
      glideFinalLeftDelta: number;
      glideFinalWidthDelta: number;
      leakedListeners: number;
    }>(`(async () => {
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const nextFrame = () => new Promise((r) => requestAnimationFrame(r));
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const baseListeners = window.__AUDIT.liveCount();
      const M = window.__M1A.motion;

      const makeOpen = (init) => {
        let v = init;
        const subs = new Set();
        return {
          get value() { return v; },
          set value(next) { if (v !== next) { v = next; for (const fn of subs) fn(v); } },
          peek() { return v; },
          subscribe(fn) { subs.add(fn); return () => subs.delete(fn); },
        };
      };

      const ac = new AbortController();

      // 1. Initial boot suppression + withHydrating() suppression.
      const bootEl = document.createElement('div');
      bootEl.className = 'anim-enter';
      stage.appendChild(bootEl);
      const bootOpen = makeOpen(true);
      const bootState = M.presence(bootEl, bootOpen, { signal: ac.signal });
      const bootSuppressedState = bootState.value;

      const hydEl = document.createElement('div');
      hydEl.className = 'anim-enter';
      stage.appendChild(hydEl);
      const hydOpen = makeOpen(false);
      const hydState = M.presence(hydEl, hydOpen, { keepAlive: true, signal: ac.signal });
      M.withHydrating(() => { hydOpen.value = true; });
      const hydratedSuppressedState = hydState.value;

      // 2. Full 4-state cycle: closed -> entering -> open -> exiting -> closed + frame-1 inert + focus release.
      const cycleEl = document.createElement('div');
      cycleEl.className = 'anim-enter';
      const innerBtn = document.createElement('button');
      innerBtn.textContent = 'Inside';
      cycleEl.appendChild(innerBtn);
      const cycleOpen = makeOpen(false);
      const seenStates = [];
      let exitedCalls = 0;
      const cycleState = M.presence(cycleEl, cycleOpen, {
        mount: (node) => stage.appendChild(node),
        onExited: () => { exitedCalls += 1; },
        signal: ac.signal,
      });
      seenStates.push(cycleState.value); // 'closed'
      cycleOpen.value = true;
      seenStates.push(cycleState.value); // 'entering'
      await sleep(170);
      seenStates.push(cycleState.value); // 'open'

      innerBtn.focus();
      cycleOpen.value = false;
      seenStates.push(cycleState.value); // 'exiting'
      const frame1Inert = cycleEl.inert;
      const frame1PointerEvents = getComputedStyle(cycleEl).pointerEvents;
      const frame1FocusCleared = document.activeElement !== innerBtn;
      await sleep(170);
      seenStates.push(cycleState.value); // 'closed'
      const removedOnClose = !cycleEl.isConnected;

      // keepAlive: true stays connected with hidden + inert.
      const keepEl = document.createElement('div');
      keepEl.className = 'instant-box';
      stage.appendChild(keepEl);
      const keepOpen = makeOpen(true);
      M.presence(keepEl, keepOpen, { keepAlive: true, signal: ac.signal });
      keepOpen.value = false;
      const keepAliveHiddenAndInert = keepEl.isConnected && keepEl.hidden && keepEl.inert;

      // 3. Anti-wedge safety: 0s transition, display:none, detached parent, infinite animation, stalled transition.
      const zeroEl = document.createElement('div');
      zeroEl.className = 'instant-box';
      stage.appendChild(zeroEl);
      const zeroOpen = makeOpen(true);
      const zeroSt = M.presence(zeroEl, zeroOpen, { signal: ac.signal });
      zeroOpen.value = false;
      const zeroMsState = zeroSt.value;

      const hiddenParent = document.createElement('div');
      hiddenParent.style.display = 'none';
      const hiddenEl = document.createElement('div');
      hiddenEl.className = 'anim-box';
      hiddenParent.appendChild(hiddenEl);
      stage.appendChild(hiddenParent);
      const hiddenOpen = makeOpen(true);
      const hiddenSt = M.presence(hiddenEl, hiddenOpen, { signal: ac.signal });
      hiddenOpen.value = false;
      const displayNoneState = hiddenSt.value;

      const detachedEl = document.createElement('div');
      detachedEl.className = 'anim-box';
      const detOpen = makeOpen(true);
      const detSt = M.presence(detachedEl, detOpen, { signal: ac.signal });
      detOpen.value = false;
      const detachedState = detSt.value;

      const infEl = document.createElement('div');
      infEl.className = 'infinite-box';
      stage.appendChild(infEl);
      const infOpen = makeOpen(true);
      const infSt = M.presence(infEl, infOpen, { signal: ac.signal });
      infOpen.value = false;
      const infiniteAnimState = infSt.value;

      const stallEl = document.createElement('div');
      stallEl.className = 'stalled-box';
      stage.appendChild(stallEl);
      const stallOpen = makeOpen(true);
      const stallSt = M.presence(stallEl, stallOpen, { maxExitMs: 60, signal: ac.signal });
      stallOpen.value = false;
      await sleep(90);
      const stalledClosedByCeiling = stallSt.value === 'closed' && !stallEl.isConnected;

      // Zero monkey-patch reactive compatibility: getter-only computed() + batch() via opts.effect,
      // and TypeError on unobservable getter without opts.effect (R1 P1-7).
      let activeObserver = null;
      let batchDepth = 0;
      const queued = new Set();
      const miniSignal = (init) => {
        let val = init;
        const deps = new Set();
        return {
          get value() { if (activeObserver) deps.add(activeObserver); return val; },
          set value(next) {
            if (Object.is(val, next)) return;
            val = next;
            for (const fn of [...deps]) {
              if (batchDepth > 0) queued.add(fn);
              else fn();
            }
          },
          peek() { return val; },
        };
      };
      const miniComputed = (fn) => ({
        get value() { return fn(); },
        peek() { const prev = activeObserver; activeObserver = null; try { return fn(); } finally { activeObserver = prev; } },
      });
      const miniBatch = (fn) => {
        batchDepth += 1;
        try { fn(); } finally {
          batchDepth -= 1;
          if (batchDepth === 0) { const run = [...queued]; queued.clear(); for (const r of run) r(); }
        }
      };
      const miniEffect = (fn, eopts) => {
        let disposed = false;
        const runner = () => {
          if (disposed) return;
          const prev = activeObserver;
          activeObserver = runner;
          try { fn(); } finally { activeObserver = prev; }
        };
        runner();
        eopts?.signal?.addEventListener('abort', () => { disposed = true; }, { once: true });
        return () => { disposed = true; };
      };

      const sigAc = new AbortController();
      const countSig = miniSignal(1);
      const computedOpen = miniComputed(() => countSig.value > 0);
      const protoEl = document.createElement('div');
      protoEl.className = 'instant-box';
      const protoBtn = document.createElement('button');
      protoEl.appendChild(protoBtn);
      stage.appendChild(protoEl);
      const protoSt = M.presence(protoEl, computedOpen, { keepAlive: true, effect: miniEffect, signal: sigAc.signal });
      protoBtn.focus();
      // Transient false->true inside batch() must NEVER set inert or blur activeElement.
      miniBatch(() => { countSig.value = 0; countSig.value = 2; });
      const batchPreservedFocus = document.activeElement === protoBtn && !protoEl.inert && protoSt.value === 'open';
      countSig.value = 0;
      const closedOk = protoSt.value === 'closed' && protoEl.hidden;
      countSig.value = 3;
      const reopenedOk = protoSt.value === 'open' && !protoEl.hidden;
      let threwOnUnobservable = false;
      try { M.presence(protoEl, () => true); } catch (e) { threwOnUnobservable = e instanceof TypeError; }
      const structuralSignalWorked = batchPreservedFocus && closedOk && reopenedOk && threwOnUnobservable;
      sigAc.abort();
      const structuralSignalCleanAfterAbort =
        !Object.prototype.hasOwnProperty.call(computedOpen, 'value') ||
        typeof Object.getOwnPropertyDescriptor(computedOpen, 'value').set === 'undefined';

      // 4. 50% mid-flight exit -> open reversal (200ms translateY 0 -> 40px): <= 2px delta & immediate inert clear.
      const revEl = document.createElement('div');
      revEl.className = 'anim-box';
      revEl.style.position = 'absolute';
      revEl.style.left = '20px';
      revEl.style.top = '100px';
      stage.appendChild(revEl);
      const revOpen = makeOpen(true);
      const revSt = M.presence(revEl, revOpen, { keepAlive: true, signal: ac.signal });
      const baseTop = revEl.getBoundingClientRect().top;
      revOpen.value = false; // starts 200ms linear slide 0 -> +40px
      await sleep(100); // ~50% (+20px)
      const midTop = revEl.getBoundingClientRect().top;
      const reversalMidOffset = midTop - baseTop;
      revOpen.value = true; // reverse mid-flight!
      const reversalClearedInert = !revEl.inert && getComputedStyle(revEl).pointerEvents !== 'none' && revSt.value === 'open';
      const syncTop = revEl.getBoundingClientRect().top;
      const reversalSyncDeltaPx = Math.abs(syncTop - midTop);
      await nextFrame();
      const afterFrameTop = revEl.getBoundingClientRect().top;
      // In 1 frame (~16.6ms) of reversing 20px/100ms, smooth movement is ~3px back toward baseTop; check no jump to 0 or 40.
      const reversalNextFrameDeltaPx = Math.max(0, Math.abs(afterFrameTop - midTop) - 5);
      await sleep(160);
      const reversalSettledOffset = Math.abs(revEl.getBoundingClientRect().top - baseTop);

      // 5. --imp-motion-scale: 0 collapses presence + spring instantly.
      document.documentElement.style.setProperty('--imp-motion-scale', '0');
      const scaleEl = document.createElement('div');
      scaleEl.className = 'anim-box';
      stage.appendChild(scaleEl);
      const scaleOpen = makeOpen(true);
      const scaleSt = M.presence(scaleEl, scaleOpen, { signal: ac.signal });
      scaleOpen.value = false;
      const scaleSpr = M.spring(0, { signal: ac.signal });
      await scaleSpr.retarget(120);
      const motionScaleZeroInstant = scaleSt.value === 'closed' && !scaleEl.isConnected && scaleSpr.value.value === 120;
      document.documentElement.style.removeProperty('--imp-motion-scale');

      // 6. Live browser rAF spring().retarget() 50% reversal <= 2px.
      const spr = M.spring(0, { preset: 'spatial', signal: ac.signal });
      const p1 = spr.retarget(240);
      while (spr.value.value < 110) await nextFrame();
      const spBefore = spr.value.value;
      const p2 = spr.retarget(0);
      const springReversalDeltaPx = Math.abs(spr.value.value - spBefore);
      await Promise.all([p1, p2]);
      const springSettled = spr.value.value;

      // 7. FLIP glide(): compositor-only transform, mid-flight retarget <= 2px, clears will-change.
      const bar = document.createElement('div');
      bar.style.cssText = 'position:relative;display:flex;gap:12px;padding:8px;';
      const t1 = document.createElement('div');
      t1.style.cssText = 'width:80px;height:28px;';
      const t2 = document.createElement('div');
      t2.style.cssText = 'width:130px;height:28px;';
      const t3 = document.createElement('div');
      t3.style.cssText = 'width:96px;height:28px;';
      const pill = document.createElement('div');
      pill.style.cssText = 'position:absolute;left:8px;top:8px;width:80px;height:28px;';
      bar.append(t1, t2, t3, pill);
      stage.appendChild(bar);

      M.glide(pill, t2, { preset: 'snappy', signal: ac.signal });
      const anims = pill.getAnimations();
      const kf = anims[0]?.effect?.getKeyframes?.() ?? [];
      const allowedProps = new Set(['transform', 'opacity', 'offset', 'computedOffset', 'easing', 'composite']);
      const glideCompositorOnly =
        anims.length === 1 &&
        kf.length === 2 &&
        kf.every((frame) => Object.keys(frame).every((k) => allowedProps.has(k))) &&
        pill.style.left === '8px' &&
        pill.style.width === '80px';

      await sleep(70); // interrupt mid-flight t1 -> t2 BACK to resting t1 (R1 P1-5: must NOT jump to t2!)
      const midBackLeft = pill.getBoundingClientRect().left;
      M.glide(pill, t1, { preset: 'snappy', signal: ac.signal });
      const glideBackReversalDelta = Math.abs(pill.getBoundingClientRect().left - midBackLeft);
      await sleep(220);
      const backAtT1 = Math.abs(pill.getBoundingClientRect().left - t1.getBoundingClientRect().left) <= 0.5;

      // Also verify mid-flight t1 -> t2 -> t3 retarget.
      M.glide(pill, t2, { preset: 'snappy', signal: ac.signal });
      await sleep(70);
      const midPillLeft = pill.getBoundingClientRect().left;
      M.glide(pill, t3, { preset: 'snappy', signal: ac.signal });
      const glideReversalDeltaPx = backAtT1 ? Math.max(glideBackReversalDelta, Math.abs(pill.getBoundingClientRect().left - midPillLeft)) : 999;
      await sleep(220);
      const pillFinal = pill.getBoundingClientRect();
      const t3Rect = t3.getBoundingClientRect();
      const glideWillChangeCleared = pill.style.willChange === '';
      const glideFinalLeftDelta = Math.abs(pillFinal.left - t3Rect.left);
      const glideFinalWidthDelta = Math.abs(pillFinal.width - t3Rect.width);

      ac.abort();

      return {
        bootSuppressedState,
        hydratedSuppressedState,
        seenStates,
        frame1Inert,
        frame1PointerEvents,
        frame1FocusCleared,
        removedOnClose,
        exitedCalls,
        keepAliveHiddenAndInert,
        zeroMsState,
        displayNoneState,
        detachedState,
        infiniteAnimState,
        stalledClosedByCeiling,
        structuralSignalWorked,
        structuralSignalCleanAfterAbort,
        reversalMidOffset,
        reversalSyncDeltaPx,
        reversalNextFrameDeltaPx,
        reversalClearedInert,
        reversalSettledOffset,
        motionScaleZeroInstant,
        springReversalDeltaPx,
        springSettled,
        glideCompositorOnly,
        glideReversalDeltaPx,
        glideWillChangeCleared,
        glideFinalLeftDelta,
        glideFinalWidthDelta,
        leakedListeners: window.__AUDIT.liveCount() - baseListeners,
      };
    })()`);

    assert.equal(res.bootSuppressedState, 'open');
    assert.equal(res.hydratedSuppressedState, 'open');
    assert.deepEqual(res.seenStates, ['closed', 'entering', 'open', 'exiting', 'closed']);
    assert.equal(res.frame1Inert, true);
    assert.equal(res.frame1PointerEvents, 'none');
    assert.equal(res.frame1FocusCleared, true);
    assert.equal(res.removedOnClose, true);
    assert.equal(res.exitedCalls, 1);
    assert.equal(res.keepAliveHiddenAndInert, true);
    assert.equal(res.zeroMsState, 'closed');
    assert.equal(res.displayNoneState, 'closed');
    assert.equal(res.detachedState, 'closed');
    assert.equal(res.infiniteAnimState, 'closed');
    assert.equal(res.stalledClosedByCeiling, true);
    assert.equal(res.structuralSignalWorked, true);
    assert.equal(res.structuralSignalCleanAfterAbort, true);
    assert.ok(res.reversalMidOffset > 8 && res.reversalMidOffset < 34, `mid offset: ${res.reversalMidOffset}`);
    assert.ok(res.reversalSyncDeltaPx <= 2, `sync reversal delta: ${res.reversalSyncDeltaPx}px`);
    assert.ok(res.reversalNextFrameDeltaPx <= 2, `next-frame reversal delta: ${res.reversalNextFrameDeltaPx}px`);
    assert.equal(res.reversalClearedInert, true);
    assert.ok(res.reversalSettledOffset <= 0.5, `settled offset: ${res.reversalSettledOffset}px`);
    assert.equal(res.motionScaleZeroInstant, true);
    assert.ok(res.springReversalDeltaPx <= 2, `spring reversal delta: ${res.springReversalDeltaPx}px`);
    assert.equal(res.springSettled, 0);
    assert.equal(res.glideCompositorOnly, true);
    assert.ok(res.glideReversalDeltaPx <= 2, `glide reversal delta: ${res.glideReversalDeltaPx}px`);
    assert.equal(res.glideWillChangeCleared, true);
    assert.ok(res.glideFinalLeftDelta <= 0.5);
    assert.ok(res.glideFinalWidthDelta <= 0.5);
    assert.equal(res.leakedListeners, 0);

    // Emulate OS `prefers-reduced-motion: reduce` via CDP and verify instant collapse across presence, spring, and glide.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    try {
      const reduced = await cdp.eval<{
        isReduced: boolean;
        tierMs: number;
        presenceInstantClose: boolean;
        springInstantSnap: boolean;
        glideZeroAnimations: boolean;
      }>(`(async () => {
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const M = window.__M1A.motion;
        const ac = new AbortController();

        const el = document.createElement('div');
        el.className = 'anim-box';
        stage.appendChild(el);
        let openVal = true;
        const openSubs = new Set();
        const open = {
          get value() { return openVal; },
          set value(v) { openVal = v; for (const fn of openSubs) fn(v); },
          peek() { return openVal; },
          subscribe(fn) { openSubs.add(fn); return () => openSubs.delete(fn); },
        };
        const st = M.presence(el, open, { signal: ac.signal });
        open.value = false;
        const presenceInstantClose = st.value === 'closed' && !el.isConnected;

        const sp = M.spring(10, { signal: ac.signal });
        void sp.retarget(300);
        const springInstantSnap = sp.value.value === 300 && sp.velocity() === 0;

        const a = document.createElement('div');
        a.style.cssText = 'position:absolute;left:0;top:0;width:50px;height:20px;';
        const b = document.createElement('div');
        b.style.cssText = 'position:absolute;left:120;top:0;left:120px;width:90px;height:20px;';
        stage.append(a, b);
        M.glide(a, b, { signal: ac.signal });
        const glideZeroAnimations =
          a.getAnimations().length === 0 && Math.abs(a.getBoundingClientRect().left - 120) <= 0.5;

        const out = {
          isReduced: M.isReducedMotion(),
          tierMs: M.tierDurationMs('spatial'),
          presenceInstantClose,
          springInstantSnap,
          glideZeroAnimations,
        };
        ac.abort();
        return out;
      })()`);

      assert.equal(reduced.isReduced, true);
      assert.equal(reduced.tierMs, 0);
      assert.equal(reduced.presenceInstantClose, true);
      assert.equal(reduced.springInstantSnap, true);
      assert.equal(reduced.glideZeroAnimations, true);
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', {
        features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }],
      });
    }
  });

  it('floating.ts: native Top-Layer popover="manual", flip, shift, arrow, safeWorkRect + keyboard insets, --imp-transform-origin, RTL, autoUpdate, and 0 leaks', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');

    const res = await cdp.eval<{
      isTopLayerOpen: boolean;
      flippedPlacement: string;
      strictlyInsideSafeRect: boolean;
      transformOrigin: string;
      arrowLeft: number;
      matchedWidth: number;
      rtlPlacementSide: string;
      rtlAlignedRight: boolean;
      autoUpdatedOnScroll: boolean;
      leakedListeners: number;
      leakedObservers: number;
    }>(`(async () => {
      const nextFrame = () => new Promise((r) => requestAnimationFrame(r));
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const baseListeners = window.__AUDIT.liveCount();
      const baseObservers = window.__AUDIT.activeObserverCount();
      const F = window.__M1A.floating;
      const ac = new AbortController();

      // Reserve shell insets: topbar 48px, bottom omnibox 72px, virtual keyboard 200px, start rail 56px.
      const root = document.documentElement;
      root.style.setProperty('--imp-reserve-top', '48px');
      root.style.setProperty('--imp-reserve-bottom', '72px');
      root.style.setProperty('--imp-reserve-start', '56px');
      root.style.setProperty('--imp-inset-kb', '200px');

      const safe = F.resolveSafeWorkRect(stage); // top=48, left=56, right=1024, bottom=496 (768-72-200)

      const trigger = document.createElement('button');
      trigger.style.cssText = 'position:fixed;left:920px;top:450px;width:80px;height:32px;'; // centerX=960
      const pop = document.createElement('div');
      pop.setAttribute('popover', 'manual');
      pop.style.cssText = 'width:220px;height:140px;padding:0;border:0;transform:scale(0.97);transform-origin:var(--imp-transform-origin);';
      const arrow = document.createElement('div');
      arrow.style.cssText = 'width:12px;height:12px;';
      pop.appendChild(arrow);
      stage.append(trigger, pop);
      pop.showPopover();

      F.attachFloating(trigger, pop, {
        placement: 'bottom-start',
        offset: 6,
        arrow,
        signal: ac.signal,
      });

      const isTopLayerOpen = pop.matches(':popover-open');
      const flippedPlacement = pop.dataset.placement ?? '';
      const popLeft = parseFloat(pop.style.left);
      const popTop = parseFloat(pop.style.top);
      const strictlyInsideSafeRect =
        popLeft >= safe.left &&
        popLeft + 220 <= safe.right &&
        popTop >= safe.top &&
        popTop + 140 <= safe.bottom;
      // Expected: left = 1024 - 8 - 220 = 796; originX = 960 - 796 = 164; top = 450 - 6 - 140 = 304; originY = 140.
      const transformOrigin = getComputedStyle(pop).getPropertyValue('--imp-transform-origin').trim();
      const arrowLeft = parseFloat(arrow.style.left);

      // matchWidth + RTL verification.
      const rtlWrap = document.createElement('div');
      rtlWrap.dir = 'rtl';
      const rtlAnchor = document.createElement('button');
      rtlAnchor.style.cssText = 'position:fixed;left:400px;top:120px;width:150px;height:32px;';
      const rtlPop = document.createElement('div');
      rtlPop.setAttribute('popover', 'manual');
      rtlPop.style.cssText = 'width:240px;height:80px;padding:0;border:0;';
      const matchPop = document.createElement('div');
      matchPop.setAttribute('popover', 'manual');
      matchPop.style.cssText = 'height:60px;padding:0;border:0;';
      rtlWrap.append(rtlAnchor, rtlPop, matchPop);
      stage.appendChild(rtlWrap);
      rtlPop.showPopover();
      matchPop.showPopover();

      F.attachFloating(rtlAnchor, rtlPop, { placement: 'bottom-start', signal: ac.signal });
      F.attachFloating(rtlAnchor, matchPop, { placement: 'start', matchWidth: true, signal: ac.signal });
      const rtlAlignedRight = Math.abs(parseFloat(rtlPop.style.left) - (550 - 240)) <= 0.5;
      const rtlPlacementSide = matchPop.dataset.side ?? '';
      const matchedWidth = matchPop.offsetWidth;

      // Live autoUpdate on container scroll.
      const scrollBox = document.createElement('div');
      scrollBox.style.cssText = 'position:fixed;left:100px;top:80px;width:300px;height:200px;overflow:auto;';
      const tall = document.createElement('div');
      tall.style.cssText = 'height:600px;padding-top:120px;';
      const inScrollBtn = document.createElement('button');
      inScrollBtn.style.cssText = 'width:80px;height:28px;';
      tall.appendChild(inScrollBtn);
      scrollBox.appendChild(tall);
      const scrollPop = document.createElement('div');
      scrollPop.setAttribute('popover', 'manual');
      scrollPop.style.cssText = 'width:120px;height:40px;padding:0;border:0;';
      stage.append(scrollBox, scrollPop);
      scrollPop.showPopover();
      F.attachFloating(inScrollBtn, scrollPop, { placement: 'bottom-start', signal: ac.signal });
      const topBefore = parseFloat(scrollPop.style.top);
      scrollBox.scrollTop = 50;
      scrollBox.dispatchEvent(new Event('scroll'));
      await nextFrame();
      await nextFrame();
      const topAfter = parseFloat(scrollPop.style.top);
      const autoUpdatedOnScroll = Math.abs((topBefore - topAfter) - 50) <= 1;

      ac.abort();
      pop.hidePopover();
      rtlPop.hidePopover();
      matchPop.hidePopover();
      scrollPop.hidePopover();
      root.style.removeProperty('--imp-reserve-top');
      root.style.removeProperty('--imp-reserve-bottom');
      root.style.removeProperty('--imp-reserve-start');
      root.style.removeProperty('--imp-inset-kb');

      return {
        isTopLayerOpen,
        flippedPlacement,
        strictlyInsideSafeRect,
        transformOrigin,
        arrowLeft,
        matchedWidth,
        rtlPlacementSide,
        rtlAlignedRight,
        autoUpdatedOnScroll,
        leakedListeners: window.__AUDIT.liveCount() - baseListeners,
        leakedObservers: window.__AUDIT.activeObserverCount() - baseObservers,
      };
    })()`);

    assert.equal(res.isTopLayerOpen, true);
    assert.equal(res.flippedPlacement, 'top-start');
    assert.equal(res.strictlyInsideSafeRect, true);
    assert.equal(res.transformOrigin, '164px 140px');
    assert.equal(res.arrowLeft, 158);
    assert.equal(res.matchedWidth, 150);
    assert.equal(res.rtlPlacementSide, 'right');
    assert.equal(res.rtlAlignedRight, true);
    assert.equal(res.autoUpdatedOnScroll, true);
    assert.equal(res.leakedListeners, 0);
    assert.equal(res.leakedObservers, 0);
  });

  it('virtual.ts + format.ts: live 100k-row DOM virtual scroll <= 16.6 ms p95, 0px anchor shift, pinned focused input retention, browser Intl parity, and 0 leaks', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');

    const res = await cdp.eval<{
      p95Ms: number;
      maxMountedRows: number;
      anchorShiftPx: number;
      pinnedStayedFocused: boolean;
      pinnedCaretPreserved: boolean;
      scrolledBackCentered: boolean;
      formatOk: boolean;
      leakedListeners: number;
      leakedObservers: number;
    }>(`(async () => {
      const nextFrame = () => new Promise((r) => requestAnimationFrame(r));
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const baseListeners = window.__AUDIT.liveCount();
      const baseObservers = window.__AUDIT.activeObserverCount();
      const V = window.__M1A.virtual;
      const FMT = window.__M1A.format;
      const ac = new AbortController();

      const scroller = document.createElement('div');
      scroller.style.cssText = 'position:relative;width:600px;height:400px;overflow-y:auto;';
      const runway = document.createElement('div');
      runway.style.cssText = 'position:relative;width:100%;';
      scroller.appendChild(runway);
      stage.appendChild(scroller);

      const mounted = new Map();
      const virt = V.createVirtualizer({
        count: 100_000,
        estimateSize: 34,
        overscan: 4,
        keyFor: (i) => 'r-' + i,
        pinnedKey: 'r-12',
        signal: ac.signal,
      });

      let maxMountedRows = 0;
      const render = (rng) => {
        runway.style.height = rng.totalSize + 'px';
        const keep = new Set();
        for (const item of rng.items) {
          keep.add(item.key);
          let el = mounted.get(item.key);
          if (!el) {
            el = document.createElement('div');
            el.dataset.key = String(item.key);
            if (item.key === 'r-12') {
              const inp = document.createElement('input');
              inp.id = 'pinned-editor';
              inp.value = 'editing-row-12';
              el.appendChild(inp);
            } else {
              el.textContent = String(item.key);
            }
            mounted.set(item.key, el);
            runway.appendChild(el);
          }
          el.style.cssText = 'position:absolute;left:0;right:0;top:' + item.start + 'px;height:' + item.size + 'px;';
        }
        for (const [k, el] of mounted.entries()) {
          if (!keep.has(k)) {
            el.remove();
            mounted.delete(k);
          }
        }
        if (mounted.size > maxMountedRows) maxMountedRows = mounted.size;
      };

      virt.attach(scroller, { onChange: render, signal: ac.signal });

      // Focus and select caret inside pinned row r-12, then scroll across 100k rows!
      const editor = document.getElementById('pinned-editor');
      editor.focus();
      editor.setSelectionRange(3, 10);

      // Seed variable heights across 2,000 rows and measure 120 live DOM scroll+reconcile frames.
      for (let i = 0; i < 100_000; i += 50) {
        virt.measureIndex(i, 28 + ((i * 19) % 72));
      }

      const times = [];
      for (let step = 1; step <= 120; step++) {
        const target = Math.floor((step / 120) * (virt.totalSize - 400));
        const t0 = performance.now();
        scroller.scrollTop = target;
        virt.setViewport(scroller.scrollTop, scroller.clientHeight);
        render(virt.range());
        times.push(performance.now() - t0);
      }
      times.sort((a, b) => a - b);
      const p95Ms = times[Math.ceil(times.length * 0.95) - 1];

      const pinnedStayedFocused = document.activeElement === editor && editor.isConnected;
      const pinnedCaretPreserved = editor.selectionStart === 3 && editor.selectionEnd === 10;

      // Dynamic measurement of row above viewport preserves visible anchor's screen top to 0px (mid-list AND at bottom).
      virt.scrollToIndex(500, { align: 'start' });
      const anchorTopBefore = mounted.get('r-500').getBoundingClientRect().top;
      virt.measureIndex(495, 180);
      const midShift = Math.abs(mounted.get('r-500').getBoundingClientRect().top - anchorTopBefore);

      virt.scrollToIndex(99_999, { align: 'end' });
      const bottomBefore = mounted.get('r-99999').getBoundingClientRect().top;
      virt.measureIndex(99_980, 220); // grows row above anchor while scrolled to maxScroll (R1 P2-4)
      const bottomShift = Math.abs(mounted.get('r-99999').getBoundingClientRect().top - bottomBefore);
      const anchorShiftPx = Math.max(midShift, bottomShift);

      // scrollToKey brings r-12 cleanly back into viewport center.
      virt.scrollToKey('r-12', { align: 'center' });
      await nextFrame();
      const scrollerRect = scroller.getBoundingClientRect();
      const r12Rect = mounted.get('r-12').getBoundingClientRect();
      const scrolledBackCentered =
        Math.abs((r12Rect.top + r12Rect.height / 2) - (scrollerRect.top + scrollerRect.height / 2)) <= 1;

      const formatOk =
        FMT.formatBytes(1536, { locale: 'en-US', base: 'iec' }) === '1.5 KiB' &&
        FMT.formatDuration(90_000, { locale: 'en-US' }) === '1m 30s' &&
        FMT.formatPercent(0.425, { locale: 'en-US' }) === '42.5%' &&
        FMT.isSafeUrl('https://example.com') === true &&
        FMT.isSafeUrl('javascript:alert(1)') === false;

      ac.abort();

      return {
        p95Ms,
        maxMountedRows,
        anchorShiftPx,
        pinnedStayedFocused,
        pinnedCaretPreserved,
        scrolledBackCentered,
        formatOk,
        leakedListeners: window.__AUDIT.liveCount() - baseListeners,
        leakedObservers: window.__AUDIT.activeObserverCount() - baseObservers,
      };
    })()`);

    assert.ok(res.p95Ms <= 16.6, `100k DOM virtual scroll p95 ${res.p95Ms.toFixed(2)}ms exceeded 16.6ms`);
    assert.ok(res.maxMountedRows <= 35, `too many mounted rows: ${res.maxMountedRows}`);
    assert.ok(res.anchorShiftPx <= 0.5, `anchor shifted by ${res.anchorShiftPx}px`);
    assert.equal(res.pinnedStayedFocused, true);
    assert.equal(res.pinnedCaretPreserved, true);
    assert.equal(res.scrolledBackCentered, true);
    assert.equal(res.formatOk, true);
    assert.equal(res.leakedListeners, 0);
    assert.equal(res.leakedObservers, 0);
  });
});
