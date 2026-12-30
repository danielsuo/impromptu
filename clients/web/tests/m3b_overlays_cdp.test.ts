/**
 * Real headless Chrome CDP Tier-A behavioral, motion-continuity, Top-Layer, WCAG AA/AAA,
 * RTL, coarse-pointer (>= 44px), gallery-fixture, and zero-leak suite for all 8 M3b overlays:
 * `<imp-select>`, `<imp-menu>`, `<imp-popover>`, `<imp-tooltip>`, `<imp-dialog>`,
 * `<imp-sheet>`, `<imp-drawer>`, and `<imp-toast>` + `toast()`.
 *
 * Honors `IMP_REQUIRE_CDP=1` fail-closed, `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT` with zero
 * leaked processes or temp dirs.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const OVERLAYS = ['select', 'menu', 'popover', 'tooltip', 'dialog', 'sheet', 'drawer', 'toast'] as const;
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
<html lang="en" data-theme="default" data-mode="light">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M3b Overlays CDP Verification</title>
<link rel="stylesheet" href="/ui/theme/index.css">
${OVERLAYS.map((n) => `<link rel="stylesheet" href="/ui/components/${n}.css">`).join('\n')}
<style>
  html, body { inline-size: 100%; block-size: 100%; margin: 0; padding: 0; }
  #stage { position: relative; inline-size: 100%; block-size: 100%; padding: 24px; }
</style>
<script>
(() => {
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  let seq = 1;
  const cap = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
  const tracked = (t) => t === window || t === document || (window.visualViewport && t === window.visualViewport);
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (fn && tracked(this)) {
      const c = cap(opts);
      const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
      if (!(sig && sig.aborted)) {
        const dup = [...live.values()].some((e) => e.target === this && e.type === type && e.fn === fn && e.capture === c);
        if (!dup) {
          const id = seq++;
          const label = this === window ? 'window' : this === document ? 'document' : 'visualViewport';
          live.set(id, { target: this, label, type, fn, capture: c });
          if (sig) origAdd.call(sig, 'abort', () => live.delete(id), { once: true });
          if (opts && typeof opts === 'object' && opts.once) {
            const wrapped = function(...args) { live.delete(id); return typeof fn === 'function' ? fn.apply(this, args) : fn.handleEvent(args[0]); };
            live.get(id).wrapped = wrapped;
            return origAdd.call(this, type, wrapped, opts);
          }
        }
      }
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    if (fn && tracked(this)) {
      const c = cap(opts);
      for (const [id, e] of live) {
        if (e.target === this && e.type === type && e.fn === fn && e.capture === c) {
          live.delete(id);
          if (e.wrapped) return origRem.call(this, type, e.wrapped, opts);
          break;
        }
      }
    }
    return origRem.call(this, type, fn, opts);
  };
  window.__globalListeners = () => [...live.values()].map((e) => e.label + ':' + e.type + (e.capture ? ':cap' : ''));
  window.__pageErrors = [];
  origAdd.call(window, 'error', (e) => window.__pageErrors.push(String(e.message || e)));
  origAdd.call(window, 'unhandledrejection', (e) => window.__pageErrors.push(String(e.reason || e)));
})();
</script>
</head>
<body><main id="stage"></main></body>
</html>`;

function resolveStatic(urlPath: string): { body: string; mime: string } | null {
  if (urlPath === '/' || urlPath === '/index.html') return { body: INDEX_HTML, mime: 'text/html; charset=utf-8' };
  if (urlPath === '/favicon.ico') return { body: '', mime: 'image/x-icon' };
  if (urlPath.includes('..')) return null;

  const themeMatch = /^\/ui\/theme\/((?:themes\/)?[a-z0-9_-]+\.css)$/.exec(urlPath);
  if (themeMatch?.[1]) {
    const p = resolve(UI_DIR, 'theme', themeMatch[1]);
    if (existsSync(p)) return { body: readFileSync(p, 'utf8'), mime: 'text/css; charset=utf-8' };
  }
  const compCss = /^\/ui\/components\/([a-z0-9_-]+\.css)$/.exec(urlPath);
  if (compCss?.[1]) {
    const p = resolve(UI_DIR, 'components', compCss[1]);
    if (existsSync(p)) return { body: readFileSync(p, 'utf8'), mime: 'text/css; charset=utf-8' };
  }
  const compJs = /^\/ui\/components\/([a-z0-9_-]+\.js)$/.exec(urlPath);
  if (compJs?.[1]) {
    const p = resolve(UI_DIR, 'components', 'dist', compJs[1]);
    if (existsSync(p)) return { body: readFileSync(p, 'utf8'), mime: 'text/javascript; charset=utf-8' };
  }
  const coreJs = /^\/ui\/core\/([a-z0-9_-]+\.js)$/.exec(urlPath);
  if (coreJs?.[1]) {
    const p = resolve(UI_DIR, 'core', 'dist', coreJs[1]);
    if (existsSync(p)) return { body: readFileSync(p, 'utf8'), mime: 'text/javascript; charset=utf-8' };
  }
  const sdkJs = /^\/ui\/sdk\/([a-z0-9_-]+\.js)$/.exec(urlPath);
  if (sdkJs?.[1]) {
    const p = resolve(UI_DIR, 'sdk', 'dist', sdkJs[1]);
    if (existsSync(p)) return { body: readFileSync(p, 'utf8'), mime: 'text/javascript; charset=utf-8' };
  }
  const fixMatch = /^\/ui\/gallery\/fixtures\/([a-z0-9_-]+\.fixture)\.js$/.exec(urlPath);
  if (fixMatch?.[1]) {
    const p = resolve(UI_DIR, 'gallery', 'fixtures', `${fixMatch[1]}.ts`);
    if (existsSync(p)) {
      const stripped = stripTypeScriptTypes(readFileSync(p, 'utf8')).replace(
        /(from\s+['"]\.\.\/\.\.\/(?:components|core)\/[a-z0-9_-]+)(['"])|(import\s+['"]\.\.\/\.\.\/(?:components|core)\/[a-z0-9_-]+)(['"])/g,
        (_m, a, b, c, d) => (a ? `${a}.js${b}` : `${c}.js${d}`),
      );
      return { body: stripped, mime: 'text/javascript; charset=utf-8' };
    }
  }
  return null;
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  readonly consoleErrors: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: unknown;
        error?: { message?: string };
      };
      if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        this.consoleErrors.push(JSON.stringify(msg.params['args']));
      }
      if (msg.method === 'Runtime.exceptionThrown') {
        this.consoleErrors.push(JSON.stringify(msg.params));
      }
      if (msg.id !== undefined) {
        const entry = this.pending.get(msg.id);
        if (!entry) return;
        this.pending.delete(msg.id);
        if (msg.error) entry.reject(new Error(msg.error.message ?? 'CDP error'));
        else entry.resolve(msg.result);
      }
    });
  }

  static async connect(wsUrl: string): Promise<CdpSession> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
    });
    return new CdpSession(ws);
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, { resolve: res as (v: unknown) => void, reject: rej });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(body: string): Promise<T> {
    const out = await this.send<{
      result?: { value?: T; description?: string };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    }>('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (out.exceptionDetails) {
      throw new Error(out.exceptionDetails.exception?.description ?? out.exceptionDetails.text ?? 'Eval failed');
    }
    return out.result?.value as T;
  }

  close(): void {
    try { this.ws.close(); } catch { /* noop */ }
  }
}

async function launchChrome(chromeBin: string, profileDir: string, url: string): Promise<{ proc: ChildProcess; cdp: CdpSession }> {
  const proc = spawn(chromeBin, [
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
    const tm = setTimeout(() => rej(new Error(`Timed out waiting for Chrome DevTools WS: ${buf}`)), 15_000);
    proc.stderr?.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
      if (m?.[1]) { clearTimeout(tm); res(m[1]); }
    });
    proc.once('exit', (code) => { clearTimeout(tm); rej(new Error(`Chrome exited (${code}): ${buf}`)); });
  });

  const httpBase = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
  const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
  const page = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
  assert.ok(page?.webSocketDebuggerUrl, 'expected page target from Chrome');

  const cdp = await CdpSession.connect(page.webSocketDebuggerUrl);
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Page.bringToFront');
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
  await cdp.send('Page.navigate', { url });
  await cdp.eval(`
    if (document.readyState !== 'complete') {
      await new Promise((r) => window.addEventListener('load', r, { once: true }));
    }
    window.__m3b = {
      select: await import('/ui/components/select.js'),
      menu: await import('/ui/components/menu.js'),
      popover: await import('/ui/components/popover.js'),
      tooltip: await import('/ui/components/tooltip.js'),
      dialog: await import('/ui/components/dialog.js'),
      sheet: await import('/ui/components/sheet.js'),
      drawer: await import('/ui/components/drawer.js'),
      toast: await import('/ui/components/toast.js'),
      key: await import('/ui/core/key.js'),
      doors: await import('/ui/core/doors.js'),
      focus: await import('/ui/core/focus.js'),
      drivable: await import('/ui/core/drivable.js'),
      dispatch: await import('/ui/core/dispatch.js'),
    };
    window.__baselineListeners = window.__globalListeners().slice();
    window.__sleep = (ms) => new Promise((r) => setTimeout(r, ms));
    window.__raf = (n = 1) => new Promise((r) => {
      const step = (k) => k <= 0 ? r() : requestAnimationFrame(() => step(k - 1));
      step(n);
    });
    window.__resetStage = async () => {
      window.__m3b.toast.clearToasts();
      window.__m3b.tooltip.resetTooltipHandoff();
      document.getElementById('stage').replaceChildren();
      for (const el of [...document.body.children]) {
        if (el.id !== 'stage') el.remove();
      }
      document.documentElement.setAttribute('dir', 'ltr');
      document.documentElement.setAttribute('data-theme', 'default');
      document.documentElement.setAttribute('data-mode', 'light');
      document.documentElement.removeAttribute('data-contrast');
      document.documentElement.style.cssText = '';
      await window.__raf(2);
    };
  `);
  return { proc, cdp };
}

describe('M3b overlays headless Chrome CDP verification', () => {
  const chromeBin = findChrome();
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let tmpDir: string | null = null;

  before(async () => {
    if (!chromeBin) {
      if (REQUIRE_CDP) assert.fail('IMP_REQUIRE_CDP=1 but no Chrome binary found');
      return;
    }
    const tmpBase = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpBase, { recursive: true });
    tmpDir = mkdtempSync(join(tmpBase, 'imp-m3b-cdp-'));

    server = createServer((req, res) => {
      const path = (req.url ?? '/').split('?')[0] ?? '/';
      const hit = resolveStatic(path);
      if (!hit) { res.writeHead(404); res.end('not found'); return; }
      res.writeHead(200, { 'content-type': hit.mime, 'cache-control': 'no-store' });
      res.end(hit.body);
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    const port = (server.address() as AddressInfo).port;
    const launched = await launchChrome(chromeBin, tmpDir, `http://127.0.0.1:${port}/`);
    chrome = launched.proc;
    cdp = launched.cdp;
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGKILL');
      await new Promise<void>((r) => chrome!.once('exit', () => r()));
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  it('1. <imp-select>: grouped listbox, keyboard/typeahead, form-compatible, 0px width/9-state jitter & drivable', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const form = document.createElement('form');
      const sel = document.createElement('imp-select');
      sel.name = 'density';
      sel.placeholder = 'Pick';
      sel.options = [
        { label: 'Compact', options: [{ value: 'xs', label: 'A' }, { value: 'sm', label: 'Small' }] },
        { label: 'Wide', options: [
          { value: 'off', label: 'Disabled choice', disabled: true },
          { value: 'xl', label: 'Extra-wide descriptive selection label' },
          { value: 'mg', label: 'Magenta' },
        ] },
      ];
      form.append(sel);
      stage.append(form);
      await window.__raf(2);

      const trig = sel.querySelector('[role="combobox"]');
      const wEmpty = Math.round(sel.getBoundingClientRect().width * 100) / 100;
      sel.value = 'xs';
      const wShort = Math.round(sel.getBoundingClientRect().width * 100) / 100;
      sel.value = 'xl';
      const wLong = Math.round(sel.getBoundingClientRect().width * 100) / 100;
      sel.value = '';
      const wBack = Math.round(sel.getBoundingClientRect().width * 100) / 100;

      // 9-state bounding-box invariance (rest, hover, pressed, focus, selected, disabled, loading, empty, invalid).
      const boxStr = () => {
        const b = sel.getBoundingClientRect();
        return Math.round(b.width) + 'x' + Math.round(b.height);
      };
      const boxes = [];
      boxes.push(boxStr()); // rest
      trig.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true })); boxes.push(boxStr()); // hover
      trig.setAttribute('data-pressed', ''); boxes.push(boxStr()); trig.removeAttribute('data-pressed'); // pressed
      trig.focus(); boxes.push(boxStr()); // focus
      sel.value = 'sm'; boxes.push(boxStr()); // selected
      sel.invalid = true; boxes.push(boxStr()); sel.invalid = false; // invalid
      sel.loading = true; boxes.push(boxStr()); sel.loading = false; // loading
      sel.disabled = true; boxes.push(boxStr()); sel.disabled = false; // disabled
      sel.value = ''; boxes.push(boxStr()); // empty (unselected placeholder)

      // Keyboard open + roving + skip disabled + typeahead + Enter commit + change event.
      const changes = [];
      sel.addEventListener('imp-change', (e) => changes.push(e.detail.value));
      trig.focus();
      trig.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      await window.__raf(2);
      const lb = document.querySelector('[role="listbox"]');
      const popOpen = Boolean(lb && lb.matches(':popover-open'));
      const ownerMatch = lb?.getAttribute('data-anchor-owner') === trig.id;
      const groups = lb ? lb.querySelectorAll('[role="group"][aria-labelledby]').length : 0;
      const lbW = lb ? lb.offsetWidth : 0;
      const trigW = trig.offsetWidth;

      // Typeahead 'm' jumps to 'Magenta' (skips disabled), Enter commits and closes + restores focus.
      lb.dispatchEvent(new KeyboardEvent('keydown', { key: 'm', bubbles: true }));
      const activeDesc = trig.getAttribute('aria-activedescendant') || '';
      document.activeElement.click();
      await window.__raf(2);
      const afterCommit = sel.value;
      const focusBack = document.activeElement === trig;
      const formVal = new FormData(form).get('density');

      // Closed typeahead 'e' selects 'xl'.
      trig.dispatchEvent(new KeyboardEvent('keydown', { key: 'e', bubbles: true }));
      const closedTypeahead = sel.value;

      // Drivable select.set + two-way undo via defaultDispatcher.
      const cmdRes = await window.__m3b.dispatch.dispatch('select.set', { value: 'xs' }, { target: sel, actor: 'human' });
      const drvSet = cmdRes.ok ? sel.value : 'err:' + cmdRes.error.code;
      await window.__m3b.dispatch.defaultDispatcher.undoStack.undo();
      const drvUndo = sel.value;

      // Form reset restores default value ('').
      form.reset();
      const afterReset = sel.value;

      // R1 P1 #8: select.set undo from initial '' restores '' & emits imp-change; typeahead matches selected option; disabled/loading reject selectValue/select.set/open.
      const fromEmpty = await window.__m3b.dispatch.dispatch('select.set', { value: 'xs' }, { target: sel, actor: 'human' });
      const setFromEmpty = fromEmpty.ok ? sel.value : 'err';
      await window.__m3b.dispatch.defaultDispatcher.undoStack.undo();
      const undoToEmpty = sel.value;

      sel.selectValue('xs'); // label "A" (selected -> CSS ::before checkmark, zero textContent pollution)
      await window.__sleep(520); // Let prior typeahead buffer expire cleanly.
      sel.show();
      await window.__raf(2);
      const allOpts = [...lb.querySelectorAll('[role="option"]')];
      allOpts[allOpts.length - 1].focus();
      lb.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
      const typeaheadHitsSelected = document.activeElement?.getAttribute('data-value') === 'xs';
      sel.hide();
      await window.__sleep(220);

      form.reset();
      const chBefore = changes.length;
      sel.disabled = true;
      const disDirect = sel.selectValue('mg');
      await window.__m3b.dispatch.dispatch('select.set', { value: 'mg' }, { target: sel, actor: 'human' });
      sel.setAttribute('open', '');
      const disBlocked = !disDirect && sel.value === '' && !sel.open && changes.length === chBefore;
      sel.disabled = false;
      sel.loading = true;
      const loadBlocked = !sel.selectValue('mg') && sel.value === '' && changes.length === chBefore;
      sel.loading = false;

      return {
        wEmpty, wShort, wLong, wBack,
        uniqueBoxes: [...new Set(boxes)],
        popOpen, ownerMatch, groups, matchWidthOk: lbW >= trigW - 1, lbW, trigW,
        hasActiveDesc: activeDesc.length > 0,
        afterCommit, changes, focusBack, formVal, closedTypeahead,
        drvSet, drvUndo, afterReset,
        setFromEmpty, undoToEmpty, typeaheadHitsSelected, disBlocked, loadBlocked,
        ariaExpandedClosed: trig.getAttribute('aria-expanded'),
      };
    `);
    assert.equal(r['wEmpty'], r['wShort'], 'select width invariant empty vs short');
    assert.equal(r['wShort'], r['wLong'], 'select width invariant short vs longest option');
    assert.equal(r['wLong'], r['wBack'], 'select width invariant back to placeholder');
    assert.equal((r['uniqueBoxes'] as string[]).length, 1, `0px 9-state shift: ${JSON.stringify(r['uniqueBoxes'])}`);
    assert.equal(r['popOpen'], true);
    assert.equal(r['ownerMatch'], true);
    assert.equal(r['groups'], 2);
    assert.equal(r['matchWidthOk'], true, `lbW=${r['lbW']} vs trigW=${r['trigW']}`);
    assert.equal(r['hasActiveDesc'], true);
    assert.equal(r['afterCommit'], 'mg');
    assert.equal(r['focusBack'], true);
    assert.equal(r['formVal'], 'mg');
    assert.equal(r['closedTypeahead'], 'xl');
    assert.deepEqual(r['changes'], ['mg', 'xl', 'xs', 'xl', 'xs', '', 'xs']);
    assert.equal(r['drvSet'], 'xs');
    assert.equal(r['drvUndo'], 'xl');
    assert.equal(r['afterReset'], '');
    assert.equal(r['setFromEmpty'], 'xs');
    assert.equal(r['undoToEmpty'], '');
    assert.equal(r['typeaheadHitsSelected'], true);
    assert.equal(r['disBlocked'], true);
    assert.equal(r['loadBlocked'], true);
    assert.equal(r['ariaExpandedClosed'], 'false');
  });

  it('1b. <imp-select>: preserveDom live sync, Home/End, Escape isolation, label guard, size=sm fit & mobile edge clamping', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const orig = await cdp.eval<{ w: number; h: number }>(`return { w: window.innerWidth, h: window.innerHeight };`);
    try {
      const r = await cdp.eval<Record<string, unknown>>(`
        await window.__resetStage();
        const stage = document.getElementById('stage');
        const roErrs = [];
        const onErr = (e) => { if (String(e.message || '').includes('ResizeObserver')) roErrs.push(e.message); };
        window.addEventListener('error', onErr);

        const wrap = document.createElement('div');
        let parentEsc = 0;
        wrap.addEventListener('keydown', (e) => { if (e.key === 'Escape') { parentEsc++; e.stopPropagation(); } });
        const sel = document.createElement('imp-select');
        sel.size = 'sm';
        sel.placeholder = 'Status';
        const baseOpts = [
          { value: 'todo', label: 'Todo' },
          { value: 'in_progress', label: 'In progress' },
          { value: 'needs_decision', label: 'Needs decision' },
          { value: 'off', label: 'Disabled', disabled: true },
          { value: 'done', label: 'Done' },
        ];
        sel.options = baseOpts;
        sel.value = 'todo';
        const changes = [];
        sel.addEventListener('imp-change', (e) => changes.push(e.detail.value));
        wrap.append(sel);
        stage.append(wrap);
        await window.__raf(2);

        // Closed End opens and focuses last enabled option; size=sm popup does not clip longest label.
        sel.triggerElement.focus();
        sel.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true, cancelable: true }));
        await window.__raf(2);
        const endFocused = document.activeElement?.getAttribute('data-value');
        const endNode = document.activeElement;
        const smClipped = [...sel.popupElement.querySelectorAll('.imp-select-opt-label')].some((s) => s.scrollWidth > s.clientWidth + 1);

        // Identical options reassign preserves exact DOM node, open state, focus & emits 0 events.
        sel.options = baseOpts.map((o) => ({ ...o }));
        const sameNodeKept = sel.open && document.activeElement === endNode;

        // Programmatic value sync + changed options while open keep menu open, keyboard highlight & 0 spurious events.
        sel.value = 'in_progress';
        const afterValKeep = sel.open && document.activeElement?.getAttribute('data-value') === 'done'
          && document.activeElement?.getAttribute('tabindex') === '0';
        sel.options = [...baseOpts, { value: 'archived', label: 'Archived' }];
        await window.__raf(2);
        const afterOptsKeep = sel.open && document.activeElement?.getAttribute('data-value') === 'done'
          && sel.triggerElement.getAttribute('aria-activedescendant') === document.activeElement?.id
          && sel.value === 'in_progress';
        const spuriousChanges = changes.length;

        // Escape closes popup without triggering ancestor Escape listener.
        document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await window.__raf(2);
        const escIsolated = !sel.open && parentEsc === 0 && document.activeElement === sel.triggerElement;

        // Closed Home opens and focuses first enabled option.
        sel.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }));
        await window.__raf(2);
        const homeFocused = document.activeElement?.getAttribute('data-value');
        sel.hide();

        // Implicit <label> wrap does not re-open popup when clicking an option.
        const lbl = document.createElement('label');
        const lsel = document.createElement('imp-select');
        lsel.options = [{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }];
        lsel.value = 'a';
        lbl.append('Pick', lsel);
        stage.append(lbl);
        lsel.show();
        await window.__raf(2);
        lsel.popupElement.querySelector('[data-value="b"]').click();
        await window.__raf(2);
        const labelWrapOk = lsel.value === 'b' && !lsel.open;

        window.removeEventListener('error', onErr);
        return { endFocused, smClipped, sameNodeKept, afterValKeep, afterOptsKeep, spuriousChanges, escIsolated, homeFocused, labelWrapOk, roErrs };
      `);
      assert.equal(r['endFocused'], 'done');
      assert.equal(r['smClipped'], false, 'size="sm" popup must not clip option labels');
      assert.equal(r['sameNodeKept'], true);
      assert.equal(r['afterValKeep'], true);
      assert.equal(r['afterOptsKeep'], true);
      assert.equal(r['spuriousChanges'], 0);
      assert.equal(r['escIsolated'], true);
      assert.equal(r['homeFocused'], 'todo');
      assert.equal(r['labelWrapOk'], true);
      assert.deepEqual(r['roErrs'], []);

      for (const [width, height] of [[375, 812], [443, 862]] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: true });
        const m = await cdp.eval<Record<string, unknown>>(`
          await window.__resetStage();
          const stage = document.getElementById('stage');
          const roErrs = [];
          const onErr = (e) => { if (String(e.message || '').includes('ResizeObserver')) roErrs.push(e.message); };
          window.addEventListener('error', onErr);
          const sel = document.createElement('imp-select');
          sel.size = 'sm';
          sel.style.cssText = 'position:fixed;right:8px;bottom:12px;max-inline-size:160px';
          sel.options = Array.from({ length: 30 }, (_, i) => ({
            value: 'v' + i,
            label: i === 0 ? 'Very long option label that must ellipsize cleanly without overflowing narrow mobile viewports' : 'Option ' + i,
          }));
          sel.value = 'v0';
          stage.append(sel);
          await window.__raf(2);
          sel.show();
          await window.__sleep(200);
          const pr = sel.popupElement.getBoundingClientRect();
          const tr = sel.triggerElement.getBoundingClientRect();
          const cs = getComputedStyle(sel.popupElement);
          const firstLbl = sel.popupElement.querySelector('.imp-select-opt-label');
          const res = {
            inVp: pr.left >= 0 && pr.top >= 0 && pr.right <= window.innerWidth + 0.5 && pr.bottom <= window.innerHeight + 0.5,
            flipped: pr.bottom <= tr.top + 1,
            scrollable: sel.popupElement.scrollHeight > sel.popupElement.clientHeight,
            overscroll: cs.overscrollBehaviorY,
            ellipsis: getComputedStyle(firstLbl).textOverflow === 'ellipsis' && firstLbl.scrollWidth > firstLbl.clientWidth,
            noNative: document.querySelectorAll('select').length === 0,
            noOverflow: document.documentElement.scrollWidth <= window.innerWidth,
            roErrs,
          };
          sel.hide();
          window.removeEventListener('error', onErr);
          return res;
        `);
        assert.equal(m['inVp'], true, `${width}x${height} popup stays in viewport`);
        assert.equal(m['flipped'], true, `${width}x${height} bottom-edge popup flips upward`);
        assert.equal(m['scrollable'], true, `${width}x${height} long list scrolls internally`);
        assert.equal(m['overscroll'], 'contain');
        assert.equal(m['ellipsis'], true, `${width}x${height} long option ellipsizes`);
        assert.equal(m['noNative'], true);
        assert.equal(m['noOverflow'], true);
        assert.deepEqual(m['roErrs'], []);
      }
    } finally {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: orig.w, height: orig.h, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    }
  });

  it('1c. <imp-select>: 20x300 closed options stay O(controls) DOM/listeners, lazy-mount on open, prune on exit & preserve parity', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    await cdp.send('Performance.enable');
    const readMetrics = async (): Promise<{ nodes: number; listeners: number }> => {
      await cdp!.send('HeapProfiler.collectGarbage');
      const res = await cdp!.send('Performance.getMetrics') as { metrics: Array<{ name: string; value: number }> };
      const map = new Map(res.metrics.map((m) => [m.name, m.value]));
      return { nodes: map.get('Nodes') ?? 0, listeners: map.get('JSEventListeners') ?? 0 };
    };

    await cdp.eval(`await window.__resetStage(); await window.__raf(2);`);
    const base = await readMetrics();

    const closed = await cdp.eval<Record<string, unknown>>(`
      const stage = document.getElementById('stage');
      const form = document.createElement('form');
      const mkOpts = (n) => [
        {
          label: 'Alpha',
          options: Array.from({ length: Math.floor(n / 2) }, (_, i) => ({
            value: 'a-' + i,
            label: i === 0 ? 'A' : i === 1 ? 'Extra-wide   model\u00a0label for zero-jitter sizing ' + i : 'Alpha model ' + String(i).padStart(3, '0'),
            disabled: i === 2,
          })),
        },
        {
          label: 'Beta',
          options: Array.from({ length: n - Math.floor(n / 2) }, (_, i) => ({
            value: 'b-' + i,
            label: i === 0 ? 'Zebra final pick' : i === 1 ? 'WWWWWWWWWWWWWWWWWWWWWWWWWWWW' : 'Beta model ' + String(i).padStart(3, '0'),
          })),
        },
      ];
      const opts = mkOpts(300);
      const t0 = performance.now();
      const sels = [];
      for (let i = 0; i < 20; i++) {
        const sel = document.createElement('imp-select');
        sel.name = 'm' + i;
        sel.placeholder = 'Pick model';
        sel.setAttribute('aria-label', 'Model ' + i);
        sel.options = opts;
        sel.value = i % 2 === 0 ? 'a-10' : 'b-0';
        form.append(sel);
        sels.push(sel);
      }
      stage.append(form);
      await window.__raf(2);
      const mountMs = performance.now() - t0;

      // Programmatic .value & .options updates while closed never mount option DOM and keep 0px width jitter.
      const s0 = sels[0];
      const wInit = Math.round(s0.getBoundingClientRect().width * 100) / 100;
      const lblInit = s0.querySelector('.imp-select-value').textContent;
      s0.value = 'a-0';
      const wShort = Math.round(s0.getBoundingClientRect().width * 100) / 100;
      s0.value = 'a-1';
      const wLong = Math.round(s0.getBoundingClientRect().width * 100) / 100;
      s0.value = 'b-1';
      const wWide = Math.round(s0.getBoundingClientRect().width * 100) / 100;
      s0.value = '';
      const wEmpty = Math.round(s0.getBoundingClientRect().width * 100) / 100;
      const hasPlaceholder = s0.triggerElement.hasAttribute('data-placeholder');

      // Closed typeahead works without mounting options.
      const changes = [];
      s0.addEventListener('imp-change', (e) => changes.push(e.detail.value));
      s0.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', bubbles: true, cancelable: true }));
      const afterTypeahead = s0.value;
      const lblTypeahead = s0.querySelector('.imp-select-value').textContent;

      // Updating .options while closed updates selected label & avoids JSON.stringify.
      const origStringify = JSON.stringify;
      let stringifyCalls = 0;
      JSON.stringify = (...args) => { stringifyCalls++; return origStringify(...args); };
      try {
        s0.options = mkOpts(300); // identical
        const nextOpts = mkOpts(300);
        nextOpts[1].options[0] = { value: 'b-0', label: 'Zebra renamed' };
        s0.options = nextOpts;
      } finally {
        JSON.stringify = origStringify;
      }
      const lblRenamed = s0.querySelector('.imp-select-value').textContent;
      const formVal = new FormData(form).get('m0');
      const ariaOk = s0.triggerElement.getAttribute('role') === 'combobox'
        && s0.triggerElement.getAttribute('aria-haspopup') === 'listbox'
        && s0.triggerElement.getAttribute('aria-expanded') === 'false'
        && s0.triggerElement.getAttribute('aria-controls') === s0.popupElement.id
        && s0.popupElement.getAttribute('role') === 'listbox'
        && s0.popupElement.hidden === true;

      let totalNodes = 0;
      const walker = document.createTreeWalker(form, NodeFilter.SHOW_ALL);
      while (walker.nextNode()) totalNodes++;
      const optionEls = form.querySelectorAll('[role="option"]').length;
      const sizerChildren = s0.querySelector('.imp-select-sizer').childNodes.length;
      const sizerSpans = s0.querySelectorAll('.imp-select-sizer > span').length;
      return {
        mountMs, totalNodes, optionEls, sizerChildren, sizerSpans,
        wInit, wShort, wLong, wWide, wEmpty, hasPlaceholder,
        lblInit, afterTypeahead, lblTypeahead, lblRenamed, formVal, changes, stringifyCalls, ariaOk,
      };
    `);
    const afterClosed = await readMetrics();
    const closedDeltaNodes = afterClosed.nodes - base.nodes;
    const closedDeltaListeners = afterClosed.listeners - base.listeners;

    t.diagnostic(
      `20x300 closed: domNodes=${closed['totalNodes']} blinkDeltaNodes=${closedDeltaNodes} ` +
      `blinkDeltaListeners=${closedDeltaListeners} optionEls=${closed['optionEls']} ` +
      `sizerSpans=${closed['sizerSpans']} mountMs=${Number(closed['mountMs']).toFixed(1)}`,
    );

    assert.equal(closed['optionEls'], 0, 'closed <imp-select> mounts 0 option elements');
    assert.equal(closed['sizerSpans'], 0, 'sizer uses 0 per-option <span> elements');
    assert.ok((closed['sizerChildren'] as number) <= 1, `sizer childNodes=${closed['sizerChildren']}`);
    // 20 controls * ~13 DOM nodes (~260) and ~20 listeners (~400) — strictly O(controls), far below 20*300=6000.
    assert.ok((closed['totalNodes'] as number) <= 400, `expected O(controls) DOM nodes <= 400, got ${closed['totalNodes']}`);
    assert.ok(closedDeltaNodes <= 500, `expected Blink delta Nodes <= 500, got ${closedDeltaNodes}`);
    assert.ok(closedDeltaListeners <= 600, `expected Blink delta JSEventListeners <= 600, got ${closedDeltaListeners}`);
    assert.equal(closed['lblInit'], 'Alpha model 010');
    assert.equal(closed['wInit'], closed['wShort'], '0px jitter init vs short');
    assert.equal(closed['wShort'], closed['wLong'], '0px jitter short vs long');
    assert.equal(closed['wLong'], closed['wWide'], '0px jitter long vs wide');
    assert.equal(closed['wWide'], closed['wEmpty'], '0px jitter wide vs empty');
    assert.equal(closed['hasPlaceholder'], true);
    assert.equal(closed['afterTypeahead'], 'b-0');
    assert.equal(closed['lblTypeahead'], 'Zebra final pick');
    assert.equal(closed['lblRenamed'], 'Zebra renamed');
    assert.equal(closed['formVal'], 'b-0');
    assert.deepEqual(closed['changes'], ['b-0']);
    assert.equal(closed['stringifyCalls'], 0, 'options equality avoids JSON.stringify');
    assert.equal(closed['ariaOk'], true);

    // Keyboard open (ArrowDown, ArrowUp, Home, End, Enter, Space) lazily mounts synchronously before focus.
    const opened = await cdp.eval<Record<string, unknown>>(`
      const sels = [...document.querySelectorAll('#stage imp-select')];
      const s0 = sels[0];
      s0.triggerElement.focus();
      s0.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      const syncCount = s0.popupElement.querySelectorAll('[role="option"]').length;
      const syncGroups = s0.popupElement.querySelectorAll('[role="group"][aria-labelledby]').length;
      const syncFocused = document.activeElement?.getAttribute('data-value');
      const syncActiveDesc = s0.triggerElement.getAttribute('aria-activedescendant') === document.activeElement?.id;
      const syncExpanded = s0.triggerElement.getAttribute('aria-expanded');
      const syncTabZeros = s0.popupElement.querySelectorAll('[role="option"][tabindex="0"]').length;
      const otherOptions = document.querySelectorAll('#stage [role="option"]').length - syncCount;
      // Roving ArrowDown moves to b-1; click commits and closes.
      s0.popupElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      const rovedVal = document.activeElement?.getAttribute('data-value');
      document.activeElement.click();
      const committedVal = s0.value;
      await window.__sleep(240);
      const afterExitOpts = s0.popupElement.querySelectorAll('[role="option"]').length;

      // ArrowUp on never-opened s1 focuses selected 'b-0'.
      const s1 = sels[1];
      s1.triggerElement.focus();
      s1.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
      const upFocused = document.activeElement?.getAttribute('data-value');
      s1.hide();

      // Home & End on never-opened s2 / s3.
      const s2 = sels[2], s3 = sels[3];
      s2.triggerElement.focus();
      s2.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }));
      const homeFocused = document.activeElement?.getAttribute('data-value');
      s2.hide();
      s3.triggerElement.focus();
      s3.triggerElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true, cancelable: true }));
      const endFocused = document.activeElement?.getAttribute('data-value');
      s3.hide();

      // Enter & Space (via native button click / key events) on never-opened s4.
      const s4 = sels[4];
      s4.triggerElement.focus();
      s4.triggerElement.click();
      const clickOpenCount = s4.popupElement.querySelectorAll('[role="option"]').length;
      const clickFocused = document.activeElement?.getAttribute('data-value');
      s4.hide();

      await window.__sleep(260);
      const allPrunedOpts = document.querySelectorAll('#stage [role="option"]').length;
      return {
        syncCount, syncGroups, syncFocused, syncActiveDesc, syncExpanded, syncTabZeros, otherOptions,
        rovedVal, committedVal, afterExitOpts, upFocused, homeFocused, endFocused,
        clickOpenCount, clickFocused, allPrunedOpts,
      };
    `);
    // Real hardware Enter (s5) & Space (s6) open never-opened selects and focus the selected option.
    for (const [idx, key, code, vk, text, expected] of [
      [5, 'Enter', 'Enter', 13, '\r', 'b-0'],
      [6, ' ', 'Space', 32, ' ', 'a-10'],
    ] as const) {
      await cdp.eval(`document.querySelectorAll('#stage imp-select')[${idx}].triggerElement.focus();`);
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text, unmodifiedText: text,
      });
      await cdp.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
      });
      const keyRes = await cdp.eval<{ count: number; focused: string | null; activeDesc: boolean }>(`
        const s = document.querySelectorAll('#stage imp-select')[${idx}];
        const out = {
          count: s.popupElement.querySelectorAll('[role="option"]').length,
          focused: document.activeElement?.getAttribute('data-value') ?? null,
          activeDesc: s.triggerElement.getAttribute('aria-activedescendant') === document.activeElement?.id,
        };
        s.hide();
        return out;
      `);
      assert.equal(keyRes.count, 300, `${code} lazily mounts 300 options`);
      assert.equal(keyRes.focused, expected, `${code} focuses selected option`);
      assert.equal(keyRes.activeDesc, true, `${code} sets aria-activedescendant`);
    }
    await cdp.eval(`await window.__sleep(260);`);
    const afterPruned = await readMetrics();
    assert.equal(opened['syncCount'], 300);
    assert.equal(opened['syncGroups'], 2);
    assert.equal(opened['syncFocused'], 'b-0');
    assert.equal(opened['syncActiveDesc'], true);
    assert.equal(opened['syncExpanded'], 'true');
    assert.equal(opened['syncTabZeros'], 1);
    assert.equal(opened['otherOptions'], 0, 'opening 1 select does not mount the other 19');
    assert.equal(opened['rovedVal'], 'b-1');
    assert.equal(opened['committedVal'], 'b-1');
    assert.equal(opened['afterExitOpts'], 0, 'grouped 300-option popup prunes after exit');
    assert.equal(opened['upFocused'], 'b-0');
    assert.equal(opened['homeFocused'], 'a-0');
    assert.equal(opened['endFocused'], 'b-149');
    assert.equal(opened['clickOpenCount'], 300);
    assert.equal(opened['clickFocused'], 'a-10');
    assert.equal(opened['allPrunedOpts'], 0, 'all closed 300-option popups pruned');
    assert.ok(
      afterPruned.nodes - base.nodes <= 500,
      `nodes returned to O(controls) after close: ${afterPruned.nodes - base.nodes}`,
    );
    assert.ok(
      afterPruned.listeners - base.listeners <= 600,
      `listeners returned to O(controls) after close: ${afterPruned.listeners - base.listeners}`,
    );

    // Small (<= 16) select starts empty, retains inert option DOM briefly/after exit, and re-binds cleanly on reopen.
    const small = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const sel = document.createElement('imp-select');
      sel.options = [{ value: 'x', label: 'One' }, { value: 'y', label: 'Two' }];
      sel.value = 'x';
      stage.append(sel);
      const beforeOpen = sel.querySelectorAll('[role="option"]').length;
      sel.show();
      await window.__raf(1);
      sel.hide();
      await window.__sleep(220);
      const afterCloseVals = [...sel.querySelectorAll('[role="option"]')].map((o) => o.dataset.value);
      // Re-open must re-attach press handlers so clicking commits.
      sel.show();
      await window.__raf(1);
      sel.popupElement.querySelector('[data-value="y"]').click();
      const reopenedVal = sel.value;
      await window.__sleep(220);
      // Updating options while closed clears stale retained DOM.
      sel.options = [{ value: 'z', label: 'Three' }];
      const afterStaleUpdate = sel.querySelectorAll('[role="option"]').length;
      // Updating options mid-exit clears stale retained DOM once exit finishes and renders fresh on reopen.
      sel.show();
      await window.__raf(1);
      sel.hide();
      sel.options = [{ value: 'w', label: 'Four' }];
      await window.__sleep(220);
      const afterExitUpdate = sel.querySelectorAll('[role="option"]').length;
      sel.show();
      const freshVals = [...sel.querySelectorAll('[role="option"]')].map((o) => o.dataset.value);
      return { beforeOpen, afterCloseVals, reopenedVal, afterStaleUpdate, afterExitUpdate, freshVals };
    `);
    assert.equal(small['beforeOpen'], 0);
    assert.deepEqual(small['afterCloseVals'], ['x', 'y']);
    assert.equal(small['reopenedVal'], 'y');
    assert.equal(small['afterStaleUpdate'], 0);
    assert.equal(small['afterExitUpdate'], 0);
    assert.deepEqual(small['freshVals'], ['w']);
  });

  it('2. <imp-menu>: roving/typeahead, checkbox/radio, shortcut hints, nested submenu, context menu & drivable', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const btn = document.createElement('button');
      btn.id = 'menu-anchor';
      btn.textContent = 'Actions';
      const menu = document.createElement('imp-menu');
      menu.anchor = btn;
      const kac = new AbortController();
      const engine = window.__m3b.key.createKeyEngine({ platform: 'mac', signal: kac.signal, target: null, onDispatch: () => {} });
      engine.register([{ chord: 'Mod+d', command: 'item.dup' }], { signal: kac.signal });
      menu.keyEngine = engine;
      menu.items = [
        { id: 'dup', label: 'Duplicate', command: 'item.dup' },
        { id: 'dis', label: 'Disabled', disabled: true },
        { kind: 'separator' },
        { id: 'wrap', kind: 'checkbox', label: 'Wrap lines', checked: false },
        { id: 'r1', kind: 'radio', group: 'sort', label: 'Name', checked: true },
        { id: 'r2', kind: 'radio', group: 'sort', label: 'Updated', checked: false },
        { kind: 'submenu', id: 'exp', label: 'Export', items: [
          { id: 'exp-locked', label: 'Locked', disabled: true },
          { id: 'exp-csv', label: 'CSV' },
          { id: 'exp-json', label: 'JSON' },
        ] },
        { kind: 'submenu', id: 'dis-sub', label: 'Restricted', disabled: true, items: [
          { id: 'secret', label: 'Secret' },
        ] },
      ];
      stage.append(btn, menu);
      const actions = [];
      const changes = [];
      menu.addEventListener('imp-action', (e) => actions.push(e.detail.id));
      menu.addEventListener('imp-change', (e) => changes.push(e.detail.group ? { id: e.detail.id, group: e.detail.group, value: e.detail.value } : { id: e.detail.id, checked: e.detail.checked }));

      btn.focus();
      menu.open = true;
      await window.__raf(2);
      const isTop = menu.matches(':popover-open');
      const ownerAttr = menu.getAttribute('data-anchor-owner');
      const dupEl = menu.querySelector('[data-item-id="dup"]');
      const shortcutHint = dupEl?.getAttribute('aria-keyshortcuts') || '';
      const firstFocused = document.activeElement === dupEl;

      // ArrowDown skips disabled & separator -> lands on 'wrap'.
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      const skippedToWrap = document.activeElement?.getAttribute('data-item-id') === 'wrap';

      // Space toggles checkbox (stays open via keepOpen or click/Enter).
      document.activeElement.click();
      await window.__raf(1);
      menu.open = true;
      await window.__raf(1);
      const wrapChecked = menu.querySelector('[data-item-id="wrap"]')?.getAttribute('aria-checked');

      // Radio exclusive selection.
      menu.querySelector('[data-item-id="r2"]').click();
      await window.__raf(1);
      menu.open = true;
      await window.__raf(1);
      const r1Checked = menu.querySelector('[data-item-id="r1"]')?.getAttribute('aria-checked');
      const r2Checked = menu.querySelector('[data-item-id="r2"]')?.getAttribute('aria-checked');

      // Typeahead 'e' jumps to 'Export', ArrowRight opens submenu, ArrowLeft closes ONLY submenu & returns focus.
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'e', bubbles: true }));
      const onExport = document.activeElement?.getAttribute('data-item-id') === 'exp';
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      await window.__raf(2);
      const sub1 = [...document.querySelectorAll('imp-menu')].find((s) => s !== menu && s.open);
      const subOpened = Boolean(sub1 && sub1.matches(':popover-open'));
      const subFocus = document.activeElement?.getAttribute('data-item-id');
      sub1.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
      await window.__raf(2);
      const backOnExport = menu.open && document.activeElement?.getAttribute('data-item-id') === 'exp';

      // Reopen submenu and invoke 'exp-json' -> bubbles imp-action on root & closes all.
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      await window.__raf(2);
      const sub2 = [...document.querySelectorAll('imp-menu')].find((s) => s !== menu && s.open);
      sub2.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      document.activeElement.click();
      await window.__raf(2);
      const allClosed = !menu.open && document.activeElement === btn;

      // Context menu showAt(x, y) clamped inside 1280x800 viewport.
      menu.showAt(1275, 795);
      await window.__raf(2);
      const cb = menu.getBoundingClientRect();
      const clamped = cb.left >= 0 && cb.top >= 0 && cb.right <= 1280 && cb.bottom <= 800;
      menu.hide();

      // Drivable invoke via defaultDispatcher + R1 P1 #8 checked-item typeahead, hover+ArrowRight disabled-first submenu focus, disabled guards & sync submenu teardown.
      await window.__m3b.dispatch.dispatch('menu.invoke', { id: 'dup' }, { target: menu, actor: 'human' });
      await window.__sleep(520); // Let prior typeahead buffer expire cleanly.
      menu.show();
      await window.__raf(2);
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'w', bubbles: true }));
      const typeaheadCheckedCb = document.activeElement?.getAttribute('data-item-id') === 'wrap';
      await window.__sleep(520);
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'u', bubbles: true }));
      const typeaheadCheckedRadio = document.activeElement?.getAttribute('data-item-id') === 'r2';
      const expBtn = menu.querySelector('[data-item-id="exp"]');
      expBtn.focus();
      expBtn.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
      await window.__raf(1);
      expBtn.focus();
      menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const alreadyOpenSubSkipsDisabled = document.activeElement?.getAttribute('data-item-id') === 'exp-csv';
      const disSubBlocked = !menu.invokeItem('secret');
      menu.disabled = true;
      const disMenuBlocked = !menu.invokeItem('dup');
      menu.disabled = false;
      // Disconnect while submenu is actively open synchronously cleans up submenu DOM.
      menu.show();
      await window.__raf(1);
      menu.querySelector('[data-item-id="exp"]').dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
      await window.__raf(1);
      const subWasLive = document.querySelectorAll('imp-menu').length === 2;
      menu.remove();
      const syncSubCleaned = subWasLive && document.querySelectorAll('imp-menu').length === 0;
      kac.abort();

      return {
        isTop, ownerAttr, hasShortcut: shortcutHint.length > 0, firstFocused, skippedToWrap,
        wrapChecked, r1Checked, r2Checked, onExport, subOpened, subFocus, backOnExport,
        allClosed, clamped, actions, changes,
        typeaheadCheckedCb, typeaheadCheckedRadio, alreadyOpenSubSkipsDisabled, disSubBlocked, disMenuBlocked, syncSubCleaned,
      };
    `);
    assert.equal(r['isTop'], true);
    assert.equal(r['ownerAttr'], 'menu-anchor');
    assert.equal(r['hasShortcut'], true);
    assert.equal(r['firstFocused'], true);
    assert.equal(r['skippedToWrap'], true);
    assert.equal(r['wrapChecked'], 'true');
    assert.equal(r['r1Checked'], 'false');
    assert.equal(r['r2Checked'], 'true');
    assert.equal(r['onExport'], true);
    assert.equal(r['subOpened'], true);
    assert.equal(r['subFocus'], 'exp-csv');
    assert.equal(r['backOnExport'], true);
    assert.equal(r['allClosed'], true);
    assert.equal(r['clamped'], true);
    assert.equal(r['typeaheadCheckedCb'], true);
    assert.equal(r['typeaheadCheckedRadio'], true);
    assert.equal(r['alreadyOpenSubSkipsDisabled'], true);
    assert.equal(r['disSubBlocked'], true);
    assert.equal(r['disMenuBlocked'], true);
    assert.equal(r['syncSubCleaned'], true);
    assert.deepEqual(r['actions'], ['wrap', 'r2', 'exp-json', 'dup']);
    assert.deepEqual(r['changes'], [{ id: 'wrap', checked: true }, { id: 'r2', group: 'sort', value: 'r2' }]);
  });

  it('3. <imp-popover>: Top-Layer anchor/arrow, hover safe-triangle, and 220ms/0ms zero-focus-steal which-key HUD', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');

      // Anchored hover popover with safe-triangle.
      const anchor = document.createElement('button');
      anchor.id = 'pop-anchor';
      anchor.textContent = 'Hover card';
      anchor.style.cssText = 'position:absolute;inset-inline-start:120px;inset-block-start:80px;inline-size:120px;block-size:36px;';
      const pop = document.createElement('imp-popover');
      pop.anchor = anchor;
      pop.trigger = 'hover';
      pop.arrow = true;
      const body = document.createElement('div');
      body.textContent = 'Popover details';
      body.style.cssText = 'inline-size:240px;block-size:100px;';
      pop.append(body);
      stage.append(anchor, pop);
      await window.__raf(2);

      const ab = anchor.getBoundingClientRect();
      anchor.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true, clientX: ab.left + 20, clientY: ab.bottom - 2 }));
      await window.__raf(2);
      const openedOnHover = pop.open && pop.matches(':popover-open');
      const originSet = pop.style.getPropertyValue('--imp-transform-origin').length > 0;
      const arrowEl = pop.querySelector('[data-imp-arrow]');
      const pb = pop.getBoundingClientRect();
      const arb = arrowEl?.getBoundingClientRect();
      const hasArrow = Boolean(arrowEl && arb && getComputedStyle(pop).overflow === 'visible' && pop.scrollHeight <= pop.clientHeight && arb.top < pb.top);

      // Leave anchor and travel diagonally inside the safe-triangle toward popover -> stays open!
      anchor.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true, clientX: ab.left + 20, clientY: ab.bottom - 1 }));
      const midX = (ab.left + 20 + pb.left + pb.width * 0.6) / 2;
      const midY = (ab.bottom + pb.top) / 2;
      document.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: midX, clientY: midY }));
      await window.__sleep(30);
      const stayedInTriangle = pop.open;

      // Move far outside triangle -> dismisses; live pop.show(anchor2) while already open repositions cleanly.
      document.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: 900, clientY: 20 }));
      await window.__sleep(160);
      const dismissedByMove = !pop.open;
      const anchor2 = document.createElement('button');
      anchor2.textContent = 'Second';
      anchor2.style.cssText = 'position:absolute;inset-inline-start:520px;inset-block-start:80px;inline-size:100px;block-size:36px;';
      stage.append(anchor2);
      pop.show(anchor);
      await window.__raf(1);
      const x1 = pop.getBoundingClientRect().left;
      pop.show(anchor2);
      await window.__raf(1);
      const x2 = pop.getBoundingClientRect().left;
      pop.hide();
      await window.__sleep(160);
      const closedOutside = dismissedByMove && !pop.open && x2 - x1 > 300;

      // Which-key chord HUD fed by KeyEngine: 220ms step-1, 0ms on '?' and step-2, zero focus steal, avoids focused field.
      const focusInput = document.createElement('button');
      focusInput.id = 'wk-focused';
      focusInput.textContent = 'Focused corner control';
      focusInput.style.cssText = 'position:fixed;inset-inline-end:16px;inset-block-end:16px;inline-size:180px;block-size:44px;';
      const hud = document.createElement('imp-popover');
      const kac = new AbortController();
      const keyBus = new EventTarget();
      const titles = { 'nav.inbox': 'Go inbox', 'nav.sub': 'Go sub', 'help.keys': 'Key help' };
      const engine = window.__m3b.key.createKeyEngine({
        platform: 'mac', signal: kac.signal, target: keyBus,
        singleKeyPrefixesEnabled: true,
        getCommandTitle: (id) => titles[id], onDispatch: () => {},
      });
      engine.register([
        { chord: 'g i', command: 'nav.inbox' },
        { chord: 'g s f', command: 'nav.sub' },
        { chord: '? k', command: 'help.keys' },
      ], { signal: kac.signal });
      hud.chordSource = engine;
      stage.append(focusInput, hud);
      focusInput.focus();
      const sendKey = (key, extra = {}) => keyBus.dispatchEvent(new KeyboardEvent('keydown', { key, cancelable: true, ...extra }));

      // Step-1 'g': silent before 220ms, visible after 220ms, focus untouched.
      sendKey('g');
      await window.__sleep(90);
      const quietAt90 = !hud.open;
      await window.__sleep(170);
      const openAt260 = hud.open && hud.matches(':popover-open');
      const noFocusSteal = document.activeElement === focusInput;
      const fb = focusInput.getBoundingClientRect();
      const hb = hud.getBoundingClientRect();
      const overlapsFocus = hb.left < fb.right && hb.right > fb.left && hb.top < fb.bottom && hb.bottom > fb.top;

      // Step-2 's' stays/updates immediately at 0ms; Escape cancels and hides.
      sendKey('s');
      await window.__raf(1);
      const step2Immediate = hud.open && hud.textContent.includes('Go sub');
      sendKey('Escape');
      await window.__raf(1);
      const escClosed = !hud.open;

      // '?' opens immediately at 0ms (no 220ms wait), and hydra opens immediately at 0ms.
      sendKey('?', { shiftKey: true });
      await window.__raf(1);
      const helpImmediate = hud.open && document.activeElement === focusInput;
      sendKey('Escape');
      engine.enterHydra({ id: 'resize', title: 'Resize', heads: [{ key: 'h', label: 'Shrink', command: 'nav.inbox' }] });
      await window.__raf(1);
      const hydraImmediate = hud.open && document.activeElement === focusInput;
      sendKey('Escape');
      kac.abort();

      return {
        openedOnHover, originSet, hasArrow, stayedInTriangle, closedOutside,
        quietAt90, openAt260, noFocusSteal, overlapsFocus, step2Immediate, escClosed, helpImmediate: helpImmediate && hydraImmediate,
      };
    `);
    assert.equal(r['openedOnHover'], true);
    assert.equal(r['originSet'], true);
    assert.equal(r['hasArrow'], true);
    assert.equal(r['stayedInTriangle'], true);
    assert.equal(r['closedOutside'], true);
    assert.equal(r['quietAt90'], true);
    assert.equal(r['openAt260'], true);
    assert.equal(r['noFocusSteal'], true);
    assert.equal(r['overlapsFocus'], false, 'which-key HUD shifts away from focused element');
    assert.equal(r['step2Immediate'], true);
    assert.equal(r['escClosed'], true);
    assert.equal(r['helpImmediate'], true);
  });

  it('4. <imp-tooltip>: 400ms cold delay, 0ms warm sibling handoff, WCAG 1.4.13 hoverable, focus & chord badge', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const b1 = document.createElement('button'); b1.id = 't1'; b1.textContent = 'Save';
      const b2 = document.createElement('button'); b2.id = 't2'; b2.textContent = 'Share';
      const tip1 = document.createElement('imp-tooltip'); tip1.setAttribute('anchor', 't1'); tip1.text = 'Save changes'; tip1.chord = 'Mod+s';
      const tip2 = document.createElement('imp-tooltip'); tip2.setAttribute('anchor', 't2'); tip2.text = 'Copy link';
      stage.append(b1, b2, tip1, tip2);
      await window.__raf(1);

      const describedBy = (b1.getAttribute('aria-describedby') || '').includes(tip1.id);
      const hasKbd = Boolean(tip1.querySelector('kbd'));

      // 400ms cold hover delay.
      b1.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
      await window.__sleep(160);
      const coldStillClosed = !tip1.open;
      await window.__sleep(280);
      const coldOpened = tip1.open && tip1.matches(':popover-open');

      // WCAG 1.4.13 hoverable: leave trigger onto tooltip -> stays open while hovering tooltip!
      b1.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse', relatedTarget: tip1 }));
      tip1.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
      await window.__sleep(180);
      const hoverablePersistent = tip1.open;

      // 0ms warm handoff to sibling trigger b2.
      tip1.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse', relatedTarget: b2 }));
      b2.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
      await window.__raf(1);
      const warmImmediate = tip2.open && !tip1.open;

      // Leave b2 -> closes.
      b2.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse', relatedTarget: document.body }));
      await window.__sleep(160);
      const closedAfterLeave = !tip2.open;
      // Stand-alone open for real CDP Escape (with 0 active FocusScopes!).
      tip2.show({ instant: true });
      await window.__raf(1);
      // IME composition & Shift+Escape must NOT dismiss standalone tooltip.
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', shiftKey: true, bubbles: true, cancelable: true }));
      const ignoresImeAndModEsc = tip2.open && window.__m3b.focus.getTopFocusLayer() === 'base';
      window.__tipTest = { b1, b2, tip1, tip2 };

      return {
        describedBy, hasKbd, coldStillClosed, coldOpened, hoverablePersistent,
        warmImmediate, closedAfterLeave, ignoresImeAndModEsc,
      };
    `);
    for (const [k, v] of Object.entries(r)) {
      assert.equal(v, true, `tooltip assertion ${k} failed`);
    }

    // R1 P1 #1: Real CDP Escape dismisses standalone <imp-tooltip> with 0 active FocusScopes!
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
    assert.equal(await cdp.eval<boolean>(`await window.__raf(1); return !window.__tipTest.tip2.open;`), true, 'standaloneEscapeClosed');

    // R1 P2: Real CDP Tab keyboard focus (:focus-visible) opens tip1; Tab away closes tip1; real mouse click does NOT re-pop or pin tip2!
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(1);
      const { b1, tip1 } = window.__tipTest;
      return document.activeElement === b1 && b1.matches(':focus-visible') && tip1.open;
    `), true, 'openOnKeyboardFocus');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    const b2Pt = await cdp.eval<{ closedTip1: boolean; openedTip2: boolean; x: number; y: number }>(`
      await window.__raf(1);
      const { b2, tip1, tip2 } = window.__tipTest;
      const rc = b2.getBoundingClientRect();
      return { closedTip1: !tip1.open, openedTip2: tip2.open, x: Math.round(rc.left + rc.width / 2), y: Math.round(rc.top + rc.height / 2) };
    `);
    assert.equal(b2Pt.closedTip1, true, 'closeOnBlur');
    assert.equal(b2Pt.openedTip2, true, 'openOnSecondTab');
    // Blur, show tip2, then real mouse click b2 -> dismisses and stays closed (not re-pinned by mouse focusin).
    await cdp.eval(`window.__tipTest.b2.blur(); window.__tipTest.tip2.show({ instant: true }); await window.__raf(1);`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: b2Pt.x, y: b2Pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: b2Pt.x, y: b2Pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: b2Pt.x, y: b2Pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 5, y: 5 });
    assert.equal(await cdp.eval<boolean>(`
      await window.__sleep(160);
      const { b1, tip1, tip2 } = window.__tipTest;
      const clickStayedClosed = !tip2.open;
      tip1.remove();
      const unlinked = !(b1.getAttribute('aria-describedby') || '').includes(tip1.id);
      delete window.__tipTest;
      return clickStayedClosed && unlinked;
    `), true, 'mouseClickNoReopenAndUnlinked');
  });

  it('5. Edge Case #1: nested Escape inside <imp-dialog> (tooltip/select/menu+submenu/popover) + unmounted opener restore', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const cdpKey = async (key: string, code: string, vk: number): Promise<void> => {
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
        ...(key === 'Enter' ? { text: '\r', unmodifiedText: '\r' } : {}),
      });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
    };
    const cdpEscape = (): Promise<void> => cdpKey('Escape', 'Escape', 27);
    const cdpEnter = (): Promise<void> => cdpKey('Enter', 'Enter', 13);
    const init = await cdp.eval<Record<string, boolean>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const outside = document.createElement('button'); outside.id = 'outside'; outside.textContent = 'Outside';
      const opener = document.createElement('button'); opener.id = 'opener'; opener.textContent = 'Open dialog';
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Preferences';
      dlg.description = 'Configure nested controls';

      const sel = document.createElement('imp-select');
      sel.options = [{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }];
      const menuBtn = document.createElement('button'); menuBtn.id = 'in-menu-btn'; menuBtn.textContent = 'More';
      const popBtn = document.createElement('button'); popBtn.id = 'in-pop-btn'; popBtn.textContent = 'Info';
      const tipBtn = document.createElement('button'); tipBtn.id = 'in-tip-btn'; tipBtn.textContent = 'Hint';
      const tip = document.createElement('imp-tooltip'); tip.anchor = tipBtn; tip.text = 'Inline help';
      const pop = document.createElement('imp-popover'); pop.anchor = popBtn;
      const popIn = document.createElement('button'); popIn.id = 'pop-inner'; popIn.textContent = 'Inside pop';
      pop.append(popIn);
      const menu = document.createElement('imp-menu');
      menu.anchor = menuBtn;
      menu.items = [
        { id: 'one', label: 'One' },
        { kind: 'submenu', id: 'sub', label: 'More', items: [{ id: 's1', label: 'Sub item' }] },
      ];
      // Also test a body-portaled menu anchored via data-anchor-owner to menuBtn inside dialog!
      const portaledMenu = document.createElement('imp-menu');
      portaledMenu.items = [{ id: 'p1', label: 'Portaled action' }];
      dlg.append(sel, menuBtn, popBtn, tipBtn, tip, pop, menu);
      stage.append(outside, opener, dlg);
      document.body.append(portaledMenu);
      window.__nest = { outside, opener, dlg, sel, menuBtn, popBtn, tipBtn, tip, pop, popIn, menu, portaledMenu };

      opener.focus();
      dlg.open = true;
      await window.__raf(2);
      const nativeDlg = dlg.querySelector('dialog');
      tipBtn.focus();
      tip.show();
      await window.__raf(1);
      return {
        modalOpen: Boolean(nativeDlg?.open) && nativeDlg.getAttribute('aria-modal') === 'true',
        scrollLocked: document.documentElement.style.overflow === 'hidden',
        outsideInert: outside.inert || Boolean(outside.closest('[inert]')),
        tipWasOpen: tip.open,
      };
    `);
    for (const [k, v] of Object.entries(init)) assert.equal(v, true, `nested init ${k}`);

    // (a) Real hardware Escape closes ONLY tooltip; dialog stays open & siblings non-inert.
    await cdpEscape();
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { tip, dlg, menuBtn, tipBtn, sel } = window.__nest;
      const ok = !tip.open && dlg.open && !menuBtn.inert && document.activeElement === tipBtn;
      sel.querySelector('[role="combobox"]').focus();
      return ok;
    `), true, 'afterTipEsc');
    await cdpEnter(); // Real user activation opens <imp-select> inside <imp-dialog>.
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { sel, menuBtn, popBtn } = window.__nest;
      return sel.open && !menuBtn.inert && !popBtn.inert;
    `), true, 'selectSiblingsAlive');

    // (b) Real hardware Escape closes ONLY select listbox & restores combobox; dialog stays open.
    await cdpEscape();
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { sel, dlg, menuBtn } = window.__nest;
      const ok = !sel.open && dlg.open && !menuBtn.inert && document.activeElement === sel.querySelector('[role="combobox"]');
      menuBtn.focus();
      return ok;
    `), true, 'afterSelectEsc');
    await cdpEnter(); // Real user activation opens <imp-menu> via menuBtn trigger.
    await cdpKey('ArrowDown', 'ArrowDown', 40);
    await cdpKey('ArrowRight', 'ArrowRight', 39); // Real user activation opens submenu.
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { menu, menuBtn, popBtn } = window.__nest;
      window.__nest.sub = [...document.querySelectorAll('imp-menu')].find((s) => s.open && s !== menu);
      return menu.open && !popBtn.inert && !menuBtn.inert && Boolean(window.__nest.sub);
    `), true, 'menu + submenu open');

    // (c1) 1st Escape closes ONLY submenu -> focus back on parent item, root menu & dialog still open!
    await cdpEscape();
    assert.equal(await cdp.eval<boolean>(`
      await window.__sleep(15);
      const { sub, menu, dlg } = window.__nest;
      return !sub.open && menu.open && dlg.open && document.activeElement?.getAttribute('data-item-id') === 'sub';
    `), true, 'afterSubEsc');

    // (c2) 2nd Escape closes ONLY root menu -> focus back on menuBtn, dialog still open!
    await cdpEscape();
    assert.deepEqual(await cdp.eval<Record<string, boolean>>(`
      await window.__sleep(15);
      const { menu, dlg, menuBtn, portaledMenu } = window.__nest;
      const menuClosed = !menu.open;
      const dlgOpen = dlg.open;
      const focusOnBtn = document.activeElement === menuBtn;
      const nativeDlg = dlg.querySelector('dialog');
      portaledMenu.show(menuBtn);
      await window.__raf(2);
      const chained = portaledMenu.open && portaledMenu.matches(':popover-open') && window.__m3b.focus.getResponderChain(portaledMenu).includes(nativeDlg);
      // IME composition & Shift+Escape must NOT dismiss portaledMenu or dialog.
      menuBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      menuBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', shiftKey: true, bubbles: true, cancelable: true }));
      const imeIgnored = portaledMenu.open && dlg.open;
      return { menuClosed, dlgOpen, focusOnBtn, chained, imeIgnored };
    `), { menuClosed: true, dlgOpen: true, focusOnBtn: true, chained: true, imeIgnored: true });

    // (c3) R1 P1 #3: Real CDP Escape closes ONLY body-portaled <imp-menu> while focus is on menuBtn inside <dialog>; dialog stays open!
    await cdpEscape();
    assert.deepEqual(await cdp.eval<Record<string, boolean>>(`
      await window.__raf(2);
      const { portaledMenu, dlg, menuBtn, popBtn } = window.__nest;
      const portaledClosed = !portaledMenu.open;
      const dlgStillOpen = dlg.open;
      const focusStayed = document.activeElement === menuBtn;
      // Open a DOM-descendant hover popover (focus stays on popBtn inside <dialog>) and prepare real CDP Escape.
      const hoverPop = document.createElement('imp-popover');
      hoverPop.trigger = 'hover';
      hoverPop.anchor = popBtn;
      hoverPop.textContent = 'Hover info inside dialog';
      dlg.append(hoverPop);
      window.__nest.hoverPop = hoverPop;
      popBtn.focus();
      hoverPop.show();
      await window.__raf(2);
      return { portaledClosed, dlgStillOpen, focusStayed, hoverOpened: hoverPop.open && document.activeElement === popBtn };
    `), { portaledClosed: true, dlgStillOpen: true, focusStayed: true, hoverOpened: true });

    // (c4) R1 P1 #3: Real CDP Escape closes ONLY nested hover <imp-popover> (without closing <imp-dialog>)!
    await cdpEscape();
    assert.deepEqual(await cdp.eval<Record<string, boolean>>(`
      await window.__raf(2);
      const { hoverPop, dlg, popBtn } = window.__nest;
      const ok = { hoverClosed: !hoverPop.open, dlgStillOpen: dlg.open, focusOnPopBtn: document.activeElement === popBtn };
      hoverPop.remove();
      return ok;
    `), { hoverClosed: true, dlgStillOpen: true, focusOnPopBtn: true });

    // (d) Open <imp-popover> with real Enter -> Escape closes ONLY popover -> focus back on popBtn, dialog still open!
    await cdpEnter();
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { pop, popIn } = window.__nest;
      popIn.focus();
      return pop.open;
    `), true, 'popOpened');
    await cdpEscape();
    assert.equal(await cdp.eval<boolean>(`
      await window.__raf(2);
      const { pop, dlg, popBtn } = window.__nest;
      return !pop.open && dlg.open && document.activeElement === popBtn;
    `), true, 'afterPopEsc');

    // (e) Final Escape closes dialog (frame-1 inert), unlocks scroll, restores opener; then mid-exit reopen + unmounted-opener waterfalls!
    await cdpEscape();
    const midReady = await cdp.eval<Record<string, boolean>>(`
      const { dlg, opener, outside } = window.__nest;
      const nativeDlg = dlg.querySelector('dialog');
      const frame1Inert = dlg.inert || Boolean(nativeDlg?.inert);
      await window.__sleep(320);
      const afterDlgEsc = !dlg.open && document.activeElement === opener && document.documentElement.style.overflow === '' && !outside.inert;

      // R1 P1 #2: Mid-exit reopen preserves original opener and remains Esc-dismissible!
      opener.focus();
      dlg.show();
      await window.__raf(2);
      dlg.close('escape');
      await window.__sleep(40);
      dlg.show();
      await window.__raf(2);
      return { frame1Inert, afterDlgEsc, reopenedMidExit: dlg.open && !nativeDlg.inert };
    `);
    for (const [k, v] of Object.entries(midReady)) assert.equal(v, true, `nested mid ${k}`);
    await cdpEscape();

    const fin = await cdp.eval<Record<string, boolean>>(`
      const stage = document.getElementById('stage');
      const { dlg, opener, outside, portaledMenu } = window.__nest;
      await window.__sleep(320);
      const midExitRestoredOpener = !dlg.open && document.activeElement === opener;

      // R1 P1 #2 waterfall (i): opener with [data-focus-key] removed & replaced -> lands on replacement (NEVER document.body!).
      const keyedOpener = document.createElement('button');
      keyedOpener.setAttribute('data-focus-key', 'row-7');
      keyedOpener.textContent = 'Row 7';
      stage.append(keyedOpener);
      keyedOpener.focus();
      dlg.show();
      await window.__raf(2);
      keyedOpener.remove();
      const replacement = document.createElement('button');
      replacement.id = 'row-7-replacement';
      replacement.setAttribute('data-focus-key', 'row-7');
      replacement.textContent = 'Row 7 (re-rendered)';
      stage.append(replacement);
      dlg.close('programmatic');
      await window.__sleep(320);
      const restoredToFocusKey = !dlg.open && document.activeElement === replacement;
      replacement.remove();

      // R1 P1 #2 waterfall (ii): unkeyed opener removed -> falls back to #outside inside <main> (NEVER document.body!).
      opener.focus();
      dlg.open = true;
      await window.__raf(2);
      opener.remove();
      dlg.close('programmatic');
      await window.__sleep(320);
      const restoredToMainFallback = !dlg.open && document.activeElement === outside && document.activeElement !== document.body;
      portaledMenu.remove();
      delete window.__nest;
      return { midExitRestoredOpener, restoredToFocusKey, restoredToMainFallback };
    `);
    for (const [k, v] of Object.entries(fin)) assert.equal(v, true, `nested final ${k}`);
  });

  it('6. <imp-sheet> & <imp-drawer>: detents, keyboard slider, rubber-band, flick dismiss, VK/safe-area clamp, 0-reparent & pin', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      document.documentElement.style.setProperty('--imp-inset-bottom', '32px');
      document.documentElement.style.setProperty('--imp-inset-kb', '120px');

      const sheet = document.createElement('imp-sheet');
      sheet.title = 'Inspector';
      sheet.detents = [0.4, 0.85];
      const sheetBody = document.createElement('div');
      sheetBody.textContent = 'Sheet body';
      sheet.append(sheetBody);
      stage.append(sheet);

      const snaps = [];
      const closes = [];
      sheet.addEventListener('imp-change', (e) => snaps.push(e.detail.detent));
      sheet.addEventListener('imp-close', (e) => closes.push(e.detail.reason));

      sheet.open = true;
      await window.__sleep(320);
      const initDetent = sheet.activeDetent;
      const handle = sheet.querySelector('[role="slider"]');
      const hasSlider = Boolean(handle && handle.getAttribute('aria-valuenow') === '40');
      const overscrollContain = getComputedStyle(sheet).overscrollBehaviorY === 'contain';
      const panel = sheet;
      const pb = panel.getBoundingClientRect();
      // Safe work height after 32px bottom safe-area + 120px VK inset is 648px: at 0.4 detent visible height above safe.bottom is ~259px,
      // and at max 0.85 detent sheet bottom stops at 648px (never hidden behind VK or safe-area) with height <= 648px.
      const safeBottom = 800 - 32 - 120;
      const visAt40 = safeBottom - pb.top;
      let vkClamped = Math.abs(visAt40 - Math.round(safeBottom * 0.4)) <= 4 && pb.height <= safeBottom;

      // Keyboard detent control: ArrowUp -> 0.85, ArrowDown -> 0.4.
      handle.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
      const afterUp = sheet.activeDetent;
      handle.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      const afterDown = sheet.activeDetent;

      // Rubber-band drag past max detent (0.85): pull upward by 120px -> resisted displacement < 120px.
      sheet.snapTo(0.85);
      await window.__sleep(360);
      const maxRect = panel.getBoundingClientRect();
      vkClamped = vkClamped && Math.abs(maxRect.bottom - safeBottom) <= 2;
      const topBefore = panel.getBoundingClientRect().top;
      const hb = handle.getBoundingClientRect();
      handle.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 1, button: 0, clientX: hb.left + 10, clientY: hb.top + 6, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, clientX: hb.left + 10, clientY: hb.top - 10, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, clientX: hb.left + 10, clientY: hb.top - 114, isPrimary: true }));
      await window.__raf(1);
      const upwardShift = topBefore - panel.getBoundingClientRect().top;
      const rubberBanded = upwardShift > 0 && upwardShift < 95;

      // R1 P1 #5: pointercancel mid-drag returns <imp-sheet> smoothly to its resting detent (never stranded at dragged offset!).
      handle.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 1, clientX: hb.left + 10, clientY: hb.top - 114, isPrimary: true }));
      await window.__sleep(420);
      const restTop = panel.getBoundingClientRect().top;
      const hc = handle.getBoundingClientRect();
      handle.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 9, button: 0, clientX: hc.left + 10, clientY: hc.top + 6, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 9, clientX: hc.left + 10, clientY: hc.top + 20, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 9, clientX: hc.left + 10, clientY: hc.top + 146, isPrimary: true }));
      await window.__raf(1);
      const draggedDown = panel.getBoundingClientRect().top - restTop > 100;
      handle.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true, pointerId: 9, clientX: hc.left + 10, clientY: hc.top + 146, isPrimary: true }));
      await window.__sleep(520);
      const cancelRestored = draggedDown && sheet.open && Math.abs(panel.getBoundingClientRect().top - restTop) <= 1.5;

      // Fast downward velocity flick past lowest detent -> swipe dismiss!
      const h2 = handle.getBoundingClientRect();
      handle.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 3, button: 0, clientX: h2.left + 10, clientY: h2.top + 6, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 3, clientX: h2.left + 10, clientY: h2.top + 220, isPrimary: true }));
      await window.__sleep(10);
      handle.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 3, clientX: h2.left + 10, clientY: h2.top + 560, isPrimary: true }));
      handle.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 3, clientX: h2.left + 10, clientY: h2.top + 620, isPrimary: true }));
      await window.__sleep(520);
      const swipeDismissed = !sheet.open && closes.includes('swipe');

      // <imp-drawer>: 0-reparent slot, modal vs non-modal vs docked pin, and edge swipe-to-close.
      document.documentElement.style.removeProperty('--imp-inset-bottom');
      document.documentElement.style.removeProperty('--imp-inset-kb');
      const otherBtn = document.createElement('button'); otherBtn.textContent = 'Main action';
      const drw = document.createElement('imp-drawer');
      drw.title = 'Navigation';
      drw.side = 'start';
      const slotChild = document.createElement('button'); slotChild.textContent = 'Section 1';
      drw.append(slotChild);
      stage.append(otherBtn, drw);
      await window.__raf(1);
      // 0-reparent: slotChild stays inside <imp-drawer> across closed -> modal -> non-modal -> docked!
      const hostTag = slotChild.closest('imp-drawer') === drw;
      const slotParent1 = slotChild.parentElement;

      drw.open = true;
      await window.__raf(2);
      const modalTraps = otherBtn.inert || Boolean(otherBtn.closest('[inert]'));
      const slotParent2 = slotChild.parentElement;

      // Non-modal: outside stays interactive.
      drw.modal = false;
      await window.__raf(2);
      const nonModalFree = !otherBtn.inert && !otherBtn.closest('[inert]');

      // Pin transition -> docked complementary landmark + imp-pin-change + 0 reparent.
      const pins = [];
      drw.addEventListener('imp-pin-change', (e) => pins.push(e.detail.pin));
      drw.togglePin();
      await window.__raf(2);
      const dockedOk = drw.pin === 'docked' && pins[0] === 'docked' && drw.getAttribute('role') === 'complementary';
      const zeroReparent = hostTag && slotChild.parentElement === drw && slotParent1 === drw && slotParent2 === drw;

      // Back to floating modal and swipe toward start (left) to dismiss.
      drw.togglePin();
      drw.modal = true;
      drw.open = true;
      await window.__sleep(260);
      const dp = drw.querySelector('.imp-drawer-edge');
      const db = dp.getBoundingClientRect();
      dp.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 2, button: 0, clientX: db.left + 4, clientY: db.top + 80, isPrimary: true }));
      dp.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 2, clientX: db.left - 120, clientY: db.top + 80, isPrimary: true }));
      await window.__sleep(10);
      dp.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 2, clientX: db.left - 280, clientY: db.top + 80, isPrimary: true }));
      dp.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 2, clientX: db.left - 320, clientY: db.top + 80, isPrimary: true }));
      await window.__sleep(320);
      const drawerSwiped = !drw.open;

      // R1 P1 #6 & P2: Shared scroll-lock WeakMap across interleaved drawer + dialog + sheet, plus sheet.modal live toggle.
      const ilDlg = document.createElement('imp-dialog'); ilDlg.title = 'Interleaved';
      stage.append(ilDlg);
      drw.open = true;
      const lock1 = document.documentElement.style.overflow === 'hidden';
      ilDlg.open = true;
      drw.open = false;
      await window.__sleep(520);
      const lockStillHeldAfterDrawer = document.documentElement.style.overflow === 'hidden';
      sheet.open = true;
      ilDlg.open = false;
      await window.__sleep(320);
      const lockStillHeldAfterDialog = document.documentElement.style.overflow === 'hidden';
      // Live sheet.modal = false while open unlocks scroll & removes scrim; sheet.modal = true re-locks & restores non-inert scrim.
      sheet.modal = false;
      const sheetNonModalUnlocked = document.documentElement.style.overflow === '' && !document.querySelector('[data-imp-sheet-scrim]');
      sheet.modal = true;
      await window.__sleep(260);
      const sheetScrim = document.querySelector('[data-imp-sheet-scrim]');
      const sheetRelocked = document.documentElement.style.overflow === 'hidden' && Boolean(sheetScrim && !sheetScrim.inert);
      ilDlg.remove();
      window.__bdTest = { sheet, drw, otherBtn, sheetReasons: [], drawerReasons: [] };
      sheet.addEventListener('imp-close', (e) => window.__bdTest.sheetReasons.push(e.detail.reason));
      drw.addEventListener('imp-close', (e) => window.__bdTest.drawerReasons.push(e.detail.reason));

      return {
        initDetent, hasSlider, overscrollContain, vkClamped, afterUp, afterDown, snapsHas85: snaps.includes(0.85),
        rubberBanded, cancelRestored, swipeDismissed, modalTraps, nonModalFree, dockedOk, zeroReparent, drawerSwiped,
        lock1, lockStillHeldAfterDrawer, lockStillHeldAfterDialog, sheetNonModalUnlocked, sheetRelocked,
      };
    `);
    assert.equal(r['initDetent'], 0.4);
    assert.equal(r['afterUp'], 0.85);
    assert.equal(r['afterDown'], 0.4);
    for (const k of [
      'hasSlider', 'overscrollContain', 'vkClamped', 'snapsHas85', 'rubberBanded', 'cancelRestored',
      'swipeDismissed', 'modalTraps', 'nonModalFree', 'dockedOk', 'zeroReparent', 'drawerSwiped',
      'lock1', 'lockStillHeldAfterDrawer', 'lockStillHeldAfterDialog', 'sheetNonModalUnlocked', 'sheetRelocked',
    ]) {
      assert.equal(r[k], true, `sheet/drawer assertion ${k} failed`);
    }

    // R1 P1 #4: Real CDP mouse click on modal <imp-sheet> and <imp-drawer> backdrop scrim dismisses ('backdrop') & goes pointer-events:none frame 1!
    const cdpClick = async (x: number, y: number): Promise<void> => {
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
    };
    await cdpClick(640, 24); // Above bottom sheet (on scrim).
    assert.deepEqual(await cdp.eval<Record<string, boolean>>(`
      const { sheet, drw, sheetReasons } = window.__bdTest;
      const sc = document.querySelector('[data-imp-sheet-scrim]');
      const sheetFrame1PassThrough = !sc || sc.style.pointerEvents === 'none';
      const sheetBackdropClosed = !sheet.open && sheetReasons.includes('backdrop');
      await window.__sleep(520);
      const sheetUnlocked = document.documentElement.style.overflow === '';
      drw.open = true;
      await window.__sleep(300);
      const dsc = document.querySelector('[data-imp-drawer-scrim]');
      const drawerScrimLive = Boolean(dsc && !dsc.inert);
      return { sheetFrame1PassThrough, sheetBackdropClosed, sheetUnlocked, drawerScrimLive };
    `), { sheetFrame1PassThrough: true, sheetBackdropClosed: true, sheetUnlocked: true, drawerScrimLive: true });

    await cdpClick(1100, 400); // Outside start drawer (on scrim).
    assert.deepEqual(await cdp.eval<Record<string, boolean>>(`
      const { drw, drawerReasons } = window.__bdTest;
      const dsc = document.querySelector('[data-imp-drawer-scrim]');
      const drawerFrame1PassThrough = !dsc || dsc.style.pointerEvents === 'none';
      const drawerBackdropClosed = !drw.open && drawerReasons.includes('backdrop');
      await window.__sleep(520);
      const drawerUnlocked = document.documentElement.style.overflow === '';
      delete window.__bdTest;
      return { drawerFrame1PassThrough, drawerBackdropClosed, drawerUnlocked };
    `), { drawerFrame1PassThrough: true, drawerBackdropClosed: true, drawerUnlocked: true });
  });

  it('7. Edge Case #2: mid-flight 50% open->close->open reversal continuity & prefers-reduced-motion', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');

      // Test mid-flight reversal on sheet, drawer, dialog, and popover: no reset jump & no stuck inert/orphans.
      const sheet = document.createElement('imp-sheet');
      sheet.title = 'Reversal sheet';
      sheet.append(Object.assign(document.createElement('button'), { textContent: 'S' }));
      const drw = document.createElement('imp-drawer');
      drw.title = 'Reversal drawer';
      drw.append(Object.assign(document.createElement('button'), { textContent: 'D' }));
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Reversal dialog';
      dlg.append(Object.assign(document.createElement('button'), { textContent: 'M' }));
      const pBtn = document.createElement('button'); pBtn.textContent = 'P';
      const pop = document.createElement('imp-popover'); pop.anchor = pBtn;
      pop.append(Object.assign(document.createElement('span'), { textContent: 'Pop' }));
      stage.append(pBtn, sheet, drw, dlg, pop);

      // Sheet spring reversal: open -> wait ~60ms (mid-flight) -> close -> wait ~50ms (mid-flight) -> reopen.
      sheet.open = true;
      await window.__sleep(60);
      sheet.open = false;
      await window.__sleep(50);
      const sp = sheet;
      const yBefore = sp.getBoundingClientRect().top;
      sheet.open = true;
      const yImmediate = sp.getBoundingClientRect().top;
      const sheetDelta = Math.abs(yImmediate - yBefore);
      await window.__sleep(380);
      const sheetSettled = sheet.open && !sheet.inert && !sp.inert;
      sheet.open = false;
      await window.__sleep(380);

      // Drawer spring reversal: exact frame-0 continuity across close -> reopen.
      drw.open = true;
      await window.__sleep(60);
      drw.open = false;
      await window.__sleep(50);
      const dp = drw;
      const xBefore = dp.getBoundingClientRect().left;
      drw.open = true;
      const xImmediate = dp.getBoundingClientRect().left;
      const drawerDelta = Math.abs(xImmediate - xBefore);
      await window.__sleep(380);
      const drawerSettled = drw.open && !drw.inert && !dp.inert;
      drw.open = false;
      await window.__sleep(380);

      // Dialog & popover mid-flight 50% exit -> reopen: retargets smoothly without snap or stuck inert.
      dlg.open = true;
      await window.__sleep(120);
      dlg.open = false;
      await window.__sleep(40);
      const mp = dlg.querySelector('dialog');
      const dlgWasExiting = mp.dataset.state === 'exiting';
      const dBefore = mp.getBoundingClientRect().top;
      dlg.open = true;
      const dAfter = mp.getBoundingClientRect().top;
      const dlgDelta = Math.abs(dAfter - dBefore);
      await window.__sleep(300);
      const dlgSettled = dlgWasExiting && dlg.open && !dlg.inert && !mp.inert;
      dlg.open = false;
      await window.__sleep(300);

      pop.open = true;
      await window.__sleep(90);
      pop.open = false;
      await window.__sleep(40);
      const popWasExiting = pop.dataset.state === 'exiting';
      const pBefore = pop.getBoundingClientRect().top;
      pop.open = true;
      const pAfter = pop.getBoundingClientRect().top;
      const popDelta = Math.abs(pAfter - pBefore);
      await window.__sleep(240);
      const popSettled = popWasExiting && pop.open && !pop.inert && pop.matches(':popover-open');
      pop.open = false;
      await window.__sleep(240);

      const orphans = document.querySelectorAll(':popover-open, dialog[open]').length;
      return { sheetDelta, sheetSettled, drawerDelta, drawerSettled, dlgDelta, dlgSettled, popDelta, popSettled, orphans };
    `);
    assert.ok((r['sheetDelta'] as number) <= 2, `sheet reversal delta ${r['sheetDelta']}px > 2px`);
    assert.ok((r['drawerDelta'] as number) <= 2, `drawer reversal delta ${r['drawerDelta']}px > 2px`);
    assert.ok((r['dlgDelta'] as number) <= 2, `dialog reversal delta ${r['dlgDelta']}px > 2px`);
    assert.ok((r['popDelta'] as number) <= 2, `popover reversal delta ${r['popDelta']}px > 2px`);
    assert.equal(r['sheetSettled'], true);
    assert.equal(r['drawerSettled'], true);
    assert.equal(r['dlgSettled'], true);
    assert.equal(r['popSettled'], true);
    assert.equal(r['orphans'], 0);

    // Emulate prefers-reduced-motion: reduce -> zero sweep and instant close.
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    try {
      const rm = await cdp.eval<boolean>(`
        const sheet = document.querySelector('imp-sheet');
        sheet.open = true;
        await window.__raf(2);
        const openNow = sheet.open;
        sheet.open = false;
        await window.__raf(2);
        return openNow && !sheet.open && sheet.hidden && sheet.dataset.state === 'closed' && document.querySelectorAll('dialog[open]').length === 0;
      `);
      assert.equal(rm, true, 'reduced-motion opens and closes without sweep');
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    }
  });

  it('8. Edge Case #3: 4-corner viewport + 56px bottom-bar collision (0px clip) & full dir="rtl" mirroring', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      document.documentElement.style.setProperty('--imp-inset-bottom', '56px');
      const maxY = 800 - 56;
      const corners = [
        ['tl', 'inset-inline-start:4px;inset-block-start:4px;'],
        ['tr', 'inset-inline-end:4px;inset-block-start:4px;'],
        ['bl', 'inset-inline-start:4px;inset-block-start:' + (maxY - 40) + 'px;'],
        ['br', 'inset-inline-end:4px;inset-block-start:' + (maxY - 40) + 'px;'],
      ];
      const clips = [];
      const checkBox = (label, el) => {
        const b = el.getBoundingClientRect();
        if (b.left < -0.5 || b.top < -0.5 || b.right > 1280.5 || b.bottom > maxY + 0.5) {
          clips.push(label + ':' + JSON.stringify({ l: b.left, t: b.top, r: b.right, b: b.bottom }));
        }
      };

      for (const [tag, pos] of corners) {
        const btn = document.createElement('button');
        btn.textContent = tag;
        btn.style.cssText = 'position:fixed;inline-size:48px;block-size:32px;' + pos;
        const pop = document.createElement('imp-popover'); pop.anchor = btn; pop.placement = 'bottom-start';
        const pd = document.createElement('div'); pd.style.cssText = 'inline-size:220px;block-size:110px;'; pd.textContent = 'Popover';
        pop.append(pd);
        const menu = document.createElement('imp-menu'); menu.anchor = btn;
        menu.items = [{ id: 'a', label: 'Action alpha' }, { id: 'b', label: 'Action beta' }, { id: 'c', label: 'Action gamma' }];
        const tip = document.createElement('imp-tooltip'); tip.anchor = btn; tip.placement = 'bottom'; tip.text = 'Corner tooltip description';
        const sel = document.createElement('imp-select');
        sel.style.cssText = 'position:fixed;' + pos;
        sel.options = [{ value: '1', label: 'First option' }, { value: '2', label: 'Second option' }, { value: '3', label: 'Third option' }];
        stage.append(btn, pop, menu, tip, sel);

        pop.open = true; await window.__raf(2); checkBox('pop-' + tag, pop); pop.open = false;
        menu.open = true; await window.__raf(2); checkBox('menu-' + tag, menu); menu.open = false;
        tip.show(); await window.__raf(2); checkBox('tip-' + tag, tip); tip.hide();
        sel.open = true; await window.__raf(2); checkBox('sel-' + tag, document.querySelector('[role="listbox"]:popover-open')); sel.open = false;
        btn.remove(); pop.remove(); menu.remove(); tip.remove(); sel.remove();
      }

      // Toast stack also clears the 56px reserved bottom bar!
      const t1 = window.__m3b.toast.toast({ title: 'Saved cleanly', duration: 0 });
      await window.__raf(2);
      checkBox('toast-bottom-bar', t1);
      window.__m3b.toast.clearToasts();

      // dir="rtl" mirroring: logical placement, menu submenu ArrowLeft/ArrowRight flip, drawer side="start" on right.
      document.documentElement.setAttribute('dir', 'rtl');
      const rBtn = document.createElement('button');
      rBtn.textContent = 'RTL';
      rBtn.style.cssText = 'position:fixed;inset-inline-start:200px;inset-block-start:120px;inline-size:90px;block-size:36px;';
      const rMenu = document.createElement('imp-menu');
      rMenu.anchor = rBtn;
      rMenu.items = [{ kind: 'submenu', id: 'more', label: 'More', items: [{ id: 'child', label: 'Child' }] }];
      const rDrw = document.createElement('imp-drawer');
      rDrw.side = 'start';
      rDrw.title = 'RTL Drawer';
      stage.append(rBtn, rMenu, rDrw);

      rMenu.open = true;
      await window.__raf(2);
      const rb = rBtn.getBoundingClientRect();
      const mb = rMenu.getBoundingClientRect();
      const rtlEndAligned = Math.abs(mb.right - rb.right) <= 2;
      // In RTL, ArrowLeft opens submenu and ArrowRight closes it.
      rMenu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
      await window.__raf(2);
      const sub = [...document.querySelectorAll('imp-menu')].find((s) => s.open && s !== rMenu);
      const sb = sub ? sub.getBoundingClientRect() : null;
      const rtlSubOnLeft = Boolean(sb && sb.right <= mb.left + 2);
      sub?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      await window.__raf(2);
      const rtlSubClosed = Boolean(sub && !sub.open && rMenu.open);
      rMenu.open = false;

      rDrw.open = true;
      await window.__sleep(380);
      const drb = rDrw.getBoundingClientRect();
      const rtlDrawerRight = Math.abs(drb.right - 1280) <= 2;
      rDrw.open = false;
      await window.__sleep(380);

      // R1 P1 #7 & P2: In dir="rtl", popover & tooltip arrows sit on the anchor-facing edge (unclipped, correct rotated borders) for top/bottom/start/end,
      // and bottom <imp-sheet> preserves asymmetric left/right safe-area insets without swapping.
      const rtlArrowFailures = [];
      const rPop = document.createElement('imp-popover');
      rPop.anchor = rBtn;
      rPop.trigger = 'manual';
      rPop.arrow = true;
      rPop.textContent = 'محتوى';
      const rTip = document.createElement('imp-tooltip');
      rTip.anchor = rBtn;
      rTip.text = 'تلميح';
      stage.append(rPop, rTip);
      for (const [kind, el] of [['popover', rPop], ['tooltip', rTip]]) {
        for (const pl of ['top', 'bottom', 'start', 'end']) {
          el.placement = pl;
          if (kind === 'tooltip') el.show({ instant: true }); else el.show();
          await window.__raf(2);
          const [ab, fb, ar] = [rBtn.getBoundingClientRect(), el.getBoundingClientRect(), el.querySelector('[data-imp-arrow]')];
          const arb = ar.getBoundingClientRect();
          const cs = getComputedStyle(ar);
          const [bt, br, bb, bl] = [parseFloat(cs.borderTopWidth), parseFloat(cs.borderRightWidth), parseFloat(cs.borderBottomWidth), parseFloat(cs.borderLeftWidth)];
          const csOv = getComputedStyle(el);
          if (kind === 'popover' && (csOv.overflowX !== 'visible' || csOv.overflowY !== 'visible')) rtlArrowFailures.push(kind + '/' + pl + ':overflowClip:' + csOv.overflow);
          // Under rotate(-45deg) in RTL: top->top-left, right->top-right, bottom->bottom-right, left->bottom-left.
          if (pl === 'top' && !(arb.bottom > fb.bottom && bt === 0 && br === 0 && bb > 0 && bl > 0)) rtlArrowFailures.push(kind + '/top');
          if (pl === 'bottom' && !(arb.top < fb.top && bb === 0 && bl === 0 && bt > 0 && br > 0)) rtlArrowFailures.push(kind + '/bottom');
          if (pl === 'start' && !(fb.left >= ab.right && arb.left < fb.left && br === 0 && bb === 0 && bt > 0 && bl > 0)) rtlArrowFailures.push(kind + '/start');
          if (pl === 'end' && !(fb.right <= ab.left && arb.right > fb.right && bt === 0 && bl === 0 && br > 0 && bb > 0)) rtlArrowFailures.push(kind + '/end');
          el.hide();
          await window.__raf(1);
        }
      }
      document.documentElement.style.setProperty('--imp-inset-left', '48px');
      document.documentElement.style.setProperty('--imp-inset-right', '12px');
      const rSheet = document.createElement('imp-sheet');
      rSheet.modal = false;
      stage.append(rSheet);
      rSheet.open = true;
      await window.__sleep(320);
      const rsb = rSheet.getBoundingClientRect();
      const rtlSheetAsymInsets = Math.abs(rsb.left - 48) <= 2 && Math.abs(rsb.right - (1280 - 12)) <= 2;
      rSheet.open = false;
      await window.__sleep(320);

      return { clips, rtlEndAligned, rtlSubOnLeft, rtlSubClosed, rtlDrawerRight, rtlArrowFailures, rtlSheetAsymInsets };
    `);
    assert.deepEqual(r['clips'], []);
    assert.deepEqual(r['rtlArrowFailures'], []);
    assert.equal(r['rtlEndAligned'], true);
    assert.equal(r['rtlSubOnLeft'], true);
    assert.equal(r['rtlSubClosed'], true);
    assert.equal(r['rtlDrawerRight'], true);
    assert.equal(r['rtlSheetAsymInsets'], true);
  });

  it('9. Edge Case #4: <imp-toast> clamp/coalesce/cap<=3/pause/undo/swipe/zero-steal & coarse >= 44px hit targets', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');
      const input = document.createElement('input');
      input.type = 'text';
      stage.append(input);
      input.focus();

      const { toast, clearToasts } = window.__m3b.toast;

      // Bad durations never throw, never steal focus, never expire synchronously.
      const tNan = toast({ title: 'NaN dur', duration: Number.NaN });
      const tNeg = toast({ title: 'Neg dur', duration: -500 });
      const tInf = toast({ title: 'Inf dur', duration: Number.POSITIVE_INFINITY });
      const clampedOk = tNan.duration === 6000 && tNeg.duration === 6000 && tInf.duration === 0 && !tNan.dismissed;
      const zeroSteal = document.activeElement === input;
      clearToasts();

      // Duplicate coalescing.
      const d1 = toast({ title: 'Synced', tone: 'ok' });
      const d2 = toast({ title: 'Synced', tone: 'ok' });
      const d3 = toast({ title: 'Synced', tone: 'ok' });
      const coalesced = d1 === d2 && d2 === d3 && d1.repeatCount === 3 && d1.getAttribute('role') === 'status';
      clearToasts();

      // Danger uses assertive alert; bounded stack caps at <= 3 and evicts oldest with 'evict'.
      const evicted = [];
      const closeEvicted = [];
      const first = toast({ title: 'T1', duration: 0 });
      first.addEventListener('imp-dismiss', (e) => evicted.push(e.detail.reason));
      first.addEventListener('imp-close', (e) => closeEvicted.push(e.detail.reason));
      toast({ title: 'T2', duration: 0 });
      const danger = toast({ title: 'T3', tone: 'danger', duration: 0 });
      toast({ title: 'T4', duration: 0, maxVisible: Number.NaN });
      await window.__raf(1);
      const activeCount = [...document.querySelectorAll('imp-toast')].filter((x) => !x.dismissed).length;
      const dangerAssertive = danger.getAttribute('role') === 'alert' && danger.getAttribute('aria-live') === 'assertive';
      const capOk = activeCount === 3 && evicted[0] === 'evict' && closeEvicted[0] === 'evict';
      clearToasts();

      // R1 P2: Toast region stays non-inert during modal sheet, preserves focus inside existing toast on new arrival, emits id on imp-action, and prunes region on direct remove().
      const actIds = [];
      const tf = toast({ title: 'Focused', duration: 0, undo: () => {} });
      tf.addEventListener('imp-action', (e) => actIds.push(e.detail.id));
      const mSheet = document.createElement('imp-sheet'); stage.append(mSheet); mSheet.open = true;
      const reg = document.querySelector('[data-imp-toast-region]');
      const liveOverModal = Boolean(reg && !reg.inert && !tf.inert);
      mSheet.open = false; mSheet.remove();
      const tfUndo = tf.querySelector('[data-kind="undo"]');
      tfUndo.focus();
      const tf2 = toast({ title: 'Second arrival', duration: 0 });
      const focusKeptOnArrival = document.activeElement === tfUndo;
      tf.triggerUndo();
      tf2.remove();
      await window.__sleep(240);
      // Reduced-motion maxVisible: 1 eviction keeps region connected for newly appended toast.
      document.documentElement.style.setProperty('--imp-motion-scale', '0');
      const mv1 = toast({ title: 'Cap1-A', duration: 0, maxVisible: 1 });
      const mv2 = toast({ title: 'Cap1-B', duration: 0, maxVisible: 1 });
      const cap1SyncOk = mv1.dismissed && mv2.isConnected && Boolean(document.querySelector('[data-imp-toast-region]')?.contains(mv2));
      mv2.remove();
      document.documentElement.style.removeProperty('--imp-motion-scale');
      const directRemovePruned = cap1SyncOk && !document.querySelector('[data-imp-toast-region]') && actIds[0] === 'undo';
      if (!liveOverModal || !focusKeptOnArrival || !directRemovePruned) throw new Error(JSON.stringify({ liveOverModal, focusKeptOnArrival, directRemovePruned }));
      input.focus();

      // Hover AND :focus-within pause auto-dismiss; leaving/blurring resumes expiry.
      let undone = 0;
      const tp = toast({ title: 'Archived', duration: 180, undo: () => { undone++; } });
      tp.dispatchEvent(new PointerEvent('pointerenter'));
      await window.__sleep(240);
      const aliveWhileHovered = !tp.dismissed && tp.paused;
      const undoBtn = tp.querySelector('[data-kind="undo"]');
      undoBtn.focus();
      tp.dispatchEvent(new PointerEvent('pointerleave'));
      await window.__sleep(220);
      const aliveWhileFocused = !tp.dismissed && tp.paused;
      input.focus();
      await window.__sleep(240);
      const expiredAfterResume = tp.dismissed;

      // Undo callback & UndoStack integration + focus restore to input.
      const tu = toast({ title: 'Deleted item', duration: 0, undo: () => { undone++; } });
      tu.querySelector('[data-kind="undo"]').click();
      const stack = window.__m3b.doors.createUndoStack();
      let stackUndone = 0;
      stack.push({ id: 'u1', commandId: 'item.archive', label: 'Archive', actor: 'human', at: Date.now(), undo: () => { stackUndone++; } });
      const ts = toast({ title: 'Archived via door', duration: 0, undoStack: stack });
      ts.querySelector('[data-kind="undo"]').click();
      await window.__sleep(20);
      const undoOk = undone === 1 && stackUndone === 1;

      // Top placement, downward stacking & pointer-events pass-through.
      const st1 = toast({ title: 'First top', duration: 0 });
      const st2 = toast({ title: 'Second stacked', duration: 0 });
      await window.__sleep(220);
      const stReg = document.querySelector('[data-imp-toast-region]');
      const [st1b, st2b] = [st1.getBoundingClientRect(), st2.getBoundingClientRect()];
      const topStackedOk =
        Boolean(stReg) &&
        getComputedStyle(stReg).pointerEvents === 'none' &&
        getComputedStyle(st1).pointerEvents === 'auto' &&
        st1b.top >= 8 && st1b.top < window.innerHeight / 4 &&
        st2b.top >= st1b.bottom + 4 && st2b.bottom < window.innerHeight / 2;
      clearToasts();

      // Downward drag snaps back without dismissing; upward swipe dismisses; horizontal swipe dismisses.
      const swDown = toast({ title: 'Drag down stays', duration: 0 });
      await window.__raf(2);
      const sdb = swDown.getBoundingClientRect();
      swDown.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 10, button: 0, clientX: sdb.left + 24, clientY: sdb.top + 16, isPrimary: true }));
      swDown.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 10, clientX: sdb.left + 24, clientY: sdb.top + 40, isPrimary: true }));
      swDown.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 10, clientX: sdb.left + 24, clientY: sdb.top + 72, isPrimary: true }));
      swDown.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 10, clientX: sdb.left + 24, clientY: sdb.top + 72, isPrimary: true }));
      await window.__raf(2);
      const downDragKeptOk = !swDown.dismissed;
      clearToasts();

      const swUp = toast({ title: 'Swipe up dismisses', duration: 0 });
      await window.__raf(2);
      const swUpReasons = [];
      swUp.addEventListener('imp-dismiss', (e) => swUpReasons.push(e.detail.reason));
      const sub = swUp.getBoundingClientRect();
      swUp.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 11, button: 0, clientX: sub.left + 24, clientY: sub.top + 28, isPrimary: true }));
      swUp.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 11, clientX: sub.left + 24, clientY: sub.top + 8, isPrimary: true }));
      await window.__sleep(12);
      swUp.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 11, clientX: sub.left + 24, clientY: sub.top - 52, isPrimary: true }));
      await window.__raf(2);
      const swipedUpOk = swUp.dismissed && swUpReasons[0] === 'swipe';
      clearToasts();

      // Horizontal swipe-to-dismiss.
      const sw = toast({ title: 'Swipe me', duration: 0 });
      await window.__raf(2);
      const swReasons = [];
      sw.addEventListener('imp-dismiss', (e) => swReasons.push(e.detail.reason));
      const sb = sw.getBoundingClientRect();
      sw.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 9, button: 0, clientX: sb.left + 20, clientY: sb.top + 16, isPrimary: true }));
      sw.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 9, clientX: sb.left + 200, clientY: sb.top + 16, isPrimary: true }));
      await window.__sleep(12);
      sw.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 9, clientX: sb.left + 280, clientY: sb.top + 16, isPrimary: true }));
      await window.__raf(2);
      const swipedOk = sw.dismissed && swReasons[0] === 'swipe';
      clearToasts();

      return {
        clampedOk, zeroSteal, coalesced, dangerAssertive, capOk,
        aliveWhileHovered, aliveWhileFocused, expiredAfterResume, undoOk,
        topStackedOk, downDragKeptOk, swipedUpOk, swipedOk,
      };
    `);
    for (const [k, v] of Object.entries(r)) {
      assert.equal(v, true, `toast assertion ${k} failed`);
    }

    // Coarse pointer >= 44px hit targets on select, menu, dialog, sheet, drawer, and toast controls.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }],
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    try {
      const undersized = await cdp.eval<string[]>(`
        await window.__resetStage();
        const stage = document.getElementById('stage');
        const bad = [];
        const chk = (name, el) => {
          const b = el.getBoundingClientRect();
          if (b.width < 43.5 || b.height < 43.5) bad.push(name + ':' + Math.round(b.width) + 'x' + Math.round(b.height));
        };
        const sel = document.createElement('imp-select');
        sel.options = [{ value: 'a', label: 'Alpha' }];
        stage.append(sel); sel.open = true; await window.__sleep(200);
        chk('select-trigger', sel.querySelector('[role="combobox"]'));
        chk('select-option', document.querySelector('[role="option"]'));
        sel.open = false;

        const selSm = document.createElement('imp-select');
        selSm.size = 'sm';
        selSm.placeholder = 'P0';
        selSm.options = [{ value: '0', label: 'P0' }];
        selSm.value = '0';
        stage.append(selSm); await window.__raf(1);
        chk('select-sm-trigger', selSm.querySelector('[role="combobox"]'));

        const b = document.createElement('button'); b.textContent = 'M';
        const menu = document.createElement('imp-menu'); menu.anchor = b; menu.items = [{ id: 'x', label: 'Run' }];
        stage.append(b, menu); menu.open = true; await window.__sleep(200);
        chk('menu-item', menu.querySelector('[role="menuitem"]'));
        menu.open = false;

        const dlg = document.createElement('imp-dialog'); dlg.title = 'D'; stage.append(dlg); dlg.open = true; await window.__sleep(260);
        chk('dialog-close', dlg.querySelector('.imp-dialog-close'));
        dlg.open = false;

        const sh = document.createElement('imp-sheet'); sh.title = 'S'; stage.append(sh); sh.open = true; await window.__raf(2);
        chk('sheet-handle', sh.querySelector('[role="slider"]'));
        chk('sheet-close', sh.querySelector('.imp-sheet-close'));
        sh.open = false;

        const dr = document.createElement('imp-drawer'); dr.title = 'R'; stage.append(dr); dr.open = true; await window.__raf(2);
        chk('drawer-close', dr.querySelector('.imp-drawer-close'));
        dr.open = false;

        const tt = window.__m3b.toast.toast({ title: 'Hi', duration: 0, undo: () => {} });
        await window.__raf(2);
        chk('toast-undo', tt.querySelector('[data-kind="undo"]'));
        chk('toast-close', tt.querySelector('.imp-toast-close'));
        window.__m3b.toast.clearToasts();
        return bad;
      `);
      assert.deepEqual(undersized, [], `coarse hit targets < 44px: ${undersized.join(', ')}`);
    } finally {
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    }
  });

  it('10. Edge Case #5: all 8 gallery fixtures, 3 themes x light/dark x AAA contrast, legacy shim & 0 leaked listeners/scopes', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    // Switch page modality to keyboard so real native :focus-visible outline is verified.
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    // Keep the headless page focused if Tab stepped past the last element (matches aux_popover_cdp.test.ts).
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    let r: Record<string, unknown>;
    try {
      r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const stage = document.getElementById('stage');

      // Mount, toggle (rapid open/close/open/close), and dispose all 8 gallery fixtures.
      const names = ['select', 'menu', 'popover', 'tooltip', 'dialog', 'sheet', 'drawer', 'toast'];
      const mountedTags = [];
      for (const n of names) {
        const mod = await import('/ui/gallery/fixtures/' + n + '.fixture.js');
        const fx = mod.default || mod[n + 'Fixture'];
        const host = document.createElement('div');
        stage.append(host);
        const h = fx.render(host);
        mountedTags.push(fx.tag);
        if (typeof h.toggle === 'function') {
          h.toggle(true); await window.__raf(1);
          h.toggle(false); h.toggle(true); await window.__raf(1);
          h.toggle(false);
        }
        h.dispose();
        host.remove();
      }
      await window.__sleep(520);

      // WCAG AA (>= 4.5:1) across {default, warm-paper, terminal} x {light, dark}, and AAA (>= 7:1) on data-contrast="more".
      const cv = document.createElement('canvas'); cv.width = 1; cv.height = 1;
      const ctx = cv.getContext('2d', { willReadFrequently: true });
      const toRgb = (cssColor) => {
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = cssColor;
        ctx.fillRect(0, 0, 1, 1);
        const d = ctx.getImageData(0, 0, 1, 1).data;
        return [d[0] / 255, d[1] / 255, d[2] / 255];
      };
      const lum = ([r, g, b]) => {
        const f = (c) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
        return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
      };
      const ratio = (fg, bg) => {
        const [l1, l2] = [lum(toRgb(fg)), lum(toRgb(bg))];
        return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      };

      const sel = document.createElement('imp-select');
      sel.options = [{ value: 'a', label: 'Contrast probe' }];
      sel.value = 'a';
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Contrast modal';
      stage.append(sel, dlg);
      dlg.open = true;
      const tt = window.__m3b.toast.toast({ title: 'Contrast toast', duration: 0 });
      await window.__raf(2);

      const trig = sel.querySelector('[role="combobox"]');
      const nativeDlg = dlg.querySelector('dialog');
      const contrastFailures = [];
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        for (const mode of ['light', 'dark']) {
          for (const more of [false, true]) {
            document.documentElement.setAttribute('data-theme', theme);
            document.documentElement.setAttribute('data-mode', mode);
            if (more) document.documentElement.setAttribute('data-contrast', 'more');
            else document.documentElement.removeAttribute('data-contrast');
            const min = more ? 7.0 : 4.5;
            for (const [label, el] of [['select', trig], ['dialog', nativeDlg], ['toast', tt]]) {
              const cs = getComputedStyle(el);
              const cr = ratio(cs.color, cs.backgroundColor);
              if (cr < min) contrastFailures.push(theme + '/' + mode + (more ? '/more' : '') + '/' + label + ':' + cr.toFixed(2));
            }
          }
        }
      }
      dlg.open = false;
      window.__m3b.toast.clearToasts();
      sel.remove();
      dlg.remove();
      await window.__sleep(340);

      // Capture scroll-lock state BEFORE __resetStage() wipes documentElement.style.cssText, and compare exact listener multiset counts!
      const scrollUnlocked = document.documentElement.style.overflow === '';
      await window.__resetStage();
      await window.__sleep(360);
      const counts = new Map();
      for (const l of window.__baselineListeners) counts.set(l, (counts.get(l) || 0) + 1);
      const leakedListeners = [];
      for (const l of window.__globalListeners()) {
        const n = counts.get(l) || 0;
        if (n > 0) counts.set(l, n - 1); else leakedListeners.push(l);
      }
      const topLayer = window.__m3b.focus.getTopFocusLayer();
      const openTopLayer = document.querySelectorAll(':popover-open, dialog[open]').length;

      // Unclipped :focus-visible outline (>= 2px) on keyboard-focused overlay control.
      const fvSel = document.createElement('imp-select');
      fvSel.options = [{ value: '1', label: 'One' }];
      stage.append(fvSel);
      const fvTrig = fvSel.querySelector('[role="combobox"]');
      window.__m3b.focus.ensureFocusVisible(fvTrig);
      fvTrig.focus();
      const fvCs = getComputedStyle(fvTrig);
      const focusRingOk = parseFloat(fvCs.outlineWidth) >= 2 && fvCs.outlineStyle !== 'none' && getComputedStyle(fvSel).overflow === 'visible';
      fvSel.remove();

      return {
        mountedCount: mountedTags.length,
        contrastFailures,
        leakedListeners,
        hasActiveScope: topLayer !== 'base',
        openTopLayer,
        scrollUnlocked,
        focusRingOk,
        pageErrors: window.__pageErrors,
      };
    `);
    } finally {
      await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: false });
    }
    assert.equal(r['mountedCount'], 8);
    assert.deepEqual(r['contrastFailures'], []);
    assert.deepEqual(r['leakedListeners'], []);
    assert.equal(r['hasActiveScope'], false);
    assert.equal(r['openTopLayer'], 0);
    assert.equal(r['scrollUnlocked'], true);
    assert.equal(r['focusRingOk'], true);
    assert.deepEqual(r['pageErrors'], []);
    assert.deepEqual(cdp.consoleErrors, []);
  });

  it('10) enforces Android/iOS & notched landscape (LTR+RTL) safe-area clearance across <imp-drawer>, <imp-dialog>, <imp-sheet> & <imp-toast>', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, boolean>>(`
      await window.__resetStage();
      const root = document.documentElement;
      const stage = document.getElementById('stage');
      const W = window.innerWidth, H = window.innerHeight;
      root.style.setProperty('--imp-inset-top', '47px');
      root.style.setProperty('--imp-inset-right', '16px');
      root.style.setProperty('--imp-inset-bottom', '34px');
      root.style.setProperty('--imp-inset-left', '47px');

      // 1. <imp-drawer side="start"> in LTR & RTL: bleeds to viewport edges, content clears top:47, bottom:34, left:47.
      const drw = document.createElement('imp-drawer');
      drw.side = 'start';
      drw.title = 'Nav';
      const drwBtn = document.createElement('button'); drwBtn.textContent = 'Item';
      drw.append(drwBtn);
      stage.append(drw);
      drw.open = true;
      await window.__sleep(320);
      const dcsLtr = getComputedStyle(drw);
      const drLtr = drw.getBoundingClientRect();
      const drawerLtrOk =
        Math.round(drLtr.top) === 0 && Math.round(drLtr.bottom) === H && Math.round(drLtr.left) === 0 &&
        parseFloat(dcsLtr.paddingTop) >= 47 + 12 && parseFloat(dcsLtr.paddingBottom) >= 34 + 12 && parseFloat(dcsLtr.paddingLeft) >= 47 + 12;
      root.dir = 'rtl';
      await window.__sleep(80);
      const dcsRtl = getComputedStyle(drw);
      const drRtl = drw.getBoundingClientRect();
      const drawerRtlOk =
        Math.round(drRtl.right) === W && parseFloat(dcsRtl.paddingRight) >= 16 + 12 &&
        parseFloat(dcsRtl.paddingTop) >= 47 + 12 && parseFloat(dcsRtl.paddingBottom) >= 34 + 12;
      root.dir = 'ltr';
      root.style.setProperty('--imp-inset-kb', '260px');
      await window.__sleep(60);
      const drawerVkPadB = parseFloat(getComputedStyle(drw).paddingBottom);
      const drawerVkOk = Math.round(drw.getBoundingClientRect().bottom) === H - 260 && drawerVkPadB <= 20;
      root.style.removeProperty('--imp-inset-kb');
      drw.open = false;
      await window.__sleep(80);

      // 2. <imp-dialog size="lg"> with asymmetric notch (top:47, bottom:0, left:47, right:0): clears both 47px notches.
      root.style.setProperty('--imp-inset-bottom', '0px');
      root.style.setProperty('--imp-inset-right', '0px');
      const dlg = document.createElement('imp-dialog');
      dlg.setAttribute('size', 'lg');
      dlg.title = 'Modal';
      const tall = document.createElement('div'); tall.style.blockSize = '2000px';
      dlg.append(tall);
      stage.append(dlg);
      dlg.open = true;
      await window.__sleep(80);
      const surf = dlg.querySelector('.imp-dialog-surface').getBoundingClientRect();
      const dialogOk = surf.top >= 47 && surf.left >= 47 && surf.bottom <= H - 16 && surf.right <= W - 16;
      dlg.open = false;
      await window.__sleep(60);

      // 3. <imp-sheet side="bottom"> with 34px bottom chin: interactive box clears H - 34 and carries 34px chin bleed shadow.
      root.style.setProperty('--imp-inset-bottom', '34px');
      const sh = document.createElement('imp-sheet');
      sh.title = 'Actions';
      sh.detents = [0.5];
      stage.append(sh);
      sh.open = true;
      await window.__sleep(550);
      const sr = sh.getBoundingClientRect();
      const sbs = getComputedStyle(sh).boxShadow;
      // When docked bottombar (--imp-reserve-bottom > insetBottom) is present, chin bleed gates to 0px so it never paints over chrome.
      root.style.setProperty('--imp-reserve-bottom', '72px');
      window.dispatchEvent(new Event('resize'));
      await window.__sleep(80);
      const sbsDocked = getComputedStyle(sh).boxShadow;
      root.style.removeProperty('--imp-reserve-bottom');
      const sheetOk =
        Math.abs(sr.bottom - (H - 34)) <= 1 && Math.abs(sr.left - 47) <= 1 &&
        /0px 34px 0px/.test(sbs) && !/0px 34px 0px/.test(sbsDocked);
      sh.open = false;
      await window.__sleep(60);

      // 4. <imp-toast> top safe-area clearance in LTR & RTL with asymmetric notches (top:47, left:47, right:16, bottom:34) + reserved topbar.
      root.style.setProperty('--imp-inset-top', '47px');
      root.style.setProperty('--imp-inset-right', '16px');
      root.style.setProperty('--imp-inset-bottom', '34px');
      root.style.setProperty('--imp-inset-left', '47px');
      root.dir = 'ltr';
      const tl = window.__m3b.toast.toast({ title: 'Safe top LTR', duration: 0 });
      await window.__sleep(220);
      const tlr = tl.getBoundingClientRect();
      root.dir = 'rtl';
      window.dispatchEvent(new Event('resize'));
      await window.__raf(2);
      const trr = tl.getBoundingClientRect();
      root.dir = 'ltr';
      root.style.setProperty('--imp-reserve-top', '68px');
      window.dispatchEvent(new Event('resize'));
      await window.__raf(2);
      const trs = tl.getBoundingClientRect();
      root.style.removeProperty('--imp-reserve-top');
      window.__m3b.toast.clearToasts();
      const toastOk =
        tlr.top >= 47 + 10 && tlr.right <= W - 16 && tlr.left >= 47 && tlr.bottom <= H - 34 &&
        trr.top >= 47 + 10 && trr.left >= 47 && trr.right <= W - 16 && trr.bottom <= H - 34 &&
        trs.top >= 68 + 10;

      root.dir = 'ltr';
      for (const p of ['--imp-inset-top', '--imp-inset-right', '--imp-inset-bottom', '--imp-inset-left']) root.style.removeProperty(p);
      await window.__resetStage();
      return { drawerLtrOk, drawerRtlOk, drawerVkOk, dialogOk, sheetOk, toastOk };
    `);
    assert.deepEqual(r, { drawerLtrOk: true, drawerRtlOk: true, drawerVkOk: true, dialogOk: true, sheetOk: true, toastOk: true });
    assert.deepEqual(cdp.consoleErrors, []);
  });

  it('11. createWorkingToasts morphs in place, guards coalesced duplicates, re-emits only warn/danger after dismiss, and clears on abort', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const r = await cdp.eval<Record<string, unknown>>(`
      await window.__resetStage();
      const { toast, clearToasts, createWorkingToasts } = window.__m3b.toast;
      const live = () => [...document.querySelectorAll('imp-toast')].filter((el) => !el.dismissed);
      clearToasts();

      // 1. Single working toast morphs in place, clears omitted description, and wires Undo.
      const ac = new AbortController();
      const scope = createWorkingToasts(document, ac.signal);
      const w1 = scope.open('Saving item…', 'Item A');
      const openSnap = {
        count: live().length, tone: w1?.tone, dur: w1?.duration,
        role: w1?.getAttribute('role'), desc: w1?.description,
      };
      let undone = 0;
      scope.settle(w1, { title: 'Saved item', tone: 'ok', durationMs: 4000, undo: () => { undone++; } });
      const settleSnap = {
        same: live().length === 1 && live()[0] === w1,
        tone: w1?.tone, msg: w1?.message, desc: w1?.description,
        dur: w1?.duration, undo: w1?.undo,
      };
      w1.triggerUndo();
      clearToasts();

      // 2. Coalesced duplicates keep working toast until last owner settles, then replace instead of morphing repeatCount > 1.
      const c1 = scope.open('Clearing…');
      const c2 = scope.open('Clearing…');
      const coalSame = c1 === c2 && c1?.repeatCount === 2;
      scope.settle(c1, { title: 'First done', tone: 'ok', durationMs: 3000 });
      const afterFirst = { workingAlive: !c1.dismissed && c1.tone === 'info', msgs: live().map((e) => e.message) };
      scope.settle(c2, { title: 'Second done', tone: 'neutral', durationMs: 3000 });
      const afterSecond = { workingDismissed: c1.dismissed, msgs: live().map((e) => e.message) };
      clearToasts();

      // 3. Pre-existing non-owned toast is never hijacked.
      const ext = toast({ title: 'Busy…', tone: 'info', durationMs: 0 });
      const nonOwned = scope.open('Busy…');
      scope.clear();
      const extSafe = nonOwned === null && !ext.dismissed;
      clearToasts();

      // 4. Dismissed working toast suppresses ok/neutral re-emit, re-emits warn/danger.
      const dOk = scope.open('Op ok…'); dOk.dismiss();
      scope.settle(dOk, { title: 'Quiet ok', tone: 'ok', durationMs: 2000 });
      const okReemit = live().length;
      const dWarn = scope.open('Op warn…'); dWarn.dismiss();
      scope.settle(dWarn, { title: 'Conflict', tone: 'warn', durationMs: 4000 });
      const dErr = scope.open('Op err…'); dErr.dismiss();
      scope.settle(dErr, { title: 'Failed', tone: 'danger', durationMs: 4000 });
      const loudTones = live().map((e) => e.tone);
      clearToasts();

      // 5. Abort dismisses persistent working toasts and ignores later emit/settle.
      const wAbort = scope.open('Pending…');
      ac.abort();
      scope.settle(wAbort, { title: 'Late error', tone: 'danger' });
      const abortOk = wAbort.dismissed && live().length === 0;

      // 6. notify adapter bypasses DOM.
      const seen = [];
      const nScope = createWorkingToasts(document, undefined, (o) => seen.push([o.tone, o.title, o.durationMs]));
      const nw = nScope.open('Working…');
      nScope.settle(nw, { title: 'Done', tone: 'ok', durationMs: 2000 });
      clearToasts();
      return { openSnap, settleSnap, undone, coalSame, afterFirst, afterSecond, extSafe, okReemit, loudTones, abortOk, nwNull: nw === null, seen };
    `);
    assert.deepEqual(r['openSnap'], { count: 1, tone: 'info', dur: 0, role: 'status', desc: 'Item A' });
    assert.deepEqual(r['settleSnap'], { same: true, tone: 'ok', msg: 'Saved item', desc: '', dur: 4000, undo: true });
    assert.equal(r['undone'], 1);
    assert.equal(r['coalSame'], true);
    assert.deepEqual(r['afterFirst'], { workingAlive: true, msgs: ['Clearing…', 'First done'] });
    assert.deepEqual(r['afterSecond'], { workingDismissed: true, msgs: ['First done', 'Second done'] });
    assert.equal(r['extSafe'], true);
    assert.equal(r['okReemit'], 0);
    assert.deepEqual(r['loudTones'], ['warn', 'danger']);
    assert.equal(r['abortOk'], true);
    assert.equal(r['nwNull'], true);
    assert.deepEqual(r['seen'], [['info', 'Working…', 0], ['ok', 'Done', 2000]]);
    assert.deepEqual(cdp.consoleErrors, []);
  });

  it('13. <imp-sheet> sub-max detent scrollport reachability & real touch-drag on handle pill', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const touchDrag = async (x: number, y0: number, y1: number, steps = 10, cancel = false, stepMs = 12): Promise<void> => {
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y: y0, id: 1 }] });
      for (let i = 1; i <= steps; i++) {
        const y = Math.round(y0 + ((y1 - y0) * i) / steps);
        await new Promise((r) => setTimeout(r, stepMs));
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y, id: 1 }] });
      }
      await cdp!.send('Input.dispatchTouchEvent', { type: cancel ? 'touchCancel' : 'touchEnd', touchPoints: [] });
    };
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    try {
      const reach = await cdp.eval<Record<string, unknown>>(`
        await window.__resetStage();
        const root = document.documentElement;
        const stage = document.getElementById('stage');
        const st = document.createElement('style');
        st.textContent = '@layer widgets { .t-sh { overflow: clip; padding-block-end: 8px; } .t-body { flex: 1 1 0%; min-block-size: 0; overflow-y: auto; overflow-x: hidden; padding-block-end: 12px; } }';
        stage.append(st);

        // (a) Modal bottom sheet over 111px dimmed reserved bottombar, then +34px chin, then +120px VK, then non-modal.
        root.style.setProperty('--imp-reserve-bottom', '111px');
        const sh = document.createElement('imp-sheet');
        sh.className = 't-sh';
        sh.title = 'Triage';
        sh.detents = [0.55, 0.92];
        const body = document.createElement('div');
        body.className = 't-body';
        for (let i = 0; i < 12; i++) {
          const row = document.createElement('div');
          row.style.cssText = 'height: 90px; flex-shrink: 0;';
          row.textContent = 'Row ' + i;
          body.append(row);
        }
        sh.append(body);
        stage.append(sh);
        sh.open = true;
        await window.__sleep(500);
        const snap = () => {
          body.scrollTop = body.scrollHeight;
          const br = body.getBoundingClientRect();
          const lr = body.lastElementChild.getBoundingClientRect();
          return {
            bodyBot: Math.round(br.bottom),
            lastBot: Math.round(lr.bottom),
            ch: body.clientHeight,
            sh: body.scrollHeight,
            rest: parseFloat(sh.style.getPropertyValue('--_sheet-rest') || '0'),
          };
        };
        const modalBar = snap();

        root.style.setProperty('--imp-inset-bottom', '34px');
        window.dispatchEvent(new Event('resize'));
        await window.__raf(2);
        const modalChin = snap();

        root.style.setProperty('--imp-inset-kb', '120px');
        window.dispatchEvent(new Event('resize'));
        await window.__raf(2);
        const modalVk = snap();

        root.style.removeProperty('--imp-inset-kb');
        root.style.removeProperty('--imp-inset-bottom');
        sh.modal = false;
        await window.__sleep(120);
        const nonModalBar = snap();

        // Manual --_sheet-y override must not shrink scrollport (decoupled from --_sheet-rest).
        const chBeforeY = body.clientHeight;
        sh.style.setProperty('--_sheet-y', '900px');
        const chAfterY = body.clientHeight;
        sh.remove();

        // (b) Direct-scroll sheet with content taller than 0.55 visible height (474px) but shorter than 0.92 (793px).
        root.style.removeProperty('--imp-reserve-bottom');
        const dsh = document.createElement('imp-sheet');
        dsh.title = 'Short';
        dsh.detents = [0.55, 0.92];
        const block = document.createElement('div');
        const blockInner = document.createElement('div');
        blockInner.style.cssText = 'height: 520px;';
        blockInner.textContent = 'End';
        block.append(blockInner);
        dsh.append(block);
        stage.append(dsh);
        dsh.open = true;
        await window.__sleep(500);
        dsh.scrollTop = dsh.scrollHeight;
        const directShort = {
          scrollable: dsh.scrollHeight > dsh.clientHeight,
          st: dsh.scrollTop,
          lastBot: Math.round(block.getBoundingClientRect().bottom),
          portBot: Math.round(dsh.getBoundingClientRect().top + dsh.clientTop + dsh.clientHeight),
        };
        dsh.remove();

        // (b2) Inner scroller with min-block-size: 0 + overscroll-behavior: contain (no explicit flex-shrink)
        // must still shrink and scroll instead of trapping scroll at full content height.
        const ish = document.createElement('imp-sheet');
        ish.title = 'Inner';
        ish.detents = [0.55, 0.92];
        const ibody = document.createElement('div');
        ibody.style.cssText = 'display: flex; flex-direction: column; min-block-size: 0; overflow-y: auto; overscroll-behavior: contain;';
        const itall = document.createElement('div');
        itall.style.cssText = 'height: 900px; flex-shrink: 0;';
        ibody.append(itall);
        ish.append(ibody);
        stage.append(ish);
        ish.open = true;
        await window.__sleep(500);
        ibody.scrollTop = ibody.scrollHeight;
        const innerImplicit = {
          ch: ibody.clientHeight,
          sh: ibody.scrollHeight,
          st: ibody.scrollTop,
          headH: Math.round(ish.querySelector('.imp-sheet-head').getBoundingClientRect().height),
          lastBot: Math.round(itall.getBoundingClientRect().bottom),
        };
        ish.remove();

        // (c) top, start, end sub-max detent padding boxes stay inside viewport.
        const sides = {};
        for (const side of ['top', 'start', 'end']) {
          const s = document.createElement('imp-sheet');
          s.side = side;
          s.detents = [0.5, 0.9];
          s.title = side;
          stage.append(s);
          s.open = true;
          await window.__sleep(450);
          const r = s.getBoundingClientRect();
          sides[side] = {
            t: Math.round(r.top + s.clientTop),
            b: Math.round(r.top + s.clientTop + s.clientHeight),
            l: Math.round(r.left + s.clientLeft),
            r: Math.round(r.left + s.clientLeft + s.clientWidth),
          };
          s.remove();
        }

        // (d) Prepare modal sheet for real touch-drag on handle pill center.
        root.style.setProperty('--imp-reserve-bottom', '111px');
        const tsh = document.createElement('imp-sheet');
        tsh.id = 'touch-sh';
        tsh.title = 'Drag me';
        tsh.detents = [0.55, 0.92];
        const reasons = [];
        tsh.addEventListener('imp-close', (e) => reasons.push(e.detail.reason));
        stage.append(tsh);
        tsh.open = true;
        await window.__sleep(500);
        window.__touchReasons = reasons;
        const h = tsh.querySelector('.imp-sheet-handle');
        const pill = tsh.querySelector('.imp-sheet-pill');
        const pr = pill.getBoundingClientRect();
        return {
          modalBar, modalChin, modalVk, nonModalBar,
          yDecoupled: chBeforeY === chAfterY,
          directShort, innerImplicit, sides,
          handleTa: getComputedStyle(h).touchAction,
          pillPe: getComputedStyle(pill).pointerEvents,
          pillPt: { x: Math.round(pr.left + pr.width / 2), y: Math.round(pr.top + pr.height / 2) },
          initRest: parseFloat(tsh.style.getPropertyValue('--_sheet-rest') || '0'),
        };
      `);
      const mb = reach['modalBar'] as { bodyBot: number; lastBot: number; rest: number };
      const mc = reach['modalChin'] as { bodyBot: number; lastBot: number };
      const mv = reach['modalVk'] as { bodyBot: number; lastBot: number };
      const nm = reach['nonModalBar'] as { bodyBot: number; lastBot: number };
      assert.ok(mb.bodyBot <= 862 && mb.bodyBot >= 840, `modal bottom sheet uses full visible viewport above 862, got ${JSON.stringify(mb)}`);
      assert.ok(mb.lastBot <= 862, `modal last child reachable <= 862, got ${mb.lastBot}`);
      assert.ok(mc.lastBot <= 862 - 34, `modal + 34px chin clears 828, got ${mc.lastBot}`);
      assert.ok(mv.lastBot <= 862 - 34 - 120, `modal + chin + VK clears 708, got ${mv.lastBot}`);
      assert.ok(nm.lastBot <= 862 - 111, `non-modal clears safe.bottom 751, got ${nm.lastBot}`);
      assert.equal(reach['yDecoupled'], true);

      const ds = reach['directShort'] as { scrollable: boolean; st: number; lastBot: number; portBot: number };
      assert.equal(ds.scrollable, true, `short direct-scroll sheet must scroll at 0.55: ${JSON.stringify(ds)}`);
      assert.ok(ds.st > 0 && ds.lastBot <= 862 && ds.portBot <= 863, `direct-scroll reach: ${JSON.stringify(ds)}`);
      const ii = reach['innerImplicit'] as { ch: number; sh: number; st: number; headH: number; lastBot: number };
      assert.ok(ii.sh > ii.ch && ii.st > 0 && ii.lastBot <= 862 && ii.headH >= 24, `implicit-shrink inner scroller must scroll: ${JSON.stringify(ii)}`);

      const sides = reach['sides'] as Record<string, { t: number; b: number; l: number; r: number }>;
      for (const [side, box] of Object.entries(sides)) {
        assert.ok(box.t >= -1 && box.b <= 863 && box.l >= -1 && box.r <= 444, `side=${side} padding box out of viewport: ${JSON.stringify(box)}`);
      }

      assert.equal(reach['handleTa'], 'none', 'sheet handle must keep touch-action: none');
      assert.equal(reach['pillPe'], 'none', 'sheet pill must set pointer-events: none');
      const initRest = Number(reach['initRest']);
      assert.ok(initRest > 0, `expected positive initial --_sheet-rest, got ${initRest}`);

      const pt = reach['pillPt'] as { x: number; y: number };
      // Upward real touch drag on pill center expands 0.55 -> 0.92.
      await touchDrag(pt.x, pt.y, pt.y - 240, 10, false, 16);
      const afterUp = await cdp.eval<{ detent: number; rest: number; x: number; y: number }>(`
        await window.__sleep(550);
        const s = document.getElementById('touch-sh');
        const pr = s.querySelector('.imp-sheet-pill').getBoundingClientRect();
        return {
          detent: s.activeDetent,
          rest: parseFloat(s.style.getPropertyValue('--_sheet-rest') || '0'),
          x: Math.round(pr.left + pr.width / 2),
          y: Math.round(pr.top + pr.height / 2),
        };
      `);
      assert.equal(afterUp.detent, 0.92, 'real touch drag up on pill center expands sheet to 0.92');
      assert.equal(afterUp.rest, 0, 'expanded max detent clears --_sheet-rest');

      // Slow downward drag shrinks 0.92 -> 0.55 and restores --_sheet-rest on settle.
      await touchDrag(afterUp.x, afterUp.y, afterUp.y + 240, 16, false, 30);
      const afterDown = await cdp.eval<{ detent: number; rest: number; x: number; y: number }>(`
        await window.__sleep(600);
        const s = document.getElementById('touch-sh');
        const pr = s.querySelector('.imp-sheet-pill').getBoundingClientRect();
        return {
          detent: s.activeDetent,
          rest: parseFloat(s.style.getPropertyValue('--_sheet-rest') || '0'),
          x: Math.round(pr.left + pr.width / 2),
          y: Math.round(pr.top + pr.height / 2),
        };
      `);
      assert.equal(afterDown.detent, 0.55, 'real touch drag down shrinks sheet to 0.55');
      assert.equal(afterDown.rest, initRest, 'shrinking restores --_sheet-rest after settle');

      // Cancelled drag restores 0.55 and --_sheet-rest.
      await touchDrag(afterDown.x, afterDown.y, afterDown.y - 120, 6, true, 16);
      const afterCancel = await cdp.eval<{ detent: number; rest: number; open: boolean; x: number; y: number }>(`
        await window.__sleep(550);
        const s = document.getElementById('touch-sh');
        const pr = s.querySelector('.imp-sheet-pill').getBoundingClientRect();
        return {
          detent: s.activeDetent,
          rest: parseFloat(s.style.getPropertyValue('--_sheet-rest') || '0'),
          open: s.open,
          x: Math.round(pr.left + pr.width / 2),
          y: Math.round(pr.top + pr.height / 2),
        };
      `);
      assert.equal(afterCancel.open, true);
      assert.equal(afterCancel.detent, 0.55);
      assert.equal(afterCancel.rest, initRest, 'touchCancel restores --_sheet-rest');

      // Fast downward drag dismisses via swipe.
      await touchDrag(afterCancel.x, afterCancel.y, afterCancel.y + 320, 6, false, 8);
      const afterDismiss = await cdp.eval<{ open: boolean; reasons: string[] }>(`
        await window.__sleep(550);
        const s = document.getElementById('touch-sh');
        return { open: s.open, reasons: window.__touchReasons };
      `);
      assert.equal(afterDismiss.open, false);
      assert.ok(afterDismiss.reasons.includes('swipe'), `expected swipe close, got ${JSON.stringify(afterDismiss.reasons)}`);

      // Independent gesture.ts check: real touch drag starting on a hit-testable child span completes without cancel.
      const childPt = await cdp.eval<{ x: number; y: number }>(`
        document.documentElement.style.removeProperty('--imp-reserve-bottom');
        await window.__resetStage();
        const { attachDrag } = await import('/ui/core/gesture.js');
        const btn = document.createElement('button');
        btn.style.cssText = 'position:fixed;left:160px;top:300px;width:120px;height:60px;touch-action:none;padding:0;';
        const span = document.createElement('span');
        span.style.cssText = 'display:block;width:100%;height:100%;';
        btn.append(span);
        document.getElementById('stage').append(btn);
        window.__dragAc = new AbortController();
        window.__dragPhases = [];
        attachDrag(btn, { signal: window.__dragAc.signal, role: 'sheet', axis: 'both', onFrame: (f) => window.__dragPhases.push(f.phase) });
        return { x: 220, y: 330 };
      `);
      await touchDrag(childPt.x, childPt.y, childPt.y - 120, 6, false, 16);
      const dragPhases = await cdp.eval<string[]>(`
        window.__dragAc.abort();
        return window.__dragPhases;
      `);
      assert.equal(dragPhases[0], 'start');
      assert.equal(dragPhases[dragPhases.length - 1], 'end', `child-span touch drag must not cancel: ${JSON.stringify(dragPhases)}`);
      assert.equal(dragPhases.includes('cancel'), false);
      assert.deepEqual(cdp.consoleErrors, []);
    } finally {
      await cdp.eval(`
        for (const p of ['--imp-reserve-bottom', '--imp-inset-bottom', '--imp-inset-kb']) document.documentElement.style.removeProperty(p);
      `);
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    }
  });

  it('14. <imp-drawer> direct & inner-scroller wheel/touch scroll, .imp-drawer-edge pan-y vs swipe-dismiss & nested <imp-textarea> chaining', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const drag2d = async (x0: number, y0: number, x1: number, y1: number, steps = 8, stepMs = 14): Promise<void> => {
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: x0, y: y0, id: 1 }] });
      for (let i = 1; i <= steps; i++) {
        await new Promise((r) => setTimeout(r, stepMs));
        await cdp!.send('Input.dispatchTouchEvent', {
          type: 'touchMove',
          touchPoints: [{ x: Math.round(x0 + ((x1 - x0) * i) / steps), y: Math.round(y0 + ((y1 - y0) * i) / steps), id: 1 }],
        });
      }
      await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 140));
    };
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    try {
      // (a) Direct-scroll <imp-drawer side="start"> with header/footer slots, nested <imp-textarea>, and .imp-drawer-edge.
      const dir = await cdp.eval<{
        ch: number; sh: number; edgeInlineTa: string; edgeCompTa: string; edgeX: number; edgeHit: boolean;
        headH: number; hdrH: number; ftrH: number; shrinks: string[];
        bodyPt: { x: number; y: number }; taPt: { x: number; y: number };
      }>(`
        await window.__resetStage();
        if (!document.getElementById('t14-ta-css')) {
          const lnk = document.createElement('link');
          lnk.id = 't14-ta-css';
          lnk.rel = 'stylesheet';
          lnk.href = '/ui/components/textarea.css';
          await new Promise((res, rej) => { lnk.onload = res; lnk.onerror = rej; document.head.append(lnk); });
        }
        await import('/ui/components/textarea.js');
        const dr = document.createElement('imp-drawer');
        dr.id = 't14-direct';
        dr.side = 'start';
        dr.title = 'Direct';
        const hdr = document.createElement('div');
        hdr.dataset.slot = 'header';
        hdr.style.cssText = 'height: 36px;';
        hdr.textContent = 'Subhead';
        const wrap = document.createElement('div');
        wrap.style.cssText = 'display: flex; flex-direction: column; gap: 12px;';
        const ta = document.createElement('imp-textarea');
        ta.setAttribute('rows', '4');
        ta.value = 'short note';
        wrap.append(ta);
        for (let i = 0; i < 16; i++) {
          const row = document.createElement('div');
          row.style.cssText = 'height: 90px;';
          row.textContent = 'Direct row ' + i;
          wrap.append(row);
        }
        const ftr = document.createElement('div');
        ftr.dataset.slot = 'footer';
        ftr.style.cssText = 'height: 40px;';
        ftr.textContent = 'Footer';
        dr.append(hdr, wrap, ftr);
        window.__t14Reasons = [];
        dr.addEventListener('imp-close', (e) => window.__t14Reasons.push(e.detail.reason));
        document.getElementById('stage').append(dr);
        dr.open = true;
        await window.__sleep(350);
        const edge = dr.querySelector('.imp-drawer-edge');
        const er = edge.getBoundingClientRect();
        const edgeX = Math.round(er.left + er.width / 2);
        const head = dr.querySelector('.imp-drawer-head');
        const tar = ta.getBoundingClientRect();
        return {
          ch: dr.clientHeight,
          sh: dr.scrollHeight,
          edgeInlineTa: edge.style.touchAction,
          edgeCompTa: getComputedStyle(edge).touchAction,
          edgeX,
          edgeHit: document.elementFromPoint(edgeX, 400) === edge,
          headH: Math.round(head.getBoundingClientRect().height),
          hdrH: Math.round(hdr.getBoundingClientRect().height),
          ftrH: Math.round(ftr.getBoundingClientRect().height),
          shrinks: [head, hdr, ftr].map((e) => getComputedStyle(e).flexShrink),
          bodyPt: { x: 160, y: 520 },
          taPt: { x: Math.round(tar.left + tar.width / 2), y: Math.round(tar.top + tar.height / 2) },
        };
      `);
      assert.equal(dir.edgeInlineTa, 'pan-y', '.imp-drawer-edge inline touchAction must be pan-y');
      assert.equal(dir.edgeCompTa, 'pan-y', '.imp-drawer-edge computed touch-action must be pan-y');
      assert.equal(dir.edgeHit, true, '.imp-drawer-edge must be hit-testable');
      assert.ok(dir.sh > dir.ch + 400, `direct-scroll drawer must overflow: ${JSON.stringify(dir)}`);
      assert.deepEqual(dir.shrinks, ['0', '0', '0']);
      assert.ok(dir.headH >= 24 && dir.hdrH >= 36 && dir.ftrH >= 40, `chrome/slots stay unshrunk: ${JSON.stringify(dir)}`);

      // Wheel & touch over nested non-overflowing <imp-textarea> chain to direct-scroll drawer.
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: dir.taPt.x, y: dir.taPt.y, deltaX: 0, deltaY: 220 });
      await new Promise((r) => setTimeout(r, 140));
      const taWheelSt = await cdp.eval<number>(`return document.getElementById('t14-direct').scrollTop;`);
      assert.ok(taWheelSt > 40, `wheel over <imp-textarea> must scroll drawer, got ${taWheelSt}`);

      await cdp.eval(`document.getElementById('t14-direct').scrollTop = 0; await window.__raf(2);`);
      await drag2d(dir.taPt.x, dir.taPt.y, dir.taPt.x, dir.taPt.y - 120);
      const taTouchSt = await cdp.eval<number>(`return document.getElementById('t14-direct').scrollTop;`);
      assert.ok(taTouchSt > 20, `touch over <imp-textarea> must scroll drawer, got ${taTouchSt}`);

      // Vertical touch scroll UP & DOWN starting on .imp-drawer-edge scrolls without dismissing.
      await cdp.eval(`document.getElementById('t14-direct').scrollTop = 0; await window.__raf(2);`);
      await drag2d(dir.edgeX, 500, dir.edgeX, 260);
      const edgeUp = await cdp.eval<{ st: number; open: boolean }>(`
        const d = document.getElementById('t14-direct');
        return { st: d.scrollTop, open: d.open };
      `);
      assert.ok(edgeUp.st > 40 && edgeUp.open, `vertical touch up on .imp-drawer-edge must scroll without closing: ${JSON.stringify(edgeUp)}`);

      await cdp.eval(`document.getElementById('t14-direct').scrollTop = 260; await window.__raf(2);`);
      await drag2d(dir.edgeX, 220, dir.edgeX, 460);
      const edgeDown = await cdp.eval<{ st: number; open: boolean; lastBot: number }>(`
        const d = document.getElementById('t14-direct');
        const st = d.scrollTop;
        const open = d.open;
        d.scrollTop = d.scrollHeight;
        const lastBot = Math.round(d.querySelector('[data-slot="footer"]').getBoundingClientRect().bottom);
        d.scrollTop = 0;
        await window.__raf(2);
        return { st, open, lastBot };
      `);
      assert.ok(edgeDown.st < 200 && edgeDown.open, `vertical touch down on .imp-drawer-edge must scroll without closing: ${JSON.stringify(edgeDown)}`);
      assert.ok(edgeDown.lastBot <= 862, `direct-scroll footer reachable at maxScrollTop: ${edgeDown.lastBot}`);

      // Horizontal real touch swipe-to-close on start .imp-drawer-edge dismisses with reason 'swipe'.
      await drag2d(dir.edgeX, 400, dir.edgeX - 240, 400, 6, 10);
      const startSwipe = await cdp.eval<{ open: boolean; reasons: string[] }>(`
        await window.__sleep(300);
        return { open: document.getElementById('t14-direct').open, reasons: window.__t14Reasons };
      `);
      assert.equal(startSwipe.open, false, 'horizontal touch swipe on start .imp-drawer-edge must close');
      assert.ok(startSwipe.reasons.includes('swipe'), `expected swipe close: ${JSON.stringify(startSwipe)}`);

      // (b) Inner-scroller <imp-drawer side="end"> with NO explicit flex-shrink (implicit-shrink contract).
      const inn = await cdp.eval<{
        drCh: number; drSh: number; bCh: number; bSh: number; bBot: number; headH: number; ftrH: number;
        edgeX: number; edgeTa: string; pt: { x: number; y: number };
      }>(`
        await window.__resetStage();
        const dr = document.createElement('imp-drawer');
        dr.id = 't14-inner';
        dr.side = 'end';
        dr.title = 'Inner';
        const body = document.createElement('div');
        body.id = 't14-ibody';
        body.style.cssText = 'display: flex; flex-direction: column; min-block-size: 0; overflow-y: auto; overflow-x: hidden; overscroll-behavior: contain;';
        for (let i = 0; i < 16; i++) {
          const row = document.createElement('div');
          row.style.cssText = 'height: 90px; flex-shrink: 0;';
          row.textContent = 'Inner row ' + i;
          body.append(row);
        }
        const ftr = document.createElement('div');
        ftr.dataset.slot = 'footer';
        ftr.style.cssText = 'height: 40px;';
        ftr.textContent = 'Done';
        dr.append(body, ftr);
        window.__t14EndReasons = [];
        dr.addEventListener('imp-close', (e) => window.__t14EndReasons.push(e.detail.reason));
        document.getElementById('stage').append(dr);
        dr.open = true;
        await window.__sleep(350);
        const br = body.getBoundingClientRect();
        const edge = dr.querySelector('.imp-drawer-edge');
        const er = edge.getBoundingClientRect();
        return {
          drCh: dr.clientHeight,
          drSh: dr.scrollHeight,
          bCh: body.clientHeight,
          bSh: body.scrollHeight,
          bBot: Math.round(br.bottom),
          headH: Math.round(dr.querySelector('.imp-drawer-head').getBoundingClientRect().height),
          ftrH: Math.round(ftr.getBoundingClientRect().height),
          edgeX: Math.round(er.left + er.width / 2),
          edgeTa: getComputedStyle(edge).touchAction,
          pt: { x: Math.round(br.left + br.width / 2), y: Math.round(Math.min(600, br.top + 320)) },
        };
      `);
      assert.equal(inn.edgeTa, 'pan-y');
      assert.ok(inn.bSh > inn.bCh + 400 && inn.drSh <= inn.drCh + 2, `implicit-shrink inner scroller must own scroll: ${JSON.stringify(inn)}`);
      assert.ok(inn.headH >= 24 && inn.ftrH >= 40 && inn.bBot <= 862, `inner drawer chrome stays bounded: ${JSON.stringify(inn)}`);

      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: inn.pt.x, y: inn.pt.y, deltaX: 0, deltaY: 260 });
      await new Promise((r) => setTimeout(r, 140));
      const innWheel = await cdp.eval<number>(`return document.getElementById('t14-ibody').scrollTop;`);
      assert.ok(innWheel > 40, `wheel must scroll inner drawer body, got ${innWheel}`);

      await cdp.eval(`document.getElementById('t14-ibody').scrollTop = 0; await window.__raf(2);`);
      await drag2d(inn.pt.x, inn.pt.y, inn.pt.x, inn.pt.y - 220);
      const innTouch = await cdp.eval<{ st: number; lastBot: number; bBot: number }>(`
        const b = document.getElementById('t14-ibody');
        const st = b.scrollTop;
        b.scrollTop = b.scrollHeight;
        return {
          st,
          lastBot: Math.round(b.lastElementChild.getBoundingClientRect().bottom),
          bBot: Math.round(b.getBoundingClientRect().bottom),
        };
      `);
      assert.ok(innTouch.st > 40, `touch must scroll inner drawer body, got ${innTouch.st}`);
      assert.ok(innTouch.lastBot <= innTouch.bBot + 1 && innTouch.lastBot <= 862, `inner last child reachable: ${JSON.stringify(innTouch)}`);

      await drag2d(inn.edgeX, 400, inn.edgeX + 240, 400, 6, 10);
      const endSwipe = await cdp.eval<{ open: boolean; reasons: string[] }>(`
        await window.__sleep(300);
        return { open: document.getElementById('t14-inner').open, reasons: window.__t14EndReasons };
      `);
      assert.equal(endSwipe.open, false, 'horizontal touch swipe on end .imp-drawer-edge must close');
      assert.ok(endSwipe.reasons.includes('swipe'), `expected swipe close: ${JSON.stringify(endSwipe)}`);
      assert.deepEqual(cdp.consoleErrors, []);
    } finally {
      await cdp.eval(`document.getElementById('t14-ta-css')?.remove();`);
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    }
  });

  it('15. task-fw-4f60ea782c3c85ed: <imp-menu> trigger="manual" & declarative <imp-button> menu/popover toggle cleanly on 2nd tap/key (443/375/1440)', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
      const text = key === 'Enter' ? '\r' : key === ' ' ? ' ' : undefined;
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk,
        ...(text ? { text, unmodifiedText: text } : {}),
      });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
    };
    const pointOf = async (sel: string, xf = 0.5, yf = 0.5) => cdp!.eval<{ x: number; y: number }>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width * ${xf}, y: r.top + r.height * ${yf} };
    `);
    const activate = async (sel: string, touch: boolean, xf = 0.5, yf = 0.5): Promise<void> => {
      const { x, y } = await pointOf(sel, xf, yf);
      await cdp!.eval(`
        window.__t15Click = new Promise((res) => {
          const tm = setTimeout(() => { window.removeEventListener('click', on, true); res(); }, 400);
          const on = () => { clearTimeout(tm); setTimeout(res, 0); };
          window.addEventListener('click', on, { capture: true, once: true });
        });
      `);
      if (touch) {
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id: 1 }] });
        await new Promise((r) => setTimeout(r, 25));
        await cdp!.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      } else {
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
      }
      await cdp!.eval(`await window.__t15Click; delete window.__t15Click; await window.__raf(1);`);
    };
    const readMenu = () => cdp!.eval<{
      open: boolean; anc: string | null; expA: string | null; expB: string | null;
      active: string | null; activeItem: string | null; inert: boolean; pe: string;
      btnAInert: boolean; log: boolean[]; outsideClicks: number; picked: string[];
    }>(`
      const m = document.getElementById('t15-menu');
      const a = document.getElementById('t15-a');
      const b = document.getElementById('t15-b');
      return {
        open: m.open,
        anc: m.anchor?.id ?? null,
        expA: a.getAttribute('aria-expanded'),
        expB: b.getAttribute('aria-expanded'),
        active: document.activeElement?.id || null,
        activeItem: document.activeElement?.getAttribute('data-item-id') || null,
        inert: m.inert,
        pe: m.style.pointerEvents,
        btnAInert: a.inert || a.style.pointerEvents === 'none',
        log: [...window.__t15.log],
        outsideClicks: window.__t15.outsideClicks,
        picked: [...window.__t15.picked],
      };
    `);

    try {
      await cdp.eval(`
        await window.__resetStage();
        await Promise.all([import('/ui/components/button.js'), import('/ui/components/icon.js')]);
        for (const f of ['button', 'icon']) {
          if (!document.getElementById('t15-css-' + f)) {
            const l = document.createElement('link');
            l.id = 't15-css-' + f; l.rel = 'stylesheet'; l.href = '/ui/components/' + f + '.css';
            await new Promise((res, rej) => { l.onload = res; l.onerror = rej; document.head.append(l); });
          }
        }
        const stage = document.getElementById('stage');
        const list = document.createElement('div');
        list.id = 't15-list';
        list.style.cssText = 'display:flex;gap:16px;padding:24px;align-items:center;flex-wrap:wrap;';
        const mkIb = (id, label) => {
          const b = document.createElement('imp-button');
          b.id = id; b.variant = 'ghost'; b.size = 'sm'; b.iconOnly = true;
          b.style.cssText = 'min-inline-size:44px;min-block-size:44px;';
          b.setAttribute('aria-label', label);
          const ic = document.createElement('imp-icon'); ic.name = 'more-horizontal'; ic.size = 'sm';
          b.append(ic);
          return b;
        };
        const btnA = mkIb('t15-a', 'Row A actions'); btnA.dataset.row = 'a'; btnA.setAttribute('aria-haspopup', 'menu'); btnA.setAttribute('aria-expanded', 'false');
        const btnB = mkIb('t15-b', 'Row B actions'); btnB.dataset.row = 'b'; btnB.setAttribute('aria-haspopup', 'menu'); btnB.setAttribute('aria-expanded', 'false');
        const out = document.createElement('button'); out.id = 't15-out'; out.textContent = 'Outside'; out.style.cssText = 'min-block-size:44px;min-inline-size:80px;';
        const declBtn = mkIb('t15-decl-btn', 'Declarative menu');
        const popBtn = mkIb('t15-pop-btn', 'Overflow popover');
        const manPopBtn = mkIb('t15-mpop-btn', 'Manual popover');
        list.append(btnA, btnB, out, declBtn, popBtn, manPopBtn);

        window.__t15 = { log: [], outsideClicks: 0, picked: [] };
        out.addEventListener('click', () => { window.__t15.outsideClicks++; });

        // Delegated click listener mirrors the worst-case bubbling order; trigger="manual" must prevent double-toggle.
        const menu = document.createElement('imp-menu');
        menu.id = 't15-menu'; menu.placement = 'bottom-start'; menu.trigger = 'manual';
        menu.addEventListener('imp-close', () => { menu.anchor = null; });
        menu.addEventListener('imp-open-change', (e) => window.__t15.log.push(Boolean(e.detail.open)));
        const openFor = (btn) => {
          if (menu.open && menu.anchor === btn) { menu.hide(); return; }
          const r = btn.dataset.row;
          menu.items = [
            { id: r + '-1', label: 'Inspect ' + r, onSelect: () => window.__t15.picked.push(r + '-1') },
            { id: r + '-2', label: 'Delete ' + r },
          ];
          menu.show(btn);
        };
        list.addEventListener('click', (e) => {
          const b = e.target.closest('[data-row]');
          if (b) openFor(b);
        });
        list.addEventListener('imp-action', (e) => {
          const b = e.target.closest('[data-row]');
          if (b && e.detail?.modality === 'keyboard') openFor(b);
        });

        const declMenu = document.createElement('imp-menu');
        declMenu.id = 't15-decl-menu'; declMenu.setAttribute('anchor', 't15-decl-btn');
        declMenu.items = [{ id: 'd1', label: 'Decl 1' }];

        const pop = document.createElement('imp-popover');
        pop.id = 't15-pop'; pop.anchor = popBtn;
        const popIn = document.createElement('button'); popIn.id = 't15-pop-in'; popIn.textContent = 'Inside';
        pop.append(popIn);

        const mpop = document.createElement('imp-popover');
        mpop.id = 't15-mpop'; mpop.trigger = 'manual'; mpop.anchor = manPopBtn;
        const mpopIn = document.createElement('button'); mpopIn.id = 't15-mpop-in'; mpopIn.textContent = 'Manual inside';
        mpop.append(mpopIn);
        manPopBtn.addEventListener('imp-action', () => mpop.toggle(manPopBtn));

        stage.append(list, menu, declMenu, pop, mpop);
        await window.__sleep(60);
      `);

      for (const [w, h, touch] of [[443, 862, true], [375, 812, true], [1440, 900, false]] as const) {
        const tag = `${w}x${h}`;
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: touch });
        await cdp.send('Emulation.setTouchEmulationEnabled', touch ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        if (touch) {
          // Cancel any residual compositor touch-fling from the preceding drawer-swipe test
          // (Chromium's GestureFlingCancel otherwise consumes the first tap's synthetic click).
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 2, y: 2, id: 1 }] });
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        }
        await cdp.eval(`window.__t15.log.length = 0; window.__t15.outsideClicks = 0; await window.__sleep(40); await window.__raf(2);`);

        // 1st tap opens, 2nd tap on inner <imp-icon> closes immediately & stays closed, 3rd tap on padded edge reopens.
        await activate('#t15-a imp-icon', touch);
        let st = await readMenu();
        assert.equal(st.open, true, `${tag}: 1st tap opens`);
        assert.equal(st.expA, 'true');
        assert.equal(st.inert, false);
        assert.equal(st.pe, '');

        await activate('#t15-a imp-icon', touch);
        st = await readMenu();
        assert.equal(st.open, false, `${tag}: 2nd tap on icon closes without double-toggle`);
        assert.equal(st.expA, 'false');
        assert.equal(st.active, 't15-a', `${tag}: focus restored to trigger`);
        assert.equal(st.btnAInert, false);
        await cdp.eval(`await window.__sleep(200);`);
        assert.equal((await readMenu()).open, false, `${tag}: stays closed`);

        await activate('#t15-a', touch, 0.12, 0.15);
        st = await readMenu();
        assert.equal(st.open, true, `${tag}: 3rd tap on padded edge reopens`);
        assert.equal(st.inert, false);
        assert.equal(st.pe, '');
        assert.deepEqual(st.log, [true, false, true], `${tag}: exact 3 open-change transitions`);

        // Rapid 4th close -> 5th mid-exit reopen (no stale suppression or stuck inert/pointer-events).
        await activate('#t15-a', touch, 0.88, 0.85);
        assert.equal((await readMenu()).open, false, `${tag}: 4th tap closes`);
        await activate('#t15-a', touch);
        st = await readMenu();
        assert.equal(st.open, true, `${tag}: 5th rapid tap reopens`);
        assert.equal(st.inert, false);
        assert.equal(st.pe, '');

        // Outside tap on sibling row B's trigger dismisses A only (task-135); next tap opens B.
        await activate('#t15-b', touch);
        st = await readMenu();
        assert.equal(st.open, false, `${tag}: 1st tap on sibling dismisses A`);
        assert.equal(st.expA, 'false');
        assert.equal(st.expB, 'false');
        await activate('#t15-b', touch);
        st = await readMenu();
        assert.equal(st.open, true, `${tag}: 2nd tap on sibling opens B`);
        assert.equal(st.anc, 't15-b');
        assert.equal(st.expB, 'true');

        // Outside tap on plain button dismisses without clicking through.
        await activate('#t15-out', touch);
        st = await readMenu();
        assert.equal(st.open, false, `${tag}: outside tap closes`);
        assert.equal(st.expB, 'false');
        assert.equal(st.outsideClicks, 0, `${tag}: outside click swallowed`);

        // Declarative <imp-popover trigger="click"> & trigger="manual" on <imp-button> close on 2nd tap.
        for (const [bSel, pSel] of [['#t15-pop-btn', '#t15-pop'], ['#t15-mpop-btn', '#t15-mpop']] as const) {
          await activate(`${bSel} imp-icon`, touch);
          assert.equal(await cdp.eval<boolean>(`return document.querySelector('${pSel}').open;`), true, `${tag}: ${pSel} open`);
          await activate(`${bSel} imp-icon`, touch);
          assert.equal(await cdp.eval<boolean>(`return document.querySelector('${pSel}').open;`), false, `${tag}: ${pSel} close on 2nd tap`);
        }
      }

      // Desktop 1440x900 keyboard: Enter/Space/ArrowDown, retarget, Escape, Tab, item select, and <imp-button> declarative menu/popover.
      await cdp.eval(`document.getElementById('t15-a').focus();`);
      await pressKey('Enter', 'Enter', 13);
      assert.equal((await readMenu()).open, true, 'Enter opens manual menu');
      await cdp.eval(`document.getElementById('t15-a').focus();`);
      await pressKey('Enter', 'Enter', 13);
      let st = await readMenu();
      assert.equal(st.open, false, '2nd Enter closes manual menu');
      assert.equal(st.active, 't15-a');

      await pressKey(' ', 'Space', 32);
      assert.equal((await readMenu()).open, true, 'Space opens manual menu');
      await cdp.eval(`document.getElementById('t15-a').focus();`);
      await pressKey(' ', 'Space', 32);
      assert.equal((await readMenu()).open, false, '2nd Space closes manual menu');

      // Keyboard retarget A -> B in 1 step, Escape restores focus to B.
      await pressKey('Enter', 'Enter', 13);
      await cdp.eval(`document.getElementById('t15-b').focus();`);
      await pressKey('Enter', 'Enter', 13);
      st = await readMenu();
      assert.equal(st.open, true);
      assert.equal(st.anc, 't15-b');
      assert.equal(st.expA, 'false');
      assert.equal(st.expB, 'true');
      assert.equal(st.activeItem, 'b-1');
      await pressKey('Escape', 'Escape', 27);
      st = await readMenu();
      assert.equal(st.open, false);
      assert.equal(st.active, 't15-b');

      // Tab closes menu and advances focus to #t15-out; item select closes & restores focus.
      await pressKey('Enter', 'Enter', 13);
      await pressKey('Tab', 'Tab', 9);
      st = await readMenu();
      assert.equal(st.open, false, 'Tab closes menu');
      assert.equal(st.active, 't15-out', 'Tab moves focus past trigger');
      await cdp.eval(`document.getElementById('t15-a').focus();`);
      await pressKey('Enter', 'Enter', 13);
      await pressKey('Enter', 'Enter', 13);
      st = await readMenu();
      assert.equal(st.open, false, 'item select closes menu');
      assert.equal(st.active, 't15-a');
      assert.deepEqual(st.picked, ['a-1']);

      // Declarative <imp-menu anchor="id"> & <imp-popover> on upgraded <imp-button> toggle via Enter & Space.
      for (const [bId, oId] of [['t15-decl-btn', 't15-decl-menu'], ['t15-pop-btn', 't15-pop']] as const) {
        await cdp.eval(`document.getElementById('${bId}').focus();`);
        await pressKey('Enter', 'Enter', 13);
        assert.equal(await cdp.eval<boolean>(`return document.getElementById('${oId}').open;`), true, `${oId}: Enter opens on imp-button`);
        await cdp.eval(`document.getElementById('${bId}').focus();`);
        await pressKey('Enter', 'Enter', 13);
        assert.equal(await cdp.eval<boolean>(`return document.getElementById('${oId}').open;`), false, `${oId}: 2nd Enter closes on imp-button`);
        await pressKey(' ', 'Space', 32);
        assert.equal(await cdp.eval<boolean>(`return document.getElementById('${oId}').open;`), true, `${oId}: Space opens on imp-button`);
        await cdp.eval(`document.getElementById('${bId}').focus();`);
        await pressKey(' ', 'Space', 32);
        assert.equal(await cdp.eval<boolean>(`return document.getElementById('${oId}').open;`), false, `${oId}: 2nd Space closes on imp-button`);
      }
      await cdp.eval(`document.getElementById('t15-decl-btn').focus();`);
      await pressKey('ArrowDown', 'ArrowDown', 40);
      assert.equal(await cdp.eval<boolean>(`return document.getElementById('t15-decl-menu').open;`), true, 'ArrowDown opens declarative menu');
      await pressKey('Escape', 'Escape', 27);
      assert.equal(await cdp.eval<boolean>(`return document.getElementById('t15-decl-menu').open;`), false);
      assert.deepEqual(cdp.consoleErrors, []);
    } finally {
      await cdp.eval(`delete window.__t15; delete window.__t15Click; document.getElementById('t15-css-button')?.remove(); document.getElementById('t15-css-icon')?.remove();`);
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    }
  });

  it('16. task-901: <imp-sheet> handle :focus-visible outlines .imp-sheet-pill unclipped with 0 title overlap & <imp-dialog> centers 1-line title while keeping multi-line close top-aligned', async (t) => {
    if (!cdp) { t.skip('no Chrome'); return; }
    const pressTab = async (): Promise<void> => {
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    };
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    try {
      // Check both coarse mobile (443x862 dpr:2.44) and fine desktop (1440x900 dpr:1).
      for (const vp of [
        { tag: 'coarse-443', width: 443, height: 862, dpr: 2.44, coarse: true },
        { tag: 'fine-1440', width: 1440, height: 900, dpr: 1, coarse: false },
      ] as const) {
        await cdp.send('Emulation.setTouchEmulationEnabled', vp.coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width, height: vp.height, deviceScaleFactor: vp.dpr, mobile: vp.coarse,
        });
        await cdp.send('Emulation.setEmulatedMedia', { features: [] });
        await cdp.eval(`
          await window.__resetStage();
          document.documentElement.setAttribute('data-theme', 'terminal-one-dark');
          document.documentElement.setAttribute('data-mode', 'dark');
          const stage = document.getElementById('stage');
          const sh = document.createElement('imp-sheet');
          sh.id = 't16-sh';
          sh.title = 'Customize navigation';
          sh.detents = [0.55, 0.9];
          const body = document.createElement('p');
          body.textContent = 'Sheet body content';
          sh.append(body);
          stage.append(sh);
          sh.open = true;
          await window.__sleep(320);
        `);

        // Real keyboard Tab so native :focus-visible engages on .imp-sheet-handle.
        await cdp.eval(`document.querySelector('#t16-sh .imp-sheet-handle').focus();`);
        await pressTab();
        await cdp.eval(`
          const h = document.querySelector('#t16-sh .imp-sheet-handle');
          if (document.activeElement !== h) h.focus();
          await window.__raf(2);
        `);

        const sheetProbe = await cdp.eval<{
          handleFocusVisible: boolean;
          handleOutlineStyle: string;
          pillOutlineStyle: string;
          pillOutlineWidth: number;
          pillOutlineOffset: number;
          pillPe: string;
          sheetInnerTop: number;
          pillOutlineTop: number;
          pillOutlineBottom: number;
          titleTop: number;
          headTop: number;
          handleW: number;
          handleH: number;
          headOffset: number;
          closeOverlap: boolean;
        }>(`
          const sh = document.getElementById('t16-sh');
          const h = sh.querySelector('.imp-sheet-handle');
          const pill = sh.querySelector('.imp-sheet-pill');
          const head = sh.querySelector('.imp-sheet-head');
          const title = sh.querySelector('.imp-sheet-title');
          const close = sh.querySelector('.imp-sheet-close');
          const hc = getComputedStyle(h);
          const pc = getComputedStyle(pill);
          const sr = sh.getBoundingClientRect();
          const hr = h.getBoundingClientRect();
          const pr = pill.getBoundingClientRect();
          const hdr = head.getBoundingClientRect();
          const tr = title.getBoundingClientRect();
          const cr = close.getBoundingClientRect();
          const ow = parseFloat(pc.outlineWidth || '0');
          const oo = parseFloat(pc.outlineOffset || '0');
          return {
            handleFocusVisible: h.matches(':focus-visible'),
            handleOutlineStyle: hc.outlineStyle,
            pillOutlineStyle: pc.outlineStyle,
            pillOutlineWidth: ow,
            pillOutlineOffset: oo,
            pillPe: pc.pointerEvents,
            sheetInnerTop: sr.top + sh.clientTop,
            pillOutlineTop: pr.top - oo - ow,
            pillOutlineBottom: pr.bottom + oo + ow,
            titleTop: tr.top,
            headTop: hdr.top,
            handleW: hr.width,
            handleH: hr.height,
            headOffset: hdr.top - sr.top,
            closeOverlap: Math.min(hr.right, cr.right) > Math.max(hr.left, cr.left)
              && Math.min(hr.bottom, cr.bottom) > Math.max(hr.top, cr.top),
          };
        `);

        assert.equal(sheetProbe.handleFocusVisible, true, `${vp.tag}: handle must match :focus-visible`);
        assert.equal(sheetProbe.handleOutlineStyle, 'none', `${vp.tag}: .imp-sheet-handle outline must be none`);
        assert.equal(sheetProbe.pillOutlineStyle, 'solid', `${vp.tag}: .imp-sheet-pill must draw solid outline`);
        assert.ok(sheetProbe.pillOutlineWidth >= 2, `${vp.tag}: pill outlineWidth ${sheetProbe.pillOutlineWidth} < 2`);
        assert.equal(sheetProbe.pillPe, 'none', `${vp.tag}: .imp-sheet-pill must keep pointer-events: none`);
        assert.ok(
          sheetProbe.pillOutlineTop >= sheetProbe.sheetInnerTop + 1.5,
          `${vp.tag}: pill focus ring clipped at sheet top (outlineTop=${sheetProbe.pillOutlineTop} vs sheetInnerTop=${sheetProbe.sheetInnerTop})`,
        );
        assert.ok(
          sheetProbe.pillOutlineBottom < sheetProbe.titleTop,
          `${vp.tag}: pill focus ring overlaps .imp-sheet-title (outlineBottom=${sheetProbe.pillOutlineBottom} vs titleTop=${sheetProbe.titleTop})`,
        );
        assert.ok(
          sheetProbe.pillOutlineBottom <= sheetProbe.headTop,
          `${vp.tag}: pill focus ring intrudes into .imp-sheet-head (outlineBottom=${sheetProbe.pillOutlineBottom} vs headTop=${sheetProbe.headTop})`,
        );
        if (vp.coarse) {
          assert.ok(sheetProbe.handleW >= 44 && sheetProbe.handleH >= 44, `${vp.tag}: handle < 44px (${sheetProbe.handleW}x${sheetProbe.handleH})`);
          assert.ok(sheetProbe.headOffset <= 26, `${vp.tag}: headOffset=${sheetProbe.headOffset} > 26`);
          assert.equal(sheetProbe.closeOverlap, false, `${vp.tag}: handle overlaps close button`);
        }

        // Verify forced-colors: active keeps crisp >= 2px solid outline on .imp-sheet-pill.
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
        const fcSheet = await cdp.eval<{ matched: boolean; handleOutline: string; pillStyle: string; pillWidth: number; pillColor: string }>(`
          const h = document.querySelector('#t16-sh .imp-sheet-handle');
          const pill = document.querySelector('#t16-sh .imp-sheet-pill');
          const hc = getComputedStyle(h);
          const pc = getComputedStyle(pill);
          return {
            matched: matchMedia('(forced-colors: active)').matches,
            handleOutline: hc.outlineStyle,
            pillStyle: pc.outlineStyle,
            pillWidth: parseFloat(pc.outlineWidth || '0'),
            pillColor: pc.outlineColor,
          };
        `);
        await cdp.send('Emulation.setEmulatedMedia', { features: [] });
        assert.equal(fcSheet.matched, true, `${vp.tag}: forced-colors active`);
        // Note: ui/theme/base.css:319 declares `:focus-visible { outline: 2px solid Highlight !important; }` in @layer base,
        // which intentionally overrides @layer components in forced-colors mode; verify .imp-sheet-pill still renders crisp Highlight.
        assert.equal(fcSheet.pillStyle, 'solid', `${vp.tag}: forced-colors pill outline solid`);
        assert.ok(fcSheet.pillWidth >= 2, `${vp.tag}: forced-colors pill outlineWidth >= 2`);
        assert.notEqual(fcSheet.pillColor, 'rgba(0, 0, 0, 0)', `${vp.tag}: forced-colors pill outline color visible`);

        // Headless sheet (no title, dismissible=false): focus ring stays unclipped and headlessGap >= 0.
        const headlessProbe = await cdp.eval<{
          handleOutline: string; pillStyle: string; pillOutlineTop: number; sheetInnerTop: number; headlessGap: number;
        }>(`
          const sh = document.getElementById('t16-sh');
          sh.open = false;
          sh.remove();
          const bare = document.createElement('imp-sheet');
          bare.id = 't16-bare';
          bare.dismissible = false;
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.textContent = 'First action';
          bare.append(btn);
          document.getElementById('stage').append(bare);
          bare.open = true;
          await window.__sleep(260);
          const h = bare.querySelector('.imp-sheet-handle');
          const pill = bare.querySelector('.imp-sheet-pill');
          h.focus();
          await window.__raf(2);
          const hc = getComputedStyle(h);
          const pc = getComputedStyle(pill);
          const sr = bare.getBoundingClientRect();
          const hr = h.getBoundingClientRect();
          const pr = pill.getBoundingClientRect();
          const br = btn.getBoundingClientRect();
          const ow = parseFloat(pc.outlineWidth || '0');
          const oo = parseFloat(pc.outlineOffset || '0');
          const res = {
            handleOutline: hc.outlineStyle,
            pillStyle: pc.outlineStyle,
            pillOutlineTop: pr.top - oo - ow,
            sheetInnerTop: sr.top + bare.clientTop,
            headlessGap: br.top - hr.bottom,
          };
          bare.open = false;
          bare.remove();
          return res;
        `);
        assert.equal(headlessProbe.handleOutline, 'none', `${vp.tag}: headless handle outline none`);
        assert.equal(headlessProbe.pillStyle, 'solid', `${vp.tag}: headless pill outline solid`);
        assert.ok(headlessProbe.pillOutlineTop >= headlessProbe.sheetInnerTop, `${vp.tag}: headless pill outline unclipped`);
        assert.ok(headlessProbe.headlessGap >= 0, `${vp.tag}: headlessGap=${headlessProbe.headlessGap} < 0`);

        // <imp-dialog>: 1-line title vertically centers with close button (<= 1.5px midpoint delta);
        // 3-line title taller than close button keeps close button pinned to .imp-dialog-chrome top.
        const dlgProbe = await cdp.eval<{
          oneLineMidDelta: number;
          oneLineCloseH: number;
          multiTitleH: number;
          multiCloseH: number;
          multiCloseTopDelta: number;
          multiCloseCenteredDelta: number;
        }>(`
          const stage = document.getElementById('stage');
          const d1 = document.createElement('imp-dialog');
          d1.title = 'User config.toml';
          const p1 = document.createElement('p'); p1.textContent = 'Single-line title body.';
          d1.append(p1);
          stage.append(d1);
          d1.open = true;
          await window.__sleep(260);
          const t1 = d1.querySelector('.imp-dialog-title').getBoundingClientRect();
          const c1 = d1.querySelector('.imp-dialog-close').getBoundingClientRect();
          const oneLineMidDelta = Math.abs((t1.top + t1.height / 2) - (c1.top + c1.height / 2));
          const oneLineCloseH = c1.height;
          d1.open = false;
          d1.remove();

          const d3 = document.createElement('imp-dialog');
          d3.size = 'sm';
          d3.title = 'Confirm rotating every workspace encryption key and revoking all paired devices immediately';
          const p3 = document.createElement('p'); p3.textContent = 'Multi-line title body.';
          d3.append(p3);
          stage.append(d3);
          d3.open = true;
          await window.__sleep(260);
          const ch3 = d3.querySelector('.imp-dialog-chrome').getBoundingClientRect();
          const t3 = d3.querySelector('.imp-dialog-title').getBoundingClientRect();
          const c3 = d3.querySelector('.imp-dialog-close').getBoundingClientRect();
          d3.open = false;
          d3.remove();
          return {
            oneLineMidDelta,
            oneLineCloseH,
            multiTitleH: t3.height,
            multiCloseH: c3.height,
            multiCloseTopDelta: Math.abs(c3.top - ch3.top),
            multiCloseCenteredDelta: Math.abs((c3.top + c3.height / 2) - (ch3.top + ch3.height / 2)),
          };
        `);
        assert.ok(
          dlgProbe.oneLineMidDelta <= 1.5,
          `${vp.tag}: 1-line dialog title midpoint off by ${dlgProbe.oneLineMidDelta.toFixed(2)}px from close button (> 1.5px)`,
        );
        assert.ok(
          dlgProbe.multiTitleH > dlgProbe.multiCloseH + 12,
          `${vp.tag}: expected 3-line title taller than close button (titleH=${dlgProbe.multiTitleH}, closeH=${dlgProbe.multiCloseH})`,
        );
        assert.ok(
          dlgProbe.multiCloseTopDelta <= 1.5,
          `${vp.tag}: multi-line dialog close button drifted from chrome top by ${dlgProbe.multiCloseTopDelta.toFixed(2)}px`,
        );
        assert.ok(
          dlgProbe.multiCloseCenteredDelta > 6,
          `${vp.tag}: multi-line dialog close button should stay top-aligned, not vertically centered (delta=${dlgProbe.multiCloseCenteredDelta.toFixed(2)}px)`,
        );
      }
      assert.deepEqual(cdp.consoleErrors, []);
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
      await cdp.eval(`await window.__resetStage();`);
    }
  });
});
