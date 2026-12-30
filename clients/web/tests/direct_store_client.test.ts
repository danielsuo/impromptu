/**
 * Behavioral mock-HTTP suite for Direct-Store `/api/v1/*` & `StaticUiHost` propagation
 * across `clients/web/core/host/client.ts`, `clients/web/core/sw.ts`, and `ui/shell/{direct_store_boot,direct_store_transport,store_http_client}.ts`.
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

const { createImpClient } = await import('../core/host/client.ts');
const { createStoreTransport } = await import('../core/host/store.ts');
const { createSwController } = await import('../core/sw.ts');
const { createDirectStoreTransport } = await import('../shell/direct_store_transport.ts');
const { StoreConnectionPool } = await import('../shell/store_http_client.ts');
const {
  getStaticShellContext,
  isStaticShellDocument,
  readMetaBasePath,
  setStaticShellContext,
  wrapDirectStoreClient,
} = await import('../shell/direct_store_boot.ts');

const servers: Server[] = [];
afterEach(async () => {
  setStaticShellContext(null);
  await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => {
    s.closeAllConnections?.();
    s.close(() => r());
  })));
});

interface ReqLog {
  readonly method: string;
  readonly url: string;
  readonly pathname: string;
  readonly search: string;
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
        search: parsed.search,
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

describe('Direct-Store ImpClient & StaticShellContext detection', () => {
  it('reads <meta name="imp-static-shell"> + <meta name="imp-base-path"> and routes /api/v1/* via StaticShellContext', async () => {
    const fakeDoc = {
      querySelector(sel: string) {
        if (sel === 'meta[name="imp-static-shell"]') return { getAttribute: () => '1' };
        if (sel === 'meta[name="imp-base-path"]') return { getAttribute: () => '/imp/' };
        return null;
      },
    } as unknown as Document;

    assert.equal(isStaticShellDocument(fakeDoc), true);
    assert.equal(readMetaBasePath(fakeDoc), '/imp');

    const srv = await startServer((_req, res, _body, log) => {
      if (log.pathname === '/imp/stores/main/api/v1/query') {
        return sendJson(res, 200, { result: { items: [{ id: 'n1' }], exhausted: true } });
      }
      if (log.pathname === '/imp/stores/main/api/v1/blobs/abc123') {
        res.writeHead(200, { 'content-type': 'text/plain' });
        res.end('blob-ok');
        return;
      }
      if (log.pathname === '/imp/stores/main/api/auth/me') {
        return sendJson(res, 200, { authenticated: true, principal: 'human:alice' });
      }
      if (log.pathname === '/imp/config.json') {
        return sendJson(res, 200, { base_path: '/imp', stores: [{ id: 'main', url: '/imp/stores/main' }] });
      }
      sendJson(res, 404, { error: 'not found' });
    });

    setStaticShellContext({
      mode: 'direct',
      basePath: '/imp',
      storeApiPrefix: '/api/v1',
      activeStoreId: 'main',
      storeBaseUrl: `${srv.url}/imp/stores/main`,
      stores: [{ id: 'main', url: `${srv.url}/imp/stores/main`, proxied: true }],
      pairUrl: '/imp/pair',
    });

    const client = createImpClient({ baseUrl: `${srv.url}/imp`, readCoalescer: false });
    assert.equal(client.directStore, true);
    assert.equal(client.resolveUrl('/api/v1/query'), `${srv.url}/imp/stores/main/api/v1/query`);

    const qRes = await client.json<{ result: { items: unknown[] } }>('/api/v1/query', {
      method: 'POST',
      body: JSON.stringify({ op: 'active_nodes_page', limit: 10 }),
    });
    assert.equal(qRes.result.items.length, 1);

    const authRes = await client.json<{ authenticated: boolean }>('/api/auth/me');
    assert.equal(authRes.authenticated, true);

    const cfgRes = await client.json<{ base_path: string }>('/config.json');
    assert.equal(cfgRes.base_path, '/imp');

    const origCreateObjectURL = URL.createObjectURL;
    let createdBlob: Blob | null = null;
    URL.createObjectURL = ((b: Blob) => { createdBlob = b; return 'blob:direct-test'; }) as typeof URL.createObjectURL;
    try {
      const objUrl = await client.fetchBlobObjectUrl('abc123');
      assert.equal(objUrl, 'blob:direct-test');
      assert.equal(await createdBlob!.text(), 'blob-ok');
    } finally {
      URL.createObjectURL = origCreateObjectURL;
    }

    assert.equal(srv.logs.some((l) => l.pathname.startsWith('/imp/stores/main/api/blobs')), false);
    assert.deepEqual(
      srv.logs.map((l) => l.pathname),
      [
        '/imp/stores/main/api/v1/query',
        '/imp/stores/main/api/auth/me',
        '/imp/config.json',
        '/imp/stores/main/api/v1/blobs/abc123',
      ],
    );
  });

  it('routes StoreTransport read/commit/probeOp/events to /api/v1/* in direct mode and preserves legacy fallback', async () => {
    let sseCount = 0;
    const srv = await startServer((_req, res, body, log) => {
      if (log.pathname === '/stores/main/api/v1/read') {
        const reqJson = JSON.parse(body) as { op?: string; read?: { Node?: { id: string }; Snapshot?: { reads: unknown[] } } };
        assert.equal(reqJson.op, 'read');
        if (reqJson.read?.Node) {
          return sendJson(res, 200, {
            result: {
              Node: { id: reqJson.read.Node.id, tags: ['message'], owner: 'human:alice', body: { text: 'hi' }, version: 1, updated_at: 10 },
            },
          }, {
            'x-imp-store-uid': 'uid-1',
            'x-imp-store-schema-version': '2',
            'x-imp-store-seq': '5',
            'x-imp-store-floor-seq': '1',
          });
        }
        return sendJson(res, 200, {
          result: {
            Snapshot: { seq: 5, store_uid: 'uid-1', schema_version: 2, events_floor_seq: 1, results: [{ SyncMeta: { head_seq: 5 } }] },
          },
        });
      }
      if (log.pathname === '/stores/main/api/v1/commit') {
        const reqJson = JSON.parse(body) as { client_op_id: string };
        if (reqJson.client_op_id === 'op-forbid') {
          return sendJson(res, 403, { ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' });
        }
        return sendJson(res, 200, {
          head_seq: 6,
          nodes: [{ id: 'n-6', tags: ['message'], owner: 'human:alice', body: { text: 'ok' }, version: 1, updated_at: 20 }],
          table_rows: [],
        });
      }
      if (log.pathname === '/stores/main/api/v1/ops/op-unk') {
        return sendJson(res, 409, { ok: false, code: 'E_OP_UNKNOWN', record: { status: 'unknown', boot_id: 'b1' } });
      }
      if (log.pathname === '/stores/main/api/v1/ops/op-done') {
        return sendJson(res, 200, { record: { status: 'committed', seq: 6, boot_id: 'b1' } });
      }
      if (log.pathname === '/stores/main/api/v1/events') {
        sseCount += 1;
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        res.write('event: hello\ndata: {"store_uid":"uid-1","schema_version":2,"head_seq":5,"events_floor_seq":1}\n\n');
        res.write('id: 6\nevent: store_event\ndata: {"seq":6,"kind":"node.put","actor":"human:alice","target":"n-6","payload":{"id":"n-6","tags":["message"],"owner":"human:alice","body":{"text":"live"},"version":1},"created_at":25}\n\n');
        if (sseCount === 1) {
          res.write('event: resync\ndata: {"reason":"gap_exceeded","store_uid":"uid-1","schema_version":2,"head_seq":8,"events_floor_seq":6}\n\n');
        }
        res.end();
        return;
      }
      // Legacy endpoints on separate path for fallback assertion:
      if (log.pathname === '/legacy/api/read') {
        return sendJson(res, 200, { Node: { id: 'n-leg', tags: [], owner: '', body: { text: 'legacy' }, version: 1, updated_at: 1 } });
      }
      sendJson(res, 404, { error: 'not found' });
    });

    const directClient = wrapDirectStoreClient(createImpClient({ baseUrl: srv.url, directStore: false, readCoalescer: false }), {
      baseUrl: srv.url,
      directStore: { mode: 'direct', storeBaseUrl: `${srv.url}/stores/main` },
      readCoalescer: false,
    });
    assert.equal(directClient.directStore, true);
    const ac = new AbortController();
    const tr = createDirectStoreTransport({
      pool: new StoreConnectionPool(),
      stores: [{ id: 'main', url: `${srv.url}/stores/main`, proxied: true }],
      activeStoreId: 'main',
      signal: ac.signal,
    });

    const nodeRes = await tr.read('main', { kind: 'node', id: 'n1' }, ac.signal);
    assert.equal(nodeRes.node?.id, 'n1');
    assert.equal(nodeRes.storeUid, 'uid-1');

    const forbidRes = await tr.commit({ storeId: 'main', clientOpId: 'op-forbid', preconditions: [], ops: [] }, ac.signal);
    assert.equal(forbidRes.ok, false);
    assert.equal(forbidRes.kind, 'permission');

    const okRes = await tr.commit({ storeId: 'main', clientOpId: 'op-ok', preconditions: [], ops: [] }, ac.signal);
    assert.equal(okRes.ok, true);
    assert.equal(okRes.headSeq, 6);

    const unkProbe = await tr.probeOp('main', 'op-unk', ac.signal);
    assert.equal(unkProbe.status, 'unknown');
    assert.equal(unkProbe.committed, false);

    const doneProbe = await tr.probeOp('main', 'op-done', ac.signal);
    assert.equal(doneProbe.status, 'committed');
    assert.equal(doneProbe.headSeq, 6);

    const events: unknown[] = [];
    const sseAc = new AbortController();
    tr.connect({ storeId: 'main', sinceSeq: 5 }, (ev) => events.push(ev), sseAc.signal);
    await waitFor(() => events.some((e) => (e as { kind?: string }).kind === 'resync'), 'resync received');
    sseAc.abort();
    ac.abort();

    assert.equal(srv.logs.some((l) => l.pathname.startsWith('/api/')), false);

    // Legacy ImpClient without directStore keeps legacy /api/read & /api/blobs/* untouched.
    const legClient = createImpClient({ baseUrl: `${srv.url}/legacy`, readCoalescer: false });
    assert.equal(legClient.directStore, false);
    assert.equal(legClient.resolveUrl('/api/read'), `${srv.url}/legacy/api/read`);
    const legTr = createStoreTransport({ client: legClient, useSharedWorker: false });
    const legNode = await legTr.read('default', { kind: 'node', id: 'n-leg' }, new AbortController().signal);
    assert.equal(legNode.node?.id, 'n-leg');
    legTr.close();
  });

  it('keeps directStore: false in legacy mode and blocks cross-store/cross-origin Bearer forwarding (INV-TOPO-04)', async () => {
    const authHeadersA: string[] = [];
    const authHeadersB: string[] = [];
    const srvA = await startServer((req, res, _body, log) => {
      if (req.headers.authorization) authHeadersA.push(req.headers.authorization);
      if (log.pathname === '/api/blobs/b1') {
        res.writeHead(200, { 'content-type': 'text/plain' });
        res.end('legacy-blob');
        return;
      }
      if (log.pathname === '/api/v1/read') {
        return sendJson(res, 200, { result: { Node: { id: 'a1', tags: [], owner: '', body: {}, version: 1, updated_at: 1 } } });
      }
      sendJson(res, 404, {});
    });
    const srvB = await startServer((req, res) => {
      if (req.headers.authorization) authHeadersB.push(req.headers.authorization);
      sendJson(res, 200, { result: { Node: { id: 'b1', tags: [], owner: '', body: {}, version: 1, updated_at: 1 } } });
    });

    setStaticShellContext({
      mode: 'direct',
      basePath: '',
      storeApiPrefix: '/api/v1',
      activeStoreId: 'main',
      storeBaseUrl: srvA.url,
      stores: [
        { id: 'main', url: srvA.url, proxied: false },
        { id: 'work', url: srvB.url, proxied: false },
      ],
      pairUrl: '/pair',
    });

    // P1-1: directStore: false must stay legacy even when StaticShellContext is active.
    const legHintClient = createImpClient({
      baseUrl: srvA.url,
      directStore: false,
      readCoalescer: false,
    });
    assert.equal(legHintClient.directStore, false);
    const origCreateObjectURL = URL.createObjectURL;
    URL.createObjectURL = (() => 'blob:legacy-check') as typeof URL.createObjectURL;
    try {
      await legHintClient.fetchBlobObjectUrl('b1');
    } finally {
      URL.createObjectURL = origCreateObjectURL;
    }
    assert.equal(srvA.logs.some((l) => l.pathname === '/api/blobs/b1'), true);
    assert.equal(srvA.logs.some((l) => l.pathname.startsWith('/api/v1/blobs/')), false);

    // P1-2: Bearer client pinned to srvA must never forward Bearer token to srvB after switchStore.
    const bearerClientA = createImpClient({
      baseUrl: srvA.url,
      auth: { kind: 'bearer', getAccessToken: async () => 'secret-tok-a' },
      readCoalescer: false,
    });
    setStaticShellContext({
      mode: 'direct',
      basePath: '',
      storeApiPrefix: '/api/v1',
      activeStoreId: 'work',
      storeBaseUrl: srvB.url,
      stores: [
        { id: 'main', url: srvA.url, proxied: false },
        { id: 'work', url: srvB.url, proxied: false },
      ],
      pairUrl: '/pair',
    });
    await bearerClientA.json('/api/v1/read', { method: 'POST', body: '{}' });
    assert.deepEqual(authHeadersA, ['Bearer secret-tok-a']);
    assert.deepEqual(authHeadersB, []);
    assert.equal(srvB.logs.length, 0);
  });

  it('bypasses /pair, /stores/, and /config.json in sw.ts DENY_RE', () => {
    const caches = {
      keys: async () => [],
      has: async () => false,
      open: async () => ({ match: async () => undefined, put: async () => {}, delete: async () => false, keys: async () => [] }),
      delete: async () => false,
    } as unknown as CacheStorage;
    const ctrl = createSwController({ origin: 'http://127.0.0.1', caches, basePath: '/imp' });
    assert.equal(ctrl.handleFetch(new Request('http://127.0.0.1/imp/pair')), null);
    assert.equal(ctrl.handleFetch(new Request('http://127.0.0.1/imp/stores/main/api/v1/read')), null);
    assert.equal(ctrl.handleFetch(new Request('http://127.0.0.1/imp/config.json')), null);
  });
});
