/**
 * Deterministic headless Chrome CDP suite for task-6964:
 * instant frame-0 thread open seeded from the already-loaded main chat feed root
 * message (0-reply fresh domain_rev fast path, stale 0-reply background
 * reconciliation, N-reply non-destructive hydration, truncated root body
 * hydration via /api/nodes/{id}/body, deep-linked L1/network/404 fallback,
 * optimistic + live SSE replies, and rapid A -> B -> A / store / channel switch
 * cancellation with zero cross-thread or cross-store bleed).
 *
 * Fail-closed when `IMP_REQUIRE_CDP=1`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync} from 'node:fs';
import {createServer, type Server} from 'node:http';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';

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
const CHROME_BIN = findChromeBin();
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

function buildHtml(origin: string, bootId: string): string {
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
import { createImpClient } from '@imp/core/host/client.js';
import { createMemoryTransport } from '@imp/core/transports/memory.js';
import { createWidgetRegistry } from '@imp/core/widgets.js';
import { getResolvedTheme } from '@imp/theme';
import { mountWorkbench, createMemoryUrlDriver } from '@plugin/workbench/index.js';
import * as swarm from '@plugin/swarm/index.js';

try { localStorage.clear(); } catch {}
const pageAc = new AbortController();
const baseTs = Date.now() - 600_000;
const ETAG_MAIN_7 = 'W/"feed:main:uid_69640000:0123456789abcdef:7:0:fedcba9876543210"';

const mkPost = (id, text, offsetMs, extra = {}) => ({
  id,
  tags: extra.tags ?? ['message', 'channel:main'],
  owner: extra.owner ?? 'agent:lead',
  version: extra.version ?? 1,
  updated_at: baseTs + offsetMs,
  created_at: baseTs + offsetMs,
  ...(extra.body_truncated ? { body_truncated: true, body_bytes: 9000 } : {}),
  body: {
    author: extra.author ?? 'lead',
    author_kind: extra.author_kind ?? 'agent',
    text,
    created_at: baseTs + offsetMs,
    ...(extra.bodyExtra ?? {}),
  },
});

const feedPosts = [
  mkPost('m-zero', 'Single root message already loaded in main chat.', 10_000, {
    bodyExtra: {
      attachments: [{ blob_id: 'blob-spec-01', name: 'design-notes.pdf', mime: 'application/pdf', size: 2048 }],
    },
  }),
  mkPost('m-stale', 'Zero-reply root whose domain rev becomes unconfirmed.', 20_000),
  mkPost('m-work', 'Zero-reply root linked to a task.', 25_000, { bodyExtra: { task_id: 'task-42' } }),
  mkPost('m-multi', 'Multi-reply root painted before replies arrive.', 30_000),
  mkPost('m-trunc', 'Inline truncated preview only...', 40_000, { body_truncated: true, version: 2 }),
  mkPost('m-swap-a', 'Swap thread Alpha root preview...', 50_000, { body_truncated: true, version: 1 }),
  mkPost('m-swap-b', 'Swap thread Beta root message.', 60_000),
];

const deepL1Payload = {
  ok: true,
  channel: 'main',
  thread_root_id: 'm-deep-l1',
  root: mkPost('m-deep-l1', 'Deep-linked root from ReadCache L1.', 5_000),
  replies: [
    mkPost('m-deep-l1-r1', 'Cached L1 reply one.', 6_000, { bodyExtra: { thread_id: 'm-deep-l1' } }),
  ],
  edges: [{ src: 'm-deep-l1-r1', kind: 'replies_to', dst: 'node:m-deep-l1' }],
  has_more: false,
  next_cursor: null,
};

const rcState = {
  revConfirmed: true,
  sseConnected: true,
  feedFresh: true,
  revs: new Map([['feed:main', 7], ['thread:m-deep-l1', 2]]),
  peeks: new Map([['m-deep-l1', { data: deepL1Payload, fresh: true, etag: 'W/"thread:m-deep-l1:uid_69640000:0123456789abcdef:2:0:1111111111111111"' }]]),
  feedPeeks: new Map(),
};
const readCache = {
  peek(url) {
    const u = new URL(url, location.origin);
    if (u.searchParams.get('store_id') && u.searchParams.get('store_id') !== 'default') return null;
    const tid = u.searchParams.get('thread_root_id');
    if (tid) return rcState.peeks.get(tid) ?? null;
    const fp = rcState.feedPeeks.get(u.pathname + u.search);
    if (!fp) return null;
    const fresh = rcState.revConfirmed && rcState.sseConnected && rcState.feedFresh && rcState.revs.get(fp.domain) === fp.domainRev;
    return { ...fp, fresh };
  },
  domainRev(domain, sid) {
    if (sid && sid !== 'default') return undefined;
    return rcState.revs.get(domain);
  },
  stats(sid) {
    if (sid && sid !== 'default') return { revConfirmed: false, sseConnected: false };
    return { revConfirmed: rcState.revConfirmed, sseConnected: rcState.sseConnected };
  },
};

const requests = [];
const jsonRes = (data, status = 200, headers = {}) =>
  new Response(JSON.stringify(data), { status, headers: { 'content-type': 'application/json', ...headers } });

const mockFetch = (input, init) => {
  const u = new URL(typeof input === 'string' ? input : input.url, location.origin);
  const url = u.pathname + u.search;
  const sig = init?.signal ?? null;
  if (u.pathname === '/api/feed' && !u.searchParams.get('thread_root_id')) {
    const ch = u.searchParams.get('channel') || 'main';
    const sid = u.searchParams.get('store_id') || 'default';
    if (sid !== 'default' || ch !== 'main') {
      return Promise.resolve(jsonRes({ ok: true, channel: ch, posts: [], edges: [], reply_summaries: {}, has_more: false, next_cursor: null }));
    }
    const payload = {
      ok: true,
      channel: 'main',
      posts: feedPosts,
      edges: [],
      reply_summaries: {
        'm-multi': { count: 3, latest_at: baseTs + 33_000, authors: ['lead'] },
        'm-swap-a': { count: 1, latest_at: baseTs + 51_000, authors: ['lead'] },
        'm-swap-b': { count: 1, latest_at: baseTs + 61_000, authors: ['lead'] },
      },
      derived_goals: {
        'm-zero': [{ id: 'task-99', kind: 'task', status: 'in_progress', title: 'Seeded derived task', updated_at: baseTs + 12_000 }],
      },
      reactions: {
        'm-zero': [{ key: '👍', actors: ['human:alice', 'agent:lead'], first_created_at: baseTs + 11_000 }],
      },
      has_more: false,
      next_cursor: null,
    };
    rcState.feedPeeks.set(url, {
      data: payload,
      etag: ETAG_MAIN_7,
      domain: 'feed:main',
      domainRev: 7,
      storeUid: 'uid_69640000_full_store_id',
    });
    return Promise.resolve(jsonRes(payload, 200, { etag: ETAG_MAIN_7 }));
  }
  if ((u.pathname === '/api/feed' && u.searchParams.get('thread_root_id')) || /^\\/api\\/nodes\\/.+\\/body$/.test(u.pathname)) {
    return new Promise((resolve, reject) => {
      const rec = {
        url,
        pathname: u.pathname,
        threadId: u.searchParams.get('thread_root_id'),
        storeId: u.searchParams.get('store_id') || 'default',
        aborted: Boolean(sig?.aborted),
        settled: false,
        resolve: (res) => { rec.settled = true; resolve(res); },
        reject: (err) => { rec.settled = true; reject(err); },
      };
      sig?.addEventListener('abort', () => { rec.aborted = true; }, { once: true });
      requests.push(rec);
    });
  }
  return Promise.resolve(jsonRes({ ok: true, items: [], channels: [], waiting: [] }));
};

const baseTransport = createMemoryTransport({ storeId: 'default', storeUid: 'uid_69640000' });
const deltaSubs = new Set();
let emitTransportEvent = null;
let holdCommit = false;
const heldCommits = [];
const transport = {
  ...baseTransport,
  snapshot: (...a) => baseTransport.snapshot(...a),
  probe: (...a) => baseTransport.probe(...a),
  async commit(req, sig) {
    if (holdCommit) await new Promise((r) => heldCommits.push(r));
    return baseTransport.commit(req, sig);
  },
  connect(cursor, onEvent, sig) {
    emitTransportEvent = onEvent;
    return baseTransport.connect(cursor, (ev) => {
      onEvent(ev);
      if (ev.kind === 'delta') for (const fn of deltaSubs) fn(ev);
    }, sig);
  },
};

// Seed ONLY the actor node: ZERO messages in memState (feed is hydrated purely via /api/feed).
await baseTransport.commit({
  storeId: 'default',
  clientOpId: 'seed-6964',
  preconditions: [],
  ops: [
    { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now() } } } },
  ],
}, pageAc.signal);

const memState = createState({ storeId: 'default', instanceId: 't6964-${bootId}', transport, storage: null, channelFactory: null, url: null, signal: pageAc.signal });
await memState.start?.();
const client = createImpClient({ fetch: mockFetch });
const wb = mountWorkbench(document.getElementById('imp-root'), {
  connectEvents: false,
  loadPlugins: false,
  initialPages: [
    { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', navOrder: 20, defaultPriority: 10, layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread', detailTitle: 'Thread', detailParam: 'thread', params: ['channel', 'thread', 'focus', 'q', 'filter', 'store_id'], scopeParam: 'channel', filterParams: ['q', 'filter'], unwindParams: ['thread'], slash: 'chat' },
  ],
  url: createMemoryUrlDriver('/'),
  draftPersistence: { loadSync: () => ({}), save: () => {} },
  backend: { async fetchBootstrap() { return { mentions: [], messages: [] }; }, async fetchPluginManifest() { return { plugins: [] }; } },
});
swarm.registerWorkbenchPlugin({ ...wb, readCache });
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
  client,
  signal: pageAc.signal,
  document,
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

const threadContexts = [];
document.addEventListener('swarm:thread-context', (ev) => threadContexts.push(ev.detail));

// Track any skeleton or visible state-card flash inside .swarm-thread across the entire session.
const flashes = { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 };
const isVis = (el) => Boolean(el && !el.hidden && getComputedStyle(el).display !== 'none');
const resetFlashes = () => { flashes.skeletons = 0; flashes.stateCards = 0; flashes.hiddenFeedWhileOpen = 0; };
const mo = new MutationObserver(() => {
  const pane = document.querySelector('.swarm-thread');
  if (!pane || pane.dataset.open !== 'true') return;
  if (pane.querySelectorAll('imp-skeleton').length > 0) flashes.skeletons++;
  for (const sc of pane.querySelectorAll('imp-state-card')) if (isVis(sc)) flashes.stateCards++;
  const f = pane.querySelector('imp-feed');
  if (f && f.hidden) flashes.hiddenFeedWhileOpen++;
});
mo.observe(document.getElementById('imp-root'), { childList: true, subtree: true, attributes: true, attributeFilter: ['hidden', 'data-open'] });

window.__t6964 = {
  bootId: '${bootId}',
  wb, reg, handles, memState, rcState, requests, threadContexts, widgetErrors,
  flashes, resetFlashes, mkPost, jsonRes, baseTs,
  setHoldCommit: (v) => { holdCommit = v; },
  releaseCommits: () => { while (heldCommits.length) heldCommits.shift()(); },
  emitDelta: (ev) => { for (const fn of deltaSubs) fn(ev); },
  emitStatus: (state) => { emitTransportEvent?.({ kind: 'status', state, silent: false }); },
  resolveThread: (tid, payload, status = 200, idx = -1) => {
    const list = requests.filter((r) => r.threadId === tid && !r.settled);
    const rec = idx < 0 ? list[list.length - 1] : list[idx];
    if (!rec) return false;
    rec.resolve(status === 404 ? new Response('not found', { status: 404 }) : jsonRes(payload, status));
    return true;
  },
  resolveBody: (id, payload, status = 200, idx = -1) => {
    const list = requests.filter((r) => r.pathname === '/api/nodes/' + encodeURIComponent(id) + '/body' && !r.settled);
    const rec = idx < 0 ? list[list.length - 1] : list[idx];
    if (!rec) return false;
    rec.resolve(jsonRes(payload, status));
    return true;
  },
};
</script></body></html>`;
}

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  ev<T>(expression: string): Promise<T>;
  errors: string[];
  close(): void;
}

describe('task-6964: instant frame-0 thread open seeded from feed root (CDP)', { skip: SKIP_CDP, timeout: 120_000 }, () => {
  let server: Server;
  let origin = '';
  let chrome: ChildProcess;
  let profileDir = '';
  let cdp: CdpClient;
  let bootSeq = 0;

  async function boot(): Promise<void> {
    const id = `b${++bootSeq}`;
    cdp.errors.length = 0;
    await cdp.send('Page.navigate', { url: `${origin}/?boot=${id}` });
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const ready = await cdp.ev<boolean>(
        `Boolean(window.__t6964?.bootId === '${id}' && document.querySelector('.swarm-feed article[data-message-id="m-zero"]'))`,
      ).catch(() => false);
      if (ready) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for feed boot ${id}; errors=${cdp.errors.join('; ')}`);
  }

  before(async () => {
    if (!CHROME_BIN) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found');
    const assetCache = new Map<string, Buffer>();
    server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', origin || 'http://127.0.0.1');
      if (u.pathname === '/') {
        const bootId = (u.searchParams.get('boot') ?? '0').replace(/[^a-zA-Z0-9_-]/g, '');
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildHtml(origin, bootId));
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
    profileDir = mkdtempSync(join(resolveTmpParent(), 'imp-t6964-'));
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
      const m = JSON.parse(String(msg.data)) as {
        id?: number; method?: string; params?: Record<string, unknown>;
        result?: Record<string, unknown>; error?: { message: string };
      };
      if (m.id && pend.has(m.id)) {
        const p = pend.get(m.id)!;
        pend.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        errors.push(JSON.stringify(m.params));
      }
    });
    const send = (method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pend.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const ev = async <T>(expression: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, ev, errors, close: () => ws.close() };
    await send('Runtime.enable');
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGTERM');
      await new Promise<void>((r) => {
        const t = setTimeout(() => { try { chrome.kill('SIGKILL'); } catch {} r(); }, 3000);
        chrome.once('exit', () => { clearTimeout(t); r(); });
      });
    }
    if (server) await new Promise<void>((r) => server.close(() => r()));
    if (profileDir) rmSync(profileDir, { recursive: true, force: true });
  });

  it('opens fresh 0-reply thread with 0 network fetch, 0 spinner, full metadata, optimistic reply, and live SSE reply', async (tc) => {
    await boot();
    const res = await cdp.ev<{
      hasRoot: boolean;
      text: string;
      hasTime: boolean;
      hasReaction: boolean;
      hasAttachment: boolean;
      hasDerivedProv: boolean;
      countHidden: boolean;
      hasMore: boolean;
      composerReady: boolean;
      lastCtxThread: string;
      threadFetches: number;
      flashes: { skeletons: number; stateCards: number; hiddenFeedWhileOpen: number };
      syncOpenHasRoot: boolean;
      syncOpenRafs: number;
      syncOpenMs: number;
      afterOptIds: string[];
      afterOptFetches: number;
      afterSseIds: string[];
      afterSseFetches: number;
      widgetErrors: string[];
    }>(`(async () => {
      const t = window.__t6964;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const raf2 = async () => { await new Promise(requestAnimationFrame); await new Promise(requestAnimationFrame); };
      await raf2();
      t.resetFlashes();

      // Tap the real reply trigger on the 1-message root in the main chat feed.
      const btn = document.querySelector('.swarm-feed article[data-message-id="m-zero"] [data-action="reply"], .swarm-feed article[data-message-id="m-zero"] .swarm-reply-action');
      if (!btn) throw new Error('missing reply trigger on m-zero in feed');
      btn.click();

      // Wait only for the first-time lazy widget mount (zero network responses are released!).
      for (let i = 0; i < 100 && !document.querySelector('.swarm-thread'); i++) await wait(10);
      const pane = document.querySelector('.swarm-thread');
      const art = pane?.querySelector('article[data-message-id="m-zero"]');
      const feed = pane?.querySelector('imp-feed');
      const countEl = pane?.querySelector('.swarm-thread-count');
      const omni = t.wb.omnibox?.element ?? null;
      const provBar = pane.querySelector('.swarm-thread-provenance');
      const snap = {
        hasRoot: Boolean(art && !feed?.hidden),
        text: art?.textContent ?? '',
        hasTime: Boolean(art?.querySelector('time')),
        hasReaction: Boolean(art?.textContent?.includes('👍') && art?.textContent?.includes('2')),
        hasAttachment: Boolean(art?.textContent?.includes('design-notes.pdf')),
        hasDerivedProv: Boolean(provBar && !provBar.hidden && provBar.textContent?.trim()),
        countHidden: Boolean(countEl?.hidden),
        hasMore: Boolean(feed?.hasMore),
        composerReady: Boolean(omni && !omni.disabled),
        lastCtxThread: t.threadContexts[t.threadContexts.length - 1]?.threadId ?? '',
      };

      // Wait past the delayed-loader threshold (150ms): still 0 thread fetches & 0 flashes.
      await wait(250);
      const threadFetches = t.requests.filter((r) => r.threadId === 'm-zero').length;

      // Also verify true synchronous frame-0 (0 rAF, 0 await) tap-to-open via the real feed reply button.
      t.wb.openThread('m-deep-l1');
      await raf2();
      if (pane.querySelector('article[data-message-id="m-zero"]')) {
        throw new Error('expected m-zero unmounted before sync tap-to-open');
      }
      let syncOpenRafs = 0;
      const rid = requestAnimationFrame(() => { syncOpenRafs++; });
      const t0 = performance.now();
      btn.click();
      const syncOpenMs = performance.now() - t0;
      const syncOpenHasRoot = Boolean(
        pane.dataset.open === 'true'
        && !feed.hidden
        && pane.querySelector('article[data-message-id="m-zero"]')
        && pane.querySelectorAll('imp-skeleton').length === 0
      );
      cancelAnimationFrame(rid);
      await raf2();

      // Optimistic new reply (commit held in flight) appends immediately with 0 spurious thread fetch.
      t.setHoldCommit(true);
      const optP = t.wb.dispatcher.dispatch('swarm.message.send', {
        body: 'Optimistic reply on 0-reply thread',
        replyTo: 'm-zero',
      });
      await raf2();
      const afterOptIds = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);
      const afterOptFetches = t.requests.filter((r) => r.threadId === 'm-zero').length;
      t.setHoldCommit(false);
      t.releaseCommits();
      await optP;

      // Live SSE reply from agent:lead arrives and appends immediately without triggering a backfill.
      t.rcState.revs.set('feed:main', 8);
      t.rcState.revs.set('thread:m-zero', 1);
      t.emitDelta({
        kind: 'delta', storeId: 'default', txSeq: 50, lastSeq: 50,
        ops: [
          { kind: 'put_node', node: { id: 'm-zero-sse', version: 1, updated_at: t.baseTs + 110_000, owner: 'agent:lead', deleted: false, tags: ['message', 'channel:main'], body: { author: 'lead', author_kind: 'agent', text: 'Live SSE reply', thread_id: 'm-zero', created_at: t.baseTs + 110_000 } } },
          { kind: 'put_edge', edge: { src: 'm-zero-sse', kind: 'replies_to', dst: 'node:m-zero' } },
        ],
      });
      await raf2();
      const afterSseIds = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);
      const afterSseFetches = t.requests.filter((r) => r.threadId === 'm-zero').length;

      return {
        ...snap,
        threadFetches,
        flashes: { ...t.flashes },
        syncOpenHasRoot,
        syncOpenRafs,
        syncOpenMs,
        afterOptIds,
        afterOptFetches,
        afterSseIds,
        afterSseFetches,
        widgetErrors: [...t.widgetErrors],
      };
    })()`);

    assert.equal(res.hasRoot, true, 'root must render immediately with zero network response');
    assert.match(res.text, /lead/i);
    assert.match(res.text, /Single root message already loaded in main chat\./);
    assert.equal(res.hasTime, true, 'timestamp must be rendered on frame 0');
    assert.equal(res.hasReaction, true, 'embedded reaction chip must be rendered on frame 0');
    assert.equal(res.hasAttachment, true, 'attachment metadata must be rendered on frame 0');
    assert.equal(res.hasDerivedProv, true, 'seeded derived_goals provenance bar must render on 0-reply skip');
    assert.equal(res.countHidden, true, '0-reply thread hides reply count badge');
    assert.equal(res.hasMore, false, '0-reply thread must not show Load older');
    assert.equal(res.composerReady, true, 'reply composer must be ready immediately');
    assert.equal(res.lastCtxThread, 'm-zero');
    assert.equal(res.threadFetches, 0, 'confirmed-fresh 0-reply thread must skip /api/feed thread fetch');
    assert.deepEqual(res.flashes, { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 });
    assert.equal(res.syncOpenHasRoot, true, 'mounted thread must render synchronously on frame 0');
    assert.equal(res.syncOpenRafs, 0, 'frame-0 render must occur before any rAF');
    tc.diagnostic(`frame-0 syncOpenMs (0-reply)=${res.syncOpenMs.toFixed(2)}ms`);
    assert.equal(res.afterOptIds.length, 2, `expected root + optimistic reply, got ${JSON.stringify(res.afterOptIds)}`);
    assert.equal(res.afterOptIds[0], 'm-zero');
    assert.equal(res.afterOptFetches, 0);
    assert.equal(res.afterSseIds.length, 3, `expected root + opt + sse reply, got ${JSON.stringify(res.afterSseIds)}`);
    assert.equal(res.afterSseIds[0], 'm-zero');
    assert.ok(res.afterSseIds.includes('m-zero-sse'));
    assert.equal(res.afterSseFetches, 0);
    assert.deepEqual(res.widgetErrors, []);
    assert.deepEqual(cdp.errors, []);
  });

  it('reconciles stale 0-reply and N-reply threads in background without blanking, shifting root, or stealing composer focus', async (tc) => {
    await boot();
    const res = await cdp.ev<{
      stale: {
        syncRoot: boolean;
        rafs: number;
        ms: number;
        fetches: number;
        idsAfter: string[];
        sameRootEl: boolean;
        topDelta: number;
        keptFocus: boolean;
        keptDraft: string;
        flashes: { skeletons: number; stateCards: number; hiddenFeedWhileOpen: number };
      };
      multi: {
        syncRoot: boolean;
        rafs: number;
        ms: number;
        countBefore: string;
        dividerBefore: string;
        hasMoreBefore: boolean;
        idsAfter: string[];
        countAfter: string;
        sameRootEl: boolean;
        topDelta: number;
        keptFocus: boolean;
        keptDraft: string;
        flashes: { skeletons: number; stateCards: number; hiddenFeedWhileOpen: number };
      };
      work: {
        syncRoot: boolean;
        rafs: number;
        fetches: number;
        hasOriginAfter: boolean;
        flashes: { skeletons: number; stateCards: number; hiddenFeedWhileOpen: number };
      };
      widgetErrors: string[];
    }>(`(async () => {
      const t = window.__t6964;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const waitFor = async (fn, ms = 2000) => { const end = Date.now() + ms; while (!fn() && Date.now() < end) await wait(10); };
      const raf2 = async () => { await new Promise(requestAnimationFrame); await new Promise(requestAnimationFrame); };
      // Warm-mount the thread pane once on fresh m-zero, then test synchronous frame-0 switches.
      t.wb.openThread('m-zero');
      for (let i = 0; i < 100 && !t.handles.get('slot:swarm.thread'); i++) await wait(10);
      await raf2();
      const pane = document.querySelector('.swarm-thread');
      const feed = pane.querySelector('imp-feed');
      const omni = t.wb.omnibox.element;
      const focusOmni = (val) => {
        t.wb.omnibox.focus(false);
        omni.value = val;
        omni.dispatchEvent(new Event('input', { bubbles: true }));
      };
      const isOmniFocused = () => Boolean(document.activeElement && (document.activeElement === omni || omni.contains(document.activeElement) || document.activeElement.closest?.('imp-omnibox, imp-composer')));

      // 1. Stale 0-reply (revConfirmed = false): root renders on frame 0, quietly revalidates, appends late reply.
      t.rcState.revConfirmed = false;
      t.resetFlashes();
      let sRafs = 0;
      const sRid = requestAnimationFrame(() => { sRafs++; });
      const st0 = performance.now();
      t.wb.openThread('m-stale', { focusOmnibox: true });
      const sMs = performance.now() - st0;
      const sRoot0 = pane.querySelector('article[data-message-id="m-stale"]');
      const sSyncRoot = Boolean(sRoot0 && !feed.hidden && pane.querySelectorAll('imp-skeleton').length === 0);
      cancelAnimationFrame(sRid);
      await raf2();
      const sTop0 = sRoot0.getBoundingClientRect().top;
      focusOmni('draft while stale loading');
      await wait(250); // stalled past delayed-loader threshold
      const sFetches = t.requests.filter((r) => r.threadId === 'm-stale').length;
      t.resolveThread('m-stale', {
        ok: true, channel: 'main', thread_root_id: 'm-stale',
        root: t.mkPost('m-stale', 'Zero-reply root whose domain rev becomes unconfirmed.', 20_000),
        replies: [t.mkPost('m-stale-r1', 'Arrived between feed load and tap.', 21_000, { bodyExtra: { thread_id: 'm-stale' } })],
        edges: [{ src: 'm-stale-r1', kind: 'replies_to', dst: 'node:m-stale' }],
        has_more: false, next_cursor: null,
      });
      await waitFor(() => Boolean(pane.querySelector('article[data-message-id="m-stale-r1"]')));
      await raf2();
      const sRoot1 = pane.querySelector('article[data-message-id="m-stale"]');
      const stale = {
        syncRoot: sSyncRoot,
        rafs: sRafs,
        ms: sMs,
        fetches: sFetches,
        idsAfter: [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId),
        sameRootEl: sRoot0 === sRoot1 && sRoot0.isConnected,
        topDelta: Math.abs(sRoot1.getBoundingClientRect().top - sTop0),
        keptFocus: isOmniFocused(),
        keptDraft: omni.value,
        flashes: { ...t.flashes },
      };

      // 2. N-reply (reply_count = 3): root + "3 replies" on frame 0, no Load older flash, appends 3 replies cleanly.
      t.rcState.revConfirmed = true;
      t.resetFlashes();
      let mRafs = 0;
      const mRid = requestAnimationFrame(() => { mRafs++; });
      const mt0 = performance.now();
      t.wb.openThread('m-multi', { focusOmnibox: true });
      const mMs = performance.now() - mt0;
      const mRoot0 = pane.querySelector('article[data-message-id="m-multi"]');
      const mSyncRoot = Boolean(mRoot0 && !feed.hidden && pane.querySelectorAll('imp-skeleton').length === 0);
      const countBefore = pane.querySelector('.swarm-thread-count')?.textContent ?? '';
      const dividerBefore = pane.querySelector('.swarm-replies-count')?.textContent ?? '';
      const hasMoreBefore = Boolean(feed.hasMore);
      cancelAnimationFrame(mRid);
      await raf2();
      const mTop0 = mRoot0.getBoundingClientRect().top;
      focusOmni('draft on multi thread');
      await wait(250);
      t.resolveThread('m-multi', {
        ok: true, channel: 'main', thread_root_id: 'm-multi',
        root: t.mkPost('m-multi', 'Multi-reply root painted before replies arrive.', 30_000),
        replies: [1, 2, 3].map((i) => t.mkPost('m-multi-r' + i, 'Reply number ' + i, 30_000 + i * 1000, { bodyExtra: { thread_id: 'm-multi' } })),
        edges: [1, 2, 3].map((i) => ({ src: 'm-multi-r' + i, kind: 'replies_to', dst: 'node:m-multi' })),
        has_more: false, next_cursor: null,
      });
      await waitFor(() => Boolean(pane.querySelector('article[data-message-id="m-multi-r3"]')));
      await raf2();
      const mRoot1 = pane.querySelector('article[data-message-id="m-multi"]');
      const multi = {
        syncRoot: mSyncRoot,
        rafs: mRafs,
        ms: mMs,
        countBefore,
        dividerBefore,
        hasMoreBefore,
        idsAfter: [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId),
        countAfter: pane.querySelector('.swarm-thread-count')?.textContent ?? '',
        sameRootEl: mRoot0 === mRoot1 && mRoot0.isConnected,
        topDelta: Math.abs(mRoot1.getBoundingClientRect().top - mTop0),
        keptFocus: isOmniFocused(),
        keptDraft: omni.value,
        flashes: { ...t.flashes },
      };

      // 3. Work-ref 0-reply root: renders on frame 0, quietly revalidates thread_origins in background.
      t.resetFlashes();
      let wRafs = 0;
      const wRid = requestAnimationFrame(() => { wRafs++; });
      t.wb.openThread('m-work');
      const wSyncRoot = Boolean(pane.querySelector('article[data-message-id="m-work"]') && !feed.hidden && pane.querySelectorAll('imp-skeleton').length === 0);
      cancelAnimationFrame(wRid);
      await waitFor(() => t.requests.some((r) => r.threadId === 'm-work'));
      const wFetches = t.requests.filter((r) => r.threadId === 'm-work').length;
      t.resolveThread('m-work', {
        ok: true, channel: 'main', thread_root_id: 'm-work',
        root: t.mkPost('m-work', 'Zero-reply root linked to a task.', 25_000, { bodyExtra: { task_id: 'task-42' } }),
        replies: [], edges: [],
        thread_origins: [{ message_id: 'm-orig', thread_id: 'm-orig', author: 'alice', channel: 'main', snippet: 'Origin ask', primary: true, deleted: false }],
        has_more: false, next_cursor: null,
      });
      await waitFor(() => {
        const b = pane.querySelector('.swarm-thread-provenance');
        return Boolean(b && !b.hidden && b.textContent?.trim());
      });
      const wBar = pane.querySelector('.swarm-thread-provenance');
      const work = {
        syncRoot: wSyncRoot,
        rafs: wRafs,
        fetches: wFetches,
        hasOriginAfter: Boolean(wBar && !wBar.hidden && wBar.textContent?.trim()),
        flashes: { ...t.flashes },
      };

      return { stale, multi, work, widgetErrors: [...t.widgetErrors] };
    })()`);

    assert.equal(res.stale.syncRoot, true);
    assert.equal(res.stale.rafs, 0);
    assert.equal(res.stale.fetches, 1, 'unconfirmed 0-reply thread must quietly background-revalidate once');
    assert.deepEqual(res.stale.idsAfter, ['m-stale', 'm-stale-r1']);
    assert.equal(res.stale.sameRootEl, true, 'root DOM node must not be replaced/blanked');
    assert.ok(res.stale.topDelta <= 1, `root shifted by ${res.stale.topDelta}px`);
    assert.equal(res.stale.keptFocus, true);
    assert.equal(res.stale.keptDraft, 'draft while stale loading');
    assert.deepEqual(res.stale.flashes, { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 });

    assert.equal(res.multi.syncRoot, true);
    assert.equal(res.multi.rafs, 0);
    tc.diagnostic(`frame-0 syncOpenMs (stale 0-reply)=${res.stale.ms.toFixed(2)}ms (3-reply)=${res.multi.ms.toFixed(2)}ms`);
    assert.equal(res.multi.countBefore, '3 replies');
    assert.equal(res.multi.dividerBefore, '3 replies', 'must not flash "No replies yet" while hydrating N-reply thread');
    assert.equal(res.multi.hasMoreBefore, false);
    assert.deepEqual(res.multi.idsAfter, ['m-multi', 'm-multi-r1', 'm-multi-r2', 'm-multi-r3']);
    assert.equal(res.multi.countAfter, '3 replies');
    assert.equal(res.multi.sameRootEl, true, 'root DOM node must stay mounted when replies hydrate');
    assert.ok(res.multi.topDelta <= 1, `root shifted by ${res.multi.topDelta}px`);
    assert.equal(res.multi.keptFocus, true);
    assert.equal(res.multi.keptDraft, 'draft on multi thread');
    assert.deepEqual(res.multi.flashes, { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 });
    assert.equal(res.work.syncRoot, true, 'work-ref 0-reply root must still render on frame 0');
    assert.equal(res.work.rafs, 0);
    assert.equal(res.work.fetches, 1, 'work-ref 0-reply root must quietly fetch thread_origins');
    assert.equal(res.work.hasOriginAfter, true, 'thread_origins provenance bar must appear after revalidation');
    assert.deepEqual(res.work.flashes, { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 });
    assert.deepEqual(res.widgetErrors, []);
    assert.deepEqual(cdp.errors, []);
  });

  it('hydrates truncated root via /api/nodes/{id}/body, handles deep-link L1/network/404, and cancels A->B->A & store/channel switches', async () => {
    await boot();
    const res = await cdp.ev<{
      trunc: {
        previewSync: boolean;
        bodyFetches: number;
        fullAfterBody: boolean;
        fullAfterTruncThread: boolean;
        hasTime: boolean;
        flashes: { skeletons: number; stateCards: number; hiddenFeedWhileOpen: number };
      };
      deep: {
        l1IdsSync: string[];
        l1Fetches: number;
        coldFetches: number;
        coldSawStateCard: number;
        coldIdsAfter: string[];
        notFoundTitle: string;
      };
      cancel: {
        aThreadAborted: boolean;
        aBodyAborted: boolean;
        bIdsAfterLateA: string[];
        bTextHasAlpha: boolean;
        backToAIds: string[];
        storeBHasDefaultRoot: boolean;
        storeBFetchCount: number;
        channelSwitchAborted: boolean;
      };
      widgetErrors: string[];
    }>(`(async () => {
      const t = window.__t6964;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const raf2 = async () => { await new Promise(requestAnimationFrame); await new Promise(requestAnimationFrame); };
      t.wb.openThread('m-zero');
      for (let i = 0; i < 100 && !t.handles.get('slot:swarm.thread'); i++) await wait(10);
      await raf2();
      const pane = document.querySelector('.swarm-thread');
      const feed = pane.querySelector('imp-feed');

      // 1. Truncated root body: preview on frame 0, full body via /api/nodes/m-trunc/body even if thread fetch stays truncated.
      t.resetFlashes();
      t.wb.openThread('m-trunc');
      const previewSync = Boolean(pane.querySelector('article[data-message-id="m-trunc"]')?.textContent?.includes('Inline truncated preview only...') && !feed.hidden);
      const waitFor = async (fn, ms = 2000) => { const end = Date.now() + ms; while (!fn() && Date.now() < end) await wait(10); };
      await waitFor(() => t.requests.some((r) => r.pathname === '/api/nodes/m-trunc/body'));
      const bodyFetches = t.requests.filter((r) => r.pathname === '/api/nodes/m-trunc/body').length;
      t.resolveBody('m-trunc', {
        ok: true, id: 'm-trunc', version: 2, updated_at: t.baseTs + 40_000, body_truncated: false,
        body: { author: 'lead', author_kind: 'agent', text: 'FULL LOSSLESS BODY FROM NODE ENDPOINT.' },
      });
      await waitFor(() => Boolean(pane.querySelector('article[data-message-id="m-trunc"]')?.textContent?.includes('FULL LOSSLESS BODY FROM NODE ENDPOINT.')));
      await raf2();
      const fullAfterBody = Boolean(pane.querySelector('article[data-message-id="m-trunc"]')?.textContent?.includes('FULL LOSSLESS BODY FROM NODE ENDPOINT.'));
      // Even when /api/feed?thread_root_id=m-trunc resolves with a still-truncated inline root, full body stays intact.
      t.resolveThread('m-trunc', {
        ok: true, channel: 'main', thread_root_id: 'm-trunc',
        root: t.mkPost('m-trunc', 'Inline truncated preview only...', 40_000, { body_truncated: true, version: 2 }),
        replies: [], edges: [], has_more: false, next_cursor: null,
      });
      await wait(20);
      await raf2();
      const truncArt = pane.querySelector('article[data-message-id="m-trunc"]');
      const trunc = {
        previewSync,
        bodyFetches,
        fullAfterBody,
        fullAfterTruncThread: Boolean(truncArt?.textContent?.includes('FULL LOSSLESS BODY FROM NODE ENDPOINT.')),
        hasTime: Boolean(truncArt?.querySelector('time')),
        flashes: { ...t.flashes },
      };

      // 2. Deep-linked threads without feed entry: (a) ReadCache L1, (b) single cold network load, (c) 404.
      t.wb.openThread('m-deep-l1');
      const l1IdsSync = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);
      await wait(50);
      const l1Fetches = t.requests.filter((r) => r.threadId === 'm-deep-l1').length;

      t.resetFlashes();
      t.wb.openThread('m-deep-cold');
      await wait(60);
      const coldFetches = t.requests.filter((r) => r.threadId === 'm-deep-cold').length;
      const coldSawStateCard = t.flashes.stateCards;
      t.resolveThread('m-deep-cold', {
        ok: true, channel: 'main', thread_root_id: 'm-deep-cold',
        root: t.mkPost('m-deep-cold', 'Cold deep-linked root.', 2_000),
        replies: [], edges: [], has_more: false, next_cursor: null,
      });
      await waitFor(() => Boolean(pane.querySelector('article[data-message-id="m-deep-cold"]')));
      await raf2();
      const coldIdsAfter = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);

      t.wb.openThread('m-missing');
      await waitFor(() => t.requests.some((r) => r.threadId === 'm-missing'));
      t.resolveThread('m-missing', null, 404);
      await waitFor(() => { const el = pane.querySelector('imp-state-card'); return Boolean(el && !el.hidden); });
      await raf2();
      const sc = pane.querySelector('imp-state-card');
      const notFoundTitle = sc && !sc.hidden ? (sc.title || '') : '';
      const deep = { l1IdsSync, l1Fetches, coldFetches, coldSawStateCard, coldIdsAfter, notFoundTitle };

      // 3. Rapid A -> B -> A cancellation + store switch + channel switch.
      t.wb.openThread('m-swap-a');
      await wait(40);
      const aThreadReq = t.requests.find((r) => r.threadId === 'm-swap-a');
      const aBodyReq = t.requests.find((r) => r.pathname === '/api/nodes/m-swap-a/body');
      t.wb.openThread('m-swap-b');
      await wait(40);
      const aThreadAborted = Boolean(aThreadReq?.aborted);
      const aBodyAborted = Boolean(aBodyReq?.aborted);
      // Force-resolve A's stale responses anyway; B must stay completely untouched.
      aThreadReq?.resolve(t.jsonRes({
        ok: true, channel: 'main', thread_root_id: 'm-swap-a',
        root: t.mkPost('m-swap-a', 'LATE ALPHA ROOT', 50_000),
        replies: [t.mkPost('m-swap-a-r1', 'LATE ALPHA REPLY', 51_000, { bodyExtra: { thread_id: 'm-swap-a' } })],
        edges: [], has_more: false, next_cursor: null,
      }));
      aBodyReq?.resolve(t.jsonRes({
        ok: true, id: 'm-swap-a', version: 1, updated_at: t.baseTs + 50_000, body_truncated: false,
        body: { author: 'lead', text: 'LATE ALPHA FULL BODY' },
      }));
      await raf2();
      const bIdsAfterLateA = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);
      const bTextHasAlpha = (pane.textContent ?? '').includes('ALPHA');

      // Back to A: renders A's seeded root synchronously.
      t.wb.openThread('m-swap-a');
      const backToAIds = [...pane.querySelectorAll('article[data-message-id]')].map((e) => e.dataset.messageId);
      await wait(40);

      // Store switch to store-b on same thread ID m-zero: zero cross-store bleed of default's root!
      t.wb.setParams({ view: 'chat', thread: 'm-zero', store_id: 'store-b' });
      await wait(40);
      const storeBHasDefaultRoot = Boolean(
        !feed.hidden && pane.querySelector('article[data-message-id="m-zero"]')
      ) || (pane.textContent ?? '').includes('Single root message already loaded in main chat.');
      const storeBReq = t.requests.find((r) => r.threadId === 'm-zero' && r.storeId === 'store-b');
      const storeBFetchCount = t.requests.filter((r) => r.threadId === 'm-zero' && r.storeId === 'store-b').length;

      // Channel switch closing the thread aborts the in-flight store-b fetch.
      t.wb.setParams({ view: 'chat', channel: 'ops', thread: '', store_id: 'store-b' });
      await wait(40);
      const channelSwitchAborted = Boolean(storeBReq?.aborted);

      return {
        trunc,
        deep,
        cancel: {
          aThreadAborted, aBodyAborted, bIdsAfterLateA, bTextHasAlpha,
          backToAIds, storeBHasDefaultRoot, storeBFetchCount, channelSwitchAborted,
        },
        widgetErrors: [...t.widgetErrors],
      };
    })()`);

    assert.equal(res.trunc.previewSync, true, 'truncated root preview must render on frame 0');
    assert.equal(res.trunc.bodyFetches, 1, 'must request /api/nodes/{id}/body once');
    assert.equal(res.trunc.fullAfterBody, true, `full body must replace preview without waiting on thread fetch: ${JSON.stringify(res.trunc)}`);
    assert.equal(res.trunc.fullAfterTruncThread, true, 'full body must survive still-truncated thread fetch');
    assert.equal(res.trunc.hasTime, true, 'timestamp must be preserved after body hydration');
    assert.deepEqual(res.trunc.flashes, { skeletons: 0, stateCards: 0, hiddenFeedWhileOpen: 0 });

    assert.deepEqual(res.deep.l1IdsSync, ['m-deep-l1', 'm-deep-l1-r1']);
    assert.equal(res.deep.l1Fetches, 0);
    assert.equal(res.deep.coldFetches, 1);
    assert.equal(res.deep.coldSawStateCard, 0, 'cold deep link must not flash Thread not found');
    assert.deepEqual(res.deep.coldIdsAfter, ['m-deep-cold']);
    assert.equal(res.deep.notFoundTitle, 'Thread not found');

    assert.equal(res.cancel.aThreadAborted, true, 'switching A -> B must abort A thread fetch');
    assert.equal(res.cancel.aBodyAborted, true, 'switching A -> B must abort A body fetch');
    assert.deepEqual(res.cancel.bIdsAfterLateA, ['m-swap-b']);
    assert.equal(res.cancel.bTextHasAlpha, false);
    assert.deepEqual(res.cancel.backToAIds, ['m-swap-a']);
    assert.equal(res.cancel.storeBHasDefaultRoot, false, 'store switch must not bleed default root');
    assert.equal(res.cancel.storeBFetchCount, 1);
    assert.equal(res.cancel.channelSwitchAborted, true);
    assert.deepEqual(res.widgetErrors, []);
    assert.deepEqual(cdp.errors, []);
  });

  it('does not spin-loop or flash missing while reconnecting and recovers thread after 502 on reconnect/resync (task-6973)', async (tc) => {
    if (SKIP_CDP) { tc.skip(SKIP_CDP); return; }
    await boot();
    const res = await cdp.ev<{
      reconnPhase: string;
      probesEarly: number;
      probesLate: number;
      reconnNetCalls: number;
      reconnStateCards: number;
      reconnRect: number[] | null;
      reconnIds: string[];
      after502ReconnFetches: number;
      after502ReconnIds: string[];
      after502ResyncFetches: number;
      after502ResyncIds: string[];
      widgetErrors: string[];
    }>(`(async () => {
      const t = window.__t6964;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const raf2 = async () => { await new Promise(requestAnimationFrame); await new Promise(requestAnimationFrame); };
      const cacheSym = Symbol.for('imp.offlineCache.v1');
      const prevCache = globalThis[cacheSym];
      let getPageCalls = 0;
      // Install a shared offline cache that misses with a 2ms yield (so a spin loop is measurable without wedging Chrome).
      globalThis[cacheSym] = {
        storeId: 'default',
        peekPage: () => null,
        getPage: async () => { getPageCalls++; await wait(2); return null; },
        putPage: async () => {},
        acquireBlobUrl: async () => null,
      };
      try {
        // 1. Open an uncached thread while syncPhase === 'reconnecting'.
        t.emitStatus('reconnecting');
        await wait(20);
        const reconnPhase = t.memState.sync.peek().phase;
        t.resetFlashes();
        getPageCalls = 0;
        t.wb.setParams({ view: 'chat', channel: 'main', thread: 'm-reconn-cold' });
        for (let i = 0; i < 100 && !document.querySelector('.swarm-thread'); i++) await wait(10);
        await wait(40);
        const probesEarly = getPageCalls;
        await wait(120);
        const probesLate = getPageCalls;
        const reconnNetCalls = t.requests.filter((r) => r.threadId === 'm-reconn-cold').length;
        const reconnStateCards = t.flashes.stateCards;

        // Reconnect -> live must automatically fetch and render root + reply with non-zero pane box.
        t.emitStatus('live');
        for (let i = 0; i < 50 && !t.requests.some((r) => r.threadId === 'm-reconn-cold'); i++) await wait(10);
        t.resolveThread('m-reconn-cold', {
          ok: true, channel: 'main', thread_root_id: 'm-reconn-cold',
          root: t.mkPost('m-reconn-cold', 'Recovered after reconnect', 70_000),
          replies: [t.mkPost('m-reconn-cold-r1', 'Reply after reconnect', 71_000)],
          edges: [{ src: 'm-reconn-cold-r1', kind: 'replies_to', dst: 'node:m-reconn-cold', created_at: t.baseTs + 71_000 }],
          has_more: false, next_cursor: null,
        });
        await wait(60);
        await raf2();
        const pane = document.querySelector('.swarm-thread');
        const pr = pane?.getBoundingClientRect();
        const reconnRect = pr ? [Math.round(pr.width), Math.round(pr.height)] : null;
        const reconnIds = [...(pane?.querySelectorAll('article[data-message-id]') ?? [])].map((e) => e.dataset.messageId);

        // 2. HTTP 502 while live -> no immediate retry loop, then recovers on reconnecting -> live.
        t.wb.setParams({ view: 'chat', channel: 'main', thread: 'm-502-reconn' });
        for (let i = 0; i < 50 && !t.requests.some((r) => r.threadId === 'm-502-reconn'); i++) await wait(10);
        t.resolveThread('m-502-reconn', { error: 'bad gateway' }, 502);
        await wait(60);
        t.emitStatus('reconnecting');
        await wait(20);
        t.emitStatus('live');
        for (let i = 0; i < 50 && t.requests.filter((r) => r.threadId === 'm-502-reconn').length < 2; i++) await wait(10);
        const after502ReconnFetches = t.requests.filter((r) => r.threadId === 'm-502-reconn').length;
        t.resolveThread('m-502-reconn', {
          ok: true, channel: 'main', thread_root_id: 'm-502-reconn',
          root: t.mkPost('m-502-reconn', 'Recovered 502 on live', 80_000),
          replies: [], edges: [], has_more: false, next_cursor: null,
        });
        await wait(60);
        await raf2();
        const after502ReconnIds = [...(pane?.querySelectorAll('article[data-message-id]') ?? [])].map((e) => e.dataset.messageId);

        // 3. HTTP 502 while live -> recovers on SSE resync event (liveResyncGen bump).
        t.wb.setParams({ view: 'chat', channel: 'main', thread: 'm-502-resync' });
        for (let i = 0; i < 50 && !t.requests.some((r) => r.threadId === 'm-502-resync'); i++) await wait(10);
        t.resolveThread('m-502-resync', { error: 'bad gateway' }, 502);
        await wait(60);
        t.emitDelta({ kind: 'resync', storeId: 'default', reason: 'gap_exceeded', headSeq: 10 });
        for (let i = 0; i < 50 && t.requests.filter((r) => r.threadId === 'm-502-resync').length < 2; i++) await wait(10);
        const after502ResyncFetches = t.requests.filter((r) => r.threadId === 'm-502-resync').length;
        t.resolveThread('m-502-resync', {
          ok: true, channel: 'main', thread_root_id: 'm-502-resync',
          root: t.mkPost('m-502-resync', 'Recovered 502 on resync', 90_000),
          replies: [], edges: [], has_more: false, next_cursor: null,
        });
        await wait(60);
        await raf2();
        const after502ResyncIds = [...(pane?.querySelectorAll('article[data-message-id]') ?? [])].map((e) => e.dataset.messageId);

        return {
          reconnPhase, probesEarly, probesLate, reconnNetCalls, reconnStateCards,
          reconnRect, reconnIds, after502ReconnFetches, after502ReconnIds,
          after502ResyncFetches, after502ResyncIds, widgetErrors: [...t.widgetErrors],
        };
      } finally {
        if (prevCache === undefined) delete globalThis[cacheSym];
        else globalThis[cacheSym] = prevCache;
      }
    })()`);

    assert.equal(res.reconnPhase, 'reconnecting');
    assert.ok(res.probesEarly >= 1 && res.probesEarly <= 4, `expected single cache probe while reconnecting, got ${res.probesEarly}`);
    assert.equal(res.probesLate, res.probesEarly, `expected 0 extra cache probes while reconnecting (no spin loop), got ${res.probesEarly} -> ${res.probesLate}`);
    assert.equal(res.reconnNetCalls, 0);
    assert.equal(res.reconnStateCards, 0, 'must not flash Thread not found while reconnecting');
    assert.ok(res.reconnRect && res.reconnRect[0]! > 0 && res.reconnRect[1]! > 0, `expected non-zero thread pane: ${JSON.stringify(res.reconnRect)}`);
    assert.deepEqual(res.reconnIds, ['m-reconn-cold', 'm-reconn-cold-r1']);
    assert.equal(res.after502ReconnFetches, 2, 'must retry failed 502 thread fetch once on reconnecting -> live');
    assert.deepEqual(res.after502ReconnIds, ['m-502-reconn']);
    assert.equal(res.after502ResyncFetches, 2, 'must retry failed 502 thread fetch once on SSE resync');
    assert.deepEqual(res.after502ResyncIds, ['m-502-resync']);
    assert.deepEqual(res.widgetErrors, []);
    assert.deepEqual(cdp.errors, []);
  });
});
