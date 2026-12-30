/**
 * Real headless Chrome CDP integration, accessibility, security, and zero-leak verification suite
 * for all 5 M1b headless core modules: `ui/core/{doors,focus,key,dispatch,drivable}.ts`.
 *
 * Honors `IMP_REQUIRE_CDP=1` fail-closed, serves compiled `clients/web/core/dist/*.js` on `127.0.0.1:0`,
 * instruments `EventTarget.prototype.addEventListener/removeEventListener` before any module
 * runs, and tears down Chrome + ephemeral user-data-dir deterministically with zero leaks.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const DIST_DIR = resolve(TEST_DIR, '..', 'core', 'dist');
const ALLOWED = new Set(['reactive.js', 'floating.js', 'doors.js', 'focus.js', 'key.js', 'dispatch.js', 'drivable.js']);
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

const INDEX_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M1b Core CDP Verification</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body { width: 100%; height: 100%; font: 14px/20px sans-serif; }
</style>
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
    if (sig && sig.aborted) return origAdd.call(this, type, fn, opts);
    for (const e of live.values()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) return origAdd.call(this, type, fn, opts);
    }
    const id = seq++;
    const once = Boolean(opts && typeof opts === 'object' && opts.once);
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
    for (const [id, e] of live.entries()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
        live.delete(id);
        return origRem.call(this, type, e.wrapped || fn, opts);
      }
    }
    return origRem.call(this, type, fn, opts);
  };

  window.__LEAK_AUDIT = {
    count() {
      let n = 0;
      for (const e of live.values()) if (!(e.t instanceof AbortSignal)) n++;
      return n;
    },
    dump() {
      const out = [];
      for (const e of live.values()) {
        if (!(e.t instanceof AbortSignal)) {
          out.push((e.t === window ? 'window' : e.t === document ? 'document' : (e.t.tagName || 'target')) + ':' + e.type + (e.c ? ':cap' : ''));
        }
      }
      return out;
    },
  };
})();
</script>
</head>
<body><div id="app"></div></body>
</html>`;

class CdpSession {
  ws: WebSocket;
  nextId = 1;
  pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();

  constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
      if (msg.id === undefined) return;
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message));
      else p.res(msg.result ?? {});
    });
  }

  static async connect(url: string): Promise<CdpSession> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error(`CDP ws connect failed: ${url}`)), { once: true });
    });
    return new CdpSession(ws);
  }

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((res, rej) => {
      this.pending.set(id, { res, rej });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const exc = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'CDP eval failed');
    const res = r['result'] as { value?: T } | undefined;
    return res?.value as T;
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
    this.pending.clear();
  }
}

const chromeBin = findChrome();
if (!chromeBin && REQUIRE_CDP) {
  throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary was found');
}

describe('M1b core headless Chrome CDP suite', { skip: !chromeBin ? 'Chrome not available' : false }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let profileDir: string | null = null;
  let cdp: CdpSession | null = null;
  let baseUrl = '';

  const cleanup = async (): Promise<void> => {
    try { cdp?.close(); } catch { /* ignore */ }
    cdp = null;
    if (chrome && chrome.exitCode === null) {
      const proc = chrome;
      const exited = new Promise<void>((r) => proc.once('exit', () => r()));
      proc.kill('SIGTERM');
      await Promise.race([exited, new Promise<void>((r) => setTimeout(() => { try { proc.kill('SIGKILL'); } catch { /* ignore */ } r(); }, 2_000))]);
    }
    chrome = null;
    if (server) {
      const srv = server;
      server = null;
      await new Promise<void>((r) => srv.close(() => r()));
    }
    if (profileDir) {
      const dir = profileDir;
      profileDir = null;
      rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  };

  before(async () => {
    try {
      server = createServer((req, res) => {
        const path = (req.url ?? '/').split('?')[0]!;
        if (path === '/' || path === '/index.html') {
          res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
          res.end(INDEX_HTML);
          return;
        }
        if (path.startsWith('/core/')) {
          const name = path.slice('/core/'.length);
          if (ALLOWED.has(name) && existsSync(join(DIST_DIR, name))) {
            res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
            res.end(readFileSync(join(DIST_DIR, name)));
            return;
          }
        }
        res.writeHead(404).end('not found');
      });
      await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
      baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

      const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
      mkdirSync(tmpRoot, { recursive: true });
      profileDir = mkdtempSync(join(tmpRoot, 'imp-m1b-cdp-'));
      chrome = spawn(chromeBin!, [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--window-size=1280,800',
        '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ], { stdio: ['ignore', 'ignore', 'pipe'] });

      const browserWs = await new Promise<string>((res, rej) => {
        let buf = '';
        const t = setTimeout(() => rej(new Error(`Chrome DevTools startup timeout: ${buf}`)), 15_000);
        chrome!.stderr!.on('data', (chunk: Buffer) => {
          buf += chunk.toString('utf8');
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
          if (m) { clearTimeout(t); res(m[1]!); }
        });
        chrome!.once('exit', (code) => { clearTimeout(t); rej(new Error(`Chrome exited early (${code}): ${buf}`)); });
      });

      const port = new URL(browserWs).port;
      const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json() as { type: string; webSocketDebuggerUrl: string }[];
      const page = targets.find((t) => t.type === 'page');
      assert.ok(page, 'no Chrome page target');
      cdp = await CdpSession.connect(page.webSocketDebuggerUrl);
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await cdp.eval(`new Promise((r) => document.readyState === 'complete' ? r(true) : window.addEventListener('load', () => r(true), { once: true }))`);
      await cdp.eval(`(async () => {
        window.__M1B = {
          doors: await import('/core/doors.js'),
          focus: await import('/core/focus.js'),
          key: await import('/core/key.js'),
          dispatch: await import('/core/dispatch.js'),
          drivable: await import('/core/drivable.js'),
        };
      })()`);
    } catch (err) {
      await cleanup();
      throw err;
    }
  });

  after(cleanup);

  it('preserves real native Mod+z text undo, guards emacs Ctrl+x with selected text/editables, and blocks IME/229/50ms/AltGraph', async () => {
    await cdp!.eval(`(() => {
      const { createKeyEngine } = window.__M1B.key;
      const app = document.getElementById('app');
      app.innerHTML = '<div id="p1" data-pane-id="p1"><input id="inp" type="text"><textarea id="ta"></textarea><div id="ce" contenteditable="true"></div><p id="prose" tabindex="0">selectable text</p></div>';
      window.__T1_AC = new AbortController();
      window.__T1_LOG = [];
      window.__T1_ENG = createKeyEngine({
        platform: 'other',
        preset: 'emacs',
        signal: window.__T1_AC.signal,
        onDispatch: (req) => window.__T1_LOG.push(req.command + ':' + (req.paneId || '')),
      });
      document.getElementById('inp').focus();
    })()`);

    // Real user typing + native Ctrl+Z undo via CDP Input domain.
    await cdp!.send('Input.insertText', { text: 'hello' });
    assert.equal(await cdp!.eval<string>(`document.getElementById('inp').value`), 'hello');
    await cdp!.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown', key: 'z', code: 'KeyZ', windowsVirtualKeyCode: 90, modifiers: 2, commands: ['undo'],
    });
    await cdp!.send('Input.dispatchKeyEvent', {
      type: 'keyUp', key: 'z', code: 'KeyZ', windowsVirtualKeyCode: 90, modifiers: 2,
    });

    const t1 = await cdp!.eval<{
      inpAfterNativeUndo: string;
      logAfterInputUndo: string[];
      taPrevented: boolean;
      cePrevented: boolean;
      logAfterOutsideUndo: string[];
      emacsInInput: boolean;
      emacsWithSelection: boolean;
      emacsWithoutSelection: string[];
      imeFires: number;
      postCompEnter: boolean;
      laterEnter: boolean;
      altGraphFires: number;
    }>(`(async () => {
      const inp = document.getElementById('inp');
      const ta = document.getElementById('ta');
      const ce = document.getElementById('ce');
      const prose = document.getElementById('prose');
      const log = window.__T1_LOG;
      const inpAfterNativeUndo = inp.value;
      const logAfterInputUndo = [...log];

      // Textarea and contenteditable also pass Mod+z / Mod+Shift+z straight through (defaultPrevented === false).
      ta.focus();
      const taEv = new KeyboardEvent('keydown', { key: 'z', code: 'KeyZ', ctrlKey: true, bubbles: true, cancelable: true });
      ta.dispatchEvent(taEv);
      ce.focus();
      const ceEv = new KeyboardEvent('keydown', { key: 'Z', code: 'KeyZ', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true });
      ce.dispatchEvent(ceEv);

      // Outside editables, Ctrl+z dispatches ui.undo.
      prose.focus();
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', code: 'KeyZ', ctrlKey: true, bubbles: true, cancelable: true }));
      const logAfterOutsideUndo = [...log];
      log.length = 0;

      // Emacs Ctrl+x 2 never intercepts Ctrl+x in <input> or while prose text is selected.
      inp.focus();
      const cxIn = new KeyboardEvent('keydown', { key: 'x', code: 'KeyX', ctrlKey: true, bubbles: true, cancelable: true });
      inp.dispatchEvent(cxIn);
      const emacsInInput = cxIn.defaultPrevented;

      prose.focus();
      const range = document.createRange();
      range.selectNodeContents(prose.firstChild);
      const sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
      const cxSel = new KeyboardEvent('keydown', { key: 'x', code: 'KeyX', ctrlKey: true, bubbles: true, cancelable: true });
      prose.dispatchEvent(cxSel);
      const emacsWithSelection = cxSel.defaultPrevented;

      // Clear selection: Ctrl+x 2 splits vertical cleanly.
      sel.removeAllRanges();
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'x', code: 'KeyX', ctrlKey: true, bubbles: true, cancelable: true }));
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: '2', code: 'Digit2', bubbles: true, cancelable: true }));
      const emacsWithoutSelection = [...log];
      log.length = 0;

      // IME composing, keyCode 229, Process, Dead never fire chords.
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', code: 'KeyP', ctrlKey: true, shiftKey: true, isComposing: true, bubbles: true, cancelable: true }));
      const ev229 = new KeyboardEvent('keydown', { key: 'g', code: 'KeyG', bubbles: true, cancelable: true });
      Object.defineProperty(ev229, 'keyCode', { value: 229 });
      prose.dispatchEvent(ev229);
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'Process', code: 'KeyG', bubbles: true, cancelable: true }));
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'Dead', code: 'Quote', bubbles: true, cancelable: true }));
      const imeFires = log.length + (window.__T1_ENG.activeChord.value ? 1 : 0);

      // 50ms post-compositionend Enter/Escape suppressed, then re-enabled after 50ms.
      const enterAc = new AbortController();
      window.__T1_ENG.register([{ chord: 'Enter', command: 'item.open', layer: 'plugin', when: '!focus.editable' }], { signal: enterAc.signal });
      prose.dispatchEvent(new CompositionEvent('compositionend', { data: '漢', bubbles: true }));
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      const postCompEnter = log.length > 0;
      await new Promise((r) => setTimeout(r, 60));
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      const laterEnter = log.includes('item.open:p1');
      enterAc.abort();
      log.length = 0;

      // AltGraph and Ctrl+Alt never fire chords.
      window.__T1_ENG.register([{ chord: 'Alt+q', command: 'alt.test', layer: 'plugin' }], { signal: window.__T1_AC.signal });
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'q', code: 'KeyQ', altKey: true, modifierAltGraph: true, bubbles: true, cancelable: true }));
      prose.dispatchEvent(new KeyboardEvent('keydown', { key: 'q', code: 'KeyQ', ctrlKey: true, altKey: true, bubbles: true, cancelable: true }));
      const altGraphFires = log.length;

      window.__T1_AC.abort();
      return {
        inpAfterNativeUndo, logAfterInputUndo,
        taPrevented: taEv.defaultPrevented, cePrevented: ceEv.defaultPrevented,
        logAfterOutsideUndo, emacsInInput, emacsWithSelection, emacsWithoutSelection,
        imeFires, postCompEnter, laterEnter, altGraphFires,
      };
    })()`);

    assert.equal(t1.inpAfterNativeUndo, '');
    assert.deepEqual(t1.logAfterInputUndo, []);
    assert.equal(t1.taPrevented, false);
    assert.equal(t1.cePrevented, false);
    assert.deepEqual(t1.logAfterOutsideUndo, ['ui.undo:p1']);
    assert.equal(t1.emacsInInput, false);
    assert.equal(t1.emacsWithSelection, false);
    assert.deepEqual(t1.emacsWithoutSelection, ['layout.split:p1']);
    assert.equal(t1.imeFires, 0);
    assert.equal(t1.postCompEnter, false);
    assert.equal(t1.laterEnter, true);
    assert.equal(t1.altGraphFires, 0);
  });

  it('verifies 7-layer focus stack, CloseWatcher + Escape fallback, unmounted-trigger waterfall, data-anchor-owner & F6/announce', async () => {
    const r = await cdp!.eval<{
      hasCloseWatcher: boolean;
      topOrder: string[];
      bgInertDuringModal: boolean;
      preInertPreserved: boolean;
      bgRestored: boolean;
      tabCycle: string[];
      closeOrder: string[];
      restoredToOpener: boolean;
      restoredByFocusKey: boolean;
      restoredToSibling: boolean;
      restoredToPane: boolean;
      escFallbackClosed: boolean;
      prefixPreemptedOverlay: boolean;
      overlayClosedOnSecondEsc: boolean;
      popoverChainPane: string | null;
      f6Cycle: string[];
      livePolite: string;
    }>(`(async () => {
      const {
        pushFocusScope, getTopFocusLayer, registerEscapePreemptor,
        getResponderChain, resolvePaneId, registerFocusRegion, cycleFocusRegion,
        announce, resetFocusState,
      } = window.__M1B.focus;
      const { createKeyEngine } = window.__M1B.key;
      resetFocusState();

      const app = document.getElementById('app');
      app.innerHTML = [
        '<header id="hdr"><button id="hbtn">Header</button></header>',
        '<main id="pane1" data-pane-id="pane-alpha" tabindex="-1">',
        '  <div role="listbox" data-focus-collection>',
        '    <button id="row1" data-focus-key="k1">Row 1</button>',
        '    <button id="row2" data-focus-key="k2">Row 2</button>',
        '    <button id="row3" data-focus-key="k3">Row 3</button>',
        '  </div>',
        '</main>',
        '<aside id="preinert" inert><button id="pib">Inert</button></aside>',
        '<div id="pop" popover="manual" data-anchor-owner="row2"><button id="popb">Pop Action</button></div>',
        '<dialog id="dlg"><button id="d1">First</button><button id="d2">Second</button></dialog>',
        '<dialog id="cfm"><button id="c1">Cancel</button><button id="c2">Confirm</button></dialog>',
      ].join('');

      // Top-Layer popover anchored via data-anchor-owner resolves responder chain through pane-alpha (not body).
      const pop = document.getElementById('pop');
      pop.showPopover();
      const popoverChainPane = resolvePaneId(document.getElementById('popb'));
      assert_in_chain: {
        const ids = getResponderChain(document.getElementById('popb')).map((e) => e.id).filter(Boolean);
        if (!ids.includes('row2') || !ids.includes('pane1')) throw new Error('bad chain: ' + ids.join(','));
      }

      // 7-layer ordering (base -> pane -> float -> popover -> drawer -> modal -> confirm) + modal inert + Tab wrap.
      document.body.focus();
      const topOrder = [getTopFocusLayer(document)];
      const row2 = document.getElementById('row2');
      row2.focus();
      topOrder.push(getTopFocusLayer(document));
      const floatAc = new AbortController();
      const drawerAc = new AbortController();
      pushFocusScope(document.getElementById('hdr'), { layer: 'float', trap: false, modal: false, signal: floatAc.signal });
      topOrder.push(getTopFocusLayer(document));
      const closeOrder = [];

      const popAc = new AbortController();
      pushFocusScope(pop, { layer: 'popover', trap: false, modal: false, signal: popAc.signal, onDismiss: () => { closeOrder.push('popover'); popAc.abort(); } });
      topOrder.push(getTopFocusLayer(document));
      pushFocusScope(document.getElementById('hdr'), { layer: 'drawer', trap: false, modal: false, signal: drawerAc.signal });
      topOrder.push(getTopFocusLayer(document));
      drawerAc.abort();
      floatAc.abort();
      row2.focus();

      const dlg = document.getElementById('dlg');
      dlg.setAttribute('open', '');
      const dlgAc = new AbortController();
      pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: dlgAc.signal, onDismiss: () => { closeOrder.push('modal'); dlgAc.abort(); } });
      topOrder.push(getTopFocusLayer(document));

      const bgInertDuringModal = document.getElementById('pane1').inert === true;

      // Tab and Shift+Tab wrap strictly inside modal.
      const tabCycle = [document.activeElement.id];
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
      tabCycle.push(document.activeElement.id);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
      tabCycle.push(document.activeElement.id);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }));
      tabCycle.push(document.activeElement.id);

      const cfm = document.getElementById('cfm');
      cfm.setAttribute('open', '');
      const cfmAc = new AbortController();
      pushFocusScope(cfm, { layer: 'confirm', trap: true, modal: true, initialFocus: document.getElementById('c1'), signal: cfmAc.signal, onDismiss: () => { closeOrder.push('confirm'); cfmAc.abort(); } });
      topOrder.push(getTopFocusLayer(document));

      // Close confirm -> modal -> popover cleanly and verify restore to row2 + inert restoration.
      cfmAc.abort();
      dlgAc.abort();
      const bgRestored = document.getElementById('pane1').inert === false;
      const preInertPreserved = document.getElementById('preinert').inert === true;
      popAc.abort();
      pop.hidePopover();
      const restoredToOpener = document.activeElement === row2;

      // Escape fallback (when CloseWatcher is absent) dismisses cleanly one level at a time.
      const hasCloseWatcher = typeof window.CloseWatcher === 'function';
      const savedCW = window.CloseWatcher;
      let escFallbackClosed = false;
      try {
        delete window.CloseWatcher;
        const fbAc = new AbortController();
        pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: fbAc.signal, onDismiss: () => { escFallbackClosed = true; fbAc.abort(); } });
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      } finally {
        window.CloseWatcher = savedCW;
      }

      // Single-level Escape: active chord prefix cancels first WITHOUT closing open popover; second Escape closes popover.
      let popOpen = true;
      let prefixPreemptedOverlay = false;
      let overlayClosedOnSecondEsc = false;
      try {
        delete window.CloseWatcher;
        const pAc = new AbortController();
        const kAc = new AbortController();
        const eng = createKeyEngine({ platform: 'other', preset: 'standard', signal: kAc.signal, onDispatch: () => {} });
        registerEscapePreemptor(() => eng.cancelChord(), kAc.signal);
        pushFocusScope(pop, { layer: 'popover', trap: false, modal: false, signal: pAc.signal, onDismiss: () => { popOpen = false; pAc.abort(); } });
        document.getElementById('popb').focus();
        document.getElementById('popb').dispatchEvent(new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        prefixPreemptedOverlay = popOpen === true && eng.activeChord.value === null;
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        overlayClosedOnSecondEsc = popOpen === false;
        kAc.abort();
        pAc.abort();
      } finally {
        window.CloseWatcher = savedCW;
      }
      pop.hidePopover();

      // 4-step restore waterfall when opener unmounts:
      // (a) re-rendered element with matching data-focus-key
      row2.focus();
      const wf1 = new AbortController();
      pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: wf1.signal });
      const replacement = document.createElement('button');
      replacement.id = 'row2-new';
      replacement.setAttribute('data-focus-key', 'k2');
      replacement.textContent = 'Row 2 New';
      row2.replaceWith(replacement);
      wf1.abort();
      const restoredByFocusKey = document.activeElement === replacement;

      // (b) removed with no matching data-focus-key -> nearest sibling in collection
      replacement.focus();
      const wf2 = new AbortController();
      pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: wf2.signal });
      replacement.remove();
      wf2.abort();
      const restoredToSibling = document.activeElement?.id === 'row3' || document.activeElement?.id === 'row1';

      // (c) entire collection removed -> enclosing [data-pane-id]
      document.getElementById('row1').focus();
      const wf3 = new AbortController();
      pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: wf3.signal });
      document.querySelector('[data-focus-collection]').remove();
      wf3.abort();
      const restoredToPane = document.activeElement?.id === 'pane1';

      // F6 / Shift+F6 landmark region cycle + polite live region announcement.
      const regAc = new AbortController();
      registerFocusRegion(document.getElementById('hdr'), regAc.signal);
      registerFocusRegion(document.getElementById('pane1'), regAc.signal);
      document.getElementById('hbtn').focus();
      const f6Cycle = [];
      cycleFocusRegion(1, document);
      f6Cycle.push(document.activeElement.id);
      cycleFocusRegion(-1, document);
      f6Cycle.push(document.activeElement.id);
      regAc.abort();

      announce('Saved item', 'polite', document);
      await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      const livePolite = document.querySelector('[aria-live="polite"]')?.textContent ?? '';
      resetFocusState();

      return {
        hasCloseWatcher, topOrder, bgInertDuringModal, preInertPreserved, bgRestored,
        tabCycle, closeOrder, restoredToOpener, restoredByFocusKey, restoredToSibling,
        restoredToPane, escFallbackClosed, prefixPreemptedOverlay, overlayClosedOnSecondEsc,
        popoverChainPane, f6Cycle, livePolite,
      };
    })()`);

    assert.equal(r.hasCloseWatcher, true);
    assert.deepEqual(r.topOrder, ['base', 'pane', 'float', 'popover', 'drawer', 'modal', 'confirm']);
    assert.equal(r.bgInertDuringModal, true);
    assert.equal(r.preInertPreserved, true);
    assert.equal(r.bgRestored, true);
    assert.deepEqual(r.tabCycle, ['d1', 'd2', 'd1', 'd2']);
    assert.equal(r.restoredToOpener, true);
    assert.equal(r.restoredByFocusKey, true);
    assert.equal(r.restoredToSibling, true);
    assert.equal(r.restoredToPane, true);
    assert.equal(r.escFallbackClosed, true);
    assert.equal(r.prefixPreemptedOverlay, true);
    assert.equal(r.overlayClosedOnSecondEsc, true);
    assert.equal(r.popoverChainPane, 'pane-alpha');
    assert.deepEqual(r.f6Cycle, ['pane1', 'hbtn']);
    assert.equal(r.livePolite, 'Saved item');

    // Nested Top-Layer popover anchored inside an active modal stays non-inert, inerts portal siblings,
    // traps Tab across non-trapping anchored popover + modal, restores focus to #trig on first Escape
    // (including when popover turns inert before DOM removal), and closes modal on second Escape.
    const nestedPop = await cdp!.eval<{
      popInert: boolean;
      portalSibInert: boolean;
      tabNext: string;
      afterFirstEscFocus: string;
      order: string[];
    }>(`(() => {
      const { pushFocusScope, isElementInert, resetFocusState } = window.__M1B.focus;
      const app = document.getElementById('app');
      app.innerHTML = '<main id="bg"><button id="bgb">Bg</button></main><dialog id="md" open><button id="trig">Menu</button></dialog><div id="portal"><div id="psib"><button id="psibb">Sib</button></div><div id="mpop" popover="manual" data-anchor-owner="trig"><button id="mi">Item</button></div></div>';
      const order = [];
      const am = new AbortController();
      const ap = new AbortController();
      const mpop = document.getElementById('mpop');
      const saved = window.CloseWatcher;
      delete window.CloseWatcher;
      try {
        pushFocusScope(document.getElementById('md'), { layer: 'modal', trap: true, modal: true, onDismiss: () => { order.push('modal'); am.abort(); }, signal: am.signal });
        document.getElementById('trig').focus();
        mpop.showPopover();
        pushFocusScope(mpop, {
          layer: 'popover', trap: false, modal: false, initialFocus: document.getElementById('mi'),
          onDismiss: () => { order.push('popover'); mpop.inert = true; ap.abort(); mpop.hidePopover(); },
          signal: ap.signal,
        });
        const popInert = isElementInert(mpop);
        const portalSibInert = isElementInert(document.getElementById('psib'));
        document.getElementById('mi').dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
        const tabNext = document.activeElement?.id || '';
        document.getElementById('mi').focus();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        const afterFirstEscFocus = document.activeElement?.id || '';
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        return { popInert, portalSibInert, tabNext, afterFirstEscFocus, order };
      } finally {
        window.CloseWatcher = saved;
        resetFocusState();
      }
    })()`);
    assert.equal(nestedPop.popInert, false);
    assert.equal(nestedPop.portalSibInert, true);
    assert.equal(nestedPop.tabNext, 'trig');
    assert.equal(nestedPop.afterFirstEscFocus, 'trig');
    assert.deepEqual(nestedPop.order, ['popover', 'modal']);

    // DOM-descendant non-modal popover inside a modal keeps background inert while leaving modal siblings interactive,
    // and restores focus to #dtrig when dismissed (while a nested modal still inerts the outer modal).
    const domChildPop = await cdp!.eval<{
      bgInert: boolean;
      modalInert: boolean;
      trigInert: boolean;
      otherBtnInert: boolean;
      popInert: boolean;
      restored: string;
      outerInertUnderConfirm: boolean;
    }>(`(() => {
      const { pushFocusScope, isElementInert, resetFocusState } = window.__M1B.focus;
      const app = document.getElementById('app');
      app.innerHTML = '<main id="bg"><button id="bgb">Bg</button></main><dialog id="md" open><button id="dtrig">Menu</button><button id="other">Other</button><div id="dpop" popover="manual"><button id="dmi">Item</button></div></dialog><dialog id="cfm" open><button id="cfmb">OK</button></dialog>';
      const am = new AbortController();
      const ap = new AbortController();
      const ac = new AbortController();
      const dpop = document.getElementById('dpop');
      try {
        pushFocusScope(document.getElementById('md'), { layer: 'modal', trap: true, modal: true, signal: am.signal });
        document.getElementById('dtrig').focus();
        dpop.showPopover();
        pushFocusScope(dpop, { layer: 'popover', trap: false, modal: false, initialFocus: document.getElementById('dmi'), signal: ap.signal });
        const bgInert = isElementInert(document.getElementById('bg'));
        const modalInert = isElementInert(document.getElementById('md'));
        const trigInert = isElementInert(document.getElementById('dtrig'));
        const otherBtnInert = isElementInert(document.getElementById('other'));
        const popInert = isElementInert(dpop);
        ap.abort();
        dpop.hidePopover();
        const restored = document.activeElement?.id || '';
        pushFocusScope(document.getElementById('cfm'), { layer: 'confirm', trap: true, modal: true, signal: ac.signal });
        const outerInertUnderConfirm = isElementInert(document.getElementById('md')) && !isElementInert(document.getElementById('cfm'));
        return { bgInert, modalInert, trigInert, otherBtnInert, popInert, restored, outerInertUnderConfirm };
      } finally {
        ac.abort(); ap.abort(); am.abort(); resetFocusState();
      }
    })()`);
    assert.deepEqual(domChildPop, {
      bgInert: true, modalInert: false, trigInert: false, otherBtnInert: false,
      popInert: false, restored: 'dtrig', outerInertUnderConfirm: true,
    });

    // Also drive a REAL trusted CDP Escape key onto Chromium's native CloseWatcher stack!
    await cdp!.eval(`(() => {
      const { pushFocusScope } = window.__M1B.focus;
      const app = document.getElementById('app');
      app.innerHTML = '<button id="op">Open</button><div id="p" popover="manual"><button id="pb">P</button></div><dialog id="m" open><button id="mb">M</button></dialog>';
      document.getElementById('op').focus();
      window.__CW_CLOSED = [];
      window.__CW_A1 = new AbortController();
      window.__CW_A2 = new AbortController();
      pushFocusScope(document.getElementById('p'), { layer: 'popover', trap: false, modal: false, signal: window.__CW_A1.signal, onDismiss: () => { window.__CW_CLOSED.push('popover'); window.__CW_A1.abort(); } });
      pushFocusScope(document.getElementById('m'), { layer: 'modal', trap: true, modal: true, signal: window.__CW_A2.signal, onDismiss: () => { window.__CW_CLOSED.push('modal'); window.__CW_A2.abort(); } });
    })()`);
    // User activation + trusted Escape triggers Chromium CloseWatcher.
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 10, y: 10, button: 'left', clickCount: 1 });
    await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 10, y: 10, button: 'left', clickCount: 1 });
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    const cwAfter1 = await cdp!.eval<string[]>(`new Promise((r) => setTimeout(() => r([...window.__CW_CLOSED]), 10))`);
    assert.deepEqual(cwAfter1, ['modal']);
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    const cwAfter2 = await cdp!.eval<string[]>(`(() => { const c = [...window.__CW_CLOSED]; window.__CW_A2.abort(); window.__CW_A1.abort(); window.__M1B.focus.resetFocusState(); return c; })()`);
    assert.deepEqual(cwAfter2, ['modal', 'popover']);
  });

  it('verifies RTL-aware 1D/2D roving tabindex + typeahead and WCAG 2.4.11 ensureFocusVisible with reserve insets & sticky header', async () => {
    const r = await cdp!.eval<{
      rtl1d: string[];
      typeaheadHit: string;
      typeaheadActive: boolean;
      rtlGrid: string[];
      safeRect: { left: number; top: number; right: number; bottom: number };
      clearedStickyTop: boolean;
      clearedReserveBottom: boolean;
    }>(`(() => {
      const { attachRovingFocus, isRovingTypeaheadActive, getSafeWorkRect, ensureFocusVisible, resetFocusState } = window.__M1B.focus;
      const app = document.getElementById('app');
      app.innerHTML = [
        '<div id="tabs" role="tablist" dir="rtl">',
        '  <button id="t1" role="tab">Alpha</button>',
        '  <button id="t2" role="tab" disabled>Disabled</button>',
        '  <button id="t3" role="tab">Beta</button>',
        '  <button id="t4" role="tab">Gamma</button>',
        '</div>',
        '<div id="grid" role="grid" dir="rtl">',
        '  <div role="row"><button id="g00" role="gridcell">0,0</button><button id="g01" role="gridcell">0,1</button></div>',
        '  <div role="row"><button id="g10" role="gridcell">1,0</button><button id="g11" role="gridcell">1,1</button></div>',
        '</div>',
        '<div id="scroller" style="position:fixed;inset:0;overflow-y:auto;">',
        '  <div id="stickyHdr" style="position:sticky;top:0;height:48px;background:#ccc;">Sticky</div>',
        '  <div id="list"></div>',
        '</div>',
      ].join('');

      const list = document.getElementById('list');
      for (let i = 0; i < 40; i++) {
        const b = document.createElement('button');
        b.id = 'item-' + i;
        b.style.cssText = 'display:block;width:200px;height:40px;';
        b.textContent = 'Item ' + i;
        list.appendChild(b);
      }

      // RTL 1D horizontal tablist: ArrowLeft advances (skipping disabled t2 -> t3), ArrowRight retreats (-> t1), End/Home, typeahead.
      const ac = new AbortController();
      const tabs = document.getElementById('tabs');
      attachRovingFocus(tabs, { orientation: 'horizontal', selector: '[role="tab"]', loop: true, typeahead: true, signal: ac.signal });
      document.getElementById('t1').focus();
      const key = (el, k) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
      const rtl1d = [];
      key(document.activeElement, 'ArrowLeft');
      rtl1d.push(document.activeElement.id);
      key(document.activeElement, 'ArrowRight');
      rtl1d.push(document.activeElement.id);
      key(document.activeElement, 'ArrowRight'); // wraps to t4
      rtl1d.push(document.activeElement.id);
      key(document.activeElement, 'Home');
      rtl1d.push(document.activeElement.id);
      key(document.activeElement, 'g');
      const typeaheadHit = document.activeElement.id;
      const typeaheadActive = isRovingTypeaheadActive(document.activeElement);

      // Verify nested editable <input> inside roving container keeps ArrowLeft/Right/Home/End caret ownership,
      // and drivables inside a 'confirm' scope are excluded from enumerate/inspectRef/act.
      const fin = document.createElement('input');
      fin.id = 'roving-filter';
      tabs.appendChild(fin);
      fin.focus();
      key(fin, 'ArrowRight');
      key(fin, 'Home');
      if (document.activeElement !== fin) throw new Error('roving focus stole arrow/home from nested input');
      fin.remove();
      const { createDrivableRegistry } = window.__M1B.drivable;
      const { pushFocusScope } = window.__M1B.focus;
      const cDlg = document.createElement('dialog');
      cDlg.setAttribute('open', '');
      cDlg.innerHTML = '<button id="cok">Confirm</button>';
      document.body.appendChild(cDlg);
      const cac = new AbortController();
      const creg = createDrivableRegistry();
      pushFocusScope(cDlg, { layer: 'confirm', trap: true, modal: true, signal: cac.signal });
      const ch = creg.attachDrivable(cDlg.querySelector('#cok'), { kind: 'btn', label: 'Confirm', state: () => ({}) }, { signal: cac.signal });
      if (creg.enumerate().length !== 0 || creg.inspectRef(ch.ref) !== null) throw new Error('confirm drivable leaked');
      cac.abort();
      cDlg.remove();

      // RTL 2D grid: ArrowLeft moves col 0 -> col 1, ArrowDown moves row 0 -> row 1, ArrowRight moves col 1 -> col 0.
      const grid = document.getElementById('grid');
      attachRovingFocus(grid, { orientation: 'grid', selector: '[role="gridcell"]', loop: false, signal: ac.signal });
      document.getElementById('g00').focus();
      const rtlGrid = [];
      key(document.activeElement, 'ArrowLeft');
      rtlGrid.push(document.activeElement.id);
      key(document.activeElement, 'ArrowDown');
      rtlGrid.push(document.activeElement.id);
      key(document.activeElement, 'ArrowRight');
      rtlGrid.push(document.activeElement.id);

      // Safe work rect + WCAG 2.4.11 non-obscuration (logical --imp-reserve-* in RTL + --imp-inset-kb + sticky header).
      const de = document.documentElement;
      de.setAttribute('dir', 'rtl');
      de.style.setProperty('--imp-reserve-top', '40px');
      de.style.setProperty('--imp-reserve-bottom', '90px');
      de.style.setProperty('--imp-inset-kb', '60px');
      de.style.setProperty('--imp-reserve-start', '56px'); // right edge in RTL
      de.style.setProperty('--imp-reserve-end', '12px');   // left edge in RTL
      const safe = getSafeWorkRect(document);

      // Scroll bottom-occluded item-25 clear of bottom reserve (90 + 60 = 150px -> safe.bottom = 650).
      const b25 = document.getElementById('item-25');
      ensureFocusVisible(b25);
      const r25 = b25.getBoundingClientRect();
      const clearedReserveBottom = r25.bottom <= safe.bottom + 0.5 && r25.top >= safe.top - 0.5;

      // Scroll upward so item-2 clears BOTH --imp-reserve-top and the 48px sticky header inside #scroller.
      const scroller = document.getElementById('scroller');
      scroller.scrollTop = 100;
      const b2 = document.getElementById('item-2');
      ensureFocusVisible(b2);
      const r2 = b2.getBoundingClientRect();
      const sh = document.getElementById('stickyHdr').getBoundingClientRect();
      const clearedStickyTop = r2.top >= Math.max(safe.top, sh.bottom) - 0.5;

      // Nested L1 + L2 [data-imp-sticky-head] stack: ensureFocusVisible clears BOTH stacked headers.
      const nestedSc = document.createElement('div');
      nestedSc.style.cssText = 'position:fixed;inset:0;overflow-y:auto;background:#fff;';
      const l1 = document.createElement('section');
      const l1h = document.createElement('div');
      l1h.setAttribute('data-imp-sticky-head', '1');
      l1h.style.cssText = 'position:sticky;top:0;height:36px;background:#ddd;';
      l1h.textContent = 'L1';
      const l2 = document.createElement('div');
      const l2h = document.createElement('div');
      l2h.setAttribute('data-imp-sticky-head', '1');
      l2h.style.cssText = 'position:sticky;top:36px;height:32px;background:#eee;';
      l2h.textContent = 'L2';
      l2.appendChild(l2h);
      for (let i = 0; i < 30; i++) {
        const btn = document.createElement('button');
        btn.id = 'nitem-' + i;
        btn.style.cssText = 'display:block;width:200px;height:40px;';
        btn.textContent = 'Nested ' + i;
        l2.appendChild(btn);
      }
      l1.append(l1h, l2);
      nestedSc.appendChild(l1);
      app.appendChild(nestedSc);
      nestedSc.scrollTop = 180;
      const nb2 = document.getElementById('nitem-2');
      ensureFocusVisible(nb2);
      const nr2 = nb2.getBoundingClientRect();
      const n1r = l1h.getBoundingClientRect();
      const n2r = l2h.getBoundingClientRect();
      const clearedNestedSticky = nr2.top >= Math.max(safe.top, n1r.bottom, n2r.bottom) - 0.5;
      nestedSc.remove();

      de.removeAttribute('dir');
      de.style.cssText = '';
      ac.abort();
      resetFocusState();
      return {
        rtl1d, typeaheadHit, typeaheadActive, rtlGrid,
        safeRect: { left: safe.left, top: safe.top, right: safe.right, bottom: safe.bottom },
        clearedStickyTop, clearedReserveBottom, clearedNestedSticky,
      };
    })()`);

    assert.deepEqual(r.rtl1d, ['t3', 't1', 't4', 't1']);
    assert.equal(r.typeaheadHit, 't4');
    assert.equal(r.typeaheadActive, true);
    assert.deepEqual(r.rtlGrid, ['g01', 'g11', 'g10']);
    assert.deepEqual(r.safeRect, { left: 12, top: 40, right: 1224, bottom: 650 });
    assert.equal(r.clearedReserveBottom, true);
    assert.equal(r.clearedStickyTop, true);
    assert.equal((r as { clearedNestedSticky?: boolean }).clearedNestedSticky, true);
  });

  it('wires key + hydra 600ms coalesce + doors + 5-trigger dispatch + data-anchor-owner + E_HUMAN_ACTIVE + drivable with 0 leaked listeners', async () => {
    const r = await cdp!.eval<{
      baseline: number;
      duringActive: number;
      afterAbort: number;
      leaked: string[];
      anchorDispatched: string;
      hydraUndoCount: number;
      widthAfterHydraUndo: number;
      pointerLockCode: string;
      imeLockCode: string;
      typingLockCode: string;
      staleCode: string;
      staleFreshEpoch: number;
      taintCode: string;
      modalScopedKeys: string[];
      afterAgentUndoCount: number;
      humanUndoStillIntact: boolean;
      doubleSealCode: string;
    }>(`(async () => {
      const { createConfirmSeal, createUndoStack, clampTaintedManifest } = window.__M1B.doors;
      const { pushFocusScope, resetFocusState } = window.__M1B.focus;
      const { createKeyEngine } = window.__M1B.key;
      const { createDispatcher } = window.__M1B.dispatch;
      const { createDrivableRegistry } = window.__M1B.drivable;

      const app = document.getElementById('app');
      app.innerHTML = [
        '<div id="pA" data-pane-id="pane-A" tabindex="0">',
        '  <button id="menuBtn">Menu</button>',
        '  <input id="editor" type="text">',
        '  <div id="vlist" tabindex="0"></div>',
        '</div>',
        '<div id="menuPop" popover="manual" data-anchor-owner="menuBtn"><button id="mi">Run</button></div>',
        '<dialog id="modal"><div id="mcard" tabindex="0">Modal Card</div></dialog>',
      ].join('');

      resetFocusState();
      const baseline = window.__LEAK_AUDIT.count();
      const rootAc = new AbortController();

      // Sealed one-shot ConfirmGate check.
      const seal = createConfirmSeal();
      seal.seal(async () => true);
      let doubleSealCode = '';
      try { seal.seal(async () => false); } catch (e) { doubleSealCode = e.code || ''; }

      const undoStack = createUndoStack();
      const disp = createDispatcher({ confirmSeal: seal, undoStack });
      disp.observeHumanActivity(document, rootAc.signal);
      const reg = createDrivableRegistry(disp);

      // Register pane-scoped command + layout.resize for hydra coalescing.
      let paneWidth = 300;
      const pA = document.getElementById('pA');
      disp.registerCommand(pA, {
        id: 'pane.rename', title: 'Rename', description: 'Rename pane', door: 'two-way', capabilities: ['ui.layout'],
        run: (args) => ({ value: 'pane-A:' + args.name, undo: () => {} }),
      }, rootAc.signal);
      disp.registerCommand(pA, {
        id: 'layout.resize', title: 'Resize', description: 'Resize pane', door: 'two-way', capabilities: ['ui.layout'],
        run: (args) => {
          const prev = paneWidth;
          const next = paneWidth + Number(args.px || 0);
          paneWidth = next;
          return { value: next, undo: () => { paneWidth = prev; }, redo: () => { paneWidth = next; } };
        },
      }, rootAc.signal);

      // Dispatch from inside Top-Layer popover walks data-anchor-owner -> menuBtn -> #pA.
      const menuPop = document.getElementById('menuPop');
      menuPop.showPopover();
      const anchorRes = await disp.dispatch('pane.rename', { name: 'Main' }, {
        source: 'pointer', target: document.getElementById('mi'),
      });
      menuPop.hidePopover();
      const anchorDispatched = anchorRes.ok ? anchorRes.value : anchorRes.code;

      // Key engine + Mod+k r hydra: 3 rapid 'l' steps within 600ms coalesce into ONE undo entry.
      const eng = createKeyEngine({
        platform: 'other',
        preset: 'standard',
        signal: rootAc.signal,
        getDoor: (id, t) => disp.getDoor(id, t),
        onDispatch: (req) => {
          void disp.dispatch(req.command, req.args, {
            source: 'keyboard', target: req.target, paneId: req.paneId,
            ...(req.coalesceKey ? { coalesceKey: req.coalesceKey } : {}),
            ...(req.coalesceWindowMs !== undefined ? { coalesceWindowMs: req.coalesceWindowMs } : {}),
          });
        },
      });
      pA.focus();
      pA.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, bubbles: true, cancelable: true }));
      pA.dispatchEvent(new KeyboardEvent('keydown', { key: 'r', code: 'KeyR', bubbles: true, cancelable: true }));
      for (let i = 0; i < 3; i++) {
        pA.dispatchEvent(new KeyboardEvent('keydown', { key: 'l', code: 'KeyL', bubbles: true, cancelable: true }));
      }
      pA.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
      await new Promise((res) => setTimeout(res, 10));
      // 1 entry from pane.rename + 1 coalesced entry from 3 hydra steps = 2 total.
      const hydraUndoCount = undoStack.humanEntries().length;
      await undoStack.undo();
      const widthAfterHydraUndo = paneWidth;

      // Drivable virtualized list + active-scope enumeration + expectEpoch + taint + agent batch undo.
      const agentPicked = [];
      let isTainted = false;
      const vlist = document.getElementById('vlist');
      const handle = reg.attachDrivable(vlist, {
        kind: 'list',
        key: 'list:rows',
        label: 'Rows',
        tainted: () => isTainted,
        state: () => ({ count: 10000, picked: [...agentPicked] }),
        commands: [{
          id: 'list.pick', title: 'Pick', description: 'Pick row', door: 'two-way', capabilities: ['ui.select'],
          run: (args) => {
            agentPicked.push(args.itemKey);
            return { value: args.itemKey, undo: () => { agentPicked.pop(); } };
          },
        }],
      }, { signal: rootAc.signal });

      const agentCaller = {
        source: 'webmcp',
        manifest: clampTaintedManifest({ capabilities: ['ui.read', 'ui.select', 'ui.layout'] }),
        batchId: 'agent-turn-9',
      };

      const okPick = await reg.act({ key: 'list:rows', itemKey: 'virt-9999', command: 'list.pick', expectEpoch: 1 }, agentCaller);
      if (!okPick.ok) throw new Error('expected okPick: ' + JSON.stringify(okPick));

      handle.bumpEpoch();
      const staleRes = await reg.act({ ref: handle.ref, itemKey: 'virt-1', command: 'list.pick', expectEpoch: 1 }, agentCaller);
      const staleCode = !staleRes.ok ? staleRes.code : 'OK';
      const staleFreshEpoch = !staleRes.ok && staleRes.snapshot ? staleRes.snapshot.stateEpoch : -1;

      isTainted = true;
      const taintRes = await reg.act({ ref: handle.ref, itemKey: 'virt-1', command: 'list.pick', expectEpoch: 2 }, agentCaller);
      const taintCode = !taintRes.ok ? taintRes.code : 'OK';
      isTainted = false;

      // Real DOM E_HUMAN_ACTIVE locks: pointerdown, compositionstart, and editable keydown.
      const editor = document.getElementById('editor');
      vlist.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, bubbles: true }));
      const pRes = await reg.act({ ref: handle.ref, itemKey: 'virt-2', command: 'list.pick', expectEpoch: 2 }, agentCaller);
      vlist.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, bubbles: true }));

      editor.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      const cRes = await reg.act({ ref: handle.ref, itemKey: 'virt-2', command: 'list.pick', expectEpoch: 2 }, agentCaller);
      editor.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));

      editor.focus();
      editor.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
      const tRes = await reg.act({ ref: handle.ref, itemKey: 'virt-2', command: 'list.pick', expectEpoch: 2 }, agentCaller);

      // Modal scope restricts enumerate() to active modal subtree only.
      const modalAc = new AbortController();
      const modal = document.getElementById('modal');
      modal.setAttribute('open', '');
      reg.attachDrivable(document.getElementById('mcard'), {
        kind: 'card', key: 'modal:card', label: 'Modal Card', state: () => ({ open: true }),
      }, { signal: modalAc.signal });
      pushFocusScope(modal, { layer: 'modal', trap: true, modal: true, onDismiss: () => modalAc.abort(), signal: modalAc.signal });
      const modalScopedKeys = reg.enumerate().map((n) => n.key);
      const duringActive = window.__LEAK_AUDIT.count();
      modalAc.abort();

      // Agent batch undo rolls back virt-9999 without touching human pane.rename undo entry!
      await undoStack.undoAgentBatch('agent-turn-9');
      const afterAgentUndoCount = agentPicked.length;
      const humanUndoStillIntact = undoStack.humanEntries().length === 1 && undoStack.humanEntries()[0].commandId === 'pane.rename';

      // Abort root controller: EVERY listener across key, focus, dispatch, and drivable must drop to baseline (0 leaks).
      rootAc.abort();
      const afterAbort = window.__LEAK_AUDIT.count();
      const leaked = window.__LEAK_AUDIT.dump();
      return {
        baseline, duringActive, afterAbort, leaked,
        anchorDispatched, hydraUndoCount, widthAfterHydraUndo,
        pointerLockCode: !pRes.ok ? pRes.code : 'OK',
        imeLockCode: !cRes.ok ? cRes.code : 'OK',
        typingLockCode: !tRes.ok ? tRes.code : 'OK',
        staleCode, staleFreshEpoch, taintCode, modalScopedKeys,
        afterAgentUndoCount, humanUndoStillIntact, doubleSealCode,
      };
    })()`);

    assert.equal(r.doubleSealCode, 'E_CONFIRM_SEALED');
    assert.equal(r.anchorDispatched, 'pane-A:Main');
    assert.equal(r.hydraUndoCount, 2);
    assert.equal(r.widthAfterHydraUndo, 300);
    assert.equal(r.pointerLockCode, 'E_HUMAN_ACTIVE');
    assert.equal(r.imeLockCode, 'E_HUMAN_ACTIVE');
    assert.equal(r.typingLockCode, 'E_HUMAN_ACTIVE');
    assert.equal(r.staleCode, 'E_STALE_TARGET');
    assert.equal(r.staleFreshEpoch, 2);
    assert.equal(r.taintCode, 'E_TAINT_BLOCKED');
    assert.deepEqual(r.modalScopedKeys, ['modal:card']);
    assert.equal(r.afterAgentUndoCount, 0);
    assert.equal(r.humanUndoStillIntact, true);
    assert.ok(r.duringActive > r.baseline, 'expected tracked active listeners while mounted');
    assert.equal(r.afterAbort, r.baseline, `leaked listeners after abort: ${JSON.stringify(r.leaked)}`);
  });
});
