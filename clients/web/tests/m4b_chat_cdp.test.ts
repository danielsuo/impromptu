/**
 * Live headless Chrome CDP verification suite for all 4 Phase 2 M4-B components:
 * `<imp-omnibox>`, `<imp-feed>`, `<imp-message>`, and `<imp-composer>` + their 4 gallery fixtures.
 *
 * Covers every AC and all 5 Must-Handle Edge Cases:
 *  1. <imp-omnibox> 0ms Mod+p, Mod+Shift+p & Mod+k Mod+k focus, modal & dock modes, /th word-boundary +
 *     frecency ranking above substring, live chordsFor <imp-kbd>, one-way <imp-badge>, expose.omnibox
 *     filtering, async-provider no-jump + AbortSignal cancel, single-layer Escape inside <imp-dialog>
 *     and with non-empty draft, per-target draft persistence across A->B->A & reload, @/# insertion,
 *     and drivable commands (omnibox.set_value/submit/run_command/clear + undo).
 *  2. IME composition safety (isComposing: true, keyCode: 229, compositionstart/end) & Shift+Enter
 *     auto-grow with internal scroll clamp + loading=true double-submit lock + failed-submit preserve
 *     across both <imp-omnibox> and <imp-composer> (incl. Mod+Enter mode).
 *  3. <imp-feed> 10,000 variable-height messages (40px-260px incl. markdown/code): < 80 mounted DOM
 *     items at #0, #5,000, and #9,999, 30-step scroll p95 <= 16.6ms, 30 streaming deltas pinned
 *     <= 2px, scroll-back immediate unpin with 0px jump on 20 appends + unread pill jump/reset,
 *     spacer-first onLoadOlder 50-item prepend <= 1px viewport anchor drift (top, mid, near-tail),
 *     unread divider, onRefresh, j/k/Arrow roving focus, and drivable feed.scroll_to/jump_latest/load_older.
 *  4. <imp-message> 0px (< 0.5px) hover & focus-within action bar shift, 0-reparent slots, tabular-nums
 *     <time datetime>, <imp-avatar> fallback, pending/failed retry + tainted badge, replyCount reply
 *     event, hostile markdown 0 script execution; <imp-composer> file picker + paste + drag-drop with
 *     maxBytes/accept rejection, removable chips + adjacent-chip/textarea focus handoff, @// combobox,
 *     and stale expectEpoch -> E_STALE_TARGET.
 *  5. Real 3-theme (default, warm-paper, terminal — all 6 distinct --imp-bg verified) x light/dark
 *     computed WCAG 2.2 AA (>= 4.5:1 text, >= 3:1 UI/focus) & data-contrast="more" AAA (>= 7:1),
 *     Accessibility.getFullAXTree roles, forced-colors: active, prefers-reduced-motion & data-motion=reduce,
 *     dir="rtl", >= 44x44px coarse targets (390px mobile + 1440px desktop), all 4 gallery fixtures,
 *     and 30x mount/unmount with 0 leaked listeners, ResizeObservers, rAFs, or timers.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from './craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const ROOT_DIR = resolve(UI_DIR, '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

const SHEETS = [
  'icon', 'avatar', 'badge', 'kbd', 'code_block', 'markdown', 'scroll', 'dialog',
  'omnibox', 'feed', 'message', 'composer',
] as const;

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'],
    '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser',
  ]) if (p && existsSync(p)) return p;
  return null;
}

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.ts': 'text/javascript; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const INDEX_HTML = `<!doctype html>
<html lang="en" data-theme="default">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M4-B Omni-Chat &amp; Omnibox CDP</title>
<link rel="stylesheet" href="/ui/theme/index.css">
${SHEETS.map((n) => `<link rel="stylesheet" href="/ui/components/${n}.css">`).join('\n')}
<style>
  html, body { inline-size: 100%; block-size: 100%; margin: 0; padding: 0; background: var(--imp-bg); color: var(--imp-fg); }
  #stage { position: relative; inline-size: 100%; min-block-size: 100%; padding: 20px; box-sizing: border-box; }
</style>
<script>
(() => {
  window.__xss = 0;
  // Track global window/document listeners, live ResizeObserver targets, pending rAFs, and timers.
  const origAdd = EventTarget.prototype.addEventListener;
  const origRem = EventTarget.prototype.removeEventListener;
  const live = new Map();
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (fn && (this === window || this === document)) {
      let arr = live.get(this); if (!arr) { arr = []; live.set(this, arr); }
      const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
      if (!arr.some((e) => e.t === type && e.fn === fn && e.cap === cap)) {
        const entry = { t: type, fn, cap };
        arr.push(entry);
        const sig = opts && typeof opts === 'object' ? opts.signal : null;
        if (sig) {
          if (sig.aborted) arr.pop();
          else sig.addEventListener('abort', () => { const i = arr.indexOf(entry); if (i >= 0) arr.splice(i, 1); }, { once: true });
        }
      }
    }
    return origAdd.call(this, type, fn, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    const arr = live.get(this);
    if (arr && fn) {
      const cap = typeof opts === 'boolean' ? opts : Boolean(opts && opts.capture);
      const i = arr.findIndex((e) => e.t === type && e.fn === fn && e.cap === cap);
      if (i >= 0) arr.splice(i, 1);
    }
    return origRem.call(this, type, fn, opts);
  };
  const OrigRO = window.ResizeObserver;
  const roTargets = new Map();
  window.ResizeObserver = class TrackedRO extends OrigRO {
    constructor(cb) { super(cb); roTargets.set(this, new Set()); }
    observe(t, o) { roTargets.get(this)?.add(t); return super.observe(t, o); }
    unobserve(t) { roTargets.get(this)?.delete(t); return super.unobserve(t); }
    disconnect() { roTargets.get(this)?.clear(); return super.disconnect(); }
  };
  const rafs = new Set(), timers = new Set();
  const oRaf = window.requestAnimationFrame.bind(window), oCaf = window.cancelAnimationFrame.bind(window);
  window.requestAnimationFrame = (cb) => { const id = oRaf((t) => { rafs.delete(id); cb(t); }); rafs.add(id); return id; };
  window.cancelAnimationFrame = (id) => { rafs.delete(id); oCaf(id); };
  const oSt = window.setTimeout.bind(window), oCt = window.clearTimeout.bind(window);
  window.setTimeout = (cb, ms, ...a) => { const id = oSt((...x) => { timers.delete(id); cb(...x); }, ms, ...a); timers.add(id); return id; };
  window.clearTimeout = (id) => { timers.delete(id); oCt(id); };
  const oSi = window.setInterval.bind(window), oCi = window.clearInterval.bind(window);
  window.setInterval = (cb, ms, ...a) => { const id = oSi(cb, ms, ...a); timers.add(id); return id; };
  window.clearInterval = (id) => { timers.delete(id); oCi(id); };
  window.__leakSnapshot = () => {
    let ro = 0;
    for (const s of roTargets.values()) ro += s.size;
    return {
      listeners: (live.get(window)?.length ?? 0) + (live.get(document)?.length ?? 0),
      roTargets: ro,
      rafs: rafs.size,
      timers: timers.size,
    };
  };
})();
</script>
</head>
<body><main id="stage"></main></body>
</html>`;

function transpileTs(filePath: string): string {
  const js = stripTypeScriptTypes(readFileSync(filePath, 'utf8'), { mode: 'strip' });
  return js.replace(/(from\s+['"]|import\s+['"]|import\s*\(\s*['"])(\.\.?\/[^'"]+?)(['"])/g, (_m, pre: string, spec: string, post: string) =>
    /\.[a-z]+$/i.test(spec) ? `${pre}${spec}${post}` : `${pre}${spec}.ts${post}`);
}

class CdpClient {
  private readonly _ws: WebSocket;
  private _id = 0;
  private readonly _pending = new Map<number, { resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void }>();

  private constructor(ws: WebSocket) {
    this._ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
      if (!msg.id) return;
      const p = this._pending.get(msg.id);
      if (!p) return;
      this._pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message)); else p.resolve(msg.result ?? {});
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

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = ++this._id;
    return new Promise((resolve, reject) => {
      this._pending.set(id, { resolve, reject });
      this._ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const res = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const exc = res['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate exception');
    const remote = res['result'] as { value?: T } | undefined;
    return remote?.value as T;
  }

  close(): void { try { this._ws.close(); } catch { /* ignore */ } }
}

const chromePath = findChrome();
if (!chromePath && REQUIRE_CDP) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found');

describe('Phase 2 M4-B — live Chromium CDP suite', { skip: !chromePath }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let userDataDir: string | null = null;
  let baseUrl = '';

  before(async () => {
    server = createServer((req, res) => {
      const urlPath = (req.url ?? '/').split('?')[0] ?? '/';
      if (urlPath === '/' || urlPath === '/index.html') {
        res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(INDEX_HTML); return;
      }
      if (urlPath === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      const full = urlPath.startsWith('/ui/')
        ? resolve(UI_DIR, `.${urlPath.slice(3)}`)
        : resolve(ROOT_DIR, `.${urlPath}`);
      const tsAlt = full.endsWith('.js') ? `${full.slice(0, -3)}.ts` : `${full}.ts`;
      const candidate = existsSync(full) ? full : existsSync(tsAlt) ? tsAlt : null;
      if (!candidate || !candidate.startsWith(UI_DIR)) { res.writeHead(404); res.end('not found'); return; }
      const ext = extname(candidate);
      const body = ext === '.ts' ? transpileTs(candidate) : readFileSync(candidate);
      res.writeHead(200, { 'content-type': MIME[ext] ?? 'application/octet-stream', 'cache-control': 'no-store' });
      res.end(body);
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    const tmpRoot = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpRoot, { recursive: true });
    userDataDir = mkdtempSync(join(tmpRoot, 'imp-m4b-cdp-'));

    chrome = spawn(chromePath!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--disable-extensions',
      '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome CDP startup timeout: ${buf}`)), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m) { clearTimeout(timer); res(m[1]!); }
      });
      chrome!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited ${code}: ${buf}`)); });
    });

    const jsonBase = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = await (await fetch(`${jsonBase}/json/list`)).json() as { type: string; webSocketDebuggerUrl: string }[];
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'missing Chrome page target');
    cdp = await CdpClient.connect(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await cdp.eval(`new Promise((r) => document.readyState === 'complete' ? r(true) : window.addEventListener('load', () => r(true), { once: true }))`);
    await cdp.eval(`(async () => {
      window.__mods = {
        omnibox: await import('/ui/components/omnibox.ts'),
        feed: await import('/ui/components/feed.ts'),
        message: await import('/ui/components/message.ts'),
        composer: await import('/ui/components/composer.ts'),
        dialog: await import('/ui/components/dialog.ts'),
        dispatch: await import('/ui/core/dispatch.ts'),
        drivable: await import('/ui/core/drivable.ts'),
        key: await import('/ui/core/key.ts'),
        doors: await import('/ui/core/doors.ts'),
      };
      return true;
    })()`);
  });

  after(async () => {
    cdp?.close(); cdp = null;
    const proc = chrome; chrome = null;
    const dir = userDataDir; userDataDir = null;
    const srv = server; server = null;
    try {
      await stopChromeAndCleanProfile(proc, dir);
    } finally {
      if (srv) await new Promise<void>((r) => srv.close(() => r()));
    }
  });

  it('Edge 1: <imp-omnibox> 0ms focus, /th ranking + live chords + one-way badge, async no-jump + abort, single-layer Escape in <imp-dialog>, per-target drafts & drivable', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const { bindOmniboxHost, clearOmniboxPersistence, recordOmniboxFrecency } = window.__mods.omnibox;
      const { createDispatcher } = window.__mods.dispatch;
      const { enumerateDrivables } = window.__mods.drivable;
      clearOmniboxPersistence();

      const ac = new AbortController();
      const disp = createDispatcher({ signal: ac.signal });
      let ranTheme = 0, ranHidden = 0, ranReset = 0;
      disp.registerCommand(null, {
        id: 'view.toggle_theme', title: 'Toggle Theme', description: 'Switch scheme', category: 'View',
        door: 'two-way', capabilities: ['ui.navigate'], run: () => { ranTheme++; return 'toggled'; },
      }, ac.signal);
      disp.registerCommand(null, {
        id: 'view.toggle_threads', title: 'Toggle Threads', description: 'Show thread list', category: 'View',
        door: 'two-way', capabilities: ['ui.navigate'], run: () => 'threads',
      }, ac.signal);
      disp.registerCommand(null, {
        id: 'diag.gather', title: 'Gather Logs', description: 'Substring match only', category: 'Debug',
        door: 'read', capabilities: ['ui.read'], run: () => 'logs',
      }, ac.signal);
      disp.registerCommand(null, {
        id: 'session.reset_th', title: 'Threshold Reset', description: 'Irreversible reset', category: 'Safety',
        door: 'one-way', capabilities: ['ui.navigate'],
        confirm: () => ({ title: 'Reset threshold?', body: 'Cannot be undone.', confirmLabel: 'Reset', tone: 'danger' }),
        run: () => { ranReset++; return 'reset'; },
      }, ac.signal);
      disp.registerCommand(null, {
        id: 'internal.throat', title: 'Throat Hidden', description: 'Must not appear',
        door: 'read', capabilities: ['ui.read'], expose: { omnibox: false }, run: () => { ranHidden++; return 'no'; },
      }, ac.signal);

      // Remapped live chordsFor + standard Mod+k Mod+k chord.
      let remappedChord = 'Alt+Shift+t';
      let omniChords = ['Mod+Shift+p', 'Mod+p', 'Mod+k Mod+k'];
      const fakeKeys = {
        chordsFor: (id) => id === 'view.toggle_theme' ? [remappedChord] : id === 'omnibox.focus' ? omniChords : [],
      };
      bindOmniboxHost({ dispatcher: disp, keyEngine: fakeKeys, signal: ac.signal });
      recordOmniboxFrecency('cmd:view.toggle_theme');
      recordOmniboxFrecency('cmd:view.toggle_theme');

      const omni = document.createElement('imp-omnibox');
      stage.appendChild(omni);
      const inp = omni.inputElement;
      const rootPlaceholder = inp.placeholder;
      const rootPillHidden = omni.querySelector('[data-part="target"]').hidden;

      // 0ms synchronous plain focus on Mod+p (no '?', no popup, preventDefault) and unbind respect.
      document.body.focus();
      const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
      const modInit = isMac ? { metaKey: true } : { ctrlKey: true };
      const wrongModInit = isMac ? { ctrlKey: true } : { metaKey: true };
      const wrongModEv = new KeyboardEvent('keydown', { key: 'p', bubbles: true, cancelable: true, ...wrongModInit });
      document.dispatchEvent(wrongModEv);
      const wrongModFocused = document.activeElement === inp || wrongModEv.defaultPrevented;
      const modPEv = new KeyboardEvent('keydown', { key: 'p', bubbles: true, cancelable: true, ...modInit });
      document.dispatchEvent(modPEv);
      const modPSameTickFocus = document.activeElement === inp;
      const modPPrevented = modPEv.defaultPrevented;
      const modPValue = omni.value;
      const modPPopupOpen = omni.popupOpen;

      // 0ms synchronous focus on Mod+Shift+p (same tick, zero rAF), then Mod+p clears open bare '?'.
      inp.blur();
      document.body.focus();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', shiftKey: true, bubbles: true, cancelable: true, ...modInit }));
      const sameTickFocus = document.activeElement === inp;
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'p', bubbles: true, cancelable: true, ...modInit }));
      const modPClearedBrowse = document.activeElement === inp && omni.value === '' && !omni.popupOpen;

      // Unbinding Mod+p from live chordsFor lets native Mod+p pass through.
      inp.blur();
      omniChords = ['Mod+Shift+p', 'Mod+k Mod+k'];
      const unboundModPEv = new KeyboardEvent('keydown', { key: 'p', bubbles: true, cancelable: true, ...modInit });
      document.dispatchEvent(unboundModPEv);
      const modPUnboundIgnored = document.activeElement !== inp && !unboundModPEv.defaultPrevented;
      omniChords = ['Mod+Shift+p', 'Mod+p', 'Mod+k Mod+k'];

      // 0ms synchronous focus on Mod+k Mod+k in standard chord mode.
      inp.blur();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true, ...modInit }));
      const afterFirstK = document.activeElement === inp;
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true, ...modInit }));
      const afterSecondK = document.activeElement === inp;

      // Async provider: assert AbortSignal cancel on superseded query AND cursor-stable no-jump.
      const signals = [];
      let resolveSlow = null;
      omni.value = '';
      omni.providers = [
        {
          id: 'async-search',
          triggers: ['?', '/'],
          query: ({ query, signal }) => {
            signals.push({ query, signal });
            return new Promise((r) => { resolveSlow = r; });
          },
        },
        {
          id: 'mentions',
          triggers: ['@'],
          query: () => [{ id: 'm-mira', label: 'mira', description: 'Collaborator' }],
        },
      ];

      const typeIn = (val) => { inp.value = val; inp.setSelectionRange(val.length, val.length); inp.dispatchEvent(new Event('input', { bubbles: true })); };
      typeIn('/t');
      typeIn('/th');
      const firstAborted = signals[0]?.signal.aborted === true;
      const secondLive = signals[1]?.signal.aborted === false;

      const optionsBefore = Array.from(omni.querySelectorAll('[data-part="option"]')).map((el) => ({
        id: el.dataset.itemId,
        label: el.querySelector('.imp-omnibox-option-label')?.textContent,
        chord: el.querySelector('imp-kbd')?.getAttribute('chord') ?? null,
        oneWay: Boolean(el.querySelector('[data-part="one-way"]')),
      }));
      const popupTopLayer = omni.querySelector('[data-part="popup"]').matches(':popover-open');

      // Arrow down to index #1, then resolve slow async provider with massive scoreBoost: active #1 MUST NOT JUMP!
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      const activeBeforeId = omni.querySelector('[data-part="option"][data-active]')?.dataset.itemId;
      const activeDescBefore = inp.getAttribute('aria-activedescendant');
      resolveSlow([
        { id: 'async-top', label: 'th', description: 'Exact async match', scoreBoost: 9000 },
        { id: 'async-two', label: 'Theme Async', description: 'Prefix async match', scoreBoost: 5000 },
      ]);
      await Promise.resolve();
      await Promise.resolve();
      const optionsAfter = Array.from(omni.querySelectorAll('[data-part="option"]')).map((el) => el.dataset.itemId);
      const activeAfterId = omni.querySelector('[data-part="option"][data-active]')?.dataset.itemId;
      const activeAfterIdx = optionsAfter.indexOf(activeAfterId);
      const activeDescAfter = inp.getAttribute('aria-activedescendant');

      // Live remapped chord updates immediately on next query.
      remappedChord = 'Ctrl+Alt+m';
      typeIn('/toggle theme');
      const updatedChord = omni.querySelector('[data-part="option"] imp-kbd')?.getAttribute('chord');

      // Press Enter to invoke Toggle Theme command.
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await Promise.resolve();

      // @ mention inline insertion.
      typeIn('hello @mi');
      const mentionOpen = omni.popupOpen;
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await Promise.resolve();
      const afterMention = omni.value;

      // Per-target draft persistence across A -> B -> A AND across unmount/reload!
      omni.value = '';
      omni.target = { id: 'thread-a', label: 'Thread A', clearable: true };
      const pillShown = !omni.querySelector('[data-part="target"]').hidden;
      typeIn('unsent reply on A');
      omni.target = { id: 'thread-b', label: 'Thread B', clearable: true };
      const bInitial = omni.value;
      typeIn('unsent reply on B');
      omni.target = { id: 'thread-a', label: 'Thread A', clearable: true };
      const aRestored = omni.value;
      omni.target = { id: 'thread-b', label: 'Thread B', clearable: true };
      const bRestored = omni.value;

      // Simulate reload: remove element, mount a brand-new <imp-omnibox> with target A.
      omni.remove();
      const omni2 = document.createElement('imp-omnibox');
      omni2.target = { id: 'thread-a', label: 'Thread A', clearable: true };
      stage.appendChild(omni2);
      const aAfterReload = omni2.value;

      // Submit to target A clears A draft and keeps editor focused (0 blur frames) without touching B draft.
      const submits = [];
      let sendBlurs = 0;
      omni2.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') submits.push(e.detail); });
      omni2.inputElement.focus();
      const onSendBlur = () => { sendBlurs++; };
      omni2.inputElement.addEventListener('blur', onSendBlur);
      omni2.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      omni2.inputElement.removeEventListener('blur', onSendBlur);
      const aClearedAfterSend = omni2.value;
      const focusedAfterSend = document.activeElement === omni2.inputElement && sendBlurs === 0;
      omni2.target = { id: 'thread-b', label: 'Thread B' };
      const bUntouched = omni2.value;
      // Clear target pill returns to root target.
      omni2.querySelector('[data-part="target-clear"]').click();
      const backAtRoot = omni2.target === null && omni2.querySelector('[data-part="target"]').hidden;

      // Single-layer Escape inside an open <imp-dialog>: Escape #1 closes popup only (keeps draft & dialog open);
      // Escape #2 clears draft (keeps dialog open); Escape #3 closes dialog!
      omni2.remove();
      const dlg = document.createElement('imp-dialog');
      dlg.label = 'Nested dialog';
      const inner = document.createElement('imp-omnibox');
      inner.id = 'dlg-omni';
      dlg.appendChild(inner);
      stage.appendChild(dlg);
      dlg.show();
      inner.focus();
      const di = inner.inputElement;
      di.value = '/th'; di.setSelectionRange(3, 3); di.dispatchEvent(new Event('input', { bubbles: true }));
      const esc0 = { dlg: dlg.open, pop: inner.popupOpen, val: inner.value };
      di.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const esc1 = { dlg: dlg.open, pop: inner.popupOpen, val: inner.value };
      di.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const esc2 = { dlg: dlg.open, pop: inner.popupOpen, val: inner.value };
      di.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const esc3 = { dlg: dlg.open };
      dlg.remove();

      // Modal mode + attachDrivable commands (set_value + undo, submit, run_command, clear).
      const modal = document.createElement('imp-omnibox');
      modal.id = 'modal-omni';
      modal.mode = 'modal';
      stage.appendChild(modal);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', shiftKey: true, bubbles: true, cancelable: true, ...modInit }));
      const modalOpened0ms = modal.hasAttribute('open') && document.activeElement === modal.inputElement;
      const modalSubmits = [];
      modal.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') modalSubmits.push(e.detail.value); });
      const { defaultDispatcher } = window.__mods.dispatch;
      const agentOpts = { target: modal, source: 'webmcp', manifest: { capabilities: ['ui.select', 'ui.navigate'] } };
      const r1 = await defaultDispatcher.dispatch('omnibox.set_value', { value: 'agent hello' }, agentOpts);
      const r2 = await defaultDispatcher.dispatch('omnibox.submit', {}, agentOpts);
      const modalClosedAfterSend = !modal.hasAttribute('open') && document.activeElement !== modal.inputElement;
      const r3 = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'view.toggle_theme' }, agentOpts);
      await defaultDispatcher.dispatch('omnibox.set_value', { value: 'scratch' }, agentOpts);
      const r4 = await defaultDispatcher.dispatch('omnibox.clear', {}, { ...agentOpts, source: 'keyboard' });
      const clearedVal = modal.value;
      await defaultDispatcher.undoStack.undo();
      const undoneClear = modal.value;
      const drvKind = enumerateDrivables().find((n) => n.kind === 'omnibox')?.kind;

      modal.remove();
      clearOmniboxPersistence();
      ac.abort();
      return {
        rootPlaceholder, rootPillHidden, wrongModFocused, modPSameTickFocus, modPPrevented, modPValue, modPPopupOpen,
        sameTickFocus, modPClearedBrowse, modPUnboundIgnored, afterFirstK, afterSecondK,
        firstAborted, secondLive, popupTopLayer, optionsBefore, optionsAfter,
        activeBeforeId, activeAfterId, activeAfterIdx, activeDescBefore, activeDescAfter,
        updatedChord, ranTheme, ranHidden, ranReset, mentionOpen, afterMention,
        pillShown, bInitial, aRestored, bRestored, aAfterReload, submits, aClearedAfterSend, focusedAfterSend, modalClosedAfterSend, bUntouched, backAtRoot,
        esc0, esc1, esc2, esc3, modalOpened0ms, modalSubmits,
        drivableOk: [r1.ok, r2.ok, r3.ok, r4.ok], clearedVal, undoneClear, drvKind,
      };
    })()`);

    assert.equal(res['rootPlaceholder'], 'Message · ? · > · # · / · @');
    assert.equal(res['focusedAfterSend'], true, 'successful Enter submit must keep docked omnibox input focused with 0 blur frames');
    assert.equal(res['modalClosedAfterSend'], true, 'modal omnibox submit must close overlay and release input focus');
    assert.equal((res['rootPlaceholder'] as string).startsWith('>'), false, 'zero leading > terminal prompt in placeholder');
    assert.equal(res['rootPillHidden'], true);
    assert.equal(res['wrongModFocused'], false, 'wrong-platform modifier + p must not focus omnibox');
    assert.equal(res['modPSameTickFocus'], true, 'Mod+p must focus in 0ms same tick');
    assert.equal(res['modPPrevented'], true, 'Mod+p must preventDefault to suppress browser print');
    assert.equal(res['modPValue'], '', 'Mod+p must not prefill ? on empty draft');
    assert.equal(res['modPPopupOpen'], false, 'Mod+p must not open browse popup');
    assert.equal(res['sameTickFocus'], true, 'Mod+Shift+p must focus in 0ms same tick');
    assert.equal(res['modPClearedBrowse'], true, 'Mod+p must clear open bare ? browse popup');
    assert.equal(res['modPUnboundIgnored'], true, 'unbound Mod+p must pass through unhandled');
    assert.equal(res['afterFirstK'], false);
    assert.equal(res['afterSecondK'], true, 'Mod+k Mod+k must focus in 0ms same tick');
    assert.equal(res['firstAborted'], true, 'superseded query must abort prior AbortSignal');
    assert.equal(res['secondLive'], true);
    assert.equal(res['popupTopLayer'], true);

    const beforeOpts = res['optionsBefore'] as { id: string; chord: string | null; oneWay: boolean }[];
    const ids = beforeOpts.map((o) => o.id);
    assert.equal(ids.includes('cmd:internal.throat'), false, 'expose.omnibox=false must be excluded');
    // Word-boundary + frecency Toggle Theme & prefix Threshold Reset rank strictly above substring Gather Logs.
    assert.ok(ids.indexOf('cmd:view.toggle_theme') < ids.indexOf('cmd:view.toggle_threads'));
    assert.ok(ids.indexOf('cmd:view.toggle_threads') < ids.indexOf('cmd:diag.gather'));
    assert.equal(beforeOpts.find((o) => o.id === 'cmd:view.toggle_theme')?.chord, 'Alt+Shift+t');
    assert.equal(beforeOpts.find((o) => o.id === 'cmd:session.reset_th')?.oneWay, true);

    // Async no-jump: index #1 stays identical, late items sit strictly at index >= 2!
    assert.equal(res['activeAfterId'], res['activeBeforeId']);
    assert.equal(res['activeAfterIdx'], 1);
    assert.equal(res['activeDescAfter'], res['activeDescBefore']);
    const afterIds = res['optionsAfter'] as string[];
    assert.ok(afterIds.indexOf('async-top') >= 2 && afterIds.indexOf('async-two') >= 2);

    assert.equal(res['updatedChord'], 'Ctrl+Alt+m');
    assert.equal(res['ranTheme'], 2);
    assert.equal(res['ranHidden'], 0);
    assert.equal(res['mentionOpen'], true);
    assert.equal(res['afterMention'], 'hello @mira ');
    assert.equal(res['pillShown'], true);
    assert.equal(res['bInitial'], '');
    assert.equal(res['aRestored'], 'unsent reply on A');
    assert.equal(res['bRestored'], 'unsent reply on B');
    assert.equal(res['aAfterReload'], 'unsent reply on A');
    assert.equal((res['submits'] as { value: string; itemKey: string }[]).length, 1);
    assert.equal((res['submits'] as { value: string; itemKey: string }[])[0]?.itemKey, 'thread-a');
    assert.equal(res['aClearedAfterSend'], '');
    assert.equal(res['bUntouched'], 'unsent reply on B');
    assert.equal(res['backAtRoot'], true);

    assert.deepEqual(res['esc0'], { dlg: true, pop: true, val: '/th' });
    assert.deepEqual(res['esc1'], { dlg: true, pop: false, val: '/th' });
    assert.deepEqual(res['esc2'], { dlg: true, pop: false, val: '' });
    assert.deepEqual(res['esc3'], { dlg: false });

    assert.equal(res['modalOpened0ms'], true);
    assert.deepEqual(res['modalSubmits'], ['agent hello']);
    assert.deepEqual(res['drivableOk'], [true, true, true, true]);
    assert.equal(res['clearedVal'], '');
    assert.equal(res['undoneClear'], 'scratch');
    assert.equal(res['drvKind'], 'omnibox');
  });

  it('Edge 2: IME composition safety, Shift+Enter auto-grow clamp & loading lock across <imp-omnibox> and <imp-composer>', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();

      const checkControl = (tag) => {
        const wrap = document.createElement('div');
        wrap.style.cssText = 'display:flex;flex-direction:column;gap:8px;inline-size:420px;';
        const sib = Object.assign(document.createElement('div'), { textContent: 'Above sibling' });
        sib.style.blockSize = '32px';
        const el = document.createElement(tag);
        wrap.append(sib, el);
        stage.appendChild(wrap);
        const ta = el.inputElement;
        let submits = 0;
        let failNext = false;
        el.addEventListener('imp-action', (e) => {
          if (e.detail.id === 'submit') { submits++; if (failNext) e.preventDefault(); }
        });

        ta.value = '日本語'; ta.dispatchEvent(new Event('input', { bubbles: true }));
        // 1. isComposing: true Enter & Escape
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true }));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
        // 2. keyCode: 229 Enter & Escape
        const k229 = (key) => {
          const ev = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
          Object.defineProperty(ev, 'keyCode', { value: 229 });
          ta.dispatchEvent(ev);
        };
        k229('Enter'); k229('Escape');
        // 3. compositionstart .. compositionend session
        ta.dispatchEvent(new CompositionEvent('compositionstart'));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        ta.dispatchEvent(new CompositionEvent('compositionend'));
        const imeSubmits = submits;
        const imePreserved = el.value === '日本語';

        // Shift+Enter newline + auto-grow up to max height, then internal scroll with 0 sibling overlap.
        const h1 = ta.getBoundingClientRect().height;
        const shiftEv = new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true, cancelable: true });
        ta.dispatchEvent(shiftEv);
        const shiftAllowed = (!shiftEv.defaultPrevented || el.value.includes('\\n')) && submits === 0;
        ta.value = Array.from({ length: 16 }, (_, i) => 'Line ' + (i + 1)).join('\\n');
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        const hMax = ta.getBoundingClientRect().height;
        const internalScroll = getComputedStyle(ta).overflowY === 'auto' && ta.scrollHeight > ta.clientHeight;
        const noOverlap = el.getBoundingClientRect().top >= sib.getBoundingClientRect().bottom - 0.5;

        // loading=true double-submit lock (repeat Enter + button click -> 0 submits).
        el.loading = true;
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        (el.querySelector('[data-part="send"]') || el.querySelector('[data-part="submit"]')).click();
        const loadingSubmits = submits;
        const loadingPreserved = el.value.startsWith('Line 1');

        // Failed submit (preventDefault) preserves input; clean submit sends once and clears.
        el.loading = false;
        failNext = true;
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        const failedPreserved = submits === 1 && el.value.startsWith('Line 1');
        failNext = false;
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        const sentClean = submits === 2 && el.value === '';

        const enterHint = ta.getAttribute('enterkeyhint');
        wrap.remove();
        window.__mods.omnibox.clearOmniboxPersistence();
        return { imeSubmits, imePreserved, shiftAllowed, grew: hMax > h1 + 20, hMax, internalScroll, noOverlap, loadingSubmits, loadingPreserved, failedPreserved, sentClean, enterHint };
      };

      // Also verify Mod+Enter submit mode on <imp-composer>.
      const mc = document.createElement('imp-composer');
      mc.submitKey = 'mod-enter';
      stage.appendChild(mc);
      let modSent = 0;
      mc.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') modSent++; });
      mc.value = 'multi-line';
      mc.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const bareNoSend = modSent === 0;
      mc.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      const modDidSend = modSent === 1 && mc.value === '';
      mc.remove();

      return { omnibox: checkControl('imp-omnibox'), composer: checkControl('imp-composer'), bareNoSend, modDidSend };
    })()`);

    for (const key of ['omnibox', 'composer'] as const) {
      const r = res[key] as Record<string, unknown>;
      assert.equal(r['imeSubmits'], 0, `${key}: IME must fire 0 submits`);
      assert.equal(r['imePreserved'], true, `${key}: IME must preserve text`);
      assert.equal(r['shiftAllowed'], true, `${key}: Shift+Enter must allow newline`);
      assert.equal(r['grew'], true, `${key}: must auto-grow`);
      assert.equal(r['internalScroll'], true, `${key}: must clamp and scroll internally`);
      assert.equal(r['noOverlap'], true, `${key}: must not overlap sibling chrome`);
      assert.equal(r['loadingSubmits'], 0, `${key}: loading=true must block duplicate submits`);
      assert.equal(r['loadingPreserved'], true);
      assert.equal(r['failedPreserved'], true, `${key}: failed submit must preserve input`);
      assert.equal(r['sentClean'], true);
      assert.equal(r['enterHint'], 'send');
    }
    assert.equal(res['bareNoSend'], true);
    assert.equal(res['modDidSend'], true);
  });

  it('Edge 2a (task-31): mobile/coarse-pointer bare Enter inserts newline + enterkeyhint="enter", preserves Send/Mod+Enter/IME/popup & dynamic flip', async () => {
    const pressRealEnter = async (): Promise<void> => {
      await cdp!.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'char', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    };
    const setCoarse = async (coarse: boolean): Promise<void> => {
      await cdp!.send('Emulation.setTouchEmulationEnabled', coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: coarse
          ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }, { name: 'hover', value: 'none' }]
          : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }, { name: 'hover', value: 'hover' }],
      });
    };
    try {
      await setCoarse(false);
      await cdp!.eval(`(() => {
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.__mods.omnibox.clearOmniboxPersistence();
        const om = document.createElement('imp-omnibox');
        om.id = 't31-om';
        om.providers = [{ id: 'm', triggers: ['@'], query: () => [{ id: 'mira', label: 'mira', insertText: '@mira' }] }];
        const cp = document.createElement('imp-composer');
        cp.id = 't31-cp';
        cp.mentions = [{ id: 'mira', label: 'mira', trigger: '@' }];
        window.__t31 = { om: [], cp: [] };
        om.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') window.__t31.om.push(e.detail.value); });
        cp.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') window.__t31.cp.push(e.detail.value); });
        stage.append(om, cp);
      })()`);
      const desktopHints = await cdp!.eval<string[]>(`['t31-om', 't31-cp'].map((id) => document.getElementById(id).inputElement.getAttribute('enterkeyhint'))`);
      assert.deepEqual(desktopHints, ['send', 'send']);

      // Dynamic switch to coarse pointer flips enterkeyhint to "enter" without remounting.
      await setCoarse(true);
      const mobileHints = await cdp!.eval<{ coarse: boolean; hints: string[] }>(`(async () => {
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          coarse: matchMedia(window.__mods.omnibox.ENTER_NEWLINE_MEDIA).matches,
          hints: ['t31-om', 't31-cp'].map((id) => document.getElementById(id).inputElement.getAttribute('enterkeyhint')),
        };
      })()`);
      assert.equal(mobileHints.coarse, true, 'expected emulated coarse pointer to match ENTER_NEWLINE_MEDIA');
      assert.deepEqual(mobileHints.hints, ['enter', 'enter']);

      for (const [id, key, btnPart] of [['t31-om', 'om', 'send'], ['t31-cp', 'cp', 'submit']] as const) {
        const h1 = await cdp!.eval<number>(`(() => {
          const el = document.getElementById('${id}'), inp = el.inputElement;
          inp.focus(); inp.value = 'line 1'; inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.setSelectionRange(6, 6);
          return inp.getBoundingClientRect().height;
        })()`);
        await pressRealEnter();
        await cdp!.send('Input.insertText', { text: 'line 2' });
        const afterNl = await cdp!.eval<{ val: string; sent: number; h2: number; hint: string }>(`(() => {
          const el = document.getElementById('${id}'), inp = el.inputElement;
          return { val: el.value, sent: window.__t31.${key}.length, h2: inp.getBoundingClientRect().height, hint: inp.getAttribute('enterkeyhint') };
        })()`);
        assert.equal(afterNl.sent, 0, `${id}: mobile bare Enter must not submit`);
        assert.equal(afterNl.val, 'line 1\nline 2', `${id}: mobile bare Enter must insert newline`);
        assert.ok(afterNl.h2 > h1 || (id === 't31-cp' && afterNl.h2 >= h1), `${id}: input must grow on newline (${h1} -> ${afterNl.h2})`);
        assert.equal(afterNl.hint, 'enter', `${id}: enterkeyhint stays enter`);

        // IME composition (isComposing & keyCode 229) must never submit even with Ctrl/Cmd+Enter.
        // Autocomplete popup Enter still selects @mira; Send button and Cmd/Ctrl+Enter submit & clear.
        const flow = await cdp!.eval<Record<string, unknown>>(`(() => {
          const el = document.getElementById('${id}'), inp = el.inputElement;
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true, bubbles: true, cancelable: true }));
          const k229 = new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true });
          Object.defineProperty(k229, 'keyCode', { value: 229 });
          inp.dispatchEvent(k229);
          const imeSent = window.__t31.${key}.length;

          el.querySelector('[data-part="${btnPart}"]').click();
          const afterBtn = { sent: [...window.__t31.${key}], val: el.value };

          inp.focus(); inp.value = 'hi @mi'; inp.setSelectionRange(6, 6);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          const popHint = inp.getAttribute('enterkeyhint');
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          const afterPick = { val: el.value, sent: window.__t31.${key}.length };

          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
          const afterCtrl = { sent: window.__t31.${key}.length, val: el.value };

          inp.focus(); inp.value = 'via meta'; inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true }));
          const afterMeta = { sent: window.__t31.${key}.length, val: el.value };
          return { imeSent, afterBtn, popHint, afterPick, afterCtrl, afterMeta };
        })()`);
        assert.equal(flow['imeSent'], 0, `${id}: IME must block submit`);
        assert.deepEqual(flow['afterBtn'], { sent: ['line 1\nline 2'], val: '' }, `${id}: Send button must submit & clear`);
        assert.notEqual(flow['popHint'], 'send', `${id}: popup enterkeyhint must not be send on mobile`);
        assert.deepEqual(flow['afterPick'], { val: 'hi @mira ', sent: 1 }, `${id}: popup Enter must pick @mira`);
        assert.deepEqual(flow['afterCtrl'], { sent: 2, val: '' }, `${id}: Ctrl+Enter must submit & clear`);
        assert.deepEqual(flow['afterMeta'], { sent: 3, val: '' }, `${id}: Cmd+Enter must submit & clear`);
      }

      // Dynamic flip back to desktop fine pointer restores enterkeyhint="send" and bare Enter submit.
      await setCoarse(false);
      const back = await cdp!.eval<{ hints: string[]; sent: number[] }>(`(async () => {
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const hints = [];
        for (const id of ['t31-om', 't31-cp']) {
          const el = document.getElementById(id), inp = el.inputElement;
          hints.push(inp.getAttribute('enterkeyhint'));
          inp.focus(); inp.value = 'desktop'; inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        }
        return { hints, sent: [window.__t31.om.length, window.__t31.cp.length] };
      })()`);
      assert.deepEqual(back.hints, ['send', 'send']);
      assert.deepEqual(back.sent, [4, 4]);
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
      await cdp!.eval(`document.getElementById('stage')?.replaceChildren(); delete window.__t31; window.__mods.omnibox.clearOmniboxPersistence();`).catch(() => {});
    }
  });

  it('Edge 2b: <imp-omnibox> placeholder delimits all 5 sigils with lighter ` · `, fits 320-1440px, aligns with caret, and hides on input / IME / block markdown', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const widths = [320, 360, 375, 390, 443, 851, 1440];
      const byWidth = {};
      for (const w of widths) {
        const wrap = document.createElement('div');
        wrap.style.cssText = 'inline-size:' + w + 'px;padding-inline:12px;box-sizing:border-box;';
        const el = document.createElement('imp-omnibox');
        wrap.appendChild(el);
        stage.appendChild(wrap);
        await raf2();
        const bar = el.querySelector('[data-part="bar"]');
        const inp = el.querySelector('[data-part="input"]');
        const ph = el.querySelector('[data-part="placeholder"]');
        const barR = bar.getBoundingClientRect();
        const inpR = inp.getBoundingClientRect();
        const phR = ph ? ph.getBoundingClientRect() : null;
        const ps = ph ? getComputedStyle(ph) : null;
        const beforeContent = getComputedStyle(inp, '::before').content;
        const is = getComputedStyle(inp);
        let textW = -1;
        if (ph) {
          const rg = document.createRange();
          rg.selectNodeContents(ph);
          textW = rg.getBoundingClientRect().width;
        }
        byWidth[w] = {
          barH: barR.height, inpW: inpR.width, inpH: inpR.height, textW,
          phScrollW: ph ? ph.scrollWidth : -1, phClientW: ph ? ph.clientWidth : -1,
          phH: phR ? phR.height : -1,
          topDelta: phR ? Math.abs(phR.top - inpR.top) : 999,
          leftDelta: phR ? Math.abs(phR.left - inpR.left) : 999,
          placeholder: inp.placeholder,
          phText: ph ? ph.textContent : null,
          sepCount: ph ? ph.querySelectorAll('[data-part="placeholder-sep"]').length : 0,
          beforeContent,
          whiteSpace: ps?.whiteSpace, overflow: ps?.overflow, textOverflow: ps?.textOverflow,
          pointerEvents: ps?.pointerEvents, ariaHidden: ph?.getAttribute('aria-hidden'),
          inputWhiteSpace: is.whiteSpace,
          emptyAttr: inp.hasAttribute('data-empty'),
        };
        wrap.remove();
      }

      // Synchronous hide/show on first char, IME composition, paste, block markdown, baseline parity,
      // hit-testing, in-place swaps (Message/Reply/Search/commands/custom), search mode, target pill & RTL.
      const el = document.createElement('imp-omnibox');
      stage.appendChild(el);
      await raf2();
      const bar = el.querySelector('[data-part="bar"]');
      const inp = el.querySelector('[data-part="input"]');
      const ph = el.querySelector('[data-part="placeholder"]');
      if (!ph) return { byWidth, missingOverlay: true };
      const isPhVis = () => getComputedStyle(ph).display !== 'none';
      const inpR0 = inp.getBoundingClientRect();
      const barH0 = bar.getBoundingClientRect().height;
      const hitIsInput = document.elementFromPoint(inpR0.left + 20, inpR0.top + inpR0.height / 2) === inp;
      const phFirst = document.createRange();
      phFirst.selectNodeContents(ph.firstChild);
      const phTextTop = phFirst.getBoundingClientRect().top;
      const phTextLeft = phFirst.getBoundingClientRect().left;
      const emptyBefore = inp.hasAttribute('data-empty') && isPhVis();
      const emptyKidsBefore = inp.childNodes.length;
      const ariaLabel = inp.getAttribute('aria-label');

      // IME compositionstart hides synchronously while value is still empty;
      // input(isComposing:true) keeps it hidden; cancelled compositionend restores it.
      inp.focus();
      const visAfterFocus = isPhVis();
      inp.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }));
      const visOnCompStart = isPhVis();
      const emptyOnCompStart = inp.hasAttribute('data-empty');
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true, data: '' }));
      const visOnCompEmptyInput = isPhVis();
      inp.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '' }));
      const visOnCompCancel = isPhVis();

      // Committed IME text keeps overlay hidden until cleared.
      inp.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }));
      inp.textContent = '漢';
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true, data: '漢' }));
      inp.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '漢' }));
      const visOnCompCommit = isPhVis();
      el.value = '';
      const visAfterCompClear = isPhVis();

      // Synchronous hide on first char + exact baseline/left alignment + 0px bar height shift.
      el.value = 'M';
      const emptyOnChar = inp.hasAttribute('data-empty') || isPhVis();
      const barHOnChar = bar.getBoundingClientRect().height;
      const inpFirst = document.createRange();
      inpFirst.selectNodeContents(inp.firstChild);
      const baselineDelta = Math.abs(inpFirst.getBoundingClientRect().top - phTextTop);
      const startDelta = Math.abs(inpFirst.getBoundingClientRect().left - phTextLeft);
      el.value = '> quote';
      await raf2();
      const emptyOnQuote = inp.hasAttribute('data-empty') || isPhVis();
      el.value = '- item';
      await raf2();
      const emptyOnBullet = inp.hasAttribute('data-empty') || isPhVis();
      el.value = '\`\`\`js\\nconst x = 1;\\n\`\`\`';
      await raf2();
      const emptyOnCode = inp.hasAttribute('data-empty') || isPhVis();
      el.value = '';
      const emptyRestored = inp.hasAttribute('data-empty') && isPhVis();
      const emptyKidsAfter = inp.childNodes.length;

      // Plain-text paste hides synchronously and clearing restores.
      const dt = new DataTransfer();
      dt.setData('text/plain', 'pasted');
      inp.dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: dt }));
      const visOnPaste = isPhVis();
      el.value = '';
      const visAfterPasteClear = isPhVis();

      // Dynamic placeholder swaps (including direct inp.placeholder setter) preserve DOM identity.
      const firstSep = ph.querySelector('[data-part="placeholder-sep"]');
      const firstNode = ph.firstChild;
      inp.placeholder = 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
      const replySameNodes = ph.firstChild === firstNode && ph.querySelector('[data-part="placeholder-sep"]') === firstSep && ph.textContent === 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
      el.placeholder = 'Type / for commands or ? to jump\u2026';
      const cmdPlainOk = ph.textContent === 'Type / for commands or ? to jump\u2026' && ph.querySelectorAll('[data-part="placeholder-sep"]').length === 0 && ph.firstChild === firstNode;
      el.placeholder = 'Ask \u00b7 /';
      const customOk = ph.textContent === 'Ask \u00b7 /' && ph.querySelectorAll('[data-part="placeholder-sep"]').length === 1;
      el.placeholder = '';
      el.mode = 'search';
      el.openAndFocus();
      await raf2();
      const searchOk = ph.textContent === 'Search this page\u2026' && ph.querySelectorAll('[data-part="placeholder-sep"]').length === 0 && isPhVis() && inp.getAttribute('aria-label') === 'Search this page';
      el.closeModal(false);
      el.mode = 'dock';
      await raf2();
      const dockRestoredOk = ph.textContent === 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @' && ph.querySelectorAll('[data-part="placeholder-sep"]').length === 5;

      // Target pill visible: overlay stays locked to input row (never jumps to row 1).
      el.target = { id: 't1', label: 'Thread', clearable: true };
      await raf2();
      const pill = el.querySelector('[data-part="target"]');
      const pillAligned = Math.abs(ph.getBoundingClientRect().top - inp.getBoundingClientRect().top) <= 0.5
        && inp.getBoundingClientRect().top >= pill.getBoundingClientRect().bottom;
      el.target = null;

      // RTL: overlay mirrors to the exact input rect and stays right of Send with 0 overflow.
      document.documentElement.dir = 'rtl';
      await raf2();
      const rInp = inp.getBoundingClientRect();
      const rPh = ph.getBoundingClientRect();
      const rSend = el.querySelector('[data-part="send"]').getBoundingClientRect();
      const rRange = document.createRange();
      rRange.selectNodeContents(ph);
      const rtlOk = Math.abs(rPh.left - rInp.left) <= 0.5 && Math.abs(rPh.right - rInp.right) <= 0.5
        && rPh.left >= rSend.right - 0.5 && Math.abs(rRange.getBoundingClientRect().right - rInp.right) <= 1
        && ph.scrollWidth <= ph.clientWidth;
      document.documentElement.dir = 'ltr';

      // Keep el mounted momentarily for AXTree, contrast, forced-colors, and narrow-mobile viewport checks.
      window.__phEl = el;
      return {
        byWidth, missingOverlay: false, hitIsInput, emptyBefore, emptyKidsBefore, ariaLabel,
        visAfterFocus, visOnCompStart, emptyOnCompStart, visOnCompEmptyInput, visOnCompCancel,
        visOnCompCommit, visAfterCompClear, emptyOnChar, barShift: Math.abs(barHOnChar - barH0),
        baselineDelta, startDelta, emptyOnQuote, emptyOnBullet, emptyOnCode, emptyRestored,
        emptyKidsAfter, visOnPaste, visAfterPasteClear, replySameNodes, cmdPlainOk, customOk,
        searchOk, dockRestoredOk, pillAligned, rtlOk,
      };
    })()`);

    const byWidth = res['byWidth'] as Record<string, Record<string, unknown>>;
    assert.equal(res['missingOverlay'], false, 'omnibox must mount [data-part="placeholder"] sibling overlay');
    for (const w of [320, 360, 375, 390, 443, 851, 1440]) {
      const m = byWidth[String(w)]!;
      const ph = String(m['placeholder']);
      assert.equal(ph, 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @', `${w}px: exact delimited placeholder`);
      assert.equal(m['phText'], ph, `${w}px: overlay textContent must match inp.placeholder`);
      assert.equal(m['sepCount'], 5, `${w}px: expected 5 middle-dot separator spans`);
      assert.equal(m['beforeContent'], 'none', `${w}px: zero double-rendered ::before placeholder`);
      assert.ok((m['barH'] as number) <= 52, `${w}px: resting omnibox height must stay <= 52px, got ${m['barH']}`);
      assert.ok((m['topDelta'] as number) <= 0.5 && (m['leftDelta'] as number) <= 0.5, `${w}px: overlay must align with input rect (top=${m['topDelta']}, left=${m['leftDelta']})`);
      assert.ok(Math.abs((m['phH'] as number) - (m['inpH'] as number)) <= 0.5, `${w}px: overlay height ${m['phH']} must match input height ${m['inpH']}`);
      assert.equal(m['whiteSpace'], 'nowrap', `${w}px: placeholder overlay must stay nowrap`);
      assert.equal(m['overflow'], 'hidden', `${w}px: placeholder overlay must clip overflow`);
      assert.equal(m['textOverflow'], 'ellipsis', `${w}px: placeholder overlay must ellipsis-truncate`);
      assert.equal(m['pointerEvents'], 'none', `${w}px: placeholder overlay must be pointer-events: none`);
      assert.equal(m['ariaHidden'], 'true', `${w}px: placeholder overlay must be aria-hidden="true"`);
      assert.equal(m['inputWhiteSpace'], 'pre-wrap', `${w}px: typed editor content must keep pre-wrap`);
      assert.equal(m['emptyAttr'], true, `${w}px: empty resting input must carry data-empty`);
      for (const sym of ['?', '>', '#', '/', '@']) assert.ok(ph.includes(sym), `${w}px: placeholder missing ${sym}`);
      for (const removed of [':']) assert.equal(ph.includes(removed), false, `${w}px: zero ${removed} in placeholder`);
      assert.ok((m['textW'] as number) > 0 && (m['textW'] as number) <= (m['inpW'] as number) + 0.5, `${w}px must fit full placeholder (textW=${m['textW']} vs inpW=${m['inpW']})`);
      assert.ok((m['phClientW'] as number) > 0 && (m['phScrollW'] as number) <= (m['phClientW'] as number), `${w}px overlay must be visible and unclipped (${m['phScrollW']} vs ${m['phClientW']})`);
    }
    assert.equal(res['hitIsInput'], true, 'clicks/taps over placeholder must hit input directly');
    assert.equal(res['emptyBefore'], true);
    assert.equal(res['emptyKidsBefore'], 0, 'zero residual DOM inside empty contenteditable');
    assert.equal(res['ariaLabel'], 'Message or command');
    assert.equal(res['visAfterFocus'], true, 'placeholder stays visible on empty focus');
    assert.equal(res['visOnCompStart'], false, 'placeholder must hide synchronously on compositionstart');
    assert.equal(res['emptyOnCompStart'], false, 'data-empty must clear synchronously on compositionstart');
    assert.equal(res['visOnCompEmptyInput'], false, 'placeholder must stay hidden during empty IME input');
    assert.equal(res['visOnCompCancel'], true, 'placeholder must reappear after cancelled IME compositionend');
    assert.equal(res['visOnCompCommit'], false, 'placeholder must stay hidden after committed IME compositionend');
    assert.equal(res['visAfterCompClear'], true, 'placeholder must reappear after clearing IME text');
    assert.equal(res['emptyOnChar'], false, 'placeholder must hide synchronously on first character');
    assert.ok((res['barShift'] as number) <= 0.5, `0px CLS on first char, got ${res['barShift']}`);
    assert.ok((res['baselineDelta'] as number) <= 0.5, `caret/text baseline mismatch: ${res['baselineDelta']}px`);
    assert.ok((res['startDelta'] as number) <= 0.5, `inline-start mismatch: ${res['startDelta']}px`);
    assert.equal(res['emptyOnQuote'], false, 'placeholder must hide on blockquote markdown');
    assert.equal(res['emptyOnBullet'], false, 'placeholder must hide on bullet markdown');
    assert.equal(res['emptyOnCode'], false, 'placeholder must hide on fenced code markdown');
    assert.equal(res['emptyRestored'], true, 'placeholder must reappear synchronously when cleared');
    assert.equal(res['emptyKidsAfter'], 0, 'zero residual DOM inside cleared contenteditable');
    assert.equal(res['visOnPaste'], false, 'placeholder must hide synchronously on paste');
    assert.equal(res['visAfterPasteClear'], true, 'placeholder must reappear after clearing pasted text');
    assert.equal(res['replySameNodes'], true, 'direct inp.placeholder swap must reuse overlay nodes in place');
    assert.equal(res['cmdPlainOk'], true, 'COMMANDS_PLACEHOLDER swap must render 0 separator spans in place');
    assert.equal(res['customOk'], true, 'custom placeholder with middle dot must render 1 separator span');
    assert.equal(res['searchOk'], true, 'mode="search" must render plain placeholder with 0 separator spans');
    assert.equal(res['dockRestoredOk'], true, 'returning to dock mode must restore default 5-separator placeholder');
    assert.equal(res['pillAligned'], true, 'overlay must stay aligned with input when target pill is visible');
    assert.equal(res['rtlOk'], true, 'RTL overlay must mirror input rect without overlapping Send or clipping');

    // AXTree exposes clean combobox aria-label and zero unignored placeholder/dot StaticText fragments.
    const ax = await cdp!.send('Accessibility.getFullAXTree');
    const axNodes = ((ax['nodes'] as Array<{ ignored?: boolean; role?: { value?: string }; name?: { value?: string } }>) ?? [])
      .filter((n) => !n.ignored);
    assert.ok(axNodes.some((n) => n.role?.value === 'combobox' && n.name?.value === 'Message or command'), 'AXTree must expose combobox with clean aria-label');
    assert.equal(
      axNodes.some((n) => n.role?.value === 'StaticText' && (n.name?.value?.includes('\u00b7') || n.name?.value === 'Message')),
      false,
      'AXTree must exclude aria-hidden placeholder fragments',
    );

    // Computed alpha & contrast across all themes x light/dark (words/sigils >= 4.5:1, dots noticeably lighter & visible).
    for (const theme of ['default', 'warm-paper', 'terminal', 'terminal-one-dark'] as const) {
      for (const scheme of ['light', 'dark'] as const) {
        await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
        const c = await cdp!.eval<{ textAlpha: number; dotAlpha: number; textRatio: number; dotRatio: number; matchesMuted: boolean }>(`(() => {
          const root = document.documentElement;
          root.dataset.theme = '${theme}';
          root.style.colorScheme = '${scheme}';
          const el = window.__phEl;
          const ph = el.querySelector('[data-part="placeholder"]');
          const sep = ph.querySelector('[data-part="placeholder-sep"]');
          const probe = document.createElement('span');
          probe.style.color = 'var(--imp-fg-muted)';
          el.appendChild(probe);
          const muted = getComputedStyle(probe).color;
          probe.remove();
          const cvs = document.createElement('canvas'); cvs.width = cvs.height = 1;
          const ctx = cvs.getContext('2d', { willReadFrequently: true });
          const parse = (s) => {
            if (!s || s === 'transparent') return [0, 0, 0, 0];
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = s; ctx.fillRect(0, 0, 1, 1);
            const d = ctx.getImageData(0, 0, 1, 1).data;
            return [d[0], d[1], d[2], d[3] / 255];
          };
          const blend = (fg, bg) => [fg[0]*fg[3]+bg[0]*(1-fg[3]), fg[1]*fg[3]+bg[1]*(1-fg[3]), fg[2]*fg[3]+bg[2]*(1-fg[3])];
          const lum = (rgb) => {
            const ch = (v) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
            return 0.2126 * ch(rgb[0]) + 0.7152 * ch(rgb[1]) + 0.0722 * ch(rgb[2]);
          };
          const ratio = (a, b) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);
          const bg = parse(getComputedStyle(el.querySelector('[data-part="bar"]')).backgroundColor);
          const tc = getComputedStyle(ph).color;
          const fg = parse(tc);
          const dg = parse(getComputedStyle(sep).color);
          return { textAlpha: fg[3], dotAlpha: dg[3], textRatio: ratio(blend(fg, bg), bg), dotRatio: ratio(blend(dg, bg), bg), matchesMuted: tc === muted };
        })()`);
        const tag = `${theme}/${scheme}`;
        assert.equal(c.matchesMuted, true, `${tag}: placeholder words/sigils must keep --imp-fg-muted`);
        assert.ok(c.textRatio >= 4.5, `${tag}: placeholder text contrast ${c.textRatio.toFixed(2)} < 4.5`);
        assert.ok(c.dotAlpha > 0.15 && c.dotAlpha < c.textAlpha * 0.6, `${tag}: dot alpha ${c.dotAlpha.toFixed(2)} must be noticeably lower than text ${c.textAlpha.toFixed(2)}`);
        assert.ok(c.dotRatio >= 1.4 && c.dotRatio < c.textRatio * 0.5, `${tag}: dot contrast ${c.dotRatio.toFixed(2)} must be visible yet much lower than text ${c.textRatio.toFixed(2)}`);
      }
    }

    // forced-colors: active uses opaque GrayText on separator spans.
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fcSep = await cdp!.eval<{ sep: string; gray: string; ph: string }>(`(() => {
      const el = window.__phEl;
      const ph = el.querySelector('[data-part="placeholder"]');
      const sep = ph.querySelector('[data-part="placeholder-sep"]');
      const probe = document.createElement('span');
      probe.style.color = 'GrayText';
      el.appendChild(probe);
      const gray = getComputedStyle(probe).color;
      probe.remove();
      return { sep: getComputedStyle(sep).color, gray, ph: getComputedStyle(ph).color };
    })()`);
    assert.equal(fcSep.sep, fcSep.gray, `forced-colors separator must resolve to GrayText (got ${fcSep.sep} vs ${fcSep.gray})`);

    // Narrow coarse mobile with 2 extra 44px action buttons (attach + mic + send) in monospace terminal theme.
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'any-pointer', value: 'coarse' }] });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    for (const w of [320, 360, 375, 443] as const) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', { width: w, height: w === 375 ? 812 : w === 443 ? 862 : 800, deviceScaleFactor: 2, mobile: true });
      const nm = await cdp!.eval<Record<string, number>>(`(async () => {
        document.documentElement.dataset.theme = 'terminal';
        const stage = document.getElementById('stage');
        stage.style.padding = '8px';
        const el = window.__phEl;
        const acts = el.querySelector('[data-part="actions"]');
        while (acts.querySelectorAll('[data-fake-act]').length < 2) {
          const b = document.createElement('button');
          b.type = 'button';
          b.dataset.fakeAct = '1';
          b.style.cssText = 'inline-size:44px;block-size:44px;padding:0;border:0;flex:none;';
          acts.prepend(b);
        }
        const out = {};
        for (const [k, text] of [['msg', 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @'], ['rep', 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @']]) {
          el.placeholder = text;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const bar = el.querySelector('[data-part="bar"]');
          const ph = el.querySelector('[data-part="placeholder"]');
          const inp = el.querySelector('[data-part="input"]');
          out[k + 'BarH'] = bar.getBoundingClientRect().height;
          out[k + 'Sw'] = ph.scrollWidth;
          out[k + 'Cw'] = ph.clientWidth;
          out[k + 'BarOv'] = bar.scrollWidth - bar.clientWidth;
          out[k + 'RightGap'] = acts.getBoundingClientRect().left - ph.getBoundingClientRect().right;
          out[k + 'InpH'] = inp.getBoundingClientRect().height;
        }
        return out;
      })()`);
      for (const k of ['msg', 'rep'] as const) {
        assert.ok(nm[`${k}BarH`]! <= 52, `${w}px ${k}: barH <= 52, got ${nm[`${k}BarH`]}`);
        assert.ok(nm[`${k}BarOv`]! <= 0, `${w}px ${k}: bar overflow ${nm[`${k}BarOv`]}`);
        assert.ok(nm[`${k}RightGap`]! >= 0, `${w}px ${k}: placeholder overlaps actions (${nm[`${k}RightGap`]})`);
        assert.ok(nm[`${k}Cw`]! > 0, `${w}px ${k}: placeholder overlay must be visible (cw=${nm[`${k}Cw`]})`);
        if (w >= 360) {
          assert.ok(nm[`${k}Sw`]! <= nm[`${k}Cw`]!, `${w}px ${k}: monospace placeholder clipped (${nm[`${k}Sw`]} > ${nm[`${k}Cw`]})`);
        }
      }
    }

    // Restore default stage, theme, media, and viewport.
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp!.eval(`(() => {
      document.documentElement.dataset.theme = 'default';
      document.documentElement.style.colorScheme = '';
      document.getElementById('stage').style.padding = '';
      window.__phEl?.remove();
      delete window.__phEl;
    })()`);
  });

  it('Edge 3: <imp-feed> 10k variable-height virtualization (< 80 DOM, p95 <= 16.6ms), 30-delta stream pin, 0px unpin append & <= 1px history prepend', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const raf = () => new Promise((r) => requestAnimationFrame(() => r()));
      const heights = [44, 68, 96, 140, 192, 256, 58, 118];
      const baseTs = Date.UTC(2026, 5, 1, 12, 0, 0);

      const makeItem = (i) => ({
        id: 'm-' + i,
        h: heights[((i % heights.length) + heights.length) % heights.length],
        author: i % 2 === 0 ? 'Mira' : 'Assistant',
        ts: baseTs + i * 1000,
        code: i % 7 === 0,
        text: 'Message #' + i,
      });

      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:680px;block-size:460px;';
      feed.renderItem = (it) => {
        if (it.markdown) {
          const msg = document.createElement('imp-message');
          msg.author = it.author; msg.timestamp = it.ts; msg.status = it.status ?? 'sent';
          msg.body = it.markdown;
          return msg;
        }
        const row = document.createElement('article');
        row.style.cssText = 'box-sizing:border-box;block-size:' + it.h + 'px;padding:8px 12px;border-block-end:1px solid var(--imp-border);';
        row.textContent = it.text;
        return row;
      };
      let items = Array.from({ length: 10_000 }, (_, i) => makeItem(i));
      items[9_998] = { ...items[9_998], markdown: 'Summary with code:\\n\\n\`\`\`ts\\nconst ok = 1;\\n\`\`\`' };
      feed.unreadAfterKey = 'm-9997';
      stage.appendChild(feed);
      feed.items = items;
      await raf();

      const sc = feed.scrollerElement;
      const log = feed.querySelector('[data-part="log"]');
      const logRole = log.getAttribute('role'), logLive = log.getAttribute('aria-live');
      const dividerPresent = Boolean(feed.querySelector('[data-part="unread-divider"]'));
      const mountedBottom = feed.querySelectorAll('[data-part="item"]').length;
      const hasLast = Boolean(feed.querySelector('[data-key="m-9999"]'));
      const initDistBottom = Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop);

      // Middle (#5,000) & top (#0) DOM count < 80.
      feed.scrollToItem('m-5000', { align: 'start' });
      await raf();
      const mountedMid = feed.querySelectorAll('[data-part="item"]').length;
      const hasMid = Boolean(feed.querySelector('[data-key="m-5000"]'));

      feed.scrollToItem('m-0', { align: 'start' });
      await raf();
      const mountedTop = feed.querySelectorAll('[data-part="item"]').length;
      const hasTop = Boolean(feed.querySelector('[data-key="m-0"]'));

      // 30-step variable-height scroll p95 <= 16.6 ms.
      const stepTimes = [];
      const maxScroll = Math.max(1, sc.scrollHeight - sc.clientHeight);
      for (let s = 1; s <= 30; s++) {
        const target = Math.round((maxScroll * s) / 31);
        const t0 = performance.now();
        sc.scrollTop = target;
        sc.dispatchEvent(new Event('scroll'));
        void feed.mountedCount;
        stepTimes.push(performance.now() - t0);
      }
      stepTimes.sort((a, b) => a - b);
      const p95Ms = stepTimes[Math.min(stepTimes.length - 1, Math.floor(stepTimes.length * 0.95))];

      // Streaming 30 token deltas while pinned keeps bottom flush (<= 2px).
      feed.jumpToLatest();
      feed.streaming = true;
      const busyDuringStream = log.getAttribute('aria-busy');
      let streamBody = 'Streaming line 0';
      let maxStreamGap = 0;
      for (let d = 1; d <= 30; d++) {
        streamBody += (d % 3 === 0 ? '\\n\\nParagraph ' + d + ': ' : ' ') + 'token_' + d + '_steady';
        feed.updateItem('m-9999', { ...items[9_999], status: 'streaming', markdown: streamBody });
        const gap = Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop);
        if (gap > maxStreamGap) maxStreamGap = gap;
      }
      feed.streaming = false;
      const busyAfterStream = log.getAttribute('aria-busy');

      // Scroll upward -> immediate unpin; 20 new messages cause 0px scroll jump & increment unread pill.
      feed.scrollToItem('m-5000', { align: 'start' });
      await raf();
      const topBeforeAppend = sc.scrollTop;
      const extra = Array.from({ length: 20 }, (_, k) => makeItem(10_000 + k));
      items = [...feed.items, ...extra];
      feed.items = items;
      await raf();
      const appendJumpPx = Math.abs(sc.scrollTop - topBeforeAppend);
      const unreadAfterAppend = feed.unreadCount.value;
      const jumpBtn = feed.querySelector('.imp-feed-jump');
      const pillVisible = !jumpBtn.hidden && jumpBtn.textContent.includes('20');
      jumpBtn.click();
      await raf();
      const afterJumpDist = Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop);
      const afterJumpUnread = feed.unreadCount.value;
      const afterJumpPinned = feed.pinned.value;

      // Spacer-first onLoadOlder: prepend 50 variable-height older messages at TOP (#0) AND near TAIL (#9,990) with <= 1px drift!
      let oldest = 0;
      feed.onLoadOlder = async () => {
        await Promise.resolve();
        const batch = Array.from({ length: 50 }, (_, k) => makeItem(oldest - 50 + k));
        oldest -= 50;
        feed.items = [...batch, ...feed.items];
      };
      feed.scrollToItem('m-0', { align: 'start' });
      await raf();
      const scTop0 = sc.getBoundingClientRect().top;
      const beforeTopRel = feed.querySelector('[data-key="m-0"]').getBoundingClientRect().top - scTop0;
      await feed.loadOlder();
      await raf();
      const afterTopRel = feed.querySelector('[data-key="m-0"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      const prependTopDriftPx = Math.abs(afterTopRel - beforeTopRel);

      // Near-tail prepend check too!
      feed.scrollToItem('m-10010', { align: 'start' });
      await raf();
      const beforeTailRel = feed.querySelector('[data-key="m-10010"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      await feed.loadOlder();
      await raf();
      const afterTailRel = feed.querySelector('[data-key="m-10010"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      const prependTailDriftPx = Math.abs(afterTailRel - beforeTailRel);

      // j/k keyboard roving + attachDrivable feed.scroll_to / jump_latest.
      feed.scrollToItem('m-100', { align: 'start', focus: true });
      feed.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true }));
      const afterJKey = document.activeElement?.getAttribute('data-key');
      feed.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true }));
      const afterKKey = document.activeElement?.getAttribute('data-key');

      const { defaultDispatcher } = window.__mods.dispatch;
      const dr = await defaultDispatcher.dispatch(
        'feed.scroll_to', { itemKey: 'm-250', align: 'start', focus: true },
        { target: feed, source: 'webmcp', manifest: { capabilities: ['ui.navigate'] } },
      );
      const drvFocused = document.activeElement?.getAttribute('data-key');

      feed.remove();
      return {
        logRole, logLive, dividerPresent, mountedBottom, mountedMid, mountedTop,
        hasLast, hasMid, hasTop, initDistBottom, p95Ms,
        busyDuringStream, busyAfterStream, maxStreamGap,
        appendJumpPx, unreadAfterAppend, pillVisible, afterJumpDist, afterJumpUnread, afterJumpPinned,
        prependTopDriftPx, prependTailDriftPx, totalAfterPrepends: items.length + 100,
        afterJKey, afterKKey, drOk: dr.ok, drvFocused,
      };
    })()`);

    assert.equal(res['logRole'], 'log');
    assert.equal(res['logLive'], 'polite');
    assert.equal(res['dividerPresent'], true);
    assert.ok((res['mountedBottom'] as number) < 80, `bottom mounted ${res['mountedBottom']} >= 80`);
    assert.ok((res['mountedMid'] as number) < 80, `mid mounted ${res['mountedMid']} >= 80`);
    assert.ok((res['mountedTop'] as number) < 80, `top mounted ${res['mountedTop']} >= 80`);
    assert.equal(res['hasLast'], true);
    assert.equal(res['hasMid'], true);
    assert.equal(res['hasTop'], true);
    assert.ok((res['initDistBottom'] as number) <= 2, `initDistBottom=${res['initDistBottom']}`);
    assert.ok((res['p95Ms'] as number) <= 16.6, `30-step scroll p95 ${res['p95Ms']}ms > 16.6ms`);
    assert.equal(res['busyDuringStream'], 'true');
    assert.equal(res['busyAfterStream'], 'false');
    assert.ok((res['maxStreamGap'] as number) <= 2, `maxStreamGap=${res['maxStreamGap']}px > 2px`);
    assert.equal(res['appendJumpPx'], 0, `expected 0px scroll jump while unpinned, got ${res['appendJumpPx']}`);
    assert.equal(res['unreadAfterAppend'], 20);
    assert.equal(res['pillVisible'], true);
    assert.ok((res['afterJumpDist'] as number) <= 2);
    assert.equal(res['afterJumpUnread'], 0);
    assert.equal(res['afterJumpPinned'], true);
    assert.ok((res['prependTopDriftPx'] as number) <= 1, `top prepend drift ${res['prependTopDriftPx']}px > 1px`);
    assert.ok((res['prependTailDriftPx'] as number) <= 1, `tail prepend drift ${res['prependTailDriftPx']}px > 1px`);
    assert.equal(res['afterJKey'], 'm-101');
    assert.equal(res['afterKKey'], 'm-100');
    assert.equal(res['drOk'], true);
    assert.equal(res['drvFocused'], 'm-250');
  });

  it('Edge 4: <imp-message> 0px hover/focus shift, 0-reparent slots, failed/tainted/XSS safety & <imp-composer> attachments/focus-handoff/E_STALE_TARGET', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const humanPane = document.createElement('div');
      humanPane.dataset.paneId = 'human-pane';
      stage.appendChild(humanPane);
      window.__xss = 0;
      window.__mods.omnibox.clearOmniboxPersistence();

      const msg = document.createElement('imp-message');
      msg.author = 'Mira Chen';
      msg.timestamp = Date.UTC(2026, 5, 1, 16, 24, 0);
      msg.replyCount = 4;
      msg.body = 'Hello **world** <script>window.__xss++<\\/script> [bad](javascript:window.__xss++) ![x](x" onerror="window.__xss++)';
      const actBtn = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Copy' });
      actBtn.dataset.slot = 'actions';
      const attEl = Object.assign(document.createElement('span'), { textContent: 'report.pdf' });
      attEl.dataset.slot = 'attachments';
      msg.append(actBtn, attEl);
      const below = Object.assign(document.createElement('div'), { textContent: 'Neighbor message' });
      humanPane.append(msg, below);

      // 0-reparent: slotted children remain direct children of <imp-message> (or verify exact height stability on focus/hover).
      const directSlotted = actBtn.parentElement === msg && attEl.parentElement === msg;
      const hRest = msg.getBoundingClientRect().height;
      const nRest = below.getBoundingClientRect().top;
      actBtn.focus();
      const hFocus = msg.getBoundingClientRect().height;
      const nFocus = below.getBoundingClientRect().top;
      const barVisibleOnFocus = Number(getComputedStyle(actBtn).opacity) > 0.9;
      actBtn.blur();

      const timeEl = msg.querySelector('time');
      const hasIso = timeEl?.getAttribute('datetime') === '2026-06-01T16:24:00.000Z';
      const tabularTime = getComputedStyle(timeEl).fontVariantNumeric.includes('tabular-nums');
      const hasAvatar = Boolean(msg.querySelector('imp-avatar'));
      const noScript = msg.querySelectorAll('script').length === 0;
      const noJsHref = !Array.from(msg.querySelectorAll('a')).some((a) => (a.getAttribute('href') || '').startsWith('javascript:'));

      // Optional author-badge sits between author and time, stays outside interactive author button, and adds 0px height.
      const actions = [];
      msg.addEventListener('imp-action', (e) => actions.push(e.detail.id));
      const authorBadgeEl = msg.querySelector('[data-part="author-badge"]');
      const abInitHidden = Boolean(authorBadgeEl?.hidden && getComputedStyle(authorBadgeEl).display === 'none');
      msg.authorBadge = '  Agent  ';
      const abCs = getComputedStyle(authorBadgeEl);
      const abVisible = !authorBadgeEl.hidden && abCs.display !== 'none';
      const abText = authorBadgeEl.textContent;
      const abAttr = msg.getAttribute('author-badge');
      const abTransform = abCs.textTransform;
      const abRadiusPx = parseFloat(abCs.borderTopLeftRadius);
      const abFontPx = parseFloat(abCs.fontSize);
      const abHeightShift = Math.abs(msg.getBoundingClientRect().height - hRest);
      msg.authorInteractive = true;
      const authorBtn = msg.querySelector('[data-part="author"]');
      const abSameNode = msg.querySelector('[data-part="author-badge"]') === authorBadgeEl;
      const abOrderOk = authorBtn?.nextElementSibling === authorBadgeEl && authorBadgeEl?.nextElementSibling === timeEl;
      const abAuthorClean = authorBtn?.tagName === 'BUTTON' && authorBtn.textContent === 'Mira Chen' && authorBtn.getAttribute('aria-label') === 'View Mira Chen profile';
      authorBadgeEl.click();
      const abClickSilent = actions.length === 0;
      msg.setAttribute('author-badge', '   ');
      const abBlankHidden = Boolean(authorBadgeEl.hidden && authorBadgeEl.textContent === '');
      msg.authorBadge = '';
      const abClearedAttr = !msg.hasAttribute('author-badge');
      msg.authorInteractive = false;

      // Failed + tainted + pending + reply & retry actions.
      msg.querySelector('[data-part="reply"]').click();
      msg.status = 'failed';
      msg.tainted = true;
      msg.pending = true;
      const failedBadge = msg.querySelector('[data-part="failed-badge"]')?.textContent ?? '';
      const failedIcon = Boolean(msg.querySelector('[data-part="failed-badge"] imp-icon svg'));
      const pendingBadge = msg.querySelector('[data-part="pending-badge"]')?.textContent ?? '';
      const taintedBadge = msg.querySelector('[data-part="tainted-badge"]')?.textContent ?? '';
      const taintedIcon = Boolean(msg.querySelector('[data-part="tainted-badge"] imp-icon svg'));
      const retryBtn = msg.querySelector('[data-part="retry"]');
      const retryVisible = Boolean(retryBtn && !retryBtn.hidden);
      retryBtn.click();

      // <imp-composer>: @ and / combobox, paste + drop attachments with maxBytes/accept, focus handoff, E_STALE_TARGET.
      const comp = document.createElement('imp-composer');
      comp.accept = 'image/*,.txt';
      comp.maxBytes = 1024;
      comp.mentions = [
        { id: 'mira', label: 'mira', description: 'Lead', trigger: '@' },
        { id: 'note', label: 'note', description: 'Template', trigger: '/', insertText: '/note' },
      ];
      humanPane.appendChild(comp);
      const rejects = [];
      comp.addEventListener('imp-action', (e) => { if (e.detail.id === 'attachment-reject') rejects.push(e.detail.reason); });

      // @ combobox in composer
      const cta = comp.inputElement;
      cta.focus();
      cta.value = 'cc @mi'; cta.setSelectionRange(6, 6); cta.dispatchEvent(new Event('input', { bubbles: true }));
      const compPopOpen = comp.querySelector('[data-part="popup"]').matches(':popover-open');
      cta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const compMentionVal = comp.value;

      // Clipboard paste: 1 valid png, 1 oversized png (>1024B), 1 disallowed .exe
      const makePaste = (files) => {
        const dt = new DataTransfer();
        for (const f of files) dt.items.add(f);
        const ev = new ClipboardEvent('paste', { bubbles: true, cancelable: true });
        Object.defineProperty(ev, 'clipboardData', { value: dt });
        cta.dispatchEvent(ev);
      };
      makePaste([
        new File([new Uint8Array(200)], 'shot.png', { type: 'image/png' }),
        new File([new Uint8Array(2048)], 'huge.png', { type: 'image/png' }),
        new File([new Uint8Array(50)], 'bad.exe', { type: 'application/x-msdownload' }),
      ]);
      const noticeText = comp.querySelector('[data-part="notice"]').textContent;

      // Drag-and-drop: 1 valid .txt
      const dtDrop = new DataTransfer();
      dtDrop.items.add(new File(['hello world'], 'notes.txt', { type: 'text/plain' }));
      const dropEv = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dtDrop });
      comp.querySelector('[data-part="box"]').dispatchEvent(dropEv);
      const chipCount = comp.attachments.length;

      // Remove first chip -> focus moves to remaining adjacent chip remove button; remove last chip -> focus returns to textarea!
      const rmBtns = comp.querySelectorAll('button[data-part="chip-remove"]');
      rmBtns[0].click();
      const focusOnAdjacentChip = document.activeElement?.getAttribute('data-part') === 'chip-remove';
      comp.querySelector('button[data-part="chip-remove"]').click();
      const focusBackOnTextarea = document.activeElement === cta && comp.attachments.length === 0;

      // Scope composer in its own pane so prior clicks on stage don't trigger human-active deferral.
      const agentPane = document.createElement('div');
      agentPane.dataset.paneId = 'composer-agent-pane';
      const agentComp = document.createElement('imp-composer');
      agentComp.id = 'agent-comp';
      agentPane.appendChild(agentComp);
      stage.appendChild(agentPane);
      const { enumerateDrivables, actOnDrivable } = window.__mods.drivable;
      const caller = { source: 'webmcp', manifest: { capabilities: ['ui.select', 'ui.read'] } };
      const snap1 = enumerateDrivables({ paneId: 'composer-agent-pane' }).find((n) => n.kind === 'composer');
      agentComp.value = 'mutated since snapshot';
      const staleRes = await actOnDrivable(
        { ref: snap1.ref, command: 'composer.set_value', args: { value: 'clobber' }, expectEpoch: snap1.stateEpoch }, caller,
      );
      const snap2 = enumerateDrivables({ paneId: 'composer-agent-pane' }).find((n) => n.kind === 'composer');
      const freshRes = await actOnDrivable(
        { ref: snap2.ref, command: 'composer.set_value', args: { value: 'fresh update' }, expectEpoch: snap2.stateEpoch }, caller,
      );

      return {
        xss: window.__xss, directSlotted,
        focusHeightShift: Math.abs(hFocus - hRest), neighborShift: Math.abs(nFocus - nRest), barVisibleOnFocus,
        hasIso, tabularTime, hasAvatar, noScript, noJsHref,
        abInitHidden, abVisible, abText, abAttr, abTransform, abRadiusPx, abFontPx,
        abHeightShift, abSameNode, abOrderOk, abAuthorClean, abClickSilent, abBlankHidden, abClearedAttr,
        failedBadge, failedIcon, taintedBadge, taintedIcon, retryVisible, actions,
        compPopOpen, compMentionVal, rejects, hasNotice: noticeText.length > 0, chipCount,
        focusOnAdjacentChip, focusBackOnTextarea,
        staleOk: staleRes.ok, staleCode: staleRes.code, freshOk: freshRes.ok, freshCode: freshRes.code, freshVal: agentComp.value,
      };
    })()`);

    // Real pointer hover check via CDP Input.dispatchMouseEvent!
    const hoverShift = await (async () => {
      const before = await cdp!.eval<{ x: number; y: number; h: number; n: number }>(`(() => {
        const m = document.querySelector('imp-message'), r = m.getBoundingClientRect();
        return { x: Math.round(r.left + 40), y: Math.round(r.top + 16), h: r.height, n: m.nextElementSibling.getBoundingClientRect().top };
      })()`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: before.x, y: before.y });
      const after = await cdp!.eval<{ h: number; n: number }>(`(() => {
        const m = document.querySelector('imp-message');
        return { h: m.getBoundingClientRect().height, n: m.nextElementSibling.getBoundingClientRect().top };
      })()`);
      await cdp!.eval(`document.getElementById('stage').replaceChildren()`);
      return { dh: Math.abs(after.h - before.h), dn: Math.abs(after.n - before.n) };
    })();

    assert.equal(res['xss'], 0);
    assert.equal(res['directSlotted'], true);
    assert.ok((res['focusHeightShift'] as number) < 0.5, `focus shift ${res['focusHeightShift']}px`);
    assert.ok((res['neighborShift'] as number) < 0.5, `neighbor shift ${res['neighborShift']}px`);
    assert.ok(hoverShift.dh < 0.5 && hoverShift.dn < 0.5, `hover shift dh=${hoverShift.dh}, dn=${hoverShift.dn}`);
    assert.equal(res['barVisibleOnFocus'], true);
    assert.equal(res['hasIso'], true);
    assert.equal(res['tabularTime'], true);
    assert.equal(res['hasAvatar'], true);
    assert.equal(res['noScript'], true);
    assert.equal(res['noJsHref'], true);
    assert.equal(res['abInitHidden'], true);
    assert.equal(res['abVisible'], true);
    assert.equal(res['abText'], 'Agent');
    assert.equal(res['abAttr'], 'Agent');
    assert.equal(res['abTransform'], 'uppercase');
    assert.ok((res['abRadiusPx'] as number) >= 0 && (res['abRadiusPx'] as number) <= 8, `author-badge radius ${res['abRadiusPx']}px should use --imp-radius-xs`);
    assert.ok((res['abFontPx'] as number) >= 11, `author-badge font-size ${res['abFontPx']}px below 11px floor`);
    assert.ok((res['abHeightShift'] as number) < 0.5, `author-badge height shift ${res['abHeightShift']}px`);
    assert.equal(res['abSameNode'], true);
    assert.equal(res['abOrderOk'], true);
    assert.equal(res['abAuthorClean'], true);
    assert.equal(res['abClickSilent'], true);
    assert.equal(res['abBlankHidden'], true);
    assert.equal(res['abClearedAttr'], true);
    assert.match(String(res['failedBadge']), /Failed/i);
    assert.equal(res['failedIcon'], true);
    assert.match(String(res['taintedBadge']), /Tainted|Untrusted/i);
    assert.equal(res['taintedIcon'], true);
    assert.equal(res['retryVisible'], true);
    assert.deepEqual(res['actions'], ['reply', 'retry']);
    assert.equal(res['compPopOpen'], true);
    assert.equal(res['compMentionVal'], 'cc @mira ');
    assert.deepEqual(res['rejects'], ['size', 'type']);
    assert.equal(res['hasNotice'], true);
    assert.equal(res['chipCount'], 2);
    assert.equal(res['focusOnAdjacentChip'], true);
    assert.equal(res['focusBackOnTextarea'], true);
    assert.equal(res['staleOk'], false);
    assert.equal(res['staleCode'], 'E_STALE_TARGET');
    assert.equal(res['freshOk'], true, `freshRes code=${res['freshCode']}`);
    assert.equal(res['freshVal'], 'fresh update');
  });

  it('Edge 5: 3-theme x light/dark WCAG AA/AAA, AXTree, RTL, forced-colors, reduced-motion, coarse >= 44px, fixtures & 30x zero-leak teardown', async () => {
    // Mount representative live instances of all 4 components (including open popup, unread pill, failed+tainted+reply, composer chip+notice).
    await cdp!.eval(`(() => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();
      const omni = document.createElement('imp-omnibox');
      omni.id = 'a11y-omni';
      omni.target = { id: 't1', label: 'Replying to Mira', clearable: true };
      omni.providers = [{ id: 'p', query: () => [
        { id: 'c1', label: 'Toggle Theme', description: 'Switch light and dark', chords: ['Mod+k t'] },
        { id: 'c2', label: 'Reset State', description: 'Needs confirm', door: 'one-way' },
      ] }];
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:640px;block-size:240px;';
      feed.items = Array.from({ length: 30 }, (_, i) => ({
        id: 'f-' + i, author: 'Mira', timestamp: Date.UTC(2026, 5, 1, 12, i), body: 'Feed message #' + i,
      }));
      feed.unreadAfterKey = 'f-28';
      const msg = document.createElement('imp-message');
      msg.author = 'Assistant'; msg.authorBadge = 'Agent'; msg.timestamp = Date.UTC(2026, 5, 1, 13, 0);
      msg.status = 'failed'; msg.tainted = true; msg.replyCount = 2; msg.body = 'Status check complete.';
      const comp = document.createElement('imp-composer');
      comp.id = 'a11y-comp';
      comp.target = { id: 'r1', label: 'Thread #1', clearable: true };
      comp.maxBytes = 10;
      comp.attachments = [{ id: 'a1', name: 'spec.md', size: 1280, type: 'text/markdown' }];
      comp.value = 'Ready to ship';
      stage.append(feed, msg, omni, comp);
      comp.addFiles([new File(['0123456789abcdef'], 'big.txt', { type: 'text/plain' })]);
      // Trigger unread pill on feed
      feed.scrollToItem('f-5', { align: 'start' });
      feed.items = [...feed.items, { id: 'f-30', author: 'Mira', timestamp: Date.UTC(2026, 5, 1, 12, 30), body: 'Newest' }];
      // Open omnibox popup
      omni.inputElement.value = '/'; omni.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);

    // Verify Accessibility.getFullAXTree exposes combobox, listbox, option, log, article!
    const axRes = await cdp!.send('Accessibility.getFullAXTree');
    const axRoles = new Set(((axRes['nodes'] as { role?: { value?: string } }[]) ?? []).map((n) => n.role?.value));
    for (const role of ['combobox', 'listbox', 'option', 'log', 'article', 'button']) {
      assert.ok(axRoles.has(role), `AXTree missing role="${role}"`);
    }

    // Real 3 themes x 2 schemes x AA & AAA (12 cells) computed contrast check!
    const bgs = new Set<string>();
    for (const theme of ['default', 'warm-paper', 'terminal'] as const) {
      for (const scheme of ['light', 'dark'] as const) {
        await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
        for (const contrast of ['normal', 'more'] as const) {
          const cell = await cdp!.eval<{ bg: string; failures: string[] }>(`(() => {
            const root = document.documentElement;
            root.dataset.theme = '${theme}';
            root.style.colorScheme = '${scheme}';
            if ('${contrast}' === 'more') root.dataset.contrast = 'more'; else delete root.dataset.contrast;
            for (const a of document.getAnimations()) try { a.finish(); } catch { /* infinite */ }

            const cvs = document.createElement('canvas'); cvs.width = cvs.height = 1;
            const ctx = cvs.getContext('2d', { willReadFrequently: true });
            const parse = (c) => {
              if (!c || c === 'transparent') return [0, 0, 0, 0];
              ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
              const d = ctx.getImageData(0, 0, 1, 1).data;
              return [d[0], d[1], d[2], d[3] / 255];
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
              for (let n = el; n && n.nodeType === 1; n = n.parentElement) chain.push(parse(getComputedStyle(n).backgroundColor));
              chain.push(parse(getComputedStyle(document.body).backgroundColor));
              let acc = [0, 0, 0, 1];
              for (let i = chain.length - 1; i >= 0; i--) acc = blend(chain[i], acc);
              return acc;
            };
            const lum = (rgb) => {
              const ch = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
              return 0.2126 * ch(rgb[0]) + 0.7152 * ch(rgb[1]) + 0.0722 * ch(rgb[2]);
            };
            const ratio = (a, b) => { const l1 = lum(a), l2 = lum(b); return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05); };

            const minText = '${contrast}' === 'more' ? 7.0 : 4.5;
            const textSelectors = [
              ['omnibox-input', 'imp-omnibox [data-part="input"]'],
              ['omnibox-target', 'imp-omnibox [data-part="target-label"]'],
              ['omnibox-opt-active', 'imp-omnibox [data-part="option"][data-active] .imp-omnibox-option-label'],
              ['omnibox-opt-desc', 'imp-omnibox [data-part="option"][data-active] .imp-omnibox-option-desc'],
              ['omnibox-opt-idle', 'imp-omnibox [data-part="option"]:not([data-active]) .imp-omnibox-option-label'],
              ['feed-jump', 'imp-feed .imp-feed-jump'],
              ['msg-author', 'imp-message [data-part="author"]'],
              ['msg-author-badge', '#stage > imp-message [data-part="author-badge"]'],
              ['msg-time', 'imp-message [data-part="time"]'],
              ['msg-reply', 'imp-message [data-part="reply"]'],
              ['msg-retry', 'imp-message [data-part="retry"]'],
              ['comp-input', 'imp-composer [data-part="input"]'],
              ['comp-chip-name', 'imp-composer .imp-composer-chip-name'],
              ['comp-chip-size', 'imp-composer .imp-composer-chip-size'],
              ['comp-notice', 'imp-composer [data-part="notice"]'],
            ];
            const failures = [];
            for (const [name, sel] of textSelectors) {
              const el = document.querySelector(sel);
              if (!el) { failures.push(name + ':missing'); continue; }
              const bg = effBg(el), fg = blend(parse(getComputedStyle(el).color), bg);
              const r = ratio(fg, bg);
              if (r + 0.02 < minText) failures.push(name + ':' + r.toFixed(2) + '<' + minText);
            }
            // Non-text UI border & focus-ring contrast >= 3:1
            const bar = document.querySelector('imp-omnibox [data-part="bar"]');
            const barR = ratio(parse(getComputedStyle(bar).borderTopColor), effBg(bar.parentElement));
            if (barR + 0.02 < 3.0) failures.push('omnibox-border:' + barR.toFixed(2));
            const sendBtn = document.querySelector('imp-composer [data-part="submit"]');
            const sendR = ratio(parse(getComputedStyle(sendBtn).color), effBg(sendBtn));
            if (sendR + 0.02 < 4.5) failures.push('composer-send-fg:' + sendR.toFixed(2) + '(ready=' + sendBtn.hasAttribute('data-ready') + ',fg=' + getComputedStyle(sendBtn).color + ',bg=' + getComputedStyle(sendBtn).backgroundColor + ')');
            const probe = document.createElement('span');
            probe.style.cssText = 'color:var(--imp-focus-ring);position:fixed;';
            document.body.appendChild(probe);
            const ringCol = parse(getComputedStyle(probe).color);
            probe.remove();
            const pageBg = effBg(document.body);
            const ringR = ratio(ringCol, pageBg);
            if (ringR + 0.02 < 3.0) failures.push('focus-ring:' + ringR.toFixed(2));

            return { bg: pageBg.slice(0, 3).map((x) => Math.round(x)).join(','), failures };
          })()`);
          if (contrast === 'normal') bgs.add(cell.bg);
          assert.deepEqual(cell.failures, [], `${theme}/${scheme}/${contrast}: ${cell.failures.join(', ')}`);
        }
      }
    }
    assert.equal(bgs.size, 6, `expected 6 distinct real theme x scheme --imp-bg values, got ${bgs.size}: ${[...bgs].join(' | ')}`);

    // RTL flip + reduced-motion (media & data-motion=reduce) + forced-colors: active + coarse >= 44x44px at 390px mobile!
    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const rmMedia = await cdp!.eval<{ noAnim: boolean; noTrans: boolean }>(`(() => {
      document.documentElement.dataset.theme = 'default';
      delete document.documentElement.dataset.contrast;
      const m = document.querySelector('imp-message'); m.status = 'streaming';
      const dot = m.querySelector('[data-part="stream-dot"]');
      const pop = document.querySelector('imp-omnibox [data-part="popup"]');
      return {
        noAnim: !dot || getComputedStyle(dot).animationName === 'none' || getComputedStyle(dot).animationDuration === '0s',
        noTrans: getComputedStyle(pop).transitionDuration === '0s',
      };
    })()`);
    assert.equal(rmMedia.noAnim, true);
    assert.equal(rmMedia.noTrans, true);

    await cdp!.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fcOk = await cdp!.eval<boolean>(`(() => {
      const bar = document.querySelector('imp-omnibox [data-part="bar"]');
      return getComputedStyle(bar).borderTopStyle === 'solid' && parseFloat(getComputedStyle(bar).borderTopWidth) >= 1;
    })()`);
    assert.equal(fcOk, true);

    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const mobileRes = await cdp!.eval<{ small: string[]; rtlOk: boolean; dataReduceOk: boolean }>(`(() => {
      const root = document.documentElement;
      root.dataset.motion = 'reduce';
      const dataReduceOk = getComputedStyle(document.querySelector('imp-composer [data-part="submit"]')).transitionDuration === '0s';
      const msg = document.querySelector('#stage > imp-message'); msg.status = 'failed';
      const targets = [
        ['omni-send', 'imp-omnibox [data-part="send"]'],
        ['omni-clear', 'imp-omnibox [data-part="target-clear"]'],
        ['feed-jump', 'imp-feed .imp-feed-jump'],
        ['msg-reply', '#stage > imp-message [data-part="reply"]'],
        ['msg-retry', '#stage > imp-message [data-part="retry"]'],
        ['comp-attach', 'imp-composer [data-part="attach"]'],
        ['comp-send', 'imp-composer [data-part="submit"]'],
        ['comp-chip-rm', 'imp-composer [data-part="chip-remove"]'],
      ];
      const small = [];
      for (const [name, sel] of targets) {
        const r = document.querySelector(sel).getBoundingClientRect();
        if (r.width + 0.1 < 44 || r.height + 0.1 < 44) small.push(name + ':' + r.width.toFixed(1) + 'x' + r.height.toFixed(1));
      }
      root.dir = 'rtl';
      const bar = document.querySelector('imp-omnibox [data-part="bar"]').getBoundingClientRect();
      const send = document.querySelector('imp-omnibox [data-part="send"]').getBoundingClientRect();
      const rtlOk = send.left - bar.left < bar.right - send.right;
      root.dir = 'ltr';
      delete root.dataset.motion;
      return { small, rtlOk, dataReduceOk };
    })()`);
    assert.deepEqual(mobileRes.small, [], `coarse targets < 44x44px: ${mobileRes.small.join(', ')}`);
    assert.equal(mobileRes.rtlOk, true, 'RTL must mirror omnibox inline start/end');
    assert.equal(mobileRes.dataReduceOk, true);

    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

    // All 4 dev gallery fixtures render cleanly + 30x mount/unmount with 0 leaks!
    const leakRes = await cdp!.eval<{ fixtureCount: number; shadowCount: number; delta: Record<string, number> }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();
      const fixtures = await Promise.all([
        import('/ui/gallery/fixtures/omnibox.fixture.ts'),
        import('/ui/gallery/fixtures/feed.fixture.ts'),
        import('/ui/gallery/fixtures/message.fixture.ts'),
        import('/ui/gallery/fixtures/composer.fixture.ts'),
      ]);
      let fixtureCount = 0, shadowCount = 0;
      for (const mod of fixtures) {
        for (const sc of mod.default.scenarios) {
          const el = sc.render(stage);
          fixtureCount++;
          for (const n of [el, ...el.querySelectorAll('*')]) if (n.shadowRoot) shadowCount++;
          stage.replaceChildren();
        }
      }
      await new Promise((r) => setTimeout(r, 20));
      const base = window.__leakSnapshot();
      for (let i = 0; i < 30; i++) {
        const omni = document.createElement('imp-omnibox');
        omni.providers = [{ id: 'p', query: () => [{ id: 'x', label: 'Run' }] }];
        const feed = document.createElement('imp-feed');
        feed.style.blockSize = '160px';
        feed.items = [{ id: '1', author: 'A', timestamp: 1_700_000_000_000, body: 'Hi' }];
        const msg = document.createElement('imp-message');
        msg.author = 'B'; msg.timestamp = 1_700_000_000_000; msg.status = 'failed'; msg.tainted = true; msg.replyCount = 1; msg.body = '**ok**';
        const comp = document.createElement('imp-composer');
        comp.mentions = [{ id: 'm', label: 'mira', trigger: '@' }];
        stage.append(omni, feed, msg, comp);
        omni.inputElement.value = '/r'; omni.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        comp.inputElement.value = '@m'; comp.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        stage.replaceChildren();
      }
      await new Promise((r) => setTimeout(r, 20));
      window.__mods.omnibox.clearOmniboxPersistence();
      const end = window.__leakSnapshot();
      return {
        fixtureCount, shadowCount,
        delta: {
          listeners: end.listeners - base.listeners,
          roTargets: end.roTargets - base.roTargets,
          rafs: end.rafs - base.rafs,
          timers: end.timers - base.timers,
        },
      };
    })()`);

    assert.ok(leakRes.fixtureCount >= 10);
    assert.equal(leakRes.shadowCount, 0);
    assert.deepEqual(leakRes.delta, { listeners: 0, roTargets: 0, rafs: 0, timers: 0 });
  });

  it('R1 regressions: modal non-inert popup click+AX, run_command safety/args/frecency, reconnect, composer /sum, feed interior keys/resize & pre-upgrade drafts', async () => {
    // 1. P1.1: Modal <imp-omnibox> popup is NOT inert, exposes listbox/option in AXTree, and fires real pointer clicks.
    const modalSetup = await cdp.eval<{
      inert: boolean; popupOpen: boolean; cx: number; cy: number;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const { createDispatcher } = window.__mods.dispatch;
      const { bindOmniboxHost, clearOmniboxPersistence } = window.__mods.omnibox;
      clearOmniboxPersistence();
      const disp = createDispatcher();
      const mac = new AbortController();
      window.__r1ModalHits = 0;
      disp.registerCommand(null, {
        id: 'view.theme_modal', title: 'Toggle Theme', description: 'Flip light and dark',
        door: 'two-way', capabilities: ['ui.select'],
        run: () => { window.__r1ModalHits++; return 'ok'; },
      }, mac.signal);
      window.__r1ModalUnbind = () => { mac.abort(); unbindM(); };
      const unbindM = bindOmniboxHost({ dispatcher: disp });
      const modal = document.createElement('imp-omnibox');
      modal.mode = 'modal';
      stage.appendChild(modal);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', code: 'KeyP', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
      modal.inputElement.value = '/th';
      modal.inputElement.setSelectionRange(3, 3);
      modal.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
      const popup = modal.querySelector('[data-part="popup"]');
      const opt = modal.querySelector('[data-part="option"]');
      const r = opt.getBoundingClientRect();
      return { inert: Boolean(popup.inert), popupOpen: modal.popupOpen, cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
    })()`);
    assert.equal(modalSetup.inert, false);
    assert.equal(modalSetup.popupOpen, true);

    await cdp.send('Accessibility.enable');
    const axModal = await cdp.send<{ nodes: Array<{ ignored?: boolean; role?: { value?: string } }> }>('Accessibility.getFullAXTree');
    const axRoles = new Set(axModal.nodes.filter((n) => !n.ignored).map((n) => n.role?.value));
    assert.ok(axRoles.has('listbox') && axRoles.has('option'), `modal popup missing from AXTree: ${[...axRoles].join(',')}`);

    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: modalSetup.cx, y: modalSetup.cy, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: modalSetup.cx, y: modalSetup.cy, button: 'left', clickCount: 1 });
    const modalAfter = await cdp.eval<{ hits: number; open: boolean }>(`(async () => {
      await new Promise((r) => setTimeout(r, 15));
      const modal = document.querySelector('imp-omnibox');
      const out = { hits: window.__r1ModalHits, open: modal.hasAttribute('open') };
      window.__r1ModalUnbind();
      return out;
    })()`);
    assert.equal(modalAfter.hits, 1);
    assert.equal(modalAfter.open, false);

    // 2. P1.3, P1.4, P1.5, P1.6, P1.7, P2.1–P2.6, P3: comprehensive in-browser behavioral verification.
    const r1 = await cdp.eval<{
      oneWayBlocked: boolean; oneWayRan: number; oneWayActions: number; oneWayFrec: number;
      disabledBlocked: boolean; disabledRan: number;
      forwardedArg: unknown; forwardedOk: boolean; forwardedFrec: number;
      deniedOk: boolean; deniedFrec: number;
      declinedOk: boolean; declinedFrec: number;
      beforeRows: number; afterRows: number; uniqueIds: boolean;
      modalMentionFocus: boolean;
      compAfterPick: string; compPopupAfterPick: boolean; compSubmits: number; compMentionOpen: boolean;
      compShiftKeptIdx: boolean; compModEnterSubmits: number;
      feedSrv2Scroll: boolean; feedSrv2Update: boolean; feedTmp1Scroll: boolean; feedSrv2DomKey: string;
      feedNanScroll: boolean; feedActionKey: string; feedPinEvents: number; feedScrollerPinned: boolean;
      feedGrownMounted: number; feedGrownFirstTop: number;
      msgPendingPaths: number; msgClearedHidden: boolean; msgClearedText: string; msgHugeTsHidden: boolean;
      preOmniRoot: string; preCompRoot: string;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const { createDispatcher, defaultDispatcher } = window.__mods.dispatch;
      const { bindOmniboxHost, clearOmniboxPersistence, getOmniboxFrecency, saveTargetDraft } = window.__mods.omnibox;
      clearOmniboxPersistence();

      // P1.3: omnibox.run_command safety, disabled guard, arg forwarding & post-dispatch frecency.
      let oneWayRan = 0, oneWayActions = 0, disabledRan = 0, forwardedArg = null;
      const regAc = new AbortController();
      const disp = createDispatcher({ confirm: async () => false, confirmOneWay: async () => false });
      disp.registerCommand(null, {
        id: 'test.disabled_cmd', title: 'Disabled Cmd', description: 'Should stay blocked when hit disabled',
        door: 'two-way', capabilities: ['ui.select'], expose: { omnibox: false }, run: () => { disabledRan++; return true; },
      }, regAc.signal);
      disp.registerCommand(null, {
        id: 'test.with_args', title: 'Args Cmd', description: 'Accepts payload',
        door: 'two-way', capabilities: ['ui.select'],
        argsSchema: { type: 'object', properties: { x: { type: 'number' } }, additionalProperties: false },
        run: (a) => { forwardedArg = a?.x ?? null; return true; },
      }, regAc.signal);
      disp.registerCommand(null, {
        id: 'test.secret', title: 'Secret Cmd', description: 'Requires state.admin',
        door: 'two-way', capabilities: ['state.admin'], run: () => true,
      }, regAc.signal);
      disp.registerCommand(null, {
        id: 'test.oneway_cmd', title: 'OneWay Cmd', description: 'Declined by confirm gate',
        door: 'one-way', capabilities: ['ui.select'],
        confirm: () => ({ title: 'Delete?', body: 'Irreversible', confirmLabel: 'Delete' }),
        run: () => true,
      }, regAc.signal);
      const unbindH = bindOmniboxHost({ dispatcher: disp, now: () => 1_700_000_000_000 });
      const unbind = () => { regAc.abort(); unbindH(); };
      const omni = document.createElement('imp-omnibox');
      omni.providers = [
        {
          id: 'r1p', triggers: ['/'],
          query: () => [
            { id: 'prov.nuke', label: 'Nuke Local', door: 'one-way', onSelect: () => { oneWayRan++; } },
            { id: 'prov.dis', label: 'Disabled Hit', commandId: 'test.disabled_cmd', disabled: true },
          ],
        },
        { id: 'r1m', triggers: ['@'], query: () => [{ id: 'u.mira', label: 'mira' }] },
      ];
      omni.addEventListener('imp-action', (e) => { if (e.detail?.id === 'command') oneWayActions++; });
      stage.appendChild(omni);
      const setOmni = (v) => { omni.inputElement.value = v; omni.inputElement.setSelectionRange(v.length, v.length); omni.inputElement.dispatchEvent(new Event('input', { bubbles: true })); };
      const narrow = { principal: 'agent', capabilities: ['ui.select'], tainted: true };
      const cleanNarrow = { principal: 'agent', capabilities: ['ui.select'], tainted: false };

      setOmni('/');
      const r1wTaint = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'prov.nuke' }, { source: 'agent', target: omni, manifest: narrow });
      setOmni('/');
      const r1wClean = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'prov.nuke' }, { source: 'agent', target: omni, manifest: cleanNarrow });
      const r1w = { ok: !r1wTaint.ok && r1wClean.ok, value: r1wClean.value };
      setOmni('/');
      const rDis = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'test.disabled_cmd' }, { source: 'agent', target: omni, manifest: cleanNarrow });
      setOmni('/');
      const rArg = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'test.with_args', args: { x: 42 } }, { source: 'agent', target: omni, manifest: cleanNarrow });
      setOmni('/');
      const rDen = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'test.secret' }, { source: 'agent', target: omni, manifest: cleanNarrow });
      setOmni('/');
      const rDec = await defaultDispatcher.dispatch('omnibox.run_command', { id: 'test.oneway_cmd' }, { source: 'agent', target: omni, manifest: cleanNarrow });
      const oneWayFrec = getOmniboxFrecency('prov.nuke', 1_700_000_000_000);
      const forwardedFrec = getOmniboxFrecency('cmd:test.with_args', 1_700_000_000_000);
      const deniedFrec = getOmniboxFrecency('cmd:test.secret', 1_700_000_000_000);
      const declinedFrec = getOmniboxFrecency('cmd:test.oneway_cmd', 1_700_000_000_000);

      // P1.4: disconnect/reconnect must not orphan duplicate option rows.
      setOmni('/');
      const beforeRows = omni.querySelectorAll('[data-part="option"]').length;
      omni.remove();
      stage.appendChild(omni);
      setOmni('/');
      const opts = [...omni.querySelectorAll('[data-part="option"]')];
      const afterRows = opts.length;
      const uniqueIds = new Set(opts.map((o) => o.id)).size === opts.length;

      // P3: modal '@' insertion restores focus to input.
      omni.mode = 'modal';
      omni.target = { id: 't', label: 'Thread' };
      omni.openAndFocus();
      setOmni('hi @mi');
      omni.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const modalMentionFocus = document.activeElement === omni.inputElement;
      omni.closeModal();
      unbind();
      stage.replaceChildren();

      // P1.5 + P2.5: <imp-composer> leading '/sum' pick closes popup, second Enter submits, '/summarize @mi' opens '@', and modifiers pass through.
      clearOmniboxPersistence();
      const comp = document.createElement('imp-composer');
      comp.mentions = [
        { id: 'sum', label: 'summarize', description: 'Summarize thread', trigger: '/' },
        { id: 'mira', label: 'mira', description: 'Reviewer', trigger: '@' },
        { id: 'max', label: 'max', description: 'Author', trigger: '@' },
      ];
      let compSubmitCount = 0;
      comp.addEventListener('imp-action', (e) => { if (e.detail?.id === 'submit') compSubmitCount++; });
      stage.appendChild(comp);
      const setComp = (v) => { comp.inputElement.value = v; comp.inputElement.setSelectionRange(v.length, v.length); comp.inputElement.dispatchEvent(new Event('input', { bubbles: true })); };
      setComp('/sum');
      comp.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const compAfterPick = comp.value;
      const compPopupAfterPick = !comp.querySelector('[data-part="popup"]').hidden;
      setComp('/summarize @mi');
      const compMentionOpen = !comp.querySelector('[data-part="popup"]').hidden;
      setComp('/summarize ');
      comp.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const compSubmits = compSubmitCount;

      comp.submitKey = 'mod-enter';
      let compModEnterSubmits = 0;
      comp.addEventListener('imp-action', (e) => { if (e.detail?.id === 'submit') compModEnterSubmits++; });
      setComp('hello @m');
      const firstActive = comp.querySelector('[data-part="option"][data-active]')?.id;
      comp.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', shiftKey: true, bubbles: true, cancelable: true }));
      const compShiftKeptIdx = comp.querySelector('[data-part="option"][data-active]')?.id === firstActive;
      comp.inputElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      stage.replaceChildren();

      // P1.6 + P2.3 + P2.4 + P2.6 + P3: <imp-feed> interior key replacement, defaultRender itemKey, NaN guard, pin sync & pinned viewport growth.
      const feed = document.createElement('imp-feed');
      feed.style.blockSize = '240px';
      const a = { id: 'a', author: 'A', timestamp: 1_700_000_000_000, body: 'first' };
      const c = { id: 'c', author: 'C', timestamp: 1_700_000_002_000, body: 'third', status: 'failed', replyCount: 2 };
      feed.items = [a, { id: 'tmp-1', author: 'B', timestamp: 1_700_000_001_000, body: 'pending' }, c];
      stage.appendChild(feed);
      feed.items = [a, { id: 'srv-2', author: 'B', timestamp: 1_700_000_001_000, body: 'committed' }, c];
      const feedSrv2Scroll = feed.scrollToItem('srv-2');
      const feedSrv2Update = feed.updateItem('srv-2', { id: 'srv-2', author: 'B', timestamp: 1_700_000_001_000, body: 'edited' });
      const feedTmp1Scroll = feed.scrollToItem('tmp-1');
      const feedSrv2DomKey = feed.querySelector('[data-part="item"][data-index="1"]')?.dataset.key ?? '';
      const feedNanScroll = feed.scrollToItem(Number.NaN);
      let feedActionKey = '';
      feed.addEventListener('imp-action', (e) => { if (e.detail?.id === 'retry') feedActionKey = e.detail.itemKey ?? ''; });
      feed.querySelector('imp-message[data-key="c"] [data-part="retry"]').click();

      // Grow pinned feed from 120px -> 560px and verify top is filled and jumpToLatest emits single imp-pin-change.
      feed.style.blockSize = '120px';
      feed.items = Array.from({ length: 40 }, (_, i) => ({ id: 'g-' + i, author: 'U', timestamp: 1_700_000_000_000, body: 'Row ' + i }));
      feed.jumpToLatest();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      feed.style.blockSize = '560px';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const feedGrownMounted = feed.mountedCount;
      const scTop = feed.scrollerElement.getBoundingClientRect().top;
      const itemTops = [...feed.querySelectorAll('[data-part="item"]')].map((el) => el.getBoundingClientRect().top - scTop);
      const feedGrownFirstTop = Math.min(...itemTops);
      let feedPinEvents = 0;
      feed.addEventListener('imp-pin-change', () => { feedPinEvents++; });
      feed.scrollToItem(0);
      feed.jumpToLatest();
      const feedScrollerPinned = feed.scrollerElement.pin === 'bottom' && feed.scrollerElement.hasAttribute('data-at-bottom');
      stage.replaceChildren();

      // P1.7 + P2.1 + P2.6: <imp-message> pending icon paths, Date -> '' clear, out-of-range finite timestamp.
      const msg = document.createElement('imp-message');
      msg.author = 'Mira'; msg.pending = true; msg.timestamp = new Date(1_700_000_000_000); msg.body = 'Hi';
      stage.appendChild(msg);
      const msgPendingPaths = msg.querySelector('[data-part="pending-badge"] svg')?.querySelectorAll('path').length ?? 0;
      msg.timestamp = '';
      const timeEl = msg.querySelector('[data-part="time"]');
      const msgClearedHidden = timeEl.hidden;
      const msgClearedText = timeEl.textContent;
      msg.timestamp = 1e16;
      const msgHugeTsHidden = timeEl.hidden;
      stage.replaceChildren();

      // P2.2: pre-upgrade target on both <imp-omnibox> and <imp-composer> preserves persisted root draft.
      clearOmniboxPersistence();
      saveTargetDraft('imp.omnibox.drafts.v2', 'default:', 'saved omni root');
      saveTargetDraft('imp.composer.drafts.v2', 'default:', 'saved comp root');
      const preO = document.createElement('imp-omnibox');
      Object.defineProperty(preO, 'target', { value: { id: 'th-1', label: 'Thread 1' }, configurable: true, enumerable: true, writable: true });
      const preC = document.createElement('imp-composer');
      Object.defineProperty(preC, 'target', { value: { id: 'th-1', label: 'Thread 1' }, configurable: true, enumerable: true, writable: true });
      stage.append(preO, preC);
      preO.target = null;
      preC.target = null;
      const preOmniRoot = preO.value, preCompRoot = preC.value;
      clearOmniboxPersistence();
      stage.replaceChildren();

      return {
        oneWayBlocked: r1w.ok && r1w.value === false, oneWayRan, oneWayActions, oneWayFrec,
        disabledBlocked: rDis.ok && rDis.value === false, disabledRan,
        forwardedArg, forwardedOk: rArg.ok && rArg.value === true, forwardedFrec,
        deniedOk: !(rDen.ok && rDen.value === false), deniedFrec,
        declinedOk: !(rDec.ok && rDec.value === false), declinedFrec,
        beforeRows, afterRows, uniqueIds, modalMentionFocus,
        compAfterPick, compPopupAfterPick, compSubmits, compMentionOpen, compShiftKeptIdx, compModEnterSubmits,
        feedSrv2Scroll, feedSrv2Update, feedTmp1Scroll, feedSrv2DomKey, feedNanScroll, feedActionKey,
        feedPinEvents, feedScrollerPinned, feedGrownMounted, feedGrownFirstTop,
        msgPendingPaths, msgClearedHidden, msgClearedText, msgHugeTsHidden, preOmniRoot, preCompRoot,
      };
    })()`);

    assert.equal(r1.oneWayBlocked, true);
    assert.equal(r1.oneWayRan, 0);
    assert.equal(r1.oneWayActions, 0);
    assert.equal(r1.oneWayFrec, 0);
    assert.equal(r1.disabledBlocked, true);
    assert.equal(r1.disabledRan, 0);
    assert.equal(r1.forwardedOk, true);
    assert.equal(r1.forwardedArg, 42);
    assert.ok(r1.forwardedFrec > 0);
    assert.equal(r1.deniedOk, false);
    assert.equal(r1.deniedFrec, 0);
    assert.equal(r1.declinedOk, false);
    assert.equal(r1.declinedFrec, 0);
    assert.equal(r1.afterRows, r1.beforeRows);
    assert.equal(r1.uniqueIds, true);
    assert.equal(r1.modalMentionFocus, true);
    assert.equal(r1.compAfterPick, '/summarize ');
    assert.equal(r1.compPopupAfterPick, false);
    assert.equal(r1.compMentionOpen, true);
    assert.equal(r1.compSubmits, 1);
    assert.equal(r1.compShiftKeptIdx, true);
    assert.equal(r1.compModEnterSubmits, 1);
    assert.equal(r1.feedSrv2Scroll, true);
    assert.equal(r1.feedSrv2Update, true);
    assert.equal(r1.feedTmp1Scroll, false);
    assert.equal(r1.feedSrv2DomKey, 'srv-2');
    assert.equal(r1.feedNanScroll, false);
    assert.equal(r1.feedActionKey, 'c');
    assert.equal(r1.feedPinEvents, 2);
    assert.equal(r1.feedScrollerPinned, true);
    assert.ok(r1.feedGrownMounted >= 8, `expected >= 8 items after viewport grow, got ${r1.feedGrownMounted}`);
    assert.ok(r1.feedGrownFirstTop <= 4, `expected top filled (<= 4px), got ${r1.feedGrownFirstTop}`);
    assert.ok(r1.msgPendingPaths >= 1);
    assert.equal(r1.msgClearedHidden, true);
    assert.equal(r1.msgClearedText, '');
    assert.equal(r1.msgHugeTsHidden, true);
    assert.equal(r1.preOmniRoot, 'saved omni root');
    assert.equal(r1.preCompRoot, 'saved comp root');
  });

  it('task-6264/task-6290: single-line resting omnibox (<= 52px), zero Aa/palette, fixed two-button [Mic] [Send], live markdown auto-format, Backspace unformat, XSS-safe paste & IME guard', async () => {
    const typeChars = async (txt: string): Promise<void> => {
      for (const ch of txt) {
        await cdp.send('Input.insertText', { text: ch });
      }
    };
    const pressKey = async (key: string, code: string, modifiers = 0): Promise<void> => {
      const windowsVirtualKeyCode = key === 'Backspace' ? 8 : key === 'Enter' ? 13 : key === 'Escape' ? 27 : 0;
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, modifiers, windowsVirtualKeyCode });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, modifiers, windowsVirtualKeyCode });
    };

    const setup = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();
      const omni = document.createElement('imp-omnibox');
      omni.providers = [
        { id: 'cmds', triggers: ['?', '/'], query: () => [{ id: 'cmd:demo', label: 'Demo Command', category: 'Commands' }] },
        { id: 'mentions', triggers: ['@'], query: () => [{ id: 'm:mira', label: 'mira', description: 'Agent' }] },
      ];
      stage.appendChild(omni);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      const bar = omni.querySelector('[data-part="bar"]');
      const inp = omni.inputElement;
      const sendBtn = omni.querySelector('[data-part="send"]');
      const actions = omni.querySelector('[data-part="actions"]');

      const hasFmtToggle = Boolean(omni.querySelector('[data-part="fmt-toggle"]'));
      const hasFmtBar = Boolean(omni.querySelector('[data-part="fmt-bar"]'));
      const placeholderHasGt = inp.placeholder.includes('>');
      const restingBarH = bar.getBoundingClientRect().height;
      const sendVisibleWithoutMic = getComputedStyle(sendBtn).display !== 'none' && sendBtn.disabled === true;

      const mic = document.createElement('button');
      mic.type = 'button';
      mic.setAttribute('data-part', 'mic');
      mic.setAttribute('aria-label', 'Dictate');
      mic.textContent = 'M';
      actions.insertBefore(mic, sendBtn);
      await new Promise((r) => requestAnimationFrame(r));

      const m0 = mic.getBoundingClientRect();
      const s0 = sendBtn.getBoundingClientRect();
      const emptyMicVisible = getComputedStyle(mic).display !== 'none';
      const emptySendVisibleDisabled = getComputedStyle(sendBtn).display !== 'none' && sendBtn.disabled === true;
      const micLeftOfSend = m0.right <= s0.left + 0.5;

      window.__t6264 = { omni, inp, mic, sendBtn, m0Left: m0.left, s0Left: s0.left, submits: [] };
      omni.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') window.__t6264.submits.push(e.detail.value); });
      inp.focus();
      return { hasFmtToggle, hasFmtBar, placeholderHasGt, restingBarH, sendVisibleWithoutMic, emptyMicVisible, emptySendVisibleDisabled, micLeftOfSend };
    })()`);

    assert.equal(setup['hasFmtToggle'], false, 'zero Aa button');
    assert.equal(setup['hasFmtBar'], false, 'zero formatting palette');
    assert.equal(setup['placeholderHasGt'], true, 'placeholder must advertise > Go trigger');
    assert.ok((setup['restingBarH'] as number) <= 52, `resting omnibox bar must be <= 52px, got ${setup['restingBarH']}`);
    assert.equal(setup['sendVisibleWithoutMic'], true, 'fallback to disabled Send when no mic mounted');
    assert.equal(setup['emptyMicVisible'], true, 'empty shows Mic in fixed left slot');
    assert.equal(setup['emptySendVisibleDisabled'], true, 'empty keeps Send visible and disabled in fixed right slot');
    assert.equal(setup['micLeftOfSend'], true, 'Mic stays strictly left of Send');

    await typeChars('**bold** after');
    const afterBold = await cdp.eval<Record<string, unknown>>(`(() => {
      const { omni, inp, mic, sendBtn, m0Left, s0Left } = window.__t6264;
      const strong = inp.querySelector('strong');
      const m1 = mic.getBoundingClientRect();
      const s1 = sendBtn.getBoundingClientRect();
      return {
        strongText: strong?.textContent ?? null,
        val: inp.value,
        micVisible: getComputedStyle(mic).display !== 'none',
        sendVisible: getComputedStyle(sendBtn).display !== 'none' && !sendBtn.disabled,
        micShiftX: Math.abs(m1.left - m0Left),
        sendShiftX: Math.abs(s1.left - s0Left),
        hasText: omni.hasAttribute('data-has-text'),
      };
    })()`);
    assert.equal(afterBold['strongText'], 'bold', '**bold** must render <strong>bold</strong>');
    assert.equal(afterBold['val'], '**bold** after', 'typing after <strong> must exit span cleanly');
    assert.equal(afterBold['micVisible'], true, 'non-empty must keep Mic visible');
    assert.equal(afterBold['sendVisible'], true, 'non-empty must enable Send');
    assert.ok((afterBold['micShiftX'] as number) < 0.5, `Mic X must not shift, got ${afterBold['micShiftX']}px`);
    assert.ok((afterBold['sendShiftX'] as number) < 0.5, `Send X must not shift, got ${afterBold['sendShiftX']}px`);

    await typeChars(' @mi');
    assert.equal(await cdp.eval<boolean>(`window.__t6264.omni.popupOpen`), true, '@mention must trigger after formatted <strong> span');

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    const clearedSwap = await cdp.eval<Record<string, unknown>>(`(() => {
      const { mic, sendBtn, m0Left, s0Left } = window.__t6264;
      const m2 = mic.getBoundingClientRect();
      const s2 = sendBtn.getBoundingClientRect();
      return {
        micVisible: getComputedStyle(mic).display !== 'none',
        sendDisabled: getComputedStyle(sendBtn).display !== 'none' && sendBtn.disabled === true,
        micShiftX: Math.abs(m2.left - m0Left),
        sendShiftX: Math.abs(s2.left - s0Left),
      };
    })()`);
    assert.equal(clearedSwap['micVisible'], true, 'clearing back to empty must keep Mic visible');
    assert.equal(clearedSwap['sendDisabled'], true, 'clearing back to empty must disable Send without hiding it');
    assert.ok((clearedSwap['micShiftX'] as number) < 0.5, `Mic X must stay 0px after clear, got ${clearedSwap['micShiftX']}px`);
    assert.ok((clearedSwap['sendShiftX'] as number) < 0.5, `Send X must stay 0px after clear, got ${clearedSwap['sendShiftX']}px`);

    // Immediate Backspace after **hi** -> literal '**hi*', after `x` -> literal '`x'.
    await typeChars('**hi**');
    assert.equal(await cdp.eval<string | null>(`window.__t6264.inp.querySelector('strong')?.textContent ?? null`), 'hi');
    await pressKey('Backspace', 'Backspace');
    const afterBoldRevert = await cdp.eval<{ val: string; strongCount: number }>(`({ val: window.__t6264.inp.value, strongCount: window.__t6264.inp.querySelectorAll('strong').length })`);
    assert.equal(afterBoldRevert.val, '**hi*');
    assert.equal(afterBoldRevert.strongCount, 0);

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('`x`');
    assert.equal(await cdp.eval<string | null>(`window.__t6264.inp.querySelector('code')?.textContent ?? null`), 'x');
    await pressKey('Backspace', 'Backspace');
    const afterCodeRevert = await cdp.eval<{ val: string; codeCount: number }>(`({ val: window.__t6264.inp.value, codeCount: window.__t6264.inp.querySelectorAll('code').length })`);
    assert.equal(afterCodeRevert.val, '`x');
    assert.equal(afterCodeRevert.codeCount, 0);

    // Already-formatted inline boundary Backspace unwraps span preserving all characters.
    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('**hi** a');
    await pressKey('Backspace', 'Backspace');
    await pressKey('Backspace', 'Backspace');
    await pressKey('Backspace', 'Backspace');
    const afterUnwrap = await cdp.eval<{ val: string; strongCount: number }>(`({ val: window.__t6264.inp.value, strongCount: window.__t6264.inp.querySelectorAll('strong').length })`);
    assert.equal(afterUnwrap.val, 'hi');
    assert.equal(afterUnwrap.strongCount, 0);
    await pressKey('Backspace', 'Backspace');
    assert.equal(await cdp.eval<string>(`window.__t6264.inp.value`), 'h');

    // Remaining inline triggers + snake_case preservation + safe URL enforcement + canonical Markdown submit.
    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('__b__ *i* _w_ snake_case_names ~~s~~ `c` [doc](https://example.com) [bad](javascript:alert(1))');
    const inlineCheck = await cdp.eval<Record<string, unknown>>(`(() => {
      const { inp } = window.__t6264;
      return {
        strongs: [...inp.querySelectorAll('strong')].map((e) => e.textContent),
        ems: [...inp.querySelectorAll('em')].map((e) => e.textContent),
        strikes: [...inp.querySelectorAll('s')].map((e) => e.textContent),
        codes: [...inp.querySelectorAll('code')].map((e) => e.textContent),
        links: [...inp.querySelectorAll('a')].map((e) => ({ t: e.textContent, dh: e.getAttribute('data-href'), href: e.getAttribute('href') })),
        val: inp.value,
      };
    })()`);
    assert.deepEqual(inlineCheck['strongs'], ['b']);
    assert.deepEqual(inlineCheck['ems'], ['i', 'w']);
    assert.deepEqual(inlineCheck['strikes'], ['s']);
    assert.deepEqual(inlineCheck['codes'], ['c']);
    assert.deepEqual(inlineCheck['links'], [{ t: 'doc', dh: 'https://example.com', href: null }]);
    assert.equal(inlineCheck['val'], '**b** *i* *w* snake_case_names ~~s~~ `c` [doc](https://example.com) [bad](javascript:alert(1))');
    await pressKey('Enter', 'Enter');
    const submittedMd = await cdp.eval<string[]>(`window.__t6264.submits`);
    assert.equal(submittedMd[0], '**b** *i* *w* snake_case_names ~~s~~ `c` [doc](https://example.com) [bad](javascript:alert(1))');

    // Block auto-triggers (- , 1. , ## , > blockquote vs >command, ```ts + Enter fenced code) + Backspace block unwrap.
    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('- bullet');
    assert.equal(await cdp.eval<string | null>(`window.__t6264.inp.querySelector('ul > li')?.textContent ?? null`), 'bullet');
    assert.equal(await cdp.eval<string>(`window.__t6264.inp.value`), '- bullet');
    await cdp.eval(`(() => {
      const li = window.__t6264.inp.querySelector('li');
      const r = document.createRange(); r.setStart(li.firstChild, 0); r.collapse(true);
      const s = getSelection(); s.removeAllRanges(); s.addRange(r);
    })()`);
    await pressKey('Backspace', 'Backspace');
    const afterLiUnwrap = await cdp.eval<{ val: string; ulCount: number }>(`({ val: window.__t6264.inp.value, ulCount: window.__t6264.inp.querySelectorAll('ul').length })`);
    assert.equal(afterLiUnwrap.val, 'bullet');
    assert.equal(afterLiUnwrap.ulCount, 0);

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('1. first');
    assert.equal(await cdp.eval<string | null>(`window.__t6264.inp.querySelector('ol > li')?.textContent ?? null`), 'first');

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('## Heading');
    assert.equal(await cdp.eval<string | null>(`window.__t6264.inp.querySelector('h2')?.textContent ?? null`), 'Heading');

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('>de');
    assert.equal(await cdp.eval<boolean>(`window.__t6264.omni.popupOpen`), false, '>de must stay quiet plain text');
    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('?de');
    assert.equal(await cdp.eval<boolean>(`window.__t6264.omni.popupOpen`), true, '?de must open ? search palette');
    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    await typeChars('> quoted');
    const bqCheck = await cdp.eval<{ text: string | null; val: string; pop: boolean }>(`({ text: window.__t6264.inp.querySelector('blockquote')?.textContent ?? null, val: window.__t6264.inp.value, pop: window.__t6264.omni.popupOpen })`);
    assert.equal(bqCheck.text, 'quoted');
    assert.equal(bqCheck.val, '> quoted');
    assert.equal(bqCheck.pop, false);

    // With a registered '>' Go provider: '> ops' stays literal in Go mode, Escape keeps '> quoted text' editable & sendable,
    // and '>' -> Escape -> ' ' still lets users author a blockquote.
    await cdp.eval(`(() => {
      const { omni, inp } = window.__t6264;
      window.__t6264.prevProvs = omni.providers;
      window.__t6264.goHits = [];
      omni.providers = [
        ...omni.providers,
        { id: 'go', triggers: ['>'], query: () => [{ id: 'go:ops', label: '>ops', description: 'Ops channel', category: 'Channels', onSelect: () => { window.__t6264.goHits.push('ops'); } }] },
      ];
      omni.value = '';
      inp.focus();
    })()`);
    await typeChars('> ops');
    const goSpace = await cdp.eval<{ bq: boolean; val: string; pop: boolean; opts: string[] }>(`({
      bq: Boolean(window.__t6264.inp.querySelector('blockquote')),
      val: window.__t6264.inp.value,
      pop: window.__t6264.omni.popupOpen,
      opts: [...window.__t6264.omni.querySelectorAll('.imp-omnibox-option-label')].map((e) => e.textContent || ''),
    })`);
    assert.equal(goSpace.bq, false, '> ops must stay literal while Go picker is active');
    assert.equal(goSpace.val, '> ops');
    assert.equal(goSpace.pop, true);
    assert.deepEqual(goSpace.opts, ['>ops']);
    await pressKey('Escape', 'Escape');
    await typeChars(' quoted');
    const goEsc = await cdp.eval<{ val: string; pop: boolean; sendDisabled: boolean }>(`({
      val: window.__t6264.inp.value,
      pop: window.__t6264.omni.popupOpen,
      sendDisabled: Boolean(window.__t6264.sendBtn.disabled),
    })`);
    assert.equal(goEsc.val, '> ops quoted');
    assert.equal(goEsc.pop, false, 'Escape-dismissed > stays closed while editing quote');
    assert.equal(goEsc.sendDisabled, false, 'Escape-dismissed > quote is sendable');
    await pressKey('Enter', 'Enter');
    const goAfterSend = await cdp.eval<{ last: string; hits: string[] }>(`({
      last: window.__t6264.submits[window.__t6264.submits.length - 1] ?? '',
      hits: window.__t6264.goHits,
    })`);
    assert.equal(goAfterSend.last, '> ops quoted');
    assert.deepEqual(goAfterSend.hits, []);
    await cdp.eval(`(() => { window.__t6264.inp.focus(); })()`);
    await typeChars('>');
    await pressKey('Escape', 'Escape');
    await typeChars(' cited');
    const goEscBq = await cdp.eval<{ text: string | null; pop: boolean }>(`({
      text: window.__t6264.inp.querySelector('blockquote')?.textContent ?? null,
      pop: window.__t6264.omni.popupOpen,
    })`);
    assert.equal(goEscBq.text, 'cited');
    assert.equal(goEscBq.pop, false);
    await cdp.eval(`(() => { window.__t6264.omni.providers = window.__t6264.prevProvs; window.__t6264.omni.value = ''; })()`);

    await cdp.eval(`(() => { window.__t6264.omni.value = ''; window.__t6264.inp.focus(); })()`);
    const submitsBeforeFence = await cdp.eval<number>(`window.__t6264.submits.length`);
    await typeChars('```ts');
    await pressKey('Enter', 'Enter');
    await typeChars('const **x** = 1;');
    await pressKey('Enter', 'Enter', 8);
    await typeChars('return x;');
    const fenceCheck = await cdp.eval<Record<string, unknown>>(`(() => {
      const { inp, submits } = window.__t6264;
      return { submitsLen: submits.length, lang: inp.querySelector('pre')?.getAttribute('data-lang'), strongInsidePre: inp.querySelectorAll('pre strong').length, val: inp.value };
    })()`);
    assert.equal(fenceCheck['submitsLen'], submitsBeforeFence);
    assert.equal(fenceCheck['lang'], 'ts');
    assert.equal(fenceCheck['strongInsidePre'], 0);
    assert.equal(fenceCheck['val'], '```ts\nconst **x** = 1;\nreturn x;\n```');

    const securityAndShortcuts = await cdp.eval<Record<string, unknown>>(`(() => {
      const { omni, inp } = window.__t6264;
      omni.value = '';
      inp.focus();
      const dt = new DataTransfer();
      dt.setData('text/html', '<img src=x onerror="window.__xssHit=1"><b>evil</b>');
      dt.setData('text/plain', 'plain only');
      inp.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
      const pasteVal = inp.value;
      const pasteHasImg = Boolean(inp.querySelector('img, b, script'));

      // XSS-safe drop + beforeinput(insertFromDrop) cancel + recursive sanitizeDomInPlace.
      const dropDt = new DataTransfer();
      dropDt.setData('text/html', '<strong onclick="window.__xssHit=2"><img src=x onerror="window.__xssHit=3">dropped</strong>');
      dropDt.setData('text/plain', ' dropped');
      const dropEv = new DragEvent('drop', { dataTransfer: dropDt, bubbles: true, cancelable: true });
      inp.dispatchEvent(dropEv);
      const dropDefaultPrevented = dropEv.defaultPrevented;
      const dropVal = inp.value;
      const dropHasHtml = Boolean(inp.querySelector('img, strong, [onclick], [onerror]'));
      const biEv = new InputEvent('beforeinput', { inputType: 'insertFromDrop', bubbles: true, cancelable: true });
      inp.dispatchEvent(biEv);
      const beforeInputDropPrevented = biEv.defaultPrevented;

      // Hostile nested DOM mutation inside <strong>, <ul>, and <pre><code> -> input triggers sanitizeDomInPlace.
      const badP = document.createElement('p');
      const badStrong = document.createElement('strong');
      badStrong.setAttribute('onclick', 'window.__xssHit=4');
      badStrong.setAttribute('data-evil', '1');
      const badImg = document.createElement('img');
      badImg.setAttribute('src', 'x');
      badImg.setAttribute('onerror', 'window.__xssHit=5');
      badStrong.append(badImg, document.createTextNode('clean'));
      badP.append(badStrong);
      const badUl = document.createElement('ul');
      const badSpan = document.createElement('span');
      badSpan.setAttribute('onclick', 'window.__xssHit=6');
      badSpan.textContent = 'item';
      badUl.append(badSpan);
      const badPre = document.createElement('pre');
      badPre.setAttribute('onclick', 'window.__xssHit=7');
      const badCode = document.createElement('code');
      const badInner = document.createElement('b');
      badInner.textContent = 'raw';
      badCode.append(badInner);
      badPre.append(badCode);
      inp.replaceChildren(badP, badUl, badPre);
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const sanitizedClean =
        !inp.querySelector('img, span, b, [onclick], [onerror], [data-evil]')
        && inp.querySelector('strong')?.textContent === 'clean'
        && inp.querySelector('ul > li')?.textContent === 'item'
        && inp.querySelector('pre > code')?.textContent === 'raw';

      const xssHit = Boolean(window.__xssHit);
      omni.value = 'plain only';
      inp.focus();

      const isMac = /mac/i.test(navigator.platform || navigator.userAgent);
      const fireMod = (key, shiftKey = false) => inp.dispatchEvent(new KeyboardEvent('keydown', {
        key, shiftKey, metaKey: isMac, ctrlKey: !isMac, bubbles: true, cancelable: true,
      }));
      inp.setSelectionRange(0, 5);
      fireMod('b');
      const modBold = inp.value;
      fireMod('z');
      const modUndo = inp.value;

      inp.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      inp.setSelectionRange(0, 5);
      fireMod('b');
      const imeVal = inp.value;
      inp.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));

      document.getElementById('stage').replaceChildren();
      delete window.__t6264;
      return {
        pasteVal, pasteHasImg, dropDefaultPrevented, dropVal, dropHasHtml,
        beforeInputDropPrevented, sanitizedClean, xssHit, modBold, modUndo, imeVal,
      };
    })()`);
    assert.equal(securityAndShortcuts['pasteVal'], 'plain only');
    assert.equal(securityAndShortcuts['pasteHasImg'], false);
    assert.equal(securityAndShortcuts['dropDefaultPrevented'], true);
    assert.equal(securityAndShortcuts['dropVal'], 'plain only dropped');
    assert.equal(securityAndShortcuts['dropHasHtml'], false);
    assert.equal(securityAndShortcuts['beforeInputDropPrevented'], true);
    assert.equal(securityAndShortcuts['sanitizedClean'], true);
    assert.equal(securityAndShortcuts['xssHit'], false);
    assert.equal(securityAndShortcuts['modBold'], '**plain** only');
    assert.equal(securityAndShortcuts['modUndo'], 'plain only');
    assert.equal(securityAndShortcuts['imeVal'], 'plain only');
  });

  it('task-7772: omnibox sanitizeDomInPlace preserves caret across bare-text wrap, div/span/b normalization, and IME compositionend (no newline per char)', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    const res = await cdp.eval<Record<string, unknown>>(`(async () => {
      await customElements.whenDefined('imp-omnibox');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const omni = document.createElement('imp-omnibox');
      omni.style.inlineSize = '360px';
      omni.setAttribute('placeholder', 'Message #general');
      stage.appendChild(omni);
      const inp = omni.inputElement;
      inp.focus();
      const baseH = inp.getBoundingClientRect().height;
      const sel = window.getSelection();
      const setCaret = (node, off) => {
        const r = document.createRange();
        r.setStart(node, off);
        r.collapse(true);
        sel.removeAllRanges();
        sel.addRange(r);
      };
      const caretInfo = () => {
        if (!sel || !sel.rangeCount) return { node: 'none', parent: 'none', off: -1 };
        const r = sel.getRangeAt(0);
        return {
          node: r.startContainer.nodeName,
          parent: r.startContainer.parentNode?.nodeName ?? 'none',
          off: r.startOffset,
          collapsed: r.collapsed,
        };
      };

      // 1. WebKit-style char-by-char bare-text insertion at the live selection:
      //    when caret sits in a Text node, insertData; when caret sits in root DIV, insert a bare Text child.
      omni.value = '';
      setCaret(inp, 0);
      for (const ch of 'hello world') {
        const r = sel.getRangeAt(0);
        if (r.startContainer.nodeType === 3) {
          const tn = r.startContainer;
          const o = r.startOffset;
          tn.insertData(o, ch);
          setCaret(tn, o + ch.length);
        } else {
          const tn = document.createTextNode(ch);
          r.startContainer.insertBefore(tn, r.startContainer.childNodes[r.startOffset] ?? null);
          setCaret(tn, ch.length);
        }
        inp.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: ch }));
      }
      const typedVal = inp.value;
      const typedHtml = inp.innerHTML;
      const typedPCount = inp.querySelectorAll('p').length;
      const typedCaret = caretInfo();
      const typedRect = inp.getBoundingClientRect();

      // 2. Also verify caret at (root, 1) right after a bare Text node moves inside <p>.
      omni.value = '';
      const bareAfter = document.createTextNode('Hi');
      inp.replaceChildren(bareAfter);
      setCaret(inp, 1);
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: 'i' }));
      const rootAfterCaret = caretInfo();
      const rootAfterHtml = inp.innerHTML;

      // 3. Consecutive bare inline/text nodes group into ONE <p>, and <b> -> <strong> keeps caret.
      omni.value = '';
      const b = document.createElement('b');
      const bt = document.createTextNode('bold');
      b.appendChild(bt);
      inp.replaceChildren(document.createTextNode('a '), b, document.createTextNode(' c'));
      setCaret(bt, 2);
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: 'o' }));
      const groupHtml = inp.innerHTML;
      const groupCaret = caretInfo();

      // 4. <p>line 1</p><div><br></div> -> <p>line 1</p><p><br></p> keeps caret inside the second <p>.
      omni.value = '';
      const firstP = document.createElement('p');
      firstP.textContent = 'line 1';
      const divEmpty = document.createElement('div');
      divEmpty.appendChild(document.createElement('br'));
      inp.replaceChildren(firstP, divEmpty);
      setCaret(divEmpty, 0);
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertParagraph' }));
      const divEmptyHtml = inp.innerHTML;
      const divEmptyCaret = caretInfo();

      // 5. Autocorrect/dictation <span> unwrap preserves exact mid-word caret offset and strips attrs.
      omni.value = '';
      const spP = document.createElement('p');
      const sp = document.createElement('span');
      sp.setAttribute('style', 'color:red');
      const spT = document.createTextNode('hello');
      sp.appendChild(spT);
      spP.appendChild(sp);
      inp.replaceChildren(spP);
      setCaret(spT, 3);
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertReplacementText', data: 'hello' }));
      const spanHtml = inp.innerHTML;
      const spanCaret = caretInfo();

      // 6. IME compositionend wraps bare text into <p> and preserves caret inside <p>.
      omni.value = '';
      inp.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      const imeT = document.createTextNode('日本語');
      inp.replaceChildren(imeT);
      setCaret(imeT, 3);
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true, inputType: 'insertCompositionText', data: '日本語' }));
      const duringImeHtml = inp.innerHTML;
      inp.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '日本語' }));
      const afterImeHtml = inp.innerHTML;
      const afterImeCaret = caretInfo();

      stage.replaceChildren();
      return {
        baseH,
        typedVal,
        typedHtml,
        typedPCount,
        typedCaret,
        typedH: typedRect.height,
        typedW: typedRect.width,
        rootAfterCaret,
        rootAfterHtml,
        groupHtml,
        groupCaret,
        divEmptyHtml,
        divEmptyCaret,
        spanHtml,
        spanCaret,
        duringImeHtml,
        afterImeHtml,
        afterImeCaret,
      };
    })()`);
    assert.equal(res['typedVal'], 'hello world');
    assert.equal(res['typedHtml'], '<p>hello world</p>');
    assert.equal(res['typedPCount'], 1);
    assert.deepEqual(res['typedCaret'], { node: '#text', parent: 'P', off: 11, collapsed: true });
    assert.ok(Number(res['typedW']) >= 200, `expected full-width omnibox input, got ${res['typedW']}`);
    assert.ok(Math.abs(Number(res['typedH']) - Number(res['baseH'])) <= 2, `expected 1 visual line (base=${res['baseH']}, typed=${res['typedH']})`);
    assert.equal(res['rootAfterHtml'], '<p>Hi</p>');
    assert.deepEqual(res['rootAfterCaret'], { node: '#text', parent: 'P', off: 2, collapsed: true });
    assert.equal(res['groupHtml'], '<p>a <strong>bold</strong> c</p>');
    assert.deepEqual(res['groupCaret'], { node: '#text', parent: 'STRONG', off: 2, collapsed: true });
    assert.equal(res['divEmptyHtml'], '<p>line 1</p><p><br></p>');
    assert.deepEqual(res['divEmptyCaret'], { node: 'P', parent: 'DIV', off: 0, collapsed: true });
    assert.equal(res['spanHtml'], '<p>hello</p>');
    assert.deepEqual(res['spanCaret'], { node: '#text', parent: 'P', off: 3, collapsed: true });
    assert.equal(res['duringImeHtml'], '日本語');
    assert.equal(res['afterImeHtml'], '<p>日本語</p>');
    assert.deepEqual(res['afterImeCaret'], { node: '#text', parent: 'P', off: 3, collapsed: true });
  });

  it('task-6336: native OS overscroll across <imp-scroll>, <imp-feed>, overlays & Workbench scrollers (0 preventDefault, 0 synthetic transform, overscrollBehaviorY=contain, opt-in onRefresh)', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    const extraCss = [
      'clients/web/components/sheet.css',
      'clients/web/components/drawer.css',
      'clients/web/components/list.css',
      'clients/web/components/select.css',
      'clients/web/components/popover.css',
      'clients/web/components/menu.css',
      'clients/web/components/tabs.css',
      'clients/web/components/nav_stack.css',
      'packages/workbench/ui/settings.css',
      'packages/workbench/ui/feedback.css',
      'packages/workbench/ui/shell.css',
      'packages/models/ui/quota.css',
      'packages/swarm/ui/feed.css',
    ].map((rel) => readFileSync(join(ROOT_DIR, rel), 'utf8')).join('\n');

    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const sleep = (ms) => new Promise((res) => setTimeout(res, ms));
      const mkTouch = (el, id, x, y) => new Touch({ identifier: id, target: el, clientX: x, clientY: y });
      const fireTouch = (el, type, ts) => {
        const ev = new TouchEvent(type, { bubbles: true, cancelable: true, touches: ts, targetTouches: ts, changedTouches: ts });
        el.dispatchEvent(ev);
        return ev.defaultPrevented;
      };
      const fireWheel = (el, deltaY, deltaMode = 0) => {
        const ev = new WheelEvent('wheel', { deltaY, deltaMode, bubbles: true, cancelable: true });
        el.dispatchEvent(ev);
        return ev.defaultPrevented;
      };

      const styleEl = document.createElement('style');
      styleEl.textContent = ${JSON.stringify(extraCss)};
      document.head.appendChild(styleEl);

      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'display:flex;width:440px;height:400px;';
      feed.items = Array.from({ length: 24 }, (_, i) => ({ id: 'm-' + i, author: 'a', body: 'Message line ' + i + ' with enough content for scrolling' }));
      stage.appendChild(feed);
      await sleep(120);

      const sc = feed.querySelector('imp-scroll');
      const log = feed.querySelector('.imp-feed-log');
      if (!sc || !log) throw new Error('missing feed DOM');
      const hasSyntheticWrappers = Boolean(feed.querySelector('.imp-feed-clip, .imp-feed-bounce, [data-overscroll-clip], [data-overscroll-target]'));
      const maxS = sc.scrollHeight - sc.clientHeight;

      // 1. Bottom & top boundary touch pull + wheel with onRefresh == null: 0 preventDefault, 0 synthetic transform/will-change.
      sc.scrollTop = maxS;
      await sleep(20);
      fireTouch(sc, 'touchstart', [mkTouch(sc, 1, 200, 300)]);
      const botMove1Prevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 1, 200, 220)]);
      const botMove2Prevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 1, 200, 80)]);
      const botTransforms = {
        scInlineTf: sc.style.transform, scInlineWc: sc.style.willChange, scCompTf: getComputedStyle(sc).transform,
        logInlineTf: log.style.transform, logInlineWc: log.style.willChange, logCompTf: getComputedStyle(log).transform,
        overscrollAttr: sc.getAttribute('data-overscroll'),
      };
      fireTouch(sc, 'touchend', []);
      const wheelBotPrevented = fireWheel(sc, 60, 0);

      sc.scrollTop = 0;
      await sleep(20);
      fireTouch(sc, 'touchstart', [mkTouch(sc, 2, 200, 80)]);
      const topMovePrevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 2, 200, 260)]);
      const topTransforms = {
        scInlineTf: sc.style.transform, scInlineWc: sc.style.willChange, scCompTf: getComputedStyle(sc).transform,
        logInlineTf: log.style.transform, logInlineWc: log.style.willChange, logCompTf: getComputedStyle(log).transform,
        overscrollAttr: sc.getAttribute('data-overscroll'),
      };
      fireTouch(sc, 'touchend', []);
      const wheelTopPxPrevented = fireWheel(sc, -60, 0);
      const wheelTopLinePrevented = fireWheel(sc, -3, 1);

      // 2. Short feed (1 item, at both top & bottom) also never prevents default or injects transforms.
      const shortFeed = document.createElement('imp-feed');
      shortFeed.style.cssText = 'display:flex;width:440px;height:400px;';
      shortFeed.items = [{ id: 's-1', author: 'a', body: 'One short message' }];
      stage.appendChild(shortFeed);
      await sleep(60);
      const ssc = shortFeed.querySelector('imp-scroll');
      fireTouch(ssc, 'touchstart', [mkTouch(ssc, 3, 200, 240)]);
      const shortBotPrevented = fireTouch(ssc, 'touchmove', [mkTouch(ssc, 3, 200, 80)]);
      fireTouch(ssc, 'touchend', []);
      fireTouch(ssc, 'touchstart', [mkTouch(ssc, 4, 200, 80)]);
      const shortTopPrevented = fireTouch(ssc, 'touchmove', [mkTouch(ssc, 4, 200, 260)]);
      fireTouch(ssc, 'touchend', []);
      const shortTf = ssc.style.transform;
      shortFeed.remove();

      // 3. Opt-in onRefresh wired: top downward pull triggers refresh() with 0 preventDefault, bottom pull has 0 preventDefault & no refresh, clearing onRefresh = null tears down cleanly.
      let refreshCount = 0;
      feed.onRefresh = async () => { refreshCount++; };
      sc.scrollTop = maxS;
      fireTouch(sc, 'touchstart', [mkTouch(sc, 5, 200, 300)]);
      const ptrBotPrevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 5, 200, 80)]);
      fireTouch(sc, 'touchend', []);
      await sleep(10);
      const refreshAfterBot = refreshCount;

      sc.scrollTop = 0;
      fireTouch(sc, 'touchstart', [mkTouch(sc, 6, 200, 60)]);
      const ptrTopPrevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 6, 200, 240)]);
      fireTouch(sc, 'touchend', []);
      await sleep(10);
      const refreshAfterTop = refreshCount;
      const ptrInlineTf = sc.style.transform;

      feed.onRefresh = null;
      fireTouch(sc, 'touchstart', [mkTouch(sc, 7, 200, 60)]);
      const ptrAfterClearPrevented = fireTouch(sc, 'touchmove', [mkTouch(sc, 7, 200, 240)]);
      fireTouch(sc, 'touchend', []);
      await sleep(10);
      const refreshAfterClear = refreshCount;

      // 4. Verify computedStyle.overscrollBehaviorY === 'contain' (never 'none') across all scroll surfaces.
      const surfaces = {};
      surfaces['imp-scroll'] = getComputedStyle(sc).overscrollBehaviorY;
      surfaces['imp-feed-scroller'] = getComputedStyle(feed.scrollerElement).overscrollBehaviorY;

      const probeHost = document.createElement('div');
      stage.appendChild(probeHost);
      const checkSurface = (name, build) => {
        const target = build(probeHost);
        surfaces[name] = getComputedStyle(target).overscrollBehaviorY;
      };
      checkSurface('imp-dialog', (h) => { const d = document.createElement('imp-dialog'); const s = document.createElement('dialog'); s.className = 'imp-dialog-surface'; d.appendChild(s); h.appendChild(d); return s; });
      checkSurface('imp-sheet', (h) => { const el = document.createElement('imp-sheet'); h.appendChild(el); return el; });
      checkSurface('imp-drawer', (h) => { const el = document.createElement('imp-drawer'); h.appendChild(el); return el; });
      checkSurface('imp-list', (h) => { const el = document.createElement('imp-list'); h.appendChild(el); return el; });
      checkSurface('imp-select', (h) => { const el = document.createElement('imp-select'); const p = document.createElement('div'); p.className = 'imp-select-popup'; el.appendChild(p); h.appendChild(el); return p; });
      checkSurface('imp-popover', (h) => { const el = document.createElement('imp-popover'); h.appendChild(el); return el; });
      checkSurface('imp-menu', (h) => { const el = document.createElement('imp-menu'); h.appendChild(el); return el; });
      checkSurface('imp-tabs-vertical', (h) => { const el = document.createElement('imp-tabs'); el.dataset.orientation = 'vertical'; const tl = document.createElement('div'); tl.setAttribute('role', 'tablist'); el.appendChild(tl); h.appendChild(el); return tl; });
      checkSurface('imp-nav-stack-view', (h) => { const el = document.createElement('imp-nav-stack'); const v = document.createElement('div'); v.dataset.part = 'view'; el.appendChild(v); h.appendChild(el); return v; });
      checkSurface('wb-settings', (h) => { const el = document.createElement('div'); el.className = 'imp-wb-settings'; h.appendChild(el); return el; });
      checkSurface('wb-feedback-form', (h) => { const el = document.createElement('div'); el.className = 'imp-wb-fb-form'; h.appendChild(el); return el; });
      checkSurface('models-quota', (h) => { const el = document.createElement('imp-models-quota-view'); h.appendChild(el); return el; });
      checkSurface('swarm-aux-dialog', (h) => { const el = document.createElement('div'); el.className = 'swarm-aux-dialog-body'; h.appendChild(el); return el; });

      styleEl.remove();
      stage.replaceChildren();
      return {
        hasSyntheticWrappers,
        botMove1Prevented, botMove2Prevented, topMovePrevented,
        wheelBotPrevented, wheelTopPxPrevented, wheelTopLinePrevented,
        botTransforms, topTransforms,
        shortBotPrevented, shortTopPrevented, shortTf,
        ptrBotPrevented, refreshAfterBot, ptrTopPrevented, refreshAfterTop, ptrInlineTf,
        ptrAfterClearPrevented, refreshAfterClear,
        surfaces,
      };
    })()`);

    assert.equal(r['hasSyntheticWrappers'], false, 'no .imp-feed-clip / .imp-feed-bounce / [data-overscroll-*] wrappers');
    assert.equal(r['botMove1Prevented'], false, 'bottom touchmove step 1 must not call preventDefault()');
    assert.equal(r['botMove2Prevented'], false, 'bottom touchmove step 2 must not call preventDefault()');
    assert.equal(r['topMovePrevented'], false, 'top touchmove must not call preventDefault()');
    assert.equal(r['wheelBotPrevented'], false, 'bottom wheel must not call preventDefault()');
    assert.equal(r['wheelTopPxPrevented'], false, 'top px wheel must not call preventDefault()');
    assert.equal(r['wheelTopLinePrevented'], false, 'top line wheel must not call preventDefault()');
    assert.deepEqual(r['botTransforms'], {
      scInlineTf: '', scInlineWc: '', scCompTf: 'none',
      logInlineTf: '', logInlineWc: '', logCompTf: 'none',
      overscrollAttr: null,
    });
    assert.deepEqual(r['topTransforms'], {
      scInlineTf: '', scInlineWc: '', scCompTf: 'none',
      logInlineTf: '', logInlineWc: '', logCompTf: 'none',
      overscrollAttr: null,
    });
    assert.equal(r['shortBotPrevented'], false);
    assert.equal(r['shortTopPrevented'], false);
    assert.equal(r['shortTf'], '');
    assert.equal(r['ptrBotPrevented'], false, 'bottom pull with onRefresh wired must not call preventDefault()');
    assert.equal(r['refreshAfterBot'], 0, 'bottom pull must not fire onRefresh');
    assert.equal(r['ptrTopPrevented'], false, 'top pull with onRefresh wired stays passive (0 preventDefault)');
    assert.equal(r['refreshAfterTop'], 1, 'top downward pull triggers opt-in onRefresh');
    assert.equal(r['ptrInlineTf'], '');
    assert.equal(r['ptrAfterClearPrevented'], false);
    assert.equal(r['refreshAfterClear'], 1, 'clearing onRefresh = null tears down listener cleanly');

    const surfaces = r['surfaces'] as Record<string, string>;
    for (const [name, val] of Object.entries(surfaces)) {
      assert.equal(val, 'contain', `${name} overscrollBehaviorY must be 'contain' (got '${val}')`);
    }
  });

  it('task-28: <imp-feed> & <imp-scroll> keep new-message indicator hidden at bottom (short, sub-pixel DPR, wheel, growth, resize, replace) and show/clear when scrolled up', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const frames = (n = 2) => new Promise((res) => { const s = (k) => k <= 0 ? res() : requestAnimationFrame(() => s(k - 1)); s(n); });
      const mk = (id, h = 64) => ({ id, h, text: 'Msg ' + id });
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:420px;block-size:260px;';
      feed.renderItem = (it) => {
        const el = document.createElement('div');
        el.dataset.row = it.id;
        el.style.cssText = 'box-sizing:border-box;block-size:' + it.h + 'px;';
        el.textContent = it.text;
        return el;
      };
      stage.appendChild(feed);
      const sc = feed.scrollerElement;
      const jump = feed.querySelector('.imp-feed-jump');
      const innerAnchor = sc.querySelector(':scope > [data-part="jump-anchor"]');
      const snap = () => ({
        pinned: feed.pinned.value,
        unread: feed.unreadCount.value,
        hidden: jump.hidden,
        display: getComputedStyle(jump).display,
        dist: Math.max(0, sc.scrollHeight - sc.clientHeight - sc.scrollTop),
      });

      // 1. Short / non-overflowing feed stays pinned with 0 unread across append + loadOlder no-op.
      feed.items = [mk('s1', 40), mk('s2', 40)];
      await frames();
      feed.onLoadOlder = async () => {};
      await feed.loadOlder();
      feed.items = [...feed.items, mk('s3', 40)];
      await frames();
      const shortFeed = snap();

      // 2. Overflowing feed with fractional heights: stray upward wheel + near-bottom (<= 24px) & sub-pixel offset auto-follow.
      feed.items = Array.from({ length: 20 }, (_, i) => mk('m' + i, 63.4));
      await frames();
      sc.dispatchEvent(new WheelEvent('wheel', { deltaY: -4, bubbles: true, cancelable: true }));
      sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 0.6);
      sc.dispatchEvent(new Event('scroll'));
      feed.items = [...feed.items, mk('m20', 63.4)];
      await frames();
      const afterWheelAndSubpx = snap();

      sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 16);
      sc.dispatchEvent(new Event('scroll'));
      sc.dispatchEvent(new Event('scrollend'));
      feed.items = [...feed.items, mk('m21', 80)];
      await frames();
      const afterNearBottom = snap();

      // 3. Dynamic row height growth, composer/viewport shrink & --imp-reserve-bottom growth, and display:none cycle stay pinned.
      const lastRow = feed.querySelector('[data-row="m21"]');
      lastRow.style.blockSize = '190px';
      feed.style.blockSize = '180px';
      feed.style.setProperty('--imp-reserve-bottom', '36px');
      await frames(3);
      feed.items = [...feed.items, mk('m22', 64)];
      await frames();
      const afterGrowth = snap();

      feed.style.display = 'none';
      await frames(2);
      feed.items = [...feed.items, mk('m23', 64)];
      feed.style.display = '';
      await frames(3);
      const afterUnhide = snap();

      // 4. Genuinely scrolled up: 0px jump, count increments, pill visible, inner <imp-scroll> jump-anchor stays hidden.
      sc.scrollTop = 100;
      sc.dispatchEvent(new Event('scroll'));
      await frames();
      const lockedTop = sc.scrollTop;
      feed.items = [...feed.items, mk('m24', 64), mk('m25', 64)];
      await frames();
      const scrolledUp = {
        ...snap(),
        drift: Math.abs(sc.scrollTop - lockedTop),
        label: jump.textContent.trim(),
        innerAnchorDisplay: innerAnchor ? getComputedStyle(innerAnchor).display : 'none',
      };

      // 5. Clicking pill clears & hides synchronously (no lingering exit state).
      jump.click();
      const afterClickSync = snap();

      // 6. Scroll up -> append -> manual scroll to bottom + immediate append BEFORE scroll event fires -> 0 unread.
      sc.scrollTop = 80;
      sc.dispatchEvent(new Event('scroll'));
      feed.items = [...feed.items, mk('m26', 64)];
      sc.scrollTop = sc.scrollHeight - sc.clientHeight;
      feed.items = [...feed.items, mk('m27', 64)];
      const afterSyncBottomAppend = snap();

      // 7. Scroll up -> append -> disjoint stream replacement (e.g. channel/thread switch) resets unread & pins.
      sc.scrollTop = 80;
      sc.dispatchEvent(new Event('scroll'));
      feed.items = [...feed.items, mk('m28', 64)];
      feed.items = Array.from({ length: 12 }, (_, i) => mk('b' + i, 50));
      await frames();
      const afterReplace = snap();

      // 8. Scroll up -> append -> viewport grows to fit all items -> clears & hides pill without a scroll event.
      sc.scrollTop = 0;
      sc.dispatchEvent(new Event('scroll'));
      feed.items = [...feed.items, mk('b12', 50)];
      const beforeGrowUnread = feed.unreadCount.value;
      feed.style.blockSize = '900px';
      await frames(3);
      const afterViewportGrow = { beforeGrowUnread, ...snap() };

      // 9. Standalone <imp-scroll pin="bottom">: sync scroll-to-bottom before append & shrink-to-fit clear unread.
      const plain = document.createElement('imp-scroll');
      plain.pin = 'bottom';
      plain.style.cssText = 'inline-size:300px;block-size:120px;';
      const addP = (txt) => { const d = document.createElement('div'); d.style.blockSize = '40px'; d.textContent = txt; plain.appendChild(d); };
      stage.appendChild(plain);
      for (let i = 0; i < 10; i++) addP('p' + i);
      await frames();
      plain.scrollTop = 0;
      plain.dispatchEvent(new Event('scroll'));
      addP('p10');
      await frames();
      const pJump = plain.querySelector('[data-part="jump"]');
      const plainUp = { unread: plain.unreadCount.value, hidden: pJump.hidden };
      plain.scrollTop = plain.scrollHeight - plain.clientHeight;
      addP('p11');
      await frames();
      const plainAfterSyncBot = { unread: plain.unreadCount.value, hidden: pJump.hidden, atBottom: plain.atBottom.value };

      stage.replaceChildren();
      return {
        shortFeed, afterWheelAndSubpx, afterNearBottom, afterGrowth, afterUnhide,
        scrolledUp, afterClickSync, afterSyncBottomAppend, afterReplace, afterViewportGrow,
        plainUp, plainAfterSyncBot,
      };
    })()`);

    for (const key of ['shortFeed', 'afterWheelAndSubpx', 'afterNearBottom', 'afterGrowth', 'afterUnhide', 'afterClickSync', 'afterSyncBottomAppend', 'afterReplace', 'afterViewportGrow']) {
      const s = r[key] as { pinned: boolean; unread: number; hidden: boolean; display: string; dist: number };
      assert.equal(s.pinned, true, `${key}: expected pinned`);
      assert.equal(s.unread, 0, `${key}: expected unread=0`);
      assert.equal(s.hidden, true, `${key}: expected jump.hidden=true`);
      assert.equal(s.display, 'none', `${key}: expected display:none`);
      assert.ok(s.dist <= 2, `${key}: expected dist<=2, got ${s.dist}`);
    }
    const up = r['scrolledUp'] as { pinned: boolean; unread: number; hidden: boolean; drift: number; label: string; innerAnchorDisplay: string };
    assert.equal(up.pinned, false);
    assert.equal(up.unread, 2);
    assert.equal(up.hidden, false);
    assert.ok(up.drift <= 1, `expected <=1px drift while scrolled up, got ${up.drift}`);
    assert.match(up.label, /2 new/);
    assert.equal(up.innerAnchorDisplay, 'none', 'inner <imp-scroll> jump pill must stay suppressed inside <imp-feed>');
    assert.equal((r['afterViewportGrow'] as { beforeGrowUnread: number }).beforeGrowUnread, 1);
    assert.deepEqual(r['plainUp'], { unread: 1, hidden: false });
    assert.deepEqual(r['plainAfterSyncBot'], { unread: 0, hidden: true, atBottom: true });
  });

  it('task-39: <imp-omnibox> & <imp-composer> keep <number>. markers unclipped, preserve start indices, and recover literal prefix on Backspace', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    const typeChars = async (txt: string): Promise<void> => {
      for (const ch of txt) await cdp.send('Input.insertText', { text: ch });
    };
    const pressKey = async (key: string, code: string, modifiers = 0): Promise<void> => {
      const windowsVirtualKeyCode = key === 'Backspace' ? 8 : key === 'Enter' ? 13 : 0;
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, modifiers, windowsVirtualKeyCode });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, modifiers, windowsVirtualKeyCode });
    };
    const reset = () => cdp.eval(`(() => { const { omni, inp } = window.__t39; omni.value = ''; inp.focus(); })()`);
    const read = () => cdp.eval<{ val: string; sel: number; olStart: string | null; blocks: string[]; listPos: string | null; pad: string | null }>(`(() => {
      const { inp } = window.__t39;
      const list = inp.querySelector('ol, ul');
      const cs = list ? getComputedStyle(list) : null;
      return {
        val: inp.value,
        sel: inp.selectionStart,
        olStart: inp.querySelector('ol')?.getAttribute('start') ?? null,
        blocks: [...inp.children].map((e) => e.tagName),
        listPos: cs?.listStylePosition ?? null,
        pad: cs?.paddingInlineStart ?? null,
      };
    })()`);

    await cdp.eval(`(() => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();
      const omni = document.createElement('imp-omnibox');
      omni.providers = [{ id: 'mentions', triggers: ['@'], query: () => [{ id: 'm:mira', label: 'mira' }] }];
      const comp = document.createElement('imp-composer');
      stage.append(omni, comp);
      const submits = [];
      omni.addEventListener('imp-action', (e) => { if (e.detail.id === 'submit') submits.push(e.detail.value); });
      window.__t39 = { omni, inp: omni.inputElement, comp, submits };
    })()`);

    // 1. Immediate Backspace after block auto-format restores exact literal prefix minus space.
    for (const [typed, expected] of [['1. ', '1.'], ['2. ', '2.'], ['10. ', '10.'], ['- ', '-'], ['* ', '*'], ['> ', '>'], ['# ', '#'], ['## ', '##']] as const) {
      await reset();
      await typeChars(typed);
      const afterType = await read();
      if (typed === '1. ' || typed === '10. ' || typed === '- ') {
        assert.equal(afterType.listPos, 'inside', `${typed} marker must render inside scrollbox (unclipped)`);
        assert.equal(afterType.pad, '0px', `${typed} list must align flush with input edge`);
      }
      if (typed === '10. ') {
        assert.equal(afterType.val, '10. ');
        assert.equal(afterType.olStart, '10');
      }
      await pressKey('Backspace', 'Backspace');
      const afterBs = await read();
      assert.equal(afterBs.val, expected, `Backspace after ${JSON.stringify(typed)} must restore ${JSON.stringify(expected)}`);
      assert.equal(afterBs.sel, expected.length, `caret must sit at end of restored ${JSON.stringify(expected)}`);
      assert.deepEqual(afterBs.blocks, ['P']);
    }

    // 2. Soft-keyboard beforeinput(deleteContentBackward) without Backspace keydown also restores '10.'.
    await reset();
    await typeChars('10. ');
    const prevented = await cdp.eval<boolean>(`(() => {
      const ev = new InputEvent('beforeinput', { inputType: 'deleteContentBackward', bubbles: true, cancelable: true });
      window.__t39.inp.dispatchEvent(ev);
      return ev.defaultPrevented;
    })()`);
    assert.equal(prevented, true);
    assert.equal((await read()).val, '10.');

    // 3. Typing 10. a then Backspace leaves '10. ' (no stray trailing newline from browser <br>), and @mention stays aligned.
    await reset();
    await typeChars('10. a');
    await pressKey('Backspace', 'Backspace');
    assert.equal((await read()).val, '10. ');
    await typeChars('@mi');
    assert.equal(await cdp.eval<boolean>(`window.__t39.omni.popupOpen`), true);
    await pressKey('Enter', 'Enter');
    assert.equal((await read()).val, '10. @mira ');

    // 4. Multi-line 1. foo\n2. bar, post-newline 10. x\n11. y, non-consecutive 5. z, mid-line & leading-zero submit verbatim.
    await reset();
    await typeChars('1. foo');
    await pressKey('Enter', 'Enter', 8);
    await typeChars('bar');
    assert.equal((await read()).val, '1. foo\n2. bar');
    await pressKey('Enter', 'Enter', 8);
    await pressKey('Enter', 'Enter', 8);
    await typeChars('5. baz');
    assert.equal((await read()).val, '1. foo\n2. bar\n5. baz');
    await pressKey('Enter', 'Enter');

    await reset();
    await typeChars('intro');
    await pressKey('Enter', 'Enter', 8);
    await typeChars('10. ten');
    await pressKey('Enter', 'Enter', 8);
    await typeChars('eleven');
    assert.equal((await read()).val, 'intro\n10. ten\n11. eleven');
    await pressKey('Enter', 'Enter');

    await reset();
    await typeChars('see 1. mid');
    await pressKey('Enter', 'Enter', 8);
    await typeChars('01. keep');
    assert.deepEqual((await read()).blocks, ['P', 'P']);
    assert.equal((await read()).val, 'see 1. mid\n01. keep');

    // 5. Deleting back to '1. ' on pasted literal text does not spuriously auto-format; <ol start> rejects invalid values.
    await reset();
    await cdp.eval(`(() => {
      const dt = new DataTransfer(); dt.setData('text/plain', '1. x');
      window.__t39.inp.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    })()`);
    await pressKey('Backspace', 'Backspace');
    assert.deepEqual((await read()).blocks, ['P']);
    assert.equal((await read()).val, '1. ');
    await pressKey('Backspace', 'Backspace');
    assert.equal((await read()).val, '1.');

    const tail = await cdp.eval<{ submits: string[]; badStart: string | null; goodStart: string | null; compVal: string }>(`(() => {
      const { inp, comp, submits } = window.__t39;
      const bad = document.createElement('ol'); bad.setAttribute('start', '1;evil');
      const good = document.createElement('ol'); good.setAttribute('start', '12');
      bad.appendChild(document.createElement('li')).textContent = 'a';
      good.appendChild(document.createElement('li')).textContent = 'b';
      inp.replaceChildren(bad, good);
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const ols = inp.querySelectorAll('ol');
      comp.inputElement.focus();
      return { submits, badStart: ols[0].getAttribute('start'), goodStart: ols[1].getAttribute('start'), compVal: '' };
    })()`);
    await typeChars('10. ');
    await pressKey('Backspace', 'Backspace');
    const compAfter = await cdp.eval<string>(`(() => {
      const v = window.__t39.comp.value;
      document.getElementById('stage').replaceChildren();
      delete window.__t39;
      return v;
    })()`);
    assert.deepEqual(tail.submits, ['1. foo\n2. bar\n5. baz', 'intro\n10. ten\n11. eleven']);
    assert.equal(tail.badStart, null);
    assert.equal(tail.goodStart, '12');
    assert.equal(compAfter, '10.');
  });

  it('task-47: <imp-feed has-more> delegates upward paging to <imp-scroll>, preserves anchor after fixed thread root, and keeps live tail unpinned', async () => {
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const frames = async (n = 2) => { for (let i = 0; i < n; i++) await new Promise((res) => requestAnimationFrame(res)); };
      const mk = (id, h) => ({ id, h });
      const feed = document.createElement('imp-feed');
      feed.style.blockSize = '240px';
      feed.style.inlineSize = '320px';
      feed.renderItem = (it, _i, prev) => {
        const el = prev ?? document.createElement('div');
        el.style.blockSize = it.h + 'px';
        el.textContent = it.id;
        return el;
      };
      // Thread-like rows: fixed root + divider + replies r-10..r-19.
      const root = mk('root:t1', 50), div = mk('divider:t1', 24);
      let replies = Array.from({ length: 10 }, (_, i) => mk('r-' + (10 + i), 56));
      let loads = 0;
      feed.hasMore = true;
      feed.onLoadOlder = async () => {
        loads++;
        await Promise.resolve();
        const older = Array.from({ length: 8 }, (_, i) => mk('r-' + (2 + i), i % 2 ? 84 : 48));
        replies = [...older, ...replies];
        feed.hasMore = false;
        feed.items = [root, div, ...replies];
      };
      feed.items = [root, div, ...replies];
      stage.appendChild(feed);
      await frames(3);
      const sc = feed.scrollerElement;
      // Scroll upward into top 64px so r-10 is visible below root+divider, triggering <imp-scroll> loadMore.
      sc.scrollTop = 20;
      sc.dispatchEvent(new Event('scroll'));
      // Wait for async loadOlder + RAF settle.
      const beforeR10 = feed.querySelector('[data-key="r-10"]')?.getBoundingClientRect().top - sc.getBoundingClientRect().top;
      await frames(4);
      const afterR10 = feed.querySelector('[data-key="r-10"]')?.getBoundingClientRect().top - sc.getBoundingClientRect().top;
      const driftPx = Math.abs(afterR10 - beforeR10);
      const unreadAfterPrepend = feed.unreadCount.value;
      const pinnedAfterPrepend = feed.pinned.value;
      const scState = sc.getAttribute('data-load-state');
      // Concurrent live SSE tail append while reading older replies stays unpinned and increments unread by 1.
      const topBeforeTail = sc.scrollTop;
      replies = [...replies, mk('r-live', 60)];
      feed.items = [root, div, ...replies];
      await frames(2);
      const topDriftOnTail = Math.abs(sc.scrollTop - topBeforeTail);
      const unreadAfterTail = feed.unreadCount.value;
      const pinnedAfterTail = feed.pinned.value;
      // Exhausted loadOlder() is a no-op.
      await feed.loadOlder();
      stage.replaceChildren();
      return { loads, driftPx, unreadAfterPrepend, pinnedAfterPrepend, scState, topDriftOnTail, unreadAfterTail, pinnedAfterTail };
    })()`);
    assert.equal(r['loads'], 1);
    assert.ok((r['driftPx'] as number) <= 1, `expected <= 1px thread-reply anchor drift, got ${r['driftPx']}`);
    assert.equal(r['unreadAfterPrepend'], 0);
    assert.equal(r['pinnedAfterPrepend'], false);
    assert.equal(r['scState'], 'exhausted');
    assert.ok((r['topDriftOnTail'] as number) <= 1, `expected <= 1px tail drift, got ${r['topDriftOnTail']}`);
    assert.equal(r['unreadAfterTail'], 1);
    assert.equal(r['pinnedAfterTail'], false);
  });

  it('task-75: <imp-omnibox> & <imp-composer> delete full token body up to trigger on Backspace (desktop & mobile)', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    const pressKey = async (key: string, code: string, modifiers = 0, commands?: string[]): Promise<void> => {
      const vk = key === 'Backspace' ? 8 : key === 'Enter' ? 13 : key === 'Escape' ? 27 : key.toLowerCase() === 'z' ? 90 : 0;
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, modifiers, windowsVirtualKeyCode: vk, ...(commands ? { commands } : {}) });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, modifiers, windowsVirtualKeyCode: vk });
    };
    const typeText = async (txt: string): Promise<void> => {
      for (const ch of txt) await cdp.send('Input.insertText', { text: ch });
    };
    const setOmni = (val: string, start = val.length, end = start) => cdp.eval(
      `(() => { const { omni, inp } = window.__t75; omni.value = ${JSON.stringify(val)}; inp.focus(); inp.setSelectionRange(${start}, ${end}); })()`,
    );
    const readOmni = () => cdp.eval<{ val: string; sel: number; open: boolean; opts: number }>(
      `(() => { const { omni, inp } = window.__t75; return { val: omni.value, sel: inp.selectionStart, open: omni.popupOpen, opts: omni.querySelectorAll('[role="option"]').length }; })()`,
    );
    const softBs = (which: 'inp' | 'ta', isComposing = false) => cdp.eval<boolean>(
      `(() => { const ev = new InputEvent('beforeinput', { inputType: 'deleteContentBackward', bubbles: true, cancelable: true, isComposing: ${isComposing} }); window.__t75.${which}.dispatchEvent(ev); return ev.defaultPrevented; })()`,
    );
    const setComp = (val: string, start = val.length, end = start) => cdp.eval(
      `(() => { const { comp, ta } = window.__t75; comp.value = ${JSON.stringify(val)}; ta.focus(); ta.setSelectionRange(${start}, ${end}); })()`,
    );
    const readComp = () => cdp.eval<{ val: string; sel: number; open: boolean; opts: number }>(
      `(() => { const { comp, ta } = window.__t75; return { val: comp.value, sel: ta.selectionStart, open: ta.getAttribute('aria-expanded') === 'true', opts: comp.querySelectorAll('[role="option"]').length }; })()`,
    );

    await cdp.eval(`(() => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__mods.omnibox.clearOmniboxPersistence();
      const omni = document.createElement('imp-omnibox');
      omni.providers = [
        { id: 'm', triggers: ['@'], query: () => [
          { id: 'a:w', label: '@worker', insertText: '@worker ' },
          { id: 'a:w1', label: '@worker-task-1', insertText: '@worker-task-1 ' },
          { id: 'r:w', label: '@role:worker', insertText: '@role:worker ' },
        ] },
        { id: 's', triggers: ['?', '/'], query: () => [
          { id: 'c:help', label: '/help', insertText: '/help' },
          { id: 'c:mr', label: '/mark-read', insertText: '/mark-read' },
          { id: 'c:split', label: 'Split layout', keywords: ['split'] },
        ] },
      ];
      const comp = document.createElement('imp-composer');
      comp.mentions = [
        { id: 'a:w', label: 'worker', trigger: '@' },
        { id: 'a:w1', label: 'worker-task-1', trigger: '@' },
        { id: 'c:help', label: 'help', trigger: '/' },
        { id: 'c:mr', label: 'mark-read', trigger: '/' },
      ];
      stage.append(omni, comp);
      window.__t75 = { omni, inp: omni.inputElement, comp, ta: comp.inputElement };
    })()`);

    try {
      // 1. Desktop (1440x900) hardware Backspace across @, /, ? + bare-trigger second Backspace.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      for (const [val, trig] of [['@worker', '@'], ['@worker-task-1', '@'], ['@role:worker', '@'], ['/help', '/'], ['/mark-read', '/'], ['?split', '?']] as const) {
        await setOmni(val);
        await pressKey('Backspace', 'Backspace');
        const mid = await readOmni();
        assert.equal(mid.val, trig, `${val} -> ${trig}`);
        assert.equal(mid.sel, 1, `${val} caret right after ${trig}`);
        assert.equal(mid.open, true, `${val} refreshes/opens ${trig} popup`);
        assert.ok(mid.opts >= 3, `${val} shows unfiltered ${trig} options (got ${mid.opts})`);
        await pressKey('Backspace', 'Backspace');
        const empty = await readOmni();
        assert.equal(empty.val, '', `second Backspace removes bare ${trig}`);
        assert.equal(empty.open, false);
      }

      // 2. Autocomplete-inserted mention (trailing space), dismissed popup reopen, mid-sentence, and Undo.
      await setOmni('');
      await typeText('hi @worker-t');
      await pressKey('Enter', 'Enter');
      assert.equal((await readOmni()).val, 'hi @worker-task-1 ');
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readOmni()).val, 'hi @worker-task-1');
      await pressKey('Escape', 'Escape');
      assert.equal((await readOmni()).open, false);
      await pressKey('Backspace', 'Backspace');
      const reopened = await readOmni();
      assert.equal(reopened.val, 'hi @');
      assert.equal(reopened.sel, 4);
      assert.equal(reopened.open, true);
      await pressKey('z', 'KeyZ', 2); // Ctrl+Z restores full token body + caret
      const undone = await readOmni();
      assert.equal(undone.val, 'hi @worker-task-1');
      assert.equal(undone.sel, 17);

      await setOmni('hi @worker there', 10);
      await pressKey('Backspace', 'Backspace');
      const midSent = await readOmni();
      assert.equal(midSent.val, 'hi @ there');
      assert.equal(midSent.sel, 4);
      assert.equal(midSent.open, true);

      // 3. Non-collapsed selection, IME composition, non-token strings, code spans/fences, empty next line, and 1. revert.
      await setOmni('@worker', 4, 7);
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readOmni()).val, '@wor');

      await setOmni('@worker');
      assert.equal(await softBs('inp', true), false);
      assert.equal((await readOmni()).val, '@worker');
      const imeKd = await cdp.eval<boolean>(`(() => {
        const { inp } = window.__t75;
        inp.dispatchEvent(new CompositionEvent('compositionstart'));
        const ev = new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true });
        inp.dispatchEvent(ev);
        inp.dispatchEvent(new CompositionEvent('compositionend'));
        return ev.defaultPrevented;
      })()`);
      assert.equal(imeKd, false);
      assert.equal((await readOmni()).val, '@worker');

      for (const [val, exp] of [['user@example.com', 'user@example.co'], ['https://a.b/path', 'https://a.b/pat'], ['foo/bar', 'foo/ba'], ['/usr/local/bin', '/usr/local/bi'], ['`@worker', '`@worke'], ['`foo @worker', '`foo @worke']] as const) {
        await setOmni(val);
        await pressKey('Backspace', 'Backspace');
        assert.equal((await readOmni()).val, exp, `non-token ${val} deletes 1 char`);
      }
      await setOmni('```\n@worker\n```', 11);
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readOmni()).val, '```\n@worke\n```');

      await setOmni('@worker');
      await pressKey('Enter', 'Enter', 8); // Shift+Enter creates empty <p> below
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readOmni()).val, '@worker', 'Backspace on empty line after @worker merges line without deleting token');

      await setOmni('');
      await typeText('1. ');
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readOmni()).val, '1.');

      // 4. Mobile (443x862) thread-targeted omnibox + soft-keyboard beforeinput(deleteContentBackward) + historyUndo.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp.eval(`window.__t75.omni.target = { id: 'thread:msg-1', label: 'Thread #1' }`);
      for (const [val, trig] of [['@worker-task-1', '@'], ['/help', '/'], ['?split', '?']] as const) {
        await setOmni(val);
        assert.equal(await softBs('inp'), true, `mobile beforeinput handles ${val}`);
        const after = await readOmni();
        assert.equal(after.val, trig);
        assert.equal(after.sel, 1);
        assert.equal(after.open, true);
        assert.equal(await softBs('inp'), false, `mobile beforeinput leaves bare ${trig} to browser`);
      }
      const histUndone = await cdp.eval<boolean>(`(() => {
        const ev = new InputEvent('beforeinput', { inputType: 'historyUndo', bubbles: true, cancelable: true });
        window.__t75.inp.dispatchEvent(ev);
        return ev.defaultPrevented;
      })()`);
      assert.equal(histUndone, true);
      assert.equal((await readOmni()).val, '?split');

      // 5. <imp-composer> (textarea): @, inline /, autocomplete, bare trigger, mobile beforeinput, non-matches, and native Undo.
      await setComp('');
      await typeText('hi @worker-t');
      await pressKey('Enter', 'Enter');
      assert.equal((await readComp()).val, 'hi @worker-task-1 ');
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readComp()).val, 'hi @worker-task-1');
      await pressKey('Backspace', 'Backspace');
      const cMid = await readComp();
      assert.equal(cMid.val, 'hi @');
      assert.equal(cMid.sel, 4);
      assert.equal(cMid.open, true);
      assert.equal(cMid.opts, 2);
      await pressKey('z', 'KeyZ', 2, ['undo']);
      assert.equal((await readComp()).val, 'hi @worker-task-1', 'composer native Undo restores token body');

      await setComp('see /help');
      assert.equal(await softBs('ta'), true);
      const cSlash = await readComp();
      assert.equal(cSlash.val, 'see /');
      assert.equal(cSlash.sel, 5);
      assert.equal(cSlash.open, true);
      assert.equal(cSlash.opts, 2);
      assert.equal(await softBs('ta'), false);
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readComp()).val, 'see ');

      await setComp('@worker', 4, 7);
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readComp()).val, '@wor');
      await setComp('@worker');
      assert.equal(await softBs('ta', true), false);
      for (const [val, exp] of [['user@example.com', 'user@example.co'], ['https://a.b/path', 'https://a.b/pat'], ['foo/bar', 'foo/ba'], ['`foo @worker', '`foo @worke']] as const) {
        await setComp(val);
        await pressKey('Backspace', 'Backspace');
        assert.equal((await readComp()).val, exp);
      }
      await setComp('`foo @worker`', 12);
      await pressKey('Backspace', 'Backspace');
      assert.equal((await readComp()).val, '`foo @worke`');
    } finally {
      await cdp.send('Emulation.clearDeviceMetricsOverride');
      await cdp.eval(`(() => { delete window.__t75; document.getElementById('stage')?.replaceChildren(); })()`);
    }
  });

  it('task-72: <imp-feed> & <imp-scroll> restore exact anchor/pin across display:none, hidden updates & width reflow without spurious load-more', async () => {
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const frames = async (n = 3) => { for (let i = 0; i < n; i++) await new Promise((res) => requestAnimationFrame(res)); };
      const dist = (sc) => Math.max(0, sc.scrollHeight - sc.clientHeight - sc.scrollTop);
      const mk = (id, h, text = id) => ({ id, h, text });

      // 1. Fresh mount while hidden + late height growth settles pinned at bottom.
      const host = document.createElement('div');
      host.style.cssText = 'display:none;inline-size:480px;block-size:260px;';
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:100%;block-size:100%;';
      feed.renderItem = (it, _i, prev) => {
        const el = prev ?? document.createElement('div');
        el.dataset.id = it.id;
        el.style.blockSize = it.h ? it.h + 'px' : 'auto';
        el.style.lineHeight = '20px';
        el.textContent = it.text;
        return el;
      };
      let loads = 0;
      feed.hasMore = true;
      feed.onLoadOlder = async () => { loads++; };
      let rows = Array.from({ length: 40 }, (_, i) => mk('m-' + i, i === 18 ? 420 : (i % 3 === 0 ? 92 : 56)));
      feed.items = rows;
      host.appendChild(feed);
      stage.appendChild(host);
      await frames(3);
      host.style.display = 'block';
      await frames(4);
      const sc = feed.scrollerElement;
      const freshHiddenDist = dist(sc);
      const lastEl = feed.querySelector('[data-id="m-39"]');
      lastEl.style.blockSize = '220px';
      await frames(4);
      const lateGrowDist = dist(sc);

      // 2. Mid-feed -> display:none -> hidden saveScroll/scroll + prepend & append -> transient scrollTop=0 -> re-show.
      feed.scrollToItem('m-18', { align: 'start' });
      await frames(2);
      sc.scrollTop += 260; // deep inside 420px tall item (negative relTop)
      sc.dispatchEvent(new Event('scroll'));
      await frames(2);
      const snapBefore = feed.saveScroll();
      const relBefore = feed.querySelector('[data-key="m-18"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      host.style.display = 'none';
      await frames(3);
      sc.dispatchEvent(new Event('scroll'));
      const snapWhileHidden = feed.saveScroll();
      const older = Array.from({ length: 6 }, (_, i) => mk('old-' + i, 68));
      rows = [...older, ...rows, mk('m-40', 80)];
      feed.items = rows;
      await frames(2);
      host.style.display = 'block';
      sc.dispatchEvent(new Event('scroll')); // transient scrollTop=0 before RO
      await frames(4);
      const m18 = feed.querySelector('[data-key="m-18"]');
      const midDrift = m18 ? Math.abs((m18.getBoundingClientRect().top - sc.getBoundingClientRect().top) - relBefore) : 9999;
      const midPinned = feed.pinned.value;
      const midUnread = feed.unreadCount.value;
      const loadsAfterMid = loads;

      // 3. Stream replace (fresh channel) pins to bottom; restoreScroll(snap) recovers tall negative-relTop anchor.
      feed.items = Array.from({ length: 25 }, (_, i) => mk('ops-' + i, 64));
      await frames(3);
      const replaceDist = dist(sc);
      feed.items = rows;
      feed.jumpToLatest();
      feed.restoreScroll(snapBefore);
      await frames(3);
      const m18Back = feed.querySelector('[data-key="m-18"]');
      const restoreTallDrift = m18Back ? Math.abs((m18Back.getBoundingClientRect().top - sc.getBoundingClientRect().top) - relBefore) : 9999;

      // 4. Bottom-pinned -> display:none -> append while hidden -> re-show stays pinned at bottom.
      feed.jumpToLatest();
      await frames(2);
      host.style.display = 'none';
      await frames(3);
      rows = [...rows, mk('m-41', 110), mk('m-42', 95)];
      feed.items = rows;
      await frames(2);
      host.style.display = 'block';
      sc.dispatchEvent(new Event('scroll'));
      await frames(4);
      const pinnedBackDist = dist(sc);
      const pinnedBackFlag = feed.pinned.value;
      const pinnedBackUnread = feed.unreadCount.value;

      // 5. Width reflow while unpinned preserves anchor within <= 1px.
      const wrapRows = Array.from({ length: 30 }, (_, i) => mk('w-' + i, 0, ('word-' + i + ' ').repeat(18)));
      feed.items = wrapRows;
      await frames(3);
      feed.scrollToItem('w-12', { align: 'start' });
      await frames(2);
      sc.scrollTop += 15;
      sc.dispatchEvent(new Event('scroll'));
      await frames(2);
      feed.saveScroll();
      const wRel0 = feed.querySelector('[data-key="w-12"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      host.style.inlineSize = '240px';
      await frames(4);
      const wRel1 = feed.querySelector('[data-key="w-12"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;
      host.style.inlineSize = '480px';
      await frames(4);
      const wRel2 = feed.querySelector('[data-key="w-12"]').getBoundingClientRect().top - sc.getBoundingClientRect().top;

      // 6. Standalone <imp-scroll> mid-scroll across display:none restores scrollTop with 0 spurious loadMore.
      const soloHost = document.createElement('div');
      soloHost.style.cssText = 'inline-size:300px;block-size:200px;';
      const solo = document.createElement('imp-scroll');
      solo.style.cssText = 'inline-size:100%;block-size:100%;';
      solo.pin = 'bottom';
      solo.hasMore = true;
      let soloLoads = 0;
      solo.onLoadMore = async () => { soloLoads++; };
      const body = document.createElement('div');
      body.style.blockSize = '1200px';
      solo.appendChild(body);
      soloHost.appendChild(solo);
      stage.appendChild(soloHost);
      await frames(3);
      solo.scrollTop = 420;
      solo.dispatchEvent(new Event('scroll'));
      await frames(2);
      soloHost.style.display = 'none';
      await frames(3);
      soloHost.style.display = 'block';
      solo.dispatchEvent(new Event('scroll'));
      await frames(4);
      const soloRestored = solo.scrollTop;

      stage.replaceChildren();
      return {
        freshHiddenDist, lateGrowDist,
        hiddenSnapKept: snapWhileHidden?.anchors?.[0]?.key === 'm-18' && snapWhileHidden.top > 0,
        midDrift, midPinned, midUnread, loadsAfterMid,
        replaceDist, restoreTallDrift,
        pinnedBackDist, pinnedBackFlag, pinnedBackUnread, totalLoads: loads,
        wDriftNarrow: Math.abs(wRel1 - wRel0), wDriftWide: Math.abs(wRel2 - wRel0),
        soloRestored, soloLoads,
      };
    })()`);
    assert.ok((r['freshHiddenDist'] as number) <= 1, `fresh hidden mount dist=${r['freshHiddenDist']}`);
    assert.ok((r['lateGrowDist'] as number) <= 1, `late growth dist=${r['lateGrowDist']}`);
    assert.equal(r['hiddenSnapKept'], true);
    assert.ok((r['midDrift'] as number) <= 1, `mid-feed hidden drift=${r['midDrift']}`);
    assert.equal(r['midPinned'], false);
    assert.equal(r['midUnread'], 1);
    assert.equal(r['loadsAfterMid'], 0);
    assert.ok((r['replaceDist'] as number) <= 1, `stream replace dist=${r['replaceDist']}`);
    assert.ok((r['restoreTallDrift'] as number) <= 1, `tall anchor restore drift=${r['restoreTallDrift']}`);
    assert.ok((r['pinnedBackDist'] as number) <= 1, `pinned back dist=${r['pinnedBackDist']}`);
    assert.equal(r['pinnedBackFlag'], true);
    assert.equal(r['pinnedBackUnread'], 0);
    assert.equal(r['totalLoads'], 0);
    assert.ok((r['wDriftNarrow'] as number) <= 1, `narrow reflow drift=${r['wDriftNarrow']}`);
    assert.ok((r['wDriftWide'] as number) <= 1, `wide reflow drift=${r['wDriftWide']}`);
    assert.ok(Math.abs((r['soloRestored'] as number) - 420) <= 1, `solo scroll restored=${r['soloRestored']}`);
    assert.equal(r['soloLoads'], 0);
  });

  it('task-234: <imp-message> scopes Ctrl+A and native selectAll strictly to message body in real Chromium', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const base = window.__leakSnapshot();
      const settle = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sel = window.getSelection();
      const mkMsg = (author, body, opts = {}) => {
        const m = document.createElement('imp-message');
        m.author = author;
        m.timestamp = Date.UTC(2026, 5, 1, 16, 24, 0);
        m.replyCount = 2;
        if (body) m.body = body;
        const act = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Reply' });
        act.dataset.slot = 'actions';
        m.appendChild(act);
        if (opts.wrapNone) {
          const art = document.createElement('article');
          art.style.userSelect = 'none';
          art.appendChild(m);
          return { host: art, m, act };
        }
        return { host: m, m, act };
      };

      const top = Object.assign(document.createElement('header'), { textContent: 'Workbench Header' });
      const a = mkMsg('Alice', 'Alpha **one**\\n\\nAlpha two');
      const b = mkMsg('Bob', '', { wrapNone: true });
      const rich = document.createElement('div');
      const richMd = document.createElement('imp-markdown');
      richMd.style.userSelect = 'text';
      richMd.src = 'Beta [link](#ok) body';
      const richRef = Object.assign(document.createElement('button'), { type: 'button', textContent: 'chip-99' });
      rich.append(richMd, richRef);
      b.m.appendChild(rich);
      const inlineTa = Object.assign(document.createElement('textarea'), { value: 'edit me' });
      a.m.appendChild(inlineTa);
      const c = mkMsg('Cara', 'Gamma three');
      const bot = Object.assign(document.createElement('footer'), { textContent: 'Workbench Footer' });
      stage.append(top, a.host, b.host, c.host, bot);
      await settle();

      // 1. Native execCommand('selectAll') (mirrors OS/mobile menu Select All) from partial selection in a.
      const aText = a.m.querySelector('.imp-message-body p').firstChild;
      sel.setBaseAndExtent(aText, 0, aText, 5);
      await settle();
      const partial = sel.toString();
      let scCount = 0;
      const onSc = () => { scCount++; };
      document.addEventListener('selectionchange', onSc);
      document.execCommand('selectAll');
      await settle();
      const nativeA = sel.toString();
      const nativeACount = scCount;
      // Repeated Select All remains confined to a's body.
      document.execCommand('selectAll');
      await settle();
      const repeatA = sel.toString();
      document.removeEventListener('selectionchange', onSc);

      // 2. Rich slotted body wrapped in user-select:none excludes header, actions, footer, and chip-99.
      const bText = richMd.querySelector('p').firstChild;
      sel.collapse(bText, 2);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const nativeB = sel.toString();

      // 3. Inline textarea keeps native self-scoped Select All.
      inlineTa.focus();
      inlineTa.setSelectionRange(1, 1);
      await settle();
      const taEv = new KeyboardEvent('keydown', { key: 'a', ctrlKey: true, bubbles: true, cancelable: true });
      inlineTa.dispatchEvent(taEv);
      document.execCommand('selectAll');
      await settle();
      const taPrevented = taEv.defaultPrevented;
      const taSel = inlineTa.value.slice(inlineTa.selectionStart, inlineTa.selectionEnd);
      inlineTa.blur();

      // 4. Focus inside c (action button) -> Ctrl+A selects c's body only.
      c.act.focus();
      await settle();
      const cEv = new KeyboardEvent('keydown', { key: 'a', ctrlKey: true, bubbles: true, cancelable: true });
      c.act.dispatchEvent(cEv);
      await settle();
      const keyC = sel.toString();
      const keyCPrevented = cEv.defaultPrevented;

      // 5. Link click inside b still fires cleanly.
      let linkClicks = 0;
      const link = richMd.querySelector('a');
      link.addEventListener('click', (e) => { e.preventDefault(); linkClicks++; });
      link.click();

      // 6. Single-message document: native selectAll excludes standalone header/timestamp/footer.
      stage.replaceChildren();
      const solo = mkMsg('Dana', 'Only message');
      stage.appendChild(solo.host);
      await settle();
      const sText = solo.m.querySelector('.imp-message-body p').firstChild;
      sel.collapse(sText, 1);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const nativeSolo = sel.toString();

      // 7. Outside selection with active message on page suppresses whole-page selectAll;
      //    when message pane is inactive (another view), full-page native selectAll works normally.
      stage.replaceChildren(top, solo.host, bot);
      await settle();
      top.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0 }));
      top.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0 }));
      sel.collapse(top.firstChild, 1);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const suppressedOutsideAll = sel.toString();
      solo.host.setAttribute('data-pane-inactive', 'true');
      sel.collapse(top.firstChild, 1);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const outsideAll = sel.toString();

      // 8. Disconnect leaves zero leaked global listeners.
      stage.replaceChildren();
      sel.removeAllRanges();
      await settle();
      const end = window.__leakSnapshot();
      return {
        partial, nativeA, nativeACount, repeatA, nativeB,
        taPrevented, taSel, keyC, keyCPrevented, linkClicks,
        nativeSolo, suppressedOutsideAll, outsideAll, leaked: end.listeners - base.listeners,
      };
    })()`);
    assert.equal(res['partial'], 'Alpha');
    assert.equal(res['nativeA'], 'Alpha one\n\nAlpha two');
    assert.ok((res['nativeACount'] as number) <= 3, `unexpected selectionchange count: ${res['nativeACount']}`);
    assert.equal(res['repeatA'], 'Alpha one\n\nAlpha two');
    assert.equal(res['nativeB'], 'Beta link body');
    assert.equal(res['taPrevented'], false);
    assert.equal(res['taSel'], 'edit me');
    assert.equal(res['keyCPrevented'], true);
    assert.equal(res['keyC'], 'Gamma three');
    assert.equal(res['linkClicks'], 1);
    assert.equal(res['nativeSolo'], 'Only message');
    assert.equal(res['suppressedOutsideAll'], '');
    assert.match(String(res['outsideAll']), /Workbench Header[\s\S]*Workbench Footer/);
    assert.equal(res['leaked'], 0);
  });

  it('task-470: confines Mod+A & native selectAll to a single message across rich markdown, code blocks, header/padding, dialogs, composer/omnibox/filter-box, Escape & tap outside', async () => {
    const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
      await import('/ui/components/filter_box.ts');
      await import('/ui/components/dialog.ts');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const base = window.__leakSnapshot();
      const settle = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sel = window.getSelection();

      const top = Object.assign(document.createElement('header'), { textContent: 'Top Chrome' });
      const richMsg = document.createElement('imp-message');
      richMsg.author = 'Ada';
      richMsg.timestamp = Date.UTC(2026, 5, 1, 16, 24, 0);
      richMsg.body = [
        'Intro **bold** and [link](#x)',
        '',
        '- Item one',
        '- Item two',
        '',
        '> Quoted line',
        '',
        '| ColA | ColB |',
        '| --- | --- |',
        '| v1 | v2 |',
        '',
        '\`\`\`ts',
        'const answer = 42;',
        '\`\`\`',
      ].join('\\n');

      const secondMsg = document.createElement('imp-message');
      secondMsg.author = 'Linus';
      secondMsg.timestamp = Date.UTC(2026, 5, 1, 16, 25, 0);
      secondMsg.body = 'Second sibling message';

      const omni = document.createElement('imp-omnibox');
      omni.value = 'omnibox draft **bold**';
      const composer = document.createElement('imp-composer');
      composer.value = 'composer draft text';
      const filterBox = document.createElement('imp-filter-box');
      filterBox.open = true;
      filterBox.value = 'filter query';
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Edit Note';
      const dlgInput = Object.assign(document.createElement('input'), { type: 'text', value: 'dialog input value' });
      dlg.appendChild(dlgInput);

      stage.append(top, richMsg, secondMsg, omni, composer, filterBox, dlg);
      await settle();

      // 1. Click inside <imp-code-block> -> Ctrl+A selects strictly richMsg body (excludes header, Copy button, sibling message, chrome).
      const cbLine = richMsg.querySelector('imp-code-block [data-part="line"]');
      const cbSc = richMsg.querySelector('imp-code-block .imp-cb-scroll');
      cbSc.focus();
      const cbTxt = document.createTreeWalker(cbLine, NodeFilter.SHOW_TEXT).nextNode();
      sel.collapse(cbTxt, 2);
      await settle();
      const ctrlA = (target) => {
        const ev = new KeyboardEvent('keydown', { key: 'a', code: 'KeyA', ctrlKey: true, bubbles: true, cancelable: true });
        target.dispatchEvent(ev);
        return ev.defaultPrevented;
      };
      const cbPrevented = ctrlA(cbSc);
      const cbSel = sel.toString();
      // Repeated Ctrl+A stays strictly confined to richMsg.
      const cbRepeatPrevented = ctrlA(cbSc);
      const cbRepeatSel = sel.toString();

      // 2. Click message header / padding -> selection clears, then Ctrl+A selects richMsg body (not whole page).
      const head = richMsg.querySelector('.imp-message-header');
      head.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 5, clientY: 5 }));
      sel.removeAllRanges();
      head.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 5, clientY: 5 }));
      document.body.focus();
      await settle();
      const headPrevented = ctrlA(document.body);
      const headSel = sel.toString();

      // 3. Escape clears active message selection cleanly.
      const escEv = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      document.body.dispatchEvent(escEv);
      const afterEscSel = sel.toString();

      // 4. Tap outside active message selection clears selection cleanly.
      sel.collapse(secondMsg.querySelector('.imp-message-body p').firstChild, 1);
      await settle();
      ctrlA(document.body);
      const beforeTapOutside = sel.toString();
      top.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch', button: 0, clientX: 10, clientY: 10 }));
      top.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'touch', button: 0, clientX: 10, clientY: 10 }));
      const afterTapOutside = sel.toString();

      // 5. Native selectAll on richMsg (first) and secondMsg (last) clamps strictly to each message.
      const rTxt = richMsg.querySelector('.imp-message-body p').firstChild;
      sel.setBaseAndExtent(rTxt, 0, rTxt, 5);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const nativeFirst = sel.toString();

      const sTxt = secondMsg.querySelector('.imp-message-body p').firstChild;
      sel.setBaseAndExtent(sTxt, 0, sTxt, 6);
      await settle();
      document.execCommand('selectAll');
      await settle();
      const nativeLast = sel.toString();

      // 6. Editable inputs (<imp-omnibox>, <imp-composer>, <imp-filter-box>, open <imp-dialog> input) keep 100% native Select All.
      omni.inputElement.focus();
      await settle();
      const omniPrevented = ctrlA(omni.inputElement);
      document.execCommand('selectAll');
      await settle();
      const omniSel = sel.toString();

      const compTa = composer.querySelector('textarea');
      compTa.focus();
      compTa.setSelectionRange(0, 0);
      const compPrevented = ctrlA(compTa);
      document.execCommand('selectAll');
      const compSel = compTa.value.slice(compTa.selectionStart, compTa.selectionEnd);

      const fbInp = filterBox.inputElement;
      fbInp.focus();
      fbInp.setSelectionRange(0, 0);
      const fbPrevented = ctrlA(fbInp);
      document.execCommand('selectAll');
      const fbSel = fbInp.value.slice(fbInp.selectionStart, fbInp.selectionEnd);

      dlg.show();
      await settle();
      dlgInput.focus();
      dlgInput.setSelectionRange(0, 0);
      const dlgPrevented = ctrlA(dlgInput);
      document.execCommand('selectAll');
      const dlgSel = dlgInput.value.slice(dlgInput.selectionStart, dlgInput.selectionEnd);
      dlg.close();
      await settle();

      stage.replaceChildren();
      sel.removeAllRanges();
      await settle();
      const end = window.__leakSnapshot();
      return {
        cbPrevented, cbSel, cbRepeatPrevented, cbRepeatSel,
        headPrevented, headSel, escPrevented: escEv.defaultPrevented, afterEscSel,
        beforeTapOutside, afterTapOutside, nativeFirst, nativeLast,
        omniPrevented, omniSel, compPrevented, compSel, fbPrevented, fbSel, dlgPrevented, dlgSel,
        leaked: end.listeners - base.listeners,
      };
    })()`);

    assert.equal(res['cbPrevented'], true);
    assert.equal(res['cbRepeatPrevented'], true);
    assert.equal(res['cbRepeatSel'], res['cbSel']);
    for (const s of [String(res['cbSel']), String(res['headSel']), String(res['nativeFirst'])]) {
      assert.match(s, /Intro bold and link/);
      assert.match(s, /Item one/);
      assert.match(s, /Quoted line/);
      assert.match(s, /const answer = 42;/);
      assert.doesNotMatch(s, /Top Chrome|Ada|Linus|Second sibling message|omnibox draft|composer draft|filter query|Copy/);
    }
    assert.equal(res['headPrevented'], true);
    assert.equal(res['escPrevented'], true);
    assert.equal(res['afterEscSel'], '');
    assert.equal(res['beforeTapOutside'], 'Second sibling message');
    assert.equal(res['afterTapOutside'], '');
    assert.equal(res['nativeLast'], 'Second sibling message');
    assert.equal(res['omniPrevented'], false);
    assert.match(String(res['omniSel']), /omnibox draft bold/);
    assert.equal(res['compPrevented'], false);
    assert.equal(res['compSel'], 'composer draft text');
    assert.equal(res['fbPrevented'], false);
    assert.equal(res['fbSel'], 'filter query');
    assert.equal(res['dlgPrevented'], false);
    assert.equal(res['dlgSel'], 'dialog input value');
    assert.equal(res['leaked'], 0);
  });

  it('task-6764: <imp-feed> + <imp-scroll> scroll ticks avoid sync measure/mutation FSL, row reparenting & RO loops', async (t) => {
    if (!cdp) return t.skip('Chrome unavailable');
    await cdp.send('Performance.enable');
    const getLayouts = async (): Promise<{ layouts: number; layoutMs: number; recalcMs: number }> => {
      const res = await cdp!.send('Performance.getMetrics') as { metrics: Array<{ name: string; value: number }> };
      const map = new Map(res.metrics.map((m) => [m.name, m.value]));
      return {
        layouts: map.get('LayoutCount') ?? 0,
        layoutMs: (map.get('LayoutDuration') ?? 0) * 1000,
        recalcMs: (map.get('RecalcStyleDuration') ?? 0) * 1000,
      };
    };

    await cdp.eval(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const frames = async (n = 3) => { for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r)); };
      window.__t6764Base = window.__leakSnapshot();
      const outer = document.createElement('imp-scroll');
      outer.style.cssText = 'inline-size:640px;block-size:480px;';
      const feed = document.createElement('imp-feed');
      feed.style.cssText = 'inline-size:100%;block-size:480px;';
      feed.hasMore = true;
      feed.onLoadOlder = async () => {};
      const heights = [48, 84, 132, 60, 176, 96, 52, 148];
      feed.renderItem = (it) => {
        const el = document.createElement('article');
        el.style.cssText = 'box-sizing:border-box;block-size:' + it.h + 'px;padding:8px 12px;';
        el.textContent = it.text;
        return el;
      };
      feed.items = Array.from({ length: 400 }, (_, i) => ({
        id: 'r-' + i,
        h: heights[i % heights.length],
        text: 'Row #' + i,
      }));
      outer.appendChild(feed);
      stage.appendChild(outer);
      await frames(3);
      window.__t6764 = { outer, feed, sc: feed.scrollerElement };
    })()`);

    const before = await getLayouts();
    const res = await cdp.eval<Record<string, unknown>>(`(async () => {
      const { outer, feed, sc } = window.__t6764;
      const log = feed.querySelector('[data-part="log"]');
      const frames = async (n = 2) => { for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r)); };
      const roErrs = [];
      const onErr = (e) => { if (String(e.message || '').includes('ResizeObserver')) roErrs.push(e.message); };
      window.addEventListener('error', onErr);

      let inScroll = false, inMoFlush = false;
      let gbrInScroll = 0, shInMo = 0, shAfterWriteInScroll = 0, wroteInScroll = false, reparents = 0;
      const origGbr = Element.prototype.getBoundingClientRect;
      const shDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollHeight');
      const chDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'clientHeight');
      const ohDesc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
      const origInsert = log.insertBefore.bind(log);
      const origSetAttr = Element.prototype.setAttribute;

      Element.prototype.getBoundingClientRect = function (...a) {
        if (inScroll) gbrInScroll++;
        return origGbr.apply(this, a);
      };
      Object.defineProperty(Element.prototype, 'scrollHeight', {
        configurable: true,
        get() {
          if (inMoFlush && (this === sc || this === outer)) shInMo++;
          if (inScroll && wroteInScroll && this === sc) shAfterWriteInScroll++;
          return shDesc.get.call(this);
        },
      });
      let chAfterWriteInScroll = 0, ohAfterWriteInScroll = 0;
      Object.defineProperty(Element.prototype, 'clientHeight', {
        configurable: true,
        get() {
          if (inScroll && wroteInScroll && this === sc) chAfterWriteInScroll++;
          return chDesc.get.call(this);
        },
      });
      Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
        configurable: true,
        get() {
          if (inScroll && wroteInScroll) ohAfterWriteInScroll++;
          return ohDesc.get.call(this);
        },
      });
      Element.prototype.setAttribute = function (k, v) {
        if (inScroll && (this === feed || this === sc) && (k === 'pin' || k === 'data-pinned' || k === 'data-load-state')) {
          wroteInScroll = true;
        }
        return origSetAttr.call(this, k, v);
      };
      log.insertBefore = function (node, ref) {
        if (inScroll && node.parentNode === log) reparents++;
        if (inScroll) wroteInScroll = true;
        return origInsert(node, ref);
      };

      const loafs = [];
      let po = null;
      if (typeof PerformanceObserver === 'function' && PerformanceObserver.supportedEntryTypes?.includes('long-animation-frame')) {
        po = new PerformanceObserver((list) => {
          for (const e of list.getEntries()) {
            const fsl = (e.scripts || []).reduce((s, x) => s + (x.forcedStyleAndLayoutDuration || 0), 0);
            loafs.push({ dur: e.duration, fsl });
          }
        });
        po.observe({ type: 'long-animation-frame', buffered: false });
      }

      const tickMs = [];
      try {
        // 1. Scroll upward across 15 animation frames (first tick unpins from bottom with has-more chrome visible).
        const startTop = sc.scrollTop;
        for (let i = 1; i <= 15; i++) {
          sc.scrollTop = Math.max(400, sc.scrollTop - 220);
          wroteInScroll = false;
          const t0 = performance.now();
          inScroll = true;
          sc.dispatchEvent(new Event('scroll'));
          inScroll = false;
          tickMs.push(performance.now() - t0);
          // Flush MutationObserver microtasks queued by _renderWindow and count unpinned scrollHeight reads.
          inMoFlush = true;
          await Promise.resolve();
          await Promise.resolve();
          inMoFlush = false;
          await frames(1);
        }
        const unpinnedOk = !feed.pinned.value && sc.pin === 'none' && sc.scrollTop < startTop;

        // 2. Verify upward-scroll anchor stability when mounting unmeasured variable-height rows above viewport.
        await frames(2);
        const scTop = sc.getBoundingClientRect().top;
        const vis = [...feed.querySelectorAll('[data-part="item"]')]
          .find((el) => el.getBoundingClientRect().top >= scTop + 10);
        const anchorKey = vis?.dataset.key;
        const anchorRelBefore = vis ? vis.getBoundingClientRect().top - scTop : 0;
        const stepUp = 180;
        sc.scrollTop = sc.scrollTop - stepUp;
        wroteInScroll = false;
        inScroll = true;
        sc.dispatchEvent(new Event('scroll'));
        inScroll = false;
        await frames(2);
        const anchorAfter = anchorKey ? feed.querySelector('[data-key="' + anchorKey + '"]') : null;
        const anchorDrift = anchorAfter
          ? Math.abs((anchorAfter.getBoundingClientRect().top - sc.getBoundingClientRect().top) - (anchorRelBefore + stepUp))
          : 9999;

        // 3. Scroll downward across 15 animation frames (must NOT reparent already-mounted rows).
        for (let i = 1; i <= 15; i++) {
          sc.scrollTop = Math.min(sc.scrollHeight - sc.clientHeight - 200, sc.scrollTop + 200);
          wroteInScroll = false;
          const t0 = performance.now();
          inScroll = true;
          sc.dispatchEvent(new Event('scroll'));
          inScroll = false;
          tickMs.push(performance.now() - t0);
          inMoFlush = true;
          await Promise.resolve();
          await Promise.resolve();
          inMoFlush = false;
          await frames(1);
        }

        // 4. Same-window micro-scroll performs 0 writes / 0 reads after write.
        let sameWinInserts = 0;
        const prevIns = log.insertBefore;
        log.insertBefore = function (n, r) { sameWinInserts++; return prevIns(n, r); };
        sc.scrollTop = sc.scrollTop + 3;
        wroteInScroll = false;
        inScroll = true;
        sc.dispatchEvent(new Event('scroll'));
        inScroll = false;
        const sameWinWrote = wroteInScroll;
        log.insertBefore = prevIns;

        // 5. Scroll back to bottom re-pins cleanly and preserves native overscroll-behavior: contain.
        sc.scrollTop = sc.scrollHeight - sc.clientHeight;
        sc.dispatchEvent(new Event('scroll'));
        await frames(3);
        const repinnedOk = feed.pinned.value && sc.pin === 'bottom' && Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop) <= 2;
        const overscroll = getComputedStyle(sc).overscrollBehaviorY;
        const outerOverscroll = getComputedStyle(outer).overscrollBehaviorY;

        tickMs.sort((a, b) => a - b);
        const p95Ms = tickMs[Math.min(tickMs.length - 1, Math.floor(tickMs.length * 0.95))];
        const maxLoafFsl = loafs.reduce((m, x) => Math.max(m, x.fsl), 0);
        return {
          gbrInScroll, shInMo, shAfterWriteInScroll, chAfterWriteInScroll, ohAfterWriteInScroll,
          reparents, sameWinInserts, sameWinWrote, unpinnedOk, anchorDrift, repinnedOk,
          overscroll, outerOverscroll, p95Ms, maxLoafFsl, roErrs,
        };
      } finally {
        po?.disconnect();
        Element.prototype.getBoundingClientRect = origGbr;
        Object.defineProperty(Element.prototype, 'scrollHeight', shDesc);
        Object.defineProperty(Element.prototype, 'clientHeight', chDesc);
        Object.defineProperty(HTMLElement.prototype, 'offsetHeight', ohDesc);
        Element.prototype.setAttribute = origSetAttr;
        delete log.insertBefore;
        window.removeEventListener('error', onErr);
      }
    })()`);
    const after = await getLayouts();

    const leak = await cdp.eval<Record<string, number>>(`(async () => {
      document.getElementById('stage').replaceChildren();
      delete window.__t6764;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const end = window.__leakSnapshot(), base = window.__t6764Base;
      delete window.__t6764Base;
      return { listeners: end.listeners - base.listeners, roTargets: end.roTargets - base.roTargets, rafs: end.rafs - base.rafs };
    })()`);

    t.diagnostic(
      `scroll FSL: gbrInScroll=${res['gbrInScroll']} shInMo=${res['shInMo']} ` +
      `afterWrite(sh=${res['shAfterWriteInScroll']},ch=${res['chAfterWriteInScroll']},oh=${res['ohAfterWriteInScroll']}) ` +
      `reparents=${res['reparents']} anchorDrift=${Number(res['anchorDrift']).toFixed(2)}px ` +
      `p95=${Number(res['p95Ms']).toFixed(2)}ms maxLoafFsl=${Number(res['maxLoafFsl']).toFixed(1)}ms ` +
      `deltaLayouts=${after.layouts - before.layouts} layoutMs=${(after.layoutMs - before.layoutMs).toFixed(1)}`,
    );

    assert.equal(res['gbrInScroll'], 0, 'scroll ticks must not call getBoundingClientRect() synchronously');
    assert.equal(res['shInMo'], 0, 'unpinned <imp-scroll> _onMutate must not read scrollHeight');
    assert.equal(res['shAfterWriteInScroll'], 0, 'no scrollHeight read after write in unpinned scroll tick');
    assert.equal(res['chAfterWriteInScroll'], 0, 'no clientHeight read after write in unpinned scroll tick');
    assert.equal(res['ohAfterWriteInScroll'], 0, 'no offsetHeight (_lead) read after write in scroll tick');
    assert.equal(res['reparents'], 0, 'scrolling down must not reparent already-mounted feed rows');
    assert.equal(res['sameWinInserts'], 0, 'same-window micro-scroll skips _renderWindow');
    assert.equal(res['sameWinWrote'], false, 'same-window micro-scroll performs 0 DOM/attr writes');
    assert.equal(res['unpinnedOk'], true);
    assert.ok((res['anchorDrift'] as number) <= 1.5, `upward scroll anchor drift ${res['anchorDrift']}px > 1.5px`);
    assert.equal(res['repinnedOk'], true);
    assert.equal(res['overscroll'], 'contain');
    assert.equal(res['outerOverscroll'], 'contain');
    assert.ok((res['p95Ms'] as number) <= 16.6, `scroll tick p95 ${res['p95Ms']}ms > 16.6ms`);
    assert.ok((res['maxLoafFsl'] as number) <= 50, `max LoAF FSL ${res['maxLoafFsl']}ms > 50ms`);
    assert.deepEqual(res['roErrs'], [], 'zero ResizeObserver loop errors');
    assert.deepEqual(leak, { listeners: 0, roTargets: 0, rafs: 0 });
  });
});
