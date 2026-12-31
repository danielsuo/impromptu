/**
 * Frame-sampled headless Chrome CDP regression suite for task-447:
 * zero bottom-scroll flicker and zero lost bottom-pin across Chat (`swarm.feed`),
 * Thread (`swarm.thread`), and desktop side-by-side Chat+Thread during the full
 * send -> ack -> thinking/tool preview -> short/tall reply -> activity hide -> idle
 * lifecycle, while strictly preserving intentional user scroll-up anchoring.
 *
 * Covers 1440x900, 443x862, and 375x812 (incl. iOS reserve), LTR & RTL, full & reduced motion.
 * Fail-closed when `IMP_REQUIRE_CDP=1`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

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
  const dir = sp.get('dir') === 'rtl' ? 'rtl' : 'ltr';
  const motion = sp.get('motion') === 'reduce' ? 'reduce' : 'full';
  const ios = sp.get('ios') === '1';
  const live = sp.get('live') === '1';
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
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="${motion}" dir="${dir}"${ios ? ' data-imp-host="ios"' : ''}>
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
const LIVE = ${live ? 'true' : 'false'};
const pageAc = new AbortController();
const baseTransport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-447' });
let commitDelayMs = 0;
let holdSse = false;
const heldSse = [];
const deltaSubs = new Set();
const transport = {
  ...baseTransport,
  snapshot: (...a) => baseTransport.snapshot(...a),
  probe: (...a) => baseTransport.probe(...a),
  async commit(req, sig) {
    if (commitDelayMs > 0) await new Promise((r) => setTimeout(r, commitDelayMs));
    return baseTransport.commit(req, sig);
  },
  connect(cursor, onEvent, sig) {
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

const baseTs = Date.now() - 3_600_000;
const seedOps = [
  { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now() } } } },
];
if (!LIVE) {
  for (let i = 1; i <= 40; i++) {
    const author = i % 2 === 1 ? 'human:alice' : 'agent:lead';
    const extra = i % 7 === 0 ? '\\n\\n- alpha\\n- beta\\n\\n\`\`\`ts\\nconst n = ' + i + ';\\n\`\`\`' : '';
    seedOps.push({ PutNode: { id: 'msg-' + i, tags: ['message', 'channel:main'], body: { author, body: 'Message #' + i + ' ' + 'context '.repeat(10) + extra, created_at: baseTs + i * 30_000, channel: 'main' } } });
  }
  for (let r = 1; r <= 30; r++) {
    const author = r % 2 === 1 ? 'human:alice' : 'agent:lead';
    seedOps.push({ PutNode: { id: 'rep-' + r, tags: ['message', 'channel:main'], body: { author, body: 'Reply #' + r + ' ' + 'detail '.repeat(12), created_at: baseTs + 1_300_000 + r * 10_000, channel: 'main', thread_id: 'msg-40' } } });
    seedOps.push({ PutEdge: { src: 'rep-' + r, kind: 'replies_to', dst: 'node:msg-40' } });
  }
}
await baseTransport.commit({ storeId: 'default', clientOpId: 'seed-447', preconditions: [], ops: seedOps }, pageAc.signal);

const memState = createState({ storeId: 'default', instanceId: 't447-${bootId}', transport, storage: null, channelFactory: null, url: null, signal: pageAc.signal });
await memState.start?.();
const wb = mountWorkbench(document.getElementById('imp-root'), {
  connectEvents: false,
  loadPlugins: false,
  initialPages: [
    { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', nav: 'primary', navOrder: 20, defaultPriority: 10, layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread', detailTitle: 'Thread', detailParam: 'thread', params: ['channel', 'thread', 'focus', 'q', 'filter'], scopeParam: 'channel', filterParams: ['q', 'filter'], unwindParams: ['thread'], slash: 'chat' },
  ],
  url: createMemoryUrlDriver('/'),
  draftPersistence: { loadSync: () => ({}), save: () => {} },
  backend: { async fetchBootstrap() { return { mentions: [], messages: [] }; }, async fetchPluginManifest() { return { plugins: [] }; } },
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
const fakeClient = LIVE ? {
  async json() { return { ok: true, channel: 'main', posts: [], replies: [], edges: [], has_more: false, next_cursor: null, store_uid: 'uid-447' }; },
} : undefined;
swarm.registerWidgets(reg, {
  getViewerUserName: () => 'alice',
  state: memState,
  signal: pageAc.signal,
  document,
  ...(LIVE ? {
    client: fakeClient,
    subscribeStoreDelta: (fn, sig) => { deltaSubs.add(fn); sig?.addEventListener('abort', () => deltaSubs.delete(fn)); return () => deltaSubs.delete(fn); },
  } : {}),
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
window.__t447 = {
  bootId: '${bootId}',
  wb, memState, baseTransport, pageAc, widgetErrors,
  setDelay: (ms) => { commitDelayMs = ms; },
  setHold: (v) => { holdSse = v; },
  flushSse: () => { while (heldSse.length) heldSse.shift()(); },
  emitDelta: (ev) => { for (const fn of deltaSubs) fn(ev); },
};
</script></body></html>`;
}

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  ev<T>(expression: string): Promise<T>;
  errors: string[];
  close(): void;
}

describe('task-447: Chat & Thread bottom-scroll pin CDP regression', { skip: SKIP_CDP, timeout: 120_000 }, () => {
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
    profileDir = mkdtempSync(join(process.env['SWARM_TMP_ROOT'] || tmpdir(), 'imp-t447-'));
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
    try {
      await stopChromeAndCleanProfile(chrome, profileDir);
    } finally {
      await new Promise<void>((r) => (server ? server.close(() => r()) : r()));
    }
  });

  let bootSeq = 0;
  async function boot(w: number, h: number, mobile: boolean, dpr: number, query: string, minItems = 40): Promise<void> {
    const bootId = String(++bootSeq);
    const sep = query.includes('?') ? '&' : '?';
    cdp.errors.length = 0;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await cdp.send('Page.navigate', { url: `${origin}/${query}${sep}boot=${bootId}` });
    for (let i = 0; i < 300; i++) {
      const ok = await cdp.ev<boolean>(
        minItems > 0
          ? `Boolean(window.__t447?.bootId === '${bootId}' && document.querySelector('#pane-chat imp-feed')?.items?.length >= ${minItems})`
          : `Boolean(window.__t447?.bootId === '${bootId}' && document.querySelector('#pane-chat imp-feed'))`,
      ).catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    const diag = await cdp.ev<string>(
      `JSON.stringify({ rs: document.readyState, id: window.__t447?.bootId ?? null, n: document.querySelector('#pane-chat imp-feed')?.items?.length ?? -1 })`,
    ).catch((e) => String(e));
    throw new Error(`Timed out booting ${w}x${h} ${query} (want boot=${bootId}, diag=${diag}, errors=${JSON.stringify(cdp.errors)})`);
  }

  const MATRIX = [
    { label: '1440x900 ltr full', w: 1440, h: 900, mobile: false, dpr: 1, query: '?dir=ltr&motion=full' },
    { label: '1440x900 rtl reduce', w: 1440, h: 900, mobile: false, dpr: 1, query: '?dir=rtl&motion=reduce' },
    { label: '443x862 ltr full', w: 443, h: 862, mobile: true, dpr: 2.625, query: '?dir=ltr&motion=full' },
    { label: '443x862 rtl reduce', w: 443, h: 862, mobile: true, dpr: 2.625, query: '?dir=rtl&motion=reduce' },
    { label: '375x812 ios ltr full', w: 375, h: 812, mobile: true, dpr: 3, query: '?dir=ltr&motion=full&ios=1' },
    { label: '375x812 ios rtl reduce', w: 375, h: 812, mobile: true, dpr: 3, query: '?dir=rtl&motion=reduce&ios=1' },
  ] as const;

  for (const cfg of MATRIX) {
    it(`stays pinned with 0 flicker frames & preserves scroll-up (${cfg.label})`, async () => {
      await boot(cfg.w, cfg.h, cfg.mobile, cfg.dpr, cfg.query);
      const res = await cdp.ev<{
        bad: Array<Record<string, unknown>>;
        widgetErrors: string[];
        afterDispatchDist: number;
        chatEnd: { dist: number; fp: boolean; sp: boolean; u: number; clearAboveBar: boolean };
        threadEnd: { dist: number; fp: boolean; sp: boolean; u: number; clearAboveBar: boolean };
        splitBothVisible: boolean;
        splitBottomMounted: boolean;
        actOpened: boolean;
        actExpanded: boolean;
        s3SyncDist: number;
        s8SyncDist: number;
        kb: { openDist: number; openFp: boolean; closeDist: number; closeFp: boolean };
        e4: { dist: number; fp: boolean };
        upFocused: { driftDuring: number; driftAfter: number; fpDuring: boolean; fpAfter: boolean; u: number; jump: boolean; thBadge: boolean; repinDist: number; repinFp: boolean; repinJump: boolean; repinThBadge: boolean; manualRepinFp: boolean };
      }>(`(async () => {
        const { wb, baseTransport, pageAc, setDelay, widgetErrors } = window.__t447;
        const rafs = async (n = 3) => { for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r)); };
        const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
        const settle = async () => { await rafs(4); await sleep(15); };
        await rafs(5); await sleep(40); await rafs(3);

        let phase = 'init';
        let stop = false;
        let allowDiv = false;
        const bad = [];
        const snap = (name, feed) => {
          if (!feed || feed.hidden) return null;
          const sc = feed.scrollerElement;
          if (!sc || sc.clientHeight <= 0) return null;
          const sh = sc.scrollHeight, ch = sc.clientHeight, top = sc.scrollTop;
          const dist = +(sh - ch - top).toFixed(2);
          const jump = feed.querySelector('.imp-feed-jump');
          const div = feed.querySelector('.imp-feed-unread');
          const items = feed.querySelectorAll('.imp-feed-item');
          const last = items[items.length - 1];
          const bb = document.getElementById('pane-bottombar');
          const clearAboveBar = !last || !bb || last.getBoundingClientRect().bottom <= bb.getBoundingClientRect().top + 1.5;
          const thUnread = name === 'thread' ? document.querySelector('#pane-chat-detail .swarm-thread-unread') : null;
          return {
            name, phase, top: +top.toFixed(1), ch, sh, dist,
            fp: feed.pinned.peek(), sp: sc.atBottom.peek(), u: feed.unreadCount.peek(),
            jump: Boolean(jump && !jump.hidden), div: Boolean(div),
            thBadge: Boolean(thUnread && !thUnread.hidden), clearAboveBar,
          };
        };
        const record = (kind, s) => {
          if (!s || stop) return;
          if (s.dist > 1 || !s.fp || !s.sp || s.jump || s.thBadge || s.u > 0 || (!allowDiv && s.div)) bad.push({ kind, ...s });
        };
        const watched = new Set();
        const watch = (name, feed) => {
          if (!feed || watched.has(feed)) return;
          watched.add(feed);
          feed.scrollerElement.addEventListener('scroll', () => record('scroll', snap(name, feed)), { passive: true });
          feed.addEventListener('imp-pin-change', (e) => {
            if (!stop) bad.push({ kind: 'pin:' + e.detail.pinned, ...(snap(name, feed) || { name, phase }) });
          });
        };
        const mc = new MessageChannel();
        const sample = (kind) => {
          const cf = document.querySelector('#pane-chat imp-feed');
          const tf = document.querySelector('#pane-chat-detail imp-feed');
          watch('chat', cf); watch('thread', tf);
          record(kind, snap('chat', cf));
          record(kind, snap('thread', tf));
        };
        mc.port1.onmessage = () => { if (!stop) sample('postRaf'); };
        const loop = () => { if (stop) return; sample('raf'); mc.port2.postMessage(0); requestAnimationFrame(loop); };
        requestAnimationFrame(loop);

        const tallMd = '# Deep Analysis\\n\\n' + Array.from({ length: 10 }, (_, i) =>
          '## Section ' + (i + 1) + '\\n\\nParagraph with @alice mention and layout details across frames. '.repeat(2) +
          '\\n\\n- Item A\\n- Item B\\n- Item C\\n'
        ).join('\\n') + '\\n\`\`\`ts\\n' + Array.from({ length: 24 }, (_, i) => 'export const line' + i + ' = ' + i + ';').join('\\n') + '\\n\`\`\`\\n\\nFinal closing line.';

        let op = 0;
        const commit = (ops) => baseTransport.commit({ storeId: 'default', clientOpId: 'op-' + (++op), preconditions: [], ops }, pageAc.signal);
        const setAgent = (meta) => commit([{ PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now(), ...meta } } } }]);
        const trace = (d) => document.dispatchEvent(new CustomEvent('imp-trace-progress', { detail: { agentId: 'lead', turn: 1, createdAt: Date.now(), ...d } }));

        const cf = document.querySelector('#pane-chat imp-feed');

        // 1. Main Chat: multiline draft (lazy omnibox upgrade) -> back-to-back sends -> ack -> activity -> streaming -> tall reply -> idle.
        phase = 'chat-send-1';
        setDelay(35);
        wb.omnibox.focus(false);
        wb.omnibox.element.value = 'Line 1\\nLine 2\\nLine 3\\nLine 4\\nLine 5\\nLine 6';
        wb.omnibox.element.dispatchEvent(new Event('input', { bubbles: true }));
        await rafs(4);
        const s1 = wb.dispatcher.dispatch('swarm.message.send', { body: 'Line 1\\nLine 2\\nLine 3\\nLine 4\\nLine 5\\nLine 6' });
        const afterDispatchDist = snap('chat', cf).dist;
        wb.omnibox.element.value = '';
        await rafs(2);
        phase = 'chat-send-2';
        const s2 = wb.dispatcher.dispatch('swarm.message.send', { body: 'Quick compact follow-up that wraps when status shows' });
        await Promise.all([s1, s2]);
        setDelay(0);
        await rafs(3);
        const lastChatId = cf.items[cf.items.length - 1].message.id;

        phase = 'chat-act-stream-tall';
        await setAgent({ active_turn: true, active_phase: 'thinking', active_thread: lastChatId, active_node: lastChatId, active_turn_started_ms: Date.now() });
        await rafs(2);
        const stTs = Date.now() + 10;
        await commit([{ PutNode: { id: 'ag-c1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Starting reply…', streaming: true, created_at: stTs, channel: 'main' } } }]);
        await rafs(2);
        await commit([{ PutNode: { id: 'ag-c1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: tallMd, streaming: false, created_at: stTs, channel: 'main' } } }]);
        await rafs(1);
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 20 });
        await rafs(3);

        // Compact row thread reply (adds inline reply-summary bar) + activity teardown.
        phase = 'chat-compact-reply';
        await commit([{ PutNode: { id: 'u-c3', tags: ['message', 'channel:main'], body: { author: 'human:alice', body: 'First', created_at: Date.now() + 30, channel: 'main' } } }]);
        await commit([{ PutNode: { id: 'u-c4', tags: ['message', 'channel:main'], body: { author: 'human:alice', body: 'Second compact message getting a reply', created_at: Date.now() + 40, channel: 'main' } } }]);
        await rafs(2);
        await setAgent({ active_turn: true, active_phase: 'working', active_thread: 'u-c4', active_node: 'u-c4', active_turn_started_ms: Date.now() });
        await rafs(2);
        await commit([
          { PutNode: { id: 'r-c4', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Reply on compact', created_at: Date.now() + 50, channel: 'main', thread_id: 'u-c4' } } },
          { PutEdge: { src: 'r-c4', kind: 'replies_to', dst: 'node:u-c4' } },
        ]);
        await rafs(1);
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 60 });
        await rafs(3);
        const chatEnd = snap('chat', cf);

        // 2. Open thread msg-40 (side-by-side with Chat on desktop).
        phase = 'thread-open';
        wb.openThread('msg-40', { focusOmnibox: false });
        for (let i = 0; i < 60; i++) {
          const tf0 = document.querySelector('#pane-chat-detail imp-feed');
          if (tf0 && tf0.items.length >= 30 && tf0.scrollerElement?.clientHeight > 0) break;
          await rafs(1);
        }
        await rafs(3);
        const tf = document.querySelector('#pane-chat-detail imp-feed');
        const splitBothVisible = cf.scrollerElement.clientHeight > 0 && tf.scrollerElement.clientHeight > 0;

        // Order A: activity on -> thought -> tool -> expand -> update -> tall reply tick 1 -> turn.done + hide tick 2.
        phase = 'th-order-a';
        await setAgent({ active_turn: true, active_phase: 'looking', active_thread: 'msg-40', active_node: 'rep-30', active_turn_started_ms: Date.now() });
        await rafs(2);
        trace({ seq: 1, step: 1, kind: 'model.thought', text: 'Inspecting layout.\\n\\n' + 'Thought detail. '.repeat(16) });
        await sleep(75); await rafs(2);
        trace({ seq: 2, step: 2, kind: 'tool.call', tool: 'read_file', callId: 'c1' });
        await sleep(75); await rafs(2);
        const actBar = document.querySelector('.swarm-thread-activity');
        let tog = null;
        for (let i = 0; i < 30; i++) {
          tog = actBar?.querySelector('[data-part="activity-toggle"]') ?? null;
          if (actBar && !actBar.hidden && tog && !tog.hidden) break;
          await rafs(1);
        }
        const actOpened = Boolean(actBar && !actBar.hidden && tog && !tog.hidden);
        if (tog && !tog.hidden) tog.click();
        await rafs(2);
        const actExpanded = Boolean(actBar?.dataset.expanded === 'true' && tog?.getAttribute('aria-expanded') === 'true');
        trace({ seq: 3, step: 2, kind: 'model.thought', text: 'Updated thought.\\n\\n' + 'More lines. '.repeat(30) });
        await sleep(75); await rafs(2);
        await commit([
          { PutNode: { id: 'rep-31', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: tallMd, created_at: Date.now() + 100, channel: 'main', thread_id: 'msg-40' } } },
          { PutEdge: { src: 'rep-31', kind: 'replies_to', dst: 'node:msg-40' } },
        ]);
        await rafs(1);
        trace({ seq: 4, step: 2, kind: 'turn.done', status: 'completed' });
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 110 });
        await rafs(3);

        // Order B (reverse): activity on -> hide tick 1 -> short & tall reply tick 2.
        phase = 'th-order-b';
        await setAgent({ active_turn: true, active_phase: 'thinking', active_thread: 'msg-40', active_node: 'rep-31', active_turn_started_ms: Date.now() });
        await rafs(2);
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 120 });
        await rafs(1);
        await commit([
          { PutNode: { id: 'rep-32', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Short ack.', created_at: Date.now() + 130, channel: 'main', thread_id: 'msg-40' } } },
          { PutEdge: { src: 'rep-32', kind: 'replies_to', dst: 'node:msg-40' } },
          { PutNode: { id: 'rep-33', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: tallMd, created_at: Date.now() + 131, channel: 'main', thread_id: 'msg-40' } } },
          { PutEdge: { src: 'rep-33', kind: 'replies_to', dst: 'node:msg-40' } },
        ]);
        await rafs(3);

        // Desktop split: reply on mounted bottom parent row u-c4 + main-Chat reply while thread stays open.
        let splitBottomMounted = false;
        if (splitBothVisible) {
          phase = 'split-bottom-and-chat';
          splitBottomMounted = Boolean(cf.querySelector('[data-key="u-c4"]'));
          await setAgent({ active_turn: true, active_phase: 'working', active_thread: 'u-c4', active_node: 'u-c4', active_turn_started_ms: Date.now() });
          await rafs(2);
          await commit([
            { PutNode: { id: 'r-c4-2', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Second reply on mounted bottom row', created_at: Date.now() + 135, channel: 'main', thread_id: 'u-c4' } } },
            { PutEdge: { src: 'r-c4-2', kind: 'replies_to', dst: 'node:u-c4' } },
          ]);
          await rafs(1);
          await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 136 });
          await rafs(2);
          await commit([
            { PutNode: { id: 'ag-c2', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Main chat reply while thread is open.\\n\\n- alpha\\n- beta', created_at: Date.now() + 137, channel: 'main' } } },
          ]);
          await rafs(3);
        }

        // S3: post-mount row height growth right before activityBar hides + --imp-reserve-bottom: 96px.
        phase = 'th-s3-reserve96';
        const main = document.querySelector('[data-slot="main"]');
        main.style.setProperty('--imp-reserve-bottom', '96px');
        await rafs(2);
        await setAgent({ active_turn: true, active_phase: 'working', active_thread: 'msg-40', active_node: 'rep-33', active_turn_started_ms: Date.now() });
        await rafs(2);
        const art = tf.querySelector('[data-key="rep-33"] article');
        art.style.paddingBottom = '60px';
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 140 });
        const s3SyncDist = snap('thread', tf).dist;
        await rafs(3);
        art.style.paddingBottom = '';
        main.style.removeProperty('--imp-reserve-bottom');
        await rafs(3);

        // S8: unread divider show/clear while pinned stays at dist <= 1 synchronously.
        phase = 'th-s8-divider';
        allowDiv = true;
        tf.unreadAfterKey = 'rep-32';
        const s8SyncDist = snap('thread', tf).dist;
        await rafs(2);
        tf.unreadAfterKey = null;
        allowDiv = false;
        await rafs(2);

        // Virtual keyboard open -> activity -> reply -> dismiss.
        phase = 'th-kb';
        document.documentElement.style.setProperty('--imp-inset-kb', '260px');
        window.dispatchEvent(new Event('resize'));
        await rafs(3);
        const kbOpen = snap('thread', tf);
        await setAgent({ active_turn: true, active_phase: 'thinking', active_thread: 'msg-40', active_node: 'rep-33', active_turn_started_ms: Date.now() });
        await rafs(2);
        document.documentElement.style.setProperty('--imp-inset-kb', '0px');
        window.dispatchEvent(new Event('resize'));
        await commit([
          { PutNode: { id: 'rep-34', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Reply on KB close.\\n\\n' + 'line\\n'.repeat(12), created_at: Date.now() + 150, channel: 'main', thread_id: 'msg-40' } } },
          { PutEdge: { src: 'rep-34', kind: 'replies_to', dst: 'node:msg-40' } },
        ]);
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 160 });
        // Allow workbench keyboard-close bottombar restore + imp-shell RO->rAF measure()
        // while keeping the pinned-only frame sampler active across the reserve update.
        await new Promise((r) => setTimeout(r, 150));
        await rafs(6);
        const kbClose = snap('thread', tf);
        const threadEnd = snap('thread', tf);

        // Stop pinned-only sampler before intentional scroll-up & scrollToItem checks.
        stop = true;
        mc.port1.close();

        // E4: scrollToItem(last, { align: 'end' }) reaches true bottom including reserve padding.
        tf.scrollToItem(tf.items.length - 1, { align: 'end' });
        await settle();
        const e4s = snap('thread', tf);

        // S4: Intentional scroll-up 100px with omnibox focused -> activityBar + reply must NOT drift or snap!
        tf.jumpToLatest(); await settle();
        wb.omnibox.focus(false); await settle();
        const tsc = tf.scrollerElement;
        tsc.scrollTop = Math.max(0, tsc.scrollHeight - tsc.clientHeight - 100);
        await settle();
        const up0 = tsc.scrollTop;
        await setAgent({ active_turn: true, active_phase: 'thinking', active_thread: 'msg-40', active_node: 'rep-34', active_turn_started_ms: Date.now() });
        await settle();
        const upMid = snap('thread', tf);
        await commit([
          { PutNode: { id: 'rep-35', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Reply while scrolled up', created_at: Date.now() + 170, channel: 'main', thread_id: 'msg-40' } } },
          { PutEdge: { src: 'rep-35', kind: 'replies_to', dst: 'node:msg-40' } },
        ]);
        await setAgent({ active_turn: false, last_turn_done_ms: Date.now() + 180 });
        await settle();
        for (let i = 0; i < 60; i++) {
          const bar = document.querySelector('.swarm-thread-activity');
          if (tf.unreadCount.peek() >= 1 && (!bar || bar.hidden)) break;
          await rafs(1);
        }
        const upEnd = snap('thread', tf);
        tf.querySelector('.imp-feed-jump').click();
        await settle();
        const repin = snap('thread', tf);
        tsc.scrollTop = Math.max(0, tsc.scrollHeight - tsc.clientHeight - 120);
        await settle();
        tsc.scrollTop = tsc.scrollHeight - tsc.clientHeight;
        await settle();
        const manualRepinFp = tf.pinned.peek();

        return {
          bad,
          widgetErrors,
          afterDispatchDist,
          chatEnd,
          threadEnd,
          splitBothVisible,
          splitBottomMounted,
          actOpened,
          actExpanded,
          s3SyncDist,
          s8SyncDist,
          kb: { openDist: kbOpen.dist, openFp: kbOpen.fp, closeDist: kbClose.dist, closeFp: kbClose.fp },
          e4: { dist: e4s.dist, fp: e4s.fp },
          upFocused: {
            driftDuring: Math.abs(upMid.top - up0),
            driftAfter: Math.abs(upEnd.top - up0),
            fpDuring: upMid.fp,
            fpAfter: upEnd.fp,
            u: upEnd.u,
            jump: upEnd.jump,
            thBadge: upEnd.thBadge,
            repinDist: repin.dist,
            repinFp: repin.fp,
            repinJump: repin.jump,
            repinThBadge: repin.thBadge,
            manualRepinFp,
          },
        };
      })()`);

      const ctx = JSON.stringify({ afterDispatchDist: res.afterDispatchDist, chatEnd: res.chatEnd, threadEnd: res.threadEnd, splitBothVisible: res.splitBothVisible, s3SyncDist: res.s3SyncDist, s8SyncDist: res.s8SyncDist, kb: res.kb, e4: res.e4, upFocused: res.upFocused });
      assert.deepEqual(res.widgetErrors, []);
      assert.deepEqual(cdp.errors, []);
      assert.deepEqual(res.bad, [], `${cfg.label}: unexpected flicker/unpin frames: ${JSON.stringify(res.bad.slice(0, 8))} ctx=${ctx}`);
      assert.ok(res.afterDispatchDist <= 1, `${cfg.label}: afterDispatchDist=${res.afterDispatchDist} ctx=${ctx}`);
      assert.ok(res.chatEnd.dist <= 1 && res.chatEnd.fp && res.chatEnd.clearAboveBar, `${cfg.label}: chatEnd=${JSON.stringify(res.chatEnd)}`);
      assert.ok(res.threadEnd.dist <= 1 && res.threadEnd.fp && res.threadEnd.clearAboveBar, `${cfg.label}: threadEnd=${JSON.stringify(res.threadEnd)}`);
      if (!cfg.mobile) {
        assert.equal(res.splitBothVisible, true, 'desktop split must show Chat + Thread together');
        assert.equal(res.splitBottomMounted, true, 'desktop split must exercise mounted bottom parent row u-c4');
      }
      assert.equal(res.actOpened, true, `${cfg.label}: .swarm-thread-activity toggle must open in th-order-a`);
      assert.equal(res.actExpanded, true, `${cfg.label}: .swarm-thread-activity must expand in th-order-a`);
      assert.ok(res.s3SyncDist <= 1, `${cfg.label}: s3SyncDist=${res.s3SyncDist}`);
      assert.ok(res.s8SyncDist <= 1, `${cfg.label}: s8SyncDist=${res.s8SyncDist}`);
      assert.ok(res.kb.openDist <= 1 && res.kb.openFp && res.kb.closeDist <= 1 && res.kb.closeFp, `${cfg.label}: kb=${JSON.stringify(res.kb)}`);
      assert.ok(res.e4.dist <= 1 && res.e4.fp, `${cfg.label}: e4=${JSON.stringify(res.e4)}`);
      assert.ok(res.upFocused.driftDuring <= 1, `${cfg.label}: scroll-up drifted during activityBar: ${res.upFocused.driftDuring}px`);
      assert.ok(res.upFocused.driftAfter <= 1, `${cfg.label}: scroll-up drifted after reply: ${res.upFocused.driftAfter}px`);
      assert.equal(res.upFocused.fpDuring, false, `${cfg.label}: must stay unpinned during activityBar`);
      assert.equal(res.upFocused.fpAfter, false, `${cfg.label}: must stay unpinned after reply`);
      assert.equal(res.upFocused.u, 1);
      assert.equal(res.upFocused.jump, true);
      assert.equal(res.upFocused.thBadge, true, `${cfg.label}: .swarm-thread-unread must appear when scrolled up`);
      assert.ok(res.upFocused.repinDist <= 1 && res.upFocused.repinFp && !res.upFocused.repinJump && !res.upFocused.repinThBadge, `${cfg.label}: upFocused=${JSON.stringify(res.upFocused)}`);
      assert.equal(res.upFocused.manualRepinFp, true);
    });
  }

  it('survives shrink-clamp-grow (T1/T2/S2/sg2/row), short hasMore shrink (T13), 1-unread thread open (E1), and real wheel/keyboard/touch scroll-up', async () => {
    await boot(1440, 900, false, 1, '?dir=ltr&motion=full');
    const r = await cdp.ev<Record<string, { dist: number; fp: boolean; sp?: boolean; u?: number; lo?: number }>>(`(async () => {
      const { wb, baseTransport, pageAc } = window.__t447;
      const raf = () => new Promise((res) => requestAnimationFrame(res));
      const settle = async () => { for (let i = 0; i < 4; i++) await raf(); await new Promise((res) => setTimeout(res, 15)); };
      await settle();
      const cf = document.querySelector('#pane-chat imp-feed');
      const sc = cf.scrollerElement;
      const main = document.querySelector('[data-slot="main"]');
      const shell = cf.closest('imp-shell');
      const snap = (f) => ({ dist: +(f.scrollerElement.scrollHeight - f.scrollerElement.clientHeight - f.scrollerElement.scrollTop).toFixed(1), fp: f.pinned.peek(), sp: f.scrollerElement.atBottom.peek(), u: f.unreadCount.peek() });
      let op = 0;
      const commit = (ops) => baseTransport.commit({ storeId: 'default', clientOpId: 'rg-' + (++op), preconditions: [], ops }, pageAc.signal);

      // T1: log shrink (140 -> 60) -> post-RO -> grow (60 -> 100) before next-frame scroll.
      main.style.setProperty('--imp-reserve-bottom', '140px');
      cf.jumpToLatest(); await settle();
      await new Promise((resolve) => requestAnimationFrame(() => {
        main.style.setProperty('--imp-reserve-bottom', '60px');
        const mc = new MessageChannel();
        mc.port1.onmessage = () => { main.style.setProperty('--imp-reserve-bottom', '100px'); mc.port1.close(); resolve(); };
        mc.port2.postMessage(0);
      }));
      await settle();
      const t1 = snap(cf);

      // T2: imp-safe-rect-change shrink (140 -> 60) -> row grow 50px before next-frame scroll.
      main.style.setProperty('--imp-reserve-bottom', '140px');
      cf.jumpToLatest(); await settle();
      const art = cf.querySelector('[data-key="msg-40"] article');
      await new Promise((resolve) => requestAnimationFrame(() => {
        main.style.setProperty('--imp-reserve-bottom', '60px');
        shell.dispatchEvent(new CustomEvent('imp-safe-rect-change', { bubbles: true }));
        const mc = new MessageChannel();
        mc.port1.onmessage = () => { art.style.paddingBottom = '50px'; mc.port1.close(); resolve(); };
        mc.port2.postMessage(0);
      }));
      await settle();
      const t2 = snap(cf);
      art.style.paddingBottom = '';

      // S2: same-tick shrink-clamp-grow (140 -> 40 -> 96) + reply in same macrotask.
      main.style.setProperty('--imp-reserve-bottom', '140px');
      cf.jumpToLatest(); await settle();
      main.style.setProperty('--imp-reserve-bottom', '40px');
      void sc.scrollHeight;
      main.style.setProperty('--imp-reserve-bottom', '96px');
      await commit([{ PutNode: { id: 's2-m', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Reply S2', created_at: Date.now() + 1, channel: 'main' } } }]);
      await settle();
      const s2 = snap(cf);

      // sg2: same-tick shrink-clamp-grow back to exact same reserve (140 -> 40 -> 140).
      main.style.setProperty('--imp-reserve-bottom', '140px');
      cf.jumpToLatest(); await settle();
      main.style.setProperty('--imp-reserve-bottom', '40px');
      void sc.scrollHeight;
      main.style.setProperty('--imp-reserve-bottom', '140px');
      void sc.scrollHeight;
      await settle();
      const sg2 = snap(cf);

      // row: same-tick row shrink-clamp-grow back to exact same height (80 -> 0 -> 80).
      const art2 = cf.querySelector('[data-key="s2-m"] article');
      art2.style.paddingBottom = '80px';
      cf.jumpToLatest(); await settle();
      art2.style.paddingBottom = '0px';
      void sc.scrollHeight;
      art2.style.paddingBottom = '80px';
      void sc.scrollHeight;
      await settle();
      const row = snap(cf);
      art2.style.paddingBottom = '';
      main.style.removeProperty('--imp-reserve-bottom');

      // T13: short feed with hasMore=true and --imp-reserve-bottom shrink.
      const box = document.createElement('div');
      box.style.cssText = 'position:fixed;inset-inline-start:0;inset-block-start:0;inline-size:360px;block-size:400px;display:flex;flex-direction:column;--imp-reserve-bottom:100px;';
      const sf = document.createElement('imp-feed');
      sf.style.flex = '1'; sf.pin = 'bottom'; sf.hasMore = true;
      let lo = 0;
      sf.onLoadOlder = async () => { lo++; await new Promise((res) => setTimeout(res, 80)); };
      sf.items = Array.from({ length: 6 }, (_, i) => ({ id: 'y' + i, author: 'a', body: 'Short item ' + i }));
      box.appendChild(sf); document.body.appendChild(box);
      await settle();
      box.style.setProperty('--imp-reserve-bottom', '20px');
      await raf(); await raf();
      sf.items = [...sf.items, { id: 'y6', author: 'b', body: 'Tall reply\\n\\n' + 'line\\n'.repeat(20) }];
      await new Promise((res) => setTimeout(res, 110));
      await settle();
      const t13 = { ...snap(sf), lo };
      box.remove();

      // E1: fresh open of thread msg-40 with 1 short unread reply + active turn, then follow-up reply.
      await commit([
        { PutNode: { id: 'rep-31', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'On it — checking now!', created_at: Date.now() + 10, channel: 'main', thread_id: 'msg-40' } } },
        { PutEdge: { src: 'rep-31', kind: 'replies_to', dst: 'node:msg-40' } },
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now(), active_turn: true, active_phase: 'working', active_thread: 'msg-40', active_node: 'rep-30', active_turn_started_ms: Date.now() } } } },
      ]);
      await settle();
      wb.openThread('msg-40', { focusOmnibox: false });
      for (let i = 0; i < 60; i++) {
        const tf0 = document.querySelector('#pane-chat-detail imp-feed');
        if (tf0 && tf0.items.length >= 31 && tf0.scrollerElement?.clientHeight > 0) break;
        await raf();
      }
      await settle();
      const tf = document.querySelector('#pane-chat-detail imp-feed');
      const e1Open = snap(tf);
      await commit([
        { PutNode: { id: 'rep-32', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Done!\\n\\n- one\\n- two\\n- three', created_at: Date.now() + 20, channel: 'main', thread_id: 'msg-40' } } },
        { PutEdge: { src: 'rep-32', kind: 'replies_to', dst: 'node:msg-40' } },
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now(), active_turn: false, last_turn_done_ms: Date.now() + 20 } } } },
      ]);
      await settle();
      const e1Reply = snap(tf);

      return { t1, t2, s2, sg2, row, t13, e1Open, e1Reply };
    })()`);

    for (const k of ['t1', 't2', 's2', 'sg2', 'row', 't13', 'e1Open', 'e1Reply'] as const) {
      assert.ok(r[k]!.dist <= 1 && r[k]!.fp && r[k]!.sp && r[k]!.u === 0, `${k} failed: ${JSON.stringify(r[k])}`);
    }
    assert.equal(r['t13']!.lo, 0, 'T13 must not fire spurious loadOlder');

    // Real wheel scroll-up + keyboard PageUp on main Chat stay unpinned and anchored across agent reply.
    const box = await cdp.ev<{ x: number; y: number }>(`(() => {
      const f = document.querySelector('#pane-chat imp-feed');
      f.jumpToLatest();
      const r = f.scrollerElement.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: box.x, y: box.y, deltaX: 0, deltaY: -320 });
    await new Promise((res) => setTimeout(res, 250));
    const wheel = await cdp.ev<{ fp: boolean; drift: number; u: number }>(`(async () => {
      const { baseTransport, pageAc } = window.__t447;
      const f = document.querySelector('#pane-chat imp-feed');
      const before = f.scrollerElement.scrollTop;
      await baseTransport.commit({ storeId: 'default', clientOpId: 'wh-r', preconditions: [], ops: [
        { PutNode: { id: 'wh-m', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Reply after wheel up', created_at: Date.now() + 30, channel: 'main' } } },
      ] }, pageAc.signal);
      for (let i = 0; i < 4; i++) await new Promise((res) => requestAnimationFrame(res));
      return { fp: f.pinned.peek(), drift: Math.abs(f.scrollerElement.scrollTop - before), u: f.unreadCount.peek() };
    })()`);
    assert.equal(wheel.fp, false, 'wheel scroll-up must unpin');
    assert.ok(wheel.drift <= 1, `wheel scroll-up drifted ${wheel.drift}px`);
    assert.equal(wheel.u, 1);

    await cdp.ev(`(() => {
      const f = document.querySelector('#pane-chat imp-feed');
      f.jumpToLatest();
      f.scrollerElement.tabIndex = -1;
      f.scrollerElement.focus({ preventScroll: true });
    })()`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'PageUp', code: 'PageUp', windowsVirtualKeyCode: 33 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'PageUp', code: 'PageUp', windowsVirtualKeyCode: 33 });
    await new Promise((res) => setTimeout(res, 250));
    const pgUp = await cdp.ev<{ fp: boolean; dist: number }>(`(() => {
      const f = document.querySelector('#pane-chat imp-feed'), s = f.scrollerElement;
      return { fp: f.pinned.peek(), dist: s.scrollHeight - s.clientHeight - s.scrollTop };
    })()`);
    assert.equal(pgUp.fp, false, 'PageUp must unpin');
    assert.ok(pgUp.dist > 100, `PageUp dist=${pgUp.dist}`);

    // Real mobile touch drag scroll-up stays unpinned.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await cdp.ev(`(async () => {
      window.__t447.wb.closeThread();
      for (let i = 0; i < 4; i++) await new Promise((res) => requestAnimationFrame(res));
      document.querySelector('#pane-chat imp-feed').jumpToLatest();
      for (let i = 0; i < 3; i++) await new Promise((res) => requestAnimationFrame(res));
    })()`);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 220, y: 260 }] });
    for (const y of [310, 380, 460, 520]) {
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 220, y }] });
      await new Promise((res) => setTimeout(res, 16));
    }
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await new Promise((res) => setTimeout(res, 200));
    const touch = await cdp.ev<{ fp: boolean; dist: number }>(`(() => {
      const f = document.querySelector('#pane-chat imp-feed'), s = f.scrollerElement;
      return { fp: f.pinned.peek(), dist: s.scrollHeight - s.clientHeight - s.scrollTop };
    })()`);
    assert.equal(touch.fp, false, 'touch drag scroll-up must unpin');
    assert.ok(touch.dist > 50, `touch drag dist=${touch.dist}`);
  });

  it('live=true optimistic send stays rendered across HTTP ack before SSE echo and batches edge-only replies (G1)', async () => {
    await boot(1440, 900, false, 1, '?live=1', 0);
    const g = await cdp.ev<{
      nOpt: number;
      nAck: number;
      nSse: number;
      distSse: number;
      fpSse: boolean;
      edgeCounts: number[];
    }>(`(async () => {
      const { wb, setHold, flushSse, emitDelta } = window.__t447;
      const rafs = async (n = 4) => { for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r)); };
      await rafs(4);
      const cf = document.querySelector('#pane-chat imp-feed');
      const now = Date.now() - 60_000;
      emitDelta({
        kind: 'delta', storeId: 'default', txSeq: 10, lastSeq: 10,
        ops: Array.from({ length: 30 }, (_, i) => ({
          kind: 'put_node',
          node: { id: 'lm-' + i, version: 1, updated_at: now + i * 1000, owner: i % 2 ? 'agent:lead' : 'human:alice', deleted: false, tags: ['message', 'channel:main'], body: { body: 'Live #' + i + ' ' + 'word '.repeat(14), created_at: now + i * 1000, channel: 'main' } },
        })),
      });
      await rafs(4);
      setHold(true);
      const p = wb.dispatcher.dispatch('swarm.message.send', { body: 'Live optimistic message\\n\\nLine 2' });
      const nOpt = cf.items.length;
      await p;
      await rafs(3);
      const nAck = cf.items.length;
      setHold(false);
      flushSse();
      await rafs(3);
      const nSse = cf.items.length;
      const sc = cf.scrollerElement;
      const edgeCounts = [];
      const desc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(cf), 'items');
      Object.defineProperty(cf, 'items', { configurable: true, get() { return desc.get.call(this); }, set(v) { edgeCounts.push(v.length); desc.set.call(this, v); } });
      emitDelta({
        kind: 'delta', storeId: 'default', txSeq: 20, lastSeq: 20,
        ops: [
          { kind: 'put_node', node: { id: 'lr-1', version: 1, updated_at: Date.now() + 50, owner: 'agent:lead', deleted: false, tags: ['message', 'channel:main'], body: { body: 'Edge-only reply', created_at: Date.now() + 50, channel: 'main' } } },
          { kind: 'put_edge', edge: { src: 'lr-1', kind: 'replies_to', dst: 'node:lm-29' } },
        ],
      });
      await rafs(2);
      delete cf.items;
      return { nOpt, nAck, nSse, distSse: sc.scrollHeight - sc.clientHeight - sc.scrollTop, fpSse: cf.pinned.peek(), edgeCounts };
    })()`);
    assert.equal(g.nOpt, 31);
    assert.equal(g.nAck, 31, 'message must not vanish between HTTP ack and SSE echo');
    assert.equal(g.nSse, 31);
    assert.ok(g.distSse <= 1 && g.fpSse);
    assert.ok(g.edgeCounts.every((c) => c === 31), `edge-only reply flashed root count: ${JSON.stringify(g.edgeCounts)}`);
  });

  it('handles slow wheel/touch scroll-up, childList clamp, hasMore loadOlder re-pin, no-op scrollTo, streaming & scrollbar drag', async () => {
    await boot(1440, 900, false, 1, '?dir=ltr&motion=full');
    const core = await cdp.ev<{
      rest: { before: number; afterTb: number; afterStyle: number };
      childClamp: { dist: number; fp: boolean; sp: boolean; u: number };
      loadOlderPlain: { postRaf: { dist: number; fp: boolean; sp: boolean }; end: { dist: number; fp: boolean; sp: boolean } };
      loadOlderIntent: { postRaf: { dist: number; fp: boolean; sp: boolean }; end: { dist: number; fp: boolean; sp: boolean } };
      noopScrollTo: { intentAfter: boolean; dist: number; fp: boolean; sp: boolean };
      streamUp: { top: number; fp: boolean; u: number };
      omniShReads: number;
      sb: { x: number; yStart: number; yEnd: number; w: number };
      chatBox: { x: number; y: number };
    }>(`(async () => {
      const { hasScrollIntent } = await import('@imp/components/scroll_helpers.js');
      const raf = () => new Promise((r) => requestAnimationFrame(r));
      const settle = async () => { for (let i = 0; i < 4; i++) await raf(); await new Promise((r) => setTimeout(r, 15)); };
      const snap = (f) => {
        const s = f.scrollerElement;
        return { dist: +(s.scrollHeight - s.clientHeight - s.scrollTop).toFixed(1), fp: f.pinned.peek(), sp: s.atBottom.peek(), u: f.unreadCount.peek() };
      };
      await settle();

      const cf = document.querySelector('#pane-chat imp-feed');
      const sc = cf.scrollerElement;
      const main = document.querySelector('[data-slot="main"]');
      const tb = document.querySelector('imp-shell > [data-slot="topbar"]');
      const tbSpan = document.createElement('span');
      tbSpan.style.cssText = 'position:absolute;inline-size:0;block-size:0;overflow:hidden;';
      tb.appendChild(tbSpan);

      // P1-1: resting dist=10px survives topbar edit and row style.opacity toggle.
      cf.jumpToLatest(); await settle();
      sc.scrollTop = sc.scrollHeight - sc.clientHeight - 10;
      await settle();
      const before = +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(1);
      tbSpan.textContent = 'tick-1';
      tb.style.setProperty('--t447-noop', '1');
      await settle();
      const afterTb = +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(1);
      const art0 = cf.querySelector('.imp-feed-item article');
      art0.style.opacity = '0.99';
      await settle();
      const afterStyle = +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(1);
      art0.style.opacity = '';
      tb.style.removeProperty('--t447-noop');
      tbSpan.remove();

      // P1-4: no-op downward scrollTo must not latch intent past INTENT_MS.
      main.style.setProperty('--imp-reserve-bottom', '140px');
      cf.jumpToLatest(); await settle();
      sc.scrollTo({ top: sc.scrollHeight });
      await new Promise((r) => setTimeout(r, 900));
      const intentAfter = hasScrollIntent(sc);
      main.style.setProperty('--imp-reserve-bottom', '40px');
      void sc.scrollHeight;
      main.style.setProperty('--imp-reserve-bottom', '140px');
      void sc.scrollHeight;
      await settle();
      const afterC = snap(cf);
      main.style.removeProperty('--imp-reserve-bottom');
      cf.jumpToLatest(); await settle();

      // P2-2: contenteditable edits inside bottombar should not force scrollHeight reads on pinned feed.
      const bb = document.querySelector('imp-shell > [data-slot="bottombar"]');
      const ce = document.createElement('div');
      ce.contentEditable = 'true';
      ce.style.cssText = 'position:absolute;inline-size:0;block-size:0;overflow:hidden;';
      const tn = document.createTextNode('a');
      ce.appendChild(tn);
      bb.appendChild(ce);
      await settle();
      const shDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollHeight');
      let omniShReads = 0;
      Object.defineProperty(sc, 'scrollHeight', { configurable: true, get() { omniShReads++; return shDesc.get.call(this); } });
      for (const ch of ['ab', 'abc', 'abcd']) {
        tn.data = ch;
        await Promise.resolve();
        await Promise.resolve();
      }
      ce.textContent = 'abcde';
      await Promise.resolve();
      await Promise.resolve();
      delete sc.scrollHeight;
      ce.remove();

      // Standalone fixture host for P1-2, P1-3, P2-1, and classic scrollbar drag.
      const mkBox = (n, hasMore = false) => {
        const box = document.createElement('div');
        box.style.cssText = 'position:fixed;inset-inline-start:0;inset-block-start:0;inline-size:360px;block-size:400px;display:flex;flex-direction:column;z-index:9999;';
        const f = document.createElement('imp-feed');
        f.style.flex = '1'; f.pin = 'bottom';
        if (hasMore) f.hasMore = true;
        f.renderItem = (it) => {
          const a = document.createElement('article');
          const b = document.createElement('div');
          b.style.blockSize = '60px'; b.textContent = it.id;
          a.appendChild(b);
          return a;
        };
        const items = Array.from({ length: n }, (_, i) => ({ id: 'c' + i }));
        f.items = items;
        box.appendChild(f);
        document.body.appendChild(box);
        return { box, f, items };
      };

      // P1-2: same-tick childList shrink-reflow-grow + feed.items append.
      const c2 = mkBox(20);
      await settle();
      const art = c2.f.querySelector('[data-key="c19"] article');
      const pill1 = document.createElement('div'); pill1.style.blockSize = '40px';
      const pill2 = document.createElement('div'); pill2.style.blockSize = '40px';
      art.appendChild(pill1);
      c2.f.jumpToLatest(); await settle();
      pill1.remove();
      void c2.f.scrollerElement.clientHeight;
      art.appendChild(pill2);
      c2.f.items = [...c2.items, { id: 'c20' }];
      await settle();
      const childClamp = snap(c2.f);

      // P2-1: sync scroll-up before streaming=true + items append.
      c2.f.jumpToLatest(); await settle();
      c2.f.scrollerElement.scrollTop = 200;
      c2.f.streaming = true;
      c2.f.items = [...c2.f.items, { id: 'c21' }];
      await settle();
      const streamUp = { top: Math.round(c2.f.scrollerElement.scrollTop), fp: c2.f.pinned.peek(), u: c2.f.unreadCount.peek() };
      c2.box.remove();

      // P1-3: 12-item hasMore=true loadOlder settled after manual scroll back to bottom.
      const runLo = async (withIntent) => {
        const { box, f } = mkBox(12, true);
        let resolveLo = null;
        f.onLoadOlder = () => new Promise((r) => { resolveLo = r; });
        await settle();
        const fs = f.scrollerElement;
        fs.scrollTop = 10;
        for (let i = 0; i < 20 && !resolveLo; i++) await raf();
        fs.scrollTop = fs.scrollHeight - fs.clientHeight;
        await settle();
        if (withIntent) fs.dispatchEvent(new WheelEvent('wheel', { deltaY: -1, bubbles: true }));
        let pSnap = null;
        await new Promise((done) => requestAnimationFrame(() => {
          resolveLo();
          const mc = new MessageChannel();
          mc.port1.onmessage = () => { mc.port1.close(); pSnap = snap(f); done(); };
          mc.port2.postMessage(0);
        }));
        await settle();
        const eSnap = snap(f);
        box.remove();
        return { postRaf: pSnap, end: eSnap };
      };
      const loadOlderPlain = await runLo(false);
      const loadOlderIntent = await runLo(true);

      // Leave a 24-item feed mounted for classic scrollbar drag.
      const sbf = mkBox(24);
      sbf.f.scrollerElement.style.scrollbarWidth = 'auto';
      await settle();
      window.__t447Sb = sbf;
      const sbs = sbf.f.scrollerElement;
      const sbr = sbs.getBoundingClientRect();
      const sbw = sbs.offsetWidth - sbs.clientWidth;
      const cr = sc.getBoundingClientRect();
      return {
        rest: { before, afterTb, afterStyle },
        childClamp,
        loadOlderPlain,
        loadOlderIntent,
        noopScrollTo: { intentAfter, dist: afterC.dist, fp: afterC.fp, sp: afterC.sp },
        streamUp,
        omniShReads,
        sb: { x: Math.round(sbr.right - sbw / 2), yStart: Math.round(sbr.bottom - 36), yEnd: Math.round(sbr.top + 36), w: sbw },
        chatBox: { x: Math.round(cr.left + cr.width / 2), y: Math.round(cr.top + cr.height / 2) },
      };
    })()`);

    // Classic scrollbar drag (then clean up fixture before wheel/touch tests).
    assert.ok(core.sb.w > 4, `expected classic scrollbar width > 4, got ${core.sb.w}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', button: 'left', buttons: 1, clickCount: 1, x: core.sb.x, y: core.sb.yStart });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', button: 'left', buttons: 1, x: core.sb.x, y: core.sb.yEnd });
    await new Promise((r) => setTimeout(r, 80));
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', button: 'left', buttons: 0, clickCount: 1, x: core.sb.x, y: core.sb.yEnd });
    const sbDrag = await cdp.ev<{ fp: boolean; dist: number }>(`(async () => {
      for (let i = 0; i < 4; i++) await new Promise((r) => requestAnimationFrame(r));
      const { box, f } = window.__t447Sb;
      const s = f.scrollerElement;
      const out = { fp: f.pinned.peek(), dist: +(s.scrollHeight - s.clientHeight - s.scrollTop).toFixed(1) };
      box.remove();
      delete window.__t447Sb;
      return out;
    })()`);

    const startNoise = (mode: 'topbar' | 'style') => cdp.ev(`(async () => {
      const f = document.querySelector('#pane-chat imp-feed');
      f.jumpToLatest();
      for (let i = 0; i < 3; i++) await new Promise((r) => requestAnimationFrame(r));
      const tb = document.querySelector('imp-shell > [data-slot="topbar"]');
      const sp = document.createElement('span');
      sp.style.cssText = 'position:absolute;inline-size:0;block-size:0;overflow:hidden;';
      tb.appendChild(sp);
      const art = f.querySelector('.imp-feed-item article');
      let stop = false, n = 0;
      const tick = () => {
        if (stop) return;
        n++;
        if ('${mode}' === 'topbar') { sp.textContent = String(n); tb.style.setProperty('--t447-n', String(n)); }
        else art.style.opacity = n % 2 ? '0.99' : '1';
        requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
      window.__t447StopNoise = () => { stop = true; sp.remove(); tb.style.removeProperty('--t447-n'); art.style.opacity = ''; };
    })()`);
    const stopNoise = () => cdp.ev<{ fp: boolean; dist: number }>(`(async () => {
      for (let i = 0; i < 3; i++) await new Promise((r) => requestAnimationFrame(r));
      window.__t447StopNoise();
      delete window.__t447StopNoise;
      const f = document.querySelector('#pane-chat imp-feed'), s = f.scrollerElement;
      return { fp: f.pinned.peek(), dist: +(s.scrollHeight - s.clientHeight - s.scrollTop).toFixed(1) };
    })()`);

    // P1-1: incremental 6x -12px wheel during per-rAF topbar & row style mutations.
    const slowWheel: Record<string, { fp: boolean; dist: number }> = {};
    for (const mode of ['topbar', 'style'] as const) {
      await startNoise(mode);
      for (let i = 0; i < 6; i++) {
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: core.chatBox.x, y: core.chatBox.y, deltaX: 0, deltaY: -12 });
        await new Promise((r) => setTimeout(r, 32));
      }
      await new Promise((r) => setTimeout(r, 150));
      slowWheel[mode] = await stopNoise();
    }

    // P1-1: incremental 10x 12px touchMove during per-rAF topbar & row style mutations.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    const slowTouch: Record<string, { fp: boolean; dist: number }> = {};
    for (const mode of ['topbar', 'style'] as const) {
      await startNoise(mode);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 220, y: 260 }] });
      for (let i = 1; i <= 10; i++) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 220, y: 260 + i * 12 }] });
        await new Promise((r) => setTimeout(r, 32));
      }
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 150));
      slowTouch[mode] = await stopNoise();
    }

    const diag = JSON.stringify({ core, sbDrag, slowWheel, slowTouch });
    assert.ok(Math.abs(core.rest.afterTb - core.rest.before) <= 1 && Math.abs(core.rest.afterStyle - core.rest.before) <= 1, `P1-1 rest: ${diag}`);
    for (const mode of ['topbar', 'style'] as const) {
      assert.ok(!slowWheel[mode]!.fp && slowWheel[mode]!.dist > 24, `P1-1 slowWheel[${mode}]: ${diag}`);
      assert.ok(!slowTouch[mode]!.fp && slowTouch[mode]!.dist > 24, `P1-1 slowTouch[${mode}]: ${diag}`);
    }
    assert.ok(core.childClamp.dist <= 1 && core.childClamp.fp && core.childClamp.sp && core.childClamp.u === 0, `P1-2 childClamp: ${diag}`);
    for (const [k, v] of [['plain', core.loadOlderPlain], ['intent', core.loadOlderIntent]] as const) {
      assert.ok(v.postRaf.dist <= 1 && v.postRaf.fp && v.postRaf.sp, `P1-3 loadOlder ${k} postRaf: ${diag}`);
      assert.ok(v.end.dist <= 1 && v.end.fp && v.end.sp, `P1-3 loadOlder ${k} end: ${diag}`);
    }
    assert.ok(!core.noopScrollTo.intentAfter && core.noopScrollTo.dist <= 1 && core.noopScrollTo.fp && core.noopScrollTo.sp, `P1-4 noopScrollTo: ${diag}`);
    assert.ok(core.streamUp.top === 200 && !core.streamUp.fp && core.streamUp.u === 1, `P2-1 streamUp: ${diag}`);
    assert.equal(core.omniShReads, 0, `P2-2 omniShReads: ${diag}`);
    assert.ok(!sbDrag.fp && sbDrag.dist > 100, `scrollbar drag: ${diag}`);
  });

  // task-487: Frame-sampled touch pull-down regression across 375x812, 443x862, and 1440x900
  // covering Chat and Thread: tap near bottom / above omnibox, slow & fast pull-down across
  // 0..24..120px with (a) concurrent DOM mutations/SSE/activity/read-marker/reserve updates,
  // (b) unmeasured variable-height tall/short upper rows entering the virtual window, and
  // (c) focused/unfocused omnibox keyboard transition, asserting 0 backward snap frames,
  // clean unpin, and intact bottom re-pin when scrolling back down.
  for (const vp of [
    { label: '375x812 mobile', w: 375, h: 812, mobile: true, qs: '?dir=ltr&motion=full&ios=1' },
    { label: '443x862 mobile', w: 443, h: 862, mobile: true, qs: '?dir=ltr&motion=full' },
    { label: '1440x900 desktop', w: 1440, h: 900, mobile: false, qs: '?dir=ltr&motion=full' },
  ] as const) {
    it(`task-487: monotonic pull-down from bottom with concurrent mutations, variable upper rows & KB transition (${vp.label})`, async () => {
      await boot(vp.w, vp.h, vp.mobile, 2, vp.qs);
      // Enable touch emulation even on 1440x900 so touch pull-down & wheel paths both run cleanly.
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });

      const runSurface = async (surface: 'chat' | 'thread'): Promise<void> => {
        const feedSel = surface === 'chat' ? '#pane-chat imp-feed' : '#pane-chat-detail imp-feed';

        // Seed variable-height tall/short older messages so pulling down crosses unmeasured upper rows.
        const geo = await cdp.ev<{
          x: number;
          yRow: number;
          yPad: number;
          top0: number;
          maxTop0: number;
          pinned0: boolean;
        }>(`(async () => {
          const raf = () => new Promise((r) => requestAnimationFrame(r));
          const settle = async () => { for (let i = 0; i < 4; i++) await raf(); await new Promise((r) => setTimeout(r, 20)); };
          const { wb, baseTransport, pageAc } = window.__t447;
          const now = Date.now();
          if ('${surface}' === 'thread') {
            await wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'msg-30' });
            await settle();
          }
          const ops = [];
          for (let i = 1; i <= 18; i++) {
            const tall = i % 2 === 1;
            const id = '${surface}-t487-' + i;
            const body = tall
              ? ('Tall upper row ' + i + '\\n\\n' + Array.from({ length: 7 }, (_, j) => '- Line ' + j + ' with variable markdown height and \`code_' + i + '_' + j + '\`.').join('\\n'))
              : ('Short ' + i);
            ops.push({
              PutNode: {
                id,
                tags: ['message', 'channel:main'],
                body: {
                  author: i % 3 === 0 ? 'agent:lead' : 'human:alice',
                  body,
                  created_at: now - 300_000 + i * 500,
                  channel: 'main',
                  ...('${surface}' === 'thread' ? { thread_id: 'msg-30' } : {}),
                },
              },
            });
            if ('${surface}' === 'thread') {
              ops.push({ PutEdge: { src: id, kind: 'replies_to', dst: 'node:msg-30' } });
            }
          }
          // Add 6 bottom messages so the variable-height rows sit above the initial bottom viewport window.
          for (let i = 1; i <= 6; i++) {
            const id = '${surface}-t487-tail-' + i;
            const body = 'Tail message ' + i + ' near bottom of feed above omnibox.';
            ops.push({
              PutNode: {
                id,
                tags: ['message', 'channel:main'],
                body: {
                  author: 'agent:lead',
                  body,
                  created_at: now - 5_000 + i * 50,
                  channel: 'main',
                  ...('${surface}' === 'thread' ? { thread_id: 'msg-30' } : {}),
                },
              },
            });
            if ('${surface}' === 'thread') {
              ops.push({ PutEdge: { src: id, kind: 'replies_to', dst: 'node:msg-30' } });
            }
          }
          await baseTransport.commit({ storeId: 'default', clientOpId: 't487-seed-${surface}-' + now, preconditions: [], ops }, pageAc.signal);
          await settle();
          const f = document.querySelector('${feedSel}');
          f.jumpToLatest();
          await settle();
          const sc = f.scrollerElement;
          const sr = sc.getBoundingClientRect();
          const bb = document.querySelector('imp-shell > [data-slot="bottombar"]')?.getBoundingClientRect();
          const usableBottom = bb && bb.height > 0 ? Math.min(sr.bottom, bb.top) : sr.bottom;
          const items = Array.from(f.querySelectorAll('.imp-feed-item'));
          const lastItem = items[items.length - 1];
          const lr = lastItem ? lastItem.getBoundingClientRect() : sr;
          const x = Math.round(sr.left + sr.width * 0.5);
          const yRow = Math.round(Math.max(sr.top + 40, Math.min(usableBottom - 18, lr.top + Math.min(lr.height * 0.5, 24))));
          const yPad = Math.round(Math.max(sr.top + 40, Math.min(usableBottom - 6, sr.bottom - 10)));
          return {
            x,
            yRow,
            yPad,
            top0: +(sc.scrollTop).toFixed(2),
            maxTop0: +(sc.scrollHeight - sc.clientHeight).toFixed(2),
            pinned0: f.pinned.peek(),
          };
        })()`);
        assert.equal(geo.pinned0, true, `${vp.label} ${surface}: must start pinned`);
        assert.ok(geo.maxTop0 > 200, `${vp.label} ${surface}: must overflow (maxTop=${geo.maxTop0})`);

        // Helper to start/stop frame-sampled monitor + concurrent mutation storm.
        const startMonitor = (mode: 'storm' | 'varrows' | 'kb') => cdp.ev(`(async () => {
          const raf = () => new Promise((r) => requestAnimationFrame(r));
          const f = document.querySelector('${feedSel}');
          const sc = f.scrollerElement;
          const main = document.querySelector('[data-slot="main"]');
          f.jumpToLatest();
          for (let i = 0; i < 4; i++) await raf();

          const lastEl = () => {
            const rows = f.querySelectorAll('.imp-feed-item');
            return rows[rows.length - 1] ?? null;
          };
          const anchorKey = lastEl()?.dataset.key ?? '';
          const anchorY = () => {
            const el = anchorKey ? f.querySelector('.imp-feed-item[data-key="' + anchorKey + '"]') : null;
            return el ? +(el.getBoundingClientRect().top).toFixed(2) : null;
          };

          const samples = [];
          let stop = false;
          let touchStarted = false;
          let tickN = 0;
          let sseSeq = 0;
          const record = (src) => {
            if (!touchStarted) return;
            samples.push({
              src,
              top: +(sc.scrollTop).toFixed(2),
              sh: sc.scrollHeight,
              ch: sc.clientHeight,
              dist: +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(2),
              pinned: f.pinned.peek(),
              ay: anchorY(),
            });
          };
          const onTouchStart = () => { touchStarted = true; record('touchstart'); };
          const onScroll = () => record('scroll');
          document.addEventListener('touchstart', onTouchStart, { capture: true, passive: true });
          sc.addEventListener('scroll', onScroll, { passive: true });
          const origReserve = main.style.getPropertyValue('--imp-reserve-bottom');
          const injectedPills = [];

          const step = () => {
            if (stop) return;
            if (!touchStarted) { requestAnimationFrame(step); return; }
            tickN++;
            record('raf');
            if ('${mode}' === 'storm' && tickN % 2 === 0) {
              // Concurrent row height growth (reaction/status), reserve-bottom update, activity trace, and SSE append.
              const art = f.querySelector('.imp-feed-item[data-key="' + anchorKey + '"] article');
              if (art && injectedPills.length < 3) {
                const p = document.createElement('div');
                p.style.cssText = 'block-size:12px;';
                p.textContent = 'status-' + tickN;
                art.appendChild(p);
                injectedPills.push(p);
              }
              main.style.setProperty('--imp-reserve-bottom', (72 + (tickN % 3) * 14) + 'px');
              if (tickN === 4 || tickN === 8) {
                sseSeq++;
                const nid = '${surface}-t487-live-' + Date.now() + '-' + sseSeq;
                const t = Date.now() + sseSeq;
                const ops = [{
                  PutNode: {
                    id: nid,
                    tags: ['message', 'channel:main'],
                    body: {
                      author: 'agent:lead',
                      body: 'Concurrent SSE reply ' + sseSeq,
                      created_at: t,
                      channel: 'main',
                      ...('${surface}' === 'thread' ? { thread_id: 'msg-30' } : {}),
                    },
                  },
                }];
                if ('${surface}' === 'thread') ops.push({ PutEdge: { src: nid, kind: 'replies_to', dst: 'node:msg-30' } });
                void window.__t447.baseTransport.commit({ storeId: 'default', clientOpId: 't487-live-' + nid, preconditions: [], ops }, window.__t447.pageAc.signal);
              }
              if ('${surface}' === 'thread' && tickN === 6) {
                document.dispatchEvent(new CustomEvent('imp-trace-progress', { detail: { agentId: 'lead', turn: 91, step: 1, seq: 910, kind: 'model.thought', text: 'Working while user pulls down...', createdAt: Date.now() } }));
              }
            }
            requestAnimationFrame(step);
          };
          requestAnimationFrame(step);
          window.__t487Stop = () => {
            stop = true;
            document.removeEventListener('touchstart', onTouchStart, { capture: true });
            sc.removeEventListener('scroll', onScroll);
            for (const p of injectedPills) p.remove();
            if (origReserve) main.style.setProperty('--imp-reserve-bottom', origReserve);
            else main.style.removeProperty('--imp-reserve-bottom');
            if ('${surface}' === 'thread') {
              document.dispatchEvent(new CustomEvent('imp-trace-progress', { detail: { agentId: 'lead', turn: 91, step: 1, seq: 911, kind: 'turn.done', status: 'ok', createdAt: Date.now() } }));
            }
            return {
              samples,
              finalTop: +(sc.scrollTop).toFixed(2),
              finalDist: +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(2),
              finalPinned: f.pinned.peek(),
              finalScPinned: sc.atBottom.peek(),
            };
          };
        })()`);

        const stopMonitor = () => cdp.ev<{
          samples: Array<{ src: string; top: number; sh: number; ch: number; dist: number; pinned: boolean; ay: number | null }>;
          finalTop: number;
          finalDist: number;
          finalPinned: boolean;
          finalScPinned: boolean;
        }>(`(async () => {
          for (let i = 0; i < 4; i++) await new Promise((r) => requestAnimationFrame(r));
          const res = window.__t487Stop();
          delete window.__t487Stop;
          return res;
        })()`);

        const assertMonotonicPull = (
          res: {
            samples: Array<{ src: string; top: number; sh: number; ch: number; dist: number; pinned: boolean; ay: number | null }>;
            finalTop: number;
            finalDist: number;
            finalPinned: boolean;
          },
          tag: string,
          allowAdj: boolean,
        ): void => {
          let backwardScrollFrames = 0;
          let backwardAnchorFrames = 0;
          let snapToBottomAfterMove = 0;
          let movedUp = false;
          for (let i = 1; i < res.samples.length; i++) {
            const prev = res.samples[i - 1]!;
            const cur = res.samples[i]!;
            if (cur.dist > 3 && cur.top < res.samples[0]!.top - 1) movedUp = true;
            if (movedUp && cur.dist <= 1 && cur.top > prev.top + 1) snapToBottomAfterMove++;
            if (!allowAdj && cur.top > prev.top + 1) backwardScrollFrames++;
            // When pulling down (scrolling up), a visible bottom-anchor row moves DOWN on screen (ay increases).
            // A backward snap-to-bottom jumps ay UP (decreases by > 2px).
            if (prev.ay !== null && cur.ay !== null && cur.ay < prev.ay - 2) backwardAnchorFrames++;
          }
          const diag = JSON.stringify({
            tag,
            backwardScrollFrames,
            backwardAnchorFrames,
            snapToBottomAfterMove,
            finalDist: res.finalDist,
            finalPinned: res.finalPinned,
            sampleCount: res.samples.length,
            head: res.samples.slice(0, 12),
            tail: res.samples.slice(-8),
          });
          assert.equal(snapToBottomAfterMove, 0, `${tag}: snapped back to bottom mid-pull: ${diag}`);
          if (!allowAdj) assert.equal(backwardScrollFrames, 0, `${tag}: scrollTop moved backward during pull-down: ${diag}`);
          assert.equal(backwardAnchorFrames, 0, `${tag}: visible anchor jumped backward (oscillation): ${diag}`);
          assert.equal(res.finalPinned, false, `${tag}: must be unpinned after >24px pull-down: ${diag}`);
          assert.ok(res.finalDist > 40, `${tag}: expected finalDist > 40px, got ${res.finalDist}: ${diag}`);
        };

        // (a) Slow pull-down from bottom padding/row across 0..24..120px with concurrent DOM/SSE/activity/reserve storm.
        await startMonitor('storm');
        const y0a = Math.min(geo.yPad, vp.h - 160);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geo.x, y: y0a }] });
        for (let step = 1; step <= 18; step++) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geo.x, y: y0a + step * 8 }] });
          await new Promise((r) => setTimeout(r, 24));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await new Promise((r) => setTimeout(r, 120));
        const stormRes = await stopMonitor();
        assertMonotonicPull(stormRes, `${vp.label} ${surface} (a) slow pull + concurrent storm`, false);

        // (b) Fast pull-down crossing unmeasured variable-height tall/short upper rows entering virtual window.
        await startMonitor('varrows');
        const y0b = Math.min(geo.yRow, vp.h - 260);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geo.x, y: y0b }] });
        for (let step = 1; step <= 14; step++) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geo.x, y: y0b + step * 18 }] });
          await new Promise((r) => setTimeout(r, 16));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await new Promise((r) => setTimeout(r, 160));
        const varRes = await stopMonitor();
        assertMonotonicPull(varRes, `${vp.label} ${surface} (b) fast pull + variable upper rows`, true);

        // (c) Focused omnibox -> tap near bottom & pull down (triggers attachKeyboardScrollDismiss + KB resize)
        //     without bouncing scrollTop back toward bottom, then scroll back down to bottom to verify re-pin.
        await cdp.ev(`(async () => {
          const raf = () => new Promise((r) => requestAnimationFrame(r));
          const f = document.querySelector('${feedSel}');
          f.jumpToLatest();
          const inp = document.querySelector('imp-omnibox textarea, imp-omnibox input, imp-composer textarea');
          if (inp) inp.focus();
          const shell = document.querySelector('imp-shell');
          if (shell && ${vp.mobile ? 'true' : 'false'}) {
            shell.setAttribute('data-kb-open', '');
            document.documentElement.style.setProperty('--imp-inset-kb', '220px');
          }
          for (let i = 0; i < 4; i++) await raf();
        })()`);
        await startMonitor('kb');
        const y0c = Math.min(geo.yRow, Math.round(vp.h * 0.45));
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geo.x, y: y0c }] });
        for (let step = 1; step <= 14; step++) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geo.x, y: y0c + step * 10 }] });
          if (step === 3 && vp.mobile) {
            await cdp.ev(`(() => {
              const shell = document.querySelector('imp-shell');
              shell?.removeAttribute('data-kb-open');
              document.documentElement.style.removeProperty('--imp-inset-kb');
            })()`);
          }
          await new Promise((r) => setTimeout(r, 20));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await new Promise((r) => setTimeout(r, 120));
        const kbRes = await stopMonitor();
        await cdp.ev(`(() => {
          document.querySelector('imp-shell')?.removeAttribute('data-kb-open');
          document.documentElement.style.removeProperty('--imp-inset-kb');
        })()`);
        assertMonotonicPull(kbRes, `${vp.label} ${surface} (c) focused omnibox KB dismiss pull-down`, true);

        // (d) Scroll back down to bottom via touch swipe-up (pull finger up) -> re-pins cleanly!
        const y0d = Math.min(geo.yRow, vp.h - 140);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geo.x, y: y0d }] });
        for (let step = 1; step <= 16; step++) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geo.x, y: Math.max(40, y0d - step * 24) }] });
          await new Promise((r) => setTimeout(r, 16));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await new Promise((r) => setTimeout(r, 160));
        const repin = await cdp.ev<{ dist: number; fp: boolean; sp: boolean }>(`(async () => {
          for (let i = 0; i < 5; i++) await new Promise((r) => requestAnimationFrame(r));
          const f = document.querySelector('${feedSel}'), s = f.scrollerElement;
          return { dist: +(s.scrollHeight - s.clientHeight - s.scrollTop).toFixed(1), fp: f.pinned.peek(), sp: s.atBottom.peek() };
        })()`);
        assert.ok(repin.dist <= 24 && repin.fp && repin.sp, `${vp.label} ${surface}: scrolling back down must re-pin: ${JSON.stringify(repin)}`);
      };

      await runSurface('chat');
      await runSurface('thread');
    });
  }

  for (const vp of [
    { label: '1440x900 desktop', w: 1440, h: 900, mobile: false, dpr: 1, query: '?dir=ltr&motion=full' },
    { label: '375x812 mobile', w: 375, h: 812, mobile: true, dpr: 3, query: '?dir=ltr&motion=full&ios=1' },
    { label: '443x862 mobile reduced-motion', w: 443, h: 862, mobile: true, dpr: 2.625, query: '?dir=ltr&motion=reduce' },
  ] as const) {
    it(`smooth send scroll settlement across Chat & Thread with zero bounce, zero row-height jump, and clean unpinned/immediate-scroll handling (${vp.label})`, async () => {
      await boot(vp.w, vp.h, vp.mobile, vp.dpr, vp.query);

      type SendTrace = {
        scrollWrites: number;
        jumpCalls: number;
        measureRows: number;
        maxDist: number;
        bounces: number;
        priorBounces: number;
        rowHeights: number[];
        countBefore: number;
        count: number;
        sawPending: boolean;
        settledSent: boolean;
        preOmniH: number;
        syncOmniH: number;
        preRb: string;
        syncRb: string;
        finalRb: string;
        tops: number[];
        priorTops: number[];
      };

      const res = await cdp.ev<{
        chatSingle: SendTrace;
        chatWrapped: SendTrace;
        chatMulti: SendTrace;
        chatFollowUp: SendTrace;
        chatUnpinned: SendTrace & { finalPinned: boolean; divCleared: boolean };
        chatImmediateUp: { snappedBack: boolean; finalDist: number; finalPinned: boolean };
        chatKbSend: (SendTrace & { kbOpenCh: number; kbClosedCh: number }) | null;
        threadSend: SendTrace;
        threadMulti: SendTrace;
        threadUnpinned: SendTrace & { finalPinned: boolean };
      }>(`(async () => {
        const { wb, baseTransport, pageAc, setDelay, setHold, flushSse } = window.__t447;
        const rafs = async (n = 3) => { for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r)); };
        const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
        wb.omnibox.focus(false);
        for (let i = 0; i < 40 && !document.querySelector('imp-omnibox'); i++) await sleep(25);
        await rafs(5); await sleep(40);

        const protoDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
        const protoGet = protoDesc.get, protoSet = protoDesc.set;
        const origGbr = Element.prototype.getBoundingClientRect;
        const shell = document.querySelector('imp-shell');
        const omni = document.querySelector('imp-omnibox') || wb.omnibox.element;

        const countReversals = (vals) => {
          let dir = 0, rev = 0, anchor = vals.length ? vals[0] : 0;
          for (let i = 1; i < vals.length; i++) {
            const d = vals[i] - anchor;
            if (Math.abs(d) <= 0.5) continue;
            const nextDir = d > 0 ? 1 : -1;
            if (dir !== 0 && nextDir !== dir) rev++;
            dir = nextDir;
            anchor = vals[i];
          }
          return rev;
        };

        const instrument = (feed) => {
          const sc = feed.scrollerElement;
          const prevOwn = Object.getOwnPropertyDescriptor(sc, 'scrollTop');
          const baseGet = prevOwn?.get ?? protoGet;
          const baseSet = prevOwn?.set ?? protoSet;
          let scrollWrites = 0, jumpCalls = 0, measureRows = 0, sampling = false;
          Object.defineProperty(sc, 'scrollTop', {
            configurable: true,
            enumerable: prevOwn?.enumerable ?? true,
            get() { return baseGet.call(this); },
            set(v) { scrollWrites++; baseSet.call(this, v); },
          });
          const origJump = feed.jumpToLatest.bind(feed);
          feed.jumpToLatest = function(...a) { jumpCalls++; return origJump(...a); };
          Element.prototype.getBoundingClientRect = function() {
            if (!sampling && this.classList?.contains('imp-feed-item') && feed.contains(this)) measureRows++;
            return origGbr.call(this);
          };
          return {
            reset() { scrollWrites = 0; jumpCalls = 0; measureRows = 0; },
            read() { return { scrollWrites, jumpCalls, measureRows }; },
            withSample(fn) { sampling = true; try { return fn(); } finally { sampling = false; } },
            restore() {
              if (prevOwn) Object.defineProperty(sc, 'scrollTop', prevOwn);
              else delete sc.scrollTop;
              feed.jumpToLatest = origJump;
              Element.prototype.getBoundingClientRect = origGbr;
            },
          };
        };

        const traceSend = async (feed, trigger, afterTrigger) => {
          const sc = feed.scrollerElement;
          const countBefore = feed.items.length;
          const priorRows = feed.querySelectorAll('.imp-feed-item');
          const priorEl = priorRows[priorRows.length - 1] || null;
          const inst = instrument(feed);
          const snap = (tag) => inst.withSample(() => {
            const top = +protoGet.call(sc).toFixed(2);
            const sh = sc.scrollHeight, ch = sc.clientHeight;
            const dist = +Math.max(0, sh - ch - top).toFixed(2);
            const rows = feed.querySelectorAll('.imp-feed-item');
            const last = rows[rows.length - 1];
            const lastH = last ? +origGbr.call(last).height.toFixed(2) : 0;
            const priorTop = priorEl && priorEl.isConnected ? +origGbr.call(priorEl).top.toFixed(2) : null;
            const lastItem = feed.items[feed.items.length - 1];
            const pending = Boolean(
              feed.items.length > countBefore
              && (lastItem?.message?.pending
                || lastItem?.message?.status === 'pending'
                || last?.querySelector('[data-pending], [data-part="pending-badge"]:not([hidden])')),
            );
            const omniH = +origGbr.call(omni).height.toFixed(1);
            const rb = shell ? shell.style.getPropertyValue('--imp-reserve-bottom') : '';
            return { tag, top, sh, ch, dist, lastH, priorTop, pending, omniH, rb };
          });
          const pre = snap('pre');
          const frames = [];
          let stop = false;
          const mc = new MessageChannel();
          mc.port1.onmessage = () => { if (!stop) frames.push(snap('postRaf')); };
          const loop = () => {
            if (stop) return;
            frames.push(snap('raf'));
            mc.port2.postMessage(0);
            requestAnimationFrame(loop);
          };
          inst.reset();
          requestAnimationFrame(loop);
          await trigger();
          const sync0 = snap('sync0');
          frames.push(sync0);
          if (afterTrigger) await afterTrigger();
          await rafs(3);
          await sleep(90);
          await rafs(3);
          flushSse();
          await rafs(4);
          stop = true;
          mc.port1.close();
          mc.port2.close();
          const finalSnap = snap('final');
          frames.push(finalSnap);
          const counts = inst.read();
          inst.restore();
          const all = [pre, ...frames];
          const tops = all.map((f) => f.top);
          const priorTops = all.map((f) => f.priorTop).filter((v) => v !== null);
          const lastItem = feed.items[feed.items.length - 1];
          const settledSent = feed.items.length === countBefore + 1
            && !finalSnap.pending
            && lastItem?.message?.status === 'sent';
          return {
            ...counts,
            maxDist: frames.length ? Math.max(...frames.map((f) => f.dist)) : 0,
            bounces: countReversals(tops),
            priorBounces: countReversals(priorTops),
            rowHeights: [...new Set(frames.map((f) => f.lastH).filter((h) => h > 0))],
            countBefore,
            count: feed.items.length,
            sawPending: frames.some((f) => f.pending),
            settledSent,
            preOmniH: pre.omniH,
            syncOmniH: sync0.omniH,
            preRb: pre.rb,
            syncRb: sync0.rb,
            finalRb: finalSnap.rb,
            tops,
            priorTops,
          };
        };

        const submitUi = async (text) => {
          wb.omnibox.focus(false);
          omni.value = text;
          omni.dispatchEvent(new Event('input', { bubbles: true }));
          await rafs(4);
          return () => {
            const btn = omni.querySelector('[data-part="send"]');
            if (${vp.mobile ? 'true' : 'false'} && btn) btn.click();
            else {
              const inp = omni.querySelector('[data-part="input"], textarea, input') || omni;
              inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            }
          };
        };
        window.__sendHelper = { submitUi, rafs, sleep };

        const cf = document.querySelector('#pane-chat imp-feed');
        setDelay(45);
        setHold(true);

        // EC1a: single-line pinned send through queued -> inflight -> ack -> SSE reconcile.
        const fire1 = await submitUi('First pinned send message');
        const chatSingle = await traceSend(cf, fire1);

        // EC1b: wrapped 2-line send (soft-wrapped without newline) and 5-line multi-line composer-collapse send.
        const fireWrap = await submitUi('It seems that when I send a message, the feed stutters a bit in the scrolling while wrapping onto a second line');
        const chatWrapped = await traceSend(cf, fireWrap);

        const fireMulti = await submitUi('Line 1\\nLine 2\\nLine 3\\nLine 4\\nLine 5');
        const chatMulti = await traceSend(cf, fireMulti);

        // EC1c: back-to-back follow-up send while agent is already active on prior message.
        const prevId = cf.items[cf.items.length - 1].message.id;
        await baseTransport.commit({
          storeId: 'default', clientOpId: 'act-follow-up', preconditions: [],
          ops: [{ PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now(), active_turn: true, active_phase: 'thinking', active_thread: prevId, active_node: prevId, active_turn_started_ms: Date.now() } } } }],
        }, pageAc.signal);
        flushSse();
        await rafs(2);
        const fire2 = await submitUi('Second send while agent active');
        const chatFollowUp = await traceSend(cf, fire2);

        // EC2: send while scrolled up with unread divider active -> single clean jump to bottom.
        cf.unreadAfterKey = cf.items[cf.items.length - 6].key;
        cf.scrollerElement.scrollTop = Math.max(0, protoGet.call(cf.scrollerElement) - 520);
        cf.scrollerElement.dispatchEvent(new Event('scroll'));
        await rafs(3);
        const fire3 = await submitUi('Send from scrolled-up state');
        const chatUnpinnedRaw = await traceSend(cf, fire3);
        const chatUnpinned = {
          ...chatUnpinnedRaw,
          finalPinned: cf.pinned.peek(),
          divCleared: !cf.querySelector('.imp-feed-unread'),
        };

        // EC3a: immediate large upward wheel scroll right after frame-0 send stays unpinned across ack + SSE.
        const fire4 = await submitUi('Send followed by immediate scroll up');
        fire4();
        await rafs(1);
        const sc = cf.scrollerElement;
        const afterSendTop = protoGet.call(sc);
        sc.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true, cancelable: true }));
        protoSet.call(sc, Math.max(0, afterSendTop - 160));
        sc.dispatchEvent(new Event('scroll'));
        let snappedBack = false;
        for (let i = 0; i < 6; i++) {
          await sleep(25);
          if (i === 2) flushSse();
          await rafs(1);
          if (protoGet.call(sc) > afterSendTop - 40) snappedBack = true;
        }
        const chatImmediateUp = {
          snappedBack,
          finalDist: +Math.max(0, sc.scrollHeight - sc.clientHeight - protoGet.call(sc)).toFixed(1),
          finalPinned: cf.pinned.peek(),
        };
        cf.jumpToLatest();
        await rafs(2);

        // EC4: mobile multi-line send with simulated keyboard open -> dismiss (clientHeight change).
        let chatKbSend = null;
        if (${vp.mobile ? 'true' : 'false'} && shell) {
          document.documentElement.style.setProperty('--imp-inset-kb', '220px');
          shell.measure();
          await rafs(3);
          const fireKb = await submitUi('KB line 1\\nKB line 2\\nKB line 3');
          const kbOpenCh = sc.clientHeight;
          const kbRaw = await traceSend(cf, fireKb, async () => {
            document.documentElement.style.removeProperty('--imp-inset-kb');
            shell.measure();
          });
          const kbClosedCh = sc.clientHeight;
          chatKbSend = { ...kbRaw, kbOpenCh, kbClosedCh };
        }

        // Thread EC1 (single + multi-line) & EC2: open thread msg-40, send pinned, then scrolled up.
        setHold(false);
        wb.openThread('msg-40', { focusOmnibox: false });
        for (let i = 0; i < 60; i++) {
          const tf0 = document.querySelector('#pane-chat-detail imp-feed');
          if (tf0 && tf0.items.length >= 30 && tf0.scrollerElement?.clientHeight > 0) break;
          await rafs(1);
        }
        await rafs(3);
        const tf = document.querySelector('#pane-chat-detail imp-feed');
        setHold(true);
        const fireTh1 = await submitUi('Thread pinned reply');
        const threadSend = await traceSend(tf, fireTh1);

        const fireThMulti = await submitUi('Reply 1\\nReply 2\\nReply 3\\nReply 4');
        const threadMulti = await traceSend(tf, fireThMulti);

        tf.scrollerElement.scrollTop = Math.max(0, protoGet.call(tf.scrollerElement) - 480);
        tf.scrollerElement.dispatchEvent(new Event('scroll'));
        await rafs(3);
        const fireTh2 = await submitUi('Thread reply while scrolled up');
        const threadUnpinnedRaw = await traceSend(tf, fireTh2);
        const threadUnpinned = {
          ...threadUnpinnedRaw,
          finalPinned: tf.pinned.peek(),
        };

        // Return to main Chat for real-input EC3 <=24px wheel/touch checks below.
        setHold(false);
        wb.setParams({ thread: null });
        await rafs(4);
        cf.jumpToLatest();
        await rafs(2);
        return { chatSingle, chatWrapped, chatMulti, chatFollowUp, chatUnpinned, chatImmediateUp, chatKbSend, threadSend, threadMulti, threadUnpinned };
      })()`);

      // EC3b: real-input upward scroll inside <= 24px right after frame-0 send (single -12px + 4x -10px on desktop,
      // and small touch pull-down + scrollend on mobile) must not snap back across inflight/ack/SSE/activity updates.
      const prepNearBottomSend = async (text: string, delayMs: number) =>
        cdp.ev<{ x: number; y: number; startTop: number; countBefore: number; countAfter: number }>(`(async () => {
          const { setDelay, setHold } = window.__t447;
          const { submitUi, rafs } = window.__sendHelper;
          const cf = document.querySelector('#pane-chat imp-feed');
          const sc = cf.scrollerElement;
          cf.jumpToLatest();
          await rafs(2);
          setDelay(${delayMs});
          setHold(true);
          const countBefore = cf.items.length;
          const fire = await submitUi(${JSON.stringify(text)});
          fire();
          await rafs(1);
          const r = sc.getBoundingClientRect();
          return {
            x: Math.round(r.left + r.width * 0.5),
            y: Math.round(r.top + r.height * 0.5),
            startTop: sc.scrollTop,
            countBefore,
            countAfter: cf.items.length,
          };
        })()`);

      if (!vp.mobile) {
        // Single -12px real wheel right after send, followed by scrollend + inflight/ack/SSE + same-height activity swap.
        const p1 = await prepNearBottomSend('Near-bottom single wheel send', 200);
        assert.equal(p1.countAfter, p1.countBefore + 1);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: p1.x, y: p1.y, deltaX: 0, deltaY: -12 });
        const ec3Single = await cdp.ev<{ midDist: number; endDist: number; midTop: number; endTop: number; midStatus: string; status: string }>(`(async () => {
          const { baseTransport, pageAc, flushSse } = window.__t447;
          const { rafs, sleep } = window.__sendHelper;
          const cf = document.querySelector('#pane-chat imp-feed');
          const sc = cf.scrollerElement;
          await rafs(2);
          const midTop = sc.scrollTop;
          const midDist = +(sc.scrollHeight - sc.clientHeight - midTop).toFixed(2);
          const midStatus = cf.items[cf.items.length - 1].message.status;
          sc.dispatchEvent(new Event('scrollend'));
          for (let i = 0; i < 20 && cf.items[cf.items.length - 1].message.status !== 'sent'; i++) await sleep(20);
          await rafs(2);
          const lastId = cf.items[cf.items.length - 1].message.id;
          await baseTransport.commit({
            storeId: 'default', clientOpId: 'act-near-bot', preconditions: [],
            ops: [{ PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', heartbeat_ms: Date.now(), active_turn: true, active_phase: 'thinking', active_thread: lastId, active_node: lastId, active_turn_started_ms: Date.now() } } } }],
          }, pageAc.signal);
          flushSse();
          await rafs(4);
          const endTop = sc.scrollTop;
          const endDist = +(sc.scrollHeight - sc.clientHeight - endTop).toFixed(2);
          return { midDist, endDist, midTop, endTop, midStatus, status: cf.items[cf.items.length - 1].message.status };
        })()`);
        assert.ok(ec3Single.midDist >= 10 && ec3Single.midDist <= 24, `${vp.label} expected -12px wheel inside <=24px: ${JSON.stringify(ec3Single)}`);
        assert.notEqual(ec3Single.midStatus, 'sent', `${vp.label} expected wheel settle before ack: ${JSON.stringify(ec3Single)}`);
        assert.equal(ec3Single.status, 'sent');
        assert.ok(Math.abs(ec3Single.endDist - ec3Single.midDist) <= 1, `${vp.label} <=24px wheel snapped back on ack/SSE/activity: ${JSON.stringify(ec3Single)}`);

        // Incremental 4x -10px real wheel (35ms apart, commitDelayMs=45) must not lose a step to snap-back.
        const p2 = await prepNearBottomSend('Near-bottom incremental wheel send', 45);
        assert.equal(p2.countAfter, p2.countBefore + 1);
        for (let i = 0; i < 4; i++) {
          await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: p2.x, y: p2.y, deltaX: 0, deltaY: -10 });
          await new Promise((r) => setTimeout(r, 35));
        }
        const ec3Steps = await cdp.ev<{ endDist: number; pinned: boolean }>(`(async () => {
          const { flushSse, setDelay, setHold } = window.__t447;
          const { rafs, sleep } = window.__sendHelper;
          await sleep(40);
          flushSse();
          await rafs(4);
          setDelay(0);
          setHold(false);
          const cf = document.querySelector('#pane-chat imp-feed');
          const sc = cf.scrollerElement;
          return { endDist: +(sc.scrollHeight - sc.clientHeight - sc.scrollTop).toFixed(2), pinned: cf.pinned.peek() };
        })()`);
        assert.ok(ec3Steps.endDist >= 38, `${vp.label} 4x -10px wheel lost scroll step to snap-back: ${JSON.stringify(ec3Steps)}`);
        assert.equal(ec3Steps.pinned, false, `${vp.label} 4x -10px wheel must unpin: ${JSON.stringify(ec3Steps)}`);
      } else {
        // Mobile: small upward touch scroll settling inside <= 24px (plus scrollend) stays put across ack + SSE.
        const pTouch = await prepNearBottomSend('Near-bottom touch scroll send', 400);
        assert.equal(pTouch.countAfter, pTouch.countBefore + 1);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: pTouch.x, y: pTouch.y }] });
        for (let dy = 8; dy <= 28; dy += 4) {
          await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: pTouch.x, y: pTouch.y + dy }] });
          const d = await cdp.ev<number>(`(() => { const s = document.querySelector('#pane-chat imp-feed').scrollerElement; return s.scrollHeight - s.clientHeight - s.scrollTop; })()`);
          if (d >= 8 && d <= 22) break;
        }
        // Hold briefly before lifting so the gesture settles inside <= 24px without starting an active fling.
        await new Promise((r) => setTimeout(r, 80));
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        const ec3Touch = await cdp.ev<{ midDist: number; endDist: number; midSh: number; endSh: number; midCh: number; endCh: number; midStatus: string; status: string; writes: string[] }>(`(async () => {
          const { flushSse, setDelay, setHold } = window.__t447;
          const { rafs, sleep } = window.__sendHelper;
          const cf = document.querySelector('#pane-chat imp-feed');
          const sc = cf.scrollerElement;
          await rafs(2);
          const writes = [];
          const own = Object.getOwnPropertyDescriptor(sc, 'scrollTop');
          const proto = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
          const g = own?.get ?? proto.get, s = own?.set ?? proto.set;
          Object.defineProperty(sc, 'scrollTop', {
            configurable: true,
            enumerable: own?.enumerable ?? true,
            get() { return g.call(this); },
            set(v) { writes.push(g.call(this) + '->' + v + ' sh=' + sc.scrollHeight + ' ch=' + sc.clientHeight); s.call(this, v); },
          });
          const midSh = sc.scrollHeight, midCh = sc.clientHeight;
          const midDist = +(midSh - midCh - g.call(sc)).toFixed(2);
          const midStatus = cf.items[cf.items.length - 1].message.status;
          sc.dispatchEvent(new Event('scrollend'));
          for (let i = 0; i < 30 && cf.items[cf.items.length - 1].message.status !== 'sent'; i++) await sleep(25);
          await rafs(2);
          flushSse();
          await rafs(4);
          if (own) Object.defineProperty(sc, 'scrollTop', own);
          else delete sc.scrollTop;
          setDelay(0);
          setHold(false);
          const endSh = sc.scrollHeight, endCh = sc.clientHeight;
          return {
            midDist,
            endDist: +(endSh - endCh - sc.scrollTop).toFixed(2),
            midSh, endSh, midCh, endCh, midStatus,
            status: cf.items[cf.items.length - 1].message.status,
            writes,
          };
        })()`);
        assert.ok(ec3Touch.midDist > 1 && ec3Touch.midDist <= 24, `${vp.label} expected touch scroll inside <=24px: ${JSON.stringify(ec3Touch)}`);
        assert.notEqual(ec3Touch.midStatus, 'sent', `${vp.label} expected touch settle before ack: ${JSON.stringify(ec3Touch)}`);
        assert.equal(ec3Touch.status, 'sent');
        assert.ok(ec3Touch.endDist >= ec3Touch.midDist - 1, `${vp.label} <=24px touch scroll snapped back on ack/SSE: ${JSON.stringify(ec3Touch)}`);
        assert.deepEqual(ec3Touch.writes, [], `${vp.label} <=24px touch scroll triggered unexpected scrollTop write: ${JSON.stringify(ec3Touch)}`);
      }

      const assertSmooth = (name: string, t: SendTrace, opts: { maxJumps?: number; checkPending?: boolean } = {}) => {
        const diag = JSON.stringify(t);
        assert.equal(t.count, t.countBefore + 1, `${vp.label} ${name} count did not increment: ${diag}`);
        if (opts.checkPending !== false) {
          assert.equal(t.sawPending, true, `${vp.label} ${name} did not observe frame-0 Pending: ${diag}`);
          assert.equal(t.settledSent, true, `${vp.label} ${name} did not settle to sent: ${diag}`);
        }
        assert.ok(t.maxDist <= 1, `${vp.label} ${name} distBottom > 1px gap: ${diag}`);
        assert.equal(t.bounces, 0, `${vp.label} ${name} scrollTop bounce: ${diag}`);
        assert.equal(t.priorBounces, 0, `${vp.label} ${name} priorRow.top bounce: ${diag}`);
        assert.ok(t.jumpCalls <= (opts.maxJumps ?? 0), `${vp.label} ${name} redundant jumpToLatest: ${diag}`);
        assert.equal(t.rowHeights.length, 1, `${vp.label} ${name} row height shifted across pending->sent: ${diag}`);
      };

      assertSmooth('chatSingle', res.chatSingle);
      assert.ok(res.chatSingle.scrollWrites <= 2, `${vp.label} chatSingle excessive scrollTop writes: ${JSON.stringify(res.chatSingle)}`);
      assert.ok(res.chatSingle.measureRows <= 6, `${vp.label} chatSingle excessive row measurements: ${JSON.stringify(res.chatSingle)}`);

      assertSmooth('chatWrapped', res.chatWrapped);
      assert.ok(res.chatWrapped.preOmniH > res.chatWrapped.syncOmniH, `${vp.label} chatWrapped should soft-wrap and collapse on submit: ${JSON.stringify(res.chatWrapped)}`);
      assert.equal(res.chatWrapped.syncRb, res.chatWrapped.finalRb, `${vp.label} chatWrapped --imp-reserve-bottom lagged submit: ${JSON.stringify(res.chatWrapped)}`);

      assertSmooth('chatMulti', res.chatMulti);
      assert.ok(res.chatMulti.preOmniH > res.chatMulti.syncOmniH + 20, `${vp.label} chatMulti omnibox should collapse on submit: ${JSON.stringify(res.chatMulti)}`);
      assert.equal(res.chatMulti.syncRb, res.chatMulti.finalRb, `${vp.label} chatMulti --imp-reserve-bottom lagged submit: ${JSON.stringify(res.chatMulti)}`);

      assertSmooth('chatFollowUp', res.chatFollowUp);

      assertSmooth('chatUnpinned', res.chatUnpinned);
      assert.equal(res.chatUnpinned.finalPinned, true);
      assert.equal(res.chatUnpinned.divCleared, true);

      assert.equal(res.chatImmediateUp.snappedBack, false, `${vp.label} immediate upward scroll must not snap back: ${JSON.stringify(res.chatImmediateUp)}`);
      assert.equal(res.chatImmediateUp.finalPinned, false);
      assert.ok(res.chatImmediateUp.finalDist > 40);

      if (vp.mobile) {
        assert.ok(res.chatKbSend, `${vp.label} expected chatKbSend trace`);
        assert.equal(res.chatKbSend.count, res.chatKbSend.countBefore + 1);
        assert.equal(res.chatKbSend.sawPending, true);
        assert.equal(res.chatKbSend.settledSent, true);
        assert.ok(res.chatKbSend.kbClosedCh > res.chatKbSend.kbOpenCh + 100, `${vp.label} expected KB dismiss to grow clientHeight: ${JSON.stringify(res.chatKbSend)}`);
        assert.ok(res.chatKbSend.maxDist <= 1, `${vp.label} chatKbSend distBottom > 1px gap: ${JSON.stringify(res.chatKbSend)}`);
        assert.equal(res.chatKbSend.rowHeights.length, 1, `${vp.label} chatKbSend row height shifted: ${JSON.stringify(res.chatKbSend)}`);
      }

      // Thread activity bar mounts on optimistic wake (1 legitimate layout-change flush; 0 redundant flushes).
      assertSmooth('threadSend', res.threadSend, { maxJumps: 1 });
      assert.ok(res.threadSend.measureRows <= 6, `${vp.label} threadSend excessive row measurements: ${JSON.stringify(res.threadSend)}`);

      assertSmooth('threadMulti', res.threadMulti, { maxJumps: 1 });
      assert.ok(res.threadMulti.preOmniH > res.threadMulti.syncOmniH + 20, `${vp.label} threadMulti omnibox should collapse on submit: ${JSON.stringify(res.threadMulti)}`);
      assert.equal(res.threadMulti.syncRb, res.threadMulti.finalRb, `${vp.label} threadMulti --imp-reserve-bottom lagged submit: ${JSON.stringify(res.threadMulti)}`);

      assertSmooth('threadUnpinned', res.threadUnpinned, { maxJumps: 1 });
      assert.equal(res.threadUnpinned.finalPinned, true);
    });
  }
});
