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
const {
  bootAutoStoreShell,
  getStaticShellContext,
  mountDirectStoreShell,
  parseStoreConfigJson: parseBootStoreConfigJson,
  setStaticShellContext,
} = await import('../direct_store_boot.ts');
const { parseStoreConfigJson } = await import('../store_http_client.ts');
const { bootStaticShell, tryBootStaticDirectStore } = await import('../shell_boot.ts');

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
    const badConfigs: readonly unknown[] = [
      null,
      [],
      {},
      { base_path: 42, stores: [{ id: 'main', url: '/stores/main' }] },
      { base_path: '//evil.example', stores: [{ id: 'main', url: '/stores/main' }] },
      { basePath: '/imp/../evil', stores: [{ id: 'main', url: '/stores/main' }] },
      { basePath: '/imp/%2e%2e/evil', stores: [{ id: 'main', url: '/stores/main' }] },
      { basePath: 'imp', stores: [{ id: 'main', url: '/stores/main' }] },
      { basePath: '/imp?q=1', stores: [{ id: 'main', url: '/stores/main' }] },
      { basePath: '/imp\n/x', stores: [{ id: 'main', url: '/stores/main' }] },
      { stores: [null] },
      { stores: [{ id: 'BadId', url: 'https://example.com' }] },
      { stores: [{ id: 'a', url: 'https://a.example.com' }, { id: 'a', url: 'https://b.example.com' }] },
      { stores: [{ id: 's1', url: 'javascript:alert(1)' }] },
      { stores: [{ id: 's1', url: 'file:///etc/passwd' }] },
      { stores: [{ id: 's1', url: 'https://user:pass@example.com' }] },
      { stores: [{ id: 's1', url: 'https://example.com?q=1' }] },
      { stores: [{ id: 's1', url: 'https://example.com#frag' }] },
      { stores: [{ id: 's1', url: '/stores/../secret' }] },
      { stores: [{ id: 's1', url: '/api/v1' }] },
    ];
    for (const bad of badConfigs) {
      let refMsg = '';
      assert.throws(() => parseStoreConfigJson(bad), (err: unknown) => {
        refMsg = err instanceof Error ? err.message : String(err);
        return true;
      });
      assert.throws(() => parseBootStoreConfigJson(bad), { message: refMsg });
    }
    const validConfigs: readonly unknown[] = [
      { stores: [] },
      { active_store_id: 'work', stores: [{ id: 'main', url: '/stores/main' }, { id: 'work', url: '/stores/work' }] },
      { base_path: '/imp/', default_store: 'main', stores: [{ id: 'main', url: 'https://store.example.com/', label: ' Main ', proxied: true }] },
      { activeStoreId: 'missing', default_store: 'primary', stores: [{ id: 'primary', url: '/stores/primary/' }] },
    ];
    for (const ok of validConfigs) {
      assert.deepEqual(parseBootStoreConfigJson(ok), parseStoreConfigJson(ok));
    }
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

describe('shell_boot full Workbench direct-store boot & edge cases', () => {
  function makeBootHarness(opts: {
    readonly metas?: Readonly<Record<string, string>>;
    readonly rootDataset?: Readonly<Record<string, string>>;
    readonly origin: string;
    readonly online?: boolean;
    readonly localStorage?: Storage;
    readonly sessionStorage?: Storage;
    readonly nativeWarm?: boolean;
    readonly inlineManifest?: {
      readonly text: string;
      readonly tagName?: string;
      readonly type?: string;
    };
  }) {
    const metas = opts.metas ?? {};
    const appendedLinks: Array<{ rel: string; href: string; dataset: Record<string, string> }> = [];
    const replacedUrls: string[] = [];
    const nativeStates: unknown[] = [];

    class BootEl {
      tagName: string;
      dataset: Record<string, string> = {};
      style: Record<string, string> = {};
      children: BootEl[] = [];
      attrs = new Map<string, string>();
      listeners = new Map<string, Array<(ev: unknown) => void>>();
      textContent = '';
      value = '';
      type = '';
      rel = '';
      href = '';
      placeholder = '';
      autocomplete = '';
      hidden = false;
      sheet: { cssRules: unknown[] } | null = null;
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      ownerDocument: BootDoc;
      constructor(tag: string, doc: BootDoc) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      setAttribute(k: string, v: string) { this.attrs.set(k, v); }
      getAttribute(k: string) { return this.attrs.get(k) ?? null; }
      appendChild(c: BootEl) {
        this.children.push(c);
        if (this.tagName === 'HEAD' && c.tagName === 'LINK') {
          appendedLinks.push({ rel: c.rel, href: c.href, dataset: c.dataset });
          c.sheet = { cssRules: [{}] };
          queueMicrotask(() => c.onload?.());
        }
        return c;
      }
      append(...cs: BootEl[]) { this.children.push(...cs); }
      replaceChildren(...cs: BootEl[]) { this.children = [...cs]; }
      remove() {}
      addEventListener(type: string, fn: (ev: unknown) => void) {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      dispatchEvent(type: string, extra: Record<string, unknown> = {}) {
        const ev = { type, preventDefault() {}, ...extra };
        for (const fn of this.listeners.get(type) ?? []) fn(ev);
      }
      findAll(pred: (el: BootEl) => boolean): BootEl[] {
        const out: BootEl[] = [];
        const walk = (el: BootEl) => {
          if (pred(el)) out.push(el);
          for (const c of el.children) walk(c);
        };
        walk(this);
        return out;
      }
      findOne(pred: (el: BootEl) => boolean): BootEl | null { return this.findAll(pred)[0] ?? null; }
    }

    class BootDoc {
      root: BootEl;
      head: BootEl;
      inlineManifestEl: BootEl | null = null;
      readyState = 'complete';
      constructor() {
        this.root = new BootEl('div', this);
        this.head = new BootEl('head', this);
        if (opts.rootDataset) Object.assign(this.root.dataset, opts.rootDataset);
        if (opts.inlineManifest) {
          const el = new BootEl(opts.inlineManifest.tagName ?? 'script', this);
          el.type = opts.inlineManifest.type ?? 'application/json';
          el.setAttribute('type', el.type);
          el.textContent = opts.inlineManifest.text;
          this.inlineManifestEl = el;
        }
      }
      createElement(tag: string) { return new BootEl(tag, this); }
      getElementById(id: string) {
        if (id === 'imp-root') return this.root;
        if (id === 'imp-mvp-plugins') return this.inlineManifestEl;
        return null;
      }
      querySelector(sel: string) {
        const m = /^meta\[name="([^"]+)"\]$/.exec(sel);
        if (m) {
          const val = metas[m[1]!];
          return val !== undefined ? { getAttribute: () => val } : null;
        }
        return null;
      }
    }

    const doc = new BootDoc();
    const win: Record<string, unknown> = {};
    win['top'] = win;
    if (opts.nativeWarm) {
      win['ImpHost'] = {
        bridgeVersion: 1,
        capabilities: { has: (k: string) => k === 'offline.shell_warm_v1' },
        offline: { reportShellState: (s: unknown) => { nativeStates.push(s); } },
      };
    }
    const loc = {
      origin: opts.origin,
      replace: (u: string) => { replacedUrls.push(u); },
      reload: () => { replacedUrls.push('__reload__'); },
    };
    const nav = { onLine: opts.online !== false };
    return {
      doc,
      root: doc.root,
      win,
      loc,
      nav,
      appendedLinks,
      replacedUrls,
      nativeStates,
      localStorage: opts.localStorage ?? makeFakeStorage().storage,
      sessionStorage: opts.sessionStorage ?? makeFakeStorage().storage,
    };
  }

  afterEach(() => {
    delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  });

  it('(d) isStaticUi + stores[] + workbench bootUrl boots full Workbench with direct-store context, no [data-imp-direct-shell], and StaticUiHost-local endpoints intact', async () => {
    const hMain = makeStoreHandler('main', 'Main');
    const wbHash = '1111222233334444';
    const wbBootUrl = `/imp/plugin-assets/workbench/${wbHash}/ui/dist/boot.js`;
    const wbCssUrl = `/imp/plugin-assets/workbench/${wbHash}/ui/dist/bundle.css`;
    let inFlight = 0;
    let maxInFlight = 0;
    let releaseBarrier: (() => void) | null = null;
    let barrierTimer: ReturnType<typeof setTimeout> | null = null;
    let barrier: Promise<void> | null = null;
    const srv = await startServer(async (req, res, body, log) => {
      if (log.pathname === '/imp/config.json' || log.pathname === '/imp/api/mvp/plugins') {
        inFlight += 1;
        if (inFlight > maxInFlight) maxInFlight = inFlight;
        if (!barrier) {
          barrier = new Promise<void>((resolveBarrier) => {
            releaseBarrier = () => {
              if (barrierTimer !== null) {
                clearTimeout(barrierTimer);
                barrierTimer = null;
              }
              barrier = null;
              releaseBarrier = null;
              resolveBarrier();
            };
            barrierTimer = setTimeout(() => releaseBarrier?.(), 1_000);
          });
        }
        const waitBarrier = barrier;
        if (inFlight >= 2) releaseBarrier?.();
        await waitBarrier;
        inFlight -= 1;
      }
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, {
          base_path: '/imp',
          default_store: 'main',
          stores: [{ id: 'main', url: '/imp/stores/main', proxied: true, label: 'Main' }],
        });
      }
      if (log.pathname === '/imp/api/mvp/plugins') {
        return sendJson(res, 200, {
          ui_version: 'v-static-1',
          asset_manifest_hash: 'aaaa1111bbbb2222',
          enabled: [
            {
              name: 'workbench',
              bootUrl: wbBootUrl,
              styleBundleUrl: wbCssUrl,
            },
          ],
          disabled: [],
        });
      }
      if (log.pathname === '/imp/api/version') {
        return sendJson(res, 200, { ui_version: 'v-static-1', asset_manifest_hash: 'aaaa1111bbbb2222' });
      }
      if (log.pathname === '/imp/api/frame') {
        return sendJson(res, 200, { cap: 'cap-1' });
      }
      if (log.pathname.startsWith('/imp/stores/main/')) {
        return hMain(req, res, body, log, log.pathname.slice('/imp/stores/main'.length));
      }
      sendJson(res, 404, { error: `unexpected ${log.pathname}` });
    });

    const h = makeBootHarness({
      origin: srv.url,
      metas: {
        'imp-static-shell': '1',
        'imp-base-path': '/imp',
        'imp-asset-manifest': 'aaaa1111bbbb2222',
        // Omit imp-ui-build-id (as in standalone impromptu_ui.rs shell) to verify manifestMatchesShell compatibility.
      },
    });
    const hostFetch: typeof fetch = (input, init) => {
      const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      return fetch(raw.startsWith('/') ? `${srv.url}${raw}` : raw, init);
    };

    const importedUrls: string[] = [];
    let ctxAtImport: ReturnType<typeof getStaticShellContext> = null;
    let directCfgAtImport: unknown = undefined;
    let bootPluginsAtImport: unknown = undefined;
    let disposeDirect: (() => void) | null = null;
    try {
      await bootStaticShell({
        doc: h.doc as unknown as Document,
        win: h.win,
        loc: h.loc,
        nav: h.nav,
        localStorage: h.localStorage,
        sessionStorage: h.sessionStorage,
        fetch: hostFetch,
        onDirectBooted: (fn) => { disposeDirect = fn; },
        importModule: async (url: string) => {
          importedUrls.push(url);
          ctxAtImport = getStaticShellContext();
          directCfgAtImport = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
          bootPluginsAtImport = h.win['__impBootPlugins'];
        },
      });

      assert.deepEqual(importedUrls, [wbBootUrl]);
      assert.ok(ctxAtImport, 'StaticShellContext must be populated before import(bootUrl)');
      assert.equal(ctxAtImport!.activeStoreId, 'main');
      assert.equal(ctxAtImport!.basePath, '/imp');
      assert.equal(ctxAtImport!.storeBaseUrl, '/imp/stores/main');
      assert.ok(getStaticShellContext(), 'StaticShellContext must remain live after boot (not wiped by res.close())');
      assert.ok(bootPluginsAtImport && typeof bootPluginsAtImport === 'object', '__impBootPlugins must be set before import(bootUrl)');
      assert.equal(h.appendedLinks.some((l) => l.href === wbCssUrl), true, 'workbench CSS must be loaded before import');
      assert.equal(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null, 'must NOT mount barebones mountDirectStoreShell when Workbench bootUrl exists');
      assert.equal(h.replacedUrls.length, 0);

      // Verify __impDirectStoreConfig has normalized /stores/<id> URLs (compatible with workbench direct_store.ts without double-prefixing).
      const dsCfg = directCfgAtImport as { stores?: Array<{ id?: string; url?: string }>; activeStoreId?: string } | undefined;
      assert.ok(dsCfg && Array.isArray(dsCfg.stores), '__impDirectStoreConfig must be populated before import(bootUrl)');
      assert.equal(dsCfg.activeStoreId, 'main');
      assert.deepEqual(dsCfg.stores, [{ id: 'main', url: '/stores/main', label: 'Main' }]);

      // Verify parallel probe (/config.json + /api/mvp/plugins), no duplicate fetches, and zero premature SSE streams.
      assert.equal(maxInFlight, 2, '/config.json and /api/mvp/plugins must run in parallel when isStaticUi');
      assert.equal(srv.logs.filter((l) => l.pathname === '/imp/config.json').length, 1);
      assert.equal(srv.logs.filter((l) => l.pathname === '/imp/api/mvp/plugins').length, 1);
      assert.equal(srv.logs.filter((l) => l.pathname.endsWith('/api/v1/events')).length, 0);

      // Verify wrapDirectStoreClient keeps StaticUiHost-local endpoints on StaticUiHost while routing /api/v1/* to the active store.
      const pluginClient = createImpClient({ baseUrl: '/imp', readCoalescer: false, fetch: hostFetch });
      assert.equal(pluginClient.resolveUrl('/api/mvp/plugins'), '/imp/api/mvp/plugins');
      assert.equal(pluginClient.resolveUrl('/api/version'), '/imp/api/version');
      assert.equal(pluginClient.resolveUrl('/api/frame'), '/imp/api/frame');
      assert.equal(pluginClient.resolveUrl(`/plugin-assets/workbench/${wbHash}/ui/dist/boot.js`), `/imp/plugin-assets/workbench/${wbHash}/ui/dist/boot.js`);
      assert.equal(pluginClient.resolveUrl('/api/v1/query'), '/imp/stores/main/api/v1/query');
      const verRes = await pluginClient.json<{ ui_version: string }>('/api/version');
      assert.equal(verRes.ui_version, 'v-static-1');
      const frameRes = await pluginClient.json<{ cap: string }>('/api/frame');
      assert.equal(frameRes.cap, 'cap-1');
      const queryRes = await pluginClient.json<{ result: { items: unknown[] } }>('/api/v1/query', {
        method: 'POST',
        body: JSON.stringify({ op: 'tagged_page', query: { tag: 'task', limit: 10 } }),
      });
      assert.equal(queryRes.result.items.length, 1);
    } finally {
      disposeDirect?.();
    }

    // Also verify data-imp-static-ui="1" + explicit imp-ui-build-id + imp-asset-manifest boots full Workbench cleanly.
    const hAttr = makeBootHarness({
      origin: srv.url,
      rootDataset: { impStaticUi: '1' },
      metas: {
        'imp-base-path': '/imp',
        'imp-ui-build-id': 'v-static-1',
        'imp-asset-manifest': 'aaaa1111bbbb2222',
      },
    });
    const attrImported: string[] = [];
    let disposeAttr: (() => void) | null = null;
    try {
      await bootStaticShell({
        doc: hAttr.doc as unknown as Document,
        win: hAttr.win,
        loc: hAttr.loc,
        nav: hAttr.nav,
        localStorage: hAttr.localStorage,
        sessionStorage: hAttr.sessionStorage,
        fetch: hostFetch,
        onDirectBooted: (fn) => { disposeAttr = fn; },
        importModule: async (url: string) => { attrImported.push(url); },
      });
      assert.deepEqual(attrImported, [wbBootUrl]);
      assert.equal(getStaticShellContext()?.activeStoreId, 'main');
      assert.equal(hAttr.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null);
    } finally {
      disposeAttr?.();
    }
  });

  it('(e) store-only host (/api/mvp/plugins 404 or 200 without bootUrl) mounts mountDirectStoreShell reusing booted handle & preserves /pair banner', async () => {
    for (const mode of ['404', 'empty-200'] as const) {
      const authFail = { value: true };
      const hMain = makeStoreHandler('main', 'Main', authFail);
      const srv = await startServer(async (req, res, body, log) => {
        if (log.pathname === '/imp/config.json') {
          return sendJson(res, 200, {
            base_path: '/imp',
            stores: [{ id: 'main', url: '/imp/stores/main', proxied: true }],
          });
        }
        if (log.pathname === '/imp/api/mvp/plugins') {
          if (mode === '404') return sendJson(res, 404, { error: 'not found' });
          return sendJson(res, 200, {
            ui_version: 'v-static-1',
            asset_manifest_hash: 'aaaa1111bbbb2222',
            enabled: [],
            disabled: [],
          });
        }
        if (log.pathname.startsWith('/imp/stores/main/')) {
          return hMain(req, res, body, log, log.pathname.slice('/imp/stores/main'.length));
        }
        sendJson(res, 404, {});
      });

      const h = makeBootHarness({
        origin: srv.url,
        metas: {
          'imp-static-shell': '1',
          'imp-base-path': '/imp',
          'imp-ui-build-id': 'v-static-1',
          'imp-asset-manifest': 'aaaa1111bbbb2222',
        },
      });
      const hostFetch: typeof fetch = (input, init) => {
        const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        return fetch(raw.startsWith('/') ? `${srv.url}${raw}` : raw, init);
      };
      let disposeDirect: (() => void) | null = null;
      try {
        await bootStaticShell({
          doc: h.doc as unknown as Document,
          win: h.win,
          loc: h.loc,
          nav: h.nav,
          localStorage: h.localStorage,
          sessionStorage: h.sessionStorage,
          fetch: hostFetch,
          loadDirectBoot: () => import('../direct_store_boot.ts') as unknown as Promise<typeof import('../direct_store_boot.js')>,
          onDirectBooted: (fn) => { disposeDirect = fn; },
          importModule: async () => { throw new Error('should not import workbench'); },
        });

        assert.ok(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), `expected mountDirectStoreShell for ${mode}`);
        await waitFor(() => {
          const authBox = h.root.findOne((el) => el.dataset['impAuthRequired'] === '1');
          return Boolean(authBox && !authBox.hidden);
        }, `auth banner shown for ${mode}`);
        const pairLink = h.root.findOne((el) => el.dataset['impPairLink'] === '1');
        assert.equal(pairLink?.getAttribute('href'), '/imp/pair');
        // Booted handle reused: /config.json fetched exactly once.
        assert.equal(srv.logs.filter((l) => l.pathname === '/imp/config.json').length, 1);
      } finally {
        disposeDirect?.();
      }
    }
  });

  it('(f) import(bootUrl) failure renders failCard(import_failed) + logs console.error instead of hiding behind mountDirectStoreShell', async () => {
    const wbBootUrl = '/plugin-assets/workbench/1111222233334444/ui/dist/boot.js';
    const srv = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/config.json') {
        return sendJson(res, 200, { stores: [{ id: 'main', url: '/stores/main', proxied: true }] });
      }
      if (log.pathname === '/api/mvp/plugins') {
        return sendJson(res, 200, {
          ui_version: 'v1',
          asset_manifest_hash: 'h1',
          enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
        });
      }
      sendJson(res, 404, {});
    });

    const h = makeBootHarness({
      origin: srv.url,
      metas: { 'imp-static-shell': '1', 'imp-ui-build-id': 'v1', 'imp-asset-manifest': 'h1' },
    });
    const hostFetch: typeof fetch = (input, init) => {
      const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      return fetch(raw.startsWith('/') ? `${srv.url}${raw}` : raw, init);
    };
    const logged: unknown[][] = [];
    const origErr = console.error;
    console.error = (...args: unknown[]) => { logged.push(args); };
    let disposeDirect: (() => void) | null = null;
    try {
      await bootStaticShell({
        doc: h.doc as unknown as Document,
        win: h.win,
        loc: h.loc,
        nav: h.nav,
        localStorage: h.localStorage,
        sessionStorage: h.sessionStorage,
        fetch: hostFetch,
        loadDirectBoot: () => import('../direct_store_boot.ts') as unknown as Promise<typeof import('../direct_store_boot.js')>,
        onDirectBooted: (fn) => { disposeDirect = fn; },
        importModule: async () => { throw new Error('boom-import'); },
      });
      const failBox = h.root.findOne((el) => el.dataset['impOfflineShell'] === '1');
      assert.ok(failBox, 'expected failCard on import failure');
      assert.equal(failBox!.dataset['impOfflineReason'], 'import_failed');
      assert.equal(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null);
      assert.equal(logged.length >= 1, true, 'expected console.error log on import_failed');
      assert.equal(getStaticShellContext(), null, 'import_failed must dispose StaticShellContext');
      assert.equal((globalThis as Record<string, unknown>)['__impDirectStoreConfig'], undefined, 'import_failed must clear __impDirectStoreConfig');
    } finally {
      console.error = origErr;
      disposeDirect?.();
    }
  });

  it('(g) isStaticUi + /api/mvp/plugins 401/403 or version mismatch renders failCard / reloads without leaking context or falling back to debug shell', async () => {
    for (const status of [401, 403] as const) {
      const srv = await startServer((_req, res, _body, log) => {
        if (log.pathname === '/imp/config.json') {
          return sendJson(res, 200, { base_path: '/imp', stores: [{ id: 'main', url: '/imp/stores/main', proxied: true }] });
        }
        if (log.pathname === '/imp/api/mvp/plugins') {
          return sendJson(res, status, { error: 'forbidden' });
        }
        sendJson(res, 404, {});
      });

      const h = makeBootHarness({
        origin: srv.url,
        metas: { 'imp-static-shell': '1', 'imp-base-path': '/imp' },
      });
      const hostFetch: typeof fetch = (input, init) => {
        const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        return fetch(raw.startsWith('/') ? `${srv.url}${raw}` : raw, init);
      };
      let disposeDirect: (() => void) | null = null;
      try {
        await bootStaticShell({
          doc: h.doc as unknown as Document,
          win: h.win,
          loc: h.loc,
          nav: h.nav,
          localStorage: h.localStorage,
          sessionStorage: h.sessionStorage,
          fetch: hostFetch,
          loadDirectBoot: () => import('../direct_store_boot.ts') as unknown as Promise<typeof import('../direct_store_boot.js')>,
          onDirectBooted: (fn) => { disposeDirect = fn; },
          importModule: async () => { throw new Error('should not import'); },
        });
        assert.equal(h.replacedUrls.length, 0, `must NOT loop location.replace on isStaticUi HTTP ${status}`);
        const failBox = h.root.findOne((el) => el.dataset['impOfflineShell'] === '1');
        assert.ok(failBox, `expected failCard on isStaticUi HTTP ${status}`);
        assert.equal(failBox!.dataset['impOfflineReason'], status === 403 ? 'manifest_forbidden' : 'no_session');
        assert.equal(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null);
        await new Promise((r) => setTimeout(r, 0));
        assert.equal(getStaticShellContext(), null, 'cancelled direct-store init must not leak StaticShellContext');
        assert.equal((globalThis as Record<string, unknown>)['__impDirectStoreConfig'], undefined, 'cancelled direct-store init must not leak __impDirectStoreConfig');
      } finally {
        disposeDirect?.();
      }
    }

    // Repeated version mismatch (reload guard already tripped) renders version_mismatch failCard rather than debug shell.
    const srvMm = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, { base_path: '/imp', stores: [{ id: 'main', url: '/imp/stores/main', proxied: true }] });
      }
      if (log.pathname === '/imp/api/mvp/plugins') {
        return sendJson(res, 200, {
          ui_version: 'v-new',
          asset_manifest_hash: 'h-new',
          enabled: [{ name: 'workbench', bootUrl: '/imp/plugin-assets/workbench/1111222233334444/ui/dist/boot.js' }],
        });
      }
      sendJson(res, 404, {});
    });
    const ssMm = makeFakeStorage();
    ssMm.storage.setItem('imp.wb.v2:default:shellReload', 'v-new');
    const hMm = makeBootHarness({
      origin: srvMm.url,
      sessionStorage: ssMm.storage,
      metas: {
        'imp-static-shell': '1',
        'imp-base-path': '/imp',
        'imp-ui-build-id': 'v-old',
        'imp-asset-manifest': 'h-old',
      },
    });
    await bootStaticShell({
      doc: hMm.doc as unknown as Document,
      win: hMm.win,
      loc: hMm.loc,
      nav: hMm.nav,
      localStorage: hMm.localStorage,
      sessionStorage: hMm.sessionStorage,
      fetch: ((input: RequestInfo | URL, init?: RequestInit) => {
        const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        return fetch(raw.startsWith('/') ? `${srvMm.url}${raw}` : raw, init);
      }) as typeof fetch,
      loadDirectBoot: () => import('../direct_store_boot.ts') as unknown as Promise<typeof import('../direct_store_boot.js')>,
      importModule: async () => { throw new Error('should not import mismatched bootUrl'); },
    });
    assert.equal(hMm.replacedUrls.length, 0);
    assert.equal(hMm.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null);
    assert.equal(hMm.root.findOne((el) => el.dataset['impOfflineShell'] === '1')?.dataset['impOfflineReason'], 'version_mismatch');
    assert.equal(getStaticShellContext(), null);
  });

  it('(h) legacy /shell.html (imp-instance-id + stores:[]), offline, and native-warm keep existing behavior', async () => {
    // 1. Legacy instance-bound /shell.html with {"stores":[]} boots Workbench normally and does not populate StaticShellContext.
    const wbBootUrl = '/plugin-assets/workbench/1111222233334444/ui/dist/boot.js';
    const srv = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/config.json') return sendJson(res, 200, { stores: [] });
      if (log.pathname === '/api/mvp/plugins') {
        return sendJson(res, 200, {
          ui_version: 'v-leg',
          asset_manifest_hash: 'h-leg',
          enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
        });
      }
      sendJson(res, 404, {});
    });
    const hostFetch: typeof fetch = (input, init) => {
      const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      return fetch(raw.startsWith('/') ? `${srv.url}${raw}` : raw, init);
    };
    const hLeg = makeBootHarness({
      origin: srv.url,
      metas: {
        'imp-static-shell': '1',
        'imp-instance-id': 'inst-7700',
        'imp-ui-build-id': 'v-leg',
        'imp-asset-manifest': 'h-leg',
      },
    });
    const importedLeg: string[] = [];
    await bootStaticShell({
      doc: hLeg.doc as unknown as Document,
      win: hLeg.win,
      loc: hLeg.loc,
      nav: hLeg.nav,
      localStorage: hLeg.localStorage,
      sessionStorage: hLeg.sessionStorage,
      fetch: hostFetch,
      importModule: async (u: string) => { importedLeg.push(u); },
    });
    assert.deepEqual(importedLeg, [wbBootUrl]);
    assert.equal(getStaticShellContext(), null);
    assert.equal((globalThis as Record<string, unknown>)['__impDirectStoreConfig'], undefined);

    // 2. Offline + native-warm with cached session bootUrl imports directly without network fetch.
    const lsOff = makeFakeStorage();
    lsOff.storage.setItem('imp.wb.v2:inst-warm:session', JSON.stringify({
      uiVersion: 'v-warm',
      bootUrl: wbBootUrl,
    }));
    const hWarm = makeBootHarness({
      origin: srv.url,
      online: false,
      nativeWarm: true,
      localStorage: lsOff.storage,
      metas: {
        'imp-static-shell': '1',
        'imp-instance-id': 'inst-warm',
        'imp-ui-build-id': 'v-warm',
        'imp-asset-manifest': 'h-warm',
      },
    });
    const importedWarm: string[] = [];
    let fetchHits = 0;
    await bootStaticShell({
      doc: hWarm.doc as unknown as Document,
      win: hWarm.win,
      loc: hWarm.loc,
      nav: hWarm.nav,
      localStorage: hWarm.localStorage,
      sessionStorage: hWarm.sessionStorage,
      fetch: (async () => { fetchHits += 1; throw new Error('offline'); }) as unknown as typeof fetch,
      importModule: async (u: string) => { importedWarm.push(u); },
    });
    assert.deepEqual(importedWarm, [wbBootUrl]);
    assert.equal(fetchHits, 0);

    // 3. Offline without cached session shows failCard(no_session) and reports native shell failure.
    const hOff = makeBootHarness({
      origin: srv.url,
      online: false,
      nativeWarm: true,
      metas: {
        'imp-static-shell': '1',
        'imp-instance-id': 'inst-warm',
        'imp-ui-build-id': 'v-warm',
        'imp-asset-manifest': 'h-warm',
      },
    });
    await bootStaticShell({
      doc: hOff.doc as unknown as Document,
      win: hOff.win,
      loc: hOff.loc,
      nav: hOff.nav,
      localStorage: hOff.localStorage,
      sessionStorage: hOff.sessionStorage,
      fetch: (async () => { throw new Error('offline'); }) as unknown as typeof fetch,
      importModule: async () => { throw new Error('should not import'); },
    });
    const failBox = hOff.root.findOne((el) => el.dataset['impOfflineShell'] === '1');
    assert.equal(failBox?.dataset['impOfflineReason'], 'no_session');
    assert.deepEqual(hOff.nativeStates, [{ status: 'failed', reason: 'no_session', uiVersion: 'v-warm' }]);
  });

  it('(i) blocked Web Storage getters (SecurityError) do not reject bootStaticShell', async () => {
    const wbBootUrl = '/plugin-assets/workbench/1111222233334444/ui/dist/boot.js';

    // 1. Global localStorage and/or sessionStorage throwing SecurityError must not reject bootStaticShell.
    const prevLs = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    const prevSs = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
    const throwBlocked = (): never => {
      throw new DOMException('blocked', 'SecurityError');
    };
    const restoreProp = (key: string, desc: PropertyDescriptor | undefined): void => {
      if (desc) Object.defineProperty(globalThis, key, desc);
      else delete (globalThis as Record<string, unknown>)[key];
    };
    try {
      for (const mode of ['both', 'session-only'] as const) {
        if (mode === 'both') {
          Object.defineProperty(globalThis, 'localStorage', { configurable: true, get: throwBlocked });
        } else {
          Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: makeFakeStorage().storage });
        }
        Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, get: throwBlocked });

        // Online boot succeeds without touching rejected storage outside try/catch.
        const hOk = makeBootHarness({
          origin: 'http://127.0.0.1:1',
          metas: { 'imp-static-shell': '1', 'imp-ui-build-id': 'v1', 'imp-asset-manifest': 'h1' },
        });
        const imported: string[] = [];
        await bootStaticShell({
          doc: hOk.doc as unknown as Document,
          win: hOk.win,
          loc: hOk.loc,
          nav: hOk.nav,
          fetch: (async (input: RequestInfo | URL) => {
            const raw = String(input);
            if (raw.endsWith('/config.json')) {
              return new Response(JSON.stringify({ stores: [] }), { status: 200 });
            }
            return new Response(JSON.stringify({
              ui_version: 'v1',
              asset_manifest_hash: 'h1',
              enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
            }), { status: 200 });
          }) as typeof fetch,
          importModule: async (u: string) => { imported.push(u); },
        });
        assert.deepEqual(imported, [wbBootUrl], `expected clean boot when storage blocked (${mode})`);

        // Version mismatch path also swallows sessionStorage SecurityError cleanly.
        const hMm = makeBootHarness({
          origin: 'http://127.0.0.1:1',
          metas: { 'imp-static-shell': '1', 'imp-ui-build-id': 'v1', 'imp-asset-manifest': 'h1' },
        });
        await bootStaticShell({
          doc: hMm.doc as unknown as Document,
          win: hMm.win,
          loc: hMm.loc,
          nav: hMm.nav,
          fetch: (async (input: RequestInfo | URL) => {
            const raw = String(input);
            if (raw.endsWith('/config.json')) {
              return new Response(JSON.stringify({ stores: [] }), { status: 200 });
            }
            return new Response(JSON.stringify({
              ui_version: 'v2',
              asset_manifest_hash: 'h2',
              enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
            }), { status: 200 });
          }) as typeof fetch,
          importModule: async () => { throw new Error('should not import mismatched'); },
        });
        assert.deepEqual(hMm.replacedUrls, ['/'], `expected mismatch reload without throwing (${mode})`);

        // Offline native-warm path renders failCard and reports native shell failure instead of rejecting.
        const hFail = makeBootHarness({
          origin: 'http://127.0.0.1:1',
          online: false,
          nativeWarm: true,
          metas: { 'imp-static-shell': '1', 'imp-instance-id': 'inst-warm', 'imp-ui-build-id': 'v1' },
        });
        await bootStaticShell({
          doc: hFail.doc as unknown as Document,
          win: hFail.win,
          loc: hFail.loc,
          nav: hFail.nav,
          fetch: (async () => { throw new Error('offline'); }) as unknown as typeof fetch,
          importModule: async () => { throw new Error('should not import'); },
        });
        assert.equal(hFail.root.findOne((el) => el.dataset['impOfflineShell'] === '1')?.dataset['impOfflineReason'], 'no_session');
        assert.deepEqual(hFail.nativeStates, [{ status: 'failed', reason: 'no_session', uiVersion: 'v1' }]);
      }
    } finally {
      restoreProp('localStorage', prevLs);
      restoreProp('sessionStorage', prevSs);
    }

  });

  it('(j) stalled HTTP 200 /api/mvp/plugins body keeps the 3s AbortController timer armed through r.json()', async () => {
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    let nextTimerId = 1;
    const armed3s = new Map<number, () => void>();
    const cleared3s = new Set<number>();
    let manifestTimerId: number | null = null;
    let enteredJson = false;
    let jsonAborted = false;
    let manifestTimerClearedBeforeJson = false;
    globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) => {
      if (ms === 3_000) {
        const id = nextTimerId++;
        armed3s.set(id, () => fn(...args));
        return id as unknown as ReturnType<typeof setTimeout>;
      }
      return origSetTimeout(fn, ms, ...args);
    }) as typeof setTimeout;
    globalThis.clearTimeout = ((id?: ReturnType<typeof setTimeout>) => {
      if (typeof id === 'number' && armed3s.has(id)) {
        cleared3s.add(id);
        armed3s.delete(id);
        return;
      }
      origClearTimeout(id);
    }) as typeof clearTimeout;
    try {
      const hStall = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        metas: { 'imp-static-shell': '1', 'imp-ui-build-id': 'v1', 'imp-asset-manifest': 'h1' },
      });
      await bootStaticShell({
        doc: hStall.doc as unknown as Document,
        win: hStall.win,
        loc: hStall.loc,
        nav: hStall.nav,
        localStorage: hStall.localStorage,
        sessionStorage: hStall.sessionStorage,
        fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
          const raw = String(input);
          if (raw.endsWith('/config.json')) {
            return new Response(JSON.stringify({ stores: [] }), { status: 200 });
          }
          // Record the most recently armed 3s timer (created right before fetching /api/mvp/plugins).
          manifestTimerId = nextTimerId - 1;
          const sig = init?.signal;
          return {
            ok: true,
            status: 200,
            json: () => new Promise((_resolve, reject) => {
              enteredJson = true;
              manifestTimerClearedBeforeJson = manifestTimerId !== null && cleared3s.has(manifestTimerId);
              if (sig) {
                sig.addEventListener('abort', () => {
                  jsonAborted = true;
                  reject(new DOMException('aborted', 'AbortError'));
                }, { once: true });
              }
              const fire = manifestTimerId !== null ? armed3s.get(manifestTimerId) : undefined;
              if (fire) {
                queueMicrotask(fire);
              } else {
                // Fail fast instead of hanging when the timeout was prematurely cleared.
                queueMicrotask(() => reject(new Error('timer-disarmed')));
              }
            }),
          } as unknown as Response;
        }) as typeof fetch,
        importModule: async () => { throw new Error('should not import'); },
      });
      assert.equal(enteredJson, true);
      assert.equal(manifestTimerClearedBeforeJson, false, '3s manifest timeout must stay armed while awaiting r.json()');
      assert.equal(jsonAborted, true, 'stalled r.json() must abort when the 3s timer fires');
      assert.equal(manifestTimerId !== null && cleared3s.has(manifestTimerId), true, 'finally must clear manifest timer');
      assert.equal(hStall.root.findOne((el) => el.dataset['impOfflineShell'] === '1')?.dataset['impOfflineReason'], 'no_session');
    } finally {
      globalThis.setTimeout = origSetTimeout;
      globalThis.clearTimeout = origClearTimeout;
    }

  });

  it('(k) injected opts.win without ImpHost stays isolated and absolute baseUrl preserves store origin', async () => {
    const restoreProp = (key: string, desc: PropertyDescriptor | undefined): void => {
      if (desc) Object.defineProperty(globalThis, key, desc);
      else delete (globalThis as Record<string, unknown>)[key];
    };
    // 1. Injected opts.win omitting ImpHost must NOT fall back to global window.ImpHost.
    const prevWin = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const globalNativeCalls: unknown[] = [];
    const fakeGlobalWin: Record<string, unknown> = {
      ImpHost: {
        bridgeVersion: 1,
        capabilities: { has: (k: string) => k === 'offline.shell_warm_v1' },
        offline: { reportShellState: (s: unknown) => { globalNativeCalls.push(s); } },
      },
    };
    fakeGlobalWin['top'] = fakeGlobalWin;
    try {
      Object.defineProperty(globalThis, 'window', { configurable: true, value: fakeGlobalWin });
      const hNoHost = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        online: false,
        nativeWarm: false,
        metas: { 'imp-static-shell': '1', 'imp-instance-id': 'inst-1', 'imp-ui-build-id': 'v1' },
      });
      await bootStaticShell({
        doc: hNoHost.doc as unknown as Document,
        win: hNoHost.win,
        loc: hNoHost.loc,
        nav: hNoHost.nav,
        localStorage: hNoHost.localStorage,
        sessionStorage: hNoHost.sessionStorage,
        fetch: (async () => { throw new Error('offline'); }) as unknown as typeof fetch,
        importModule: async () => { throw new Error('should not import'); },
      });
      assert.deepEqual(globalNativeCalls, [], 'opts.win without ImpHost must not report to global window.ImpHost');
    } finally {
      restoreProp('window', prevWin);
    }

    // 2. Absolute http(s):// baseUrl with empty res.basePath must not strip origin from stores[].url.
    const absOrigin = 'https://ui.example.test';
    let disposeAbs: (() => void) | null = null;
    try {
      const ok = await tryBootStaticDirectStore({
        root: null,
        baseUrl: absOrigin,
        fetch: (async () => new Response(JSON.stringify({
          stores: [{ id: 'main', url: `${absOrigin}/stores/main`, label: 'Main' }],
        }), { status: 200 })) as typeof fetch,
        onBooted: (fn) => { disposeAbs = fn; },
      });
      assert.equal(ok, true);
      const seeded = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as {
        stores?: Array<{ id: string; url: string; label?: string }>;
      } | undefined;
      assert.deepEqual(seeded?.stores, [{ id: 'main', url: `${absOrigin}/stores/main`, label: 'Main' }]);
    } finally {
      disposeAbs?.();
    }
  });

  it('(l) forwards feedback_channel onto __impDirectStoreConfig and survives delete window.__impBootPlugins', async () => {
    const wbHash = 'bbbb2222cccc3333';
    const wbBootUrl = `/plugin-assets/workbench/${wbHash}/ui/dist/boot.js`;

    // 1. feedback_channel on /config.json is forwarded onto __impDirectStoreConfig.feedbackChannel
    //    and remains available after Workbench mount deletes window.__impBootPlugins.
    let disposeCfg: (() => void) | null = null;
    try {
      const h = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        metas: {
          'imp-static-shell': '1',
          'imp-ui-build-id': 'v-fb-1',
          'imp-asset-manifest': 'aaaa1111bbbb2222',
        },
      });
      let cfgAtImport: Record<string, unknown> | undefined;
      await bootStaticShell({
        doc: h.doc as unknown as Document,
        win: h.win,
        loc: h.loc,
        nav: h.nav,
        localStorage: h.localStorage,
        sessionStorage: h.sessionStorage,
        onDirectBooted: (fn) => { disposeCfg = fn; },
        fetch: (async (input: RequestInfo | URL) => {
          const raw = String(input);
          if (raw.endsWith('/config.json')) {
            return new Response(JSON.stringify({
              default_store: 'main',
              feedback_channel: '  ops::feedback  ',
              feedback_default_destination: '  impromptu ',
              feedback_github_repo: '  acme-org/impromptu-fork  ',
              stores: [{ id: 'main', url: '/stores/main', proxied: true }],
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (raw.endsWith('/api/mvp/plugins')) {
            return new Response(JSON.stringify({
              ui_version: 'v-fb-1',
              asset_manifest_hash: 'aaaa1111bbbb2222',
              feedback_destination: true,
              enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
              disabled: [],
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response('{}', { status: 404 });
        }) as typeof fetch,
        importModule: async () => {
          // Simulate packages/workbench/ui/shell.ts deleting window.__impBootPlugins at mount.
          delete h.win['__impBootPlugins'];
          cfgAtImport = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as Record<string, unknown> | undefined;
        },
      });
      assert.equal(h.win['__impBootPlugins'], undefined);
      assert.equal(cfgAtImport?.['feedbackChannel'], 'ops::feedback');
      assert.equal(cfgAtImport?.['feedbackDefaultDestination'], 'impromptu');
      assert.equal(cfgAtImport?.['feedbackGitHubRepo'], 'acme-org/impromptu-fork');
      assert.equal(
        ((globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as Record<string, unknown> | undefined)?.['feedbackChannel'],
        'ops::feedback',
      );
      disposeCfg?.();
      disposeCfg = null;
      assert.equal(
        (globalThis as Record<string, unknown>)['__impDirectStoreConfig'],
        undefined,
        'dispose() must still match seededCfg identity and clear __impDirectStoreConfig',
      );
    } finally {
      disposeCfg?.();
    }

    // 2. Fallback to mf.feedback_channel when /config.json omits it, while ignoring invalid/control chars.
    let disposeMf: (() => void) | null = null;
    try {
      const h2 = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        metas: {
          'imp-static-shell': '1',
          'imp-ui-build-id': 'v-fb-2',
          'imp-asset-manifest': 'aaaa1111bbbb2222',
        },
      });
      let cfgAtImport2: Record<string, unknown> | undefined;
      await bootStaticShell({
        doc: h2.doc as unknown as Document,
        win: h2.win,
        loc: h2.loc,
        nav: h2.nav,
        localStorage: h2.localStorage,
        sessionStorage: h2.sessionStorage,
        onDirectBooted: (fn) => { disposeMf = fn; },
        fetch: (async (input: RequestInfo | URL) => {
          const raw = String(input);
          if (raw.endsWith('/config.json')) {
            return new Response(JSON.stringify({
              default_store: 'main',
              feedback_channel: 'bad\nchannel',
              feedback_default_destination: 'slack',
              feedback_github_repo: 'https://evil.example/a/b',
              stores: [{ id: 'main', url: '/stores/main', proxied: true }],
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (raw.endsWith('/api/mvp/plugins')) {
            return new Response(JSON.stringify({
              ui_version: 'v-fb-2',
              asset_manifest_hash: 'aaaa1111bbbb2222',
              feedback_destination: true,
              feedback_channel: 'imp::flywheel',
              feedback_default_destination: 'github',
              feedback_github_repo: 'danielsuo/impromptu',
              enabled: [{ name: 'workbench', bootUrl: wbBootUrl }],
              disabled: [],
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response('{}', { status: 404 });
        }) as typeof fetch,
        importModule: async () => {
          delete h2.win['__impBootPlugins'];
          cfgAtImport2 = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as Record<string, unknown> | undefined;
        },
      });
      assert.equal(cfgAtImport2?.['feedbackChannel'], 'imp::flywheel');
      assert.equal(cfgAtImport2?.['feedbackDefaultDestination'], 'github');
      assert.equal(cfgAtImport2?.['feedbackGitHubRepo'], 'danielsuo/impromptu');
      disposeMf?.();
      disposeMf = null;
      assert.equal((globalThis as Record<string, unknown>)['__impDirectStoreConfig'], undefined);
    } finally {
      disposeMf?.();
    }
  });

  it('(m) hydrates coherent inline #imp-mvp-plugins with 0 /api/mvp/plugins fetches and falls back cleanly on invalid/mismatched data', async () => {
    const wbHash = '1111222233334444';
    const wbBootUrl = `/imp/plugin-assets/workbench/${wbHash}/ui/dist/boot.js`;
    const wbCssUrl = `/imp/plugin-assets/workbench/${wbHash}/ui/dist/bundle.css`;
    const validMf = {
      ui_version: 'v-inline-1',
      asset_manifest_hash: 'aaaa1111bbbb2222',
      feedback_destination: true,
      feedback_channel: 'ops::feedback',
      enabled: [{ name: 'workbench', bootUrl: wbBootUrl, styleBundleUrl: wbCssUrl }],
      disabled: [],
    };
    const cfgJson = {
      base_path: '/imp',
      default_store: 'main',
      stores: [{ id: 'main', url: '/imp/stores/main', proxied: true }],
    };

    // 1. Coherent inline #imp-mvp-plugins boots Workbench with 0 /api/mvp/plugins RTT,
    //    seeds __impBootPlugins + feedbackChannel, and loads plugin CSS before import.
    let dispose1: (() => void) | null = null;
    try {
      const h = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        metas: {
          'imp-static-shell': '1',
          'imp-base-path': '/imp',
          'imp-ui-build-id': 'v-inline-1',
          'imp-asset-manifest': 'aaaa1111bbbb2222',
        },
        inlineManifest: { text: JSON.stringify(validMf) },
      });
      const fetched: string[] = [];
      const imported: string[] = [];
      let bootPluginsAtImport: unknown;
      let cfgAtImport: Record<string, unknown> | undefined;
      await bootStaticShell({
        doc: h.doc as unknown as Document,
        win: h.win,
        loc: h.loc,
        nav: h.nav,
        localStorage: h.localStorage,
        sessionStorage: h.sessionStorage,
        onDirectBooted: (fn) => { dispose1 = fn; },
        fetch: (async (input: RequestInfo | URL) => {
          const raw = String(input);
          fetched.push(raw);
          if (raw.endsWith('/config.json')) {
            return new Response(JSON.stringify(cfgJson), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response('{}', { status: 500 });
        }) as typeof fetch,
        importModule: async (url) => {
          imported.push(url);
          bootPluginsAtImport = h.win['__impBootPlugins'];
          delete h.win['__impBootPlugins'];
          cfgAtImport = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] as Record<string, unknown> | undefined;
        },
      });
      assert.deepEqual(fetched, ['/imp/config.json'], 'cold / with inline #imp-mvp-plugins must not fetch /api/mvp/plugins');
      assert.deepEqual(imported, [wbBootUrl]);
      assert.deepEqual(bootPluginsAtImport, validMf);
      assert.equal(cfgAtImport?.['feedbackChannel'], 'ops::feedback');
      assert.equal(h.appendedLinks.some((l) => l.href === wbCssUrl && l.dataset['impCssState'] === 'loaded'), true);
      assert.equal(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), null);
    } finally {
      dispose1?.();
    }

    // 2. Coherent inline store-only manifest (enabled: [], no bootUrl) mounts direct-store
    //    fallback with 0 /api/mvp/plugins fetch and does not reuse a stale session bootUrl.
    let dispose2: (() => void) | null = null;
    try {
      const ls = makeFakeStorage().storage;
      ls.setItem('imp.wb.v2:default:session', JSON.stringify({
        uiVersion: 'v-inline-1',
        bootUrl: wbBootUrl,
      }));
      const h = makeBootHarness({
        origin: 'http://127.0.0.1:1',
        metas: {
          'imp-static-shell': '1',
          'imp-base-path': '/imp',
          'imp-ui-build-id': 'v-inline-1',
          'imp-asset-manifest': 'aaaa1111bbbb2222',
        },
        localStorage: ls,
        inlineManifest: {
          text: JSON.stringify({
            ui_version: 'v-inline-1',
            asset_manifest_hash: 'aaaa1111bbbb2222',
            enabled: [],
            disabled: ['workbench'],
          }),
        },
      });
      const fetched: string[] = [];
      const imported: string[] = [];
      await bootStaticShell({
        doc: h.doc as unknown as Document,
        win: h.win,
        loc: h.loc,
        nav: h.nav,
        localStorage: h.localStorage,
        sessionStorage: h.sessionStorage,
        onDirectBooted: (fn) => { dispose2 = fn; },
        fetch: (async (input: RequestInfo | URL) => {
          const raw = String(input);
          fetched.push(raw);
          if (raw.endsWith('/config.json')) {
            return new Response(JSON.stringify(cfgJson), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response('{}', { status: 404 });
        }) as typeof fetch,
        importModule: async (url) => { imported.push(url); },
      });
      assert.equal(fetched.some((u) => u.endsWith('/api/mvp/plugins')), false);
      assert.deepEqual(imported, [], 'disabled workbench must not import stale session bootUrl');
      assert.ok(h.root.findOne((el) => el.dataset['impDirectShell'] === '1'), 'expected direct-store fallback shell');
    } finally {
      dispose2?.();
    }

    // 3. Malformed, non-SCRIPT, wrong-type, or version-mismatched #imp-mvp-plugins is ignored
    //    and falls back to fetching /api/mvp/plugins (and never boots mismatched inline JSON).
    const badCases = [
      { label: 'malformed', inlineManifest: { text: '{not-json' } },
      { label: 'non-script', inlineManifest: { text: JSON.stringify(validMf), tagName: 'div' } },
      { label: 'wrong-type', inlineManifest: { text: JSON.stringify(validMf), type: 'text/plain' } },
      { label: 'missing-enabled', inlineManifest: { text: JSON.stringify({ ui_version: 'v-inline-1', asset_manifest_hash: 'aaaa1111bbbb2222' }) } },
      { label: 'version-mismatch', inlineManifest: { text: JSON.stringify({ ...validMf, ui_version: 'v-stale' }) } },
      { label: 'hash-mismatch', inlineManifest: { text: JSON.stringify({ ...validMf, asset_manifest_hash: 'deadbeefdeadbeef' }) } },
    ];
    for (const tc of badCases) {
      let disposeBad: (() => void) | null = null;
      try {
        const h = makeBootHarness({
          origin: 'http://127.0.0.1:1',
          metas: {
            'imp-static-shell': '1',
            'imp-base-path': '/imp',
            'imp-ui-build-id': 'v-inline-1',
            'imp-asset-manifest': 'aaaa1111bbbb2222',
          },
          inlineManifest: tc.inlineManifest,
        });
        let mvpHits = 0;
        const imported: string[] = [];
        await bootStaticShell({
          doc: h.doc as unknown as Document,
          win: h.win,
          loc: h.loc,
          nav: h.nav,
          localStorage: h.localStorage,
          sessionStorage: h.sessionStorage,
          onDirectBooted: (fn) => { disposeBad = fn; },
          fetch: (async (input: RequestInfo | URL) => {
            const raw = String(input);
            if (raw.endsWith('/config.json')) {
              return new Response(JSON.stringify(cfgJson), { status: 200, headers: { 'content-type': 'application/json' } });
            }
            if (raw.endsWith('/api/mvp/plugins')) {
              mvpHits += 1;
              return new Response(JSON.stringify(validMf), { status: 200, headers: { 'content-type': 'application/json' } });
            }
            return new Response('{}', { status: 404 });
          }) as typeof fetch,
          importModule: async (url) => { imported.push(url); },
        });
        assert.equal(mvpHits, 1, `${tc.label}: must fall back to /api/mvp/plugins`);
        assert.deepEqual(imported, [wbBootUrl], `${tc.label}: must boot fetched manifest`);
      } finally {
        disposeBad?.();
      }
    }
  });
});
