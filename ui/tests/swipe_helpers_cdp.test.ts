/**
 * Real headless Chrome CDP behavioral suite for shared lazy `@imp/components/swipe_helpers`
 * and opt-in `<imp-scroll>.rowSwipe` across `375x812` & `443x862`, LTR & RTL, unbundled &
 * importmap-packed ESM modes, PTR coexistence, reduced motion, and zero listener leaks.
 */
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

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

function buildPageHtml(packed: boolean): string {
  const importMap = packed
    ? `<script type="importmap">{"imports":{"/ui/components/swipe_helpers.js":"/packed/chunk-components-extra.js","@imp/components/swipe_helpers.js":"/packed/chunk-components-extra.js"}}</script>`
    : '';
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Row Swipe CDP Verification</title>
${importMap}
<link rel="stylesheet" href="/ui/theme/index.css">
<link rel="stylesheet" href="/ui/components/scroll.css">
<link rel="stylesheet" href="/ui/components/decision_card.css">
<link rel="stylesheet" href="/ui/components/button.css">
<style>
  html, body { margin: 0; padding: 0; background: var(--imp-bg); color: var(--imp-fg); font-family: var(--imp-font-sans); }
  #stage { inline-size: 100%; block-size: 100vh; display: flex; flex-direction: column; }
  imp-scroll { flex: 1 1 0%; min-block-size: 0; }
  .sw-row { border-block-end: 1px solid var(--imp-border-subtle); }
  .sw-card { display: flex; flex-direction: column; gap: 4px; padding: 8px 12px; }
  .sw-main { display: block; inline-size: 100%; padding: 8px; border: 0; background: transparent; color: inherit; text-align: start; font: inherit; }
  .sw-acts { display: flex; gap: 8px; }
</style>
</head>
<body>
<div id="stage"></div>
<script type="module">
  import * as scroll from '/ui/components/scroll.js';
  window.__SW = { scroll };
  window.__READY = true;
</script>
</body>
</html>`;
}

function serveRequest(urlPath: string, hits: string[]): { status: number; type: string; body: string } {
  const clean = urlPath.split('?')[0] ?? '/';
  hits.push(clean);
  if (clean === '/' || clean === '/index.html') return { status: 200, type: 'text/html; charset=utf-8', body: buildPageHtml(false) };
  if (clean === '/packed') return { status: 200, type: 'text/html; charset=utf-8', body: buildPageHtml(true) };
  if (clean === '/favicon.ico') return { status: 204, type: 'text/plain', body: '' };
  if (clean === '/packed/chunk-components-extra.js') {
    // Re-export the compiled swipe_helpers bundle via an importmap-mapped chunk URL.
    const body = readFileSync(join(UI_DIR, 'components', 'dist', 'swipe_helpers.js'), 'utf8')
      .replace(/from '\.\.\/core\//g, "from '/ui/core/")
      .replace(/from '\.\//g, "from '/ui/components/");
    return { status: 200, type: 'text/javascript; charset=utf-8', body };
  }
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

  async setViewport(width: number, height: number): Promise<void> {
    await this.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: true });
    await this.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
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

describe('shared lazy @imp/components/swipe_helpers & <imp-scroll>.rowSwipe — real Chrome CDP', { skip: !chromeBin }, () => {
  let server: Server | null = null;
  let proc: ChildProcess | null = null;
  let cdp: Cdp;
  let profileDir = '';
  let baseUrl = '';
  const hits: string[] = [];

  const cleanup = (): void => {
    try { cdp?.close(); } catch { /* ignore */ }
    if (proc && proc.exitCode === null) { try { proc.kill('SIGKILL'); } catch { /* ignore */ } }
    if (server) { try { server.close(); } catch { /* ignore */ } }
    if (profileDir) { try { rmSync(profileDir, { recursive: true, force: true }); } catch { /* ignore */ } }
  };

  before(async () => {
    server = createServer((req, res) => {
      const r = serveRequest(req.url ?? '/', hits);
      res.writeHead(r.status, { 'Content-Type': r.type, 'Cache-Control': 'no-store' });
      res.end(r.body);
    });
    await new Promise<void>((ok) => server!.listen(0, '127.0.0.1', () => ok()));
    const addr = server.address() as AddressInfo;
    baseUrl = `http://127.0.0.1:${addr.port}`;
    profileDir = mkdtempSync(join(resolveTmpRoot(), 'imp-swipe-cdp-'));
    const launched = await launchChrome(chromeBin!, profileDir);
    proc = launched.proc;
    cdp = await Cdp.connect(launched.browserWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
  });

  after(() => { cleanup(); });

  async function navigate(path: string): Promise<void> {
    hits.length = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}${path}` });
    for (let i = 0; i < 60; i++) {
      if (await cdp.eval<boolean>('Boolean(window.__READY)')) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for ${path}`);
  }

  it('EC1–EC5 unbundled (375x812 & 443x862): lazy load, 4-slot LTR/RTL, button surface, PTR, Escape, reduced-motion & unreadCount', async () => {
    await cdp.setViewport(375, 812);
    await navigate('/');

    // Cold <imp-scroll> without rowSwipe must NOT request swipe_helpers.js.
    assert.equal(hits.some((h) => h.includes('swipe_helpers')), false, 'cold <imp-scroll> must not fetch swipe_helpers.js');

    const res = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      const sc = document.createElement('imp-scroll');
      sc.pin = 'bottom';
      const commits = [];
      let mainClicks = 0;
      let refreshes = 0;
      sc.onRefresh = async () => { refreshes++; };

      for (let i = 0; i < 16; i++) {
        const row = document.createElement('div');
        row.className = 'sw-row';
        row.dataset.key = 'row-' + i;
        const card = document.createElement('div');
        card.className = 'sw-card';
        const main = document.createElement('button');
        main.type = 'button';
        main.className = 'sw-main';
        main.textContent = 'Decision row ' + i;
        main.addEventListener('click', () => { mainClicks++; });
        const acts = document.createElement('div');
        acts.className = 'sw-acts';
        const actBtn = document.createElement('button');
        actBtn.type = 'button';
        actBtn.className = 'sw-nested';
        actBtn.textContent = 'Approve';
        acts.appendChild(actBtn);
        card.append(main, acts);
        row.appendChild(card);
        sc.appendChild(row);
      }
      stage.appendChild(sc);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      sc.rowSwipe = {
        rowSelector: '.sw-row',
        surfaceSelector: '.sw-card',
        allowSurfaceSelector: 'button.sw-main',
        resolveRow: (row) => row.dataset.key === 'row-1' ? null : ({
          start: {
            short: { id: 'accept', label: 'Accept', armedLabel: 'Release to accept', icon: 'check', tone: 'ok', door: 'two_way' },
            long: { id: 'clear', label: 'Clear wait', armedLabel: 'Release to clear', icon: 'x', tone: 'accent', door: 'two_way' },
          },
          end: {
            short: { id: 'snooze', label: 'Snooze', tone: 'warn', door: 'two_way' },
            long: { id: 'deny', label: 'Deny', tone: 'danger', door: 'one_way' },
          },
        }),
        onCommit: (d) => {
          commits.push({
            key: d.row.dataset.key,
            side: d.side,
            tier: d.tier,
            id: d.action.id,
            resetTf: d.row.querySelector('.sw-card').style.transform,
          });
        },
      };
      // Wait for dynamic import('./swipe_helpers.js') to bind.
      await new Promise((r) => setTimeout(r, 80));

      const dispatchSwipe = (el, pts, opts = {}) => {
        const pt = opts.pointerType || 'touch';
        const id = opts.pointerId || 11;
        const r = el.getBoundingClientRect();
        const x0 = opts.absX != null ? opts.absX : (r.left + pts[0][0]);
        const y0 = r.top + pts[0][1];
        el.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, isPrimary: true, pointerId: id, pointerType: pt, clientX: x0, clientY: y0 }));
        let mid = null;
        for (let i = 1; i < pts.length; i++) {
          const xi = opts.absX != null ? (opts.absX + pts[i][0] - pts[0][0]) : (r.left + pts[i][0]);
          const yi = r.top + pts[i][1];
          window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: id, pointerType: pt, clientX: xi, clientY: yi }));
          if (i === pts.length - 1) {
            const row = el.closest('.sw-row');
            const surf = row && row.querySelector('.sw-card');
            const lbl = row && row.querySelector('[data-part="swipe-label"]');
            mid = {
              swiping: row?.dataset.swiping ?? null,
              side: row?.dataset.swipeSide ?? null,
              tier: row?.dataset.swipeTier ?? null,
              armed: row?.dataset.swipeArmed ?? null,
              reduced: row?.dataset.swipeReduced ?? null,
              tf: surf?.style.transform ?? '',
              label: lbl?.textContent ?? '',
            };
          }
        }
        if (opts.beforeUp) opts.beforeUp();
        const xe = opts.absX != null ? (opts.absX + pts[pts.length - 1][0] - pts[0][0]) : (r.left + pts[pts.length - 1][0]);
        const ye = r.top + pts[pts.length - 1][1];
        window.dispatchEvent(new PointerEvent(opts.cancel ? 'pointercancel' : 'pointerup', { bubbles: true, cancelable: true, isPrimary: true, pointerId: id, pointerType: pt, clientX: xe, clientY: ye }));
        return mid;
      };

      const row0 = sc.querySelector('.sw-row[data-key="row-0"]');
      const row1 = sc.querySelector('.sw-row[data-key="row-1"]');
      const main0 = row0.querySelector('.sw-main');
      const nested0 = row0.querySelector('.sw-nested');
      const row0HBefore = Math.round(row0.getBoundingClientRect().height);

      // Scroll up from bottom so unreadCount would increment if rail mutations were not ignored.
      sc.scrollTop = 0;
      sc.dispatchEvent(new Event('scroll'));
      const unreadBefore = sc.unreadCount.peek();

      // 1) Disabled row (row-1) yields 0 drag/reveal.
      const disMid = dispatchSwipe(row1.querySelector('.sw-main'), [[40, 12], [60, 12], [180, 12]]);

      // 2) Nested action button & mouse drag blocked.
      const nestedMid = dispatchSwipe(nested0, [[10, 10], [30, 10], [160, 10]]);
      const mouseMid = dispatchSwipe(main0, [[40, 12], [60, 12], [180, 12]], { pointerType: 'mouse' });

      // 3) LTR start short then long on primary <button.sw-main> surface.
      const ltrLongMid = dispatchSwipe(main0, [[40, 12], [58, 12], [150, 12], [250, 12]]);
      // Trailing synthetic click right after locked swipe must be suppressed.
      main0.click();
      const clicksAfterSwipe = mainClicks;
      // Plain tap (fresh pointerdown + pointerup) clicks normally.
      main0.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 12, pointerType: 'touch', clientX: 80, clientY: 20 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 12, pointerType: 'touch', clientX: 80, clientY: 20 }));
      main0.click();
      const clicksAfterTap = mainClicks;

      // 4) LTR end long (one_way) snaps back before onCommit.
      const oneWayMid = dispatchSwipe(main0, [[320, 12], [300, 12], [200, 12], [90, 12]]);

      // 5) Escape cancels mid-drag with 0 commit & 0 stuck transform.
      const commitsBeforeEsc = commits.length;
      dispatchSwipe(main0, [[40, 12], [58, 12], [160, 12]], {
        beforeUp: () => document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })),
      });
      const escCommitted = commits.length > commitsBeforeEsc;
      const escTfAfter = row0.querySelector('.sw-card').style.transform;

      // 6) RTL: dragging physically LEFT arms start & uses negative translate3d.
      document.documentElement.setAttribute('dir', 'rtl');
      const rtlMid = dispatchSwipe(main0, [[320, 12], [300, 12], [200, 12]]);
      document.documentElement.removeAttribute('dir');

      // 7) Reduced motion: skips translate3d and sets data-swipe-reduced="true".
      document.documentElement.setAttribute('data-motion', 'none');
      const redMid = dispatchSwipe(main0, [[40, 12], [58, 12], [160, 12]]);
      document.documentElement.removeAttribute('data-motion');

      // 8) Vertical drag yields to scroll & PTR (0 horizontal drift) and PTR triggers refresh.
      const commitsBeforeVert = commits.length;
      const vertMid = dispatchSwipe(main0, [[100, 10], [104, 30], [108, 140]]);
      const vertCommitted = commits.length > commitsBeforeVert;
      const r0 = main0.getBoundingClientRect();
      const mkTouch = (y) => new Touch({ identifier: 31, target: main0, clientX: r0.left + 100, clientY: r0.top + y });
      main0.dispatchEvent(new TouchEvent('touchstart', { bubbles: true, cancelable: true, touches: [mkTouch(10)], changedTouches: [mkTouch(10)] }));
      main0.dispatchEvent(new TouchEvent('touchmove', { bubbles: true, cancelable: true, touches: [mkTouch(26)], changedTouches: [mkTouch(26)] }));
      main0.dispatchEvent(new TouchEvent('touchmove', { bubbles: true, cancelable: true, touches: [mkTouch(110)], changedTouches: [mkTouch(110)] }));
      main0.dispatchEvent(new TouchEvent('touchend', { bubbles: true, cancelable: true, touches: [], changedTouches: [mkTouch(110)] }));
      await new Promise((r) => setTimeout(r, 10));

      // 9) Clearing rowSwipe = null tears down cleanly (0 commits on subsequent swipe).
      const commitsBeforeClear = commits.length;
      sc.rowSwipe = null;
      const afterClearMid = dispatchSwipe(main0, [[40, 12], [58, 12], [160, 12]]);
      const committedAfterClear = commits.length > commitsBeforeClear;

      const row0HAfter = Math.round(row0.getBoundingClientRect().height);
      const overflowPx = document.documentElement.scrollWidth - window.innerWidth;
      const unreadAfter = sc.unreadCount.peek();

      return {
        disMid, nestedMid, mouseMid, ltrLongMid, oneWayMid, rtlMid, redMid, vertMid, afterClearMid,
        clicksAfterSwipe, clicksAfterTap, escCommitted, escTfAfter, vertCommitted, refreshes,
        committedAfterClear, commits, row0HBefore, row0HAfter, overflowPx, unreadBefore, unreadAfter,
        adoptedCount: document.adoptedStyleSheets.length,
      };
    })()`);

    assert.equal(hits.some((h) => h.includes('swipe_helpers.js')), true, 'setting rowSwipe loads swipe_helpers.js');
    assert.equal((res['disMid'] as Record<string, unknown>)['swiping'], null);
    assert.equal((res['nestedMid'] as Record<string, unknown>)['swiping'], null);
    assert.equal((res['mouseMid'] as Record<string, unknown>)['swiping'], null);
    assert.equal((res['ltrLongMid'] as Record<string, unknown>)['tier'], 'long');
    assert.equal((res['ltrLongMid'] as Record<string, unknown>)['label'], 'Release to clear');
    assert.equal(res['clicksAfterSwipe'], 0);
    assert.equal(res['clicksAfterTap'], 1);
    assert.equal((res['oneWayMid'] as Record<string, unknown>)['tier'], 'long');
    assert.equal(res['escCommitted'], false);
    assert.equal(res['escTfAfter'], '');
    assert.equal((res['rtlMid'] as Record<string, unknown>)['side'], 'start');
    assert.match(String((res['rtlMid'] as Record<string, unknown>)['tf']), /^translate3d\(-\d+px, 0(?:px)?, 0(?:px)?\)$/);
    assert.equal((res['redMid'] as Record<string, unknown>)['reduced'], 'true');
    assert.equal((res['redMid'] as Record<string, unknown>)['tf'], '');
    assert.equal(res['vertCommitted'], false);
    assert.equal((res['vertMid'] as Record<string, unknown>)['swiping'], null);
    assert.equal(res['refreshes'], 1, 'vertical pull-down at top still triggers <imp-scroll> PTR');
    assert.equal(res['committedAfterClear'], false, 'rowSwipe = null disables swipes cleanly');
    assert.equal((res['afterClearMid'] as Record<string, unknown>)['swiping'], null);
    assert.equal(res['row0HAfter'], res['row0HBefore'], 'swipe rail must never shift row height');
    assert.ok(Number(res['overflowPx']) <= 1, `unexpected horizontal overflow: ${res['overflowPx']}px`);
    assert.equal(res['unreadAfter'], res['unreadBefore'], 'swipe rail must never bump unreadCount');
    assert.equal(res['adoptedCount'], 1);
    const commits = res['commits'] as Array<{ side: string; tier: string; id: string; resetTf: string }>;
    assert.deepEqual(
      commits.map((c) => [c.side, c.tier, c.id, c.resetTf]),
      [
        ['start', 'long', 'clear', ''],
        ['end', 'long', 'deny', ''],
        ['start', 'short', 'accept', ''],
        ['start', 'short', 'accept', ''],
      ],
    );

    // Also verify at 443x862 (owner viewport) in importmap-packed ESM mode.
    await cdp.setViewport(443, 862);
    await navigate('/packed');
    assert.equal(hits.some((h) => h.includes('chunk-components-extra')), false, 'cold packed / must not fetch extra chunk');

    const packedOk = await cdp.eval<{ committed: string[]; overflowPx: number }>(`(async () => {
      const stage = document.getElementById('stage');
      const sc = document.createElement('imp-scroll');
      const row = document.createElement('div');
      row.className = 'sw-row';
      const card = document.createElement('div');
      card.className = 'sw-card';
      card.textContent = 'Packed row';
      row.appendChild(card);
      sc.appendChild(row);
      stage.appendChild(sc);
      const committed = [];
      sc.rowSwipe = {
        rowSelector: '.sw-row',
        surfaceSelector: '.sw-card',
        resolveRow: () => ({ end: { short: { id: 'snooze', label: 'Snooze', tone: 'warn' } } }),
        onCommit: (d) => committed.push(d.action.id),
      };
      await new Promise((r) => setTimeout(r, 80));
      const r = card.getBoundingClientRect();
      card.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: r.left + 320, clientY: r.top + 12 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: r.left + 300, clientY: r.top + 12 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: r.left + 190, clientY: r.top + 12 }));
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 21, pointerType: 'touch', clientX: r.left + 190, clientY: r.top + 12 }));
      return { committed, overflowPx: document.documentElement.scrollWidth - window.innerWidth };
    })()`);

    assert.equal(hits.includes('/packed/chunk-components-extra.js'), true, 'packed <imp-scroll>.rowSwipe resolves via importmap extra chunk');
    assert.deepEqual(packedOk.committed, ['snooze']);
    assert.ok(packedOk.overflowPx <= 1);
    assert.deepEqual(cdp.errors, [], `unexpected browser console/runtime errors: ${cdp.errors.join('\n')}`);
  });
});
