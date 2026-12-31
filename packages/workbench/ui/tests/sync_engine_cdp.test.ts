// RC S9b real Chromium CDP integration suite for packages/workbench/ui/sync_engine.ts:
// - EC1: multi-tab single-leader (Web Locks + BroadcastChannel) & failover resuming persisted cursor
//        with follower reading shared IndexedDB.
// - EC3: 0 pre-paint sync requests, 0 polling in idle window under heartbeats/leases,
//        and SSE-driven inactive-view data refresh with frozen DOM (0 DOM mutations until active).
// - EC4: hidden-tab ReadCache P2 flush via bounded setTimeout + constrained-network/frame guards.
// - EC5: cross-restart identical rev_epoch delta (0 thread re-download) + 401/logout abort & cursor wipe.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer, type Server, type ServerResponse } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { type CdpClient, connectCdp, findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');
const CHROME_BIN = process.env['IMP_SKIP_CDP'] === '1' ? null : findChromeBin();

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
};

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const srv = createNetServer();
    srv.unref();
    srv.on('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close(() => res(port));
    });
  });
}

async function waitUntil(pred: () => boolean | Promise<boolean>, label: string, timeoutMs = 10_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await pred()) return;
    await new Promise((r) => setTimeout(r, 30));
  }
  throw new Error(`timeout waiting for ${label}`);
}

async function evalAsync<T>(cdp: CdpClient, body: string): Promise<T> {
  const r = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${body} })()`,
    awaitPromise: true,
    returnByValue: true,
  }) as { result?: { value: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } };
  if (r.exceptionDetails) {
    throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval failed');
  }
  return r.result!.value;
}

describe('RC S9b sync_engine live Chromium CDP', () => {
  it('verifies EC1 multi-tab failover, EC3 frozen inactive DOM & 0 idle polling, EC4 hidden-tab P2 flush & guards, and EC5 rev_epoch & 401 cleanup', async (t) => {
    if (!CHROME_BIN) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') {
        assert.fail('IMP_REQUIRE_CDP=1 requires Chrome/Chromium');
      }
      t.skip('Chrome/Chromium binary not available');
      return;
    }

    const reqLog: Array<{ method: string; path: string; body?: Record<string, unknown>; at: number }> = [];
    const sseClients = new Set<ServerResponse>();
    let failNextQueryWith401 = false;
    let holdQueryResolve: (() => void) | null = null;
    let holdQueryActive = false;
    let tasksVersion = 1;
    let serverHeadSeq = 10;
    const revEpoch = 'ep_cdp_stable_1';
    const storeUid = 'u12345678901';

    const sendJson = (res: ServerResponse, body: unknown, status = 200, extraHeaders: Record<string, string> = {}): void => {
      const buf = Buffer.from(JSON.stringify(body));
      res.writeHead(status, {
        'content-type': 'application/json; charset=utf-8',
        'content-length': String(buf.length),
        'cache-control': 'private, no-cache',
        ...extraHeaders,
      });
      res.end(buf);
    };

    const pageHtml = (mode: string): string => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
<meta charset="utf-8">
<meta name="imp-instance-id" content="s9b-cdp">
<meta name="imp-schema-version" content="9">
<link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
<link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
<script type="importmap">{"imports":{"@imp/theme":"/assets/ui/theme/index.js","@imp/theme/":"/assets/ui/theme/","@imp/core/":"/assets/ui/core/","@imp/components/":"/assets/ui/components/"}}</script>
</head>
<body><div id="imp-root"></div>
<script type="module">
window.__errs = [];
window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)));
window.addEventListener('unhandledrejection', (e) => window.__errs.push(String(e.reason || e)));
window.__mode = ${JSON.stringify(mode)};
if (window.__mode === 'sync') {
  const [{ createIdbStorage, createLeaderLock }, { createImpClient }, ocMod, seMod] = await Promise.all([
    import('@imp/core/idb.js'),
    import('@imp/core/host/client.js'),
    import('/repo/packages/workbench/ui/dist/offline_cache.js'),
    import('/repo/packages/workbench/ui/dist/sync_engine.js'),
  ]);
  window.__startSyncTab = async (opts = {}) => {
    const storeId = opts.storeId || 'default';
    const principalHash = opts.principalHash || '0123456789abcdef0123456789abcdef';
    const idb = createIdbStorage({ instanceId: 's9b-cdp', principalHash, storeId });
    const offlineCache = ocMod.createOfflineCache({ idb, maxPagesBytes: 8 * 1024 * 1024, maxL1PagesBytes: 2 * 1024 * 1024 });
    const rawClient = createImpClient({ baseUrl: '' });
    const binding = {
      config: { stores: [{ id: storeId, url: window.location.origin }], activeStoreId: storeId },
      basePath: '',
      activeStoreId: storeId,
    };
    const readCache = ocMod.createReadCache({
      client: rawClient,
      baseOrigin: window.location.origin,
      defaultStoreId: storeId,
      l2: offlineCache,
      storeBases: binding.config.stores,
    });
    const client = ocMod.wrapImpClientWithReadCache(rawClient, readCache);
    const leaderLock = createLeaderLock({ locks: navigator.locks, storage: localStorage });
    const engine = seMod.createSyncEngine({
      instanceId: 's9b-cdp',
      principalHash,
      storeId,
      client,
      readCache,
      offlineCache,
      leaderLock,
      storage: localStorage,
      window,
      document,
      getDirectBinding: () => binding,
      getActiveView: () => 'chat',
      getActiveChannel: () => 'main',
      getChannels: () => [{ id: 'main' }],
      getEnabledPages: () => [],
      getPinnedNavPages: () => [],
      getDisabledPlugins: () => [],
      isOnline: () => navigator.onLine !== false,
      isHidden: () => document.visibilityState === 'hidden',
      getConnection: () => opts.connectionHint || null,
      tier2StartDelayMs: 20,
      tier3aPaceMs: 20,
      tier3bPaceMs: 30,
      coalesceMs: { fastActive: 60, mediumActive: 90, slowActive: 120, fastHidden: 100, mediumHidden: 140, slowHidden: 180 },
      demoMode: Boolean(opts.demo),
      isFrame: () => Boolean(opts.embedded),
    });
    window.__tab = { engine, readCache, offlineCache, client, idb, binding };
    engine.start();
    return { tabId: leaderLock.tabId };
  };
  window.__ready = true;
} else if (window.__mode === 'shell') {
  const wb = await import('/repo/packages/workbench/ui/dist/index.js');
  window.__h = wb.mountWorkbench(document.getElementById('imp-root'), {
    connectEvents: true,
    loadPlugins: true,
    userName: 'alice',
  });
  window.__ready = true;
}
</script></body></html>`;

    const sha = (c: string) => c.repeat(16);
    const mkPlugin = (name: string, ch: string, title: string, order: number, pageId = name) => ({
      name,
      sha16: sha(ch),
      trust: 'first-party',
      ring: 'ring1b',
      entryUrl: `/plugin-assets/${name}/${sha(ch)}/ui/dist/entry.bundle.js`,
      styleBundleUrl: `/plugin-assets/${name}/${sha(ch)}/ui/dist/style.bundle.css`,
      pages: [{
        id: pageId,
        plugin: name,
        title,
        icon: 'activity',
        nav: 'primary',
        mode: 'module',
        layout: 'pane',
        widget: `${name}.main`,
        navOrder: order,
        ...(pageId === 'chat' ? { defaultPriority: 10 } : {}),
      }],
    });
    const manifest = {
      ui_version: 's9b-v1',
      enabled: [
        mkPlugin('swarm', 'a', 'Chat', 10, 'chat'),
        mkPlugin('tasks', 'b', 'Tasks', 20),
      ],
      disabled: [],
      attachment_sources: [],
    };

    const server: Server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/') {
        const buf = Buffer.from(pageHtml(u.searchParams.get('mode') ?? 'sync'));
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(buf.length) });
        res.end(buf);
        return;
      }
      if (p === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      if (p === '/sw.js' || p === '/core/host/sw.js' || p === '/core/sw.js' || p === '/sse_worker.js' || p === '/core/host/sse_worker.js') {
        res.writeHead(404); res.end(); return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        if (p.endsWith('/sync_engine.js')) reqLog.push({ method: req.method ?? 'GET', path: p, at: Date.now() });
        const abs = resolve(REPO_ROOT, decodeURIComponent(p.slice('/repo/'.length)));
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
        res.end(readFileSync(abs));
        return;
      }
      const pm = /^\/plugin-assets\/([a-z]+)\/[0-9a-f]{16}\/ui\/dist\/(entry\.bundle\.js|style\.bundle\.css)$/.exec(p);
      if (pm) {
        const [, name, file] = pm;
        if (file === 'style.bundle.css') {
          res.writeHead(200, { 'content-type': MIME['.css']! });
          res.end(`/* ${name} */`);
          return;
        }
        res.writeHead(200, { 'content-type': MIME['.js']! });
        if (name === 'tasks') {
          res.end(`
            import { effect } from '@imp/core/reactive.js';
            import { resolveViewProjectionUrl } from '/repo/packages/workbench/ui/dist/offline_cache.js';
            export function registerWorkbenchPlugin(wb) {
              const URL_K = resolveViewProjectionUrl('tasks');
              return wb.registerPlugin({
                plugin: 'tasks',
                widgets: {
                  'tasks.main': (el, sig) => {
                    const box = document.createElement('div');
                    box.id = 's9b-tasks-box';
                    el.appendChild(box);
                    const renderFromCache = () => {
                      const hit = wb.offlineCache?.peekReadCache?.(URL_K);
                      const v = hit?.data?.version ?? 0;
                      if (box.dataset.ver !== String(v)) {
                        box.textContent = 'tasks-v' + v;
                        box.dataset.ver = String(v);
                      }
                    };
                    if (!wb.offlineCache?.peekReadCache?.(URL_K)) {
                      void wb.client.fetch(URL_K).then(() => renderFromCache());
                    } else {
                      renderFromCache();
                    }
                    effect(() => {
                      if (wb.params.value.view === 'tasks') renderFromCache();
                    }, { signal: sig });
                  },
                },
              });
            }
          `);
        } else {
          res.end(`
            export function registerWorkbenchPlugin(wb) {
              return wb.registerPlugin({
                plugin: 'swarm',
                widgets: {
                  'swarm.main': (el) => { el.textContent = 'chat-ready'; },
                },
              });
            }
          `);
        }
        return;
      }

      if (p === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: storeUid, schema_version: 9, head_seq: serverHeadSeq, events_floor_seq: 0, rev_epoch: revEpoch })}\n\n`);
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }

      const chunks: Buffer[] = [];
      req.on('data', (c: Buffer) => chunks.push(c));
      req.on('end', () => {
        const raw = Buffer.concat(chunks).toString('utf8');
        let parsed: Record<string, unknown> | undefined;
        try { if (raw) parsed = JSON.parse(raw) as Record<string, unknown>; } catch { /* ignore */ }
        reqLog.push({ method: req.method ?? 'GET', path: `${p}${u.search}`, ...(parsed ? { body: parsed } : {}), at: Date.now() });

        const finish = (): void => {
          if (p === '/api/v1/query') {
            if (failNextQueryWith401) {
              failNextQueryWith401 = false;
              sendJson(res, { error: 'unauthorized' }, 401);
              return;
            }
            const op = parsed?.['op'];
            const q = (parsed?.['query'] ?? {}) as Record<string, unknown>;
            const hdrs = {
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': storeUid,
              'x-imp-store-schema-version': '9',
              'x-imp-store-seq': String(serverHeadSeq),
            };
            if (op === 'events_page') {
              sendJson(res, {
                result: {
                  store_uid: storeUid,
                  schema_version: 9,
                  rev_epoch: revEpoch,
                  acl_epoch: 1,
                  since_seq: Number(q['since_seq'] ?? 0),
                  head_seq: serverHeadSeq,
                  events_floor_seq: 0,
                  next_since: serverHeadSeq,
                  has_more: false,
                  truncated: false,
                  resync_required: false,
                  events: [],
                },
              }, 200, hdrs);
              return;
            }
            if (op === 'tagged_page') {
              const tag = typeof q['tag'] === 'string' ? q['tag'] : '';
              if (tag === 'message' && !Array.isArray(q['require_tags'])) {
                const all = Array.from({ length: 4 }, (_, i) => ({
                  created_at: 1000 - i,
                  node: {
                    id: `th-${i + 1}`,
                    tags: i === 3 ? ['message'] : ['message', 'channel:main'],
                    body: { body: `root-${i + 1}` },
                    version: 1,
                    updated_at: 9999,
                  },
                }));
                const beforeTs = typeof q['before_ts'] === 'number' ? q['before_ts'] : undefined;
                const beforeId = typeof q['before_id'] === 'string' ? q['before_id'] : '';
                const rest = all.filter((it) => beforeTs === undefined || it.created_at < beforeTs || (it.created_at === beforeTs && Boolean(beforeId) && it.node.id < beforeId));
                const items = rest.slice(0, 2);
                const exhausted = rest.length <= 2;
                const last = items[items.length - 1];
                sendJson(res, {
                  result: {
                    items,
                    exhausted,
                    ...(!exhausted && last ? { next_before_ts: last.created_at, next_before_id: last.node.id } : {}),
                  },
                }, 200, { ...hdrs, etag: `W/"query:${storeUid}:anon:1:1:chmain-${String(beforeTs ?? 'h')}"` });
                return;
              }
              sendJson(res, { result: { items: [], exhausted: true } }, 200, { ...hdrs, etag: `W/"query:${storeUid}:anon:1:1:empty"` });
              return;
            }
            if (op === 'incoming_trees') {
              const roots = Array.isArray(q['root_ids']) ? (q['root_ids'] as string[]) : [];
              sendJson(res, {
                result: {
                  store_uid: storeUid,
                  schema_version: 9,
                  rev_epoch: revEpoch,
                  acl_epoch: 1,
                  head_seq: serverHeadSeq,
                  trees: roots.map((r) => ({
                    root_id: r,
                    result: {
                      items: [{
                        edge: { src: `${r}-rep`, dst: `node:${r}`, kind: 'replies_to', created_at: 2000 },
                        node: { id: `${r}-rep`, tags: ['message', 'channel:main'], body: { body: `reply-${r}`, thread_id: r }, version: 1, updated_at: 2000 },
                      }],
                      has_more: false,
                    },
                    etag: `W/"query:${storeUid}:anon:1:1:${r}"`,
                    body_truncated: false,
                  })),
                  missing: [],
                  has_more: false,
                  truncated: false,
                  remaining_root_ids: [],
                },
              }, 200, hdrs);
              return;
            }
            sendJson(res, { result: { items: [], exhausted: true } }, 200, hdrs);
            return;
          }

          if (p === '/api/mvp/plugins') { sendJson(res, manifest, 200, { etag: 'W/"pl-1"' }); return; }
          if (p === '/api/boot') {
            sendJson(res, {
              as_of_seq: serverHeadSeq,
              store_uid: storeUid,
              schema_version: 9,
              rev_epoch: revEpoch,
              domain_revs: {
                channels: 1, 'feed:main': 1, 'feed:ops': 1,
                'thread:p-main-1': 1, 'thread:p-main-2': 1, 'thread:p-ops-1': 1,
                tasks: tasksVersion, settings: 1, plugins: 1,
              },
              viewer_revs: {
                channels: 1, 'feed:main': 1, 'feed:ops': 1,
                'thread:p-main-1': 1, 'thread:p-main-2': 1, 'thread:p-ops-1': 1,
                tasks: tasksVersion, settings: 1, plugins: 1,
              },
              chrome_summary: { seq: serverHeadSeq, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0, open_approvals: 0, active_tasks: 1, tasks: null },
              active_seed: {
                view: 'chat',
                store_id: 'default',
                channel: 'main',
                channels: ['main', 'ops'],
                feed: {
                  ok: true,
                  channel: 'main',
                  posts: [
                    { id: 'p-main-1', tags: ['message', 'channel:main'], body: { body: 'oldest main root' }, created_at: 1000, updated_at: 1000, version: 1 },
                    { id: 'p-main-2', tags: ['message', 'channel:main'], body: { body: 'newest main root' }, created_at: 2000, updated_at: 2000, version: 1 },
                  ],
                  reply_summaries: {
                    'p-main-1': { count: 1, last_reply_at: 1100, last_reply_id: 'p-main-1-rep' },
                    'p-main-2': { count: 2, last_reply_at: 2100, last_reply_id: 'p-main-2-rep' },
                  },
                  has_more: false,
                  next_cursor: null,
                },
              },
            }, 200, { etag: `W/"boot-${tasksVersion}"` });
            return;
          }
          if (p === '/api/channels') {
            sendJson(res, {
              ok: true,
              default: 'main',
              channels: ['main', 'ops'],
              items: [
                { id: 'main', label: 'main', source: 'builtin', editable: false, visible: true, order: 0 },
                { id: 'ops', label: 'ops', source: 'user', editable: true, visible: true, order: 50 },
              ],
            }, 200, {
              etag: `W/"channels:${storeUid}:anon:1:1:ch1"`,
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': storeUid,
              'x-imp-store-schema-version': '9',
            });
            return;
          }
          if (p === '/api/settings') {
            sendJson(res, { view: 'values', schemaHash: 'sh1', file: { path: '/tmp/c.toml', exists: true, revision: 'r1' }, values: { 'ui.user_name': 'alice' }, sections: [] }, 200, { etag: 'W/"set-1"' });
            return;
          }
          if (p === '/api/tasks' || p === '/api/tasks/pipeline') {
            sendJson(res, { ok: true, version: tasksVersion, window: '24h', items: [], tasks: [{ id: `t-${tasksVersion}`, title: `Task ${tasksVersion}` }], total: 1 }, 200, {
              etag: `W/"tasks:${storeUid}:anon:${tasksVersion}:${tasksVersion}:q1"`,
              'x-imp-rev-epoch': revEpoch,
            });
            return;
          }
          if (p === '/api/feed') {
            const tr = u.searchParams.get('thread_root_id');
            if (tr) {
              sendJson(res, {
                ok: true,
                channel: tr.startsWith('p-ops') ? 'ops' : 'main',
                posts: [
                  { id: tr, tags: ['message'], body: { body: `root-${tr}` }, created_at: 2000, updated_at: 2000, version: 1 },
                  { id: `${tr}-rep`, tags: ['message'], body: { body: `mono-reply-${tr}`, thread_id: tr, reply_to: tr }, created_at: 2100, updated_at: 2100, version: 1 },
                ],
                has_more: false,
                next_cursor: null,
              }, 200, {
                etag: `W/"${encodeURIComponent(`thread:${tr}`)}:${storeUid}:anon:1:1:${tr}"`,
                'x-imp-rev-epoch': revEpoch,
                'x-imp-store-uid': storeUid,
                'x-imp-store-schema-version': '9',
              });
              return;
            }
            const ch = u.searchParams.get('channel') || 'main';
            if (ch === 'ops') {
              sendJson(res, {
                ok: true,
                channel: 'ops',
                posts: [
                  { id: 'p-ops-1', tags: ['message', 'channel:ops'], body: { body: 'ops root' }, created_at: 3000, updated_at: 3000, version: 1 },
                ],
                reply_summaries: { 'p-ops-1': { count: 1, last_reply_at: 3100, last_reply_id: 'p-ops-1-rep' } },
                has_more: false,
                next_cursor: null,
              }, 200, {
                etag: `W/"feed%3Aops:${storeUid}:anon:1:1:ops"`,
                'x-imp-rev-epoch': revEpoch,
                'x-imp-store-uid': storeUid,
                'x-imp-store-schema-version': '9',
              });
              return;
            }
            sendJson(res, { ok: true, channel: ch, posts: [], reply_summaries: {}, has_more: false, next_cursor: null }, 200, {
              etag: `W/"${encodeURIComponent(`feed:${ch}`)}:${storeUid}:anon:1:1:q1"`,
              'x-imp-rev-epoch': revEpoch,
              'x-imp-store-uid': storeUid,
              'x-imp-store-schema-version': '9',
            });
            return;
          }
          sendJson(res, { ok: true, items: [], sources: [], stores: [] });
        };

        if (holdQueryActive && p === '/api/v1/query' && parsed?.['op'] === 'incoming_trees') {
          holdQueryActive = false;
          holdQueryResolve = finish;
          return;
        }
        finish();
      });
    });

    const port = await allocPort();
    await new Promise<void>((r) => server.listen(port, '127.0.0.1', r));
    const baseUrl = `http://127.0.0.1:${port}`;
    const cdpPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-s9b-cdp-'));
    const chrome: ChildProcess = spawn(CHROME_BIN!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      `--remote-debugging-port=${cdpPort}`, `--user-data-dir=${userDir}`, 'about:blank',
    ], { stdio: 'ignore' });

    let cdp1: CdpClient | null = null;
    let cdp2: CdpClient | null = null;
    let cleanupErr: unknown;
    try {
      let ws1 = '';
      await waitUntil(async () => {
        try {
          const tabs = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          ws1 = tabs.find((x) => x.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        return Boolean(ws1);
      }, 'Chrome CDP ready');

      cdp1 = await connectCdp(ws1);
      await Promise.all([cdp1.send('Page.enable'), cdp1.send('Runtime.enable')]);

      // --- EC1: Two tabs on same partition; strictly 1 leader runs sync; failover resumes cursor & follower reads shared IDB ---
      await cdp1.send('Page.navigate', { url: `${baseUrl}/?mode=sync` });
      await waitUntil(() => evalAsync<boolean>(cdp1!, `return Boolean(window.__ready);`), 'tab1 ready');

      const created = (await cdp1.send('Target.createTarget', { url: `${baseUrl}/?mode=sync` })) as { targetId: string };
      let ws2 = '';
      await waitUntil(async () => {
        const tabs = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()) as Array<{ id?: string; webSocketDebuggerUrl?: string }>;
        ws2 = tabs.find((x) => x.id === created.targetId)?.webSocketDebuggerUrl ?? '';
        return Boolean(ws2);
      }, 'tab2 target ready');
      cdp2 = await connectCdp(ws2);
      await Promise.all([cdp2.send('Page.enable'), cdp2.send('Runtime.enable')]);
      await waitUntil(() => evalAsync<boolean>(cdp2!, `return Boolean(window.__ready);`), 'tab2 ready');

      // Start tab1 (leader), then tab2 (follower).
      await evalAsync(cdp1, `return await window.__startSyncTab();`);
      await waitUntil(() => evalAsync<boolean>(cdp1!, `const s = window.__tab.engine.stats(); return s.isLeader && s.cursor.syncedThreads.length === 4 && s.cursor.channelCursors.main?.done === true;`), 'tab1 leader synced');
      await evalAsync(cdp2, `return await window.__startSyncTab();`);
      await new Promise((r) => setTimeout(r, 250));

      const t1Stats = await evalAsync<{ isLeader: boolean; treeBatches: number; deltaRequests: number }>(cdp1, `const s = window.__tab.engine.stats(); return { isLeader: s.isLeader, treeBatches: s.treeBatches, deltaRequests: s.deltaRequests };`);
      const t2Stats = await evalAsync<{ isLeader: boolean; treeBatches: number; deltaRequests: number }>(cdp2, `const s = window.__tab.engine.stats(); return { isLeader: s.isLeader, treeBatches: s.treeBatches, deltaRequests: s.deltaRequests };`);
      assert.equal(t1Stats.isLeader, true, 'tab1 is sole leader');
      assert.equal(t2Stats.isLeader, false, 'tab2 stays follower while tab1 holds lock');
      assert.equal(t2Stats.treeBatches, 0, 'follower tab ran 0 background tree batches');
      assert.equal(t2Stats.deltaRequests, 0, 'follower tab ran 0 background delta requests');

      // Follower reads newly synced thread entry from shared IndexedDB with 0 extra network requests!
      const preFollowerReadReqs = reqLog.length;
      const followerCacheHit = await evalAsync<{ hit: boolean; body: string }>(cdp2, `
        await window.__tab.readCache.applyStoreEvents({
          store_uid: ${JSON.stringify(storeUid)},
          schema_version: 9,
          rev_epoch: ${JSON.stringify(revEpoch)},
          acl_epoch: 1,
          head_seq: 10,
          events: [],
        }, { storeId: 'default' });
        const body = JSON.stringify({
          op: 'incoming_tree',
          query: { root_id: 'th-1', edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, limit: 75 },
        });
        const r = await window.__tab.readCache.request('/api/v1/query', { method: 'POST', headers: { 'content-type': 'application/json' }, body });
        const txt = await r.text();
        return { hit: r.headers.get('x-imp-read-cache') === 'l2' || r.headers.get('x-imp-read-cache') === 'l1', body: txt };
      `);
      assert.equal(followerCacheHit.hit, true, 'follower reads leader-synced thread from shared IndexedDB');
      assert.ok(followerCacheHit.body.includes('reply-th-1'), 'follower sees synced reply payload');
      assert.equal(reqLog.length, preFollowerReadReqs, 'follower shared-IDB read emitted 0 network requests');

      // Close/dispose leader (tab1) -> tab2 takes over leadership and does NOT re-download already-synced threads.
      const treeReqsBeforeFailover = reqLog.filter((r) => r.path === '/api/v1/query' && r.body?.['op'] === 'incoming_trees').length;
      await evalAsync(cdp1, `window.__tab.engine.dispose();`);
      await waitUntil(() => evalAsync<boolean>(cdp2!, `return window.__tab.engine.stats().isLeader;`), 'tab2 takes leadership');
      await new Promise((r) => setTimeout(r, 200));
      const treeReqsAfterFailover = reqLog.filter((r) => r.path === '/api/v1/query' && r.body?.['op'] === 'incoming_trees').length;
      assert.equal(treeReqsAfterFailover, treeReqsBeforeFailover, 'failover resumes persisted cursor without duplicating already-synced thread chunks');

      // --- EC5: Cross-restart identical rev_epoch runs bounded events_page delta with 0 thread re-download ---
      serverHeadSeq = 12;
      const evReqsBeforeRestart = reqLog.filter((r) => r.path === '/api/v1/query' && r.body?.['op'] === 'events_page').length;
      await evalAsync(cdp2, `
        window.__tab.readCache.noteSseConnected('default', { bootId: 'boot-2', revEpoch: ${JSON.stringify(revEpoch)}, headSeq: 12 });
        window.__tab.engine.onReconnect('default', 'hello');
      `);
      await waitUntil(
        () => reqLog.filter((r) => r.path === '/api/v1/query' && r.body?.['op'] === 'events_page').length > evReqsBeforeRestart,
        'cross-restart delta events_page',
      );
      await new Promise((r) => setTimeout(r, 150));
      assert.equal(
        reqLog.filter((r) => r.path === '/api/v1/query' && r.body?.['op'] === 'incoming_trees').length,
        treeReqsBeforeFailover,
        'identical rev_epoch reconnect keeps cached threads fresh with 0 full re-download',
      );

      // --- EC5b: 401/logout cleanup aborts sync & wipes persisted cursor ---
      failNextQueryWith401 = true;
      await evalAsync(cdp2, `window.__tab.engine.onReconnect('default');`);
      await waitUntil(() => evalAsync<boolean>(cdp2!, `return window.__tab.engine.stats().authPaused === true;`), '401 pauses sync engine');
      const cursorAfter401 = await evalAsync<string | null>(cdp2, `return localStorage.getItem('imp-ui-v2:sync:s9b-cdp:0123456789abcdef0123456789abcdef:default');`);
      assert.equal(cursorAfter401, null, '401/purge drops persisted sync cursor');
      await evalAsync(cdp2, `window.__tab.engine.dispose();`);
      cdp2.close();
      cdp2 = null;
      await cdp1.send('Target.closeTarget', { targetId: created.targetId });

      // --- EC4: Constrained-network / embedded <imp-frame> / demo mode emit 0 background sync requests ---
      await cdp1.send('Page.navigate', { url: `${baseUrl}/?mode=sync` });
      await waitUntil(() => evalAsync<boolean>(cdp1!, `return Boolean(window.__ready);`), 'tab1 reload for guards');
      const reqsBeforeGuarded = reqLog.filter((r) => r.path.startsWith('/api/')).length;
      await evalAsync(cdp1, `await window.__startSyncTab({ connectionHint: { saveData: true }, storeId: 'guarded1' });`);
      await new Promise((r) => setTimeout(r, 200));
      await evalAsync(cdp1, `window.__tab.engine.dispose(); await window.__startSyncTab({ embedded: true, storeId: 'guarded2' });`);
      await new Promise((r) => setTimeout(r, 200));
      await evalAsync(cdp1, `window.__tab.engine.dispose(); await window.__startSyncTab({ demo: true, storeId: 'guarded3' });`);
      await new Promise((r) => setTimeout(r, 200));
      await evalAsync(cdp1, `window.__tab.engine.dispose();`);
      assert.equal(reqLog.filter((r) => r.path.startsWith('/api/')).length, reqsBeforeGuarded, 'saveData, <imp-frame>, and demo mode emit 0 background sync requests');

      // --- EC3 & EC4: Live mountWorkbench — frozen inactive DOM refresh on SSE + hidden-tab P2 flush + 0 idle polling ---
      reqLog.length = 0;
      await cdp1.send('Page.navigate', { url: `${baseUrl}/?mode=shell` });
      await waitUntil(() => evalAsync<boolean>(cdp1!, `
        return Boolean(
          window.__ready
          && document.querySelector('[data-widget="workbench.shell"]')?.dataset.activePluginReady === 'true'
          && window.__h.inspect().readCache?.revConfirmed
        );
      `), 'shell ready');

      // Pre-paint / immediate post-boot: 0 sync_engine requests before quiescence.
      assert.equal(
        reqLog.some((r) => r.path.includes('sync_engine.js')),
        false,
        '0 sync_engine requests before boot quiescence',
      );

      // Navigate to Tasks so its pane mounts (v1), then switch back to Chat so Tasks becomes warm-frozen.
      await evalAsync(cdp1, `window.__h.navigateView('tasks');`);
      await waitUntil(() => evalAsync<boolean>(cdp1!, `return document.querySelector('#s9b-tasks-box')?.dataset.ver === '1';`), 'tasks v1 rendered');
      await evalAsync(cdp1, `window.__h.navigateView('chat');`);
      await new Promise((r) => setTimeout(r, 100));

      // Wait for sync_engine lazy load + monolith Tier 3a sync (real boot_seed + api_feed wire shapes) to settle.
      await waitUntil(() => reqLog.some((r) => r.path.includes('sync_engine.js')), 'sync_engine lazy loaded', 8_000);
      await waitUntil(
        () => reqLog.some((r) => r.path.includes('thread_root_id=p-ops-1')),
        'monolith T3a discovered ops channel and preloaded its thread',
        10_000,
      );
      await new Promise((r) => setTimeout(r, 400));

      // Verify monolith T3a: 0 /api/v1/*, 1 /api/channels fetch, newest-first order, ReadCache populated, 0 idle polling.
      assert.equal(reqLog.some((r) => r.path.includes('/api/v1/')), false, 'monolith shell emits 0 /api/v1/*');
      assert.equal(reqLog.filter((r) => r.path === '/api/channels').length, 1, 'boot-seeded string[] channels revalidated exactly once');
      const monoThreadOrder = reqLog
        .filter((r) => r.path.startsWith('/api/feed?') && r.path.includes('thread_root_id='))
        .map((r) => new URL(r.path, 'http://127.0.0.1').searchParams.get('thread_root_id'));
      assert.deepEqual(monoThreadOrder, ['p-main-2', 'p-main-1', 'p-ops-1'], 'monolith T3a warms main newest-first then sibling ops channel');
      const monoCacheCheck = await evalAsync<{ main2Fresh: boolean; main2Body: string; opsFresh: boolean }>(cdp1, `
        const h1 = window.__h.offlineCache?.peekReadCache?.('/api/feed?limit=75&thread_root_id=p-main-2');
        const h2 = window.__h.offlineCache?.peekReadCache?.('/api/feed?limit=75&thread_root_id=p-ops-1');
        return {
          main2Fresh: Boolean(h1?.fresh),
          main2Body: JSON.stringify(h1?.data ?? null),
          opsFresh: Boolean(h2?.fresh),
        };
      `);
      assert.equal(monoCacheCheck.main2Fresh, true, 'p-main-2 cached fresh in ReadCache');
      assert.ok(monoCacheCheck.main2Body.includes('mono-reply-p-main-2'), 'p-main-2 reply payload populated');
      assert.equal(monoCacheCheck.opsFresh, true, 'sibling ops thread p-ops-1 cached fresh in ReadCache');

      const reqsBeforeIdle = reqLog.filter((r) => r.path.startsWith('/api/')).length;
      await new Promise((r) => setTimeout(r, 800));
      assert.equal(reqLog.filter((r) => r.path.startsWith('/api/')).length, reqsBeforeIdle, '0 idle polling after monolith T3a settles');

      // Observe #s9b-tasks-box for DOM mutations while Tasks is inactive/frozen.
      await evalAsync(cdp1, `
        window.__tasksMutations = 0;
        const box = document.querySelector('#s9b-tasks-box');
        window.__mo = new MutationObserver(() => { window.__tasksMutations += 1; });
        window.__mo.observe(box, { childList: true, characterData: true, subtree: true, attributes: true });
      `);

      // Bump tasks rev via SSE domain_rev while user stays on Chat!
      tasksVersion = 2;
      serverHeadSeq = 20;
      const tasksReqsBeforeSse = reqLog.filter((r) => r.path.startsWith('/api/tasks')).length;
      for (const clientRes of sseClients) {
        clientRes.write(`event: domain_rev\ndata: ${JSON.stringify({ store_id: 'default', store_uid: storeUid, schema_version: 9, as_of_seq: serverHeadSeq, revs: { tasks: 2 } })}\n\n`);
      }

      // Wait for coalesced inactive data refresh to fetch /api/tasks once.
      await waitUntil(
        () => reqLog.filter((r) => r.path.startsWith('/api/tasks')).length > tasksReqsBeforeSse,
        'inactive tasks data refresh after SSE domain_rev',
        12_000,
      );
      await new Promise((r) => setTimeout(r, 250));

      // Inactive Tasks DOM stayed frozen (0 mutations while inactive) while cache updated to v2!
      const frozenCheck = await evalAsync<{ muts: number; cachedVer: number; url: string }>(cdp1, `
        const { resolveViewProjectionUrl } = await import('/repo/packages/workbench/ui/dist/offline_cache.js');
        const url = resolveViewProjectionUrl('tasks');
        const hit = window.__h.offlineCache?.peekReadCache?.(url);
        return { muts: window.__tasksMutations, cachedVer: hit?.data?.version ?? 0, url };
      `);
      assert.match(frozenCheck.url, /^\/api\/tasks\/pipeline\?tz_offset_min=-?\d+&window=24h$/);
      assert.equal(frozenCheck.cachedVer, 2, 'inactive tasks cache refreshed to v2 via SSE');
      assert.equal(frozenCheck.muts, 0, 'inactive tasks DOM stayed frozen with 0 mutations while off-screen');

      // Switching back to Tasks paints v2 from RAM with 0 extra /api/tasks network requests.
      const tasksReqsBeforeSwitch = reqLog.filter((r) => r.path.startsWith('/api/tasks')).length;
      await evalAsync(cdp1, `window.__h.navigateView('tasks');`);
      await waitUntil(() => evalAsync<boolean>(cdp1!, `return document.querySelector('#s9b-tasks-box')?.dataset.ver === '2';`), 'tasks v2 painted on switch');
      assert.equal(
        reqLog.filter((r) => r.path.startsWith('/api/tasks')).length,
        tasksReqsBeforeSwitch,
        'switching to refreshed inactive view paints from RAM with 0 extra requests',
      );

      // Hidden-tab ReadCache P2 flush (shell.ts scheduleReadCacheP2 uses bounded setTimeout when hidden).
      const hiddenFlushOk = await evalAsync<boolean>(cdp1, `
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
        document.dispatchEvent(new Event('visibilitychange'));
        let flushed = false;
        window.__h.readCache?.scheduleIdleWrite?.(() => { flushed = true; }, 's9b-hidden-test');
        await new Promise((r) => setTimeout(r, 120));
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
        document.dispatchEvent(new Event('visibilitychange'));
        return flushed;
      `);
      assert.equal(hiddenFlushOk, true, 'hidden-tab ReadCache P2 flush executes via setTimeout while visibilityState=hidden');

      const errs = await evalAsync<string[]>(cdp1, `return window.__errs;`);
      assert.deepEqual(errs, [], `expected 0 page errors: ${JSON.stringify(errs)}`);
    } finally {
      if (holdQueryResolve) holdQueryResolve();
      cdp2?.close();
      cdp1?.close();
      for (const s of sseClients) { try { s.end(); } catch { /* ignore */ } }
      server.close();
      if (chrome.exitCode === null && chrome.signalCode === null) {
        const exited = new Promise<void>((r) => chrome.once('exit', () => r()));
        try { chrome.kill('SIGTERM'); } catch { /* already exited */ }
        const killTimer = setTimeout(() => { try { chrome.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
        killTimer.unref();
        let giveUp: ReturnType<typeof setTimeout> | undefined;
        await Promise.race([exited, new Promise<void>((r) => { giveUp = setTimeout(r, 5_000); giveUp.unref(); })]);
        clearTimeout(killTimer);
        clearTimeout(giveUp);
      }
      // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
      try {
        await rm(userDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      } catch (rmErr) {
        cleanupErr = rmErr;
      }
    }
    if (cleanupErr !== undefined) throw cleanupErr;
  });
});
