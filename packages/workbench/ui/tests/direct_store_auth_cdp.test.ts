// Real headless Chromium CDP regression test for Direct-Store / StaticUiHost 401 handling
// and stale-cookie localhost recovery (task-7523).
// Fail-closed when IMP_REQUIRE_CDP=1.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import type { AddressInfo, Socket } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');
const CHROME_BIN = process.env['IMP_SKIP_CDP'] === '1' ? null : findChromeBin();
const SHOT_DIR = process.env['IMP_SCREENSHOT_DIR']?.trim() || '';

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function waitUntil(pred: () => boolean | Promise<boolean>, label: string, timeoutMs = 12_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await pred()) return;
    await sleep(40);
  }
  throw new Error(`timeout waiting for ${label}`);
}

async function readJsonBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  if (!chunks.length) return {};
  try {
    return JSON.parse(Buffer.concat(chunks).toString('utf8')) as Record<string, unknown>;
  } catch {
    return {};
  }
}

function sendJson(res: ServerResponse, status: number, body: unknown, extra: Record<string, string> = {}): void {
  const buf = Buffer.from(JSON.stringify(body));
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': String(buf.length),
    'cache-control': 'no-store',
    'x-imp-store-uid': 'uid-auth-7523',
    'x-imp-store-schema-version': '1',
    'x-imp-store-seq': '1',
    'x-imp-store-floor-seq': '0',
    ...extra,
  });
  res.end(buf);
}

function buildImportMap(): Record<string, string> {
  return {
    '@imp/theme': '/assets/ui/theme/index.js',
    '@imp/core/': '/assets/ui/core/',
    '@imp/components/': '/assets/ui/components/',
  };
}

class RawCdp {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { ok: (v: Record<string, unknown>) => void; no: (e: Error) => void }>();
  readonly exceptions: string[] = [];
  readonly logs: string[] = [];
  readonly swErrors: string[] = [];
  readonly topNavs: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: Record<string, unknown>;
        error?: { message: string };
        method?: string;
        params?: Record<string, unknown>;
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (p) {
          this.pending.delete(msg.id);
          if (msg.error) p.no(new Error(msg.error.message));
          else p.ok(msg.result ?? {});
        }
      } else if (msg.method === 'Runtime.exceptionThrown') {
        this.exceptions.push(JSON.stringify(msg.params?.['exceptionDetails'] ?? msg.params));
      } else if (msg.method === 'Log.entryAdded') {
        const entry = msg.params?.['entry'] as { level?: string; text?: string } | undefined;
        if (entry?.text) this.logs.push(`${entry.level ?? 'info'}: ${entry.text}`);
      } else if (msg.method === 'ServiceWorker.workerErrorReported') {
        this.swErrors.push(JSON.stringify(msg.params?.['errorMessage'] ?? msg.params));
      } else if (msg.method === 'Page.frameNavigated') {
        const frame = msg.params?.['frame'] as { parentId?: string; url?: string } | undefined;
        if (frame && !frame.parentId && typeof frame.url === 'string') this.topNavs.push(frame.url);
      }
    });
  }

  static async connect(wsUrl: string): Promise<RawCdp> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((ok, no) => {
      ws.addEventListener('open', () => ok(), { once: true });
      ws.addEventListener('error', () => no(new Error('CDP WebSocket error')), { once: true });
    });
    return new RawCdp(ws);
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((ok, no) => {
      const t = setTimeout(() => { if (this.pending.delete(id)) no(new Error(`CDP timeout: ${method}`)); }, 20_000);
      this.pending.set(id, { ok: (v) => { clearTimeout(t); ok(v); }, no: (e) => { clearTimeout(t); no(e); } });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  async eval<T>(sessionId: string, expression: string): Promise<T> {
    const r = (await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sessionId)) as {
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    };
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'eval failed');
    }
    return r.result?.value as T;
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

describe('Direct-Store StaticUiHost 401 auth recovery CDP (task-7523)', () => {
  it('exits Reconnecting… immediately on forced 401 with 0 retry/reload loop, recovers on Retry, and auto-clears stale cookie once', async (t) => {
    if (!CHROME_BIN) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') assert.fail('IMP_REQUIRE_CDP=1 requires Chrome/Chromium');
      t.skip('Chrome/Chromium binary not available');
      return;
    }

    let authMode: 'unauth' | 'ok' | 'stale_cookie' = 'unauth';
    let rootLoads = 0;
    let storeHits = 0;
    let count401 = 0;
    let logoutHits = 0;
    const sockets = new Set<Socket>();
    const sseRes = new Set<ServerResponse>();
    const importMapJson = JSON.stringify({ imports: buildImportMap() }).replace(/</g, '\\u003c');
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css'))
      .sort()
      .map((f) => `  <link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
      .join('\n');
    const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
      .filter((f) => f.endsWith('.css'))
      .sort()
      .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
      .join('\n');
    const inlineMf = JSON.stringify({ enabled: [], disabled: [] });

    const html = `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-mode="dark" data-scheme="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-static-shell" content="1">
  <title>Impromptu</title>
  <link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
  <link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
${compCss}
${wbCss}
  <script type="importmap">${importMapJson}</script>
  <script type="application/json" id="imp-mvp-plugins">${inlineMf}</script>
</head>
<body>
  <div id="imp-root" data-imp-static-ui="1"></div>
  <script type="module">
    import { mountWorkbench } from '/repo/packages/workbench/ui/dist/index.js';
    window.__wb = mountWorkbench(document.getElementById('imp-root'), {
      initialPages: [{
        id: 'chat',
        plugin: 'swarm',
        title: 'Chat',
        icon: 'message-circle',
        nav: 'primary',
        navOrder: 10,
        defaultPriority: 10,
        layout: 'single',
        widget: 'demo.chat',
      }],
    });
  </script>
</body>
</html>`;

    const isAuthed = (req: IncomingMessage): boolean => {
      if (authMode === 'unauth') return false;
      if (authMode === 'stale_cookie') {
        const ck = req.headers.cookie ?? '';
        return !ck.includes('imp_ui_device=stale');
      }
      return true;
    };

    const server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/') {
        if (!req.headers['service-worker-navigation-preload']) rootLoads++;
        const buf = Buffer.from(html);
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store', 'content-length': String(buf.length) });
        res.end(buf);
        return;
      }
      if (p === '/pair') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
        res.end('<!doctype html><title>Pair Device</title><h1>Connect to Impromptu</h1>');
        return;
      }
      if (p === '/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache', 'service-worker-allowed': '/' });
        res.end(readFileSync(resolve(REPO_ROOT, 'clients/web/core/dist/sw.js')));
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        const slash = rel.lastIndexOf('/');
        let abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (abs && !existsSync(abs) && !extname(abs) && existsSync(`${abs}.js`)) abs = `${abs}.js`;
        if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          res.writeHead(404); res.end('not found'); return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        const rel = decodeURIComponent(p.slice('/repo/'.length));
        let abs = resolve(REPO_ROOT, rel);
        if (!existsSync(abs) && !extname(abs) && existsSync(`${abs}.js`)) abs = `${abs}.js`;
        if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          res.writeHead(404); res.end('not found'); return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(abs));
        return;
      }
      if (p === '/config.json') {
        sendJson(res, 200, { stores: [{ id: 'primary', url: '/stores/primary', label: 'Primary', proxied: true }], default_store: 'primary' });
        return;
      }
      if (p === '/api/mvp/plugins') {
        sendJson(res, 200, { enabled: [], disabled: [] });
        return;
      }
      if (p === '/api/version') {
        sendJson(res, 200, { ui_version: 'test', ui_build_id: 'test' });
        return;
      }
      if (p === '/api/hello' || p === '/stores/primary/api/hello') {
        sendJson(res, 200, { role: 'store', instance_id: 'inst_test7523', store_uid: 'uid-auth-7523', schema_version: 1, head_seq: 1, events_floor_seq: 0 });
        return;
      }
      if (p.startsWith('/stores/primary/')) {
        storeHits++;
        if (p === '/stores/primary/api/auth/logout' && req.method === 'POST') {
          logoutHits++;
          sendJson(res, 200, { ok: true }, {
            'set-cookie': 'imp_ui_device=; Max-Age=0; Path=/stores/primary/; HttpOnly; SameSite=Lax',
          });
          return;
        }
        if (!isAuthed(req)) {
          count401++;
          sendJson(res, 401, { error: 'unauthorized', code: 'E_UNAUTHORIZED' });
          return;
        }
        if (p === '/stores/primary/api/auth/status') {
          sendJson(res, 200, { authenticated: true, principal: 'human:owner', kind: 'human', scope: 'owner', transport: 'bearer', read_only: false });
          return;
        }
        if (p === '/stores/primary/api/v1/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-auth-7523', schema_version: 1, head_seq: 1, events_floor_seq: 0, rev_epoch: 'r1', boot_id: 'b1' })}\n\n`);
          sseRes.add(res);
          res.on('close', () => sseRes.delete(res));
          return;
        }
        if (p === '/stores/primary/api/v1/table_revs') {
          sendJson(res, 200, { revs: {} });
          return;
        }
        if (p === '/stores/primary/api/v1/read') {
          const b = await readJsonBody(req);
          const rd = b['read'];
          if (rd === 'SyncMeta') {
            sendJson(res, 200, { result: { SyncMeta: { store_uid: 'uid-auth-7523', schema_version: 1, head_seq: 1, events_floor_seq: 0 } } });
          } else if (rd && typeof rd === 'object' && 'Node' in rd) {
            sendJson(res, 200, { result: { Node: null } });
          } else if (rd && typeof rd === 'object' && 'Snapshot' in rd) {
            sendJson(res, 200, { result: { Snapshot: { store_uid: 'uid-auth-7523', schema_version: 1, seq: 1, events_floor_seq: 0, results: [] } } });
          } else {
            sendJson(res, 200, { result: { Nodes: [] } });
          }
          return;
        }
        if (p === '/stores/primary/api/v1/query') {
          sendJson(res, 200, { result: { nodes: [], items: [], roots: [], next_cursor: null, has_more: false } });
          return;
        }
        sendJson(res, 200, { ok: true });
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });

    server.on('connection', (s) => { sockets.add(s); s.on('close', () => sockets.delete(s)); });
    await new Promise<void>((ok) => server.listen(0, '127.0.0.1', ok));
    const port = (server.address() as AddressInfo).port;
    const baseUrl = `http://localhost:${port}`;

    const userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-ds-auth-cdp-'));
    let proc: ChildProcess | null = null;
    let cdp: RawCdp | null = null;
    const saveShot = async (sid: string, name: string): Promise<void> => {
      if (!SHOT_DIR) return;
      mkdirSync(SHOT_DIR, { recursive: true });
      const res = (await cdp!.send('Page.captureScreenshot', { format: 'png' }, sid)) as { data: string };
      writeFileSync(join(SHOT_DIR, name), Buffer.from(res.data, 'base64'));
    };

    let cleanupErr: unknown;
    try {
      proc = spawn(CHROME_BIN, [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        'about:blank',
      ], { stdio: ['ignore', 'ignore', 'pipe'] });
      const wsUrl = await new Promise<string>((ok, no) => {
        let buf = '';
        const tm = setTimeout(() => no(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
        proc!.stderr!.on('data', (c: Buffer) => {
          buf += c.toString('utf8');
          const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
          if (m) { clearTimeout(tm); ok(m[1]!); }
        });
        proc!.once('exit', (code) => { clearTimeout(tm); no(new Error(`Chrome exited (${code}): ${buf}`)); });
      });
      cdp = await RawCdp.connect(wsUrl);
      const { targetId } = (await cdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
      const { sessionId: sid } = (await cdp.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
      await cdp.send('Page.enable', {}, sid);
      await cdp.send('Runtime.enable', {}, sid);
      await cdp.send('Log.enable', {}, sid);
      await cdp.send('Network.enable', {}, sid);
      await cdp.send('ServiceWorker.enable', {}, sid).catch(() => {});
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }, sid);

      // 1. Forced 401 on http://localhost:<port>: must exit Reconnecting… and render Sign-in / Pair prompt.
      await cdp.send('Page.navigate', { url: `${baseUrl}/` }, sid);
      try {
        await waitUntil(
          () => cdp!.eval<boolean>(sid, `Boolean(document.querySelector('[data-imp-auth-required="1"]'))`).catch(() => false),
          'auth-required gate on forced 401',
        );
      } catch (err) {
        const snap = await cdp.eval<string>(sid, `JSON.stringify({ href: location.href, hasWb: Boolean(window.__wb), text: (document.body?.innerText || '').slice(0, 300), html: (document.getElementById('imp-root')?.innerHTML || '').slice(0, 300) })`).catch((e) => String(e));
        throw new Error(`${String(err)} | rootLoads=${rootLoads} storeHits=${storeHits} count401=${count401} snap=${snap} exc=${JSON.stringify(cdp.exceptions.slice(0, 5))} logs=${JSON.stringify(cdp.logs.slice(0, 10))}`);
      }
      await sleep(300); // Allow the single one-shot logout + re-probe to settle.

      const gateInfo = await cdp.eval<{
        title: string;
        pairHref: string;
        hasRetry: boolean;
        hasReconnecting: boolean;
        skeletonCount: number;
        text: string;
      }>(sid, `(() => {
        const g = document.querySelector('[data-imp-auth-required="1"]');
        const t = document.body.innerText || '';
        return {
          title: g?.querySelector('h1')?.textContent || '',
          pairHref: g?.querySelector('[data-part="pair-link"]')?.getAttribute('href') || '',
          hasRetry: Boolean(g?.querySelector('[data-part="retry-btn"]')),
          hasReconnecting: /Reconnecting/i.test(t),
          skeletonCount: document.querySelectorAll('imp-skeleton,[class*="skeleton"],[data-skeleton]').length,
          text: t,
        };
      })()`);
      assert.equal(gateInfo.title, 'Sign in required');
      assert.equal(gateInfo.pairHref, '/pair');
      assert.equal(gateInfo.hasRetry, true);
      assert.equal(gateInfo.hasReconnecting, false, 'must not show Reconnecting… on 401');
      assert.equal(gateInfo.skeletonCount, 0, 'must not leave stuck skeleton rows');
      assert.match(gateInfo.text, /imp pair\b(?! create)/);
      assert.match(gateInfo.text, /primary/);

      // Quiet window: 0 reload loop and 0 ongoing SSE/fetch retry storm.
      const hitsAfterSettle = storeHits;
      const loadsAfterSettle = rootLoads;
      await sleep(1_200);
      assert.equal(rootLoads, loadsAfterSettle, 'must not reload-loop on StaticUiHost 401');
      assert.equal(rootLoads, 1, 'initial 401 must stay on the single page load');
      assert.equal(storeHits, hitsAfterSettle, 'must emit 0 /stores/primary/* retries after 401 gate renders');

      // Capture Dark/Light/Mobile screenshots of the Sign-in / Pair prompt.
      await saveShot(sid, 'auth-gate-dark-1440x900.png');
      await cdp.eval<void>(sid, `document.documentElement.setAttribute('data-theme','default'); document.documentElement.setAttribute('data-mode','light'); document.documentElement.setAttribute('data-scheme','light');`);
      await sleep(50);
      await saveShot(sid, 'auth-gate-light-1440x900.png');
      await cdp.eval<void>(sid, `document.documentElement.setAttribute('data-theme','terminal-one-dark'); document.documentElement.setAttribute('data-mode','dark'); document.documentElement.setAttribute('data-scheme','dark');`);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true }, sid);
      await sleep(50);
      await saveShot(sid, 'auth-gate-dark-390x844.png');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }, sid);

      // 2. Clicking Retry while still 401 shows inline error and stays on the prompt.
      await cdp.eval<void>(sid, `document.querySelector('[data-part="retry-btn"]').click()`);
      await waitUntil(
        () => cdp!.eval<boolean>(sid, `Boolean(document.querySelector('[data-part="auth-status"]:not([hidden])')?.textContent?.includes('401'))`),
        'inline 401 status after Retry',
      );
      assert.equal(rootLoads, 1);

      // 3. Restore auth (200) and click Retry -> navigates cleanly to / and mounts live workbench with 0 401s.
      authMode = 'ok';
      count401 = 0;
      await cdp.eval<void>(sid, `document.querySelector('[data-part="retry-btn"]').click()`);
      await waitUntil(
        () => cdp!.eval<boolean>(sid, `Boolean(window.__wb) && !document.querySelector('[data-imp-auth-required="1"]')`).catch(() => false),
        'live workbench after Retry recovery',
      );
      await waitUntil(() => sseRes.size >= 1, 'live SSE connection after recovery');
      await sleep(300);
      assert.equal(count401, 0, 'recovered session must have 0 401s');
      assert.equal(await cdp.eval<boolean>(sid, `/Reconnecting/i.test(document.body.innerText || '')`), false);
      await saveShot(sid, 'recovered-live-dark-1440x900.png');

      // 4. Stale HttpOnly cookie blocking loopback auto-auth: one-shot logout recovers seamlessly to /.
      authMode = 'stale_cookie';
      await cdp.send('Network.setCookie', {
        name: 'imp_ui_device',
        value: 'stale',
        url: `${baseUrl}/stores/primary/`,
        path: '/stores/primary/',
        httpOnly: true,
      }, sid);
      // Count committed top-level navigations rather than non-preload server hits: once
      // sw.js activates, it can serve / directly from navigationPreload or its shell cache.
      const countRootNavs = (): number =>
        cdp!.topNavs.filter((u) => u.startsWith(`${baseUrl}/`) && new URL(u).pathname === '/').length;
      const navsBeforeStale = countRootNavs();
      const logoutsBeforeStale = logoutHits;
      await cdp.send('Page.navigate', { url: `${baseUrl}/` }, sid);
      await waitUntil(
        async () => countRootNavs() >= navsBeforeStale + 2 && await cdp!.eval<boolean>(sid, `Boolean(window.__wb) && !document.querySelector('[data-imp-auth-required="1"]')`).catch(() => false),
        'seamless stale-cookie auto-recovery',
      );
      await sleep(300);
      assert.equal(countRootNavs(), navsBeforeStale + 2, 'stale-cookie recovery must navigate exactly once');
      assert.equal(logoutHits, logoutsBeforeStale + 1, 'stale-cookie recovery must call logout once');

      // Zero uncaught promise rejections or SW fetch/preload warnings.
      const badLogs = cdp.logs.filter((l) =>
        /preloadResponse|FetchEvent.*promise was rejected|Uncaught \(in promise\)|Failed to fetch/i.test(l),
      );
      assert.deepEqual(badLogs, [], `unexpected console/log entries: ${JSON.stringify(badLogs)}`);
      assert.deepEqual(cdp.swErrors, [], `unexpected SW errors: ${JSON.stringify(cdp.swErrors)}`);
      const badExc = cdp.exceptions.filter((e) => /TypeError|Failed to fetch|Uncaught/i.test(e));
      assert.deepEqual(badExc, [], `unexpected runtime exceptions: ${JSON.stringify(badExc)}`);
    } finally {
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
      for (const r of sseRes) { try { r.end(); } catch { /* ignore */ } }
      for (const s of sockets) s.destroy();
      await new Promise<void>((r) => server.close(() => r()));
      // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
      try {
        await rm(userDataDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      } catch (rmErr) {
        cleanupErr = rmErr;
      }
    }
    if (cleanupErr !== undefined) throw cleanupErr;
  });
});
