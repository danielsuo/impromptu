/**
 * Real headless Chrome CDP Tier-A craft, 100k 60fps virtualization, glide() reversal,
 * a11y/WCAG AA+AAA, RTL, forced-colors, reduced-motion, coarse-pointer, WebMCP expectEpoch,
 * and zero-leak suite for M3 Lane C Flagship Exemplars `<imp-tabs>` & `<imp-table>`.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`.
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

const MIME: Record<string, string> = {
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
};

const INDEX_HTML = `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light" data-density="comfortable" data-contrast="normal">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M3-C Tabs &amp; Table CDP</title>
<link rel="stylesheet" href="/dist/theme.css">
<link rel="stylesheet" href="/theme/themes/warm-paper.css">
<link rel="stylesheet" href="/theme/themes/terminal.css">
<link rel="stylesheet" href="/components/tabs.css">
<link rel="stylesheet" href="/components/table.css">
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
    for (const [id, e] of live.entries()) {
      if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
        live.delete(id);
        return origRem.call(this, type, e.wrapped || fn, opts);
      }
    }
    return origRem.call(this, type, fn, opts);
  };

  const OrigRO = window.ResizeObserver;
  let activeRO = 0;
  window.ResizeObserver = class TrackedRO extends OrigRO {
    constructor(cb) { super(cb); this.__obs = 0; }
    observe(t, o) { if (this.__obs === 0) activeRO++; this.__obs++; return super.observe(t, o); }
    unobserve(t) { if (this.__obs > 0 && --this.__obs === 0) activeRO--; return super.unobserve(t); }
    disconnect() { if (this.__obs > 0) { activeRO--; this.__obs = 0; } return super.disconnect(); }
  };

  const origRaf = window.requestAnimationFrame.bind(window);
  const origCaf = window.cancelAnimationFrame.bind(window);
  const liveRaf = new Set();
  window.requestAnimationFrame = (cb) => {
    const id = origRaf((ts) => { liveRaf.delete(id); cb(ts); });
    liveRaf.add(id);
    return id;
  };
  window.cancelAnimationFrame = (id) => { liveRaf.delete(id); origCaf(id); };

  window.__AUDIT = {
    listeners() {
      let n = 0;
      for (const e of live.values()) if (!(e.t instanceof AbortSignal)) n++;
      return n;
    },
    dumpListeners() {
      const out = [];
      for (const e of live.values()) {
        if (!(e.t instanceof AbortSignal)) {
          out.push((e.t === window ? 'window' : e.t === document ? 'document' : (e.t.tagName || 'target')) + ':' + e.type);
        }
      }
      return out;
    },
    observers: () => activeRO,
    rafs: () => liveRaf.size,
    anims: () => document.getAnimations().length,
  };
})();
</script>
</head>
<body style="margin:0;padding:16px;background-color:var(--imp-bg);color:var(--imp-fg)">
  <main id="stage" style="inline-size:960px;block-size:640px;position:relative"></main>
</body>
</html>`;

class CdpClient {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();

  private constructor(ws: WebSocket) {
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
    ws.addEventListener('close', () => {
      for (const p of this.pending.values()) p.rej(new Error('CDP socket closed'));
      this.pending.clear();
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', () => rej(new Error(`CDP connect failed: ${url}`)), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((res, rej) => {
      this.pending.set(id, { res, rej });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  async evalJson<T>(sessionId: string, body: string): Promise<T> {
    const r = await this.send('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    }, sessionId);
    const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (ex) throw new Error(ex.exception?.description ?? ex.text ?? 'Runtime.evaluate error');
    return (r['result'] as { value: T }).value;
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

function resolveServedFile(urlPath: string): string | null {
  if (urlPath.startsWith('/core/') && urlPath.endsWith('.js')) {
    return resolve(UI_DIR, 'core', 'dist', urlPath.slice('/core/'.length));
  }
  if (urlPath.startsWith('/components/') && urlPath.endsWith('.js')) {
    return resolve(UI_DIR, 'components', 'dist', urlPath.slice('/components/'.length));
  }
  if (urlPath.startsWith('/components/') && urlPath.endsWith('.css')) {
    return resolve(UI_DIR, 'components', urlPath.slice('/components/'.length));
  }
  if (urlPath === '/dist/theme.css') return resolve(UI_DIR, 'dist', 'theme.css');
  if (urlPath.startsWith('/theme/themes/') && urlPath.endsWith('.css')) {
    return resolve(UI_DIR, 'theme', 'themes', urlPath.slice('/theme/themes/'.length));
  }
  return null;
}

const CHROME_BIN = findChrome();
if (!CHROME_BIN && REQUIRE_CDP) {
  throw new Error('IMP_REQUIRE_CDP=1: headless Chrome not found (set IMP_CHROME_BIN)');
}

describe('M3-C Flagship Exemplars <imp-tabs> & <imp-table> (real headless Chrome CDP)', { skip: !CHROME_BIN }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let profileDir: string | null = null;
  let sid = '';
  const pageErrors: string[] = [];

  before(async () => {
    const tmpBase = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpBase, { recursive: true });
    profileDir = mkdtempSync(join(tmpBase, 'imp-m3c-cdp-'));

    server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (u.pathname === '/' || u.pathname === '/index.html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
        res.end(INDEX_HTML);
        return;
      }
      const file = resolveServedFile(u.pathname);
      if (file && file.startsWith(UI_DIR) && existsSync(file)) {
        const ext = file.slice(file.lastIndexOf('.'));
        res.writeHead(200, { 'content-type': MIME[ext] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(file));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const port = (server.address() as AddressInfo).port;

    chrome = spawn(CHROME_BIN!, [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      '--window-size=1280,900',
      '--remote-debugging-port=0',
      `--user-data-dir=${profileDir}`,
      'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome DevTools WS timeout: ${buf}`)), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited (${code}): ${buf}`)); });
    });

    cdp = await CdpClient.connect(wsUrl);
    const { targetId } = (await cdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    sid = ((await cdp.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string }).sessionId;
    await cdp.send('Page.enable', {}, sid);
    await cdp.send('Runtime.enable', {}, sid);
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 2, mobile: false }, sid);
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/` }, sid);
    for (let i = 0; i < 50; i++) {
      const ready = await cdp.evalJson<boolean>(sid, `return location.protocol === 'http:' && document.readyState === 'complete';`);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 20));
    }

    await cdp.evalJson(sid, `
      window.addEventListener('error', (e) => { (window.__ERRS ||= []).push(String(e.message)); });
      window.addEventListener('unhandledrejection', (e) => { (window.__ERRS ||= []).push(String(e.reason)); });
      await import('/components/tabs.js');
      await import('/components/table.js');
      window.__drivable = await import('/core/drivable.js');
      window.__doors = await import('/core/doors.js');
      window.__focus = await import('/core/focus.js');
    `);
  });

  after(async () => {
    try {
      if (cdp && sid) {
        const errs = await cdp.evalJson<string[]>(sid, `return window.__ERRS || [];`);
        pageErrors.push(...errs);
      }
    } catch { /* shutting down */ }
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((r) => chrome!.once('exit', () => r()));
      chrome.kill('SIGTERM');
      await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 3_000))]);
      if (chrome.exitCode === null) chrome.kill('SIGKILL');
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true });
    assert.deepEqual(pageErrors, [], 'zero uncaught browser errors expected');
    if (profileDir) assert.equal(existsSync(profileDir), false, 'zero leaked Chrome profile dir');
  });

  it('<imp-tabs>: ARIA linking, roving LTR/RTL/vertical, automatic/manual, 0-reparent keepAlive, removal, overflow & WebMCP undo', async () => {
    const res = await cdp!.evalJson<Record<string, unknown>>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const tabs = document.createElement('imp-tabs');
      tabs.setAttribute('aria-label', 'Workspace tabs');
      tabs.dataset.key = 'main-tabs';
      tabs.tabs = [
        { id: 'b', label: 'Metrics', badge: 1284 },
        { id: 'a', label: 'Overview', pinned: true },
        { id: 'c', label: 'Disabled', disabled: true },
        { id: 'd', label: 'Settings', closable: true },
      ];
      tabs.value = 'a';
      for (const id of ['a', 'b', 'c', 'd']) {
        const p = document.createElement('div');
        p.dataset.panel = id;
        p.style.cssText = 'block-size:80px;overflow:auto';
        const inp = document.createElement('input');
        inp.type = 'text';
        const tall = document.createElement('div');
        tall.style.blockSize = '300px';
        p.append(inp, tall);
        tabs.append(p);
      }
      stage.append(tabs);

      const btns = () => [...tabs.querySelectorAll('[role="tab"]')];
      const order = btns().map((b) => b.dataset.tabId);
      // ARIA contract
      const tabA = btns()[0];
      const panelA = tabs.querySelector('[data-panel="a"]');
      const ariaOk = tabA.getAttribute('aria-controls') === panelA.id
        && panelA.getAttribute('aria-labelledby') === tabA.id
        && panelA.getAttribute('role') === 'tabpanel'
        && tabA.getAttribute('aria-selected') === 'true'
        && tabA.tabIndex === 0
        && btns()[1].tabIndex === -1
        && btns()[2].getAttribute('aria-disabled') === 'true';

      // Pinned tab cannot close; badge has tabular-nums.
      const pinnedCloseBlocked = tabs.closeTab('a') === false && !btns()[0].parentElement.querySelector('[data-part="close"]');
      const badgeEl = btns()[1].querySelector('[data-part="badge"]');
      const badgeTabular = getComputedStyle(badgeEl).fontVariantNumeric.includes('tabular-nums');

      // 0-reparent keepAlive: input identity (===), value, and scrollTop survive A -> B -> A.
      const origInput = panelA.querySelector('input');
      origInput.value = 'unsaved draft 42';
      panelA.scrollTop = 95;
      let mutations = 0;
      const mo = new MutationObserver((recs) => { for (const r of recs) mutations += r.addedNodes.length + r.removedNodes.length; });
      mo.observe(tabs, { childList: true });
      const key = (el, k) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
      tabA.focus();
      key(tabA, 'ArrowRight'); // a -> b
      const afterRight = tabs.value;
      key(document.activeElement, 'ArrowRight'); // b -> skips disabled c -> d
      const afterSkipDisabled = tabs.value;
      key(document.activeElement, 'Home'); // d -> a
      const afterHome = tabs.value;
      mo.disconnect();
      const sameNode = panelA.querySelector('input') === origInput;
      const sameDraft = origInput.value === 'unsaved draft 42';
      const sameScroll = panelA.scrollTop === 95;

      // RTL flips ArrowLeft / ArrowRight automatically AND keeps indicator flush over the active tab anchor.
      tabs.setAttribute('dir', 'rtl');
      const rtlInd0 = tabs.querySelector('[data-part="indicator"]').getBoundingClientRect();
      const rtlAnc0 = btns()[0].parentElement.querySelector('[data-part="anchor"]').getBoundingClientRect();
      const rtlIndAligned = Math.abs(rtlInd0.left - rtlAnc0.left) <= 1.5 && Math.abs(rtlInd0.right - rtlAnc0.right) <= 1.5;
      btns()[0].focus();
      key(btns()[0], 'ArrowLeft'); // inline-end in RTL -> b
      const rtlLeft = tabs.value;
      tabs.removeAttribute('dir');

      // Vertical orientation + manual activation (ArrowDown focuses without changing value; Enter commits).
      tabs.orientation = 'vertical';
      tabs.activation = 'manual';
      tabs.value = 'a';
      btns()[0].focus();
      key(btns()[0], 'ArrowDown');
      const manualFocusOnly = tabs.value === 'a' && document.activeElement?.dataset?.tabId === 'b';
      document.activeElement.click();
      const manualActivated = tabs.value === 'b';

      // Dynamic removal of currently active tab moves selection + focus to adjacent enabled (skipping disabled c -> d).
      tabs.orientation = 'horizontal';
      tabs.activation = 'automatic';
      tabs.value = 'b';
      btns()[1].focus();
      tabs.tabs = tabs.tabs.filter((t) => t.id !== 'b');
      const afterRemoveVal = tabs.value;
      const afterRemoveFocus = document.activeElement?.dataset?.tabId;

      // Closable tab emits imp-close and falls back to 'a' (skipping disabled 'c').
      let closedId = '';
      tabs.addEventListener('imp-close', (e) => { closedId = e.detail.id; }, { once: true });
      tabs.closeTab('d');
      const afterCloseVal = tabs.value;

      // WebMCP attachDrivable (real source: 'webmcp'): omitted & stale expectEpoch -> E_STALE_TARGET, tabs.select + tabs.close (keepAlive=false) + undo.
      tabs.tabs = [{ id: 'a', label: 'A', badge: 4 }, { id: 'b', label: 'B', badge: 12, closable: true }, { id: 'e', label: 'E' }];
      tabs.value = 'a';
      // Fine-pointer geometry: close button never overlaps label/badge; gap & pill radius resolve from real ui/theme tokens.
      const bSlot = tabs.querySelector('[data-tab-id="b"]').parentElement;
      const bLabel = bSlot.querySelector('[data-part="label"]').getBoundingClientRect();
      const bBadgeEl = bSlot.querySelector('[data-part="badge"]');
      const bBadge = bBadgeEl.getBoundingClientRect();
      const bClose = bSlot.querySelector('[data-part="close"]').getBoundingClientRect();
      const indRadius = parseFloat(getComputedStyle(tabs.querySelector('[data-part="indicator"]')).borderTopLeftRadius);
      const badgeRadius = parseFloat(getComputedStyle(bBadgeEl).borderTopLeftRadius);
      const closeNonOverlap = bBadge.left >= bLabel.right + 2 && bClose.left >= bBadge.right + 1 && indRadius >= 100 && badgeRadius >= 100;

      const reg = window.__drivable.defaultDrivableRegistry;
      const caller = { source: 'webmcp', manifest: window.__doors.FIRST_PARTY_MANIFEST };
      const snap0 = reg.enumerate().find((n) => n.key === 'main-tabs');
      const noEpoch = await reg.act({ key: 'main-tabs', command: 'tabs.select', args: { id: 'e' } }, caller);
      const inv = await reg.act({ key: 'main-tabs', command: 'tabs.select', args: { id: 'e' }, expectEpoch: snap0.stateEpoch }, caller);
      const afterMcp = tabs.value;
      const stale = await reg.act({ key: 'main-tabs', command: 'tabs.select', args: { id: 'b' }, expectEpoch: snap0.stateEpoch }, caller);
      const undoBatch = await window.__doors.defaultUndoStack.undoAgentBatch();
      const undoOk = undoBatch?.source === 'webmcp' && undoBatch.entries[0]?.commandId === 'tabs.select';
      const afterUndo = tabs.value;

      // keepAlive=false: tabs.close removes parked Comment node and undoAgentBatch() restores the panel intact.
      tabs.keepAlive = false;
      const commentsBefore = [...tabs.childNodes].filter((n) => n.nodeType === Node.COMMENT_NODE).length;
      const snapC = reg.enumerate().find((n) => n.key === 'main-tabs');
      const closeAct = await reg.act({ key: 'main-tabs', command: 'tabs.close', args: { id: 'b' }, expectEpoch: snapC.stateEpoch }, caller);
      const commentsAfterClose = [...tabs.childNodes].filter((n) => n.nodeType === Node.COMMENT_NODE).length;
      await window.__doors.defaultUndoStack.undoAgentBatch();
      tabs.value = 'b';
      const closeUndoPanelOk = closeAct.ok && commentsAfterClose === commentsBefore - 1 && Boolean(tabs.querySelector('[data-panel="b"]'));
      tabs.keepAlive = true;

      // Disabled-first assignment + empty disabled tabs.select rejection + manual-focus preservation on set tabs.
      const disTabs = document.createElement('imp-tabs');
      disTabs.dataset.key = 'dis-tabs';
      disTabs.disabled = true;
      stage.append(disTabs);
      const snapD = reg.enumerate().find((n) => n.key === 'dis-tabs');
      const emptyDisReject = !(await reg.act({ key: 'dis-tabs', command: 'tabs.select', args: { id: 'x' }, expectEpoch: snapD.stateEpoch }, caller)).ok;
      disTabs.tabs = [{ id: 'x', label: 'X' }, { id: 'y', label: 'Y' }];
      const valWhileDis = disTabs.value;
      disTabs.disabled = false;
      const disabledReenableOk = emptyDisReject && valWhileDis === '' && disTabs.value === 'x';
      disTabs.activation = 'manual';
      disTabs.querySelector('[data-tab-id="x"]').focus();
      key(document.activeElement, 'ArrowRight');
      disTabs.tabs = [{ id: 'x', label: 'X' }, { id: 'y', label: 'Y (updated)' }, { id: 'z', label: 'Z' }];
      const manualSetTabsFocusOk = disTabs.value === 'x' && document.activeElement?.dataset?.tabId === 'y';
      disTabs.remove();

      // Horizontal overflow scroll does not clip focus ring (including dense --imp-density: 0.8) and scrolls distant tab into view.
      const ov = document.createElement('imp-tabs');
      ov.style.cssText = 'inline-size:280px;--imp-density:0.8';
      ov.tabs = Array.from({ length: 12 }, (_, i) => ({ id: 't' + i, label: 'Section ' + (i + 1) }));
      ov.value = 't0';
      stage.append(ov);
      const ovList = ov.querySelector('[role="tablist"]');
      const firstBtn = ov.querySelector('[role="tab"]');
      firstBtn.focus();
      key(firstBtn, 'End');
      const lastBtn = ov.querySelector('[data-tab-id="t11"]');
      const lr = ovList.getBoundingClientRect(), br = lastBtn.getBoundingClientRect();
      const overflowScrolled = ovList.scrollLeft > 0 && br.right <= lr.right + 1 && br.left >= lr.left - 1;
      const focusUnclipped = br.top - lr.top >= 3.9 && lr.bottom - br.bottom >= 3.9;

      ov.remove();
      tabs.remove();
      return {
        order, ariaOk, pinnedCloseBlocked, badgeTabular, closeNonOverlap, mutations,
        afterRight, afterSkipDisabled, afterHome, sameNode, sameDraft, sameScroll,
        rtlIndAligned, rtlLeft, manualFocusOnly, manualActivated, afterRemoveVal, afterRemoveFocus,
        closedId, afterCloseVal, noEpochCode: !noEpoch.ok ? noEpoch.code : null,
        invOk: inv.ok, afterMcp, staleCode: !stale.ok ? stale.code : null,
        undoOk, afterUndo, closeUndoPanelOk, disabledReenableOk, manualSetTabsFocusOk,
        overflowScrolled, focusUnclipped,
      };
    `);

    assert.deepEqual(res['order'], ['a', 'b', 'c', 'd']);
    assert.equal(res['ariaOk'], true);
    assert.equal(res['pinnedCloseBlocked'], true);
    assert.equal(res['badgeTabular'], true);
    assert.equal(res['closeNonOverlap'], true);
    assert.equal(res['mutations'], 0, '0 DOM reparents across keepAlive tab switches');
    assert.equal(res['afterRight'], 'b');
    assert.equal(res['afterSkipDisabled'], 'd');
    assert.equal(res['afterHome'], 'a');
    assert.equal(res['sameNode'], true);
    assert.equal(res['sameDraft'], true);
    assert.equal(res['sameScroll'], true);
    assert.equal(res['rtlIndAligned'], true);
    assert.equal(res['rtlLeft'], 'b');
    assert.equal(res['manualFocusOnly'], true);
    assert.equal(res['manualActivated'], true);
    assert.equal(res['afterRemoveVal'], 'd');
    assert.equal(res['afterRemoveFocus'], 'd');
    assert.equal(res['closedId'], 'd');
    assert.equal(res['afterCloseVal'], 'a');
    assert.equal(res['noEpochCode'], 'E_STALE_TARGET');
    assert.equal(res['invOk'], true);
    assert.equal(res['afterMcp'], 'e');
    assert.equal(res['staleCode'], 'E_STALE_TARGET');
    assert.equal(res['undoOk'], true);
    assert.equal(res['afterUndo'], 'a');
    assert.equal(res['closeUndoPanelOk'], true);
    assert.equal(res['disabledReenableOk'], true);
    assert.equal(res['manualSetTabsFocusOk'], true);
    assert.equal(res['overflowScrolled'], true);
    assert.equal(res['focusUnclipped'], true);
  });

  it('<imp-tabs>: glide() C0-continuous 50% mid-flight reversal (<= 2px delta) & instant under prefers-reduced-motion', async () => {
    const motion = await cdp!.evalJson<{ lineDelta: number; pillDelta: number; transformOnly: boolean; settledDelta: number }>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const measureReversal = async (variant) => {
        const tabs = document.createElement('imp-tabs');
        tabs.variant = variant;
        tabs.tabs = [
          { id: 'a', label: 'Overview' },
          { id: 'b', label: 'Performance Metrics' },
          { id: 'c', label: 'Logs' },
        ];
        tabs.value = 'a';
        stage.append(tabs);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const ind = tabs.querySelector('[data-part="indicator"]');
        const baseX = ind.style.getPropertyValue('--_ind-x');
        tabs.value = 'b';
        const anim1 = ind.getAnimations()[0];
        if (!anim1) throw new Error('expected glide WAAPI animation');
        anim1.pause();
        const dur1 = Number(anim1.effect.getComputedTiming().duration);
        anim1.currentTime = dur1 * 0.5;
        const midBefore = ind.getBoundingClientRect();
        // Interrupt mid-glide A -> B -> C at 50% progress!
        tabs.value = 'c';
        const anim2 = ind.getAnimations()[0];
        if (!anim2) throw new Error('expected reversed glide WAAPI animation');
        anim2.pause();
        anim2.currentTime = 0;
        const midAfter = ind.getBoundingClientRect();
        const transformOnly = ind.style.getPropertyValue('--_ind-x') === baseX;
        const delta = Math.max(Math.abs(midAfter.left - midBefore.left), Math.abs(midAfter.width - midBefore.width));
        anim2.finish();
        const endRect = ind.getBoundingClientRect();
        const tabCRect = tabs.querySelector('[data-tab-id="c"]').getBoundingClientRect();
        const settledDelta = Math.max(Math.abs(endRect.left - tabCRect.left), Math.abs(endRect.width - tabCRect.width));
        tabs.remove();
        return { delta, transformOnly, settledDelta };
      };
      const line = await measureReversal('line');
      const pill = await measureReversal('pill');
      return {
        lineDelta: line.delta,
        pillDelta: pill.delta,
        transformOnly: line.transformOnly && pill.transformOnly,
        settledDelta: Math.max(line.settledDelta, pill.settledDelta),
      };
    `);

    assert.ok(motion.lineDelta <= 2, `line glide 50% reversal jump ${motion.lineDelta}px > 2px`);
    assert.ok(motion.pillDelta <= 2, `pill glide 50% reversal jump ${motion.pillDelta}px > 2px`);
    assert.equal(motion.transformOnly, true, 'glide must animate transform/scale only without layout writes');
    assert.ok(motion.settledDelta <= 1, `settled indicator misaligned by ${motion.settledDelta}px`);

    // Emulate prefers-reduced-motion: reduce -> 0 running animations, instant snap to target tab.
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] }, sid);
    try {
      const reduced = await cdp!.evalJson<{ anims: number; delta: number }>(sid, `
        const stage = document.getElementById('stage');
        const tabs = document.createElement('imp-tabs');
        tabs.tabs = [{ id: 'a', label: 'Alpha' }, { id: 'b', label: 'Beta' }, { id: 'c', label: 'Gamma' }];
        tabs.value = 'a';
        stage.append(tabs);
        tabs.value = 'c';
        const ind = tabs.querySelector('[data-part="indicator"]');
        const anims = ind.getAnimations().length;
        const ir = ind.getBoundingClientRect();
        const cr = tabs.querySelector('[data-tab-id="c"]').getBoundingClientRect();
        const delta = Math.max(Math.abs(ir.left - cr.left), Math.abs(ir.width - cr.width));
        tabs.remove();
        return { anims, delta };
      `);
      assert.equal(reduced.anims, 0);
      assert.ok(reduced.delta <= 1, `reduced-motion snap delta ${reduced.delta}px > 1px`);
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] }, sid);
    }
  });

  it('<imp-table>: 100,000-row virtualization (< 120 DOM rows, 30-step p95 <= 16.6ms), Fenwick variable height, anchor fidelity & 0/1/loading/error states', async () => {
    const perf = await cdp!.evalJson<{
      domTop: number; domMid: number; domBot: number;
      midVisible: boolean; botVisible: boolean;
      ariaRowCount: string; ariaColCount: string; botRowIndex: string;
      p50Ms: number; p95Ms: number; maxMs: number;
      varDelta: number; anchorPreserved: boolean; focusAfterSort: string | null;
      emptyOk: boolean; slotEmptyOk: boolean; oneRowOk: boolean; loadingOk: boolean; errorOk: boolean;
    }>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const N = 100_000;
      const rows = new Array(N);
      for (let i = 0; i < N; i++) {
        rows[i] = { id: 'r' + i, name: 'Row ' + i, score: (i * 31) % 1000, bytes: (i % 512) * 1024, tag: i % 2 ? 'even' : 'odd' };
      }
      const tbl = document.createElement('imp-table');
      tbl.setAttribute('aria-label', '100k table');
      tbl.style.cssText = 'inline-size:860px;block-size:400px';
      tbl.columns = [
        { id: 'name', header: 'Name', width: 180, pin: 'start', sortable: true },
        { id: 'score', header: 'Score', width: 140, format: 'number', sortable: true },
        { id: 'bytes', header: 'Size', width: 150, format: 'iec', sortable: true },
        { id: 'tag', header: 'Tag', width: 'flex', sortable: true },
      ];
      tbl.rows = rows;
      stage.append(tbl);

      const vp = tbl.querySelector('[data-part="viewport"]');
      const countRows = () => tbl.querySelectorAll('[data-part="row"]').length;
      const domTop = countRows();

      tbl.scrollToRow('r50000', 'center');
      const domMid = countRows();
      const midVisible = Boolean(tbl.querySelector('[data-item-key="r50000"]'));

      tbl.scrollToRow('r99999', 'end');
      const domBot = countRows();
      const botEl = tbl.querySelector('[data-item-key="r99999"]');
      const botVisible = Boolean(botEl);
      const botRowIndex = botEl ? botEl.getAttribute('aria-rowindex') : '';

      // 30 consecutive scroll steps across the 100k range; measure sync update + layout time per step.
      const samples = [];
      const maxTop = vp.scrollHeight - vp.clientHeight;
      for (let step = 1; step <= 30; step++) {
        const target = Math.floor((maxTop * step) / 30);
        const t0 = performance.now();
        vp.scrollTop = target;
        vp.dispatchEvent(new Event('scroll'));
        // Force layout read of mounted virtual rows.
        void vp.getBoundingClientRect();
        const n = countRows();
        if (n >= 120) throw new Error('DOM row explosion at step ' + step + ': ' + n);
        samples.push(performance.now() - t0);
      }
      samples.sort((a, b) => a - b);
      const p50Ms = samples[Math.floor(samples.length * 0.5)];
      const p95Ms = samples[Math.min(samples.length - 1, Math.ceil(samples.length * 0.95) - 1)];
      const maxMs = samples[samples.length - 1];
      const ariaRowCount = vp.getAttribute('aria-rowcount');
      const ariaColCount = vp.getAttribute('aria-colcount');

      // Variable height (Fenwick) + near-tail large prepend + row-height growth scroll-anchor (all exceeding prior maxScrollTop).
      const small = Array.from({ length: 500 }, (_, i) => ({ id: 'k' + i, name: 'Item ' + i, score: 500 - i, bytes: i * 64, tag: 'g' }));
      tbl.rows = small;
      const hdrEl = tbl.querySelector('[data-part="header"]');
      const rowOffset = (k) => {
        const el = tbl.querySelector('[data-item-key="' + k + '"]');
        return el ? el.getBoundingClientRect().top - hdrEl.getBoundingClientRect().bottom : Number.NaN;
      };
      tbl.scrollToRow('k485', 'start');
      const off0 = rowOffset('k485');
      const varDelta = tbl.measureRow('k480', 94); // +60px above k485 while already near maxScrollTop
      const offAfterMeasure = rowOffset('k485');
      const oldMaxScroll = vp.scrollHeight - vp.clientHeight;
      const prepended = [
        ...Array.from({ length: 100 }, (_, i) => ({ id: 'pre' + i, name: 'Pre ' + i, score: 9999, bytes: 0, tag: 'p' })),
        ...small,
      ];
      tbl.rows = prepended;
      const offAfterPrepend = rowOffset('k485');
      const anchorPastOldMax = vp.scrollTop > oldMaxScroll + 3000;
      tbl.rowHeight = 56;
      const offAfterGrow = rowOffset('k485');
      tbl.rowHeight = undefined;
      // Also verify bottom-clamped k495 stays pixel-locked across another 50-row prepend.
      tbl.scrollToRow('k495', 'end');
      const tailOff0 = rowOffset('k495');
      tbl.rows = [
        ...Array.from({ length: 50 }, (_, i) => ({ id: 'pre2_' + i, name: 'Pre2 ' + i, score: 9999, bytes: 0, tag: 'p' })),
        ...prepended,
      ];
      const tailOff1 = rowOffset('k495');
      const anchorPreserved = anchorPastOldMax
        && Math.abs(offAfterMeasure - off0) <= 1
        && Math.abs(offAfterPrepend - off0) <= 1
        && Math.abs(offAfterGrow - off0) <= 1
        && Math.abs(tailOff1 - tailOff0) <= 1;

      // Focus k490 cell, sort by score asc -> focused itemKey remains k490 and in DOM.
      const k490Cell = tbl.querySelector('[data-item-key="k490"] [role="gridcell"]');
      k490Cell.click();
      k490Cell.focus();
      tbl.sort = [{ id: 'score', dir: 'asc' }];
      const focusAfterSort = tbl.focusedItemKey === 'k490' && tbl.querySelector('[data-item-key="k490"]')
        ? document.activeElement?.closest('[data-part="row"]')?.dataset?.itemKey ?? null
        : null;

      // 0 rows (default & custom slot), 1 row, loading, error.
      tbl.sort = [];
      tbl.rows = [];
      const st = tbl.querySelector('[data-part="status"]');
      const emptyOk = !st.hidden && st.textContent === 'No rows' && countRows() === 0 && !Number.isNaN(vp.scrollHeight);

      const customEmpty = document.createElement('div');
      customEmpty.dataset.slot = 'empty';
      customEmpty.textContent = 'Nothing matching filter';
      tbl.append(customEmpty);
      tbl.emptyLabel = 'No rows';
      tbl.rows = [];
      const slotEmptyOk = !customEmpty.hidden && st.hidden;
      customEmpty.remove();

      tbl.rows = [{ id: 'solo', name: 'Only', score: 1, bytes: 1024, tag: 'ok' }];
      const soloRow = tbl.querySelector('[data-item-key="solo"]');
      const oneRowOk = countRows() === 1 && soloRow?.getAttribute('aria-rowindex') === '2' && vp.getAttribute('aria-rowcount') === '2';

      tbl.rows = [];
      tbl.loading = true;
      const loadingOk = tbl.getAttribute('aria-busy') === 'true' && !st.hidden && st.dataset.state === 'loading';
      tbl.loading = false;
      tbl.error = 'Backend unavailable';
      const errorOk = !st.hidden && st.getAttribute('role') === 'alert' && st.textContent === 'Backend unavailable';

      tbl.remove();
      return {
        domTop, domMid, domBot, midVisible, botVisible,
        ariaRowCount, ariaColCount, botRowIndex, p50Ms, p95Ms, maxMs,
        varDelta, anchorPreserved, focusAfterSort,
        emptyOk, slotEmptyOk, oneRowOk, loadingOk, errorOk,
      };
    `);

    assert.ok(perf.domTop > 0 && perf.domTop < 120, `domTop=${perf.domTop}`);
    assert.ok(perf.domMid > 0 && perf.domMid < 120, `domMid=${perf.domMid}`);
    assert.ok(perf.domBot > 0 && perf.domBot < 120, `domBot=${perf.domBot}`);
    assert.equal(perf.midVisible, true);
    assert.equal(perf.botVisible, true);
    assert.equal(perf.ariaRowCount, '100001');
    assert.equal(perf.ariaColCount, '4');
    assert.equal(perf.botRowIndex, '100001');
    assert.ok(perf.p95Ms <= 16.6, `100k scroll p95 ${perf.p95Ms.toFixed(2)}ms > 16.6ms (p50=${perf.p50Ms.toFixed(2)}ms, max=${perf.maxMs.toFixed(2)}ms)`);
    assert.equal(perf.varDelta, 60);
    assert.equal(perf.anchorPreserved, true);
    assert.equal(perf.focusAfterSort, 'k490');
    assert.equal(perf.emptyOk, true);
    assert.equal(perf.slotEmptyOk, true);
    assert.equal(perf.oneRowOk, true);
    assert.equal(perf.loadingOk, true);
    assert.equal(perf.errorOk, true);
  });

  it('<imp-table>: inline edit caret isolation, Escape non-bubble, WebMCP expectEpoch, 3-state multi-sort, pinned LTR/RTL, resize, TSV & QueryCompleteness', async () => {
    const r = await cdp!.evalJson<Record<string, unknown>>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      localStorage.removeItem('imp:table:cols:grid-1');

      const tbl = document.createElement('imp-table');
      tbl.dataset.key = 'grid-1';
      tbl.setAttribute('aria-label', 'Records');
      tbl.selection = 'multi';
      tbl.style.cssText = 'inline-size:520px;block-size:260px';
      tbl.columns = [
        { id: 'name', header: 'Name', width: 140, minWidth: 100, maxWidth: 240, pin: 'start', sortable: true },
        { id: 'group', header: 'Group', width: 130, sortable: true, editable: true },
        { id: 'val', header: 'Value', width: 140, format: 'number', sortable: true, editable: true },
        { id: 'note', header: 'Note', width: 240, editable: true },
        { id: 'status', header: 'Status', width: 120, pin: 'end', sortable: true },
      ];
      tbl.rows = Object.freeze([
        Object.freeze({ id: 'a', name: 'Alpha', group: 'g2', val: null, note: 'hello\\tworld', status: 'ok' }),
        Object.freeze({ id: 'b', name: 'Beta', group: 'g1', val: 10, note: 'line1\\r\\nline2', status: 'ok' }),
        Object.freeze({ id: 'c', name: 'Gamma', group: 'g1', val: 30, note: '=SUM(A1)', status: 'warn' }),
        Object.freeze({ id: 'd', name: 'Delta', group: 'g1', val: Number.NaN, note: 'plain', status: 'ok' }),
      ]);
      stage.append(tbl);

      // 1. 3-state single sort & Shift+click multi-sort w/ priority badges + null/NaN last + tabular-nums end-align.
      const hGroup = () => tbl.querySelector('[role="columnheader"][data-col-id="group"]');
      const hVal = () => tbl.querySelector('[role="columnheader"][data-col-id="val"]');
      const rowOrder = () => [...tbl.querySelectorAll('[data-part="row"]')].map((el) => el.dataset.itemKey);
      hVal().click();
      const ascSort = hVal().getAttribute('aria-sort') === 'ascending' && rowOrder().join(',') === 'b,c,a,d';
      hVal().click();
      const descSort = hVal().getAttribute('aria-sort') === 'descending' && rowOrder().join(',') === 'c,b,a,d';
      hVal().click();
      const clearedSort = hVal().getAttribute('aria-sort') === 'none' && rowOrder().join(',') === 'a,b,c,d';

      hGroup().click();
      hVal().dispatchEvent(new MouseEvent('click', { bubbles: true, shiftKey: true }));
      hVal().dispatchEvent(new MouseEvent('click', { bubbles: true, shiftKey: true })); // group asc, val desc
      const ranks = [
        hGroup().querySelector('[data-part="sort-rank"]')?.textContent,
        hVal().querySelector('[data-part="sort-rank"]')?.textContent,
      ];
      const multiOrder = rowOrder().join(','); // g1: c(30), b(10), d(NaN), then g2: a(null)
      const valCell = tbl.querySelector('[data-item-key="c"] [data-col-id="val"]');
      const numStyle = getComputedStyle(valCell);
      const numericAligned = numStyle.fontVariantNumeric.includes('tabular-nums') && numStyle.textAlign === 'end';
      const nullDisplay = tbl.querySelector('[data-item-key="a"] [data-col-id="val"]').textContent;
      const nanDisplay = tbl.querySelector('[data-item-key="d"] [data-col-id="val"]').textContent;
      tbl.sort = [];

      // 2. Pinned inline-start & inline-end stay flush on horizontal scroll in BOTH LTR and RTL + shadow cue.
      const vp = tbl.querySelector('[data-part="viewport"]');
      vp.scrollLeft = 180;
      vp.dispatchEvent(new Event('scroll'));
      const vpr = vp.getBoundingClientRect();
      const startLtr = tbl.querySelector('[data-item-key="a"] [data-col-id="name"]').getBoundingClientRect();
      const endLtr = tbl.querySelector('[data-item-key="a"] [data-col-id="status"]').getBoundingClientRect();
      const pinLtrOk = Math.abs(startLtr.left - vpr.left) <= 1.5
        && endLtr.right <= vpr.right + 1.5 && endLtr.right >= vpr.right - 20
        && tbl.hasAttribute('data-scroll-start');

      tbl.setAttribute('dir', 'rtl');
      vp.scrollLeft = -180;
      vp.dispatchEvent(new Event('scroll'));
      const startRtl = tbl.querySelector('[data-item-key="a"] [data-col-id="name"]').getBoundingClientRect();
      const endRtl = tbl.querySelector('[data-item-key="a"] [data-col-id="status"]').getBoundingClientRect();
      const pinRtlOk = startRtl.right <= vpr.right + 1.5 && startRtl.right >= vpr.right - 20
        && Math.abs(endRtl.left - vpr.left) <= 1.5
        && tbl.hasAttribute('data-scroll-start');
      tbl.removeAttribute('dir');
      vp.scrollLeft = 0;
      vp.dispatchEvent(new Event('scroll'));

      // 3. Pointer + keyboard column resize clamped to [100, 240] & persisted.
      const rz = tbl.querySelector('[data-col-id="name"] [data-part="resizer"]');
      const rzr = rz.getBoundingClientRect();
      rz.dispatchEvent(new PointerEvent('pointerdown', { button: 0, clientX: rzr.left, pointerId: 1, bubbles: true }));
      window.dispatchEvent(new PointerEvent('pointermove', { clientX: rzr.left - 200, pointerId: 1, bubbles: true }));
      const clampedMin = Math.round(tbl.querySelector('[data-col-id="name"]').getBoundingClientRect().width);
      window.dispatchEvent(new PointerEvent('pointermove', { clientX: rzr.left + 400, pointerId: 1, bubbles: true }));
      const clampedMax = Math.round(tbl.querySelector('[data-col-id="name"]').getBoundingClientRect().width);
      window.dispatchEvent(new PointerEvent('pointerup', { clientX: rzr.left + 400, pointerId: 1, bubbles: true }));
      const nameCell0 = tbl.querySelector('[data-item-key="a"] [data-col-id="name"]');
      nameCell0.click(); nameCell0.focus();
      nameCell0.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', altKey: true, shiftKey: true, bubbles: true, cancelable: true }));
      const afterKbResize = Math.round(tbl.querySelector('[data-col-id="name"]').getBoundingClientRect().width);

      // 4. 2D keyboard navigation (Arrow*, Home/End, Ctrl+Home/Ctrl+End, PageUp/PageDown, Space, Shift+ArrowDown)
      //    + inline cell editing w/ caret isolation, Escape cancel (no enclosing dialog close!), Enter commit + undo.
      const key = (el, k, extra = {}) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...extra }));
      key(document.activeElement, 'End');
      const endCol = document.activeElement?.dataset?.colId;
      key(document.activeElement, 'Home');
      const homeCol = document.activeElement?.dataset?.colId;
      key(document.activeElement, 'Home', { ctrlKey: true });
      const ctrlHomeKey = tbl.focusedItemKey;
      key(document.activeElement, 'End', { ctrlKey: true });
      const ctrlEndKey = tbl.focusedItemKey;
      key(document.activeElement, 'PageUp');
      const pageUpKey = tbl.focusedItemKey;
      key(document.activeElement, 'PageDown');
      const pageDownKey = tbl.focusedItemKey;
      tbl.selectedKeys = [];
      key(document.activeElement, ' ');
      const spaceSelected = tbl.selectedKeys.includes(pageDownKey);
      const nav2dOk = endCol === 'status' && homeCol === 'name' && ctrlHomeKey === 'a'
        && ctrlEndKey === 'd' && pageUpKey === 'a' && pageDownKey === 'd' && spaceSelected;

      let outerEscFired = false, scopeDismissed = false;
      const scopeAc = new AbortController();
      window.__focus.pushFocusScope(stage, { signal: scopeAc.signal, onEscape: () => { scopeDismissed = true; } });
      stage.addEventListener('keydown', (e) => { if (e.key === 'Escape') outerEscFired = true; }, { signal: scopeAc.signal });
      const aName = tbl.querySelector('[data-item-key="a"] [data-col-id="name"]');
      aName.click();
      tbl.selectedKeys = [];
      aName.focus();
      key(document.activeElement, 'ArrowRight'); // name -> group on row a
      const navCol = document.activeElement?.dataset?.colId;

      key(document.activeElement, 'F2'); // begin edit on (a, group)
      const inp = tbl.querySelector('[data-part="editor"]');
      const enteredEdit = Boolean(inp) && document.activeElement === inp && tbl.isEditing;
      // Caret keys & Space inside editor must NEVER move grid focus or select row!
      for (const k of ['ArrowLeft', 'ArrowRight', 'Home', 'End', ' ']) key(inp, k);
      const caretIsolated = tbl.isEditing && document.activeElement === inp && tbl.focusedItemKey === 'a' && !tbl.selectedKeys.includes('a');
      inp.value = 'discarded-draft';
      key(inp, 'Escape');
      const escRestored = !tbl.isEditing
        && tbl.querySelector('[data-item-key="a"] [data-col-id="group"]').textContent === 'g2'
        && document.activeElement?.dataset?.colId === 'group'
        && !outerEscFired && !scopeDismissed;
      scopeAc.abort();

      // Enter commits edit + pushes reversible undo.
      key(document.activeElement, 'Enter');
      const inp2 = tbl.querySelector('[data-part="editor"]');
      inp2.value = 'g9-edited';
      key(inp2, 'Enter');
      const committed = !tbl.isEditing && tbl.querySelector('[data-item-key="a"] [data-col-id="group"]').textContent === 'g9-edited';
      await window.__doors.defaultUndoStack.undo();
      const undone = tbl.querySelector('[data-item-key="a"] [data-col-id="group"]').textContent === 'g2';

      // Click-away & blur/Tab during inline edit cancel _edit cleanly (never freeze 2D grid nav or leave Escape preemptor armed).
      key(document.activeElement, 'F2');
      const bNameCell = tbl.querySelector('[data-item-key="b"] [data-col-id="name"]');
      bNameCell.click();
      bNameCell.focus();
      const clickCancelled = !tbl.isEditing;
      key(document.activeElement, 'ArrowDown');
      const navAfterClickCancel = clickCancelled && document.activeElement?.closest('[data-part="row"]')?.dataset?.itemKey === 'c';
      const aGroupCell = tbl.querySelector('[data-item-key="a"] [data-col-id="group"]');
      aGroupCell.click();
      aGroupCell.focus();
      key(document.activeElement, 'F2');
      const extBtn = document.createElement('button');
      stage.append(extBtn);
      extBtn.focus();
      const blurCancelOk = !tbl.isEditing && !tbl.querySelector('[data-part="editor"]');
      extBtn.remove();

      // Clearing a numeric cell to "" commits null (missing display), undo restores numeric value.
      const aValCell = tbl.querySelector('[data-item-key="a"] [data-col-id="val"]');
      aValCell.click(); aValCell.focus();
      key(document.activeElement, 'F2');
      const numInp = tbl.querySelector('[data-part="editor"]');
      numInp.value = '';
      key(numInp, 'Enter');
      const numClearNullOk = tbl.querySelector('[data-item-key="a"] [data-col-id="val"]').hasAttribute('data-null');
      await window.__doors.defaultUndoStack.undo();

      // Pointer-drag resize keeps data-dragging on the live resizer handle across pointermove pixels.
      const resizer = tbl.querySelector('[role="columnheader"][data-col-id="name"] [data-part="resizer"]');
      resizer.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 7, clientX: 200, bubbles: true }));
      window.dispatchEvent(new PointerEvent('pointermove', { pointerId: 7, clientX: 224, bubbles: true }));
      const draggingMid = resizer.isConnected && resizer.hasAttribute('data-dragging');
      window.dispatchEvent(new PointerEvent('pointerup', { pointerId: 7, clientX: 224, bubbles: true }));
      const dragHandleOk = draggingMid && !resizer.hasAttribute('data-dragging');

      // 5. WebMCP attachDrivable (real source: 'webmcp'): omitted & stale expectEpoch -> E_STALE_TARGET w/ fresh snapshot & 0 mutation + boundary guards.
      // Ensure > HUMAN_ACTIVE_WINDOW_MS is not triggered (synthetic events use separate path; verify real webmcp epoch gate).
      const reg = window.__drivable.defaultDrivableRegistry;
      const caller = { source: 'webmcp', manifest: window.__doors.FIRST_PARTY_MANIFEST };
      const s0 = reg.enumerate().find((n) => n.key === 'grid-1');
      const eNoEpoch = await reg.act({ key: 'grid-1', command: 'table.edit_cell', args: { itemKey: 'b', columnId: 'val', value: 77 } }, caller);
      const eNoVal = await reg.act({ key: 'grid-1', command: 'table.edit_cell', args: { itemKey: 'b', columnId: 'val' }, expectEpoch: s0.stateEpoch }, caller);
      const e1 = await reg.act({ key: 'grid-1', command: 'table.edit_cell', args: { itemKey: 'b', columnId: 'val', value: 77 }, expectEpoch: s0.stateEpoch }, caller);
      const eStale = await reg.act({ key: 'grid-1', command: 'table.edit_cell', args: { itemKey: 'b', columnId: 'val', value: 999 }, expectEpoch: s0.stateEpoch }, caller);
      const afterStaleVal = tbl.querySelector('[data-item-key="b"] [data-col-id="val"]').textContent;

      const s1 = reg.enumerate().find((n) => n.key === 'grid-1');
      const badSort = await reg.act({ key: 'grid-1', command: 'table.sort', args: { id: 'nonexistent', dir: 'none' }, expectEpoch: s1.stateEpoch }, caller);
      const badSel = await reg.act({ key: 'grid-1', command: 'table.select', args: { keys: ['a'], mode: 'bogus' }, expectEpoch: s1.stateEpoch }, caller);
      await reg.act({ key: 'grid-1', command: 'table.select', args: { keys: ['a', 'b', 'c'] }, expectEpoch: s1.stateEpoch }, caller);
      const mcpCopy = await reg.act({ key: 'grid-1', command: 'table.copy_tsv', args: {} }, caller);
      const emptyCopy = await tbl.copySelectionTsv({ keys: [] });
      const s2 = reg.enumerate().find((n) => n.key === 'grid-1');
      const mcpSort = await reg.act({ key: 'grid-1', command: 'table.sort', args: { id: 'val', dir: 'desc' }, expectEpoch: s2.stateEpoch }, caller);
      const mcpSortOk = mcpSort.ok && tbl.querySelector('[data-col-id="val"]')?.getAttribute('aria-sort') === 'descending';
      // Editing an actively sorted column updates Virtualizer order + index map cleanly (P1 #5).
      tbl.measureRow('a', 68);
      const s2b = reg.enumerate().find((n) => n.key === 'grid-1');
      await reg.act({ key: 'grid-1', command: 'table.edit_cell', args: { itemKey: 'a', columnId: 'val', value: 500 }, expectEpoch: s2b.stateEpoch }, caller);
      const sortedEditOrder = [...tbl.querySelectorAll('[data-part="row"]')].map((el) => el.dataset.itemKey);
      const sortedEditOk = sortedEditOrder[0] === 'a' && tbl.scrollToRow('a', 'start') === 0;
      await window.__doors.defaultUndoStack.undoAgentBatch(); // undo edit_cell(a, 500)
      await window.__doors.defaultUndoStack.undoAgentBatch(); // undo table.sort
      const mcpSortUndone = tbl.sort.length === 0 && tbl.querySelector('[data-col-id="val"]')?.getAttribute('aria-sort') === 'none';
      const guardsOk = !eNoVal.ok && !badSort.ok && !badSel.ok && emptyCopy.rowCount === 0;
      let copiedDetail = null;
      tbl.addEventListener('imp-copy', (ev) => { copiedDetail = ev.detail; }, { once: true });
      const copyTarget = tbl.querySelector('[data-item-key="a"] [data-col-id="name"]');
      copyTarget.focus();
      key(copyTarget, 'c', { ctrlKey: true });
      await new Promise((r) => setTimeout(r, 20));
      const tsvLines = copiedDetail.tsv.split('\\n');
      const tsvColsClean = mcpCopy.ok && tsvLines.length === 4 && tsvLines.every((l) => l.split('\\t').length === 5 && !l.includes('\\r'));
      const tsvFormulaSafe = tsvLines[3].includes("'=SUM(A1)");

      // Single-selection mode: table.select with mode='add' activates the newly added key; custom col.cell sets data-cell-custom; 1-col Ctrl+End reaches n-1.
      tbl.selection = 'single';
      tbl.selectedKeys = ['a'];
      const sSingle = reg.enumerate().find((n) => n.key === 'grid-1');
      await reg.act({ key: 'grid-1', command: 'table.select', args: { itemKey: 'c', mode: 'add' }, expectEpoch: sSingle.stateEpoch }, caller);
      const singleAddOk = tbl.selectedKeys.length === 1 && tbl.selectedKeys[0] === 'c';
      const oneCol = document.createElement('imp-table');
      oneCol.style.cssText = 'inline-size:240px;block-size:100px';
      oneCol.columns = [{ id: 'only', header: 'Only', cell: (row) => Object.assign(document.createElement('span'), { textContent: row.only }) }];
      oneCol.rows = [{ id: 'r0', only: 'Zero' }, { id: 'r1', only: 'One' }, { id: 'r2', only: 'Two' }];
      stage.append(oneCol);
      const firstCustom = oneCol.querySelector('[data-item-key="r0"] [role="gridcell"]');
      const customCellOk = firstCustom.hasAttribute('data-cell-custom') && getComputedStyle(firstCustom).display === 'flex';
      firstCustom.focus();
      key(firstCustom, 'End', { ctrlKey: true });
      const oneColCtrlEndOk = oneCol.focusedItemKey === 'r2';
      // Changing a sorted column's field via set columns refreshes Virtualizer cache & rendered order (P1 #5).
      oneCol.rows = [{ id: 'r0', only: 'Charlie', alt: '1' }, { id: 'r1', only: 'Alpha', alt: '3' }, { id: 'r2', only: 'Bravo', alt: '2' }];
      oneCol.columns = [{ id: 'only', header: 'Only', field: 'only', sortable: true }];
      oneCol.sort = [{ id: 'only', dir: 'asc' }];
      oneCol.columns = [{ id: 'only', header: 'Only', field: 'alt', sortable: true }];
      const colsResortOrder = [...oneCol.querySelectorAll('[data-part="row"]')].map((el) => el.dataset.itemKey);
      const colsResortOk = colsResortOrder.join(',') === 'r0,r2,r1' && oneCol.scrollToRow('r2', 'start') > 0;
      oneCol.remove();
      // Pre-define own-property upgrade in connectedCallback (P2 #4).
      const preUp = document.createElement('imp-table');
      Object.defineProperty(preUp, 'columns', { value: [{ id: 'n', header: 'N' }], configurable: true, enumerable: true, writable: true });
      Object.defineProperty(preUp, 'rows', { value: [{ id: 'u1', n: 'Upgraded' }], configurable: true, enumerable: true, writable: true });
      stage.append(preUp);
      const upgradeOk = !Object.prototype.hasOwnProperty.call(preUp, 'rows') && preUp.querySelector('[data-item-key="u1"] [data-col-id="n"]')?.textContent === 'Upgraded';
      preUp.remove();

      // 6. QueryCompleteness = 'partial-cache' shows honest partial indicator (never exact), fires imp-load-more near tail & recovers after loadMore() rejection.
      let loadMoreEvents = 0, attempts = 0;
      tbl.addEventListener('imp-load-more', () => { loadMoreEvents++; });
      tbl.sort = [];
      const partialItems = Array.from({ length: 30 }, (_, i) => ({ id: 'p' + i, name: 'P' + i, group: 'g', val: i, note: 'n', status: 'ok' }));
      tbl.rows = {
        items: partialItems, completeness: 'partial-cache', totalKnown: 30, totalExact: 12345, hasMore: true, nextCursor: 'cur-30',
        loadMore: async () => {
          attempts++;
          if (attempts === 1) { await new Promise((r) => setTimeout(r, 20)); throw new Error('transient'); }
        },
      };
      const compText = tbl.querySelector('[data-part="completeness"]').textContent;
      const partialHonest = compText === '30+ cached' && !compText.includes('12345') && vp.getAttribute('aria-rowcount') === '-1';
      const moreBtn = tbl.querySelector('[data-part="load-more"]');
      tbl.scrollToRow('p29', 'end');
      const busyWhileLoading = attempts === 1 && moreBtn.disabled;
      await new Promise((r) => setTimeout(r, 35));
      const firstAttempt = busyWhileLoading && loadMoreEvents === 1 && attempts === 1 && !moreBtn.disabled;
      moreBtn.click();
      await new Promise((r) => setTimeout(r, 10));
      vp.dispatchEvent(new Event('scroll')); // deduped once succeeded for same (length, nextCursor)
      const loadMoreFired = firstAttempt && loadMoreEvents === 2 && attempts === 2;

      tbl.remove();
      return {
        ascSort, descSort, clearedSort, ranks, multiOrder, numericAligned, nullDisplay, nanDisplay,
        pinLtrOk, pinRtlOk, clampedMin, clampedMax, afterKbResize, nav2dOk,
        navCol, enteredEdit, caretIsolated, escRestored, committed, undone,
        navAfterClickCancel, blurCancelOk, numClearNullOk, dragHandleOk,
        noEpochCode: !eNoEpoch.ok ? eNoEpoch.code : null,
        e1Ok: e1.ok, staleCode: !eStale.ok ? eStale.code : null,
        staleHasSnapshot: Boolean(!eStale.ok && eStale.snapshot?.stateEpoch > s0.stateEpoch),
        afterStaleVal, mcpSortOk, sortedEditOk, mcpSortUndone, guardsOk, singleAddOk,
        customCellOk, oneColCtrlEndOk, colsResortOk, upgradeOk, tsvColsClean, tsvFormulaSafe, partialHonest, loadMoreFired,
      };
    `);

    assert.equal(r['ascSort'], true);
    assert.equal(r['descSort'], true);
    assert.equal(r['clearedSort'], true);
    assert.deepEqual(r['ranks'], ['1', '2']);
    assert.equal(r['multiOrder'], 'c,b,d,a');
    assert.equal(r['numericAligned'], true);
    assert.equal(r['nullDisplay'], '—');
    assert.equal(r['nanDisplay'], 'NaN');
    assert.equal(r['pinLtrOk'], true);
    assert.equal(r['pinRtlOk'], true);
    assert.equal(r['clampedMin'], 100);
    assert.equal(r['clampedMax'], 240);
    assert.equal(r['afterKbResize'], 208);
    assert.equal(r['nav2dOk'], true);
    assert.equal(r['navCol'], 'group');
    assert.equal(r['enteredEdit'], true);
    assert.equal(r['caretIsolated'], true);
    assert.equal(r['escRestored'], true);
    assert.equal(r['committed'], true);
    assert.equal(r['undone'], true);
    assert.equal(r['navAfterClickCancel'], true);
    assert.equal(r['blurCancelOk'], true);
    assert.equal(r['numClearNullOk'], true);
    assert.equal(r['dragHandleOk'], true);
    assert.equal(r['noEpochCode'], 'E_STALE_TARGET');
    assert.equal(r['e1Ok'], true);
    assert.equal(r['staleCode'], 'E_STALE_TARGET');
    assert.equal(r['staleHasSnapshot'], true);
    assert.equal(r['afterStaleVal'], '77');
    assert.equal(r['mcpSortOk'], true);
    assert.equal(r['sortedEditOk'], true);
    assert.equal(r['mcpSortUndone'], true);
    assert.equal(r['guardsOk'], true);
    assert.equal(r['singleAddOk'], true);
    assert.equal(r['customCellOk'], true);
    assert.equal(r['oneColCtrlEndOk'], true);
    assert.equal(r['colsResortOk'], true);
    assert.equal(r['upgradeOk'], true);
    assert.equal(r['tsvColsClean'], true);
    assert.equal(r['tsvFormulaSafe'], true);
    assert.equal(r['partialHonest'], true);
    assert.equal(r['loadMoreFired'], true);
  });

  it('Tier-A craft: 0px state-change shift, unclipped focus, 3-theme×light/dark WCAG AA & AAA, forced-colors, >=44px coarse & 0-leak teardown', async () => {
    // 1. 0.00px CLS across focus/press/select/sort + unclipped sticky-header focus + 3 themes × 2 schemes × normal(AA)/more(AAA) contrast.
    const craft = await cdp!.evalJson<{
      maxShiftPx: number;
      stickyFocusInside: boolean;
      schemesDistinct: boolean;
      contrastFailures: string[];
    }>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const parseColor = (css) => {
        const cv = document.createElement('canvas');
        cv.width = cv.height = 1;
        const ctx = cv.getContext('2d');
        ctx.fillStyle = css;
        ctx.fillRect(0, 0, 1, 1);
        const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
        return [r / 255, g / 255, b / 255, a / 255];
      };
      const blend = (fg, bg) => {
        const a = fg[3] + bg[3] * (1 - fg[3]);
        if (a === 0) return [0, 0, 0, 0];
        return [
          (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
          (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
          (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
          a,
        ];
      };
      const effBg = (el) => {
        const chain = [];
        for (let cur = el; cur; cur = cur.parentElement) chain.push(parseColor(getComputedStyle(cur).backgroundColor));
        let acc = [1, 1, 1, 1];
        for (let i = chain.length - 1; i >= 0; i--) acc = blend(chain[i], acc);
        return acc;
      };
      const lum = ([r, g, b]) => {
        const f = (c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
        return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
      };
      const ratio = (c1, c2) => { const l1 = lum(c1), l2 = lum(c2); return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05); };

      const tabs = document.createElement('imp-tabs');
      tabs.tabs = [{ id: 'a', label: 'Overview', badge: 8 }, { id: 'b', label: 'Details', badge: 23 }];
      tabs.value = 'a';
      const tbl = document.createElement('imp-table');
      tbl.selection = 'multi';
      tbl.style.cssText = 'inline-size:640px;block-size:220px';
      tbl.columns = [
        { id: 'name', header: 'Name', width: 160, pin: 'start', sortable: true },
        { id: 'num', header: 'Metric', width: 140, format: 'number', sortable: true },
        { id: 'extra', header: 'Extra', width: 'flex' },
      ];
      tbl.rows = [
        { id: '1', name: 'Normal row', num: 42, extra: null },
        { id: '2', name: 'Selected row', num: Number.NaN, extra: 'ok' },
      ];
      tbl.selectedKeys = ['2'];
      stage.append(tabs, tbl);

      // 0px shift across focus, pressed, selected, and none->asc->desc->none sort states.
      const rectDiff = (a, b) => Math.max(Math.abs(a.width - b.width), Math.abs(a.height - b.height), Math.abs(a.left - b.left), Math.abs(a.top - b.top));
      let maxShiftPx = 0;
      const tabB = tabs.querySelector('[data-tab-id="b"]');
      const tb0 = tabB.getBoundingClientRect();
      tabB.focus(); maxShiftPx = Math.max(maxShiftPx, rectDiff(tb0, tabB.getBoundingClientRect()));
      tabB.toggleAttribute('data-pressed', true); maxShiftPx = Math.max(maxShiftPx, rectDiff(tb0, tabB.getBoundingClientRect()));
      tabB.removeAttribute('data-pressed');
      tabs.value = 'b'; maxShiftPx = Math.max(maxShiftPx, rectDiff(tb0, tabB.getBoundingClientRect()));

      const hdr = tbl.querySelector('[role="columnheader"][data-col-id="name"]');
      const h0 = hdr.getBoundingClientRect();
      hdr.focus(); maxShiftPx = Math.max(maxShiftPx, rectDiff(h0, hdr.getBoundingClientRect()));
      hdr.click(); maxShiftPx = Math.max(maxShiftPx, rectDiff(tbl.querySelector('[role="columnheader"][data-col-id="name"]').getBoundingClientRect(), h0));
      tbl.querySelector('[role="columnheader"][data-col-id="name"]').click();
      maxShiftPx = Math.max(maxShiftPx, rectDiff(tbl.querySelector('[role="columnheader"][data-col-id="name"]').getBoundingClientRect(), h0));
      tbl.querySelector('[role="columnheader"][data-col-id="name"]').click();
      maxShiftPx = Math.max(maxShiftPx, rectDiff(tbl.querySelector('[role="columnheader"][data-col-id="name"]').getBoundingClientRect(), h0));

      const vp = tbl.querySelector('[data-part="viewport"]');
      const focusHdr = tbl.querySelector('[role="columnheader"][data-col-id="name"]');
      focusHdr.focus();
      const fhr = focusHdr.getBoundingClientRect(), vpr = vp.getBoundingClientRect();
      const fhs = getComputedStyle(focusHdr);
      const stickyFocusInside = parseFloat(fhs.outlineOffset) <= 0 && fhr.top >= vpr.top - 0.5 && fhr.left >= vpr.left - 0.5;

      // 3 themes × 2 real color-schemes (light + dark) × (normal >= 4.5 AA, more >= 7.0 AAA) contrast audit (incl. active & inactive badges).
      const root = document.documentElement;
      root.style.setProperty('--imp-motion-scale', '0');
      const contrastFailures = [];
      let schemesDistinct = true;
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        const schemeLumas = {};
        for (const scheme of ['light', 'dark']) {
          for (const [contrast, minText] of [['normal', 4.5], ['more', 7.0]]) {
            root.dataset.theme = theme;
            root.dataset.scheme = scheme;
            root.style.colorScheme = scheme;
            root.dataset.contrast = contrast;
            document.body.offsetHeight;
            if (contrast === 'normal') {
              schemeLumas[scheme] = lum(effBg(tbl.querySelector('[data-item-key="1"] [data-col-id="name"]')));
            }
            const probes = [
              ['tab-active', tabs.querySelector('[role="tab"][aria-selected="true"]')],
              ['tab-inactive', tabs.querySelector('[role="tab"][aria-selected="false"]')],
              ['tab-badge-active', tabs.querySelector('[role="tab"][aria-selected="true"] [data-part="badge"]')],
              ['tab-badge-inactive', tabs.querySelector('[role="tab"][aria-selected="false"] [data-part="badge"]')],
              ['tbl-header', tbl.querySelector('[role="columnheader"]')],
              ['tbl-cell', tbl.querySelector('[data-item-key="1"] [data-col-id="name"]')],
              ['tbl-null', tbl.querySelector('[data-item-key="1"] [data-col-id="extra"]')],
              ['tbl-selected', tbl.querySelector('[data-item-key="2"] [data-col-id="name"]')],
              ['tbl-nan', tbl.querySelector('[data-item-key="2"] [data-col-id="num"]')],
            ];
            for (const [label, el] of probes) {
              const bg = effBg(el);
              const fg = blend(parseColor(getComputedStyle(el).color), bg);
              const cr = ratio(fg, bg);
              if (cr + 0.02 < minText) {
                contrastFailures.push(theme + '/' + scheme + '/' + contrast + ' ' + label + '=' + cr.toFixed(2) + '<' + minText);
              }
            }
          }
        }
        if (!(schemeLumas.light > 0.65 && schemeLumas.dark < 0.2)) schemesDistinct = false;
      }
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.style.colorScheme = '';
      root.style.removeProperty('--imp-motion-scale');
      root.dataset.contrast = 'normal';
      tabs.remove();
      tbl.remove();
      return { maxShiftPx, stickyFocusInside, schemesDistinct, contrastFailures };
    `);

    assert.equal(craft.maxShiftPx, 0, `expected 0px state-change shift, got ${craft.maxShiftPx}px`);
    assert.equal(craft.stickyFocusInside, true);
    assert.equal(craft.schemesDistinct, true, 'light and dark color-schemes must produce distinct background luminance');
    assert.deepEqual(craft.contrastFailures, []);

    // 2. forced-colors: active distinct selected vs normal row colors + box-shadow suppressed.
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] }, sid);
    try {
      const fc = await cdp!.evalJson<{ distinctRow: boolean; distinctTab: boolean; noShadow: boolean }>(sid, `
        const stage = document.getElementById('stage');
        const tabs = document.createElement('imp-tabs');
        tabs.variant = 'pill';
        tabs.tabs = [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }];
        tabs.value = 'a';
        const tbl = document.createElement('imp-table');
        tbl.selection = 'single';
        tbl.style.cssText = 'inline-size:480px;block-size:180px';
        tbl.columns = [{ id: 'name', header: 'Name', pin: 'start' }, { id: 'v', header: 'V' }];
        tbl.rows = [{ id: '1', name: 'One', v: 1 }, { id: '2', name: 'Two', v: 2 }];
        tbl.selectedKeys = ['2'];
        stage.append(tabs, tbl);
        const r1 = getComputedStyle(tbl.querySelector('[data-item-key="1"]')).backgroundColor;
        const r2 = getComputedStyle(tbl.querySelector('[data-item-key="2"]')).backgroundColor;
        const t1 = getComputedStyle(tabs.querySelector('[data-tab-id="a"]')).color;
        const t2 = getComputedStyle(tabs.querySelector('[data-tab-id="b"]')).color;
        const noShadow = getComputedStyle(tabs.querySelector('[data-part="indicator"]')).boxShadow === 'none';
        tabs.remove();
        tbl.remove();
        return { distinctRow: r1 !== r2, distinctTab: t1 !== t2, noShadow };
      `);
      assert.equal(fc.distinctRow, true);
      assert.equal(fc.distinctTab, true);
      assert.equal(fc.noShadow, true);
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] }, sid);
    }

    // 3. any-pointer: coarse (mobile touch emulation) -> all interactive targets >= 44x44px.
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true }, sid);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 }, sid);
    try {
      const coarse = await cdp!.evalJson<{ minTabH: number; minTabW: number; minClose: number; minRowH: number; minHdrH: number; minMoreH: number }>(sid, `
        const stage = document.getElementById('stage');
        const tabs = document.createElement('imp-tabs');
        tabs.tabs = [{ id: 'a', label: 'A', closable: true }, { id: 'b', label: 'B' }];
        tabs.value = 'a';
        const tbl = document.createElement('imp-table');
        tbl.style.cssText = 'inline-size:520px;block-size:240px';
        tbl.columns = [{ id: 'name', header: 'Name', sortable: true }, { id: 'v', header: 'V', sortable: true }];
        tbl.rows = { items: [{ id: '1', name: 'Row 1', v: 10 }], completeness: 'partial-cache', totalKnown: 1, hasMore: true };
        stage.append(tabs, tbl);
        const tr = tabs.querySelector('[role="tab"]').getBoundingClientRect();
        const cl = tabs.querySelector('[data-part="close"]').getBoundingClientRect();
        const rr = tbl.querySelector('[data-part="row"]').getBoundingClientRect();
        const hr = tbl.querySelector('[role="columnheader"]').getBoundingClientRect();
        const mr = tbl.querySelector('[data-part="load-more"]').getBoundingClientRect();
        tabs.remove();
        tbl.remove();
        return {
          minTabH: tr.height, minTabW: tr.width,
          minClose: Math.min(cl.width, cl.height),
          minRowH: rr.height, minHdrH: hr.height, minMoreH: mr.height,
        };
      `);
      assert.ok(coarse.minTabH >= 44 && coarse.minTabW >= 44, `coarse tab ${coarse.minTabW}x${coarse.minTabH} < 44`);
      assert.ok(coarse.minClose >= 44, `coarse close button ${coarse.minClose} < 44`);
      assert.ok(coarse.minRowH >= 44, `coarse row height ${coarse.minRowH} < 44`);
      assert.ok(coarse.minHdrH >= 44, `coarse header height ${coarse.minHdrH} < 44`);
      assert.ok(coarse.minMoreH >= 44, `coarse load-more height ${coarse.minMoreH} < 44`);
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false }, sid);
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 2, mobile: false }, sid);
    }

    // 4. Zero-leak while mounted (arrow-key roving, column resize, 3-state sort cycles) AND across 10 mount/interact/disconnect cycles.
    const leaks = await cdp!.evalJson<{
      whileMountedDelta: number; listenerDelta: number; observers: number; rafs: number; anims: number; drivables: number; extra: string[];
    }>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const baseListeners = window.__AUDIT.listeners();
      const baseDump = new Set(window.__AUDIT.dumpListeners());
      let whileMountedDelta = 0;
      for (let i = 0; i < 10; i++) {
        const tabs = document.createElement('imp-tabs');
        tabs.dataset.key = 'leak-tabs-' + i;
        tabs.tabs = [{ id: 'a', label: 'A' }, { id: 'b', label: 'B', closable: true }];
        tabs.value = 'a';
        const tbl = document.createElement('imp-table');
        tbl.dataset.key = 'leak-tbl-' + i;
        tbl.selection = 'multi';
        tbl.style.cssText = 'inline-size:480px;block-size:200px';
        tbl.columns = [
          { id: 'name', header: 'Name', pin: 'start', sortable: true },
          { id: 'v', header: 'V', format: 'number', sortable: true, editable: true },
        ];
        tbl.rows = Array.from({ length: 200 }, (_, k) => ({ id: 'r' + k, name: 'N' + k, v: k }));
        stage.append(tabs, tbl);
        if (i === 0) {
          const c0 = tbl.querySelector('[data-item-key="r0"] [data-col-id="name"]');
          c0.focus();
          const mountedBase = window.__AUDIT.listeners();
          const fireKey = (k) => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
          for (let step = 0; step < 12; step++) {
            fireKey('ArrowDown');
            fireKey(step % 2 === 0 ? 'ArrowRight' : 'ArrowLeft');
            tbl.resizeColumn('name', 120 + (step % 5) * 10);
          }
          for (let s = 0; s < 9; s++) {
            tbl.querySelector('[role="columnheader"][data-col-id="v"]').click();
          }
          whileMountedDelta = window.__AUDIT.listeners() - mountedBase;
        }
        tabs.value = 'b';
        tbl.scrollToRow('r120', 'center');
        tbl.sort = [{ id: 'v', dir: 'desc' }];
        tabs.remove();
        tbl.remove();
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const afterDump = window.__AUDIT.dumpListeners();
      return {
        whileMountedDelta,
        listenerDelta: window.__AUDIT.listeners() - baseListeners,
        observers: window.__AUDIT.observers(),
        rafs: window.__AUDIT.rafs(),
        anims: window.__AUDIT.anims(),
        drivables: window.__drivable.defaultDrivableRegistry.enumerate().length,
        extra: afterDump.filter((x) => !baseDump.has(x)).slice(0, 12),
      };
    `);
    assert.equal(leaks.whileMountedDelta, 0, `leaked listeners while mounted across focus/resize/sort: ${leaks.whileMountedDelta}`);

    assert.equal(leaks.listenerDelta, 0, `leaked listeners: ${JSON.stringify(leaks.extra)}`);
    assert.equal(leaks.observers, 0, 'leaked ResizeObservers');
    assert.equal(leaks.rafs, 0, 'leaked rAF callbacks');
    assert.equal(leaks.anims, 0, 'leaked WAAPI animations');
    assert.equal(leaks.drivables, 0, 'leaked drivable registrations');
  });

  it('<imp-tabs>: defers sync FSL on mount & while hidden, skips idle getAnimations(), and aligns on RAF/reveal (task-6760)', async () => {
    const res = await cdp!.evalJson<{
      mountVis: { rect: number; anim: number; style: number };
      initTabIdx: number[];
      afterRafAnim: number;
      visDelta: number;
      visHidden: boolean;
      afterArrowVal: string;
      afterArrowFocus: string;
      hiddenCalls: { rect: number; anim: number; style: number };
      revealHidden: boolean;
      revealDelta: number;
      unmountRafs: number;
      unmountObservers: number;
    }>(sid, `
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const origRect = Element.prototype.getBoundingClientRect;
      const origAnim = Element.prototype.getAnimations;
      const origStyle = window.getComputedStyle;
      let counts = { rect: 0, anim: 0, style: 0 };
      let spy = false;
      Element.prototype.getBoundingClientRect = function (...a) { if (spy) counts.rect++; return origRect.apply(this, a); };
      Element.prototype.getAnimations = function (...a) { if (spy) counts.anim++; return origAnim.apply(this, a); };
      window.getComputedStyle = function (...a) { if (spy) counts.style++; return origStyle.apply(this, a); };
      const twoRaf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      try {
        // 1. Visible mount: zero synchronous layout/style/WAAPI reads; exact initial tabIndex.
        const tabs = document.createElement('imp-tabs');
        tabs.variant = 'line';
        tabs.tabs = [
          { id: 'a', label: '5m' },
          { id: 'b', label: '1h', disabled: true },
          { id: 'c', label: '6h' },
        ];
        tabs.value = 'a';
        counts = { rect: 0, anim: 0, style: 0 };
        spy = true;
        stage.append(tabs);
        const mountVis = { ...counts };
        const initTabIdx = [...tabs.querySelectorAll('[role="tab"]')].map((b) => Number(b.getAttribute('tabindex')));
        await twoRaf();
        const afterRafAnim = counts.anim;
        spy = false;
        const ind = tabs.querySelector('[data-part="indicator"]');
        const ir = ind.getBoundingClientRect();
        const ar = tabs.querySelector('[data-tab-id="a"]').parentElement.querySelector('[data-part="anchor"]').getBoundingClientRect();
        const visDelta = Math.max(Math.abs(ir.left - ar.left), Math.abs(ir.width - ar.width));
        const visHidden = Boolean(ind.hidden);

        // First focus + ArrowRight lazily attaches roving focus and skips disabled tab 'b' -> 'c'.
        const tabA = tabs.querySelector('[data-tab-id="a"]');
        tabA.focus();
        tabA.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
        const afterArrowVal = tabs.value;
        const afterArrowFocus = document.activeElement?.dataset?.tabId ?? '';
        tabs.remove();

        // 2. Hidden mount + value/dir changes: zero FSL even across 2xRAF (ResizeObserver 0x0).
        const wrap = document.createElement('div');
        wrap.hidden = true;
        stage.append(wrap);
        const htabs = document.createElement('imp-tabs');
        htabs.variant = 'line';
        htabs.tabs = [{ id: 'a', label: 'Alpha' }, { id: 'b', label: 'Beta Long' }, { id: 'c', label: 'Gamma' }];
        htabs.value = 'a';
        counts = { rect: 0, anim: 0, style: 0 };
        spy = true;
        wrap.append(htabs);
        htabs.value = 'b';
        htabs.setAttribute('dir', 'rtl');
        htabs.removeAttribute('dir');
        await twoRaf();
        const hiddenCalls = { ...counts };
        spy = false;

        // Reveal: ResizeObserver places indicator flush over active tab 'b'.
        wrap.hidden = false;
        await twoRaf();
        const hind = htabs.querySelector('[data-part="indicator"]');
        const hir = hind.getBoundingClientRect();
        const har = htabs.querySelector('[data-tab-id="b"]').parentElement.querySelector('[data-part="anchor"]').getBoundingClientRect();
        const revealHidden = Boolean(hind.hidden);
        const revealDelta = Math.max(Math.abs(hir.left - har.left), Math.abs(hir.width - har.width));
        wrap.remove();

        // 3. Mount + immediate unmount cancels pending indicator rAF and disconnects observers.
        const qtabs = document.createElement('imp-tabs');
        qtabs.tabs = [{ id: 'x', label: 'X' }];
        qtabs.value = 'x';
        stage.append(qtabs);
        qtabs.remove();
        return {
          mountVis, initTabIdx, afterRafAnim, visDelta, visHidden,
          afterArrowVal, afterArrowFocus, hiddenCalls, revealHidden, revealDelta,
          unmountRafs: window.__AUDIT.rafs(), unmountObservers: window.__AUDIT.observers(),
        };
      } finally {
        Element.prototype.getBoundingClientRect = origRect;
        Element.prototype.getAnimations = origAnim;
        window.getComputedStyle = origStyle;
      }
    `);
    assert.deepEqual(res.mountVis, { rect: 0, anim: 0, style: 0 }, 'visible <imp-tabs> mount must cause zero sync FSL');
    assert.deepEqual(res.initTabIdx, [0, -1, -1], 'initial roving tabindex set before first focus');
    assert.equal(res.afterRafAnim, 0, 'initial indicator placement must not call getAnimations() without an active glide');
    assert.equal(res.visHidden, false);
    assert.ok(res.visDelta <= 1, `visible indicator delta ${res.visDelta}px > 1px`);
    assert.equal(res.afterArrowVal, 'c');
    assert.equal(res.afterArrowFocus, 'c');
    assert.deepEqual(res.hiddenCalls, { rect: 0, anim: 0, style: 0 }, 'hidden <imp-tabs> must cause zero FSL');
    assert.equal(res.revealHidden, false);
    assert.ok(res.revealDelta <= 1, `revealed indicator delta ${res.revealDelta}px > 1px`);
    assert.equal(res.unmountRafs, 0, 'unmount before rAF must cancel pending indicator rAF');
    assert.equal(res.unmountObservers, 0, 'unmount must disconnect ResizeObserver');
  });
});
