/**
 * Behavioral mock-HTTP suite for StaticUiHost Direct-Store bootstrap (W1b):
 * - `/config.json` with `base_path` (e.g. `/imp`) + multi-store `stores[]` (`proxied: true`) without double-prefixing
 * - ZERO legacy monolith routes across boot, channel/node/task/agent reads, commit writes, SSE resync, and store switch
 * - `window.__IMP_STATIC_SHELL__` propagation to plugin `ImpClient` callers + non-secret `localStorage` persistence
 * - `401`/`403` auth probe & clean `<base_path>/pair` banner/link in `mountDirectStoreShell`
 * - Legacy fallback when `/config.json` is absent (404)
 */

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { registerHooks } from 'node:module';
import type { AddressInfo } from 'node:net';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && specifier.endsWith('.js') && context.parentURL) {
      const parentDir = dirname(fileURLToPath(context.parentURL));
      const rawPath = resolve(parentDir, specifier);
      if (!existsSync(rawPath)) {
        const tsPath = resolve(parentDir, `${specifier.slice(0, -3)}.ts`);
        if (existsSync(tsPath)) return { url: pathToFileURL(tsPath).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const { createImpClient } = await import('../../core/host/client.ts');
const { bootAutoStoreShell, getStaticShellContext, mountDirectStoreShell, setStaticShellContext } = await import('../direct_store_boot.ts');
const { parseStoreConfigJson } = await import('../store_http_client.ts');
const { tryBootStaticDirectStore } = await import('../shell_boot.ts');

const FORBIDDEN_LEGACY_ROUTES = [
  '/api/nodes',
  '/api/tasks',
  '/api/feed',
  '/api/reply',
  '/api/channels',
  '/api/settings',
  '/api/inbox',
  '/api/views',
  '/api/ops',
  '/api/mvp/plugins',
];

const servers: Server[] = [];
const origLocalStorage = (globalThis as { localStorage?: Storage }).localStorage;

afterEach(async () => {
  setStaticShellContext(null);
  if (origLocalStorage === undefined) {
    delete (globalThis as { localStorage?: Storage }).localStorage;
  } else {
    (globalThis as { localStorage?: Storage }).localStorage = origLocalStorage;
  }
  await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => {
    s.closeAllConnections?.();
    s.close(() => r());
  })));
});

interface ReqLog {
  readonly method: string;
  readonly url: string;
  readonly pathname: string;
  readonly auth: string | undefined;
  readonly lastEventId: string | undefined;
  readonly body: string;
}

async function startServer(
  handler: (req: IncomingMessage, res: ServerResponse, body: string, log: ReqLog) => void | Promise<void>,
): Promise<{ url: string; logs: ReqLog[] }> {
  const logs: ReqLog[] = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString('utf8');
      const rawUrl = req.url ?? '/';
      const parsed = new URL(rawUrl, 'http://127.0.0.1');
      const entry: ReqLog = {
        method: req.method ?? 'GET',
        url: rawUrl,
        pathname: parsed.pathname,
        auth: req.headers.authorization,
        lastEventId: req.headers['last-event-id'] as string | undefined,
        body,
      };
      logs.push(entry);
      void Promise.resolve(handler(req, res, body, entry)).catch((e) => {
        if (!res.headersSent) res.writeHead(500);
        res.end(String(e));
      });
    });
  });
  await new Promise<void>((resolveListen) => server.listen(0, '127.0.0.1', resolveListen));
  servers.push(server);
  const { port } = server.address() as AddressInfo;
  return { url: `http://127.0.0.1:${port}`, logs };
}

function sendJson(res: ServerResponse, status: number, body: unknown, hdrs: Record<string, string> = {}) {
  res.writeHead(status, { 'content-type': 'application/json', ...hdrs });
  res.end(JSON.stringify(body));
}

async function waitFor(pred: () => boolean, label: string, ms = 2500): Promise<void> {
  const end = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > end) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((r) => setTimeout(r, 10));
  }
}

function makeFakeStorage() {
  const data = new Map<string, string>();
  return {
    data,
    storage: {
      get length() { return data.size; },
      clear() { data.clear(); },
      getItem(k: string) { return data.get(k) ?? null; },
      key(i: number) { return [...data.keys()][i] ?? null; },
      removeItem(k: string) { data.delete(k); },
      setItem(k: string, v: string) { data.set(k, String(v)); },
    } as Storage,
  };
}

function makeFakeDom(basePath = '/imp') {
  class FakeElement {
    tagName: string;
    dataset: Record<string, string> = {};
    style: Record<string, string> = {};
    children: FakeElement[] = [];
    attrs = new Map<string, string>();
    listeners = new Map<string, Array<(ev: unknown) => void>>();
    textContent = '';
    value = '';
    type = '';
    placeholder = '';
    autocomplete = '';
    hidden = false;
    ownerDocument: FakeDocument;
    constructor(tag: string, doc: FakeDocument) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
    setAttribute(k: string, v: string) { this.attrs.set(k, v); }
    getAttribute(k: string) { return this.attrs.get(k) ?? null; }
    appendChild(c: FakeElement) { this.children.push(c); return c; }
    append(...cs: FakeElement[]) { this.children.push(...cs); }
    replaceChildren(...cs: FakeElement[]) { this.children = [...cs]; }
    addEventListener(type: string, fn: (ev: unknown) => void) {
      const list = this.listeners.get(type) ?? [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    dispatchEvent(type: string, extra: Record<string, unknown> = {}) {
      const ev = { type, preventDefault() {}, ...extra };
      for (const fn of this.listeners.get(type) ?? []) fn(ev);
    }
    findAll(pred: (el: FakeElement) => boolean): FakeElement[] {
      const out: FakeElement[] = [];
      const walk = (el: FakeElement) => { if (pred(el)) out.push(el); for (const c of el.children) walk(c); };
      walk(this);
      return out;
    }
    findOne(pred: (el: FakeElement) => boolean): FakeElement | null { return this.findAll(pred)[0] ?? null; }
  }
  class FakeDocument {
    root: FakeElement;
    constructor() { this.root = new FakeElement('div', this); }
    createElement(tag: string) { return new FakeElement(tag, this); }
    getElementById(id: string) { return id === 'imp-root' ? this.root : null; }
    querySelector(sel: string) {
      if (sel === 'meta[name="imp-static-shell"]') return { getAttribute: () => '1' };
      if (sel === 'meta[name="imp-base-path"]') return { getAttribute: () => basePath };
      return null;
    }
  }
  const doc = new FakeDocument();
  return { doc, root: doc.root };
}

function makeStoreHandler(storeId: string, label: string, requireAuth = { value: false }) {
  let sseHits = 0;
  let headSeq = 10;
  return async (req: IncomingMessage, res: ServerResponse, body: string, log: ReqLog, sub: string) => {
    if (requireAuth.value) {
      return sendJson(res, 401, { ok: false, code: 'E_UNAUTHORIZED', error: 'authentication required' });
    }
    if (sub === '/api/auth/status') {
      return sendJson(res, 200, { authenticated: true, principal: 'human:alice' });
    }
    if (sub === '/api/v1/table_revs') {
      return sendJson(res, 200, { revs: { store_members: 1, channel_acls: 1 } }, { etag: `W/"tr-${storeId}"` });
    }
    if (sub === '/api/v1/query') {
      const q = JSON.parse(body) as { op: string; query?: { tag?: string; root_id?: string } };
      const tag = q.query?.tag;
      if (tag === 'user_channel') {
        return sendJson(res, 200, {
          result: {
            items: [{ node: { id: `ch-${storeId}`, tags: ['user_channel'], owner: 'human:alice', body: { id: 'main', label: `${label} Main` }, version: 1, updated_at: 10 }, edges: [] }],
            exhausted: true,
          },
        });
      }
      if (tag === 'plugin_channel') return sendJson(res, 200, { result: { items: [], exhausted: true } });
      if (tag === 'message') {
        return sendJson(res, 200, {
          result: {
            items: [{ node: { id: `post-${storeId}`, tags: ['message', 'channel:main'], owner: 'human:alice', body: { body: `Hello from ${label}`, channel: 'main', created_at: 100 }, version: 1, updated_at: 100 }, edges: [] }],
            exhausted: true,
          },
        });
      }
      if (tag === 'task') {
        return sendJson(res, 200, {
          result: {
            items: [{ node: { id: `task-${storeId}`, tags: ['task'], owner: 'human:alice', body: { title: `${label} Task`, status: 'todo' }, version: 1, updated_at: 100 }, edges: [] }],
            exhausted: true,
          },
        });
      }
      if (tag === 'actor') {
        return sendJson(res, 200, {
          result: {
            items: [{ node: { id: `agent:${storeId}-bot`, tags: ['actor', 'agent'], owner: 'agent:bot', body: { display_name: `${label} Bot`, live_status: 'idle' }, version: 1, updated_at: 100 }, edges: [] }],
            exhausted: true,
          },
        });
      }
      if (tag === 'channel:main' || tag === 'feedback') {
        return sendJson(res, 200, {
          result: {
            items: tag === 'channel:main' ? [{ node: { id: `post-${storeId}`, tags: ['message', 'channel:main'], owner: 'human:alice', body: { body: `Hello from ${label}`, channel: 'main', created_at: 100 }, version: 1, updated_at: 100 }, edges: [] }] : [],
            exhausted: true,
          },
        });
      }
      if (q.op === 'tagged_page') {
        return sendJson(res, 200, { result: { items: [], exhausted: true } });
      }
      if (q.op === 'incoming_tree') {
        return sendJson(res, 200, { result: { items: [], has_more: false } });
      }
    }
    if (sub === '/api/v1/read') {
      const r = JSON.parse(body) as { op: string; read: { Node?: { id: string } } };
      return sendJson(res, 200, {
        result: {
          Node: { id: r.read.Node?.id ?? `post-${storeId}`, tags: ['message', 'channel:main'], owner: 'human:alice', body: { body: `Hello from ${label}` }, version: 1, updated_at: 100 },
        },
      });
    }
    if (sub === '/api/v1/commit') {
      headSeq += 1;
      const c = JSON.parse(body) as { client_op_id: string };
      return sendJson(res, 200, { head_seq: headSeq, client_op_id: c.client_op_id, nodes: [], table_rows: [] });
    }
    if (sub === '/api/v1/events') {
      sseHits += 1;
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      res.write(`event: hello\ndata: {"store_uid":"uid-${storeId}","schema_version":1,"head_seq":${headSeq},"events_floor_seq":1}\n\n`);
      if (sseHits === 1) {
        res.write(`id: ${headSeq + 1}\nevent: store_event\ndata: {"seq":${headSeq + 1},"kind":"node.put","actor":"human:alice","target":"post-${storeId}","payload":{"id":"post-${storeId}","tags":["message"],"owner":"human:alice","body":{"body":"Streamed ${label}"},"version":2},"created_at":110}\n\n`);
        res.end();
        return;
      }
      // Second SSE connection checks Last-Event-ID / resync recovery.
      res.write(`event: resync\ndata: {"reason":"gap_exceeded","store_uid":"uid-${storeId}","schema_version":1,"head_seq":${headSeq + 2},"events_floor_seq":${headSeq + 1}}\n\n`);
      req.on('close', () => { res.end(); });
      return;
    }
    sendJson(res, 404, { error: `unexpected ${log.method} ${sub}` });
  };
}

describe('W1b StaticUiHost Direct-Store /config.json & base_path boot', () => {
  it('(a) boots under /imp with multi-store /config.json, zero legacy routes, SSE resync, store switch & plugin propagation', async () => {
    const fakeLs = makeFakeStorage();
    (globalThis as { localStorage?: Storage }).localStorage = fakeLs.storage;

    const parsed = parseStoreConfigJson({
      base_path: '/imp',
      default_store: 'main',
      stores: [
        { id: 'main', url: '/imp/stores/main', proxied: true, label: 'Main' },
        { id: 'work', url: '/imp/stores/work', proxied: true, label: 'Work' },
      ],
    });
    assert.equal(parsed?.basePath, '/imp');
    assert.equal(parsed?.stores[0]?.proxied, true);

    const hMain = makeStoreHandler('main', 'Main');
    const hWork = makeStoreHandler('work', 'Work');
    const srv = await startServer(async (req, res, body, log) => {
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, {
          base_path: '/imp',
          default_store: 'main',
          stores: [
            { id: 'main', url: '/imp/stores/main', proxied: true, label: 'Main' },
            { id: 'work', url: '/imp/stores/work', proxied: true, label: 'Work' },
          ],
        });
      }
      if (log.pathname.startsWith('/imp/stores/main/')) {
        return hMain(req, res, body, log, log.pathname.slice('/imp/stores/main'.length));
      }
      if (log.pathname.startsWith('/imp/stores/work/')) {
        return hWork(req, res, body, log, log.pathname.slice('/imp/stores/work'.length));
      }
      sendJson(res, 404, { error: `unexpected path ${log.pathname}` });
    });

    const { doc, root } = makeFakeDom('/imp');
    const res = await bootAutoStoreShell({
      baseUrl: `${srv.url}/imp`,
      doc: doc as unknown as Document,
    });
    assert.equal(res.mode, 'direct');
    let unmount: (() => void) | null = null;
    try {
      assert.equal(res.basePath, '/imp');
      assert.equal(res.pairUrl, '/imp/pair');
      assert.equal(res.config.stores[0]?.url, `${srv.url}/imp/stores/main`);

      // StaticShellContext is propagated so mounted plugin ImpClient callers hit /imp/stores/main/api/v1/* automatically.
      const pluginClient = createImpClient({ baseUrl: `${srv.url}/imp`, readCoalescer: false });
      assert.equal(pluginClient.directStore, true);
      assert.equal(getStaticShellContext()?.activeStoreId, 'main');
      assert.equal(pluginClient.resolveUrl('/api/v1/query'), `${srv.url}/imp/stores/main/api/v1/query`);
      const pluginQuery = await pluginClient.json<{ result: { items: unknown[] } }>('/api/v1/query', {
        method: 'POST',
        body: JSON.stringify({ op: 'tagged_page', query: { tag: 'task', limit: 10 } }),
      });
      assert.equal(pluginQuery.result.items.length, 1);

      unmount = mountDirectStoreShell(root as unknown as HTMLElement, res, {
        doc: doc as unknown as Document,
        autoConnect: true,
      });
      await res.refreshActiveWorkspace();
      await waitFor(() => Boolean(root.findOne((el) => el.textContent.includes('Hello from Main'))), 'renders Main feed');

      // Commit write through /imp/stores/main/api/v1/commit.
      const commitRes = await res.commitReply({ body: 'Message on Main' });
      assert.equal(commitRes.ok, true);

      // Wait for SSE reconnect & resync on main.
      await waitFor(
        () => srv.logs.filter((l) => l.pathname === '/imp/stores/main/api/v1/events').length >= 2,
        'SSE reconnects with Last-Event-ID',
      );
      const sseReqs = srv.logs.filter((l) => l.pathname === '/imp/stores/main/api/v1/events');
      assert.equal(sseReqs[1]?.lastEventId, '11');

      // Switch store to "work": updates StaticShellContext, persists only non-secret activeStoreId, zero double-prefixing.
      await res.switchStore('work');
      assert.equal(getStaticShellContext()?.activeStoreId, 'work');
      assert.equal(getStaticShellContext()?.storeBaseUrl, `${srv.url}/imp/stores/work`);
      assert.equal(pluginClient.resolveUrl('/api/v1/query'), `${srv.url}/imp/stores/work/api/v1/query`);
      assert.equal(fakeLs.data.get('imp.shell.v1:/imp:activeStoreId'), 'work');
      assert.equal([...fakeLs.data.values()].some((v) => v.includes('Bearer') || v.includes('token')), false);

      await res.refreshActiveWorkspace();
      await waitFor(() => Boolean(root.findOne((el) => el.textContent.includes('Hello from Work'))), 'renders Work feed');
    } finally {
      unmount?.();
      res.close();
    }

    // Reloading restores persisted activeStoreId ('work') without storing any secrets.
    const res2 = await bootAutoStoreShell({
      baseUrl: `${srv.url}/imp`,
      doc: doc as unknown as Document,
    });
    assert.equal(res2.mode, 'direct');
    assert.equal(res2.getState().activeStoreId, 'work');
    res2.close();

    // Assert ZERO double-prefixed paths and ZERO legacy monolith routes!
    assert.equal(srv.logs.some((l) => l.pathname.includes('/imp/imp/')), false);
    for (const l of srv.logs) {
      for (const bad of FORBIDDEN_LEGACY_ROUTES) {
        assert.equal(l.pathname.startsWith(bad) || l.pathname.startsWith(`/imp${bad}`), false, `forbidden legacy route ${l.pathname}`);
      }
      assert.equal(l.pathname === '/imp/api/events' || l.pathname === '/imp/api/read' || l.pathname === '/imp/api/commit', false);
    }
  });

  it('(b) 401/403 auth probe surfaces clean <base_path>/pair link & auth banner in mountDirectStoreShell', async () => {
    const authFail = { value: true };
    const hMain = makeStoreHandler('main', 'Main', authFail);
    const srv = await startServer(async (req, res, body, log) => {
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, {
          base_path: '/imp',
          stores: [{ id: 'main', url: '/stores/main', proxied: true }],
        });
      }
      if (log.pathname.startsWith('/imp/stores/main/')) {
        return hMain(req, res, body, log, log.pathname.slice('/imp/stores/main'.length));
      }
      sendJson(res, 404, {});
    });

    const { doc, root } = makeFakeDom('/imp');
    const res = await bootAutoStoreShell({
      baseUrl: `${srv.url}/imp`,
      doc: doc as unknown as Document,
    });
    assert.equal(res.mode, 'direct');
    const unmount = mountDirectStoreShell(root as unknown as HTMLElement, res, {
      doc: doc as unknown as Document,
      autoConnect: false,
    });

    const probe = await res.probeAuth('main');
    assert.equal(probe.authenticated, false);
    await waitFor(() => {
      const authBox = root.findOne((el) => el.dataset['impAuthRequired'] === '1');
      return Boolean(authBox && !authBox.hidden);
    }, 'auth banner shown');

    const pairLink = root.findOne((el) => el.dataset['impPairLink'] === '1');
    assert.ok(pairLink);
    assert.equal(pairLink.getAttribute('href'), '/imp/pair');

    unmount();
    res.close();

    // P2-2d: 403 auth failure triggers authRequired:true, while 403 E_PERMISSION_DENIED throws instead of falsely de-authenticating.
    const srv403 = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/imp/stores/main/api/auth/status') {
        return sendJson(res, 404, {});
      }
      if (log.pathname === '/imp/stores/main/api/v1/table_revs') {
        return sendJson(res, 403, { ok: false, error: 'auth token expired' });
      }
      if (log.pathname === '/imp/stores/perm/api/auth/status') {
        return sendJson(res, 403, { ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' });
      }
      sendJson(res, 404, {});
    });
    const res403 = await bootAutoStoreShell({
      baseUrl: `${srv403.url}/imp`,
      doc: doc as unknown as Document,
      config: {
        basePath: '/imp',
        stores: [
          { id: 'main', url: '/stores/main', proxied: true },
          { id: 'perm', url: '/stores/perm', proxied: true },
        ],
      },
    });
    assert.equal(res403.mode, 'direct');
    try {
      const p403 = await res403.probeAuth('main');
      assert.equal(p403.authenticated, false);
      await assert.rejects(() => res403.probeAuth('perm'));
    } finally {
      res403.close();
    }
  });

  it('(b2) validates base_path strictly against open redirects and honors <meta name="imp-base-path"> when baseUrl is omitted', async () => {
    assert.throws(() => parseStoreConfigJson({ base_path: '//evil.example', stores: [{ id: 'main', url: '/stores/main' }] }));
    assert.throws(() => parseStoreConfigJson({ basePath: '/imp/../evil', stores: [{ id: 'main', url: '/stores/main' }] }));
    const parsed = parseStoreConfigJson({ active_store_id: 'work', stores: [{ id: 'main', url: '/stores/main' }, { id: 'work', url: '/stores/work' }] });
    assert.equal(parsed?.activeStoreId, 'work');

    const srv = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, { base_path: '/imp', stores: [{ id: 'main', url: '/stores/main', proxied: true }] });
      }
      sendJson(res, 404, {});
    });
    const { doc } = makeFakeDom('/imp');
    const seenUrls: string[] = [];
    const customFetch = ((input: RequestInfo | URL, init?: RequestInit) => {
      const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      seenUrls.push(raw);
      const target = raw.startsWith('/') ? `${srv.url}${raw}` : raw;
      return fetch(target, init);
    }) as typeof fetch;

    await assert.rejects(() =>
      bootAutoStoreShell({
        doc: doc as unknown as Document,
        config: { basePath: '//evil.example', stores: [{ id: 'main', url: '/stores/main' }] },
      }),
    );

    const res = await bootAutoStoreShell({
      doc: doc as unknown as Document,
      fetch: customFetch,
    });
    assert.equal(res.mode, 'direct');
    try {
      assert.equal(seenUrls.some((u) => u === '/imp/config.json'), true);
      assert.equal(res.basePath, '/imp');
      assert.equal(res.pairUrl, '/imp/pair');
    } finally {
      res.close();
    }
  });

  it('(c) legacy monolith mode without /config.json falls back cleanly to legacy StoreTransport', async () => {
    const srv = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/config.json') return void (res.writeHead(404), res.end());
      if (log.pathname === '/api/read') {
        return sendJson(res, 200, { Node: { id: 'n-1', tags: [], owner: '', body: { text: 'ok' }, version: 1, updated_at: 1 } });
      }
      sendJson(res, 404, {});
    });
    const res = await bootAutoStoreShell({
      baseUrl: srv.url,
      legacy: { baseUrl: srv.url, useSharedWorker: false },
    });
    assert.equal(res.mode, 'legacy');
    try {
      assert.equal(res.config, null);
      const ac = new AbortController();
      const r = await res.transport.read('default', { kind: 'node', id: 'n-1' }, ac.signal);
      assert.equal(r.node?.id, 'n-1');
    } finally {
      res.close();
    }

    // P1-4: tryBootStaticDirectStore pre-probes /config.json before downloading direct_store_boot.js.
    const cfg404 = await tryBootStaticDirectStore({
      root: null,
      baseUrl: srv.url,
      fetch: ((u: RequestInfo | URL) => fetch(typeof u === 'string' && u.startsWith('/') ? `${srv.url}${u}` : u)) as typeof fetch,
    });
    assert.equal(cfg404, false);
  });
});
