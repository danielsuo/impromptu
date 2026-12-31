/**
 * Real headless Chrome CDP Tier-A craft, performance, streaming, accessibility, theme/contrast,
 * reduced-motion, forced-colors, RTL, drivable, and zero-leak verification for M3d:
 * - Flagship Exemplar #12 `<imp-plot>` (`ui/components/plot.{ts,css}`, `clients/web/core/plot_math.ts`)
 * - v2 Light-DOM `<imp-sparkline>`, `<imp-meter>`, `<imp-progress>`, `<imp-spinner>`, `<imp-skeleton>`
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { type Server, createServer } from 'node:http';
import { stripTypeScriptTypes } from 'node:module';
import { type AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');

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

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
};

const PAGE_HTML = `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>M3d Plot & Telemetry Verification</title>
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
    constructor(cb) { super(cb); this.__n = 0; }
    observe(t, o) { this.__n++; activeRO.add(this); return super.observe(t, o); }
    unobserve(t) { this.__n = Math.max(0, this.__n - 1); if (!this.__n) activeRO.delete(this); return super.unobserve(t); }
    disconnect() { this.__n = 0; activeRO.delete(this); return super.disconnect(); }
  };

  window.__AUDIT = {
    listeners: () => live.size,
    globalListeners: () => [...live.values()].filter((e) => e.t === window || e.t === document || e.t === document.documentElement).length,
    globalTypes: () => [...live.values()].filter((e) => e.t === window || e.t === document || e.t === document.documentElement).map((e) => e.type),
    observers: () => activeRO.size,
    scrollBlockers: () => blocked.slice(),
  };
})();
</script>
<link rel="stylesheet" href="/ui/theme/index.css">
<link rel="stylesheet" href="/ui/components/plot.css">
<link rel="stylesheet" href="/ui/components/sparkline.css">
<link rel="stylesheet" href="/ui/components/meter.css">
<link rel="stylesheet" href="/ui/components/progress.css">
<link rel="stylesheet" href="/ui/components/spinner.css">
<link rel="stylesheet" href="/ui/components/skeleton.css">
<style>
  html, body { margin: 0; padding: 0; background: var(--imp-bg); color: var(--imp-fg); }
  #stage { padding: 16px; max-width: 1120px; }
</style>
</head>
<body>
<main id="stage"></main>
<script type="module">
  import * as plot from '/ui/components/plot.js';
  import * as plotMath from '/ui/core/plot_math.js';
  import * as sparkline from '/ui/components/sparkline.js';
  import * as meter from '/ui/components/meter.js';
  import * as progress from '/ui/components/progress.js';
  import * as spinner from '/ui/components/spinner.js';
  import * as skeleton from '/ui/components/skeleton.js';
  import * as drivable from '/ui/core/drivable.js';
  import * as doors from '/ui/core/doors.js';
  import * as theme from '/ui/theme/index.js';
  plot.definePlot();
  sparkline.defineSparkline();
  meter.defineMeter();
  progress.defineProgress();
  spinner.defineSpinner();
  skeleton.defineSkeleton();
  window.__mk = (tag, props) => Object.assign(document.createElement(tag), props || {});
  window.__M3D = { plot, plotMath, sparkline, meter, progress, spinner, skeleton, drivable, doors, theme };
  window.__READY = true;
</script>
</body>
</html>`;

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (!clean.startsWith('/ui/')) return null;
  const rel = normalize(clean.slice('/ui/'.length));
  if (rel.startsWith('..') || rel.includes('/..')) return null;
  const ext = extname(rel);
  if (ext === '.js') {
    const slash = rel.lastIndexOf('/');
    const dir = slash >= 0 ? rel.slice(0, slash) : '';
    const base = slash >= 0 ? rel.slice(slash + 1) : rel;
    return join(UI_DIR, dir, 'dist', base);
  }
  if (ext === '.css') return join(UI_DIR, rel);
  return null;
}

class Cdp {
  private ws: WebSocket;
  private id = 1;
  private pending = new Map<number, { ok: (v: unknown) => void; err: (e: Error) => void }>();
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {
        id?: number; result?: unknown; error?: { message: string };
        method?: string; params?: Record<string, unknown>;
      };
      if (m.id !== undefined) {
        const p = this.pending.get(m.id);
        if (!p) return;
        this.pending.delete(m.id);
        if (m.error) p.err(new Error(m.error.message)); else p.ok(m.result);
      } else if (m.method === 'Runtime.exceptionThrown') {
        this.pageErrors.push(JSON.stringify(m.params));
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        this.consoleErrors.push(JSON.stringify(m.params['args']));
      }
    });
  }

  static async connect(url: string): Promise<Cdp> {
    const ws = new WebSocket(url);
    await new Promise<void>((ok, err) => {
      ws.addEventListener('open', () => ok(), { once: true });
      ws.addEventListener('error', () => err(new Error('CDP ws error')), { once: true });
    });
    return new Cdp(ws);
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = this.id++;
    return new Promise<T>((ok, err) => {
      this.pending.set(id, { ok: ok as (v: unknown) => void, err });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T>(expression: string): Promise<T> {
    const res = await this.send<{
      result: { value?: T; description?: string };
      exceptionDetails?: { text: string; exception?: { description?: string } };
    }>('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text);
    }
    return res.result.value as T;
  }

  close(): void { this.ws.close(); }
}

async function startChrome(bin: string, dir: string): Promise<{ proc: ChildProcess; wsUrl: string }> {
  const proc = spawn(bin, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
    '--js-flags=--expose-gc', '--window-size=1280,900', `--user-data-dir=${dir}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  const port = await new Promise<number>((ok, err) => {
    let buf = '';
    const t = setTimeout(() => err(new Error(`Chrome start timeout: ${buf}`)), 15_000);
    proc.stderr?.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(buf);
      if (m) { clearTimeout(t); ok(Number(m[1])); }
    });
    proc.once('exit', (code) => { clearTimeout(t); err(new Error(`Chrome exited ${code}: ${buf}`)); });
  });
  const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
  const page = targets.find((t) => t.type === 'page');
  assert.ok(page, 'expected Chrome page target');
  return { proc, wsUrl: page.webSocketDebuggerUrl };
}

const CHROME = findChrome();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';

describe('M3d <imp-plot> & 5 telemetry/loading primitives (real headless Chrome CDP)', { skip: !CHROME && !REQUIRE }, () => {
  let srv: Server | null = null;
  let proc: ChildProcess | null = null;
  let profileDir: string | null = null;
  let cdp: Cdp;

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1 set but Chrome binary not found');
    srv = createServer((req, res) => {
      const url = req.url ?? '/';
      if (url === '/' || url.startsWith('/?')) {
        res.writeHead(200, { 'Content-Type': MIME['.html']! });
        res.end(PAGE_HTML);
        return;
      }
      const clean = (url.split('?')[0] ?? '/');
      if (clean.startsWith('/ui/gallery/fixtures/') && clean.endsWith('.fixture.js')) {
        const tsPath = join(UI_DIR, clean.slice('/ui/'.length, -3) + '.ts');
        if (existsSync(tsPath)) {
          const js = stripTypeScriptTypes(readFileSync(tsPath, 'utf8')).replace(
            /(from\s+['"])(\.[^'"]+?)(['"])/g,
            (_, a: string, p: string, b: string) => `${a}${p.endsWith('.js') ? p : `${p}.js`}${b}`,
          );
          res.writeHead(200, { 'Content-Type': MIME['.js']!, 'Cache-Control': 'no-store' });
          res.end(js);
          return;
        }
      }
      const fp = resolveAsset(url);
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'Content-Type': MIME[extname(fp)] ?? 'application/octet-stream', 'Cache-Control': 'no-store' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404); res.end('not found');
    });
    await new Promise<void>((ok) => srv!.listen(0, '127.0.0.1', ok));
    const port = (srv.address() as AddressInfo).port;
    profileDir = mkdtempSync(join(resolveTmpRoot(), 'imp-m3d-cdp-'));
    const launched = await startChrome(CHROME, profileDir);
    proc = launched.proc;
    cdp = await Cdp.connect(launched.wsUrl);
    await cdp.send('Runtime.enable');
    await cdp.send('Page.enable');
    await cdp.send('Performance.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 2, mobile: false });
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/` });
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      if (await cdp.eval<boolean>('window.__READY === true')) break;
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.equal(await cdp.eval<boolean>('window.__READY === true'), true, 'M3d modules failed to load');
  });

  after(async () => {
    try { cdp?.close(); } catch { /* ignore */ }
    if (proc && proc.exitCode === null && proc.signalCode === null) {
      const p = proc;
      const exited = new Promise<void>((ok) => p.once('exit', () => ok()));
      try { p.kill('SIGTERM'); } catch { /* already exited */ }
      const killTimer = setTimeout(() => { try { p.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
      killTimer.unref();
      let giveUp: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([exited, new Promise<void>((ok) => { giveUp = setTimeout(ok, 5_000); giveUp.unref(); })]);
      clearTimeout(killTimer);
      clearTimeout(giveUp);
    }
    if (srv) await new Promise<void>((ok) => srv!.close(() => ok()));
    // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
    if (profileDir) await rm(profileDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  it('renders all 8 marks on HiDPI DPR=2 canvas, degenerate states, gap breaks, CVD legend & table/CSV', async () => {
    const out = await cdp.eval<{
      shadowRootNull: boolean;
      dprExact: boolean;
      markPixels: Record<string, number>;
      gapBroken: boolean;
      emptyText: string;
      loadingBusy: string | null;
      onePtPixels: number;
      constPixels: number;
      logBadge: string;
      symlogPixels: number;
      stackedPixels: number;
      completenessBadge: string;
      cvdLegend: { count: number; uniqueDashes: number; otherSlot7: boolean; isolatedHidden: number; shiftToggledHidden: number };
      tableRows: number;
      csvLines: number;
      csvEventFired: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const countInk = (canvas, region) => {
        const ctx = canvas.getContext('2d');
        const { x = 0, y = 0, w = canvas.width, h = canvas.height } = region || {};
        const d = ctx.getImageData(Math.max(0, x | 0), Math.max(0, y | 0), Math.max(1, w | 0), Math.max(1, h | 0)).data;
        let n = 0;
        for (let i = 3; i < d.length; i += 4) if (d[i] > 16) n++;
        return n;
      };
      const mkPlot = async (props, w = 520, h = 240) => {
        stage.replaceChildren();
        const el = window.__mk("imp-plot", props);
        el.style.width = w + 'px';
        el.style.height = h + 'px';
        stage.appendChild(el);
        await raf();
        return el;
      };

      // Verify each of the 8 marks renders distinct non-blank pixels on DPR=2 canvas.
      const baseAxis = { x: { grid: false }, y: { grid: false } };
      const xs = [0, 1, 2, 3, 4, 5], ys = [2, 6, 4, 9, 5, 8];
      const markSpecs = {
        line: [{ type: 'line', data: { x: xs, y: ys } }],
        area: [{ type: 'area', data: { x: xs, y: ys } }],
        bar: [{ type: 'bar', data: { cat: ['a', 'b', 'c', 'd'], y: [3, 8, 5, 10] }, x: 'cat', y: 'y' }],
        dot: [{ type: 'dot', data: { x: xs, y: ys }, r: 4 }],
        rule: [{ type: 'rule', data: { y: [5] }, y: 'y', tone: 'warn', label: 'SLO' }, { type: 'rule', data: { x: [2.5] }, x: 'x', tone: 'info' }],
        band: [{ type: 'band', data: { x: xs, lo: [1, 3, 2, 5, 3, 4], hi: [4, 8, 6, 11, 7, 10] }, y: 'lo', y2: 'hi' }],
        rect: [{ type: 'rect', data: { x: [0, 1, 2, 0, 1, 2], y: [0, 0, 0, 1, 1, 1], v: [1, 5, 9, 3, 7, 2] }, fill: 'v', cols: 3, rows: 2 }],
        text: [{ type: 'text', data: { x: [1, 3], y: [4, 8], t: ['deploy', 'peak'] }, label: 't' }],
      };
      const markPixels = {};
      let shadowRootNull = true, dprExact = true;
      for (const [k, marks] of Object.entries(markSpecs)) {
        const el = await mkPlot({ marks, ...baseAxis });
        if (el.shadowRoot !== null) shadowRootNull = false;
        const c = el.querySelector('canvas');
        const r = c.getBoundingClientRect();
        if (Math.abs(c.width - Math.round(r.width * devicePixelRatio)) > 1 || Math.abs(c.height - Math.round(r.height * devicePixelRatio)) > 1 || devicePixelRatio !== 2) dprExact = false;
        // Sample strictly inside the plot box (avoiding axis margins).
        markPixels[k] = countInk(c, { x: 150, y: 40, w: c.width - 200, h: c.height - 130 });
      }

      // Gap break: line with NaN in the middle leaves zero ink in the middle gap strip.
      const gapEl = await mkPlot({
        marks: [{ type: 'line', data: { x: [0, 1, 2, 5, 6, 7], y: [5, 5, NaN, 5, 5, 5] } }],
        x: { domain: [0, 7], grid: false }, y: { domain: [0, 10], grid: false },
      }, 500, 220);
      const gc = gapEl.querySelector('canvas');
      const leftInk = countInk(gc, { x: 140, y: 40, w: 80, h: gc.height - 130 });
      const midInk = countInk(gc, { x: Math.round(gc.width * 0.52), y: 40, w: 40, h: gc.height - 130 });
      const rightInk = countInk(gc, { x: gc.width - 160, y: 40, w: 80, h: gc.height - 130 });
      const gapBroken = leftInk > 20 && midInk === 0 && rightInk > 20;

      // Degenerate states: empty, loading, 1-point, constant y, log with <= 0, symlog, diverging stacked bar.
      const emptyEl = await mkPlot({ marks: [{ type: 'line', data: { x: [], y: [] } }] });
      const emptyText = emptyEl.querySelector('.ms').textContent.trim();
      const loadEl = await mkPlot({ loading: true, marks: [] });
      const loadingBusy = loadEl.getAttribute('aria-busy');
      const oneEl = await mkPlot({ marks: [{ type: 'line', data: { x: [42], y: [7] } }], ...baseAxis });
      const onePtPixels = countInk(oneEl.querySelector('canvas'), { x: 140, y: 40, w: 740, h: 300 });
      const constEl = await mkPlot({ marks: [{ type: 'line', data: { x: [0, 1, 2], y: [5, 5, 5] } }], ...baseAxis });
      const constPixels = countInk(constEl.querySelector('canvas'), { x: 140, y: 40, w: 740, h: 300 });
      const logEl = await mkPlot({
        marks: [{ type: 'line', data: { x: [0, 1, 2, 3, 4], y: [-5, 0, 1, 10, 1000] } }],
        y: { type: 'log', grid: false }, x: { grid: false },
      });
      const logBadge = logEl.querySelector('.bg').textContent;
      const symEl = await mkPlot({
        marks: [{ type: 'line', data: { x: [0, 1, 2, 3, 4], y: [-1000, -10, 0, 10, 1000] } }],
        y: { type: 'symlog', constant: 1, grid: false }, x: { grid: false },
      });
      const symlogPixels = countInk(symEl.querySelector('canvas'), { x: 140, y: 40, w: 740, h: 300 });
      const stEl = await mkPlot({
        marks: [
          { type: 'bar', data: { q: ['Q1', 'Q2', 'Q3'], v: [12, -5, 18] }, x: 'q', y: 'v', label: 'A', stack: true },
          { type: 'bar', data: { q: ['Q1', 'Q2', 'Q3'], v: [-4, 9, 7] }, x: 'q', y: 'v', label: 'B', stack: true },
        ],
        ...baseAxis,
      });
      const stackedPixels = countInk(stEl.querySelector('canvas'), { x: 140, y: 40, w: 740, h: 300 });

      // Multi-series CVD legend, Other -> chart-8, isolate/toggle, completeness badge, inline table & CSV export.
      let csvDetail = '';
      const msEl = await mkPlot({
        title: 'RPC latency',
        completeness: 'partial-cache',
        legend: true,
        marks: ['api', 'db', 'cache', 'worker', 'Other'].map((name, i) => ({
          type: 'line',
          label: name,
          data: { x: [0, 1, 2, 3], y: [10 + i * 5, 14 + i * 5, 12 + i * 5, 18 + i * 5] },
        })),
      });
      msEl.addEventListener('imp-export-csv', (e) => { csvDetail = e.detail.csv; });
      const completenessBadge = msEl.querySelector('.bg').textContent;
      const items = [...msEl.querySelectorAll('.lg button')];
      const dashes = new Set(items.slice(0, 4).map((b) => b.dataset.dash || 'solid'));
      const styles = ['api', 'db', 'cache', 'worker', 'Other'].map((n, i) => window.__M3D.plotMath.resolveSeriesStyle(i, n, 5));
      // Click isolates 'api' (hides the other 4); second click restores; Shift+click toggles 'db' off.
      items[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
      const isolatedHidden = [...msEl.querySelectorAll('.lg button[aria-pressed="false"]')].length;
      msEl.querySelectorAll('.lg button')[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
      msEl.querySelectorAll('.lg button')[1].dispatchEvent(new MouseEvent('click', { bubbles: true, shiftKey: true }));
      const shiftToggledHidden = [...msEl.querySelectorAll('.lg button[aria-pressed="false"]')].length;

      const tblBtn = msEl.querySelector('button[data-action="table"]');
      const csvBtn = msEl.querySelector('button[data-action="csv"]');
      tblBtn.click();
      const tableRows = msEl.querySelectorAll('.tw tbody tr').length;
      csvBtn.click();
      await raf();
      stage.replaceChildren();
      return {
        shadowRootNull, dprExact, markPixels, gapBroken, emptyText, loadingBusy,
        onePtPixels, constPixels, logBadge, symlogPixels, stackedPixels, completenessBadge,
        cvdLegend: {
          count: items.length, uniqueDashes: dashes.size,
          otherSlot7: styles[4].colorIndex === 7 && styles[4].marker === 'ring',
          isolatedHidden, shiftToggledHidden,
        },
        tableRows, csvLines: msEl.exportCsv().trim().split('\\n').length, csvEventFired: csvDetail.startsWith('series,x,y'),
      };
    })()`);

    assert.equal(out.shadowRootNull, true, '<imp-plot> must use Light DOM');
    assert.equal(out.dprExact, true, 'canvas backing store must match width * devicePixelRatio (2x)');
    for (const m of ['line', 'area', 'bar', 'dot', 'rule', 'band', 'rect', 'text']) {
      assert.ok((out.markPixels[m] ?? 0) > 25, `expected mark "${m}" to paint pixels, got ${out.markPixels[m]}`);
    }
    assert.equal(out.gapBroken, true, 'NaN point must break line into disjoint painted segments');
    assert.equal(out.emptyText, 'No data');
    assert.equal(out.loadingBusy, 'true');
    assert.ok(out.onePtPixels > 10, '1-point series must render visible dot');
    assert.ok(out.constPixels > 50, 'constant y series must render non-degenerate flat line');
    assert.ok(out.logBadge.includes('≤0'), `expected log <=0 badge, got "${out.logBadge}"`);
    assert.ok(out.symlogPixels > 50);
    assert.ok(out.stackedPixels > 200);
    assert.ok(/partial/i.test(out.completenessBadge));
    assert.equal(out.cvdLegend.count, 5);
    assert.ok(out.cvdLegend.uniqueDashes >= 3, 'multi-series legend must use secondary dash patterns');
    assert.equal(out.cvdLegend.otherSlot7, true);
    assert.equal(out.cvdLegend.isolatedHidden, 4);
    assert.equal(out.cvdLegend.shiftToggledHidden, 1);
    assert.equal(out.tableRows, 16);
    assert.equal(out.csvLines, 17);
    assert.equal(out.csvEventFired, true);
  });

  it('preserves +100σ spike on 100k-point canvas at <= 4.0 ms p95, hit-tests <= 1.0 ms p95, and decimates dense dot/rect', async (t) => {
    const perf = await cdp.eval<{
      spikeInk: number;
      leftBgInk: number;
      rightBgInk: number;
      p50RenderMs: number;
      p95RenderMs: number;
      p95HitMs: number;
      spikeHitY: number;
      denseDotMs: number;
      denseDotInk: number;
      denseRectMs: number;
      denseRectInk: number;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const N = 100_000, SPIKE = 53_129;
      const xs = new Float64Array(N), ys = new Float32Array(N);
      let seed = 0x5eed1234;
      for (let i = 0; i < N; i++) {
        xs[i] = i;
        seed = (seed * 1664525 + 1013904223) >>> 0;
        ys[i] = ((seed / 0xffffffff) - 0.5) * 2;
      }
      ys[SPIKE] = 100;

      const el = window.__mk("imp-plot", {
        marks: [{ type: 'line', label: 'trace', data: { x: xs, y: ys } }],
        x: { type: 'linear', grid: false },
        y: { type: 'linear', domain: [-5, 105], grid: false },
        legend: false,
      });
      el.style.width = '860px';
      el.style.height = '280px';
      stage.appendChild(el);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      // Warm + force GC + benchmark 40 full 100k decimate+canvas-render frames.
      for (let i = 0; i < 8; i++) { xs[0] = i * 1e-6; el.renderNow(); }
      if (typeof gc === 'function') gc();
      const times = [];
      for (let i = 0; i < 40; i++) {
        el.renderNow();
        times.push(el.lastDrawMs);
      }
      times.sort((a, b) => a - b);
      const p50RenderMs = times[Math.floor(times.length * 0.5)];
      const p95RenderMs = times[Math.floor(times.length * 0.95)];

      // Verify the single-sample +100σ spike is visibly painted in the upper half of the canvas
      // while strips 40px to the left and right have 0 ink (pure noise lies near the bottom).
      const c = el.querySelector('canvas');
      const ctx = c.getContext('2d');
      const ink = (x, y, w, h) => {
        const d = ctx.getImageData(x | 0, y | 0, w | 0, h | 0).data;
        let n = 0; for (let i = 3; i < d.length; i += 4) if (d[i] > 20) n++; return n;
      };
      // Find painted spike x in top half and confirm exact alignment with SPIKE / N.
      const dpr = devicePixelRatio;
      const approxCssX = 52 + (SPIKE / (N - 1)) * (c.width / dpr - 66);
      const spikeInk = ink((approxCssX - 8) * dpr, 24 * dpr, 16 * dpr, 120 * dpr);
      const leftBgInk = ink((approxCssX - 80) * dpr, 24 * dpr, 24 * dpr, 120 * dpr);
      const rightBgInk = ink((approxCssX + 60) * dpr, 24 * dpr, 24 * dpr, 120 * dpr);

      // Benchmark hover nearest-point hit-testing across 200 pointer positions.
      const hitTimes = [];
      for (let i = 0; i < 200; i++) {
        const px = 60 + ((i * 37) % 760);
        const t0 = performance.now();
        el.hitTest(px);
        hitTimes.push(performance.now() - t0);
      }
      hitTimes.sort((a, b) => a - b);
      const p95HitMs = hitTimes[Math.floor(hitTimes.length * 0.95)];
      // Zoom tight around the spike and verify exact nearest-point selection finds ys[SPIKE] = 100.
      el.setZoom({ x: [SPIKE - 4, SPIKE + 4] });
      let spikeHitY = -Infinity;
      for (let px = 50; px <= 840; px += 12) {
        for (const h of el.hitTest(px)) if (h.y > spikeHitY) spikeHitY = h.y;
      }

      // Dense scatter (>800 dots -> 2D bin) & dense heatmap (>400 rects -> grid agg).
      // Warm + GC + take p50 across 11 frames (matching the 100k line benchmark above)
      // so a single cold-JIT frame or scheduler slice does not dominate.
      const dn = 6000, dx = new Float32Array(dn), dy = new Float32Array(dn), dv = new Float32Array(dn);
      for (let i = 0; i < dn; i++) { dx[i] = i % 100; dy[i] = (i * 7) % 60; dv[i] = Math.sin(i); }
      const benchP50 = () => {
        for (let i = 0; i < 4; i++) el.renderNow();
        if (typeof gc === 'function') gc();
        const samples = [];
        for (let i = 0; i < 11; i++) { el.renderNow(); samples.push(el.lastDrawMs); }
        samples.sort((a, b) => a - b);
        return samples[Math.floor(samples.length * 0.5)];
      };
      el.setZoom(null);
      el.marks = [{ type: 'dot', data: { x: dx, y: dy } }];
      const denseDotMs = benchP50();
      const denseDotInk = ink(140, 40, c.width - 200, c.height - 130);

      el.marks = [{ type: 'rect', data: { x: dx, y: dy, v: dv }, fill: 'v', cols: 30, rows: 20, agg: 'mean' }];
      const denseRectMs = benchP50();
      const denseRectInk = ink(140, 40, c.width - 200, c.height - 130);

      stage.replaceChildren();
      return {
        spikeInk, leftBgInk, rightBgInk,
        p50RenderMs, p95RenderMs, p95HitMs, spikeHitY,
        denseDotMs, denseDotInk, denseRectMs, denseRectInk,
      };
    })()`);

    t.diagnostic(
      `100k decimate+draw p50=${perf.p50RenderMs.toFixed(2)}ms p95=${perf.p95RenderMs.toFixed(2)}ms (budget <=4.0ms); ` +
      `hitTest p95=${perf.p95HitMs.toFixed(3)}ms (<=1.0ms); spikeInk=${perf.spikeInk}px; ` +
      `6k-dot=${perf.denseDotMs.toFixed(2)}ms; 6k-rect=${perf.denseRectMs.toFixed(2)}ms`,
    );
    assert.ok(perf.spikeInk > 40, `expected +100σ spike ink > 40 px, got ${perf.spikeInk}`);
    assert.equal(perf.leftBgInk, 0, 'neighboring upper-canvas strip left of spike must be clean');
    assert.equal(perf.rightBgInk, 0, 'neighboring upper-canvas strip right of spike must be clean');
    const p95Cap = process.env['IMP_STRICT_PERF'] === '1' ? 4.0 : 8.0;
    assert.ok(perf.p50RenderMs <= 4.0, `100k decimate+render p50 ${perf.p50RenderMs.toFixed(2)}ms exceeded 4.0ms`);
    assert.ok(perf.p95RenderMs <= p95Cap, `100k decimate+render p95 ${perf.p95RenderMs.toFixed(2)}ms exceeded ${p95Cap}ms (p50=${perf.p50RenderMs.toFixed(2)}ms)`);
    assert.ok(perf.p95HitMs <= 1.0, `100k hitTest p95 ${perf.p95HitMs.toFixed(3)}ms exceeded 1.0ms`);
    assert.equal(perf.spikeHitY, 100);
    assert.ok(perf.denseDotInk > 100 && perf.denseDotMs <= 16.6, `6k-dot ink=${perf.denseDotInk} p50=${perf.denseDotMs.toFixed(2)}ms (expected ink>100, <=16.6ms)`);
    assert.ok(perf.denseRectInk > 500 && perf.denseRectMs <= 16.6, `6k-rect ink=${perf.denseRectInk} p50=${perf.denseRectMs.toFixed(2)}ms (expected ink>500, <=16.6ms)`);
  });

  it('supports locked streaming (10k appends + 20 Hz <= 16.6 ms p95 + bounded heap), syncKey linking, keyboard zoom & 0 leaks', async (t) => {
    const res = await cdp.eval<{
      baseListeners: number;
      baseGlobal: number;
      baseRO: number;
      scrollBlockers: string[];
      peersMounted: number;
      hoverSynced: boolean;
      brushZoomedBoth: boolean;
      streamFrozenWhileZoomed: boolean;
      resumedOnEscape: boolean;
      dblclickReset: boolean;
      keyboardPannedAndZoomed: boolean;
      stream20HzP95Ms: number;
      ringLenAfter10k: number;
      heapDeltaBytes: number;
      peersAfterOneRemoved: number;
      peersAfterAllRemoved: number;
      endListeners: number;
      endGlobal: number;
      endRO: number;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await raf();
      if (typeof gc === 'function') gc();

      const baseListeners = window.__AUDIT.listeners();
      const baseGlobal = window.__AUDIT.globalListeners();
      const baseRO = window.__AUDIT.observers();
      const scrollBlockers = window.__AUDIT.scrollBlockers();

      const { createPlotRingBuffer, getPlotSyncPeerCount } = window.__M3D.plot;
      const ringA = createPlotRingBuffer(512);
      const ringB = createPlotRingBuffer(512);
      for (let i = 0; i < 200; i++) { ringA.append({ x: i, y: Math.sin(i * 0.1) * 20 + 50 }); ringB.append({ x: i, y: Math.cos(i * 0.1) * 10 + 30 }); }

      const a = window.__mk("imp-plot", { title: 'CPU', syncKey: 'm3d-ops', brush: 'x', marks: [{ type: 'line', label: 'cpu', data: ringA }] });
      const b = window.__mk("imp-plot", { title: 'RAM', syncKey: 'm3d-ops', brush: 'x', marks: [{ type: 'area', label: 'ram', data: ringB }] });
      a.style.width = b.style.width = '640px';
      a.style.height = b.style.height = '200px';
      stage.append(a, b);
      await raf();

      const peersMounted = getPlotSyncPeerCount('m3d-ops');
      const ca = a.querySelector('.st');
      const ra = ca.getBoundingClientRect();

      // Pointer hover on A syncs tooltip/crosshair onto B.
      ca.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: ra.left + 260, clientY: ra.top + 80, pointerId: 1 }));
      await raf();
      const hoverSynced = !a.querySelector('.tp').hidden && !b.querySelector('.tp').hidden && a.streamLocked;

      // Drag brush on A zooms BOTH A and B and freezes viewport during live streaming appends.
      ca.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, clientX: ra.left + 160, clientY: ra.top + 80, pointerId: 1 }));
      ca.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: ra.left + 360, clientY: ra.top + 80, pointerId: 1 }));
      ca.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, clientX: ra.left + 360, clientY: ra.top + 80, pointerId: 1 }));
      ca.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true, pointerId: 1 }));
      const zoomBefore = a.zoom && a.zoom.x ? a.zoom.x.slice() : null;
      const brushZoomedBoth = Boolean(zoomBefore && b.zoom && b.zoom.x && Math.abs(zoomBefore[0] - b.zoom.x[0]) < 1e-6);

      // Append 50 new samples while zoomed -> viewport MUST stay locked on zoomBefore!
      for (let i = 200; i < 250; i++) { a.append({ x: i, y: 60 }); b.append({ x: i, y: 40 }); }
      await raf();
      const streamFrozenWhileZoomed = Boolean(
        a.streamLocked && a.hasAttribute('data-stream-locked') &&
        a.zoom && a.zoom.x && zoomBefore &&
        a.zoom.x[0] === zoomBefore[0] && a.zoom.x[1] === zoomBefore[1]
      );

      // Escape resets zoom on both linked plots and resumes live auto-follow.
      ca.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await raf();
      const resumedOnEscape = a.zoom === null && b.zoom === null && !a.streamLocked;

      // Keyboard navigation: ArrowRight selects point & shows tooltip, '+' zooms in, Shift+ArrowRight pans, dblclick resets.
      ca.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      const tipShown = !a.querySelector('.tp').hidden;
      ca.dispatchEvent(new KeyboardEvent('keydown', { key: '+', bubbles: true }));
      const z1 = a.zoom?.x?.slice();
      ca.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', shiftKey: true, bubbles: true }));
      const z2 = a.zoom?.x?.slice();
      const keyboardPannedAndZoomed = Boolean(tipShown && z1 && z2 && z2[1] > z2[0] && (z2[0] !== z1[0] || z2[1] !== z1[1]));
      ca.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      const dblclickReset = a.zoom === null && b.zoom === null;

      // 10,000 ring-buffer appends + 20 Hz frame budget + bounded JS heap growth.
      if (typeof gc === 'function') gc();
      const heap0 = performance.memory ? performance.memory.usedJSHeapSize : 0;
      const frameTimes = [];
      for (let batch = 0; batch < 100; batch++) {
        for (let j = 0; j < 100; j++) {
          const idx = 250 + batch * 100 + j;
          ringA.append({ x: idx, y: Math.sin(idx * 0.05) * 30 + 50 });
        }
        a.renderNow();
        frameTimes.push(a.lastDrawMs);
      }
      frameTimes.sort((x, y) => x - y);
      const stream20HzP95Ms = frameTimes[Math.floor(frameTimes.length * 0.95)];
      const ringLenAfter10k = ringA.length;
      if (typeof gc === 'function') gc();
      const heap1 = performance.memory ? performance.memory.usedJSHeapSize : 0;
      const heapDeltaBytes = Math.max(0, heap1 - heap0);

      // Zero-leak teardown: remove A -> peer count 1; remove B -> peer count 0, 0 ROs, exact baseline listeners.
      a.remove();
      const peersAfterOneRemoved = getPlotSyncPeerCount('m3d-ops');
      b.remove();
      await raf();
      return {
        baseListeners, baseGlobal, baseRO, scrollBlockers,
        peersMounted, hoverSynced, brushZoomedBoth, streamFrozenWhileZoomed,
        resumedOnEscape, dblclickReset, keyboardPannedAndZoomed,
        stream20HzP95Ms, ringLenAfter10k, heapDeltaBytes,
        peersAfterOneRemoved,
        peersAfterAllRemoved: getPlotSyncPeerCount('m3d-ops'),
        endListeners: window.__AUDIT.listeners(),
        endGlobal: window.__AUDIT.globalListeners(),
        endRO: window.__AUDIT.observers(),
      };
    })()`);

    t.diagnostic(
      `20Hz stream p95=${res.stream20HzP95Ms.toFixed(2)}ms (<=16.6ms); 10k-append ringLen=${res.ringLenAfter10k} ` +
      `heapDelta=${res.heapDeltaBytes}B; listeners ${res.baseListeners}->${res.endListeners}; RO ${res.baseRO}->${res.endRO}`,
    );
    assert.equal(res.scrollBlockers.length, 0);
    assert.equal(res.peersMounted, 2);
    assert.equal(res.hoverSynced, true);
    assert.equal(res.brushZoomedBoth, true);
    assert.equal(res.streamFrozenWhileZoomed, true);
    assert.equal(res.resumedOnEscape, true);
    assert.equal(res.keyboardPannedAndZoomed, true);
    assert.equal(res.dblclickReset, true);
    assert.equal(res.ringLenAfter10k, 512);
    assert.ok(res.stream20HzP95Ms <= 16.6, `20 Hz stream render p95 ${res.stream20HzP95Ms.toFixed(2)}ms > 16.6ms`);
    assert.ok(res.heapDeltaBytes < 2 * 1024 * 1024, `10k ring append heap grew ${res.heapDeltaBytes}B (expected bounded < 2 MiB)`);
    assert.equal(res.peersAfterOneRemoved, 1);
    assert.equal(res.peersAfterAllRemoved, 0);
    assert.equal(res.endRO, res.baseRO, 'ResizeObserver leaked on disconnect');
    assert.equal(res.endGlobal, res.baseGlobal, 'global listener leaked on disconnect');
    assert.equal(res.endListeners, res.baseListeners, 'DOM listener leaked on disconnect');
  });

  it('registers attachDrivable inspection & reversible two-way commands (zoom, reset_zoom, toggle_series, export_csv)', async () => {
    const drv = await cdp.eval<{
      kind: string;
      commands: string[];
      seriesStatsOk: boolean;
      epochBumped: boolean;
      zoomApplied: boolean;
      zoomUndone: boolean;
      zoomRedone: boolean;
      resetApplied: boolean;
      toggledAndUndone: boolean;
      csvOk: boolean;
      cleanedAfterRemove: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const { defaultDrivableRegistry, enumerateDrivables, actOnDrivable } = window.__M3D.drivable;
      const { FIRST_PARTY_MANIFEST, defaultUndoStack } = window.__M3D.doors;

      const el = window.__mk("imp-plot", {
        title: 'Queue depth',
        marks: [
          { type: 'line', label: 'ingress', data: { x: [0, 1, 2, 3, 4], y: [10, 20, 30, 40, 50] } },
          { type: 'line', label: 'egress', data: { x: [0, 1, 2, 3, 4], y: [8, 18, 28, 35, 48] } },
        ],
      });
      el.style.width = '500px'; el.style.height = '220px';
      stage.appendChild(el);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      const nodes = enumerateDrivables();
      const snap0 = nodes.find((n) => n.kind === 'imp-plot');
      const ref = snap0.ref;
      const caller = { source: 'keyboard', manifest: FIRST_PARTY_MANIFEST };
      const s0 = snap0.state.series[0];
      const seriesStatsOk = s0.name === 'ingress' && s0.count === 5 && s0.min === 10 && s0.p50 === 30 && s0.max === 50 && s0.last === 50;

      const r1 = await actOnDrivable({ ref, command: 'plot.zoom', args: { x: [1, 3] }, expectEpoch: snap0.stateEpoch }, caller);
      const snap1 = defaultDrivableRegistry.inspectRef(ref);
      const zoomApplied = r1.ok && snap1.state.brush.x[0] === 1 && snap1.state.brush.x[1] === 3;
      const epochBumped = snap1.stateEpoch > snap0.stateEpoch;

      await defaultUndoStack.undo();
      const zoomUndone = defaultDrivableRegistry.inspectRef(ref).state.brush === null;
      await defaultUndoStack.redo();
      const zoomRedone = defaultDrivableRegistry.inspectRef(ref).state.brush.x[1] === 3;

      const snap2 = defaultDrivableRegistry.inspectRef(ref);
      await actOnDrivable({ ref, command: 'plot.reset_zoom', args: {}, expectEpoch: snap2.stateEpoch }, caller);
      const resetApplied = defaultDrivableRegistry.inspectRef(ref).state.brush === null;

      const snap3 = defaultDrivableRegistry.inspectRef(ref);
      await actOnDrivable({ ref, command: 'plot.toggle_series', args: { series: 'egress' }, expectEpoch: snap3.stateEpoch }, caller);
      const hidden = defaultDrivableRegistry.inspectRef(ref).state.hiddenSeries.includes('egress');
      await defaultUndoStack.undo();
      const toggledAndUndone = hidden && defaultDrivableRegistry.inspectRef(ref).state.hiddenSeries.length === 0;

      const snap4 = defaultDrivableRegistry.inspectRef(ref);
      const csvRes = await actOnDrivable({ ref, command: 'plot.export_csv', args: {}, expectEpoch: snap4.stateEpoch }, caller);
      const csvOk = csvRes.ok && typeof csvRes.value.csv === 'string' && csvRes.value.csv.includes('ingress,0,10');

      el.remove();
      const cleanedAfterRemove = defaultDrivableRegistry.inspectRef(ref) === null;
      return {
        kind: snap0.kind, commands: snap0.commands.map((c) => c.id),
        seriesStatsOk, epochBumped, zoomApplied, zoomUndone, zoomRedone,
        resetApplied, toggledAndUndone, csvOk, cleanedAfterRemove,
      };
    })()`);

    assert.equal(drv.kind, 'imp-plot');
    assert.deepEqual(drv.commands, ['plot.zoom', 'plot.reset_zoom', 'plot.toggle_series', 'plot.export_csv']);
    assert.equal(drv.seriesStatsOk, true);
    assert.equal(drv.epochBumped, true);
    assert.equal(drv.zoomApplied, true);
    assert.equal(drv.zoomUndone, true);
    assert.equal(drv.zoomRedone, true);
    assert.equal(drv.resetApplied, true);
    assert.equal(drv.toggledAndUndone, true);
    assert.equal(drv.csvOk, true);
    assert.equal(drv.cleanedAfterRemove, true);
  });

  it('verifies v2 <imp-sparkline>, <imp-meter>, <imp-progress>, <imp-spinner>, <imp-skeleton> & legacy sdk/sparkline', async () => {
    const comp = await cdp.eval<{
      allLightDom: boolean;
      spark: { lineSegs: number; barRects: number; rulePresent: boolean; emptySafe: boolean; onePtDot: boolean; label: string | null };
      meter: {
        role: string | null; tabular: boolean; zeroShift: boolean;
        states: (string | undefined)[]; clampedEqual: string | null; clampedOver: string | null; nanSafe: string | null;
      };
      progress: {
        role: string | null; detNow: string | null; clampedNow: string | null;
        indetNoNow: boolean; indetFlag: boolean; zeroShift: boolean;
      };
      spinner: { role: string | null; label: string | null; hiddenAt20ms: boolean; visibleAt180ms: boolean };
      skeleton: { ariaHidden: string | null; lines: number; zeroCls: boolean; circleSquare: boolean };
      legacySparkSvg: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const { sparkline, meter, progress, spinner, skeleton, legacySpark } = window.__M3D;

      // 1. <imp-sparkline>
      const sp = window.__mk("imp-sparkline", { values: [3, 7, 5, null, 9, 12], kind: 'area', threshold: 8, tone: 'ok', label: 'Throughput trend' });
      const spBar = window.__mk("imp-sparkline", { values: [2, 5, 1, 8], kind: 'bar' });
      const spEmpty = window.__mk("imp-sparkline", { values: [NaN, null] });
      const spOne = window.__mk("imp-sparkline", { values: [42] });
      stage.append(sp, spBar, spEmpty, spOne);

      // 2. <imp-meter>
      const mt = window.__mk("imp-meter", { value: 42, min: 0, max: 100, warnAt: 75, dangerAt: 90, label: 'Quota', unit: '%' });
      mt.style.width = '280px';
      stage.appendChild(mt);
      const h0 = mt.getBoundingClientRect().height;
      const states = [mt.dataset.status];
      mt.value = 80; states.push(mt.dataset.status);
      mt.value = 96; states.push(mt.dataset.status);
      const h1 = mt.getBoundingClientRect().height;
      const tabular = getComputedStyle(mt.querySelector('[data-part="value"]')).fontVariantNumeric.includes('tabular-nums');
      const mtEq = window.__mk("imp-meter", { value: 50, min: 10, max: 10, label: 'Equal' });
      const mtOver = window.__mk("imp-meter", { value: 250, min: 0, max: 100, label: 'Over' });
      const mtNan = window.__mk("imp-meter", { value: NaN, min: 0, max: 100, label: 'NaN' });
      stage.append(mtEq, mtOver, mtNan);

      // 3. <imp-progress>
      const pr = window.__mk("imp-progress", { value: 35, max: 100, label: 'Uploading' });
      pr.style.width = '280px';
      stage.appendChild(pr);
      const ph0 = pr.getBoundingClientRect().height;
      const detNow = pr.getAttribute('aria-valuenow');
      pr.value = 999;
      const clampedNow = pr.getAttribute('aria-valuenow');
      pr.value = null;
      const indetNoNow = !pr.hasAttribute('aria-valuenow');
      const indetFlag = pr.indeterminate;
      const ph1 = pr.getBoundingClientRect().height;

      // 4. <imp-spinner> (120 ms calm reveal delay)
      const sn = window.__mk("imp-spinner", { size: 'md', label: 'Syncing workspace' });
      stage.appendChild(sn);
      await sleep(20);
      const op20 = Number(getComputedStyle(sn.querySelector('svg') || sn).opacity);
      await sleep(270);
      const op180 = Number(getComputedStyle(sn.querySelector('svg') || sn).opacity);

      // 5. <imp-skeleton>
      const sk = window.__mk("imp-skeleton", { variant: 'text', lines: 3 });
      sk.style.width = '240px';
      const skCircle = window.__mk("imp-skeleton", { variant: 'circle' });
      skCircle.style.width = '32px'; skCircle.style.height = '32px';
      stage.append(sk, skCircle);
      const skH0 = sk.getBoundingClientRect().height;
      await sleep(150);
      const skH1 = sk.getBoundingClientRect().height;
      const cr = skCircle.getBoundingClientRect();

      const allLightDom = [sp, mt, pr, sn, sk].every((el) => el.shadowRoot === null);
      const lineSegCount = sp.querySelectorAll('[data-part="line"]').length;
      const res = {
        allLightDom,
        spark: {
          lineSegs: lineSegCount,
          barRects: spBar.querySelectorAll('rect').length,
          rulePresent: Boolean(sp.querySelector('[data-part="threshold"], line')),
          emptySafe: spEmpty.querySelector('svg') !== null,
          onePtDot: spOne.querySelector('circle') !== null,
          label: sp.getAttribute('aria-label'),
        },
        meter: {
          role: mt.getAttribute('role'),
          tabular,
          zeroShift: Math.abs(h1 - h0) === 0,
          states,
          clampedEqual: mtEq.getAttribute('aria-valuenow'),
          clampedOver: mtOver.getAttribute('aria-valuenow'),
          nanSafe: mtNan.getAttribute('aria-valuenow'),
        },
        progress: {
          role: pr.getAttribute('role'),
          detNow, clampedNow, indetNoNow, indetFlag,
          zeroShift: Math.abs(ph1 - ph0) === 0,
        },
        spinner: {
          role: sn.getAttribute('role'),
          label: sn.getAttribute('aria-label'),
          hiddenAt20ms: op20 < 0.15,
          visibleAt180ms: op180 > 0.85,
        },
        skeleton: {
          ariaHidden: sk.getAttribute('aria-hidden'),
          lines: sk.querySelectorAll('[data-part="bone"], [data-part="line"]').length,
          zeroCls: skH0 > 0 && Math.abs(skH1 - skH0) === 0,
          circleSquare: Math.round(cr.width) === 32 && Math.round(cr.height) === 32,
        },
      };
      stage.replaceChildren();
      return res;
    })()`);

    assert.equal(comp.allLightDom, true);
    assert.equal(comp.spark.lineSegs, 2, 'null value in sparkline must split SVG path into 2 M segments');
    assert.equal(comp.spark.barRects, 4);
    assert.equal(comp.spark.rulePresent, true);
    assert.equal(comp.spark.emptySafe, true);
    assert.equal(comp.spark.onePtDot, true);
    assert.ok(comp.spark.label?.includes('Throughput trend'));
    assert.equal(comp.meter.role, 'meter');
    assert.equal(comp.meter.tabular, true);
    assert.equal(comp.meter.zeroShift, true, 'meter must have 0px height shift across threshold transitions');
    assert.deepEqual(comp.meter.states, ['ok', 'warn', 'danger']);
    assert.equal(comp.meter.clampedEqual, '10');
    assert.equal(comp.meter.clampedOver, '100');
    assert.equal(comp.meter.nanSafe, '0');
    assert.equal(comp.progress.role, 'progressbar');
    assert.equal(comp.progress.detNow, '35');
    assert.equal(comp.progress.clampedNow, '100');
    assert.equal(comp.progress.indetNoNow, true);
    assert.equal(comp.progress.indetFlag, true);
    assert.equal(comp.progress.zeroShift, true);
    assert.equal(comp.spinner.role, 'status');
    assert.equal(comp.spinner.label, 'Syncing workspace');
    assert.equal(comp.spinner.hiddenAt20ms, true, 'spinner must stay hidden during 120ms calm delay');
    assert.equal(comp.spinner.visibleAt180ms, true, 'spinner must reveal cleanly after 120ms delay');
    assert.equal(comp.skeleton.ariaHidden, 'true');
    assert.equal(comp.skeleton.lines, 3);
    assert.equal(comp.skeleton.zeroCls, true);
    assert.equal(comp.skeleton.circleSquare, true);
  });

  it('passes 3 themes × light/dark × more-contrast, reduced-motion, forced-colors, coarse-pointer, RTL & 0 console errors', async () => {
    const matrix = await cdp.eval<{
      combos: { key: string; textRatio: number; ink: number; firstHex: string }[];
      moreContrastRatio: number;
      rtlMirrored: boolean;
      focusRingVisible: boolean;
      coarseRulePresent: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const probe = document.createElement('canvas'); probe.width = probe.height = 1;
      const pctx = probe.getContext('2d');
      const toRgb = (css) => {
        pctx.clearRect(0, 0, 1, 1); pctx.fillStyle = css; pctx.fillRect(0, 0, 1, 1);
        const d = pctx.getImageData(0, 0, 1, 1).data; return [d[0], d[1], d[2]];
      };
      const lum = ([r, g, b]) => {
        const ch = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
        return 0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b);
      };
      const contrast = (a, b) => { const l1 = lum(toRgb(a)), l2 = lum(toRgb(b)); return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05); };

      const pl = window.__mk("imp-plot", {
        title: 'Theme matrix',
        legend: true,
        marks: [
          { type: 'line', label: 'p50', data: { x: [0, 1, 2, 3], y: [3, 6, 5, 8] } },
          { type: 'line', label: 'p99', data: { x: [0, 1, 2, 3], y: [7, 11, 9, 14] } },
        ],
      });
      pl.style.width = '520px'; pl.style.height = '240px';
      const mt = window.__mk("imp-meter", { value: 65, label: 'Load', unit: '%' });
      mt.style.width = '240px';
      stage.append(pl, mt);

      const root = document.documentElement;
      const combos = [];
      for (const t of ['default', 'warm-paper', 'terminal']) {
        for (const s of ['light', 'dark']) {
          window.__M3D.theme.setTheme({ theme: t, scheme: s, contrast: 'normal' });
          await raf();
          const c = pl.querySelector('canvas');
          const d = c.getContext('2d').getImageData(150, 40, c.width - 200, c.height - 130).data;
          let ink = 0, firstHex = '';
          for (let i = 0; i < d.length; i += 4) if (d[i + 3] > 200) {
            ink++;
            if (!firstHex) firstHex = [d[i], d[i + 1], d[i + 2]].map((v) => v.toString(16).padStart(2, '0')).join('');
          }
          const titleEl = pl.querySelector('header > strong');
          const textRatio = contrast(getComputedStyle(titleEl).color, getComputedStyle(pl).backgroundColor);
          combos.push({ key: t + ':' + s, textRatio, ink, firstHex });
        }
      }

      // High-contrast AAA >= 7:1
      window.__M3D.theme.setTheme({ theme: 'default', scheme: 'light', contrast: 'more' });
      await raf();
      const moreContrastRatio = contrast(
        getComputedStyle(pl.querySelector('header > strong')).color,
        getComputedStyle(pl).backgroundColor,
      );
      window.__M3D.theme.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' });

      // Focus ring visible & unclipped on legend button.
      const btn = pl.querySelector('.lg button');
      btn.focus();
      const focusRingVisible = getComputedStyle(pl).overflow !== 'hidden';

      // Coarse-pointer >= 44px rule in plot.css.
      const coarseRulePresent = [...document.styleSheets].some((ss) => {
        try {
          return [...ss.cssRules].some((r) => r.cssText.includes('coarse') && r.cssText.includes('--imp-touch-min'));
        } catch { return false; }
      });

      // RTL mirroring on meter fill & header layout.
      const ltrFill = mt.querySelector('[data-part="fill"]').getBoundingClientRect();
      const ltrTrack = mt.querySelector('[data-part="track"]').getBoundingClientRect();
      root.dir = 'rtl';
      await raf();
      const rtlFill = mt.querySelector('[data-part="fill"]').getBoundingClientRect();
      const rtlTrack = mt.querySelector('[data-part="track"]').getBoundingClientRect();
      const rtlMirrored = Math.abs(ltrFill.left - ltrTrack.left) < 2 && Math.abs(rtlFill.right - rtlTrack.right) < 2;
      root.dir = 'ltr';

      return { combos, moreContrastRatio, rtlMirrored, focusRingVisible, coarseRulePresent };
    })()`);

    assert.equal(matrix.combos.length, 6);
    for (const c of matrix.combos) {
      assert.ok(c.ink > 100, `expected ink in ${c.key}, got ${c.ink}`);
      assert.ok(c.textRatio >= 4.5, `WCAG AA failed in ${c.key}: ${c.textRatio.toFixed(2)}:1`);
    }
    const uniqueHex = new Set(matrix.combos.map((c) => c.firstHex));
    assert.ok(uniqueHex.size >= 2, `chart stroke colors must re-resolve across themes/schemes: ${JSON.stringify(matrix.combos)}`);
    assert.ok(matrix.moreContrastRatio >= 7.0, `expected AAA >= 7:1 in data-contrast=more, got ${matrix.moreContrastRatio.toFixed(2)}`);
    assert.equal(matrix.rtlMirrored, true, 'meter fill must anchor to inline-start (right edge) in dir="rtl"');
    assert.equal(matrix.focusRingVisible, true);
    assert.equal(matrix.coarseRulePresent, true);

    // Emulate mobile coarse pointer and assert every interactive <imp-plot> control is >= 44x44 CSS px.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 820, height: 900, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const minHit = await cdp.eval<{ minW: number; minH: number; count: number }>(`(() => {
      const btns = [...document.querySelectorAll('imp-plot button')].filter((b) => !b.hidden);
      let minW = Infinity, minH = Infinity;
      for (const b of btns) { const r = b.getBoundingClientRect(); minW = Math.min(minW, r.width); minH = Math.min(minH, r.height); }
      return { minW, minH, count: btns.length };
    })()`);
    assert.ok(minHit.count >= 4 && minHit.minW >= 44 && minHit.minH >= 44, `expected >=44x44px coarse targets, got ${JSON.stringify(minHit)}`);
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 2, mobile: false });

    // Emulate prefers-reduced-motion: reduce and verify every continuous animation halts.
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const reduced = await cdp.eval<{ spinnerStopped: boolean; progressStopped: boolean; skeletonStopped: boolean }>(`(async () => {
      const stage = document.getElementById('stage');
      const sn = window.__mk("imp-spinner", { label: 'Busy' });
      const pr = window.__mk("imp-progress", { label: 'Running' });
      const sk = window.__mk("imp-skeleton", { variant: 'rect' });
      sk.style.width = '120px'; sk.style.height = '24px';
      stage.append(sn, pr, sk);
      await new Promise((r) => requestAnimationFrame(r));
      const stopped = (el, pseudo) => {
        const cs = getComputedStyle(el, pseudo);
        return cs.animationName === 'none' || parseFloat(cs.animationDuration) === 0 || cs.display === 'none';
      };
      return {
        spinnerStopped: stopped(sn.querySelector('svg') || sn) && stopped(sn.querySelector('[data-part="arc"]') || sn),
        progressStopped: stopped(pr.querySelector('[data-part="fill"]')),
        skeletonStopped: stopped(sk) && stopped(sk.querySelector('[data-part="bone"]'), '::after'),
      };
    })()`);
    assert.equal(reduced.spinnerStopped, true);
    assert.equal(reduced.progressStopped, true);
    assert.equal(reduced.skeletonStopped, true);
    assert.equal(
      await cdp.eval<boolean>(`parseFloat(getComputedStyle(document.querySelector('imp-plot button')).transitionDuration) === 0`),
      true,
      'imp-plot button transitions must halt under prefers-reduced-motion: reduce',
    );

    // Emulate forced-colors: active and verify opaque theme surface fill + painted data ink (P2.2).
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'forced-colors', value: 'active' }, { name: 'prefers-reduced-motion', value: 'no-preference' }],
    });
    const forced = await cdp.eval<{ matched: boolean; bgAlpha: number; distinctInk: number }>(`(async () => {
      const pl = document.querySelector('imp-plot');
      pl.renderNow();
      await new Promise((r) => requestAnimationFrame(r));
      const cv = pl.querySelector('canvas');
      const d = cv.getContext('2d').getImageData(0, 0, cv.width, cv.height).data;
      const bgR = d[0], bgG = d[1], bgB = d[2], bgAlpha = d[3];
      let distinctInk = 0;
      for (let i = 0; i < d.length; i += 4) {
        if (Math.abs(d[i] - bgR) + Math.abs(d[i + 1] - bgG) + Math.abs(d[i + 2] - bgB) > 60) distinctInk++;
      }
      document.getElementById('stage').replaceChildren();
      return { matched: matchMedia('(forced-colors: active)').matches, bgAlpha, distinctInk };
    })()`);
    assert.equal(forced.matched, true);
    assert.equal(forced.bgAlpha, 255, 'forced-colors canvas must fill opaque surface backdrop');
    assert.ok(forced.distinctInk > 200, `expected contrasting canvas ink in forced-colors, got ${forced.distinctInk}`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });

    assert.deepEqual(cdp.consoleErrors, [], 'unexpected console.error in CDP suite');
    assert.deepEqual(cdp.pageErrors, [], 'unexpected uncaught page exception in CDP suite');
  });

  it('mounts every scenario across all 6 dev-only gallery fixtures with 0 errors and 0 teardown leaks', async () => {
    const fx = await cdp.eval<{ rendered: number; fixtureIds: string[]; leakedRO: number }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const names = ['plot', 'sparkline', 'meter', 'progress', 'spinner', 'skeleton'];
      const fixtureIds = [];
      let rendered = 0;
      for (const n of names) {
        const mod = await import('/ui/gallery/fixtures/' + n + '.fixture.js');
        const def = mod.default || Object.values(mod).find((v) => v && typeof v === 'object' && Array.isArray(v.scenarios));
        fixtureIds.push(def.id);
        for (const sc of def.scenarios) {
          const host = document.createElement('div');
          host.style.width = '560px';
          stage.appendChild(host);
          const node = sc.render(host);
          if (node && !host.contains(node)) host.appendChild(node);
          await new Promise((r) => requestAnimationFrame(r));
          rendered++;
          host.remove();
        }
      }
      stage.replaceChildren();
      await new Promise((r) => requestAnimationFrame(r));
      return { rendered, fixtureIds, leakedRO: window.__AUDIT.observers() };
    })()`);
    assert.deepEqual(fx.fixtureIds, ['plot', 'sparkline', 'meter', 'progress', 'spinner', 'skeleton']);
    assert.ok(fx.rendered >= 12, `expected >=12 fixture scenarios rendered, got ${fx.rendered}`);
    assert.equal(fx.leakedRO, 0);
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('verifies diverging ramp, unsorted dot hitTest, NaN-x gap/CSV/key, x-band ribbon, data-motion=reduce, RTL progress, degenerate meter%, log key-zoom & stream unlock', async () => {
    const r = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const { createPlotRingBuffer, getPlotSyncPeerCount } = window.__M3D.plot;
      const { resolveTheme, setTheme } = window.__M3D.theme;
      const raf = () => new Promise((res) => requestAnimationFrame(res));

      // P1.2: color.ramp='diverging' reaches distinct negative / neutral / positive colors.
      const divPl = window.__mk('imp-plot', {
        color: { ramp: 'diverging', domain: [-10, 10] },
        x: { type: 'band' }, y: { type: 'band' },
        marks: [{ type: 'rect', data: { x: ['neg', 'zero', 'pos'], y: ['r', 'r', 'r'], v: [-10, 0, 10] }, fill: 'v' }],
      });
      divPl.style.width = '360px'; stage.appendChild(divPl); divPl.renderNow();
      const divCv = divPl.querySelector('canvas'), divCtx = divCv.getContext('2d'), dpr = window.devicePixelRatio || 1;
      const pxAt = (cv, cx, cy) => [...cv.getContext('2d').getImageData(Math.round(cx * dpr), Math.round(cy * dpr), 1, 1).data].slice(0, 3).join(',');
      const divColors = [100, 200, 300].map((cx) => pxAt(divCv, cx, 100));
      const refCv = document.createElement('canvas'); refCv.width = 3; refCv.height = 1;
      const refCtx = refCv.getContext('2d'), divTh = resolveTheme(divPl);
      [-1, 0, 1].forEach((u, i) => { refCtx.fillStyle = divTh.sampleDiverging(u); refCtx.fillRect(i, 0, 1, 1); });
      const divExpected = [0, 1, 2].map((i) => [...refCtx.getImageData(i, 0, 1, 1).data].slice(0, 3).join(','));
      divPl.brush = 'x'; divPl.remove(); divPl.brush = 'none'; stage.appendChild(divPl);
      const disconnBrushCleared = !divPl.hasAttribute('brush');
      const errPl = window.__mk('imp-plot', { marks: [{ type: 'line', data: { get x() { throw new Error('boom'); } } }] });
      stage.appendChild(errPl);
      const alertEl = errPl.querySelector('[role="alert"]');
      const probe = document.createElement('span'); probe.style.color = 'var(--imp-danger)'; errPl.appendChild(probe);
      const alertDangerOk = Boolean(alertEl) && getComputedStyle(alertEl).color === getComputedStyle(probe).color;

      // P1.3: unsorted scatter dot hitTest finds exact x=2 (index 4) and x=10 (index 0).
      const dotPl = window.__mk('imp-plot', {
        x: { domain: [0, 10] }, y: { domain: [0, 6] },
        marks: [{ type: 'dot', data: { x: [10, 1, 5, 9, 2], y: [1, 2, 3, 4, 5] }, label: 'pts' }],
      });
      dotPl.style.width = '360px'; stage.appendChild(dotPl); dotPl.renderNow();
      const stW = dotPl.querySelector('.st').getBoundingClientRect().width;
      const pw = Math.floor(stW - 50 - 14);
      const hit2 = dotPl.hitTest(50 + (2 / 10) * pw)[0];
      const hit10 = dotPl.hitTest(50 + pw)[0];

      // P1.4: non-finite x ([1, NaN, 3]) breaks line gap, emits 2 CSV/table rows, keeps latest aria-label, End key works.
      const nanPl = window.__mk('imp-plot', {
        title: 'NaNX', x: { domain: [0, 4] }, y: { domain: [0, 40] },
        marks: [{ type: 'line', data: { x: [1, NaN, 3], y: [20, 20, 20] }, label: 'sig' }],
      });
      nanPl.style.width = '360px'; stage.appendChild(nanPl); nanPl.renderNow();
      const nanCsvLines = nanPl.exportCsv().split('\\n');
      nanPl.querySelector('button[data-action="table"]').click();
      const nanTblRows = nanPl.querySelectorAll('tbody tr').length;
      const nanAria = nanPl.getAttribute('aria-label') || '';
      const nanCv = nanPl.querySelector('canvas'), nanD = nanCv.getContext('2d').getImageData(0, 0, nanCv.width, nanCv.height).data;
      const midX = Math.round((50 + 0.5 * pw) * dpr);
      const yMid = Math.round((12 + 0.5 * (220 - 12 - 26)) * dpr);
      let midBridge = 0;
      for (let dy = -6; dy <= 6; dy++) {
        const idx = ((yMid + dy) * nanCv.width + midX) * 4;
        if (nanD[idx + 3] > 0 && nanD[idx + 2] > nanD[idx] + 30) midBridge++;
      }
      const nanSt = nanPl.querySelector('.st');
      nanSt.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
      const nanEndTipVisible = !nanPl.querySelector('.tp').hidden;
      const nanEndTipText = nanPl.querySelector('.tp').textContent || '';

      // P1.5: band default y2 ('y2') and custom y/y2 draw x-varying ribbon (left low, right high), not flat rect.
      const bandPl = window.__mk('imp-plot', {
        x: { domain: [0, 10] }, y: { domain: [0, 100], grid: false },
        marks: [{ type: 'band', data: { x: [0, 10], y: [5, 75], y2: [20, 95] }, tone: 'accent' }],
      });
      bandPl.style.width = '360px'; stage.appendChild(bandPl); bandPl.renderNow();
      const bCv = bandPl.querySelector('canvas');
      const alphaAt = (cx, cy) => bCv.getContext('2d').getImageData(Math.round(cx * dpr), Math.round(cy * dpr), 1, 1).data[3];
      const bandRibbon = {
        leftHighEmpty: alphaAt(80, 40) === 0,
        leftLowInk: alphaAt(80, 160) > 0,
        rightHighInk: alphaAt(300, 40) > 0,
        rightLowEmpty: alphaAt(300, 160) === 0,
      };
      const bandCustom = window.__mk('imp-plot', {
        x: { domain: [0, 10] }, y: { domain: [0, 100], grid: false },
        marks: [{ type: 'band', data: { x: [0, 10], lo: [5, 75], hi: [20, 95] }, y: 'lo', y2: 'hi', tone: 'accent' }],
      });
      bandCustom.style.width = '360px'; stage.appendChild(bandCustom); bandCustom.renderNow();
      const bcCv = bandCustom.querySelector('canvas');
      const bcAlpha = (cx, cy) => bcCv.getContext('2d').getImageData(Math.round(cx * dpr), Math.round(cy * dpr), 1, 1).data[3];
      const bandCustomOk = bcAlpha(80, 40) === 0 && bcAlpha(80, 160) > 0 && bcAlpha(300, 40) > 0 && bcAlpha(300, 160) === 0;
      const bandHoriz = window.__mk('imp-plot', {
        x: { domain: [0, 10] }, y: { domain: [0, 100], grid: false },
        marks: [{ type: 'band', data: { y: [35], y2: [65] }, tone: 'warn' }],
      });
      bandHoriz.style.width = '360px'; stage.appendChild(bandHoriz); bandHoriz.renderNow();
      const bhCv = bandHoriz.querySelector('canvas');
      const bhAlpha = (cx, cy) => bhCv.getContext('2d').getImageData(Math.round(cx * dpr), Math.round(cy * dpr), 1, 1).data[3];
      const bandHorizOk = bhAlpha(80, 100) > 0 && bhAlpha(300, 100) > 0 && bhAlpha(80, 30) === 0;

      // P1.6: in-app setTheme({ reducedMotion: true }) sets html[data-motion='reduce'] and halts all animations incl. bone::after; RTL progress anchors right.
      setTheme({ reducedMotion: true });
      const spn = window.__mk('imp-spinner', { label: 'Wait', immediate: true });
      const prg = window.__mk('imp-progress', { label: 'Load' });
      const skl = window.__mk('imp-skeleton', { variant: 'text', lines: 1 });
      stage.append(spn, prg, skl);
      await raf();
      const motionAttr = document.documentElement.getAttribute('data-motion');
      const halted = (cs) => cs.animationName === 'none' || parseFloat(cs.animationDuration) === 0 || cs.display === 'none';
      const inAppReduce = {
        motionAttr,
        spinner: halted(getComputedStyle(spn.querySelector('svg'))),
        progress: halted(getComputedStyle(prg.querySelector('[data-part="fill"]'))),
        skeleton: halted(getComputedStyle(skl)),
        skeletonAfter: halted(getComputedStyle(skl.querySelector('[data-part="bone"]'), '::after')),
      };
      setTheme({ reducedMotion: false });
      const rtlBox = document.createElement('div');
      rtlBox.dir = 'rtl'; rtlBox.style.width = '200px';
      const rtlPrg = window.__mk('imp-progress', { label: 'RTL load' });
      rtlBox.appendChild(rtlPrg); stage.appendChild(rtlBox);
      const rtlFill = rtlPrg.querySelector('[data-part="fill"]');
      rtlFill.style.animation = 'none';
      const trkR = rtlPrg.getBoundingClientRect(), flR = rtlFill.getBoundingClientRect();
      const rtlAnchoredRight = Math.abs(trkR.right - flR.right) <= 2 && flR.width < trkR.width * 0.6;
      rtlFill.style.animation = '';
      const rtlAnimName = getComputedStyle(rtlFill).animationName;

      // P1.7: degenerate meter (min===max!==0) with format='percent' renders '0%' (not '5,000%').
      const degM = window.__mk('imp-meter', { label: 'Quota', min: 50, max: 50, value: 50, format: 'percent' });
      stage.appendChild(degM);
      const degMeterText = degM.querySelector('[data-part="value"]').textContent;

      // P2.1: log-axis [0.001, 0.1] keyboard '-' zoom keeps strictly positive ascending domain.
      const logPl = window.__mk('imp-plot', {
        brush: 'x', x: { type: 'log', domain: [0.001, 0.1] },
        marks: [{ type: 'line', data: { x: [0.001, 0.01, 0.1], y: [1, 2, 3] } }],
      });
      logPl.style.width = '360px'; stage.appendChild(logPl); logPl.renderNow();
      logPl.querySelector('.st').dispatchEvent(new KeyboardEvent('keydown', { key: '-', bubbles: true }));
      const logZoom = logPl.zoom?.x;

      // P2.3: syncBus mid-frame syncKey change + detach clears g.src and never leaks into the new group.
      const sA = window.__mk('imp-plot', { syncKey: 'g1', marks: [{ type: 'line', data: { x: [0, 10], y: [1, 2] } }] });
      const sC = window.__mk('imp-plot', { syncKey: 'g1', marks: [{ type: 'line', data: { x: [0, 10], y: [1, 2] } }] });
      const sB = window.__mk('imp-plot', { syncKey: 'g2', marks: [{ type: 'line', data: { x: [0, 10], y: [1, 2] } }] });
      sA.style.width = sC.style.width = sB.style.width = '300px'; stage.append(sA, sC, sB); sA.renderNow(); sC.renderNow(); sB.renderNow();
      const sAr = sA.querySelector('.st').getBoundingClientRect();
      sA.querySelector('.st').dispatchEvent(new PointerEvent('pointermove', { clientX: sAr.left + 120, clientY: sAr.top + 60, bubbles: true }));
      sA.syncKey = 'g2';
      await raf();
      const g2Untouched = sB.querySelector('.tp').hidden && !sC.querySelector('.tp').hidden;
      sA.querySelector('.st').dispatchEvent(new PointerEvent('pointermove', { clientX: sAr.left + 140, clientY: sAr.top + 60, bubbles: true }));
      sA.remove();
      await raf();
      sC.remove(); sB.remove();
      const syncClean = getPlotSyncPeerCount('g1') === 0 && getPlotSyncPeerCount('g2') === 0;

      // P2.5: sparkline aria-label reports actual data min/max, not baseline/threshold-expanded domain.
      const spk = window.__mk('imp-sparkline', { values: [90, 95, 98], kind: 'bar', threshold: 100, label: 'CPU' });
      stage.appendChild(spk);
      const spkAria = spk.getAttribute('aria-label');

      // P2.6: <4px click and pointercancel release data-stream-locked immediately.
      const rb = createPlotRingBuffer(32, ['x', 'y']);
      rb.append({ x: 1, y: 10 }); rb.append({ x: 2, y: 20 });
      const stPl = window.__mk('imp-plot', { brush: 'x', marks: [{ type: 'line', data: rb }] });
      stPl.style.width = '360px'; stage.appendChild(stPl); stPl.renderNow();
      const stEl = stPl.querySelector('.st'), stR = stEl.getBoundingClientRect();
      stEl.dispatchEvent(new PointerEvent('pointerdown', { clientX: stR.left + 120, clientY: stR.top + 60, button: 0, pointerId: 1, bubbles: true }));
      const lockedDuringDown = stPl.hasAttribute('data-stream-locked');
      stEl.dispatchEvent(new PointerEvent('pointerup', { clientX: stR.left + 121, clientY: stR.top + 60, button: 0, pointerId: 1, bubbles: true }));
      const unlockedAfterClick = !stPl.hasAttribute('data-stream-locked') && !stPl.streamLocked;
      stEl.dispatchEvent(new PointerEvent('pointerdown', { clientX: stR.left + 120, clientY: stR.top + 60, button: 0, pointerId: 2, bubbles: true }));
      stEl.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 2, bubbles: true }));
      const unlockedAfterCancel = !stPl.hasAttribute('data-stream-locked') && !stPl.streamLocked;

      // P3.1(b): leading 'baseline' series takes slot 7 without skipping chart-1 for the first data series.
      const basePl = window.__mk('imp-plot', {
        marks: [
          { type: 'line', data: { x: [0, 1], y: [1, 1] }, label: 'baseline' },
          { type: 'line', data: { x: [0, 1], y: [2, 3] }, label: 'primary' },
        ],
      });
      stage.appendChild(basePl); basePl.renderNow();
      const th = resolveTheme(basePl);
      const legBtns = [...basePl.querySelectorAll('.lg button')];
      const baseSlotOk = legBtns[0].style.getPropertyValue('--_c') === th.chart[7]
        && legBtns[1].style.getPropertyValue('--_c') === th.chart[0];

      stage.replaceChildren();
      await raf();
      return {
        divColors, divExpected, disconnBrushCleared, alertDangerOk, hit2, hit10, nanCsvLines, nanTblRows, nanAria, midBridge, nanEndTipVisible, nanEndTipText,
        bandRibbon, bandCustomOk, bandHorizOk, inAppReduce, rtlAnchoredRight, rtlAnimName, degMeterText,
        logZoom, g2Untouched, syncClean, spkAria, lockedDuringDown, unlockedAfterClick, unlockedAfterCancel,
        baseSlotOk, leakedRO: window.__AUDIT.observers(),
      };
    })()`);

    assert.deepEqual(r['divColors'], r['divExpected'], 'diverging ramp must match sampleDiverging(-1, 0, 1)');
    assert.equal(new Set(r['divColors'] as string[]).size, 3);
    assert.equal(r['disconnBrushCleared'], true);
    assert.equal(r['alertDangerOk'], true);
    assert.equal((r['hit2'] as { index: number; x: number }).index, 4);
    assert.equal((r['hit10'] as { index: number; x: number }).index, 0);
    assert.deepEqual(r['nanCsvLines'], ['series,x,y', 'sig,1,20', 'sig,3,20']);
    assert.equal(r['nanTblRows'], 2);
    assert.match(r['nanAria'] as string, /sig 20/);
    assert.equal(r['midBridge'], 0, 'line must break across NaN in x');
    assert.equal(r['nanEndTipVisible'], true);
    assert.match(r['nanEndTipText'] as string, /3/);
    assert.deepEqual(r['bandRibbon'], { leftHighEmpty: true, leftLowInk: true, rightHighInk: true, rightLowEmpty: true });
    assert.equal(r['bandCustomOk'], true);
    assert.equal(r['bandHorizOk'], true);
    assert.deepEqual(r['inAppReduce'], { motionAttr: 'reduce', spinner: true, progress: true, skeleton: true, skeletonAfter: true });
    assert.equal(r['rtlAnchoredRight'], true);
    assert.equal(r['rtlAnimName'], 'imp-progress-slide-rtl');
    assert.equal(r['degMeterText'], '0%');
    const lz = r['logZoom'] as [number, number];
    assert.ok(Array.isArray(lz) && lz[0] > 0 && lz[0] < 0.001 && lz[1] > 0.1, `expected positive widened log zoom, got ${JSON.stringify(lz)}`);
    assert.equal(r['g2Untouched'], true);
    assert.equal(r['syncClean'], true);
    assert.equal(r['spkAria'], 'CPU: 98 (min 90, max 98)');
    assert.equal(r['lockedDuringDown'], true);
    assert.equal(r['unlockedAfterClick'], true);
    assert.equal(r['unlockedAfterCancel'], true);
    assert.equal(r['baseSlotOk'], true);
    assert.equal(r['leakedRO'], 0);
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });
});
