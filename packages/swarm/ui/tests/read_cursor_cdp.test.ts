/**
 * Hermetic headless Chrome CDP regression suite for live-stream read-cursor preservation
 * and caller-scoped `ui_read_markers` hydration via `/api/feed` (task-413).
 *
 * Mounts the real compiled `workbench.shell` (`connectEvents: true, loadPlugins: true`) and
 * `packages/swarm/ui/dist/*` against an isolated `127.0.0.1:0` HTTP + SSE Store server.
 * Fail-closed when `IMP_REQUIRE_CDP=1`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync} from 'node:fs';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(SWARM_UI_DIR, '../../..');
const ASSETS_ROOT = process.env['IMP_UI_ASSETS_ROOT']
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'])
  : REPO_DIR;
const UI_DIR = join(ASSETS_ROOT, 'clients', 'web');
const SWARM_DIST_DIR = join(ASSETS_ROOT, 'packages', 'swarm', 'ui', 'dist');
const WB_UI_DIR = join(ASSETS_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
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

const MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as {
  asset_manifest_hash: string;
  assets: Record<string, {mime: string}>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;
const SWARM_CSS_FILES = readdirSync(SWARM_DIST_DIR).filter((f) => f.endsWith('.css')).sort();
const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

const STORE_ID = 'default';
const SCHEMA_VERSION = 1;
const UI_VERSION = 't413-v1';
const BASE_TS = 1_798_100_000_000;
const CH_KEY = 'widget:swarm.feed:swarm.channel.read';
const TH_KEY = 'widget:swarm.feed:swarm.thread.read';

interface StoreNode {
  id: string;
  tags: string[];
  owner: string;
  body: Record<string, unknown>;
  version: number;
  updated_at: number;
}

interface ReplySum {
  count: number;
  last_reply_at: number;
  last_reply_id: string;
  authors: string[];
  replies: Array<{id: string; seq: number; author: string; mentions?: string[]}>;
}

interface SseConn {
  sid: string;
  res: ServerResponse;
}

function unSql(v: unknown): unknown {
  if (v && typeof v === 'object' && !Array.isArray(v)) {
    const o = v as Record<string, unknown>;
    if ('Text' in o) return o['Text'];
    if ('Int' in o) return o['Int'];
    if ('Real' in o) return o['Real'];
    if ('Bool' in o) return o['Bool'];
    if ('Null' in o) return null;
  }
  return v;
}

function readCookie(req: IncomingMessage, name: string, fb: string): string {
  const m = new RegExp(`(?:^|;\\s*)${name}=([a-z0-9_-]+)`, 'i').exec(req.headers.cookie ?? '');
  return m?.[1] ?? fb;
}

async function readJson(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const ch of req) chunks.push(Buffer.isBuffer(ch) ? ch : Buffer.from(ch));
  const txt = Buffer.concat(chunks).toString('utf8');
  return txt ? (JSON.parse(txt) as Record<string, unknown>) : {};
}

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

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      const rel = key.slice('ui/core/'.length);
      imports[`@imp/core/${rel}`] = `${base}/core/${rel}`;
      imports[`@imp/core/${rel.slice(0, -3)}`] = `${base}/core/${rel}`;
    } else if (key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      imports[`@imp/components/${rel}`] = `${base}/components/${rel}`;
      imports[`@imp/components/${rel.slice(0, -3)}`] = `${base}/components/${rel}`;
    }
  }
  return JSON.stringify({imports}).replace(/</g, '\\u003c');
}

function buildHtml(origin: string, sid: string, user: string, initSearch: string): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  const swCss = SWARM_CSS_FILES
    .map((c) => `  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-user-name" content="${user}" data-source="header">
  <title>task-413 read cursor (${sid})</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${wbCss}
${swCss}
  <style>html, body, #imp-root { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; overflow: hidden; }</style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module">
    import { mountWorkbench, createMemoryUrlDriver } from '@plugin/workbench/index.js';
    const unreadEvents = [];
    document.addEventListener('imp-workbench-view-unread', (ev) => {
      const d = ev.detail;
      if (d && d.view === 'chat') unreadEvents.push({ count: d.count, mentions: d.mentions ?? 0 });
    });
    const wb = mountWorkbench(document.getElementById('imp-root'), {
      connectEvents: true,
      loadPlugins: true,
      uiVersion: '${UI_VERSION}',
      url: createMemoryUrlDriver(${JSON.stringify(initSearch).replace(/</g, '\\u003c')}),
      draftPersistence: { loadSync: () => ({}), save: () => {} },
    });
    window.__t413 = {
      sid: '${sid}',
      user: '${user}',
      wb,
      unreadEvents,
      readState() {
        const st = wb.state;
        return {
          ch: st.local('persisted', '${CH_KEY}', null).peek(),
          th: st.local('persisted', '${TH_KEY}', null).peek(),
          rm: st.local('persisted', 'swarm.read.v1', {}).peek(),
          lastUnread: unreadEvents.length ? unreadEvents[unreadEvents.length - 1] : null,
          unreadCountEvents: unreadEvents.length,
          unreadArticles: document.querySelectorAll('.swarm-feed article[data-has-unread="true"]').length,
          unreadArticleIds: [...document.querySelectorAll('.swarm-feed article[data-has-unread="true"]')].map((e) => e.getAttribute('data-message-id')).sort(),
          unreadThreadIds: [...document.querySelectorAll('.swarm-feed article[data-has-replies="true"][data-has-unread="true"]')].map((e) => e.getAttribute('data-message-id')).sort(),
          unreadMentions: document.querySelectorAll('.swarm-feed article[data-unread-mention="true"]').length,
          unreadAfterKey: document.querySelector('.swarm-feed imp-feed')?.unreadAfterKey ?? null,
          msgIds: [...document.querySelectorAll('.swarm-feed article[data-message-id]')].map((e) => e.getAttribute('data-message-id')),
        };
      },
      async clearPagesOnly() {
        await wb.offlineCache?.clearRemoteCache({ includeBlobs: true, includePinnedPages: true });
      },
    };
  </script>
</body>
</html>`;
}

class Cdp {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, {res: (v: unknown) => void; rej: (e: Error) => void}>();
  readonly errors: string[] = [];
  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {id?: number; method?: string; params?: Record<string, unknown>; result?: unknown; error?: {message?: string}};
      if (m.id === undefined) {
        if (m.method === 'Runtime.exceptionThrown') {
          this.errors.push(`exc: ${JSON.stringify(m.params?.['exceptionDetails']).slice(0, 400)}`);
        } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
          this.errors.push(`console.error: ${JSON.stringify(m.params?.['args']).slice(0, 400)}`);
        }
        return;
      }
      const p = this.pending.get(m.id);
      if (!p) return;
      this.pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
      else p.res(m.result);
    });
  }
  static async connect(url: string): Promise<Cdp> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), {once: true});
      ws.addEventListener('error', () => rej(new Error(`ws error: ${url}`)), {once: true});
    });
    return new Cdp(ws);
  }
  send<T = unknown>(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, {res: res as (v: unknown) => void, rej});
      this.ws.send(JSON.stringify({id, method, params, ...(sessionId ? {sessionId} : {})}));
    });
  }
  close(): void { try { this.ws.close(); } catch { /* ignore */ } }
}

interface ReadSnap {
  ch: {v: number; sid: string; uid?: string; b: number; bf?: boolean; bh?: string[]; t: Record<string, {s: number; f?: boolean; h?: string[]}>; c?: Record<string, {s: number; f?: boolean; h?: string[]}>} | null;
  th: {v: number; sid: string; uid?: string; b: number; bf?: boolean; bh?: string[]; t: Record<string, {s: number; f?: boolean; h?: string[]}>; c?: Record<string, {s: number; f?: boolean; h?: string[]}>} | null;
  rm: Record<string, number>;
  lastUnread: {count: number; mentions: number} | null;
  unreadCountEvents: number;
  unreadArticles: number;
  unreadArticleIds: string[];
  unreadThreadIds: string[];
  unreadMentions: number;
  unreadAfterKey: string | null;
  msgIds: string[];
}

async function waitUntil(fn: () => boolean | Promise<boolean>, label: string, ms = 12_000): Promise<void> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error(`timed out waiting for: ${label}`);
}

describe('task-413: live read-cursor preservation & ui_read_markers hydration (CDP)', {skip: SKIP_CDP, timeout: 90_000}, () => {
  let server: Server | null = null;
  let origin = '';
  let chrome: ChildProcess | null = null;
  let cdp: Cdp | null = null;
  let profileDir = '';

  const nodes = new Map<string, StoreNode>();
  const summaries = new Map<string, ReplySum>();
  const markersByPrincipal = new Map<string, Map<string, number>>();
  const sseConns = new Set<SseConn>();
  const readLog: Array<{sid: string; body: string}> = [];
  const feedLog: Array<{sid: string; channel: string}> = [];
  const markerCommits: Array<{sid: string; principal: string; scopeKey: string; seq: number}> = [];
  const sidStoreUid = new Map<string, string>();
  let feedGate: ((sid: string, channel: string) => Promise<void> | undefined) | null = null;
  let headSeq = 10;
  let headTsOverride: number | null = null;

  const uidFor = (sid: string) => sidStoreUid.get(sid) ?? 'uid-t413-1';
  const resetWorld = () => {
    nodes.clear();
    summaries.clear();
    markersByPrincipal.clear();
    readLog.length = 0;
    feedLog.length = 0;
    markerCommits.length = 0;
    sidStoreUid.clear();
    feedGate = null;
    headSeq = 10;
    headTsOverride = BASE_TS + 5_000;
    const put = (n: StoreNode) => nodes.set(n.id, n);
    put({
      id: 'channel:ops', tags: ['channel', 'user_channel'], owner: 'human:alice', version: 1, updated_at: BASE_TS,
      body: {name: 'ops', source: 'user', description: 'Ops', created_by: 'human:alice'},
    });
    put({
      id: 'channel:empty', tags: ['channel', 'user_channel'], owner: 'human:alice', version: 1, updated_at: BASE_TS,
      body: {name: 'empty', source: 'user', description: 'Empty', created_by: 'human:alice'},
    });
    put({
      id: 'ops-1', tags: ['message', 'channel:ops'], owner: 'agent:lead', version: 1, updated_at: BASE_TS + 1_000,
      body: {author: 'agent:lead', channel: 'ops', text: 'Older ops message', created_at: BASE_TS + 1_000},
    });
    put({
      id: 'm-1', tags: ['message'], owner: 'agent:lead', version: 1, updated_at: BASE_TS + 2_000,
      body: {author: 'agent:lead', text: 'First historical @alice post', created_at: BASE_TS + 2_000},
    });
    put({
      id: 'm-2', tags: ['message'], owner: 'agent:worker', version: 1, updated_at: BASE_TS + 3_000,
      body: {author: 'agent:worker', text: 'Second historical post', created_at: BASE_TS + 3_000},
    });
    summaries.set('m-1', {
      count: 1,
      last_reply_at: BASE_TS + 5_000,
      last_reply_id: 'r-1',
      authors: ['agent:lead'],
      replies: [{id: 'r-1', seq: BASE_TS + 5_000, author: 'agent:lead', mentions: ['alice']}],
    });
  };

  const setMarker = (principal: string, scopeKey: string, seq: number) => {
    let m = markersByPrincipal.get(principal);
    if (!m) { m = new Map(); markersByPrincipal.set(principal, m); }
    m.set(scopeKey, Math.max(m.get(scopeKey) ?? 0, seq));
  };

  const writeSse = (res: ServerResponse, ev: string, data: unknown) => {
    if (!res.writableEnded && !res.destroyed) {
      res.write(`event: ${ev}\ndata: ${JSON.stringify(data)}\n\n`);
    }
  };

  const evalRead = (req: unknown, uid: string): unknown => {
    if (req === 'SyncMeta') {
      return {SyncMeta: {store_uid: uid, schema_version: SCHEMA_VERSION, head_seq: headSeq, events_floor_seq: 0}};
    }
    const o = (req ?? {}) as Record<string, unknown>;
    if ('Snapshot' in o) {
      const reads = ((o['Snapshot'] as {reads?: unknown[]})?.reads ?? []);
      return {Snapshot: {store_uid: uid, schema_version: SCHEMA_VERSION, seq: headSeq, events_floor_seq: 0, results: reads.map((r) => evalRead(r, uid))}};
    }
    if ('Node' in o) return {Node: nodes.get((o['Node'] as {id: string}).id) ?? null};
    if ('Nodes' in o) {
      const q = (o['Nodes'] as {tags?: string[]; any_tags?: string[]; exclude_tags?: string[]; limit?: number}) ?? {};
      const xs = [...nodes.values()].filter((n) => (
        (!q.tags?.length || q.tags.every((t) => n.tags.includes(t)))
        && (!q.any_tags?.length || q.any_tags.some((t) => n.tags.includes(t)))
        && (!q.exclude_tags?.length || q.exclude_tags.every((t) => !n.tags.includes(t)))
      )).sort((a, b) => b.updated_at - a.updated_at || b.id.localeCompare(a.id));
      return {Nodes: xs.slice(0, typeof q.limit === 'number' ? q.limit : 100)};
    }
    if ('Edges' in o) return {Edges: []};
    if ('TableGet' in o) return {TableRow: null};
    if ('TableQuery' in o) return {TableRows: []};
    if ('TagCounts' in o) return {TagCounts: []};
    return {};
  };

  const openPage = async (label: string, width = 1280, height = 800) => {
    const {browserContextId} = await cdp!.send<{browserContextId: string}>('Target.createBrowserContext');
    const {targetId} = await cdp!.send<{targetId: string}>('Target.createTarget', {url: 'about:blank', browserContextId});
    const {sessionId} = await cdp!.send<{sessionId: string}>('Target.attachToTarget', {targetId, flatten: true});
    await cdp!.send('Runtime.enable', {}, sessionId);
    await cdp!.send('Page.enable', {}, sessionId);
    await cdp!.send('Emulation.setDeviceMetricsOverride', {width, height, deviceScaleFactor: 1, mobile: width < 600}, sessionId);
    const ev = async <T = unknown>(expression: string): Promise<T> => {
      const out = await cdp!.send<{result?: {value?: T}; exceptionDetails?: {text?: string; exception?: {description?: string}}}>(
        'Runtime.evaluate', {expression, awaitPromise: true, returnByValue: true}, sessionId,
      );
      if (out.exceptionDetails) {
        throw new Error(`[${label}] ${out.exceptionDetails.exception?.description ?? out.exceptionDetails.text ?? 'eval failed'}`);
      }
      return out.result?.value as T;
    };
    const nav = async (sid: string, user: string, init: string) => {
      await cdp!.send('Page.navigate', {url: `${origin}/?sid=${sid}&user=${user}&init=${encodeURIComponent(init)}`}, sessionId);
      await waitUntil(() => ev<boolean>(`Boolean(window.__t413 && window.__t413.wb)`).catch(() => false), `${label} boot ${init}`);
    };
    const close = async () => {
      await cdp!.send('Target.disposeBrowserContext', {browserContextId}).catch(() => undefined);
    };
    return {ev, nav, close};
  };

  before(async () => {
    assert.ok(CHROME_BIN, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    resetWorld();
    server = createServer(async (req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const sid = readCookie(req, 'imp_sid', 'anon');
      const user = readCookie(req, 'imp_user', 'alice');
      const uid = uidFor(sid);
      const meta = {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': 'no-store',
        'x-imp-store-uid': uid,
        'x-imp-store-schema-version': String(SCHEMA_VERSION),
        'x-imp-store-seq': String(headSeq),
        'x-imp-store-floor-seq': '0',
      };
      if (url.pathname === '/') {
        const pSid = (url.searchParams.get('sid') || 'anon').replace(/[^a-z0-9_-]/gi, '');
        const pUser = (url.searchParams.get('user') || 'alice').replace(/[^a-z0-9_-]/gi, '');
        const init = url.searchParams.get('init') ?? '/?view=chat';
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'set-cookie': [`imp_sid=${pSid}; Path=/; SameSite=Lax`, `imp_user=${pUser}; Path=/; SameSite=Lax`],
          'cache-control': 'no-store',
        });
        res.end(buildHtml(origin, pSid, pUser, init));
        return;
      }
      if (url.pathname === '/api/auth/status') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({auth_required: false, authenticated: true}));
        return;
      }
      if (url.pathname === '/api/auth/logout') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({ok: true}));
        return;
      }
      if (url.pathname === '/api/version') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({ui_version: UI_VERSION, boot_id: 'boot-t413'}));
        return;
      }
      if (url.pathname === '/api/mvp/plugins') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({
          enabled: [{
            name: 'swarm', trust: 'first-party', ring: 'ring1a',
            entryUrl: '/plugin-assets/swarm/index.js',
            styleUrls: SWARM_CSS_FILES.map((c) => `/plugin-assets/swarm/${c}`),
            omnibox: {enabled: false},
            pages: [
              {
                id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle',
                nav: 'primary', navOrder: 20, defaultPriority: 10, mode: 'module',
                layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread',
                detailTitle: 'Thread', detailParam: 'thread', scopeParam: 'channel',
                params: ['channel', 'thread', 'focus', 'q', 'filter'],
                filterParams: ['q', 'filter'], unwindParams: ['thread'],
              },
              {
                id: 'agents', plugin: 'swarm', title: 'Agents', icon: 'cat',
                nav: 'primary', navOrder: 40, defaultPriority: 40, mode: 'module',
                layout: 'split', widget: 'swarm.agents', detailWidget: 'swarm.agent_detail',
                detailTitle: 'Agent', detailParam: 'agent',
                params: ['agent', 'human', 'focus', 'status', 'q'],
              },
            ],
          }],
          disabled: [],
          user_name: user,
          attachmentSources: [],
        }));
        return;
      }
      if (url.pathname === '/api/hello') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({ok: true, ui_version: UI_VERSION, user_name: user}));
        return;
      }
      if (url.pathname === '/api/roles/pools') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({pools: []}));
        return;
      }
      if (url.pathname === '/api/models/catalog') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({models: [], providers: []}));
        return;
      }
      if (url.pathname === '/api/settings') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({sections: [], pending_restart_keys: [], pendingRestartKeys: []}));
        return;
      }
      if (url.pathname === '/api/attachments/sources') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({sources: []}));
        return;
      }
      if (url.pathname === '/api/waiting') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({ok: true, items: [], count: 0}));
        return;
      }
      if (url.pathname === '/api/inbox') {
        res.writeHead(200, {'content-type': 'application/json'});
        res.end(JSON.stringify({ok: true, items: []}));
        return;
      }
      if (url.pathname === '/api/feed' && req.method === 'GET') {
        const ch = (url.searchParams.get('channel') ?? 'main').trim() || 'main';
        const lim = Math.min(100, Math.max(1, Number(url.searchParams.get('limit') ?? '75') || 75));
        feedLog.push({sid, channel: ch});
        if (feedGate) await feedGate(sid, ch);
        const posts = [...nodes.values()]
          .filter((n) => n.tags.includes('message') && ((n.tags.find((t) => t.startsWith('channel:'))?.slice(8)) || 'main') === ch)
          .sort((a, b) => b.updated_at - a.updated_at || b.id.localeCompare(a.id))
          .slice(0, lim);
        const rs: Record<string, ReplySum> = {};
        let maxTs = headTsOverride ?? 0;
        for (const p of posts) {
          if (p.updated_at > maxTs) maxTs = p.updated_at;
          const s = summaries.get(p.id);
          if (s) { rs[p.id] = s; if (s.last_reply_at > maxTs) maxTs = s.last_reply_at; }
        }
        const rm = markersByPrincipal.get(`human:${user}`);
        const readMarkers = rm && rm.size > 0 ? Object.fromEntries(rm.entries()) : undefined;
        res.writeHead(200, {'content-type': 'application/json', 'cache-control': 'private, no-cache'});
        res.end(JSON.stringify({
          ok: true,
          channel: ch,
          channels: ['main', 'empty', 'ops'],
          posts,
          edges: [],
          reply_summaries: rs,
          reactions: {},
          derived_goals: {},
          has_more: false,
          next_cursor: null,
          head_ts: maxTs,
          store_uid: uidFor(sid),
          ...(readMarkers ? {read_markers: readMarkers} : {}),
        }));
        return;
      }
      if (url.pathname === '/api/read' && req.method === 'POST') {
        const body = await readJson(req);
        readLog.push({sid, body: JSON.stringify(body)});
        res.writeHead(200, meta);
        res.end(JSON.stringify(evalRead(body, uid)));
        return;
      }
      if (url.pathname === '/api/commit' && req.method === 'POST') {
        const body = await readJson(req);
        const ops = (body['ops'] as Array<Record<string, unknown>>) ?? [];
        const outRows: unknown[] = [];
        for (const op of ops) {
          const tp = op['TablePut'] as {table?: string; pk?: unknown; values?: Record<string, unknown>} | undefined;
          if (tp?.table === 'ui_read_markers' && tp.values) {
            const principal = String(unSql(tp.values['principal']) ?? `human:${user}`);
            const scopeKey = String(unSql(tp.values['scope_key']) ?? '');
            const seq = Number(unSql(tp.values['last_read_seq']) ?? 0);
            if (principal !== `human:${user}`) {
              res.writeHead(403, meta);
              res.end(JSON.stringify({error: 'forbidden'}));
              return;
            }
            setMarker(principal, scopeKey, seq);
            markerCommits.push({sid, principal, scopeKey, seq});
            const pk = String(unSql(tp.pk));
            outRows.push({table: 'ui_read_markers', pk, row: {pk, version: 1, columns: {id: pk, principal, scope_key: scopeKey, last_read_seq: markersByPrincipal.get(principal)!.get(scopeKey)}}});
          }
        }
        res.writeHead(200, meta);
        res.end(JSON.stringify({head_seq: headSeq, nodes: [], table_rows: outRows}));
        return;
      }
      if (url.pathname === '/api/events') {
        res.writeHead(200, {'content-type': 'text/event-stream; charset=utf-8', 'cache-control': 'no-cache, no-transform', connection: 'keep-alive'});
        const conn: SseConn = {sid, res};
        sseConns.add(conn);
        req.on('close', () => sseConns.delete(conn));
        writeSse(res, 'hello', {
          store_id: STORE_ID, store_uid: uid, schema_version: SCHEMA_VERSION,
          head_seq: headSeq, events_floor_seq: 0, boot_id: 'boot-t413', ui_version: UI_VERSION,
        });
        return;
      }
      const pfx = `/assets/${MANIFEST_HASH}/`;
      if (url.pathname.startsWith(pfx)) {
        const fp = resolveUiAsset(url.pathname.slice(pfx.length));
        if (fp) { res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'}); res.end(readFileSync(fp)); return; }
      }
      if (url.pathname.startsWith('/plugin-assets/swarm/')) {
        const fp = resolve(SWARM_DIST_DIR, url.pathname.slice('/plugin-assets/swarm/'.length));
        if (fp.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(fp)) { res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'}); res.end(readFileSync(fp)); return; }
      }
      if (url.pathname.startsWith('/plugin-assets/workbench/')) {
        const rel = url.pathname.slice('/plugin-assets/workbench/'.length);
        const base = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
        const fp = resolve(base, rel);
        if (fp.startsWith(`${base}/`) && existsSync(fp)) { res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'}); res.end(readFileSync(fp)); return; }
      }
      if (url.pathname === '/favicon.ico' || url.pathname === '/sw.js') {
        res.writeHead(url.pathname === '/sw.js' ? 404 : 204);
        res.end();
        return;
      }
      cdp?.errors.push(`404: ${req.method} ${url.pathname}`);
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
    profileDir = mkdtempSync(join(existsSync(tmpRoot) ? tmpRoot : tmpdir(), 'imp-t413-cdp-'));
    chrome = spawn(CHROME_BIN, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
      '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
    ], {stdio: ['ignore', 'ignore', 'pipe']});
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
      chrome!.stderr!.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(t); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(t); rej(new Error(`Chrome exited ${code}: ${buf}`)); });
    });
    cdp = await Cdp.connect(wsUrl);
  });

  after(async () => {
    cdp?.close();
    for (const c of sseConns) c.res.destroy();
    sseConns.clear();
    if (chrome && chrome.exitCode === null) {
      const done = new Promise<void>((r) => chrome!.once('exit', () => r()));
      chrome.kill('SIGKILL');
      await Promise.race([done, new Promise<void>((r) => setTimeout(r, 3_000))]);
    }
    if (server) {
      server.closeAllConnections?.();
      await new Promise<void>((r) => server!.close(() => r()));
    }
    if (profileDir) rmSync(profileDir, {recursive: true, force: true, maxRetries: 10, retryDelay: 50});
  });

  it('1. fresh boot, non-Chat reload, page-cleared Chat reload, older/empty channel reload, and SSE resync preserve read state while new arrivals stay unread', async () => {
    resetWorld();
    const pg = await openPage('boot');
    const sid = 's1';
    try {
      // (a) Fresh-client first boot on /?view=chat with /api/feed gated: must NOT seed b: 0 mid-fetch.
      let releaseFresh: (() => void) | null = null;
      const freshGate = new Promise<void>((r) => { releaseFresh = r; });
      feedGate = (s, ch) => (s === sid && ch === 'main' ? freshGate : undefined);
      await pg.nav(sid, 'alice', '?view=chat');
      await waitUntil(() => feedLog.some((e) => e.sid === sid && e.channel === 'main'), 'fresh /api/feed requested', 4_000).catch(async (e) => {
        const diag = await pg.ev(`({ params: window.__t413.wb.params.peek(), phase: window.__t413.wb.state.sync.peek().phase, hasFeed: Boolean(document.querySelector('.swarm-feed')), rs: window.__t413.readState(), errs: window.__t413.wb.errors?.peek?.() })`).catch((x) => String(x));
        throw new Error(`${(e as Error).message}; diag=${JSON.stringify(diag)}; feedLog=${JSON.stringify(feedLog)}; reads=${readLog.length}; cdpErrs=${JSON.stringify(cdp?.errors)}`);
      });
      await pg.ev(`window.__t413.wb.state.ready`);
      const midFresh = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(midFresh.ch, null, `fresh client must not seed channelRead before /api/feed (got ${JSON.stringify(midFresh.ch)})`);
      assert.equal(midFresh.th, null, `fresh client must not seed threadRead before /api/feed (got ${JSON.stringify(midFresh.th)})`);

      releaseFresh!();
      feedGate = null;
      await waitUntil(() => pg.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 2 && window.__t413.wb.state.sync.peek().phase === 'live'`), 'fresh feed rendered');
      await waitUntil(() => pg.ev<boolean>(`Boolean(window.__t413.readState().ch && window.__t413.readState().th)`), 'fresh cursors seeded');
      const afterFresh = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(afterFresh.ch?.b, BASE_TS + 5_000, 'fresh channelRead seeds to loaded head (incl. reply summary)');
      assert.equal(afterFresh.th?.b, BASE_TS + 5_000, 'fresh threadRead seeds to loaded head (incl. reply summary)');
      assert.equal(afterFresh.unreadArticles, 0, '0 false unread thread pills on fresh boot');
      assert.equal(afterFresh.unreadMentions, 0, '0 false unread mentions on fresh boot');
      assert.equal(afterFresh.unreadAfterKey, null, 'no New divider on fresh boot');
      assert.deepEqual(afterFresh.lastUnread, {count: 0, mentions: 0});
      assert.equal(readLog.some((r) => r.body.includes('ui_read_markers')), false, '0 eager /api/read queries for ui_read_markers');
      await pg.ev(`window.__t413.wb.state.flushCheckpoint()`);

      // (b) Reload on non-Chat views: /?view=agents (loads swarm with swarm.feed unmounted so
      //     attachBackgroundUnreadPublisher runs with owners === 0) and /?view=settings.
      await pg.nav(sid, 'alice', '?view=agents');
      await waitUntil(() => pg.ev<boolean>(`window.__t413.wb.state.sync.peek().phase === 'live' && window.__t413.unreadEvents.length > 0`), 'agents bg unread published');
      const onAgents = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(onAgents.ch?.b, BASE_TS + 5_000, 'agents reload must preserve channelRead');
      assert.equal(onAgents.th?.b, BASE_TS + 5_000, 'agents reload must preserve threadRead');
      assert.deepEqual(onAgents.lastUnread, {count: 0, mentions: 0});

      await pg.nav(sid, 'alice', '?view=settings');
      await waitUntil(() => pg.ev<boolean>(`window.__t413.wb.state.sync.peek().phase === 'live'`), 'settings live');
      await pg.ev(`window.__t413.wb.state.ready`);
      await new Promise((r) => setTimeout(r, 150));
      const onSettings = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(onSettings.ch?.b, BASE_TS + 5_000, 'settings reload must preserve channelRead');
      assert.equal(onSettings.th?.b, BASE_TS + 5_000, 'settings reload must preserve threadRead');

      // (c) Clear page cache (simulating schema_changed eviction while local survives) and reload /?view=chat gated.
      await pg.ev(`window.__t413.clearPagesOnly()`);
      feedLog.length = 0;
      let releaseCold: (() => void) | null = null;
      const coldGate = new Promise<void>((r) => { releaseCold = r; });
      feedGate = (s, ch) => (s === sid && ch === 'main' ? coldGate : undefined);
      await pg.nav(sid, 'alice', '?view=chat');
      await waitUntil(() => feedLog.some((e) => e.sid === sid && e.channel === 'main'), 'page-cleared /api/feed requested');
      await pg.ev(`window.__t413.wb.state.ready`);
      const midCold = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(midCold.ch?.b, BASE_TS + 5_000, 'mid-fetch page-cleared reload preserves channelRead');
      assert.equal(midCold.th?.b, BASE_TS + 5_000, 'mid-fetch page-cleared reload preserves threadRead');
      releaseCold!();
      feedGate = null;
      await waitUntil(() => pg.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 2`), 'page-cleared feed rendered');
      const afterCold = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(afterCold.ch?.b, BASE_TS + 5_000);
      assert.equal(afterCold.th?.b, BASE_TS + 5_000);
      assert.equal(afterCold.unreadArticles, 0);
      assert.equal(afterCold.unreadMentions, 0);
      assert.deepEqual(afterCold.lastUnread, {count: 0, mentions: 0});

      // (d) Reload on older secondary channel (?view=chat&channel=ops, headSeq = BASE_TS + 1_000 < BASE_TS + 5_000)
      //     and empty secondary channel (?view=chat&channel=empty, headSeq = 0).
      await pg.ev(`window.__t413.clearPagesOnly()`);
      await pg.nav(sid, 'alice', '?view=chat&channel=ops');
      await waitUntil(() => pg.ev<boolean>(`Boolean(document.querySelector('.swarm-feed article[data-message-id="ops-1"]'))`), 'ops feed rendered');
      const onOps = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(onOps.ch?.b, BASE_TS + 5_000, 'older secondary channel must not wipe channelRead');
      assert.equal(onOps.th?.b, BASE_TS + 5_000, 'older secondary channel must not wipe threadRead');
      assert.deepEqual(onOps.lastUnread, {count: 0, mentions: 0});

      await pg.nav(sid, 'alice', '?view=chat&channel=empty');
      await waitUntil(() => pg.ev<boolean>(`(() => { const c = document.querySelector('.swarm-feed .swarm-feed-state'); return Boolean(c && !c.hidden && (c.title || '').includes('empty')); })()`), 'empty channel rendered');
      const onEmpty = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(onEmpty.ch?.b, BASE_TS + 5_000, 'empty secondary channel must not wipe channelRead');
      assert.equal(onEmpty.th?.b, BASE_TS + 5_000, 'empty secondary channel must not wipe threadRead');

      // (e) SSE gap_exceeded & schema_changed resync preserve cursors.
      for (const reason of ['gap_exceeded', 'schema_changed'] as const) {
        for (const c of sseConns) {
          if (c.sid === sid) writeSse(c.res, 'resync', {store_id: STORE_ID, store_uid: uidFor(sid), schema_version: SCHEMA_VERSION, head_seq: headSeq, events_floor_seq: 0, reason});
        }
        await new Promise((r) => setTimeout(r, 150));
        const afterRs = await pg.ev<ReadSnap>(`window.__t413.readState()`);
        assert.equal(afterRs.ch?.b, BASE_TS + 5_000, `${reason} resync preserves channelRead`);
        assert.equal(afterRs.th?.b, BASE_TS + 5_000, `${reason} resync preserves threadRead`);
      }

      // (f) Offline new root + @alice reply strictly after saved cursor show unread on reload.
      nodes.set('m-3', {
        id: 'm-3', tags: ['message'], owner: 'agent:lead', version: 1, updated_at: BASE_TS + 8_000,
        body: {author: 'agent:lead', text: 'New offline @alice message', created_at: BASE_TS + 8_000},
      });
      summaries.set('m-2', {
        count: 1, last_reply_at: BASE_TS + 9_000, last_reply_id: 'r-2', authors: ['agent:worker'],
        replies: [{id: 'r-2', seq: BASE_TS + 9_000, author: 'agent:worker', mentions: ['alice']}],
      });
      headTsOverride = BASE_TS + 9_000;
      headSeq += 2;
      await pg.ev(`window.__t413.clearPagesOnly()`);
      await pg.nav(sid, 'alice', '?view=chat');
      await waitUntil(() => pg.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 3`), 'm-3 rendered');
      const withNew = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(withNew.ch?.b, BASE_TS + 5_000);
      assert.equal(withNew.unreadAfterKey, 'm-2', 'New divider sits right before m-3');
      assert.equal(withNew.unreadMentions, 1, 'only m-3 is an unread root mention');
      assert.deepEqual(withNew.unreadThreadIds, ['m-2'], 'only m-2 has an unread thread reply');
      assert.deepEqual(withNew.unreadArticleIds, ['m-2', 'm-3'], 'm-2 (reply) and m-3 (0-reply root) carry unread sigils; m-1 stays read');
      assert.deepEqual(withNew.lastUnread, {count: 2, mentions: 2});

      // (g) Store reset (new store_uid + lower message timestamps) re-seeds cleanly on reload.
      nodes.delete('m-1');
      nodes.delete('m-2');
      nodes.delete('m-3');
      summaries.clear();
      nodes.set('m-reset', {
        id: 'm-reset', tags: ['message'], owner: 'agent:lead', version: 1, updated_at: BASE_TS + 100,
        body: {author: 'agent:lead', text: 'Fresh store root', created_at: BASE_TS + 100},
      });
      headTsOverride = BASE_TS + 100;
      headSeq = 1;
      sidStoreUid.set(sid, 'uid-t413-2');
      await pg.ev(`window.__t413.clearPagesOnly()`);
      await pg.nav(sid, 'alice', '?view=chat');
      await waitUntil(() => pg.ev<boolean>(`Boolean(document.querySelector('.swarm-feed article[data-message-id="m-reset"]')) && window.__t413.readState().ch?.uid === 'uid-t413-2'`), 'reset store re-seeded');
      const afterReset = await pg.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(afterReset.ch?.b, BASE_TS + 100);
      assert.equal(afterReset.th?.b, BASE_TS + 100);
    } finally {
      feedGate = null;
      await pg.close();
    }
  });

  it('2. cross-device ui_read_markers merge recovers wiped b:0 & missing local without echo commits, and isolates sign-out/principal', async () => {
    resetWorld();
    // Seed m-3 (unread after BASE_TS + 5_000) so desktop marks read up to BASE_TS + 5_000 first,
    // and then m-3 arrives at BASE_TS + 8_000.
    setMarker('human:alice', 'main', BASE_TS + 5_000);
    setMarker('human:alice', 'thread:m-1', BASE_TS + 5_000);
    setMarker('human:alice', 'channel:ops', BASE_TS + 500);
    setMarker('human:bob', 'main', BASE_TS + 1_500);
    nodes.set('m-3', {
      id: 'm-3', tags: ['message'], owner: 'agent:lead', version: 1, updated_at: BASE_TS + 8_000,
      body: {author: 'agent:lead', text: 'Unread after marker', created_at: BASE_TS + 8_000},
    });
    headTsOverride = BASE_TS + 8_000;

    const desktop = await openPage('desktop', 1280, 800);
    const mobile = await openPage('mobile', 390, 844);
    try {
      // (a) Mobile has wiped local `b: 0` (plus a newer local `ops` cursor at BASE_TS + 1_000).
      await mobile.nav('mob', 'alice', '?view=settings');
      await waitUntil(() => mobile.ev<boolean>(`window.__t413.wb.state.sync.peek().phase === 'live'`), 'mobile settings live');
      await mobile.ev(`(async () => {
        const st = window.__t413.wb.state;
        await st.ready;
        st.local('persisted', '${CH_KEY}', null).value = { v: 1, sid: 'default', b: 0, t: { ops: { s: ${BASE_TS + 1_000}, f: true } } };
        st.local('persisted', '${TH_KEY}', null).value = { v: 1, sid: 'default', b: 0, t: {} };
        await st.flushCheckpoint();
        await new Promise((r) => setTimeout(r, 80));
      })()`);
      markerCommits.length = 0;

      await mobile.nav('mob', 'alice', '?view=chat');
      await waitUntil(() => mobile.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 3 && window.__t413.wb.state.sync.peek().phase === 'live'`), 'mobile chat rendered', 6_000).catch(async (e) => {
        const diag = await mobile.ev(`({ params: window.__t413.wb.params.peek(), phase: window.__t413.wb.state.sync.peek().phase, hasFeed: Boolean(document.querySelector('.swarm-feed')), rs: window.__t413.readState() })`).catch((x) => String(x));
        throw new Error(`${(e as Error).message}; diag=${JSON.stringify(diag)}; feedLog=${JSON.stringify(feedLog)}; cdpErrs=${JSON.stringify(cdp?.errors)}`);
      });
      await new Promise((r) => setTimeout(r, 150));
      const mobSnap = await mobile.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(mobSnap.ch?.t['main']?.s, BASE_TS + 5_000, 'mobile recovers server main cursor');
      assert.equal(mobSnap.ch?.t['ops']?.s, BASE_TS + 1_000, 'mobile newer local ops cursor never rewound');
      assert.equal(mobSnap.th?.t['m-1']?.s, BASE_TS + 5_000, 'mobile recovers server thread:m-1 cursor');
      assert.deepEqual(mobSnap.unreadThreadIds, [], 'm-1 reply stays read');
      assert.deepEqual(mobSnap.unreadArticleIds, ['m-3'], 'only 0-reply root m-3 carries an unread sigil');
      assert.equal(mobSnap.unreadMentions, 0, 'm-1 historical mention stays read');
      assert.equal(mobSnap.unreadAfterKey, 'm-2', 'only m-3 is unread');
      assert.deepEqual(mobSnap.lastUnread, {count: 1, mentions: 0});
      assert.deepEqual(markerCommits.filter((c) => c.sid === 'mob'), [], '0 echo ui_read_markers commits on hydration');

      // (b) Fresh desktop (missing local) hydrates alice's server marker (sees only m-3 unread), then marks read.
      await desktop.nav('desk', 'alice', '?view=chat');
      await waitUntil(() => desktop.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 3 && window.__t413.wb.state.sync.peek().phase === 'live'`), 'desktop chat rendered');
      const deskBefore = await desktop.ev<ReadSnap>(`window.__t413.readState()`);
      assert.deepEqual(deskBefore.lastUnread, {count: 1, mentions: 0}, 'fresh desktop sees only m-3 unread');
      const mrRes = await desktop.ev(`(() => {
        const target = document.querySelector('.swarm-feed');
        return window.__t413.wb.dispatcher.dispatch('swarm.feed.mark_read', {}, { target, manifest: { capabilities: ['state.write'], writes: ['*'] } });
      })()`);
      await waitUntil(() => (markersByPrincipal.get('human:alice')?.get('main') ?? 0) >= BASE_TS + 8_000 && (markersByPrincipal.get('human:alice')?.get('threads:main') ?? 0) >= BASE_TS + 8_000, 'desktop main + threads:main markers committed', 6_000).catch(async (e) => {
        const diag = await desktop.ev(`({ rs: window.__t413.readState(), outbox: window.__t413.wb.state.outbox.peek(), phase: window.__t413.wb.state.sync.peek().phase })`).catch((x) => String(x));
        throw new Error(`${(e as Error).message}; mrRes=${JSON.stringify(mrRes)}; diag=${JSON.stringify(diag)}; commits=${JSON.stringify(markerCommits)}; errs=${JSON.stringify(cdp?.errors)}`);
      });

      // (c) Mobile reloads and picks up desktop's BASE_TS + 8_000 read marker (0 unread).
      await mobile.ev(`window.__t413.clearPagesOnly()`);
      await mobile.nav('mob', 'alice', '?view=chat');
      await waitUntil(() => mobile.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 3 && window.__t413.wb.state.sync.peek().phase === 'live'`), 'mobile reloaded');
      const mobAfter = await mobile.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(mobAfter.ch?.t['main']?.s, BASE_TS + 8_000);
      assert.deepEqual(mobAfter.lastUnread, {count: 0, mentions: 0});

      // (d) Sign out on desktop clears local read state & IndexedDB; signing in as bob sees only bob's marker (BASE_TS + 1_500).
      await desktop.ev(`window.__t413.wb.signOut({ navigate: false })`);
      const afterSignOut = await desktop.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(afterSignOut.ch, null, 'sign-out clears channelRead');
      assert.equal(afterSignOut.th, null, 'sign-out clears threadRead');
      assert.deepEqual(afterSignOut.rm, {}, 'sign-out clears swarm.read.v1');

      await desktop.nav('desk-bob', 'bob', '?view=chat');
      await waitUntil(() => desktop.ev<boolean>(`document.querySelectorAll('.swarm-feed article[data-message-id]').length === 3 && window.__t413.wb.state.sync.peek().phase === 'live'`), 'bob chat rendered');
      const bobSnap = await desktop.ev<ReadSnap>(`window.__t413.readState()`);
      assert.equal(bobSnap.ch?.b, BASE_TS + 1_500, 'bob gets only bob marker, never alice BASE_TS + 8_000');
      assert.equal(bobSnap.ch?.t['main'], undefined);
      assert.equal(bobSnap.lastUnread?.count, 4, 'bob sees m-1, m-2, m-3, and r-1 unread');
      assert.equal(readLog.some((r) => r.body.includes('ui_read_markers')), false, '0 /api/read queries for ui_read_markers');
    } finally {
      await desktop.close();
      await mobile.close();
    }
  });
});
