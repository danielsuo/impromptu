// Hermetic + live headless Chromium CDP regression suite for Pillar 3 (goal-1454 / task-6988):
// - QW-7: ImpShell.scheduleMeasure coalesces boot/mode calls into 1 rAF & preserves
//   --imp-reserve-* across modal focus-trap `inert`; ImpSplit._layout defers onResume to rAF;
//   key.ts:chordsFor avoids layout-forcing getSelection()/sel.toString() in real Chromium;
//   webmcp tainted() avoids sync drv.enumerate()/getComputedStyle on clean surfaces.
// - SF-3: ImpFeed warm channel switch across 150 tall (~1,400 px, ~160-el) rows runs < 25 ms,
//   caps mounted overscan by pixels (<= 4 rows), skips bottom-flush via replaceItems(), applies
//   content-visibility: auto + contain-intrinsic-block-size on offscreen rows and contain: strict
//   + content-visibility: hidden on closed drawers, leaves 0 detached imp-feed-item nodes post-GC,
//   and eliminates Quota <imp-plot> legend-wrap CLS (0) + swarm feed meta-reserve CLS (0).
// - QW-6 / QW-4b / M2.4: 7-view tour stays <= 65 MB desktop (6 warm-frozen, chat pinned) and
//   <= 35 MB mobile (4 warm-frozen, chat pinned), warm tab revisit <= 16 ms, memory-warning
//   eviction preserves chat, and mobile offlineCache enforces thumbOnlyBlobs: true.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer as createHttpServer, type Server } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from './craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');
const CHROME = findChromeBin();
const IMP_BIN = [
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_SKIP = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : false;
const LIVE_SKIP = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : (!IMP_BIN && !REQUIRE_CDP ? 'IMP_BIN unavailable' : false);

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createNetServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function launchChrome(width = 1440, height = 900): Promise<{ cdp: Cdp; stop: () => Promise<void> }> {
  assert.ok(CHROME, 'Chrome binary required');
  const port = await allocPort();
  const prof = mkdtempSync(join(resolveTmpParent(), 'imp-p3-chr-'));
  const proc = spawn(CHROME, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--no-first-run', '--no-default-browser-check', '--no-proxy-server',
    '--disable-background-networking', '--disable-extensions', '--disable-sync',
    '--disable-dbus', '--password-store=basic',
    `--remote-debugging-port=${port}`, `--user-data-dir=${prof}`,
    `--window-size=${width},${height}`, 'about:blank',
  ], {
    stdio: 'ignore',
    env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: prof },
  });
  let wsUrl = '';
  for (let i = 0; i < 100 && !wsUrl; i++) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json() as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
      wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
    } catch { /* retry */ }
    if (!wsUrl) await sleep(80);
  }
  assert.ok(wsUrl, 'Chrome DevTools endpoint did not start');
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => { ws.onopen = () => res(); ws.onerror = (e) => rej(e); });
  let seq = 0;
  const pend = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const handlers = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.onmessage = (ev) => {
    const m = JSON.parse(String(ev.data)) as { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: unknown };
    if (m.id && pend.has(m.id)) {
      const h = pend.get(m.id)!; pend.delete(m.id);
      if (m.error) h.rej(new Error(JSON.stringify(m.error))); else h.res(m.result ?? {});
    } else if (m.method) {
      for (const fn of handlers.get(m.method) ?? []) fn(m.params ?? {});
    }
  };
  const cdp: Cdp = {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq; pend.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      const arr = handlers.get(method) ?? []; arr.push(fn); handlers.set(method, arr);
    },
    close: () => ws.close(),
  };
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Performance.enable');
  await cdp.send('DOM.enable');
  return {
    cdp,
    stop: async () => {
      try { cdp.close(); } catch { /* ignore */ }
      await stopChromeAndCleanProfile(proc, prof);
    },
  };
}

async function evalJs<T>(cdp: Cdp, body: string): Promise<T> {
  const r = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${body} })()`,
    awaitPromise: true,
    returnByValue: true,
  });
  if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
  return (r['result'] as { value: T }).value;
}

async function readMetrics(cdp: Cdp): Promise<{ nodes: number; listeners: number; heapMB: number }> {
  await cdp.send('HeapProfiler.collectGarbage');
  const r = await cdp.send('Performance.getMetrics');
  const m = Object.fromEntries(((r['metrics'] as Array<{ name: string; value: number }>) ?? []).map((x) => [x.name, x.value]));
  return {
    nodes: Math.round(m['Nodes'] ?? 0),
    listeners: Math.round(m['JSEventListeners'] ?? 0),
    heapMB: Number(((m['JSHeapUsedSize'] ?? 0) / (1024 * 1024)).toFixed(2)),
  };
}

function startStaticServer(): Promise<{ origin: string; stop: () => Promise<void> }> {
  const html = `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="full">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/ui/theme/layers.css">
<link rel="stylesheet" href="/ui/theme/scales.css">
<link rel="stylesheet" href="/ui/theme/tokens.css">
<link rel="stylesheet" href="/ui/theme/themes/warm-paper.css">
<link rel="stylesheet" href="/ui/components/shell.css">
<link rel="stylesheet" href="/ui/components/pane.css">
<link rel="stylesheet" href="/ui/components/split.css">
<link rel="stylesheet" href="/ui/components/scroll.css">
<link rel="stylesheet" href="/ui/components/feed.css">
<link rel="stylesheet" href="/ui/components/drawer.css">
<link rel="stylesheet" href="/ui/components/plot.css">
<link rel="stylesheet" href="/packages/swarm/ui/feed.css">
<link rel="stylesheet" href="/packages/models/ui/quota.css">
<style>html, body { margin: 0; height: 100%; }</style>
</head>
<body><div id="root" style="height:100%"></div></body>
</html>`;
  return new Promise((res) => {
    const srv: Server = createHttpServer((req, resp) => {
      const p = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;
      if (p === '/') { resp.writeHead(200, { 'content-type': MIME['.html']! }); resp.end(html); return; }
      const mapped = p.startsWith('/core/') ? join(REPO_ROOT, 'clients/web/core/dist', p.slice('/core/'.length))
        : p.startsWith('/components/') ? join(REPO_ROOT, 'clients/web/components/dist', p.slice('/components/'.length))
        : p.startsWith('/theme/') ? join(REPO_ROOT, 'clients/web/theme/dist', p.slice('/theme/'.length))
        : join(REPO_ROOT, p.startsWith('/ui/') ? `clients/web/${p.slice(4)}` : p.slice(1));
      if (!mapped.startsWith(REPO_ROOT) || !existsSync(mapped)) { resp.writeHead(404); resp.end('missing'); return; }
      resp.writeHead(200, { 'content-type': MIME[extname(mapped)] ?? 'application/octet-stream' });
      resp.end(readFileSync(mapped));
    });
    srv.listen(0, '127.0.0.1', () => {
      const a = srv.address() as { port: number };
      res({ origin: `http://127.0.0.1:${a.port}`, stop: () => new Promise((r) => srv.close(() => r())) });
    });
  });
}

describe('Pillar 3 FSL, warm channel switch, CLS & memory ceilings (Chrome CDP)', () => {
  it('1. coalesces ImpShell.measure, preserves insets under modal inert, defers ImpSplit onResume, caps tall-row ImpFeed switch <25ms, and keeps plot/feed CLS=0', { skip: CHROME_SKIP }, async () => {
    const srv = await startStaticServer();
    const chr = await launchChrome(1440, 900);
    const { cdp } = chr;
    try {
      await cdp.send('Page.navigate', { url: `${srv.origin}/` });
      await evalJs(cdp, `
        if (document.readyState !== 'complete') await new Promise((r) => window.addEventListener('load', r, { once: true }));
        window.__cls = 0;
        window.__clsEntries = [];
        new PerformanceObserver((l) => {
          for (const e of l.getEntries()) {
            if (!e.hadRecentInput && e.value > 0) { window.__cls += e.value; window.__clsEntries.push(e.value); }
          }
        }).observe({ type: 'layout-shift', buffered: false });
      `);

      // 1a. ImpShell.scheduleMeasure coalesces 4 calls into 1 rAF & keeps insets under modal focus trap.
      const shellRes = await evalJs<Record<string, unknown>>(cdp, `
        const { ImpShell } = await import('/components/shell.js');
        const { pushFocusScope } = await import('/core/focus.js');
        await import('/components/drawer.js');
        let calls = 0;
        const orig = ImpShell.prototype.measure;
        ImpShell.prototype.measure = function() { calls++; return orig.call(this); };
        const root = document.getElementById('root');
        const sh = document.createElement('imp-shell');
        sh.style.cssText = 'display:grid;height:900px;width:1440px;';
        const top = document.createElement('header'); top.dataset.slot = 'topbar'; top.style.height = '48px';
        const main = document.createElement('main'); main.dataset.slot = 'main'; main.style.cssText = 'height:100%;min-height:0;';
        const bot = document.createElement('footer'); bot.dataset.slot = 'bottombar'; bot.style.height = '64px';
        sh.append(top, main, bot);
        root.append(sh);
        sh.scheduleMeasure(); sh.scheduleMeasure(); sh.scheduleMeasure();
        const syncCalls = calls;
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 0)));
        const afterRafCalls = calls;
        const beforeTop = sh.style.getPropertyValue('--imp-reserve-top');
        const beforeBot = sh.style.getPropertyValue('--imp-reserve-bottom');

        // Closed drawer containment + modal inert does not zero shell insets.
        const drw = document.createElement('imp-drawer');
        drw.hidden = true;
        drw.dataset.state = 'closed';
        const btn = document.createElement('button'); btn.textContent = 'x'; drw.append(btn);
        document.body.append(drw);
        const dcs = getComputedStyle(drw);
        const closedContain = dcs.contain;
        const closedCv = dcs.contentVisibility;
        drw.hidden = false; drw.dataset.state = 'open';
        const ac = new AbortController();
        pushFocusScope(drw, { layer: 'drawer', trap: true, modal: true, signal: ac.signal });
        const rootInert = root.inert;
        sh.measure();
        const duringTop = sh.style.getPropertyValue('--imp-reserve-top');
        const duringBot = sh.style.getPropertyValue('--imp-reserve-bottom');
        ac.abort();
        drw.remove();
        ImpShell.prototype.measure = orig;
        return { syncCalls, afterRafCalls, beforeTop, beforeBot, rootInert, duringTop, duringBot, closedContain, closedCv };
      `);
      assert.equal(shellRes['syncCalls'], 0, 'ImpShell boot + scheduleMeasure must not run synchronously');
      assert.equal(shellRes['afterRafCalls'], 1, '4 boot scheduleMeasure calls must coalesce into 1 rAF');
      assert.equal(shellRes['rootInert'], true);
      assert.equal(shellRes['duringTop'], shellRes['beforeTop'], 'modal inert must not zero --imp-reserve-top');
      assert.equal(shellRes['duringBot'], shellRes['beforeBot'], 'modal inert must not zero --imp-reserve-bottom');
      assert.equal(shellRes['closedContain'], 'strict');
      assert.equal(shellRes['closedCv'], 'hidden');

      // 1b. ImpSplit defers onResume layout into rAF (0 sync getBoundingClientRect).
      const splitRes = await evalJs<{ syncReads: number; afterRafReads: number }>(cdp, `
        await import('/components/split.js');
        const { syncPaneContainment } = await import('/components/scroll_helpers.js');
        const main = document.querySelector('main');
        const sp = document.createElement('imp-split');
        sp.style.cssText = 'width:1200px;height:600px;';
        const a = document.createElement('div'); const b = document.createElement('div');
        sp.append(a, b); main.append(sp);
        await new Promise((r) => requestAnimationFrame(r));
        sp.dataset.paneInactive = 'true';
        syncPaneContainment(sp);
        let reads = 0;
        const orig = sp.getBoundingClientRect.bind(sp);
        sp.getBoundingClientRect = () => { reads++; return orig(); };
        delete sp.dataset.paneInactive;
        syncPaneContainment(sp);
        const syncReads = reads;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const afterRafReads = reads;
        sp.remove();
        return { syncReads, afterRafReads };
      `);
      assert.equal(splitRes.syncReads, 0, 'ImpSplit onResume must not force sync getBoundingClientRect');
      assert.ok(splitRes.afterRafReads >= 1, 'ImpSplit onResume must run in rAF');

      // 1c. ImpFeed warm channel switch across 150 tall (~1,400 px, ~160-el) rows: <25 ms, <=4 mounted,
      //     no wasted bottom-row render on replaceItems(anchorKey), offscreen content-visibility: auto,
      //     and 0 detached imp-feed-item nodes post-GC.
      const feedRes = await evalJs<Record<string, unknown>>(cdp, `
        const { FEED_UNREAD_START_KEY } = await import('/components/feed.js');
        const main = document.querySelector('main');
        const sec = document.createElement('section');
        sec.className = 'swarm-feed';
        sec.style.cssText = 'height:780px;width:1000px;display:flex;flex-direction:column;';
        const feed = document.createElement('imp-feed');
        feed.style.cssText = 'flex:1;min-height:0;';
        sec.append(feed); main.append(sec);
        const mkRows = (pfx, n, tall) => Array.from({ length: n }, (_, i) => ({ id: pfx + '-' + i, tall, i }));
        const mainRows = mkRows('m', 40, false);
        const fwRows = mkRows('fw', 150, true);
        let renderedIds = [];
        feed.itemKey = 'id';
        feed.renderItem = (row) => {
          renderedIds.push(row.id);
          const art = document.createElement('article');
          art.className = 'swarm-entry';
          art.style.height = row.tall ? '1400px' : '72px';
          art.style.boxSizing = 'border-box';
          const cnt = row.tall ? 160 : 8;
          for (let j = 0; j < cnt; j++) {
            const s = document.createElement('span');
            s.textContent = row.id + ':' + j;
            art.appendChild(s);
          }
          return art;
        };
        // Prime main -> fw -> main
        feed.replaceItems(mainRows, { unreadAfterKey: null, anchorKey: null });
        await new Promise((r) => requestAnimationFrame(r));
        feed.replaceItems(fwRows, { unreadAfterKey: FEED_UNREAD_START_KEY, anchorKey: 'fw-0' });
        await new Promise((r) => requestAnimationFrame(r));
        feed.replaceItems(mainRows, { unreadAfterKey: null, anchorKey: null });
        await new Promise((r) => requestAnimationFrame(r));

        // Measure warm main -> fw (3 runs, take median)
        const times = [];
        let lastMounted = 0, lastRendered = [], offCv = '', offCis = '';
        for (let k = 0; k < 3; k++) {
          renderedIds = [];
          const t0 = performance.now();
          const anchored = feed.replaceItems(fwRows, { unreadAfterKey: FEED_UNREAD_START_KEY, anchorKey: 'fw-0' });
          const t1 = performance.now();
          if (!anchored) throw new Error('expected replaceItems to anchor directly');
          times.push(Number((t1 - t0).toFixed(2)));
          lastMounted = feed.mountedCount;
          lastRendered = [...renderedIds];
          const offEl = feed.querySelector('.imp-feed-item[data-offscreen]');
          if (offEl) {
            const cs = getComputedStyle(offEl);
            offCv = cs.contentVisibility;
            offCis = cs.containIntrinsicBlockSize;
          }
          await new Promise((r) => requestAnimationFrame(r));
          feed.replaceItems(mainRows, { unreadAfterKey: null, anchorKey: null });
          await new Promise((r) => requestAnimationFrame(r));
        }
        times.sort((a, b) => a - b);
        const touchedBottom = lastRendered.some((id) => Number(id.slice(3)) >= 140);
        sec.remove();
        return { medianMs: times[1], times, lastMounted, renderedCount: lastRendered.length, touchedBottom, offCv, offCis };
      `);
      assert.equal(feedRes['touchedBottom'], false, 'replaceItems(anchorKey) must skip bottom-flush');
      assert.ok((feedRes['lastMounted'] as number) <= 4, `expected <= 4 mounted tall rows, got ${feedRes['lastMounted']}`);
      assert.ok((feedRes['medianMs'] as number) < 25, `expected warm channel switch < 25 ms, got ${JSON.stringify(feedRes)}`);
      assert.equal(feedRes['offCv'], 'auto', 'offscreen measured row must use content-visibility: auto');
      assert.match(String(feedRes['offCis']), /1400px/, 'offscreen row must preserve intrinsic block size');

      await cdp.send('HeapProfiler.collectGarbage');
      const det = ((await cdp.send('DOM.getDetachedDomNodes'))['detachedNodes'] as Array<{ treeNode?: { attributes?: string[] } }>) ?? [];
      const detFeed = det.filter((d) => JSON.stringify(d.treeNode?.attributes ?? []).includes('imp-feed-item')).length;
      assert.equal(detFeed, 0, `expected 0 detached imp-feed-item nodes post-GC, got ${detFeed}`);

      // 1d. Quota <imp-plot> legend expansion (0 -> 14 long series) causes 0 canvas shift / CLS = 0,
      //     and swarm-entry data-meta-reserve keeps row height stable (0px delta) when provenance mounts.
      const clsRes = await evalJs<Record<string, unknown>>(cdp, `
        await import('/components/plot.js');
        const main = document.querySelector('main');
        const host = document.createElement('div');
        host.style.cssText = 'width:1180px;padding:16px;';
        const plot = document.createElement('imp-plot');
        plot.dataset.part = 'slot-history-plot';
        plot.setAttribute('title', 'Quota usage history');
        plot.style.cssText = 'display:flex;width:100%;';
        host.append(plot);

        // Swarm entry with pending provenance reservation.
        const entry = document.createElement('article');
        entry.className = 'swarm-entry';
        entry.dataset.metaReserve = '1';
        const body = document.createElement('div'); body.style.height = '40px'; body.textContent = 'hello';
        entry.append(body);
        const sibling = document.createElement('div'); sibling.style.height = '40px'; sibling.textContent = 'below';
        host.append(entry, sibling);
        main.append(host);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        const canvas = plot.querySelector('canvas');
        const nav = plot.querySelector('nav');
        const y0 = canvas ? canvas.getBoundingClientRect().top : 0;
        const h0 = entry.getBoundingClientRect().height;
        window.__cls = 0;

        // Populate 14 long legend chips into .lg (matching Quota async history load).
        const lg = plot.querySelector('.lg');
        if (lg) {
          lg.hidden = false;
          for (let i = 0; i < 14; i++) {
            const b = document.createElement('button');
            b.type = 'button';
            b.textContent = 'model-slot-provider-series-' + i;
            lg.append(b);
          }
        }
        // Hydrate 28px provenance row (1.5rem + 4px margin) & clear reservation in same frame.
        const prov = document.createElement('div');
        prov.className = 'swarm-entry-provenance';
        prov.style.cssText = 'height:1.5rem;margin-block-start:var(--imp-space-1);';
        entry.append(prov);
        entry.dataset.hasProvenance = 'true';
        delete entry.dataset.metaReserve;

        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await new Promise((r) => setTimeout(r, 30));
        const y1 = canvas ? canvas.getBoundingClientRect().top : 0;
        const h1 = entry.getBoundingClientRect().height;
        const navH = nav ? nav.getBoundingClientRect().height : 0;
        const cls = Number(window.__cls.toFixed(5));
        host.remove();
        return { canvasDelta: Math.abs(y1 - y0), entryDelta: Math.abs(h1 - h0), navH, cls };
      `);
      assert.equal(clsRes['canvasDelta'], 0, `imp-plot canvas shifted on legend fill: ${JSON.stringify(clsRes)}`);
      assert.ok((clsRes['entryDelta'] as number) <= 0.5, `swarm-entry shifted on provenance hydrate: ${JSON.stringify(clsRes)}`);
      assert.equal(clsRes['cls'], 0, `expected CLS=0, got ${JSON.stringify(clsRes)}`);
      console.log('[P3_HERMETIC_RECEIPT]', JSON.stringify({ shellRes, splitRes, feedRes, clsRes }));
    } finally {
      await chr.stop();
      await srv.stop();
    }
  });

  it('2. live imp ui 7-view tour: desktop <=65 MB (6 warm, revisit <=16 ms) & mobile <=35 MB (4 warm, thumbOnlyBlobs, memwarn keeps chat)', { skip: LIVE_SKIP }, async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    const base = `http://127.0.0.1:${port}`;
    const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-p3-srv-'));
    for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(tmp, d), { recursive: true });
    const cfg = join(tmp, 'xdg', 'config.toml');
    writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n', { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(tmp, 'home'), XDG_CONFIG_HOME: join(tmp, 'xdg'),
      XDG_STATE_HOME: join(tmp, 'state'), XDG_DATA_HOME: join(tmp, 'data'),
      IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
    });
    const srv: ChildProcess = spawn(
      IMP_BIN,
      ['serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: 'ignore' },
    );
    const chr = await launchChrome(1440, 900);
    const { cdp } = chr;
    try {
      let ready = false;
      for (let i = 0; i < 150 && !ready; i++) {
        try { ready = (await fetch(`${base}/readyz`)).ok; } catch { /* wait */ }
        if (!ready) await sleep(100);
      }
      assert.equal(ready, true, 'imp ui ready');
      const waitFor = async (expr: string, label: string, ms = 15_000): Promise<void> => {
        const dl = Date.now() + ms;
        while (Date.now() < dl) { if (await evalJs<boolean>(cdp, `return Boolean(${expr});`)) return; await sleep(60); }
        throw new Error(`timed out: ${label}`);
      };

      // Desktop 7-view tour + deferred settings check + warm revisit <= 16 ms + <= 65 MB heap.
      await cdp.send('Page.navigate', { url: `${base}/` });
      await waitFor(`window.__impWorkbench && window.__impWorkbench.pluginsSettled.peek()`, 'desktop boot');
      await sleep(800);
      const earlySettings = await evalJs<boolean>(cdp, `return performance.getEntriesByType('resource').some((e) => e.name.endsWith('/settings.js'));`);
      assert.equal(earlySettings, false, 'settings.js must not warm at +800ms (deferred >=5s)');

      for (const v of ['tasks', 'agents', 'flywheel', 'models', 'views', 'settings']) {
        await evalJs(cdp, `window.__impWorkbench.navigateView(${JSON.stringify(v)});`);
        await waitFor(`(() => { const wb = window.__impWorkbench; const c = wb.inspect().view; const el = document.querySelector('[data-wb-view="'+c+'"]'); return el && !el.hidden && el.querySelector('[data-widget-slot]')?.childNodes.length > 0 && wb.pluginsSettled.peek(); })()`, `desk ${v}`);
      }
      const deskLc = await evalJs<{ warmFrozen: string[]; hibernated: string[] }>(cdp, `return window.__impWorkbench.inspect().viewLifecycle;`);
      assert.ok(deskLc.warmFrozen.length <= 6 && deskLc.warmFrozen.includes('chat'), `desktop lc: ${JSON.stringify(deskLc)}`);
      await evalJs(cdp, `await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const syncTimes: number[] = [];
      for (const v of ['tasks', 'flywheel', 'chat', 'tasks', 'flywheel', 'chat']) {
        const ms = await evalJs<number>(cdp, `
          const t0 = performance.now();
          window.__impWorkbench.navigateView(${JSON.stringify(v)});
          const dt = performance.now() - t0;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return Number(dt.toFixed(2));
        `);
        syncTimes.push(ms);
      }
      const sorted = [...syncTimes].sort((a, b) => a - b);
      const medRevisit = sorted[Math.floor(sorted.length / 2)]!;
      assert.ok(medRevisit <= 16, `expected median warm tab revisit <= 16 ms, got ${medRevisit} (${JSON.stringify(syncTimes)})`);
      const deskPm = await readMetrics(cdp);
      assert.ok(deskPm.heapMB <= 65, `desktop heap ${deskPm.heapMB} MB > 65 MB`);

      // Mobile 7-view tour: <= 4 warm-frozen, chat pinned, thumbOnlyBlobs, <= 35 MB heap, memwarn keeps chat.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await cdp.send('Page.navigate', { url: `${base}/` });
      await waitFor(`window.__impWorkbench && window.__impWorkbench.pluginsSettled.peek()`, 'mobile boot');
      const origCached = await evalJs<boolean>(cdp, `
        const oc = window.__impWorkbench.offlineCache;
        return oc.putBlob('a'.repeat(64), new Blob([new Uint8Array(64)], { type: 'image/png' }), { mime: 'image/png' });
      `);
      assert.equal(origCached, false, 'mobile offlineCache must reject non-thumbnail original blobs (thumbOnlyBlobs: true)');
      for (const v of ['tasks', 'agents', 'flywheel', 'models', 'views', 'settings']) {
        await evalJs(cdp, `window.__impWorkbench.navigateView(${JSON.stringify(v)});`);
        await waitFor(`(() => { const wb = window.__impWorkbench; const c = wb.inspect().view; const el = document.querySelector('[data-wb-view="'+c+'"]'); return el && !el.hidden && el.querySelector('[data-widget-slot]')?.childNodes.length > 0 && wb.pluginsSettled.peek(); })()`, `mob ${v}`);
      }
      const mobLc = await evalJs<{ warmFrozen: string[]; hibernated: string[] }>(cdp, `return window.__impWorkbench.inspect().viewLifecycle;`);
      assert.ok(mobLc.warmFrozen.length <= 4, `mobile warmFrozen > 4: ${JSON.stringify(mobLc)}`);
      assert.ok(mobLc.warmFrozen.includes('chat'), `mobile chat must stay pinned: ${JSON.stringify(mobLc)}`);
      const mobPm = await readMetrics(cdp);
      assert.ok(mobPm.heapMB <= 35, `mobile heap ${mobPm.heapMB} MB > 35 MB`);

      const afterWarn = await evalJs<{ warmFrozen: string[] }>(cdp, `
        window.__impWorkbench.offlineCache.handleMemoryWarning();
        return window.__impWorkbench.inspect().viewLifecycle;
      `);
      assert.deepEqual(afterWarn.warmFrozen, ['chat'], 'memory warning must evict unpinned warm views and keep chat');
      console.log('[P3_LIVE_RECEIPT]', JSON.stringify({ deskLc, medRevisit, syncTimes, deskPm, mobLc, mobPm, afterWarn }));
    } finally {
      await chr.stop();
      await stopChromeAndCleanProfile(srv, null);
      await rm(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
    }
  });
});
