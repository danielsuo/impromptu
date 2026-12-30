// Headless-Chrome CDP verification for BG-2 adaptive UI background updates:
// - Runtime tier selection (PWA vs browser vs iOS-Safari A2HS vs mocked native ImpHost
//   with zero dual subscription / zero SW sync in native host)
// - VAPID subscribe/unsubscribe + optimistic 0ms toggle + morphing toast + rollback
// - SW push -> badge + partitioned /api/push/delta IDB pre-warm + click deep-link
// - SW sync (imp-outbox-flush) with probeOp dedupe & 0 duplicate POSTs
// - Frame-0 native staged-delta ingestion skipping redundant refetch
// - Logout purge (<= 100 ms)
// - Density & layout checks across 1440x900, 443x862, 375x812 in LTR & RTL (IMP_REQUIRE_CDP=1).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-push-bg';

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MH = MANIFEST.asset_manifest_hash;
const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildHtml(origin: string): string {
  const base = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if (k.startsWith('ui/core/') && k.endsWith('.js')) {
      const r = k.slice('ui/core/'.length);
      imports[`@imp/core/${r}`] = `${base}/core/${r}`;
      imports[`@imp/core/${r.slice(0, -3)}`] = `${base}/core/${r}`;
    } else if (k.startsWith('ui/components/') && k.endsWith('.js')) {
      const r = k.slice('ui/components/'.length);
      imports[`@imp/components/${r}`] = `${base}/components/${r}`;
      imports[`@imp/components/${r.slice(0, -3)}`] = `${base}/components/${r}`;
    }
  }
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `<link rel="stylesheet" href="${base}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style nonce="${NONCE}">html, body, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host"></div>
<script type="module" nonce="${NONCE}">
import { signal } from '@imp/core/reactive.js';
import { createImpClient } from '@imp/core/host/client.js';
import { clearToasts } from '@imp/components/toast.js';
import * as platformMod from '@imp/core/host/platform.js';
import * as swMod from '@imp/core/sw.js';
import * as pushMod from '@plugin/workbench/push_client.js';
import * as settingsMod from '@plugin/workbench/settings.js';
import * as offlineMod from '@plugin/workbench/offline_cache.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, createImpClient, clearToasts, platformMod, swMod, pushMod, settingsMod, offlineMod };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  close(): void;
}

const readBody = (req: IncomingMessage): Promise<string> =>
  new Promise((res, rej) => {
    let buf = '';
    req.on('data', (c) => { buf += String(c); });
    req.on('end', () => res(buf));
    req.on('error', rej);
  });

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

const VIEWPORTS = [
  { name: 'd1440', width: 1440, height: 900, mobile: false },
  { name: 'm443', width: 443, height: 862, mobile: true },
  { name: 'm375', width: 375, height: 812, mobile: true },
] as const;

describe('BG-2 Adaptive UI Background Updates & Settings Notifications (CDP)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const subOps: Array<{ method: string; id: string; body?: unknown }> = [];
  const commitOps: string[] = [];
  const commitBodies: Array<Record<string, unknown>> = [];
  const probedOps: string[] = [];
  const bootHits: string[] = [];
  const sseClients = new Set<ServerResponse>();
  let deltaHits = 0;
  let sseHelloSeq = 10;
  let bootAsOfSeq = 10;
  let failNextPut = false;
  let serverPushEnabled = true;

  const vapidPubB64 = Buffer.alloc(65, 4).toString('base64url');
  const json = (res: ServerResponse, status: number, body: unknown): void => {
    res.writeHead(status, { 'content-type': MIME['.json']!, 'cache-control': 'private, no-store' });
    res.end(JSON.stringify(body));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    srv = createServer((req, res) => {
      void (async () => {
        const rawUrl = req.url ?? '/';
        const u = rawUrl.split('?')[0] ?? '/';
        const m = req.method ?? 'GET';
        if (u === '/') {
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:;`,
          });
          res.end(buildHtml(origin));
          return;
        }
        if (u === '/favicon.ico') { res.writeHead(204); res.end(); return; }
        if (u === '/api/hello') {
          json(res, 200, {
            ok: true,
            instance_id: 'inst_cdp',
            capabilities: serverPushEnabled ? ['push.webpush_v1', 'push.relay_e2ee_v1', 'push.relay_wake_v1'] : [],
            push: serverPushEnabled
              ? { enabled: true, modes: ['e2ee', 'wake'], webpush_vapid_pubkey: vapidPubB64 }
              : { enabled: false, modes: [], webpush_vapid_pubkey: null },
          });
          return;
        }
        if (u.startsWith('/api/push/subscriptions/')) {
          const id = decodeURIComponent(u.slice('/api/push/subscriptions/'.length));
          if (m === 'PUT') {
            const body = JSON.parse(await readBody(req));
            subOps.push({ method: 'PUT', id, body });
            if (failNextPut) {
              failNextPut = false;
              json(res, 500, { ok: false, error: 'simulated push sub error' });
              return;
            }
            json(res, 201, { id, transport: 'webpush', ok: true });
            return;
          }
          if (m === 'DELETE') {
            subOps.push({ method: 'DELETE', id });
            json(res, 200, { ok: true });
            return;
          }
        }
        if (u === '/api/push/delta') {
          deltaHits += 1;
          json(res, 200, {
            v: 1,
            instance_id: 'inst_cdp',
            store_id: 'default',
            store_uid: 'uid_cdp',
            schema_version: 1,
            since_seq: 10,
            head_seq: 30,
            events_floor_seq: 1,
            next_since: 30,
            has_more: false,
            truncated: false,
            resync_required: false,
            badges: { unread: 3, mentions: 1, waiting: 1, decide: 0 },
            messages: [{ id: 'msg-30', channel: 'main', author: 'lead', body: 'Ready', mentions_viewer: true, seq: 30, created_at: 1 }],
            threads: [],
            inbox: [],
            brief: [],
          });
          return;
        }
        if (u.startsWith('/api/ops/')) {
          const opId = decodeURIComponent(u.slice('/api/ops/'.length));
          probedOps.push(opId);
          if (opId === 'op-done') {
            json(res, 200, { status: 'committed', seq: 21 });
            return;
          }
          if (opId === 'op-cdp-unk') {
            json(res, 200, { status: 'unknown' });
            return;
          }
          json(res, 404, { status: 'not_found' });
          return;
        }
        if (u === '/api/commit' && m === 'POST') {
          const body = JSON.parse(await readBody(req)) as Record<string, unknown> & { client_op_id: string };
          commitOps.push(body.client_op_id);
          commitBodies.push(body);
          json(res, 200, { head_seq: 22 });
          return;
        }
        if (u === '/sw.js') {
          const swSrc = readFileSync(join(UI_DIR, 'core', 'dist', 'sw.js'), 'utf8')
            .replaceAll('__IMP_INSTANCE_ID__', 'inst_wb_pwa')
            .replaceAll('__IMP_BASE_PATH__', '')
            .replaceAll('__IMP_HOT_RELOAD__', '0');
          res.writeHead(200, { 'content-type': MIME['.js']!, 'service-worker-allowed': '/', 'cache-control': 'no-store' });
          res.end(swSrc);
          return;
        }
        if (u === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: 'uid_wb', schema_version: 1, head_seq: sseHelloSeq, events_floor_seq: 0 })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (u === '/api/boot') {
          bootHits.push(rawUrl);
          json(res, 200, {
            as_of_seq: bootAsOfSeq,
            store_uid: 'uid_wb',
            schema_version: 1,
            domain_revs: { tasks: bootAsOfSeq, channels: bootAsOfSeq },
            viewer_revs: {},
            chrome_summary: { seq: bootAsOfSeq, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0, open_approvals: 0, active_tasks: 0, tasks: null },
            active_seed: { view: 'none' },
          });
          return;
        }
        if (u === '/api/mvp/plugins') {
          json(res, 200, { ok: true, enabled: [], disabled: [], ui_version: 'cdp-v1', ui_assets: [] });
          return;
        }
        if (u === '/api/auth/logout' || u === '/api/auth/status') {
          json(res, 200, { ok: true, auth_required: false });
          return;
        }
        if (u === '/api/settings') {
          json(res, 200, {
            view: 'values', schemaHash: 'sh1',
            file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
            values: {}, sections: [], unmodeledSections: [], pendingRestartKeys: [], allowRestart: false,
          });
          return;
        }
        if (u === '/api/read' && m === 'POST') {
          json(res, 200, { Nodes: [], TableRows: [], Edges: [], Snapshot: { seq: sseHelloSeq, store_uid: 'uid_wb', schema_version: 1, events_floor_seq: 0, results: [] } });
          return;
        }
        if (u.startsWith('/api/')) {
          json(res, 200, { ok: true, items: [], sources: [], stores: [], ui_constructions: [] });
          return;
        }
        let fp: string | null = null;
        if (u.startsWith(`/assets/${MH}/`)) {
          fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
        } else if (u.startsWith('/plugin-assets/workbench/')) {
          const rel = u.slice('/plugin-assets/workbench/'.length);
          const dir = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
          const cand = resolve(dir, rel);
          if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
        }
        if (fp && existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
        res.writeHead(404);
        res.end('not found');
      })();
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-bg2-cdp-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        `--user-data-dir=${tmpDir}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 20_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const mm = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (mm) { clearTimeout(t); res(mm[1]!); }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome must expose a page target');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise<void>((r, rej) => {
      ws.addEventListener('open', () => r(), { once: true });
      ws.addEventListener('error', rej, { once: true });
    });
    let seq = 0;
    const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: Record<string, unknown>;
        error?: { message?: string };
      };
      if (m.id !== undefined) {
        const p = pending.get(m.id);
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(m.params?.['exceptionDetails'] ?? m.params));
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        consoleErrors.push(JSON.stringify(m.params?.['args']));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const evalJs = async <T>(expr: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, evalJs, close: () => ws.close() };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr.once('exit', r)), sleep(1500)]);
      if (chr.exitCode === null) chr.kill('SIGKILL');
    }
    for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
    sseClients.clear();
    if (srv) await new Promise<void>((r) => srv.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  async function navigateAndReady(): Promise<void> {
    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 8000;
    while (Date.now() < deadline) {
      if (await cdp.evalJs<boolean>('Boolean(window.__ready)')) return;
      await sleep(30);
    }
    throw new Error('Timed out waiting for __ready');
  }

  async function setPointerEmulation(coarse: boolean): Promise<void> {
    await cdp.send('Emulation.setTouchEmulationEnabled', coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.send('Emulation.setEmulatedMedia', {
      media: 'screen',
      features: coarse
        ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }, { name: 'hover', value: 'none' }]
        : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }, { name: 'hover', value: 'hover' }],
    });
  }

  async function waitForExpr(expr: string, label: string, timeoutMs = 4000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await cdp.evalJs<boolean>(`Boolean(${expr})`)) return;
      await sleep(15);
    }
    throw new Error(`Timed out waiting for ${label}`);
  }

  async function trustedClick(selector: string): Promise<void> {
    const pt = await cdp.evalJs<{ x: number; y: number; hit: string } | null>(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      const r = el.getBoundingClientRect();
      if (!(r.width > 0 && r.height > 0)) return null;
      const x = r.left + r.width / 2, y = r.top + r.height / 2;
      const top = document.elementFromPoint(x, y);
      const ok = Boolean(top && (top === el || el.contains(top)));
      return { x, y, hit: ok ? '' : (top ? top.tagName + '.' + top.className : 'null') };
    })()`);
    assert.ok(pt, `trustedClick target missing or zero-sized: ${selector}`);
    assert.equal(pt.hit, '', `trustedClick target ${selector} occluded by ${pt.hit}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', buttons: 0, clickCount: 1 });
  }

  async function trustedKey(key: string, code: string, windowsVirtualKeyCode: number): Promise<void> {
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode, nativeVirtualKeyCode: windowsVirtualKeyCode });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode, nativeVirtualKeyCode: windowsVirtualKeyCode });
  }

  it('verifies SW push -> badge + real IDB delta pre-warm + click deep-link, SW sync dedupe, native tier isolation & frame-0 delta in Chrome', async () => {
    deltaHits = 0;
    probedOps.length = 0;
    commitOps.length = 0;
    commitBodies.length = 0;
    await navigateAndReady();
    const res = await cdp.evalJs<{
      pwaLabel: string;
      nativeLabel: string;
      nativeWebPushSubCalls: number;
      nativeSwSyncCalls: number;
      swDeltaHeadSeq: number;
      swBadge: number | null;
      clickAction: string;
      clickUrl: string;
      syncFlushed: number;
      syncDeduped: number;
      frame0Accepted: boolean;
      frame0SkipRefetch: boolean;
      frame0FetchSkipped: boolean;
      purgeMs: number;
      stagedAfterPurge: unknown;
      ctxDbAfterPurge: boolean;
      cspCount: number;
    }>(`(async () => {
      const { platformMod, swMod, pushMod } = window.__mod;
      const badges = [];
      const opened = [];
      const shown = [];
      const mkSw = () => swMod.createSwController({
        origin: location.origin,
        instanceId: 'inst_cdp',
        caches: window.caches,
        indexedDB: window.indexedDB,
        registration: {
          showNotification: async (title, opts) => { shown.push({ title, opts }); },
          getNotifications: async () => [],
          pushManager: { getSubscription: async () => null },
        },
        setAppBadge: async (n) => { badges.push(n); },
        clearAppBadge: async () => { badges.push(0); },
        listClients: async () => [],
        openWindow: async (u) => { opened.push(u); },
      });
      await mkSw().setPushContext({ principalHash: 'ph_cdp', storeId: 'default', lastSeq: 10 });
      // Cold-wake fresh SW controller against real Chrome CacheStorage + IndexedDB.
      const swCold = mkSw();
      const pushRes = await swCold.handlePush({
        kind: 'mention',
        title: 'lead in #main',
        body: 'Check BG-2',
        route: { view: 'chat', channel: 'main', thread: 'msg-30' },
        badge: 4,
        seq: 30,
      });
      const staged = await mkSw().drainStagedDeltas();
      const clickRes = await swCold.handleNotificationClick({ data: shown[0].opts.data, close() {} });

      // Seed real IndexedDB outbox for SW Background Sync dedupe + SqlVal TablePut check.
      await new Promise((resolve, reject) => {
        const req = indexedDB.open('imp-ui-v2:inst_cdp:ph_cdp:default', 1);
        req.onsuccess = () => {
          const db = req.result;
          const tx = db.transaction('outbox', 'readwrite');
          const st = tx.objectStore('outbox');
          st.clear();
          st.put({ order: 0, entry: { clientOpId: 'op-done', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [], ops: [], baseSnapshot: {}, status: 'inflight', attempts: 1, createdAt: 1, needsProbe: true } });
          st.put({ order: 1, entry: { clientOpId: 'op-new', storeId: 'default', door: 'two-way', dependsOn: ['op-done'], preconditions: [], ops: [{ TablePut: { table: 'ui_read_markers', pk: 'rm:main', values: { id: 'rm:main', last_read_seq: 30 }, silent: true } }], baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: 2 } });
          tx.oncomplete = () => { db.close(); resolve(); };
          tx.onerror = () => reject(tx.error);
        };
        req.onerror = () => reject(req.error);
      });
      const syncRes = await mkSw().handleSync(swMod.SW_OUTBOX_SYNC_TAG);

      // Native ImpHost tier isolation + frame-0 staged delta ingestion.
      let nativeWebPushSubCalls = 0;
      let nativeSwSyncCalls = 0;
      let nativeEnabled = false;
      const nativePlatform = platformMod.createPlatformAdapter({
        host: Object.freeze({
          kind: 'ios',
          protocol: 'imp-host-v1',
          version: 1,
          bridgeVersion: 1,
          capabilities: new Set(['push.relay_e2ee_v1', 'push.relay_wake_v1', 'background.v1']),
          push: {
            getStatus: async () => nativeEnabled ? 'granted' : 'prompt',
            enable: async () => { nativeEnabled = true; return true; },
            disable: async () => { nativeEnabled = false; },
          },
          background: {
            setBadge: async () => true,
            clearBadge: async () => true,
            drainStagedDeltas: async () => [{
              v: 1, instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default',
              sinceSeq: 10, headSeq: 30, eventsFloorSeq: 1, resyncRequired: false,
              badges: { unread: 2, mentions: 1, waiting: 0, decide: 0 },
              messages: [], threads: [], inbox: [], brief: [],
            }],
            onStagedDelta: () => () => {},
            handoffOutbox: async () => true,
            clearStagedDeltas: async () => {},
          },
        }),
        window: null, document: null, navigator: null,
      });
      const fakeReg = {
        pushManager: {
          getSubscription: async () => null,
          subscribe: async () => { nativeWebPushSubCalls += 1; return { endpoint: 'https://push.test/1' }; },
        },
        sync: { register: async () => { nativeSwSyncCalls += 1; } },
      };
      const nativeCtrl = pushMod.createPushController({
        platform: nativePlatform,
        instanceId: 'inst_cdp',
        principalHash: 'ph_cdp',
        storeId: 'default',
        getRegistration: async () => fakeReg,
      });
      const nativeSnap = await nativeCtrl.refresh();
      await nativeCtrl.enable('e2ee');
      await nativeCtrl.requestBackgroundOutboxSync([{ clientOpId: 'op-n', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1 }]);
      const drained = await nativeCtrl.drainStagedDeltas(12);
      const skipFetch = await nativeCtrl.fetchDeltaIfNeeded(30, 12);

      // PWA detection.
      const fakePwaWin = {
        origin: location.origin,
        PushManager: function() {},
        Notification: { permission: 'default', requestPermission: async () => 'granted' },
        matchMedia: (q) => ({ matches: q.includes('standalone') }),
      };
      fakePwaWin.top = fakePwaWin;
      const pwaCtrl = pushMod.createPushController({
        platform: platformMod.createPlatformAdapter({ host: null, window: fakePwaWin, document: null, navigator: { userAgent: 'Chrome/130' } }),
        window: fakePwaWin,
        navigator: { userAgent: 'Chrome/130', setAppBadge: async () => {}, clearAppBadge: async () => {} },
        instanceId: 'inst_cdp',
        principalHash: 'ph_cdp',
        storeId: 'default',
        getRegistration: async () => fakeReg,
      });
      const pwaSnap = await pwaCtrl.refresh();

      // <= 100 ms PURGE_AUTH wipe from a fresh cold SW controller.
      const t0 = performance.now();
      await mkSw().purgeAuth();
      const purgeMs = performance.now() - t0;
      const stagedAfterPurge = await mkSw().drainStagedDeltas('ph_cdp', 'default');
      const ctxDbAfterPurge = (await indexedDB.databases()).some((d) => d.name === 'imp-sw-ctx-v2:inst_cdp');

      return {
        pwaLabel: pwaSnap.runtimeLabel,
        nativeLabel: nativeSnap.runtimeLabel,
        nativeWebPushSubCalls,
        nativeSwSyncCalls,
        swDeltaHeadSeq: staged ? staged.head_seq : -1,
        swBadge: pushRes.badge ?? null,
        clickAction: clickRes.action,
        clickUrl: clickRes.url ?? '',
        syncFlushed: syncRes.flushed,
        syncDeduped: syncRes.deduped,
        frame0Accepted: Boolean(drained[0]?.accepted),
        frame0SkipRefetch: Boolean(drained[0]?.skipRefetch),
        frame0FetchSkipped: skipFetch.skipped && !skipFetch.fetched,
        purgeMs,
        stagedAfterPurge,
        ctxDbAfterPurge,
        cspCount: window.__cspViolations.length,
      };
    })()`);

    assert.equal(res.pwaLabel, 'Installed PWA');
    assert.equal(res.nativeLabel, 'Native app');
    assert.equal(res.nativeWebPushSubCalls, 0);
    assert.equal(res.nativeSwSyncCalls, 0);
    assert.equal(res.swDeltaHeadSeq, 30);
    assert.equal(res.swBadge, 4);
    assert.equal(res.clickAction, 'opened');
    assert.match(res.clickUrl, /\?view=chat&channel=main&thread=msg-30$/);
    assert.equal(res.syncDeduped, 1);
    assert.equal(res.syncFlushed, 1);
    assert.deepEqual(probedOps, ['op-done']);
    assert.deepEqual(commitOps, ['op-new']);
    assert.deepEqual(commitBodies[0]?.['ops'], [{
      TablePut: {
        table: 'ui_read_markers',
        pk: { Text: 'rm:main' },
        values: { id: { Text: 'rm:main' }, last_read_seq: { Int: 30 } },
        silent: true,
      },
    }]);
    assert.equal(res.frame0Accepted, true);
    assert.equal(res.frame0SkipRefetch, true);
    assert.equal(res.frame0FetchSkipped, true);
    assert.equal(deltaHits, 1, 'frame-0 staged delta must skip redundant /api/push/delta refetch');
    assert.ok(res.purgeMs < 100, `expected purge < 100 ms, got ${res.purgeMs}`);
    assert.equal(res.stagedAfterPurge, null);
    assert.equal(res.ctxDbAfterPurge, false);
    assert.equal(res.cspCount, 0);
  });

  it('verifies mountWorkbench shell staged-delta fencing, background.{delta,outbox}_v1, ReadCache reconnect preservation, and PWA SW drain', async () => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await setPointerEmulation(false);
    sseHelloSeq = 10;
    bootAsOfSeq = 10;
    bootHits.length = 0;
    await navigateAndReady();

    // 1. Native host with granular background.delta_v1 + background.outbox_v1 (no background.v1):
    //    rejects empty principalHash, persists/exposes fenced stagedDelta + badge, hands off outbox,
    //    and preserves ReadCache handleSseReconnect when SSE hello advances to the staged head_seq.
    await cdp.evalJs(`(async () => {
      const { createImpClient, platformMod, offlineMod } = window.__mod;
      const wbMod = await import('@plugin/workbench/index.js');
      const setMeta = (name, content) => {
        let m = document.querySelector('meta[name="' + name + '"]');
        if (!m) { m = document.createElement('meta'); m.name = name; document.head.append(m); }
        m.content = content;
      };
      setMeta('imp-instance-id', 'inst_wb_nat');
      setMeta('imp-user-name', 'alice');
      const ph = offlineMod.computePrincipalHash('alice', false);
      const badges = [];
      const handoffs = [];
      const listeners = new Set();
      window.__nat = { ph, badges, handoffs, listeners };
      const pa = platformMod.createPlatformAdapter({
        host: Object.freeze({
          kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
          capabilities: new Set(['background.delta_v1', 'background.outbox_v1']),
          background: {
            setBadge: async (n) => { badges.push(n); return true; },
            clearBadge: async () => { badges.push(0); return true; },
            drainStagedDeltas: async () => [
              {
                v: 1, instanceId: 'inst_wb_nat', principalHash: '', storeId: 'default', storeUid: 'uid_wb',
                sinceSeq: 0, headSeq: 99, eventsFloorSeq: 0, resyncRequired: false,
                badges: { unread: 9, mentions: 0, waiting: 0, decide: 0 },
                messages: [{ id: 'bad-empty-ph' }], threads: [], inbox: [], brief: [],
              },
              {
                v: 1, instanceId: 'inst_wb_nat', principalHash: ph, storeId: 'default', storeUid: 'uid_wb',
                sinceSeq: 0, headSeq: 20, eventsFloorSeq: 0, resyncRequired: false,
                badges: { unread: 2, mentions: 0, waiting: 2, decide: 1 },
                messages: [{ id: 'm-20', body: 'staged', seq: 20 }], threads: [], inbox: [], brief: [],
              },
            ],
            onStagedDelta: (fn) => { listeners.add(fn); return () => listeners.delete(fn); },
            handoffOutbox: async (items) => { handoffs.push(items.map((i) => i.clientOpId)); return true; },
            clearStagedDeltas: async () => {},
          },
        }),
        window: null, document: null, navigator: null,
      });
      const host = document.getElementById('host');
      host.replaceChildren();
      window.__wb = wbMod.mountWorkbench(host, {
        platformAdapter: pa,
        client: createImpClient({ instanceId: 'inst_wb_nat', useSharedWorker: false }),
        connectEvents: true,
        loadPlugins: false,
      });
    })()`);

    await waitForExpr('window.__wb?.stagedDelta?.peek()?.headSeq === 20', 'native stagedDelta headSeq=20');
    await waitForExpr('window.__wb?.readCache?.stats("default")?.revConfirmed === true', 'initial ReadCache boot');
    const bootsBefore = bootHits.length;
    // Emit a live SSE hello advancing from 10 -> 20 (matching stagedDelta.headSeq); ReadCache must still reconcile.
    bootAsOfSeq = 20;
    sseHelloSeq = 20;
    for (const r of sseClients) {
      r.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: 'uid_wb', schema_version: 1, head_seq: 20, events_floor_seq: 0 })}\n\n`);
    }
    const deadline = Date.now() + 4000;
    while (Date.now() < deadline && bootHits.length <= bootsBefore) await sleep(20);
    assert.ok(bootHits.length > bootsBefore, `expected ReadCache handleSseReconnect /api/boot fetch (before=${bootsBefore}, hits=${JSON.stringify(bootHits)})`);

    // Verify persisted IDB staged delta, live onStagedDelta, outbox handoff, and synchronous signOut L1 wipe.
    const natRes = await cdp.evalJs<{
      idbHeadSeq: number | null;
      liveHeadSeq: number | null;
      badges: number[];
      handoffs: string[][];
      l1ClearedSync: boolean;
      stagedClearedSync: boolean;
    }>(`(async () => {
      const { swMod, offlineMod } = window.__mod;
      const wb = window.__wb;
      const { ph, badges, handoffs, listeners } = window.__nat;
      const readIdb = () => new Promise((res, rej) => {
        const rq = indexedDB.open('imp-ui-v2:inst_wb_nat:' + encodeURIComponent(ph) + ':default', 1);
        rq.onsuccess = () => {
          const db = rq.result;
          const g = db.transaction('local', 'readonly').objectStore('local').get(swMod.SW_STAGED_DELTA_KEY);
          g.onsuccess = () => { db.close(); res(g.result?.value?.headSeq ?? null); };
          g.onerror = () => { db.close(); rej(g.error); };
        };
        rq.onerror = () => rej(rq.error);
      });
      let idbHeadSeq = null;
      for (let i = 0; i < 40 && idbHeadSeq !== 20; i++) { idbHeadSeq = await readIdb(); if (idbHeadSeq !== 20) await new Promise((r) => setTimeout(r, 15)); }
      // Reject legacy raw human:owner / email hashes, distinct bob, wrong storeId, wrong storeUid, and wrong instanceId.
      const rejectedDeltas = [
        { principalHash: offlineMod.computePrincipalHash('human:owner', true), headSeq: 91 },
        { principalHash: offlineMod.computePrincipalHash('human:Alice@Example.com', true), headSeq: 92 },
        { principalHash: offlineMod.computePrincipalHash('bob', true), headSeq: 93 },
        { principalHash: ph, storeId: 'extra', headSeq: 94 },
        { principalHash: ph, storeUid: 'uid_other', headSeq: 95 },
        { principalHash: ph, instanceId: 'inst_other', headSeq: 96 },
      ];
      for (const bad of rejectedDeltas) {
        for (const fn of listeners) {
          fn({
            v: 1, instanceId: 'inst_wb_nat', storeId: 'default', storeUid: 'uid_wb',
            sinceSeq: 20, eventsFloorSeq: 0, resyncRequired: false,
            badges: { unread: 9, mentions: 0, waiting: 0, decide: 0 }, messages: [], threads: [], inbox: [], brief: [],
            ...bad,
          });
        }
      }
      if (wb.stagedDelta.peek()?.headSeq !== 20) {
        throw new Error('unexpectedly ingested mismatched staged delta: ' + wb.stagedDelta.peek()?.headSeq);
      }
      for (const fn of listeners) {
        fn({
          v: 1, instanceId: 'inst_wb_nat', principalHash: ph, storeId: 'default', storeUid: 'uid_wb',
          sinceSeq: 20, headSeq: 25, eventsFloorSeq: 0, hasMore: true, resyncRequired: false,
          badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 }, messages: [], threads: [], inbox: [], brief: [],
        });
      }
      const liveHeadSeq = wb.stagedDelta.peek()?.headSeq ?? null;
      wb.setOnline(false);
      await wb.state.enqueue({
        clientOpId: 'op-nat-ho', door: 'two-way', preconditions: [],
        ops: [{ TablePut: { table: 'ui_read_markers', pk: 'rm:1', values: { id: 'rm:1', last_read_seq: 25 }, silent: true } }],
      });
      for (let i = 0; i < 40 && !handoffs.length; i++) await new Promise((r) => setTimeout(r, 15));
      await wb.offlineCache.putPage({ key: 'snap:bg2_probe', scopeKey: 'snap:bg2_probe', kind: 'snap', payload: { ok: true } });
      const part = wb.offlineCache.partition;
      const soP = wb.signOut({ navigate: false });
      const l1ClearedSync = wb.offlineCache.peekPage('snap:bg2_probe', part) === null;
      const stagedClearedSync = wb.stagedDelta.peek() === null;
      await soP;
      return { idbHeadSeq, liveHeadSeq, badges, handoffs, l1ClearedSync, stagedClearedSync };
    })()`);
    assert.equal(natRes.idbHeadSeq, 20);
    assert.equal(natRes.liveHeadSeq, 25);
    assert.ok(natRes.badges.includes(4), `expected unread+max(waiting,decide)=4, got ${JSON.stringify(natRes.badges)}`);
    assert.ok(natRes.handoffs.some((xs) => xs.includes('op-nat-ho')), `expected background.outbox_v1 handoff, got ${JSON.stringify(natRes.handoffs)}`);
    assert.equal(natRes.l1ClearedSync, true, 'signOut must clear offlineCache L1 synchronously');
    assert.equal(natRes.stagedClearedSync, true, 'signOut must clear stagedDelta synchronously');

    // 1b. Native ImpHost outbox payload handoff (wire-encoded commit + blob, one-way & oversized
    //     hint-only fallback), paginated drainOutboxReceipts + onOutboxReceipts reconciliation
    //     with 0 duplicate /api/commit POSTs, storeId mismatch & post-signOut drop, and frame no-op.
    commitOps.length = 0;
    commitBodies.length = 0;
    probedOps.length = 0;
    sseHelloSeq = 20;
    bootAsOfSeq = 20;
    await navigateAndReady();
    const obRes = await cdp.evalJs<{
      handoffByOp: Record<string, { hasOps: boolean; hasBlob: boolean; needsProbe: boolean; firstOp?: unknown }>;
      drainCalls: number;
      statuses: Record<string, string | null>;
      otherStoreStatus: string | null;
      lateStatusAfterSignOut: string | null;
      frameHandoff: boolean;
      frameReceiptsLen: number;
      cspCount: number;
    }>(`(async () => {
      const { createImpClient, platformMod } = window.__mod;
      const wbMod = await import('@plugin/workbench/index.js');
      const setMeta = (name, content) => {
        let m = document.querySelector('meta[name="' + name + '"]');
        if (!m) { m = document.createElement('meta'); m.name = name; document.head.append(m); }
        m.content = content;
      };
      setMeta('imp-instance-id', 'inst_wb_ob');
      setMeta('imp-user-name', 'alice');

      const handoffItems = [];
      const rcptListeners = new Set();
      const resumeListeners = new Set();
      const rcptPages = [];
      let drainCalls = 0;

      const hostObj = Object.freeze({
        kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
        capabilities: new Set(['background.outbox_v1', 'lifecycle.v1']),
        lifecycle: {
          onResume: (fn) => { resumeListeners.add(fn); return () => resumeListeners.delete(fn); },
          onPause: () => () => {},
          onNetworkChange: () => () => {},
          onDeepLink: () => () => {},
          onMemoryWarning: () => () => {},
        },
        background: {
          setBadge: async () => true,
          clearBadge: async () => true,
          drainStagedDeltas: async () => [],
          onStagedDelta: () => () => {},
          handoffOutbox: async (items) => { handoffItems.push(...items); return true; },
          drainOutboxReceipts: async () => { drainCalls += 1; return rcptPages.shift() ?? []; },
          onOutboxReceipts: (fn) => { rcptListeners.add(fn); return () => rcptListeners.delete(fn); },
          clearStagedDeltas: async () => {},
        },
      });
      const pa = platformMod.createPlatformAdapter({ host: hostObj, window: null, document: null, navigator: null });
      const hostEl = document.getElementById('host');
      hostEl.replaceChildren();
      const wb = wbMod.mountWorkbench(hostEl, {
        platformAdapter: pa,
        client: createImpClient({ instanceId: 'inst_wb_ob', useSharedWorker: false }),
        connectEvents: true,
        loadPlugins: false,
      });
      await wb.state.ready;
      for (let i = 0; i < 80 && wb.state.sync.peek().phase !== 'live'; i++) {
        await new Promise((r) => setTimeout(r, 20));
      }

      // Pause network after initial SSE hello so outbox ops stay queued locally while handing off to ImpHost.
      wb.setOnline(false);

      const stagedBlob = await wb.offlineCache.stageBlob(new Blob(['hello-bg'], { type: 'text/plain' }), {
        pinRef: 'draft:bg-test', filename: 'bg.txt', mime: 'text/plain',
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-ack', door: 'two-way', preconditions: [],
        ops: [{ TablePut: { table: 'ui_read_markers', pk: 'rm:bg', values: { id: 'rm:bg', last_read_seq: 44 }, silent: true } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-cf', door: 'two-way', preconditions: [],
        ops: [{ PatchNode: { id: 'n-cf', patch: { title: 'cf' } } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-fail', door: 'two-way', preconditions: [],
        ops: [{ PatchNode: { id: 'n-fail', patch: { title: 'fail' } } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-unk', door: 'two-way', preconditions: [],
        ops: [{ PatchNode: { id: 'n-unk', patch: { title: 'unk' } } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-nf', door: 'two-way', preconditions: [],
        ops: [{ PatchNode: { id: 'n-nf', patch: { title: 'nf' } } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-big', door: 'two-way', preconditions: [],
        ops: [{ PutNode: { id: 'n-big', body: { text: 'B'.repeat(70000) } } }],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-blob', door: 'two-way', ops: [],
        action: { kind: 'blob.upload', payload: { blobId: stagedBlob.id, filename: 'bg.txt', mime: 'text/plain', size: stagedBlob.size } },
        blobRefs: [stagedBlob.id],
      });
      await wb.state.enqueue({
        clientOpId: 'op-cdp-other-store', door: 'two-way', preconditions: [],
        ops: [{ PatchNode: { id: 'n-os', patch: { title: 'os' } } }],
      });

      // Wait for all 8 items to be handed off to mocked ImpHost.
      const wantIds = ['op-cdp-ack', 'op-cdp-cf', 'op-cdp-fail', 'op-cdp-unk', 'op-cdp-nf', 'op-cdp-big', 'op-cdp-blob', 'op-cdp-other-store'];
      for (let i = 0; i < 60 && !wantIds.every((id) => handoffItems.some((x) => x.clientOpId === id)); i++) {
        await new Promise((r) => setTimeout(r, 20));
      }
      // Also verify one-way payload stripping directly through PlatformAdapter.
      await pa.background.handoffOutbox([{
        clientOpId: 'op-cdp-1w', storeId: 'default', door: 'one-way', kind: 'commit', createdAt: 50,
        needsProbe: true, ops: [{ DeleteNode: { id: 'n-1w' } }],
      }]);

      const handoffByOp = {};
      for (const it of handoffItems) {
        handoffByOp[it.clientOpId] = {
          hasOps: Array.isArray(it.ops) && it.ops.length > 0,
          hasBlob: typeof it.blobBase64 === 'string' && it.blobBase64.length > 0,
          needsProbe: it.needsProbe === true,
          ...(Array.isArray(it.ops) && it.ops.length > 0 ? { firstOp: it.ops[0] } : {}),
        };
      }

      // Queue 2 paginated receipt pages + live push duplicate for op-cdp-ack + mismatched storeId receipt.
      rcptPages.push(
        [
          { clientOpId: 'op-cdp-ack', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 44, httpStatus: 200, settledAtMs: 500 },
          { clientOpId: 'op-cdp-cf', storeId: 'default', kind: 'commit', status: 'conflict', deduped: false, httpStatus: 409, settledAtMs: 501 },
          { clientOpId: 'op-cdp-blob', storeId: 'default', kind: 'blob.upload', status: 'acked', deduped: false, blobId: stagedBlob.id, httpStatus: 201, settledAtMs: 502 },
        ],
        [
          { clientOpId: 'op-cdp-fail', storeId: 'default', kind: 'commit', status: 'failed', deduped: false, httpStatus: 400, settledAtMs: 503 },
          { clientOpId: 'op-cdp-unk', storeId: 'default', kind: 'commit', status: 'unknown', deduped: false, settledAtMs: 504 },
          { clientOpId: 'op-cdp-nf', storeId: 'default', kind: 'commit', status: 'not_found', deduped: false, httpStatus: 404, settledAtMs: 505 },
          { clientOpId: 'op-cdp-big', storeId: 'default', kind: 'commit', status: 'acked', deduped: true, seq: 45, httpStatus: 200, settledAtMs: 506 },
          { clientOpId: 'op-cdp-other-store', storeId: 'other_store', kind: 'commit', status: 'acked', deduped: false, seq: 99, httpStatus: 200, settledAtMs: 507 },
        ],
      );
      // Emit op-cdp-ack via onOutboxReceipts first, then bring workbench online to trigger paginated drain + retry.
      for (const fn of rcptListeners) {
        fn([{ clientOpId: 'op-cdp-ack', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 44, httpStatus: 200, settledAtMs: 500 }]);
      }
      const callsBefore = drainCalls;
      wb.setOnline(true);
      for (let i = 0; i < 80; i++) {
        const ob = wb.state.outbox.peek();
        const cf = ob.find((e) => e.clientOpId === 'op-cdp-cf')?.status;
        const fl = ob.find((e) => e.clientOpId === 'op-cdp-fail')?.status;
        const uk = ob.find((e) => e.clientOpId === 'op-cdp-unk')?.status;
        if (cf === 'conflict' && fl === 'failed' && uk === 'unknown' && drainCalls >= callsBefore + 3) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      // Give state drain a brief tick to verify zero duplicate /api/commit POSTs for settled ops.
      await new Promise((r) => setTimeout(r, 80));
      const snap = wb.state.outbox.peek();
      const stOf = (id) => snap.find((e) => e.clientOpId === id)?.status ?? null;
      const statuses = {
        ack: stOf('op-cdp-ack'),
        cf: stOf('op-cdp-cf'),
        fail: stOf('op-cdp-fail'),
        unk: stOf('op-cdp-unk'),
        nf: stOf('op-cdp-nf'),
        big: stOf('op-cdp-big'),
        blob: stOf('op-cdp-blob'),
      };
      const otherStoreStatus = stOf('op-cdp-other-store');

      // Sign out, then emit a late receipt -> must be dropped without crashing or mutating outbox.
      await wb.signOut({ navigate: false });
      for (const fn of rcptListeners) {
        fn([{ clientOpId: 'op-cdp-cf', storeId: 'default', kind: 'commit', status: 'acked', deduped: false, seq: 100, settledAtMs: 900 }]);
      }
      await new Promise((r) => setTimeout(r, 20));
      const lateStatusAfterSignOut = wb.state.outbox.peek().find((e) => e.clientOpId === 'op-cdp-cf')?.status ?? null;

      // Sandboxed <imp-frame> strictly withholds handoffOutbox & drainOutboxReceipts.
      const frameWin = { origin: 'null', top: {} };
      const framePa = platformMod.createPlatformAdapter({ host: hostObj, window: frameWin, document: null, navigator: null });
      const frameHandoff = await framePa.background.handoffOutbox([{
        clientOpId: 'op-frame-cdp', storeId: 'default', door: 'two-way', kind: 'commit', createdAt: 1, ops: [{ DeleteNode: { id: 'x' } }],
      }]);
      const frameReceiptsLen = (await framePa.background.drainOutboxReceipts()).length;

      return {
        handoffByOp,
        drainCalls: drainCalls - callsBefore,
        statuses,
        otherStoreStatus,
        lateStatusAfterSignOut,
        frameHandoff,
        frameReceiptsLen,
        cspCount: window.__cspViolations.length,
      };
    })()`);

    assert.equal(obRes.handoffByOp['op-cdp-ack']?.hasOps, true, 'eligible commit must forward wire-encoded ops');
    assert.deepEqual(obRes.handoffByOp['op-cdp-ack']?.firstOp, {
      TablePut: {
        table: 'ui_read_markers',
        pk: { Text: 'rm:bg' },
        values: { id: { Text: 'rm:bg' }, last_read_seq: { Int: 44 } },
        silent: true,
      },
    });
    assert.equal(obRes.handoffByOp['op-cdp-blob']?.hasBlob, true, 'eligible small blob must forward base64 payload');
    assert.equal(obRes.handoffByOp['op-cdp-big']?.hasOps, false, 'oversized >64 KiB commit must downgrade to probe-only hint');
    assert.equal(obRes.handoffByOp['op-cdp-1w']?.hasOps, false, 'one-way op must never forward payload');
    assert.equal(obRes.drainCalls >= 3, true, `expected >= 3 paginated drain calls, got ${obRes.drainCalls}`);
    assert.equal(obRes.statuses['cf'], 'conflict');
    assert.equal(obRes.statuses['fail'], 'failed');
    assert.equal(obRes.statuses['unk'], 'unknown');
    assert.ok(obRes.statuses['ack'] === 'acked' || obRes.statuses['ack'] === null);
    assert.ok(obRes.statuses['big'] === 'acked' || obRes.statuses['big'] === null);
    assert.ok(obRes.statuses['blob'] === 'acked' || obRes.statuses['blob'] === null);
    assert.equal(commitOps.includes('op-cdp-ack'), false, 'acked receipt must cause 0 duplicate /api/commit POSTs');
    assert.equal(commitOps.includes('op-cdp-cf'), false, 'conflict receipt must cause 0 duplicate /api/commit POSTs');
    assert.equal(commitOps.includes('op-cdp-fail'), false, 'failed receipt must cause 0 duplicate /api/commit POSTs');
    assert.equal(commitOps.includes('op-cdp-unk'), false, 'unknown receipt must cause 0 duplicate /api/commit POSTs');
    assert.equal(commitOps.includes('op-cdp-nf'), true, 'not_found receipt on fresh two-way op must allow foreground /api/commit');
    assert.ok(obRes.statuses['nf'] === 'acked' || obRes.statuses['nf'] === null);
    assert.equal(commitOps.includes('op-cdp-big'), false, 'hint-acked receipt must cause 0 duplicate /api/commit POSTs');
    assert.equal(obRes.otherStoreStatus === 'acked' || obRes.otherStoreStatus === null, true, 'mismatched-store receipt was ignored so normal foreground commit ran for op-cdp-other-store');
    assert.equal(commitOps.includes('op-cdp-other-store'), true, 'mismatched-store receipt must not prevent foreground commit');
    assert.equal(obRes.lateStatusAfterSignOut, null, 'late receipt after signOut must be dropped');
    assert.equal(obRes.frameHandoff, false);
    assert.equal(obRes.frameReceiptsLen, 0);
    assert.equal(obRes.cspCount, 0);

    // 2. PWA/browser mode: real /sw.js registration drains pre-warmed IDB staged delta on boot
    //    and re-drains on STAGED_DELTA_READY, then unregisters cleanly on signOut.
    sseHelloSeq = 10;
    bootAsOfSeq = 10;
    await navigateAndReady();
    const pwaRes = await cdp.evalJs<{ bootHeadSeq: number | null; readyHeadSeq: number | null }>(`(async () => {
      const { createImpClient, swMod, offlineMod } = window.__mod;
      const wbMod = await import('@plugin/workbench/index.js');
      const setMeta = (name, content) => {
        let m = document.querySelector('meta[name="' + name + '"]');
        if (!m) { m = document.createElement('meta'); m.name = name; document.head.append(m); }
        m.content = content;
      };
      setMeta('imp-instance-id', 'inst_wb_pwa');
      setMeta('imp-user-name', 'alice');
      const ph = offlineMod.computePrincipalHash('alice', false);
      const seedDelta = async (seq) => {
        const sw = swMod.createSwController({
          origin: location.origin, instanceId: 'inst_wb_pwa', caches: window.caches, indexedDB: window.indexedDB,
          fetch: async () => new Response(JSON.stringify({
            v: 1, instance_id: 'inst_wb_pwa', store_id: 'default', store_uid: 'uid_wb', schema_version: 1,
            since_seq: 10, head_seq: seq, events_floor_seq: 0, next_since: seq,
            has_more: false, truncated: false, resync_required: false,
            badges: { unread: 2, mentions: 0, waiting: 1, decide: 1 },
            messages: [{ id: 'm-' + seq, seq }], threads: [], inbox: [], brief: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } }),
        });
        await sw.setPushContext({ principalHash: ph, storeId: 'default', lastSeq: 10 });
        await sw.handlePeriodicSync(swMod.SW_DELTA_PERIODIC_TAG);
      };
      await seedDelta(15);
      const host = document.getElementById('host');
      host.replaceChildren();
      const wb = wbMod.mountWorkbench(host, {
        client: createImpClient({ instanceId: 'inst_wb_pwa', useSharedWorker: false }),
        connectEvents: true,
        loadPlugins: true,
      });
      const waitSeq = async (want) => {
        const end = performance.now() + 5000;
        while (performance.now() < end) {
          if (wb.stagedDelta.peek()?.headSeq === want) return want;
          await new Promise((r) => setTimeout(r, 25));
        }
        return wb.stagedDelta.peek()?.headSeq ?? null;
      };
      const bootHeadSeq = await waitSeq(15);
      await seedDelta(22);
      navigator.serviceWorker.dispatchEvent(new MessageEvent('message', {
        data: { type: 'STAGED_DELTA_READY', storeId: 'default', headSeq: 22 },
      }));
      const readyHeadSeq = await waitSeq(22);
      await wb.signOut({ navigate: false, disconnect: true });
      for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister();
      return { bootHeadSeq, readyHeadSeq };
    })()`);
    assert.equal(pwaRes.bootHeadSeq, 15, 'PWA shell must drain SW-staged delta on boot');
    assert.equal(pwaRes.readyHeadSeq, 22, 'PWA shell must re-drain SW-staged delta on STAGED_DELTA_READY');

    // 3. RC S10b real-Chrome CDP: SW Option B wake stages stagedSyncJson -> ReadCache ingests
    //    into rc:v1:post:query:... + pm: -> cached incoming_tree serves with 0 network calls, and
    //    local[SW_STAGED_DELTA_KEY] strips stagedSyncJson afterward (plus native pagination <= 8).
    await navigateAndReady();
    const s10bRes = await cdp.evalJs<{
      swPrewarmed: boolean;
      rawHadSyncJson: boolean;
      cachedStatus: number;
      cachedReplyId: string | null;
      netCallsOnRead: number;
      pageCount: number;
      pmCount: number;
      localHasSyncAfterStrip: boolean;
      localHeadSeqAfterStrip: number | null;
      nativePages: number;
      cspCount: number;
    }>(`(async () => {
      const { swMod, platformMod, pushMod, offlineMod, createImpClient } = window.__mod;
      const { createIdbStorage } = await import('@imp/core/idb.js');
      const ph = offlineMod.computePrincipalHash('alice', false);
      const tq = pushMod.STAGED_TREE_QUERY_DEFAULTS;
      const etag = 'W/"query:uid_s10b_cdp:vs_alice:40:2:qcdp"';
      const sw = swMod.createSwController({
        origin: location.origin,
        instanceId: 'inst_s10b_cdp',
        caches: window.caches,
        indexedDB: window.indexedDB,
        registration: { showNotification: async () => {}, getNotifications: async () => [] },
        listClients: async () => [],
        fetch: async (input) => {
          const req = input instanceof Request ? input : new Request(String(input));
          if (req.url.includes('/api/push/delta')) {
            return new Response(JSON.stringify({
              v: 1, instance_id: 'inst_s10b_cdp', store_id: 'default', store_uid: 'uid_s10b_cdp', schema_version: 1,
              since_seq: 10, head_seq: 40, events_floor_seq: 1, next_since: 40,
              has_more: false, truncated: false, resync_required: false,
              badges: { unread: 1, mentions: 1, waiting: 0, decide: 0 },
              messages: [], threads: [], inbox: [], brief: [], events: [],
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (req.url.endsWith('/stores/default/api/v1/query') && req.method === 'POST') {
            const b = JSON.parse(await req.text());
            if (b.op === 'events_page') {
              return new Response(JSON.stringify({
                result: {
                  store_uid: 'uid_s10b_cdp', schema_version: 1, rev_epoch: 'ep_cdp_1', acl_epoch: 2,
                  since_seq: 10, head_seq: 40, events_floor_seq: 1, next_since: 40,
                  has_more: false, truncated: false, resync_required: false,
                  events: [{ seq: 40, kind: 'edge.put', payload: { kind: 'replies_to', src: 'node:rep-40', dst: 'node:th-cdp' } }],
                },
              }), { status: 200, headers: { 'content-type': 'application/json' } });
            }
            if (b.op === 'incoming_trees') {
              return new Response(JSON.stringify({
                result: {
                  store_uid: 'uid_s10b_cdp', schema_version: 1, rev_epoch: 'ep_cdp_1', acl_epoch: 2, head_seq: 40,
                  trees: [{
                    root_id: 'th-cdp',
                    result: { items: [{ id: 'rep-40', body: { body: 'from-sw-wake' }, tags: ['message'] }], has_more: false },
                    etag,
                    body_truncated: false,
                  }],
                  missing: [], has_more: false, truncated: false, remaining_root_ids: [],
                },
              }), { status: 200, headers: { 'content-type': 'application/json' } });
            }
          }
          return new Response('not found', { status: 404 });
        },
      });
      await sw.setPushContext({
        principalHash: ph, storeId: 'default', lastSeq: 10,
        storeApiBase: '/stores/default', storeUid: 'uid_s10b_cdp', schemaVersion: 1,
        revEpoch: 'ep_cdp_1', aclEpoch: 2, viewerScope: 'vs_alice', treeQuery: tq,
      });
      const pushRes = await sw.handlePush({
        v: 1, kind: 'mention', title: 'Wake', body: 'New reply', badge: 2, seq: 40,
        route: { view: 'chat', channel: 'main', thread: 'th-cdp' },
      });
      const raw = await sw.drainStagedDeltas(ph, 'default');
      const norm = platformMod.normalizeStagedDelta(raw);
      const idb = createIdbStorage({ instanceId: 'inst_s10b_cdp', principalHash: ph, storeId: 'default', indexedDB: window.indexedDB });
      const oc = offlineMod.createOfflineCache({ idb, client: createImpClient({ baseUrl: '' }), isOnline: () => true });
      let netCallsOnRead = 0;
      const rc = offlineMod.createReadCache({
        baseOrigin: location.origin,
        storeBases: [{ id: 'default', url: '/stores/default' }],
        l2: oc,
        isOnline: () => true,
        transport: async () => { netCallsOnRead += 1; return new Response('boom', { status: 500 }); },
      });
      await pushMod.ingestStagedSyncIntoReadCache(norm, rc, {
        storeId: 'default', storeBase: '/stores/default', storeUid: 'uid_s10b_cdp',
        schemaVersion: 1, revEpoch: 'ep_cdp_1', aclEpoch: 2, viewerScope: 'vs_alice', currentHeadSeq: 10,
      });
      const stripped = pushMod.stripStagedSyncJson(norm);
      await idb.saveLocal(swMod.SW_STAGED_DELTA_KEY, stripped);
      const hit = await rc.request('/stores/default/api/v1/query', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ op: 'incoming_tree', query: { root_id: 'th-cdp', ...tq } }),
      });
      const hitJson = await hit.json();

      // Inspect real Chrome IndexedDB for single-copy pages + pm: and stripped local[SW_STAGED_DELTA_KEY].
      const dbSnap = await new Promise((resolve, reject) => {
        const rq = indexedDB.open('imp-ui-v2:inst_s10b_cdp:' + encodeURIComponent(ph) + ':default', 1);
        rq.onsuccess = () => {
          const db = rq.result;
          const tx = db.transaction(['pages', 'meta', 'local'], 'readonly');
          const rp = tx.objectStore('pages').getAllKeys();
          const rm = tx.objectStore('meta').getAllKeys();
          const rl = tx.objectStore('local').get(swMod.SW_STAGED_DELTA_KEY);
          tx.oncomplete = () => {
            db.close();
            resolve({
              pages: (rp.result || []).filter((k) => String(k).startsWith('rc:v1:post:query:')),
              pms: (rm.result || []).filter((k) => String(k).startsWith('pm:rc:v1:post:query:')),
              local: rl.result?.value ?? null,
            });
          };
          tx.onerror = () => { db.close(); reject(tx.error); };
        };
        rq.onerror = () => reject(rq.error);
      });

      let natCalls = 0;
      const natPlat = platformMod.createPlatformAdapter({
        host: Object.freeze({
          kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
          capabilities: new Set(['background.delta_v1']),
          background: {
            drainStagedDeltas: async () => {
              natCalls += 1;
              if (natCalls > 2) return [];
              return [{
                v: 1, instanceId: 'inst_s10b_cdp', principalHash: ph, storeId: 'default',
                sinceSeq: 10, headSeq: 40 + natCalls, eventsFloorSeq: 1, resyncRequired: false,
                badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 },
                messages: [], threads: [], inbox: [], brief: [],
                stagedSyncJson: norm.stagedSyncJson,
              }];
            },
          },
        }),
        window: null, document: null, navigator: null,
      });
      const natDrained = await pushMod.drainNativeStagedDeltaPages(natPlat);
      rc.dispose(); oc.dispose(); idb.close();
      await sw.purgeAuth();
      return {
        swPrewarmed: pushRes.deltaPrewarmed,
        rawHadSyncJson: typeof raw?.staged_sync_json === 'string' && raw.staged_sync_json.length > 0,
        cachedStatus: hit.status,
        cachedReplyId: hitJson?.result?.items?.[0]?.id ?? null,
        netCallsOnRead,
        pageCount: dbSnap.pages.length,
        pmCount: dbSnap.pms.length,
        localHasSyncAfterStrip: Boolean(dbSnap.local && ('stagedSyncJson' in dbSnap.local || 'staged_sync_json' in dbSnap.local)),
        localHeadSeqAfterStrip: dbSnap.local?.headSeq ?? null,
        nativePages: natDrained.length,
        cspCount: window.__cspViolations.length,
      };
    })()`);
    assert.equal(s10bRes.swPrewarmed, true);
    assert.equal(s10bRes.rawHadSyncJson, true);
    assert.equal(s10bRes.cachedStatus, 200);
    assert.equal(s10bRes.cachedReplyId, 'rep-40');
    assert.equal(s10bRes.netCallsOnRead, 0, 'real Chrome ReadCache must serve SW-staged incoming_tree with 0 network calls');
    assert.equal(s10bRes.pageCount, 1);
    assert.equal(s10bRes.pmCount, 1);
    assert.equal(s10bRes.localHasSyncAfterStrip, false, 'stagedSyncJson must be stripped from IDB local after ingestion');
    assert.equal(s10bRes.localHeadSeqAfterStrip, 40);
    assert.equal(s10bRes.nativePages, 2);
    assert.equal(s10bRes.cspCount, 0);
  });

  it('verifies Settings Notifications & Background Updates trusted click/keyboard, toast morphing, coarse >=44px hits, and density/overflow across 1440x900, 443x862, 375x812 in LTR & RTL', async () => {
    const measureRowExpr = (rowSel: string, ctlSel: string) => `(() => {
      const row = document.querySelector(${JSON.stringify(rowSel)});
      const ctl = document.querySelector(${JSON.stringify(ctlSel)});
      const rr = row.getBoundingClientRect();
      const cr = ctl.getBoundingClientRect();
      const overflows = [];
      for (const ch of row.children) {
        const b = ch.getBoundingClientRect();
        if (b.width === 0 && b.height === 0) continue;
        if (b.top < rr.top - 0.5 || b.bottom > rr.bottom + 0.5 || b.left < rr.left - 0.5 || b.right > rr.right + 0.5) {
          overflows.push(ch.className + ':' + JSON.stringify({ t: b.top - rr.top, b: b.bottom - rr.bottom, l: b.left - rr.left, r: b.right - rr.right }));
        }
      }
      return {
        rowH: Math.round(rr.height),
        ctlW: Math.round(cr.width),
        ctlH: Math.round(cr.height),
        overflows,
        overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        coarseMatched: matchMedia('(any-pointer: coarse)').matches,
      };
    })()`;

    for (const dir of ['ltr', 'rtl'] as const) {
      for (const vp of VIEWPORTS) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: vp.mobile ? 2 : 1,
          mobile: vp.mobile,
        });
        await setPointerEmulation(vp.mobile);
        await navigateAndReady();
        serverPushEnabled = true;
        failNextPut = false;
        subOps.length = 0;

        await cdp.evalJs(`(() => {
          document.documentElement.dir = '${dir}';
          const { signal, platformMod, pushMod, settingsMod } = window.__mod;
          const host = document.getElementById('host');
          host.replaceChildren();
          const mkGate = () => { let rel; const p = new Promise((r) => { rel = r; }); return { p, rel }; };
          window.__gates = { enable: mkGate(), disable: mkGate(), mode: mkGate(), failDisable: mkGate() };
          window.__toasts = {};

          let activeSub = null;
          const p256dh = pushMod.uint8ArrayToBase64Url(new Uint8Array(65).fill(2));
          const auth = pushMod.uint8ArrayToBase64Url(new Uint8Array(16).fill(3));
          const fakeReg = {
            pushManager: {
              getSubscription: async () => activeSub,
              subscribe: async () => {
                activeSub = {
                  endpoint: 'https://push.example.test/sub/1',
                  unsubscribe: async () => { activeSub = null; return true; },
                  toJSON: () => ({ endpoint: 'https://push.example.test/sub/1', keys: { p256dh, auth } }),
                };
                return activeSub;
              },
            },
            sync: { register: async () => {} },
            periodicSync: { register: async () => {}, unregister: async () => {} },
            getNotifications: async () => [],
          };
          const fakeWin = {
            origin: location.origin,
            PushManager: function() {},
            Notification: { permission: 'granted', requestPermission: async () => 'granted' },
            matchMedia: (q) => ({ matches: q.includes('standalone') }),
          };
          fakeWin.top = fakeWin;
          const fakeNav = { userAgent: 'Chrome/130', serviceWorker: {}, setAppBadge: async () => {}, clearAppBadge: async () => {} };
          window.__fake = { fakeReg, fakeWin, fakeNav };
          const pwaCtrl = pushMod.createPushController({
            platform: platformMod.createPlatformAdapter({ host: null, window: fakeWin, document: null, navigator: fakeNav }),
            window: fakeWin, navigator: fakeNav,
            instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default',
            getRegistration: async () => fakeReg,
          });
          const snap = signal({
            file: { path: '~/.config/impromptu/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
            pendingRestartKeys: [], allowRestart: false, sections: [], unmodeledSections: [],
          });
          const q = signal(''), modOnly = signal(false), sec = signal('');
          const mountWith = (notifications) => {
            window.__ac?.abort();
            const ac = new AbortController();
            window.__ac = ac;
            settingsMod.mountWorkbenchSettings(host, {
              api: {
                getSettings: async () => snap.peek(),
                getRawSettings: async () => ({ file: snap.peek().file, toml: '' }),
                patchSettings: async () => ({ ok: true, snapshot: snap.peek(), changedPaths: [] }),
                requestRestart: async () => true,
              },
              snapshot: snap, query: q, modifiedOnly: modOnly, section: sec,
              pluginSetup: false, versions: false, notifications,
              setQuery: (v) => { q.value = v; },
              setModifiedOnly: (v) => { modOnly.value = v; },
              setSection: (v) => { sec.value = v; },
              onSnapshotCommitted: () => {},
              signal: ac.signal,
            });
          };
          window.__mountWith = mountWith;
          mountWith({
            loadSnapshot: () => pwaCtrl.refresh(),
            enable: async (m) => { await window.__gates.enable.p; return pwaCtrl.enable(m); },
            disable: async () => { await window.__gates.disable.p; return pwaCtrl.disable(); },
            setMode: (m) => pwaCtrl.setMode(m),
          });
        })()`);

        // Symmetric open -> close -> reopen via trusted clicks.
        const discSel = '[data-part="notifications-bg"] .imp-wb-disc-btn';
        await trustedClick(discSel);
        assert.equal(await cdp.evalJs(`document.querySelector('${discSel}').getAttribute('aria-expanded')`), 'true');
        await trustedClick(discSel);
        assert.equal(await cdp.evalJs(`document.querySelector('${discSel}').getAttribute('aria-expanded')`), 'false');
        await trustedClick(discSel);
        assert.equal(await cdp.evalJs(`document.querySelector('${discSel}').getAttribute('aria-expanded')`), 'true');

        await waitForExpr(
          `!document.querySelector('[data-part="notif-toggle"]')?.disabled && document.querySelector('[data-part="notif-runtime-badge"]')?.textContent?.trim() === 'Installed PWA'`,
          `${dir}/${vp.name} PWA snapshot ready`,
        );

        const maxH = vp.mobile ? 48 : 40;
        const pwaMetrics = await cdp.evalJs<{ rowH: number; ctlW: number; ctlH: number; overflows: string[]; overflowX: number; coarseMatched: boolean }>(
          measureRowExpr('[data-part="notif-control-row"]', '[data-part="notif-toggle"]'),
        );
        assert.equal(pwaMetrics.coarseMatched, vp.mobile, `${dir}/${vp.name} any-pointer: coarse mismatch`);
        assert.ok(pwaMetrics.rowH > 0 && pwaMetrics.rowH <= maxH, `${dir}/${vp.name} rowH=${pwaMetrics.rowH} > ${maxH}`);
        assert.deepEqual(pwaMetrics.overflows, [], `${dir}/${vp.name} child overflow`);
        assert.equal(pwaMetrics.overflowX, 0, `${dir}/${vp.name} overflowX=${pwaMetrics.overflowX}`);
        if (vp.mobile) {
          assert.ok(pwaMetrics.ctlW >= 44 && pwaMetrics.ctlH >= 44, `${dir}/${vp.name} switch hit ${pwaMetrics.ctlW}x${pwaMetrics.ctlH} < 44x44`);
        }

        // Trusted click ON -> 0ms optimistic checked + working <imp-toast> (info) -> morphs in place to ok.
        await trustedClick('[data-part="notif-toggle"] [data-part="control"]');
        await waitForExpr(`document.querySelector('[data-part="notif-toggle"]').checked === true && document.querySelector('imp-toast[tone="info"]')`, `${dir}/${vp.name} optimistic enable + working toast`);
        const enWorking = await cdp.evalJs<{ checked: boolean; status: string; tone: string; msg: string }>(`(() => {
          const t = [...document.querySelectorAll('imp-toast')].find((e) => !e.dismissed && e.message.includes('Enabling'));
          window.__toasts.en = t;
          return {
            checked: document.querySelector('[data-part="notif-toggle"]').checked,
            status: document.querySelector('[data-part="notif-status-badge"]').textContent.trim(),
            tone: t?.tone ?? '', msg: t?.message ?? '',
          };
        })()`);
        assert.equal(enWorking.checked, true);
        assert.equal(enWorking.status, 'Enabled');
        assert.equal(enWorking.tone, 'info');
        await cdp.evalJs('window.__gates.enable.rel()');
        await waitForExpr(`!document.querySelector('[data-part="notif-toggle"]').disabled && window.__toasts.en?.tone === 'ok'`, `${dir}/${vp.name} enable toast morphed ok`);
        const enSettled = await cdp.evalJs<{ connected: boolean; tone: string; msg: string; status: string }>(`({
          connected: Boolean(window.__toasts.en?.isConnected),
          tone: window.__toasts.en?.tone ?? '',
          msg: window.__toasts.en?.message ?? '',
          status: document.querySelector('[data-part="notif-status-badge"]').textContent.trim(),
        })`);
        assert.equal(enSettled.connected, true, 'working toast must morph in place');
        assert.equal(enSettled.tone, 'ok');
        assert.equal(enSettled.msg, 'Notifications enabled');
        assert.equal(enSettled.status, 'Enabled');

        // Trusted keyboard Space OFF -> working toast -> morphs in place to ok.
        await cdp.evalJs(`document.querySelector('[data-part="notif-toggle"]').focus()`);
        await trustedKey(' ', 'Space', 32);
        await waitForExpr(`document.querySelector('[data-part="notif-toggle"]').checked === false && [...document.querySelectorAll('imp-toast')].some((e) => !e.dismissed && e.message.includes('Disabling'))`, `${dir}/${vp.name} keyboard disable working toast`);
        await cdp.evalJs(`window.__toasts.dis = [...document.querySelectorAll('imp-toast')].find((e) => !e.dismissed && e.message.includes('Disabling')); window.__gates.disable.rel();`);
        await waitForExpr(`!document.querySelector('[data-part="notif-toggle"]').disabled && window.__toasts.dis?.tone === 'ok'`, `${dir}/${vp.name} disable toast morphed ok`);
        assert.equal(await cdp.evalJs(`document.querySelector('[data-part="notif-status-badge"]').textContent.trim()`), 'Off');

        // Mount native relay mode selector + failing disable rollback (clear prior settled toasts).
        await cdp.evalJs(`(() => {
          window.__mod.clearToasts(document);
          let nMode = 'e2ee';
          window.__mountWith({
            loadSnapshot: async () => ({
              surface: 'native', runtimeLabel: 'Native app', tier: 'native',
              status: 'granted', enabled: true,
              mode: nMode, supportedModes: ['e2ee', 'wake'],
              serverEnabled: true, serverSupportsWebPush: true, serverSupportsRelay: true,
              needsHomeScreenInstall: false, canToggle: true, canBadge: true, canBackgroundSync: false, canPeriodicSync: false,
              reason: null, subscriptionId: null,
            }),
            enable: async () => false,
            disable: async () => { await window.__gates.failDisable.p; throw new Error('disable failed'); },
            setMode: async (m) => { await window.__gates.mode.p; nMode = m; return true; },
          });
        })()`);
        if (await cdp.evalJs<boolean>(`document.querySelector('${discSel}').getAttribute('aria-expanded') !== 'true'`)) {
          await trustedClick(discSel);
        }
        await waitForExpr(`!document.querySelector('[data-part="notif-toggle"]')?.disabled && !document.querySelector('[data-part="notif-mode-row"]')?.hidden`, `${dir}/${vp.name} native mode row ready`);

        const modeMetrics = await cdp.evalJs<{ rowH: number; ctlW: number; ctlH: number; overflows: string[]; overflowX: number }>(
          measureRowExpr('[data-part="notif-mode-row"]', '[data-part="notif-mode-select"] [data-part="trigger"]'),
        );
        assert.ok(modeMetrics.rowH > 0 && modeMetrics.rowH <= maxH, `${dir}/${vp.name} mode rowH=${modeMetrics.rowH} > ${maxH}`);
        assert.deepEqual(modeMetrics.overflows, [], `${dir}/${vp.name} mode row child overflow`);
        assert.equal(modeMetrics.overflowX, 0, `${dir}/${vp.name} mode overflowX=${modeMetrics.overflowX}`);
        if (vp.mobile) {
          assert.ok(modeMetrics.ctlW >= 44 && modeMetrics.ctlH >= 44, `${dir}/${vp.name} select hit ${modeMetrics.ctlW}x${modeMetrics.ctlH} < 44x44`);
        }

        // Scaled text/density (and coarse tablet on desktop) must never clip or overflow row children.
        if (dir === 'ltr' && !vp.mobile) {
          await setPointerEmulation(true);
          await cdp.evalJs(`document.documentElement.style.setProperty('--imp-text-scale', '1.35'); document.documentElement.style.setProperty('--imp-density', '1.2');`);
          const scaled = await cdp.evalJs<{ ctlH: number; overflows: string[] }>(measureRowExpr('[data-part="notif-control-row"]', '[data-part="notif-toggle"]'));
          const scaledMode = await cdp.evalJs<{ ctlH: number; overflows: string[] }>(measureRowExpr('[data-part="notif-mode-row"]', '[data-part="notif-mode-select"] [data-part="trigger"]'));
          assert.ok(scaled.ctlH >= 44 && scaledMode.ctlH >= 44, 'coarse desktop/tablet controls must stay >= 44px');
          assert.deepEqual(scaled.overflows, [], 'scaled coarse control row must not clip children');
          assert.deepEqual(scaledMode.overflows, [], 'scaled coarse mode row must not clip children');
          await cdp.evalJs(`document.documentElement.style.removeProperty('--imp-text-scale'); document.documentElement.style.removeProperty('--imp-density');`);
          await setPointerEmulation(false);
        }

        // Drive <imp-select> via trusted click (e2ee -> wake) and verify working -> ok toast morph;
        // on desktop also verify keyboard selection (wake -> e2ee) via ArrowDown + ArrowUp + Enter.
        await trustedClick('[data-part="notif-mode-select"] [data-part="trigger"]');
        await waitForExpr(`document.querySelector('[data-part="notif-mode-select"] [role="option"][data-value="wake"]')?.getBoundingClientRect().height > 0`, `${dir}/${vp.name} select popup open`);
        await trustedClick('[data-part="notif-mode-select"] [role="option"][data-value="wake"]');
        await waitForExpr(`[...document.querySelectorAll('imp-toast')].some((e) => !e.dismissed && e.message.includes('Updating push mode'))`, `${dir}/${vp.name} mode working toast`);
        await cdp.evalJs(`window.__toasts.mode = [...document.querySelectorAll('imp-toast')].find((e) => !e.dismissed && e.message.includes('Updating push mode')); window.__gates.mode.rel();`);
        await waitForExpr(`!document.querySelector('[data-part="notif-mode-select"]').disabled && window.__toasts.mode?.tone === 'ok'`, `${dir}/${vp.name} mode toast morphed ok`);
        assert.equal(await cdp.evalJs(`document.querySelector('[data-part="notif-mode-select"]').value`), 'wake');

        if (!vp.mobile) {
          await cdp.evalJs(`document.querySelector('[data-part="notif-mode-select"] [data-part="trigger"]').focus()`);
          await trustedKey('ArrowDown', 'ArrowDown', 40);
          await waitForExpr(`document.querySelector('[data-part="notif-mode-select"]').open === true`, `${dir}/${vp.name} select keyboard open`);
          await trustedKey('ArrowUp', 'ArrowUp', 38);
          await trustedKey('Enter', 'Enter', 13);
          await waitForExpr(`!document.querySelector('[data-part="notif-mode-select"]').disabled && document.querySelector('[data-part="notif-mode-select"]').value === 'e2ee'`, `${dir}/${vp.name} select keyboard e2ee`);
        }

        // Dismiss prior settled mode toasts so the top-end toast stack does not cover the top row.
        await cdp.evalJs(`window.__mod.clearToasts(document)`);
        // Trusted click failing disable -> working toast (info) morphs in place to danger + rollback to checked=true.
        await trustedClick('[data-part="notif-toggle"] [data-part="control"]');
        await waitForExpr(`document.querySelector('[data-part="notif-toggle"]').checked === false && [...document.querySelectorAll('imp-toast')].some((e) => !e.dismissed && e.tone === 'info' && e.message.includes('Disabling'))`, `${dir}/${vp.name} failing disable working toast`);
        await cdp.evalJs(`window.__toasts.fail = [...document.querySelectorAll('imp-toast')].find((e) => !e.dismissed && e.tone === 'info' && e.message.includes('Disabling')); window.__gates.failDisable.rel();`);
        await waitForExpr(`!document.querySelector('[data-part="notif-toggle"]').disabled && window.__toasts.fail?.tone === 'danger'`, `${dir}/${vp.name} rollback toast morphed danger`);
        const rb = await cdp.evalJs<{ checked: boolean; connected: boolean; tone: string; desc: string; ios: string; off: string; csp: number }>(`(async () => {
          const { platformMod, pushMod } = window.__mod;
          const { fakeReg, fakeWin, fakeNav } = window.__fake;
          const iosWin = { origin: location.origin, matchMedia: () => ({ matches: false }) };
          iosWin.top = iosWin;
          const iosNav = { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1' };
          const iosSnap = await pushMod.createPushController({
            platform: platformMod.createPlatformAdapter({ host: null, window: iosWin, document: null, navigator: iosNav }),
            window: iosWin, navigator: iosNav, instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default',
            getRegistration: async () => null,
          }).refresh();
          const offSnap = await pushMod.createPushController({
            platform: platformMod.createPlatformAdapter({ host: null, window: fakeWin, document: null, navigator: fakeNav }),
            window: fakeWin, navigator: fakeNav, instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default',
            getRegistration: async () => fakeReg,
            getHello: async () => ({ capabilities: [], push: { enabled: false, modes: [], webpush_vapid_pubkey: null } }),
          }).refresh();
          const checked = document.querySelector('[data-part="notif-toggle"]').checked;
          window.__ac?.abort();
          return {
            checked,
            connected: Boolean(window.__toasts.fail?.isConnected),
            tone: window.__toasts.fail?.tone ?? '',
            desc: window.__toasts.fail?.description ?? '',
            ios: iosSnap.reason ?? '',
            off: offSnap.reason ?? '',
            csp: window.__cspViolations.length,
          };
        })()`);
        assert.equal(rb.checked, true, `${dir}/${vp.name} must roll back to checked=true`);
        assert.equal(rb.connected, true, `${dir}/${vp.name} rollback toast must morph in place`);
        assert.equal(rb.tone, 'danger');
        assert.equal(rb.desc, 'disable failed');
        assert.match(rb.ios, /Home Screen/i);
        assert.match(rb.off, /disabled/i);
        assert.equal(rb.csp, 0);
        assert.equal(subOps.some((o) => o.method === 'PUT'), true);
        assert.equal(subOps.some((o) => o.method === 'DELETE'), true);
      }
    }
    await setPointerEmulation(false);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('verifies M6.1c route.store deep links and isolated single-space revocation wipe in mountWorkbench', async () => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await setPointerEmulation(false);
    sseHelloSeq = 10;
    bootAsOfSeq = 10;
    await navigateAndReady();

    const res = await cdp.evalJs<{
      preReadyActive: string;
      preReadyUrlStore: string | null;
      postReadyActive: string;
      postReadyUrlStore: string | null;
      postReadyView: string;
      afterInvalidActive: string;
      afterInvalidView: string;
      afterRevokedDeepLinkActive: string;
      afterRevokedDeepLinkView: string;
      clearCallsBeforeRevoke: unknown[][];
      clearCallsAfterAllAndEmpty: unknown[][];
      clearCallsAfterTeamA: unknown[][];
      clearCallsAfterTeamC: unknown[][];
      clearCallsAfterRepeatTeamC: unknown[][];
      clearBadgeCalls: number;
      crossTabPurges: unknown[];
      signedOut: boolean;
      defaultStagedSeq: number | null;
      teamAPageAfter: boolean;
      teamBPageAfter: boolean;
      defaultPageAfter: boolean;
      teamAStagedAfter: unknown;
      teamBStagedAfter: unknown;
      teamCDbExistsBefore: boolean;
      teamCDbExistsAfter: boolean;
      teamBDbExistsAfter: boolean;
      defaultDbExistsAfter: boolean;
      rcTeamAAfter: number | null;
      rcTeamBAfter: number | null;
      rcDefaultAfter: number | null;
      singleSpaceUrlStore: string | null;
      singleSpaceActive: string;
      cspCount: number;
    }>(`(async () => {
      const { createImpClient, platformMod, swMod, offlineMod } = window.__mod;
      const { formatIdbName, onCrossTabPurge } = await import('@imp/core/idb.js');
      const wbMod = await import('@plugin/workbench/index.js');
      const setMeta = (name, content) => {
        let m = document.querySelector('meta[name="' + name + '"]');
        if (!m) { m = document.createElement('meta'); m.name = name; document.head.append(m); }
        m.content = content;
      };
      const iid = 'inst_wb_m61c';
      setMeta('imp-instance-id', iid);
      setMeta('imp-user-name', 'alice');
      const ph = offlineMod.computePrincipalHash('alice', false);

      // Seed an unopened IDB for team-c before mounting.
      const teamCDbName = formatIdbName(ph, 'team-c', iid);
      const teamADbName = formatIdbName(ph, 'team-a', iid);
      const teamBDbName = formatIdbName(ph, 'team-b', iid);
      const defaultDbName = formatIdbName(ph, 'default', iid);
      await new Promise((ok, no) => {
        const rq = indexedDB.open(teamCDbName, 1);
        rq.onupgradeneeded = () => { rq.result.createObjectStore('local', { keyPath: 'key' }); };
        rq.onsuccess = () => {
          const db = rq.result;
          const tx = db.transaction('local', 'readwrite');
          tx.objectStore('local').put({ key: swMod.SW_STAGED_DELTA_KEY, value: { headSeq: 77 } });
          tx.oncomplete = () => { db.close(); ok(); };
          tx.onerror = () => { db.close(); no(tx.error); };
        };
        rq.onerror = () => no(rq.error);
      });
      const hasDb = async (name) => (await indexedDB.databases()).some((d) => d.name === name);
      const teamCDbExistsBefore = await hasDb(teamCDbName);

      const clearCalls = [];
      let clearBadgeCalls = 0;
      const dlListeners = new Set();
      const pendingDl = [
        { view: 'drafts', store: 'all' },
        { view: 'settings', store: 'team-a' },
      ];
      const pa = platformMod.createPlatformAdapter({
        host: Object.freeze({
          kind: 'ios', protocol: 'imp-host-v1', version: 1, bridgeVersion: 1,
          capabilities: new Set(['background.delta_v1', 'lifecycle.v1']),
          lifecycle: {
            onResume: () => () => {},
            onPause: () => () => {},
            onNetworkChange: () => () => {},
            onDeepLink: (fn) => {
              dlListeners.add(fn);
              for (const r of pendingDl.splice(0)) fn(r);
              return () => dlListeners.delete(fn);
            },
            onMemoryWarning: () => () => {},
          },
          background: {
            setBadge: async () => true,
            clearBadge: async () => { clearBadgeCalls += 1; return true; },
            drainStagedDeltas: async () => [{
              v: 1, instanceId: iid, principalHash: ph, storeId: 'default', storeUid: 'uid_wb',
              sinceSeq: 0, headSeq: 20, eventsFloorSeq: 0, resyncRequired: false,
              badges: { unread: 1, mentions: 0, waiting: 0, decide: 0 },
              messages: [], threads: [], inbox: [], brief: [],
            }],
            onStagedDelta: () => () => {},
            handoffOutbox: async () => true,
            clearStagedDeltas: async (...args) => { clearCalls.push(args); },
          },
        }),
        window: null, document: null, navigator: null,
      });
      const emitDl = (r) => { for (const fn of dlListeners) fn(r); };
      const mkSpace = (id, health = 'live') => ({
        id, displayName: id, isShared: id !== 'default', isPrimary: id === 'default',
        health, waitingForMe: 0, openApprovals: 0,
      });
      const crossTabPurges = [];
      const purgeAc = new AbortController();
      onCrossTabPurge((t) => crossTabPurges.push(t), purgeAc.signal);

      const host = document.getElementById('host');
      host.replaceChildren();
      const wb = wbMod.mountWorkbench(host, {
        platformAdapter: pa,
        client: createImpClient({ instanceId: iid, useSharedWorker: false }),
        connectEvents: true,
        loadPlugins: false,
        initialSpaces: [mkSpace('default'), mkSpace('team-a'), mkSpace('team-b'), mkSpace('team-c')],
      });
      const waitFor = async (pred, ms = 3000) => {
        const end = performance.now() + ms;
        while (performance.now() < end) {
          if (await pred()) return true;
          await new Promise((r) => setTimeout(r, 20));
        }
        return false;
      };
      await waitFor(() => wb.stagedDelta.peek()?.headSeq === 20 && dlListeners.size > 0);
      await waitFor(() => wb.activeSpaceId.peek() === 'team-a', 1500);
      const preReadyActive = wb.activeSpaceId.peek();
      const preReadyUrlStore = new URLSearchParams(location.search).get('store');

      // Post-markReady() valid deep link routes to team-b + drafts; invalid stores do not navigate.
      emitDl({ view: 'drafts', store: 'team-b' });
      await waitFor(() => wb.activeSpaceId.peek() === 'team-b' && wb.params.peek().view === 'drafts', 1500);
      const postReadyActive = wb.activeSpaceId.peek();
      const postReadyUrlStore = new URLSearchParams(location.search).get('store');
      const postReadyView = wb.params.peek().view;
      for (const bad of ['', '   ', 'all', 'ALL', 'Team-Core', ' team-core ', '../x', '.a', '-a', 'a'.repeat(65), 123, {}, []]) {
        emitDl({ view: 'settings', store: bad });
      }
      await new Promise((r) => setTimeout(r, 40));
      const afterInvalidActive = wb.activeSpaceId.peek();
      const afterInvalidView = wb.params.peek().view;

      // Open caches for team-a, team-b, and default; seed pages + SW_STAGED_DELTA_KEY + ReadCache domain revs.
      const scA = wb.getSpaceCache('team-a');
      const scB = wb.getSpaceCache('team-b');
      const scDef = wb.getSpaceCache('default');
      const putA = await scA.putPage({ key: 'snap:a', scopeKey: 'snap', kind: 'snap', payload: { v: 1 }, pinned: 1 });
      const putB = await scB.putPage({ key: 'snap:b', scopeKey: 'snap', kind: 'snap', payload: { v: 2 }, pinned: 1 });
      const putD = await scDef.putPage({ key: 'snap:d', scopeKey: 'snap', kind: 'snap', payload: { v: 3 }, pinned: 1 });
      if (!putA || !putB || !putD) throw new Error('failed to seed space cache pages: ' + JSON.stringify({ putA, putB, putD }));
      const putLocal = (dbName, val) => new Promise((ok, no) => {
        const rq = indexedDB.open(dbName, 1);
        rq.onsuccess = () => {
          const db = rq.result;
          const tx = db.transaction('local', 'readwrite');
          tx.objectStore('local').put({ key: swMod.SW_STAGED_DELTA_KEY, value: val });
          tx.oncomplete = () => { db.close(); ok(); };
          tx.onerror = () => { db.close(); no(tx.error); };
        };
        rq.onerror = () => no(rq.error);
      });
      const getLocal = (dbName) => new Promise((ok, no) => {
        const rq = indexedDB.open(dbName, 1);
        rq.onsuccess = () => {
          const db = rq.result;
          const g = db.transaction('local', 'readonly').objectStore('local').get(swMod.SW_STAGED_DELTA_KEY);
          g.onsuccess = () => { db.close(); ok(g.result?.value ?? null); };
          g.onerror = () => { db.close(); no(g.error); };
        };
        rq.onerror = () => no(rq.error);
      });
      await putLocal(teamADbName, { headSeq: 31 });
      await putLocal(teamBDbName, { headSeq: 32 });
      wb.readCache.applyBootPayload({ as_of_seq: 5, store_uid: 'u_a', schema_version: 1, domain_revs: { tasks: 5 }, viewer_revs: {} }, { storeId: 'team-a' });
      wb.readCache.applyBootPayload({ as_of_seq: 6, store_uid: 'u_b', schema_version: 1, domain_revs: { tasks: 6 }, viewer_revs: {} }, { storeId: 'team-b' });
      wb.readCache.applyBootPayload({ as_of_seq: 10, store_uid: 'uid_wb', schema_version: 1, domain_revs: { tasks: 10 }, viewer_revs: {} }, { storeId: 'default' });

      const clearCallsBeforeRevoke = clearCalls.map((a) => [...a]);
      wb.setSpaceHealth('all', 'revoked');
      wb.setSpaceHealth('', 'revoked');
      await new Promise((r) => setTimeout(r, 40));
      const clearCallsAfterAllAndEmpty = clearCalls.map((a) => [...a]);

      // Revoke opened team-a via setSpaceHealth (before pushCtrl is lazily loaded).
      wb.setSpaceHealth('team-a', 'revoked');
      await waitFor(async () => (await getLocal(teamADbName)) === null && (await scA.getPage('snap:a')) === null, 1500);
      const clearCallsAfterTeamA = clearCalls.map((a) => [...a]);

      // Deep link targeting revoked team-a is ignored without navigating.
      emitDl({ view: 'settings', store: 'team-a' });
      await new Promise((r) => setTimeout(r, 40));
      const afterRevokedDeepLinkActive = wb.activeSpaceId.peek();
      const afterRevokedDeepLinkView = wb.params.peek().view;

      // Revoke unopened team-c via setSpaces (live -> revoked), then repeat already-revoked setSpaces (idempotent).
      const nextSpaces = [mkSpace('default'), mkSpace('team-a', 'revoked'), mkSpace('team-b'), mkSpace('team-c', 'revoked')];
      wb.setSpaces(nextSpaces);
      await waitFor(async () => !(await hasDb(teamCDbName)), 1500);
      const clearCallsAfterTeamC = clearCalls.map((a) => [...a]);
      wb.setSpaces(nextSpaces);
      await new Promise((r) => setTimeout(r, 40));
      const clearCallsAfterRepeatTeamC = clearCalls.map((a) => [...a]);

      const teamAPageAfter = (await scA.getPage('snap:a')) !== null;
      const teamBPageAfter = (await scB.getPage('snap:b')) !== null;
      const defaultPageAfter = (await scDef.getPage('snap:d')) !== null;
      const teamAStagedAfter = await getLocal(teamADbName);
      const teamBStagedAfter = await getLocal(teamBDbName);
      const teamCDbExistsAfter = await hasDb(teamCDbName);
      const teamBDbExistsAfter = await hasDb(teamBDbName);
      const defaultDbExistsAfter = await hasDb(defaultDbName);
      const rcTeamAAfter = wb.readCache.domainRev('tasks', 'team-a') ?? null;
      const rcTeamBAfter = wb.readCache.domainRev('tasks', 'team-b') ?? null;
      const rcDefaultAfter = wb.readCache.domainRev('tasks', 'default') ?? null;
      const defaultStagedSeq = wb.stagedDelta.peek()?.headSeq ?? null;
      const signedOut = Boolean(host.querySelector('[data-imp-signed-out]'));
      const clearBadgeBeforeSignOut = clearBadgeCalls;

      // Single-space workbench omits ?store= in URL via serializeCurrentParams.
      wb.setSpaces([mkSpace('default')]);
      emitDl({ view: 'settings', store: 'team-core' });
      await new Promise((r) => setTimeout(r, 40));
      const singleSpaceUrlStore = new URLSearchParams(location.search).get('store');
      const singleSpaceActive = wb.activeSpaceId.peek();

      purgeAc.abort();
      await wb.signOut({ navigate: false, disconnect: true });
      for (const n of [teamADbName, teamBDbName, teamCDbName, defaultDbName]) indexedDB.deleteDatabase(n);
      return {
        preReadyActive, preReadyUrlStore, postReadyActive, postReadyUrlStore, postReadyView,
        afterInvalidActive, afterInvalidView, afterRevokedDeepLinkActive, afterRevokedDeepLinkView,
        clearCallsBeforeRevoke, clearCallsAfterAllAndEmpty, clearCallsAfterTeamA,
        clearCallsAfterTeamC, clearCallsAfterRepeatTeamC, clearBadgeCalls: clearBadgeBeforeSignOut,
        crossTabPurges, signedOut, defaultStagedSeq,
        teamAPageAfter, teamBPageAfter, defaultPageAfter,
        teamAStagedAfter, teamBStagedAfter,
        teamCDbExistsBefore, teamCDbExistsAfter, teamBDbExistsAfter, defaultDbExistsAfter,
        rcTeamAAfter, rcTeamBAfter, rcDefaultAfter,
        singleSpaceUrlStore, singleSpaceActive,
        cspCount: window.__cspViolations.length,
      };
    })()`);

    assert.equal(res.preReadyActive, 'team-a');
    assert.equal(res.preReadyUrlStore, 'team-a');
    assert.equal(res.postReadyActive, 'team-b');
    assert.equal(res.postReadyUrlStore, 'team-b');
    assert.equal(res.postReadyView, 'drafts');
    assert.equal(res.afterInvalidActive, 'team-b');
    assert.equal(res.afterInvalidView, 'drafts');
    assert.equal(res.afterRevokedDeepLinkActive, 'team-b');
    assert.equal(res.afterRevokedDeepLinkView, 'drafts');
    assert.deepEqual(res.clearCallsBeforeRevoke, []);
    assert.deepEqual(res.clearCallsAfterAllAndEmpty, []);
    assert.deepEqual(res.clearCallsAfterTeamA, [['team-a']]);
    assert.deepEqual(res.clearCallsAfterTeamC, [['team-a'], ['team-c']]);
    assert.deepEqual(res.clearCallsAfterRepeatTeamC, [['team-a'], ['team-c']]);
    assert.equal(res.clearBadgeCalls, 0, 'clearBadge must never run during per-space revocation');
    assert.deepEqual(res.crossTabPurges, [], 'per-space revocation must not broadcast imp-ui-v2:purge');
    assert.equal(res.signedOut, false);
    assert.equal(res.defaultStagedSeq, 20);
    assert.equal(res.teamAPageAfter, false);
    assert.equal(res.teamBPageAfter, true);
    assert.equal(res.defaultPageAfter, true);
    assert.equal(res.teamAStagedAfter, null);
    assert.deepEqual(res.teamBStagedAfter, { headSeq: 32 });
    assert.equal(res.teamCDbExistsBefore, true);
    assert.equal(res.teamCDbExistsAfter, false);
    assert.equal(res.teamBDbExistsAfter, true);
    assert.equal(res.defaultDbExistsAfter, true);
    assert.equal(res.rcTeamAAfter, null);
    assert.equal(res.rcTeamBAfter, 6);
    assert.equal(res.rcDefaultAfter, 10);
    assert.equal(res.singleSpaceUrlStore, null);
    assert.equal(res.singleSpaceActive, '');
    assert.equal(res.cspCount, 0);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });
});
