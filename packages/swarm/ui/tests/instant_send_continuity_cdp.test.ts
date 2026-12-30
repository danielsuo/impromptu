/**
 * Frame-sampled headless Chrome CDP regression suite for task-497:
 * Guarantees instant 0 ms pending message appearance on Enter (same frame the
 * omnibox clears) and 0 disappearance frames / 0 duplicates through
 * queued -> inflight -> acked -> SSE delta -> /api/feed revalidation & reconnect.
 *
 * Viewports: 1440x900 (desktop) & 443x862 (mobile). Fail-closed when IMP_REQUIRE_CDP=1.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_DIR = resolve(TEST_DIR, '../../../..');
const ENV_ASSETS_ROOT = process.env['IMP_UI_ASSETS_ROOT']
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'])
  : '';
const ASSETS_ROOT = ENV_ASSETS_ROOT && existsSync(join(ENV_ASSETS_ROOT, 'clients', 'web', 'dist', 'asset_manifest.json'))
  ? ENV_ASSETS_ROOT
  : REPO_DIR;
const UI_DIR = join(ASSETS_ROOT, 'clients', 'web');
const SWARM_DIST = join(ASSETS_ROOT, 'packages', 'swarm', 'ui', 'dist');
const WB_UI = join(ASSETS_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST = join(WB_UI, 'dist');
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

const CHROME_BIN = findChrome();
const SKIP_CDP = !CHROME_BIN && !REQUIRE_CDP
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const HASH = MANIFEST.asset_manifest_hash;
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
    const s = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, s)}/dist/${rel.slice(s + 1)}`);
    if (alt.startsWith(`${UI_DIR}/`) && existsSync(alt)) return alt;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
    '@imp/core/transports/memory.js': `${base}/core/transports/memory.js`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if ((k.startsWith('ui/core/') || k.startsWith('ui/components/')) && k.endsWith('.js')) {
      const grp = k.startsWith('ui/core/') ? 'core' : 'components';
      const rel = k.slice(`ui/${grp}/`.length);
      const url = `${base}/${grp}/${rel}`;
      imports[`@imp/${grp}/${rel}`] = url;
      imports[`@imp/${grp}/${rel.slice(0, -3)}`] = url;
    }
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

function buildHtml(origin: string, sp: URLSearchParams): string {
  const bootId = (sp.get('boot') ?? '0').replace(/[^a-zA-Z0-9_-]/g, '');
  const uiBase = `${origin}/assets/${HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `<link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  const swCss = readdirSync(SWARM_DIST)
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="${uiBase}/theme.css">
<link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">
<link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}${wbCss}${swCss}
<style>html,body,#imp-root{margin:0;padding:0;inline-size:100%;block-size:100%;overflow:hidden;}</style>
<script type="importmap">${buildImportMap(origin)}</script></head>
<body><div id="imp-root"></div>
<script type="module">
import { signal, effect } from '@imp/core/reactive.js';
import { createState } from '@imp/core/state.js';
import { createMemoryTransport } from '@imp/core/transports/memory.js';
import { createWidgetRegistry } from '@imp/core/widgets.js';
import { getResolvedTheme } from '@imp/theme';
import { mountWorkbench, createMemoryUrlDriver } from '@plugin/workbench/index.js';
import * as swarm from '@plugin/swarm/index.js';

try { localStorage.clear(); } catch {}
const pageAc = new AbortController();
const baseTransport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-497' });
let commitDelayMs = 0;
let commitFailMode = ''; // '' | '500' | 'offline'
let holdSse = false;
let prepareDelayMs = 0;
const heldSse = [];
const deltaSubs = new Set();
const stateEventSubs = new Set();

const feedControllers = new Map(); // scope -> { gate: Promise, release: fn, staleSnapshot: fn }
let slowFeedScope = '';
let slowFeedRelease = null;

const transport = {
  ...baseTransport,
  snapshot: (...a) => baseTransport.snapshot(...a),
  probe: (...a) => baseTransport.probe(...a),
  async commit(req, sig) {
    if (commitDelayMs > 0) await new Promise((r) => setTimeout(r, commitDelayMs));
    if (commitFailMode === '500') {
      return { ok: false, kind: 'validation', code: 'E_SERVER_500', message: 'HTTP 500 policy fail' };
    }
    if (commitFailMode === 'offline') {
      return { ok: false, kind: 'network', message: 'Network offline', sent: false };
    }
    return baseTransport.commit(req, sig);
  },
  connect(cursor, onEvent, sig) {
    stateEventSubs.add(onEvent);
    sig?.addEventListener('abort', () => stateEventSubs.delete(onEvent));
    return baseTransport.connect(cursor, (ev) => {
      const deliver = () => {
        onEvent(ev);
        if (ev.kind === 'delta') for (const fn of deltaSubs) fn(ev);
      };
      if (holdSse && ev.kind === 'delta') heldSse.push(deliver);
      else deliver();
    }, sig);
  },
};

const baseTs = Date.now() - 600_000;
const seedPostsMain = [
  { id: 'msg-seed-1', tags: ['message', 'channel:main'], owner: 'human:alice', version: 1, updated_at: baseTs + 1000, body: { author: 'human:alice', body: 'Seed main message 1', created_at: baseTs + 1000, channel: 'main' } },
  { id: 'msg-seed-2', tags: ['message', 'channel:main'], owner: 'agent:lead', version: 1, updated_at: baseTs + 2000, body: { author: 'agent:lead', body: 'Seed main message 2', created_at: baseTs + 2000, channel: 'main' } },
];
const seedPostsOps = [
  { id: 'msg-ops-1', tags: ['message', 'channel:ops'], owner: 'human:alice', version: 1, updated_at: baseTs + 3000, body: { author: 'human:alice', body: 'Seed ops message 1', created_at: baseTs + 3000, channel: 'ops' } },
];
await baseTransport.commit({
  storeId: 'default',
  clientOpId: 'seed-497',
  preconditions: [],
  ops: [
    { PutNode: { id: 'channel:ops', tags: ['channel', 'user_channel'], body: { id: 'ops', label: 'ops', description: 'Ops channel', source: 'user', editable: true, created_at: baseTs } } },
    ...seedPostsMain.map((n) => ({ PutNode: { id: n.id, tags: n.tags, body: n.body } })),
    ...seedPostsOps.map((n) => ({ PutNode: { id: n.id, tags: n.tags, body: n.body } })),
  ],
}, pageAc.signal);

const memState = createState({ storeId: 'default', instanceId: 't497-${bootId}', transport, storage: null, channelFactory: null, url: null, signal: pageAc.signal });
await memState.start?.();

const fakeClient = {
  resolveUrl(url) { return new URL(url, location.origin).href; },
  async fetch(url, init) {
    const u = new URL(url, location.origin);
    if (u.pathname === '/api/feed') {
      const ch = u.searchParams.get('channel') || '';
      const th = u.searchParams.get('thread_root_id') || '';
      const scope = th ? 'th:' + th : 'ch:' + (ch || 'main');
      // Capture pre-send snapshot BEFORE awaiting slow gate to simulate a stale in-flight /api/feed response.
      const capturedPosts = ch === 'ops' ? [...seedPostsOps] : [...seedPostsMain];
      const capturedRoot = th === 'msg-seed-2' ? seedPostsMain[1] : null;
      if (slowFeedScope && slowFeedScope === scope) {
        await new Promise((r) => { slowFeedRelease = r; });
        slowFeedRelease = null;
      }
      const payload = th
        ? { ok: true, thread_root_id: th, channel: 'main', root: capturedRoot, replies: [], edges: [], has_more: false, next_cursor: null, store_uid: 'uid-497' }
        : { ok: true, channel: ch || 'main', posts: capturedPosts, edges: [], has_more: false, next_cursor: null, store_uid: 'uid-497' };
      return new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } });
    }
    if (u.pathname.startsWith('/api/blobs/')) {
      return new Response(new Uint8Array([137, 80, 78, 71]), { status: 200, headers: { 'content-type': 'image/png' } });
    }
    return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
  },
  async json(url, init) {
    const r = await this.fetch(url, init);
    return r.json();
  },
};

const wb = mountWorkbench(document.getElementById('imp-root'), {
  connectEvents: false,
  loadPlugins: false,
  initialPages: [
    { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', navOrder: 20, defaultPriority: 10, layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread', detailTitle: 'Thread', detailParam: 'thread', params: ['channel', 'thread', 'focus', 'q', 'filter'], scopeParam: 'channel', filterParams: ['q', 'filter'], unwindParams: ['thread'], slash: 'chat' },
  ],
  url: createMemoryUrlDriver('/'),
  draftPersistence: { loadSync: () => ({}), save: () => {} },
  backend: {
    async fetchBootstrap() { return { mentions: [], messages: [] }; },
    async fetchPluginManifest() { return { plugins: [] }; },
    async uploadBlob(file) {
      return { blobId: 'a'.repeat(64), name: file.name, mime: file.type || 'image/png', size: file.size || 4 };
    },
  },
});
swarm.registerWorkbenchPlugin(wb);
const widgetErrors = [];
const reg = createWidgetRegistry({
  state: memState,
  theme: signal(getResolvedTheme()),
  dispatcher: wb.dispatcher,
  allowFirstParty: true,
  onError: (e) => widgetErrors.push(String(e)),
});
swarm.registerWidgets(reg, {
  getViewerUserName: () => 'alice',
  state: memState,
  signal: pageAc.signal,
  document,
  client: fakeClient,
  subscribeStoreDelta: (fn, sig) => {
    deltaSubs.add(fn);
    sig?.addEventListener('abort', () => deltaSubs.delete(fn));
    return () => deltaSubs.delete(fn);
  },
  view: wb.view,
  navigate: (next) => wb.setParams(next),
  registerChromeWidget: () => () => {},
  registerCommand: (spec, sig) => wb.dispatcher.registerCommand(null, spec, sig ?? pageAc.signal),
  registerOmniboxProvider: () => () => {},
});

const handles = new Map();
for (const kind of ['swarm.feed', 'swarm.thread']) {
  wb.registerWidget(kind, (slotHost, ctx) => {
    let mounted = null;
    const paneId = 'slot:' + kind;
    void reg.mount({ kind, paneId, root: slotHost, signal: ctx.signal, params: { ...wb.params.peek() } }).then((mw) => {
      if (ctx.signal.aborted) { mw.unmount(); return; }
      mounted = mw;
      handles.set(paneId, mw);
      mw.setParams({ ...wb.params.peek() });
    });
    return () => { handles.delete(paneId); mounted?.unmount(); };
  });
}
effect(() => { const p = { ...wb.params.value }; for (const mw of handles.values()) mw.setParams(p); });

window.__t497 = {
  bootId: '${bootId}',
  wb, memState, baseTransport, pageAc, widgetErrors,
  setCommitDelay: (ms) => { commitDelayMs = ms; },
  setCommitFailMode: (m) => { commitFailMode = m; },
  setHoldSse: (v) => { holdSse = v; },
  heldSseCount: () => heldSse.length,
  flushSse: () => { while (heldSse.length) heldSse.shift()(); },
  emitResync: (headSeq) => {
    const ev = { kind: 'resync', storeId: 'default', storeUid: 'uid-497', headSeq, reason: 'gap' };
    for (const fn of deltaSubs) fn(ev);
  },
  setSlowFeed: (scope) => { slowFeedScope = scope; },
  releaseSlowFeed: () => {
    slowFeedScope = '';
    if (slowFeedRelease) slowFeedRelease();
  },
  setPrepareDelay: (ms) => { prepareDelayMs = ms; },
  getPrepareDelay: () => prepareDelayMs,
};
</script></body></html>`;
}

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  ev<T>(expression: string): Promise<T>;
  errors: string[];
  close(): void;
}

describe('task-497: instant 0 ms pending message & zero disappearance frames CDP regression', { skip: SKIP_CDP, timeout: 180_000 }, () => {
  let server: Server;
  let origin = '';
  let chrome: ChildProcess;
  let profileDir = '';
  let cdp: CdpClient;

  before(async () => {
    if (!CHROME_BIN) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found');
    const assetCache = new Map<string, Buffer>();
    server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', origin || 'http://127.0.0.1');
      if (u.pathname === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildHtml(origin, u.searchParams));
        return;
      }
      const ap = `/assets/${HASH}/`;
      let file: string | null = null;
      if (u.pathname.startsWith(ap)) file = resolveUiAsset(u.pathname.slice(ap.length));
      else if (u.pathname.startsWith('/plugin-assets/swarm/')) file = join(SWARM_DIST, u.pathname.slice('/plugin-assets/swarm/'.length));
      else if (u.pathname.startsWith('/plugin-assets/workbench/')) {
        const rel = u.pathname.slice('/plugin-assets/workbench/'.length);
        file = existsSync(join(WB_DIST, rel)) ? join(WB_DIST, rel) : join(WB_UI, rel);
      }
      if (file) {
        let body = assetCache.get(file);
        if (!body && existsSync(file)) {
          body = readFileSync(file);
          assetCache.set(file, body);
        }
        if (body) {
          res.writeHead(200, {
            'content-type': MIME[extname(file)] ?? 'application/octet-stream',
            'cache-control': 'public, max-age=3600',
          });
          res.end(body);
          return;
        }
      }
      res.writeHead(404);
      res.end();
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    profileDir = mkdtempSync(join(process.env['SWARM_TMP_ROOT'] || tmpdir(), 'imp-t497-'));
    chrome = spawn(CHROME_BIN, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      chrome.stderr!.on('data', (d) => {
        buf += String(d);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) res(m[1]!);
      });
      chrome.once('exit', (code) => rej(new Error(`Chrome exited early: ${code}`)));
    });
    const targets = await (await fetch(`http://127.0.0.1:${new URL(wsUrl).port}/json/list`)).json() as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const ws = new WebSocket(targets.find((t) => t.type === 'page')!.webSocketDebuggerUrl);
    await new Promise<void>((r) => ws.addEventListener('open', () => r(), { once: true }));
    let seq = 0;
    const pend = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    const errors: string[] = [];
    ws.addEventListener('message', (msg) => {
      const m = JSON.parse(String(msg.data)) as { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: { message: string } };
      if (m.id && pend.has(m.id)) {
        const p = pend.get(m.id)!;
        pend.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        errors.push(JSON.stringify(m.params?.['exceptionDetails']));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}) =>
      new Promise<Record<string, unknown>>((res, rej) => {
        const id = ++seq;
        pend.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const ev = async <T>(expression: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      if (ex) throw new Error(ex.exception?.description || ex.text || 'CDP eval error');
      return (r['result'] as { value: T } | undefined)?.value as T;
    };
    cdp = { send, ev, errors, close: () => ws.close() };
    await send('Runtime.enable');
  });

  after(async () => {
    cdp?.close();
    chrome?.kill('SIGKILL');
    await new Promise<void>((r) => (server ? server.close(() => r()) : r()));
    await new Promise((r) => setTimeout(r, 150));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  let bootSeq = 0;
  async function boot(w: number, h: number, mobile: boolean, dpr: number): Promise<void> {
    const bootId = String(++bootSeq);
    cdp.errors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await cdp.send('Page.navigate', { url: `${origin}/?boot=${bootId}` });
    for (let i = 0; i < 300; i++) {
      const ok = await cdp.ev<boolean>(
        `Boolean(window.__t497?.bootId === '${bootId}' && document.querySelector('#pane-chat imp-feed')?.items?.length >= 2 && document.querySelector('#workbench-omnibox'))`,
      ).catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`Timed out booting ${w}x${h} (errors=${JSON.stringify(cdp.errors)})`);
  }

  for (const vp of [
    { label: '1440x900 desktop', w: 1440, h: 900, mobile: false, dpr: 1 },
    { label: '443x862 mobile', w: 443, h: 862, mobile: true, dpr: 2 },
  ] as const) {
    it(`guarantees frame-0 Pending & 0 disappearance frames across Chat, secondary channel, Thread, rapid burst, attachment, slow/stale feed, 1.5s commit, 1.5s ack-before-SSE + resync, and 500/offline (${vp.label})`, async () => {
      await boot(vp.w, vp.h, vp.mobile, vp.dpr);

      const res = await cdp.ev<{
        ackBeforeSse: {
          frame0InputCleared: boolean;
          frame0Count: number;
          frame0Pending: boolean;
          sampledFrames: number;
          missingFrames: number;
          dupFrames: number;
          settledCount: number;
          settledPending: boolean;
        };
        delayedCommit: {
          frame0Count: number;
          frame0Pending: boolean;
          missingFrames: number;
          dupFrames: number;
          settledPending: boolean;
        };
        rapidBurst: {
          frame0Counts: number[];
          missingFrames: number;
          dupFrames: number;
          finalCounts: number[];
        };
        slowChannelAndStaleFeed: {
          frame0Count: number;
          frame0Pending: boolean;
          afterStaleFeedCount: number;
          missingFrames: number;
        };
        replyThreadSlowHydration: {
          frame0Count: number;
          frame0Pending: boolean;
          afterFeedCount: number;
          missingFrames: number;
        };
        attachmentFrame0: {
          frame0Count: number;
          frame0HasAtt: boolean;
          missingFrames: number;
        };
        fail500: {
          restoredDraft: string;
          hasFailedOrRestored: boolean;
        };
        offlineQueue: {
          frame0Count: number;
          frame0Pending: boolean;
          afterWaitCount: number;
        };
        widgetErrors: string[];
      }>(`(async () => {
        const t = window.__t497;
        const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
        const raf = () => new Promise((r) => requestAnimationFrame(r));
        const countInPane = (paneSel, text) => {
          const pane = document.querySelector(paneSel);
          if (!pane) return { count: 0, pending: false, hasAtt: false };
          const feed = pane.querySelector('imp-feed');
          if (!feed || feed.hidden) return { count: 0, pending: false, hasAtt: false };
          const entries = [...feed.querySelectorAll('article.swarm-entry')];
          const matches = entries.filter((el) => (el.textContent || '').includes(text));
          const pending = matches.some((el) => el.dataset.pending === 'true'
            || Boolean(el.querySelector('[data-commit-state="pending"]:not([hidden]), [data-commit-state="queued"]:not([hidden]), [data-part="pending-badge"]:not([hidden])')));
          const hasAtt = matches.some((el) => Boolean(el.querySelector('.swarm-msg-attachments, .swarm-att-thumb')));
          return { count: matches.length, pending, hasAtt };
        };
        const ensureOmniboxUpgraded = async () => {
          const box = document.querySelector('#workbench-omnibox');
          box.inputElement.focus();
          box.dispatchEvent(new Event('focusin', { bubbles: true }));
          for (let i = 0; i < 60; i++) {
            await sleep(25);
            await raf();
            if (document.querySelector('.imp-wb-omnibox-meta')) break;
          }
          return document.querySelector('#workbench-omnibox');
        };
        const submitOmniboxText = (text) => {
          const box = document.querySelector('#workbench-omnibox');
          const inp = box.inputElement;
          inp.focus();
          inp.value = text;
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, ctrlKey: ${vp.mobile ? 'true' : 'false'}, bubbles: true, cancelable: true }));
          if (inp.value === text) {
            box.querySelector('[data-part="send"]')?.click();
          }
          return { inputVal: inp.value, boxVal: box.value };
        };
        const sampleFrames = async (paneSel, text, durationMs) => {
          let sampled = 0, missing = 0, dups = 0;
          const endAt = performance.now() + durationMs;
          while (performance.now() < endAt) {
            await raf();
            sampled++;
            const c = countInPane(paneSel, text);
            if (c.count === 0) missing++;
            if (c.count > 1) dups++;
          }
          return { sampled, missing, dups };
        };

        await ensureOmniboxUpgraded();

        // 1. /api/commit 200 OK ack arrives 1.5 s BEFORE SSE delta, WITH SSE resync in the middle!
        t.setCommitDelay(0);
        t.setCommitFailMode('');
        t.setHoldSse(true);
        const msg1 = 'ACK-BEFORE-SSE-497';
        const sub1 = submitOmniboxText(msg1);
        const f0_1 = countInPane('#pane-chat', msg1);
        // Sample frames for 750ms while acked + SSE stalled, fire SSE resync, sample another 750ms
        const s1a = await sampleFrames('#pane-chat', msg1, 750);
        t.emitResync(50);
        const s1b = await sampleFrames('#pane-chat', msg1, 750);
        t.setHoldSse(false);
        t.flushSse();
        await sleep(80);
        await raf();
        const settled1 = countInPane('#pane-chat', msg1);

        // 2. 1.5 s delayed /api/commit on main Chat
        t.setCommitDelay(1500);
        const msg2 = 'DELAYED-COMMIT-497';
        submitOmniboxText(msg2);
        const f0_2 = countInPane('#pane-chat', msg2);
        const s2 = await sampleFrames('#pane-chat', msg2, 1650);
        t.setCommitDelay(0);
        await sleep(80);
        await raf();
        const settled2 = countInPane('#pane-chat', msg2);

        // 3. Rapid 3-message burst back-to-back
        t.setCommitDelay(200);
        t.setHoldSse(true);
        const burstTexts = ['BURST-497-A', 'BURST-497-B', 'BURST-497-C'];
        const frame0Counts = [];
        for (const bt of burstTexts) {
          submitOmniboxText(bt);
          frame0Counts.push(countInPane('#pane-chat', bt).count);
        }
        let burstMissing = 0, burstDups = 0;
        const burstEnd = performance.now() + 450;
        while (performance.now() < burstEnd) {
          await raf();
          for (const bt of burstTexts) {
            const c = countInPane('#pane-chat', bt);
            if (c.count === 0) burstMissing++;
            if (c.count > 1) burstDups++;
          }
        }
        t.setCommitDelay(0);
        t.setHoldSse(false);
        t.flushSse();
        await sleep(100);
        await raf();
        const finalCounts = burstTexts.map((bt) => countInPane('#pane-chat', bt).count);

        // 4. Secondary channel ('ops') with slow in-flight /api/feed hydration + stale pre-send completion
        t.setSlowFeed('ch:ops');
        t.wb.setParams({ view: 'chat', channel: 'ops', thread: '' });
        await raf();
        await sleep(40);
        const msgOps = 'OPS-SLOW-HYDRATE-497';
        submitOmniboxText(msgOps);
        const f0_ops = countInPane('#pane-chat', msgOps);
        const sOpsA = await sampleFrames('#pane-chat', msgOps, 180);
        t.releaseSlowFeed(); // Stale pre-send /api/feed (without msgOps) settles now!
        const sOpsB = await sampleFrames('#pane-chat', msgOps, 180);
        const afterStaleOps = countInPane('#pane-chat', msgOps);

        // Return to main channel before opening reply Thread
        t.wb.setParams({ view: 'chat', channel: '', thread: '' });
        await raf();
        await sleep(50);

        // 5. Reply Thread with slow initial /api/feed?thread_root_id=... hydration
        t.setSlowFeed('th:msg-seed-2');
        t.wb.setParams({ view: 'chat', channel: '', thread: 'msg-seed-2' });
        for (let i = 0; i < 80; i++) {
          await raf();
          if (document.querySelector('#pane-chat-detail imp-feed')) break;
          await sleep(15);
        }
        const msgRep = 'THREAD-SLOW-REPLY-497';
        submitOmniboxText(msgRep);
        const f0_rep = countInPane('#pane-chat-detail', msgRep);
        const sRepA = await sampleFrames('#pane-chat-detail', msgRep, 180);
        t.releaseSlowFeed();
        const sRepB = await sampleFrames('#pane-chat-detail', msgRep, 180);
        const afterFeedRep = countInPane('#pane-chat-detail', msgRep);

        // Close thread for attachment, 500, and offline checks
        t.wb.setParams({ view: 'chat', channel: '', thread: '' });
        await raf();
        await sleep(50);

        // 6. Attachment send with slow async prepare() — message + attachment visible on frame 0
        const msgAtt = 'ATT-FRAME0-497';
        let attMissing = 0;
        let releaseAttPrep;
        const attPrepGate = new Promise((r) => { releaseAttPrep = r; });
        const attSendP = t.wb.dispatcher.dispatch('swarm.message.send', {
          body: msgAtt,
          attachments: [{ blobId: 'a'.repeat(64), name: 'photo.png', mime: 'image/png', size: 42 }],
        }, {
          source: 'omnibox',
          prepare: () => attPrepGate,
        });
        const f0_att = countInPane('#pane-chat', msgAtt);
        const sAtt = await sampleFrames('#pane-chat', msgAtt, 220);
        attMissing += sAtt.missing;
        releaseAttPrep();
        await attSendP;
        await raf();
        const afterAtt = countInPane('#pane-chat', msgAtt);
        if (afterAtt.count !== 1) attMissing++;

        // 7. HTTP 500 rejection preserves row/draft cleanly
        t.setCommitFailMode('500');
        const msg500 = 'FAIL-500-497';
        submitOmniboxText(msg500);
        await sleep(120);
        await raf();
        const boxAfter500 = document.querySelector('#workbench-omnibox');
        const c500 = countInPane('#pane-chat', msg500);
        const fail500 = {
          restoredDraft: boxAfter500.inputElement.value,
          hasFailedOrRestored: c500.count === 1 || boxAfter500.inputElement.value.includes(msg500),
        };
        boxAfter500.value = '';
        boxAfter500.inputElement.value = '';

        // 8. Offline / network-fail send keeps pending/queued row visibly mounted
        t.setCommitFailMode('offline');
        const msgOff = 'OFFLINE-QUEUED-497';
        submitOmniboxText(msgOff);
        const f0_off = countInPane('#pane-chat', msgOff);
        await sleep(200);
        await raf();
        const afterOff = countInPane('#pane-chat', msgOff);
        t.setCommitFailMode('');

        return {
          ackBeforeSse: {
            frame0InputCleared: sub1.inputVal === '',
            frame0Count: f0_1.count,
            frame0Pending: f0_1.pending,
            sampledFrames: s1a.sampled + s1b.sampled,
            missingFrames: s1a.missing + s1b.missing,
            dupFrames: s1a.dups + s1b.dups,
            settledCount: settled1.count,
            settledPending: settled1.pending,
          },
          delayedCommit: {
            frame0Count: f0_2.count,
            frame0Pending: f0_2.pending,
            missingFrames: s2.missing,
            dupFrames: s2.dups,
            settledPending: settled2.pending,
          },
          rapidBurst: {
            frame0Counts,
            missingFrames: burstMissing,
            dupFrames: burstDups,
            finalCounts,
          },
          slowChannelAndStaleFeed: {
            frame0Count: f0_ops.count,
            frame0Pending: f0_ops.pending,
            afterStaleFeedCount: afterStaleOps.count,
            missingFrames: sOpsA.missing + sOpsB.missing,
          },
          replyThreadSlowHydration: {
            frame0Count: f0_rep.count,
            frame0Pending: f0_rep.pending,
            afterFeedCount: afterFeedRep.count,
            missingFrames: sRepA.missing + sRepB.missing,
          },
          attachmentFrame0: {
            frame0Count: f0_att.count,
            frame0HasAtt: f0_att.hasAtt,
            missingFrames: attMissing,
          },
          fail500,
          offlineQueue: {
            frame0Count: f0_off.count,
            frame0Pending: f0_off.pending,
            afterWaitCount: afterOff.count,
          },
          widgetErrors: t.widgetErrors,
        };
      })()`);

      assert.deepEqual(cdp.errors, [], `page exceptions: ${JSON.stringify(cdp.errors)}`);
      assert.deepEqual(res.widgetErrors, [], `widget errors: ${JSON.stringify(res.widgetErrors)}`);

      // 1. Ack 1.5s before SSE + resync
      assert.equal(res.ackBeforeSse.frame0InputCleared, true, 'input cleared on Enter');
      assert.equal(res.ackBeforeSse.frame0Count, 1, 'message mounted on frame 0');
      assert.equal(res.ackBeforeSse.frame0Pending, true, 'Pending shown on frame 0');
      assert.ok(res.ackBeforeSse.sampledFrames >= 20, `expected >= 20 rAF frames, got ${res.ackBeforeSse.sampledFrames}`);
      assert.equal(res.ackBeforeSse.missingFrames, 0, '0 disappearance frames across ack-before-SSE + resync');
      assert.equal(res.ackBeforeSse.dupFrames, 0, '0 duplicate frames across ack-before-SSE + resync');
      assert.equal(res.ackBeforeSse.settledCount, 1, 'exactly 1 row after SSE flush');
      assert.equal(res.ackBeforeSse.settledPending, false, 'Pending cleared cleanly after SSE confirmation');

      // 2. 1.5s delayed /api/commit
      assert.equal(res.delayedCommit.frame0Count, 1);
      assert.equal(res.delayedCommit.frame0Pending, true);
      assert.equal(res.delayedCommit.missingFrames, 0);
      assert.equal(res.delayedCommit.dupFrames, 0);
      assert.equal(res.delayedCommit.settledPending, false);

      // 3. Rapid 3-message burst
      assert.deepEqual(res.rapidBurst.frame0Counts, [1, 1, 1], 'all 3 burst messages visible on frame 0');
      assert.equal(res.rapidBurst.missingFrames, 0);
      assert.equal(res.rapidBurst.dupFrames, 0);
      assert.deepEqual(res.rapidBurst.finalCounts, [1, 1, 1]);

      // 4. Secondary channel slow hydration + stale pre-send /api/feed
      assert.equal(res.slowChannelAndStaleFeed.frame0Count, 1);
      assert.equal(res.slowChannelAndStaleFeed.frame0Pending, true);
      assert.equal(res.slowChannelAndStaleFeed.afterStaleFeedCount, 1);
      assert.equal(res.slowChannelAndStaleFeed.missingFrames, 0);

      // 5. Reply Thread slow hydration
      assert.equal(res.replyThreadSlowHydration.frame0Count, 1);
      assert.equal(res.replyThreadSlowHydration.frame0Pending, true);
      assert.equal(res.replyThreadSlowHydration.afterFeedCount, 1);
      assert.equal(res.replyThreadSlowHydration.missingFrames, 0);

      // 6. Attachment frame-0 while prepare() is pending
      assert.equal(res.attachmentFrame0.frame0Count, 1);
      assert.equal(res.attachmentFrame0.frame0HasAtt, true);
      assert.equal(res.attachmentFrame0.missingFrames, 0);

      // 7. 500 rejection preserves row or restores draft
      assert.equal(res.fail500.hasFailedOrRestored, true, `expected failed row or restored draft, got ${JSON.stringify(res.fail500)}`);

      // 8. Offline preserves queued row
      assert.equal(res.offlineQueue.frame0Count, 1);
      assert.equal(res.offlineQueue.frame0Pending, true);
      assert.equal(res.offlineQueue.afterWaitCount, 1);
    });
  }
});
