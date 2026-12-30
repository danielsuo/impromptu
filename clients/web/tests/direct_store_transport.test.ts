/**
 * Behavioral & wire-contract suite for DirectStoreTransport (`clients/web/shell/direct_store_transport.ts`),
 * `/config.json` discovery (`loadStoreConfigJson` + `createAutoStoreTransport`),
 * multi-store switching isolation, `client_op_id` dedupe, `Last-Event-ID` resume,
 * fail-closed auth, and `clients/web/core/sw.ts` `/stores/` DENY_RE (`INV-TOPO-15`).
 */

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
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

import type { InboundSyncEvent } from '../core/transports/types.d.ts';
import type { DirectStoreClientLike, DirectStorePoolLike } from '../shell/direct_store_transport.ts';
const {
  createAutoStoreTransport,
  createDirectStoreTransport,
} = await import('../shell/direct_store_transport.ts');
import { createSwController } from '../core/dist/sw.js';
import {
  StoreConnectionPool,
  StoreHttpClient,
  loadStoreConfigJson,
} from '../shell/store_http_client.ts';

const servers: Server[] = [];
afterEach(async () => {
  await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => {
    s.closeAllConnections?.();
    s.close(() => r());
  })));
});

async function startServer(
  handler: (req: IncomingMessage, res: ServerResponse, body: string) => void | Promise<void>,
): Promise<{ server: Server; url: string }> {
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      void Promise.resolve(handler(req, res, Buffer.concat(chunks).toString('utf8'))).catch((e) => {
        if (!res.headersSent) res.writeHead(500);
        res.end(String(e));
      });
    });
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  servers.push(server);
  const { port } = server.address() as AddressInfo;
  return { server, url: `http://127.0.0.1:${port}` };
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

describe('DirectStoreTransport & /config.json auto discovery', () => {
  it('auto-selects direct mode from GET /config.json and falls back to legacy on 404 or empty stores', async () => {
    let mode: 'direct' | '404' | 'empty' = 'direct';
    const cfgSrv = await startServer((req, res) => {
      if (req.url === '/config.json') {
        if (mode === '404') return void (res.writeHead(404), res.end());
        if (mode === 'empty') return sendJson(res, 200, { stores: [] });
        return sendJson(res, 200, {
          activeStoreId: 'beta',
          stores: [
            { id: 'alpha', url: 'https://alpha.example.invalid' },
            { id: 'beta', url: 'https://beta.example.invalid' },
          ],
        });
      }
      sendJson(res, 404, { error: 'not found' });
    });

    const pool = new StoreConnectionPool();
    const _poolAssignCheck: DirectStorePoolLike = pool;
    const _clientAssignCheck: DirectStoreClientLike = new StoreHttpClient({
      baseUrl: cfgSrv.url,
      auth: { kind: 'cookie' },
    });
    assert.ok(_poolAssignCheck && _clientAssignCheck);
    const autoDirect = await createAutoStoreTransport({
      pool,
      loadConfig: () => loadStoreConfigJson({ baseUrl: cfgSrv.url }),
      authForStore: (s) => ({ kind: 'bearer', token: `tok-${s.id}` }),
    });
    assert.equal(autoDirect.mode, 'direct');
    if (autoDirect.mode === 'direct') {
      assert.equal(autoDirect.transport.activeStoreId, 'beta');
      assert.deepEqual(pool.ids(), ['alpha', 'beta']);
      autoDirect.transport.close();
    }

    mode = '404';
    const auto404 = await createAutoStoreTransport({
      pool: new StoreConnectionPool(),
      loadConfig: () => loadStoreConfigJson({ baseUrl: cfgSrv.url }),
      legacy: { useSharedWorker: false },
    });
    assert.equal(auto404.mode, 'legacy');
    auto404.transport.close();

    mode = 'empty';
    const autoEmpty = await createAutoStoreTransport({
      pool: new StoreConnectionPool(),
      loadConfig: () => loadStoreConfigJson({ baseUrl: cfgSrv.url }),
      legacy: { useSharedWorker: false },
    });
    assert.equal(autoEmpty.mode, 'legacy');
    autoEmpty.transport.close();
  });

  it('routes reads/queries/commits/SSE/blobs/leases/projections directly, isolates store switches, and resumes with Last-Event-ID', async () => {
    const reqLogA: Array<{ method: string; url: string; auth?: string; lastId?: string; inm?: string }> = [];
    const reqLogB: Array<{ method: string; url: string; auth?: string; lastId?: string; inm?: string }> = [];
    const committedOpsA = new Map<string, number>();
    const blobsA = new Map<string, { bytes: Buffer; mime: string }>();
    let sseOpenCountA = 0;
    let sseClosedByClientA = 0;
    let sseResA: ServerResponse | null = null;

    const srvA = await startServer((req, res, body) => {
      const url = req.url ?? '/';
      reqLogA.push({
        method: req.method!,
        url,
        auth: req.headers.authorization,
        lastId: req.headers['last-event-id'] as string | undefined,
        inm: req.headers['if-none-match'] as string | undefined,
      });
      if (url === '/api/hello') {
        assert.equal(req.headers.authorization, undefined);
        return sendJson(res, 200, { service: 'impromptu', role: 'store', protocol_version: 2, min_protocol_version: 1, store_uid: 'uid-a', schema_version: 4, head_seq: 11, events_floor_seq: 0 });
      }
      if (req.headers.authorization !== 'Bearer tok-alpha') {
        return sendJson(res, 401, { ok: false, code: 'E_UNAUTHORIZED', error: 'unauthorized' });
      }
      if (url === '/api/v1/read') {
        const parsed = JSON.parse(body) as { read: { Node?: { id: string } } };
        return sendJson(res, 200, {
          result: { Node: { id: parsed.read.Node?.id ?? 'n1', tags: ['a'], owner: 'human:alice', body: { text: 'hydrated' }, version: 3, updated_at: 99 } },
        }, { 'x-imp-store-seq': '12', 'x-imp-store-uid': 'uid-a', 'x-imp-store-schema-version': '4', 'x-imp-store-floor-seq': '0', etag: 'W/"read-a"' });
      }
      if (url === '/api/v1/query') {
        const parsed = JSON.parse(body) as { op?: string };
        assert.equal(parsed.op, 'active_nodes_page');
        return sendJson(res, 200, { result: { Nodes: [] } }, { etag: 'W/"q-a"' });
      }
      if (url === '/api/v1/table_revs') {
        return sendJson(res, 200, { revs: { nodes: 12 } }, { etag: 'W/"rev-a"' });
      }
      if (url.startsWith('/api/v1/projections/feed')) {
        return sendJson(res, 200, { store: 'alpha', count: 1 }, { etag: 'W/"proj-a"' });
      }
      if (url.startsWith('/api/v1/blobs/')) {
        const sha = url.slice('/api/v1/blobs/'.length);
        if (req.method === 'PUT') {
          blobsA.set(sha, { bytes: Buffer.from(body), mime: String(req.headers['content-type'] ?? 'application/octet-stream') });
          return sendJson(res, 201, { id: sha, sha256: sha, mime_type: 'text/plain', size_bytes: body.length, created: true });
        }
        const got = blobsA.get(sha)!;
        res.writeHead(200, { 'content-type': got.mime, etag: `"${sha}"` });
        return void res.end(got.bytes);
      }
      if (url.startsWith('/api/v1/leases/')) {
        const parsed = JSON.parse(body) as { namespace?: string; key?: string; holder_boot_id?: string };
        assert.equal(parsed.namespace, 's1');
        assert.equal(parsed.key, 'k1');
        assert.equal(parsed.holder_boot_id, 'b1');
        return sendJson(res, 200, { ok: true, holder: 'ui-1', fencing_token: 7 });
      }
      if (url === '/api/v1/commit') {
        const parsed = JSON.parse(body) as { client_op_id: string };
        if (parsed.client_op_id === 'op-veto') {
          return sendJson(res, 403, { error: 'veto: disallowed' });
        }
        if (parsed.client_op_id === 'op-upgrade') {
          return sendJson(res, 426, { code: 'E_UPGRADE_REQUIRED', error: 'protocol mismatch' });
        }
        if (parsed.client_op_id === 'op-cas') {
          return sendJson(res, 409, { code: 'E_CAS_CONFLICT', error: 'version mismatch', server_version: 4 });
        }
        const prior = committedOpsA.get(parsed.client_op_id);
        if (prior != null) {
          return sendJson(res, 200, { head_seq: prior, deduped: true, nodes: [{ id: 'n1', tags: [], owner: 'human:alice', body: {}, version: 4, updated_at: 100 }] });
        }
        committedOpsA.set(parsed.client_op_id, 13);
        return sendJson(res, 200, { head_seq: 13, nodes: [{ id: 'n1', tags: [], owner: 'human:alice', body: {}, version: 4, updated_at: 100 }] });
      }
      if (url.startsWith('/api/v1/ops/')) {
        const opId = url.slice('/api/v1/ops/'.length);
        const seq = committedOpsA.get(opId);
        return seq != null ? sendJson(res, 200, { record: { status: 'committed', seq } }) : sendJson(res, 404, { status: 'unknown' });
      }
      if (url.startsWith('/api/v1/events')) {
        sseOpenCountA++;
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        if (sseOpenCountA === 1) {
          sseResA = res;
          res.write('event: hello\ndata: {"store_uid":"uid-a","schema_version":4,"head_seq":11,"events_floor_seq":0}\n\n');
          res.write('event: store_event\nid: 12\ndata: {"seq":12,"kind":"node.put","actor":"human:alice","target":"n1","payload":{"id":"n1","body_omitted":true,"version":3},"created_at":99}\n\n');
        } else {
          req.on('close', () => { sseClosedByClientA++; });
          res.write('event: hello\ndata: {"store_uid":"uid-a","schema_version":4,"head_seq":12,"events_floor_seq":0}\n\n');
          res.write('event: resync\ndata: {"reason":"store_changed","store_uid":"uid-a2","head_seq":14,"schema_version":5}\n\n');
          res.write('event: store_event\nid: 15\ndata: {"seq":15,"kind":"node.put","actor":"human:alice","target":"n2","payload":{"id":"n2","tags":[],"owner":"human:alice","body":{"text":"fresh"},"version":1},"created_at":101}\n\n');
        }
        return;
      }
      sendJson(res, 404, { error: 'unhandled' });
    });

    const srvB = await startServer((req, res) => {
      const url = req.url ?? '/';
      reqLogB.push({
        method: req.method!,
        url,
        auth: req.headers.authorization,
        lastId: req.headers['last-event-id'] as string | undefined,
        inm: req.headers['if-none-match'] as string | undefined,
      });
      if (req.headers.authorization !== 'Bearer tok-beta') {
        return sendJson(res, 401, { ok: false, code: 'E_UNAUTHORIZED', error: 'unauthorized' });
      }
      if (url.startsWith('/api/v1/projections/feed')) {
        return sendJson(res, 200, { store: 'beta', count: 2 }, { etag: 'W/"proj-b"' });
      }
      if (url.startsWith('/api/v1/events')) {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        res.write('event: hello\ndata: {"store_uid":"uid-b","schema_version":1,"head_seq":5,"events_floor_seq":0}\n\n');
        return;
      }
      sendJson(res, 200, { ok: true });
    });

    const switches: Array<[string, string | null]> = [];
    const pool = new StoreConnectionPool();
    const ac = new AbortController();
    const transport = createDirectStoreTransport({
      pool,
      stores: [
        { id: 'alpha', url: srvA.url },
        { id: 'beta', url: srvB.url },
      ],
      activeStoreId: 'alpha',
      authForStore: (s) => ({ kind: 'bearer', token: s.id === 'alpha' ? 'tok-alpha' : 'tok-beta' }),
      onStoreSwitch: (next, prev) => switches.push([next, prev]),
      signal: ac.signal,
    });
    try {

    // 1. Direct endpoints on active Store alpha.
    assert.equal(transport.activeStoreId, 'alpha');
    const helloA = await transport.hello('alpha', ac.signal) as { store_uid: string };
    assert.equal(helloA.store_uid, 'uid-a');
    const readA = await transport.read('alpha', { kind: 'node', id: 'n1' }, ac.signal);
    assert.equal(readA.asOfSeq, 12);
    assert.equal(readA.node?.body.text, 'hydrated');
    await transport.query('alpha', { op: 'active_nodes_page' }, ac.signal);
    const revsA = await transport.tableRevs('alpha', ['nodes'], ac.signal);
    assert.equal(revsA.data.revs?.nodes, 12);
    const projA = await transport.projection('alpha', 'feed', undefined, ac.signal);
    assert.deepEqual(projA.data, { store: 'alpha', count: 1 });

    const blobBytes = Buffer.from('hello-blob');
    const blobSha = createHash('sha256').update(blobBytes).digest('hex');
    await transport.putBlob('alpha', blobBytes, { signal: ac.signal, sha256: blobSha, contentType: 'text/plain' });
    const gotBlob = await transport.getBlob('alpha', blobSha, ac.signal);
    assert.equal(Buffer.from(gotBlob.bytes).toString('utf8'), 'hello-blob');
    await transport.lease('alpha', 'acquire', { namespace: 's1', key: 'k1', holder_boot_id: 'b1', ttl_ms: 5000 }, ac.signal);

    // 2. client_op_id commit + dedupe + probeOp + veto (non-auth 403).
    const c1 = await transport.commit({
      storeId: 'alpha',
      clientOpId: 'op-dedupe-1',
      preconditions: [],
      ops: [{ NodePut: { id: 'n1', tags: [], body: {} } }],
    }, ac.signal);
    assert.equal(c1.ok, true);
    if (c1.ok) assert.equal(c1.headSeq, 13);

    const c2 = await transport.commit({
      storeId: 'alpha',
      clientOpId: 'op-dedupe-1',
      preconditions: [],
      ops: [{ NodePut: { id: 'n1', tags: [], body: {} } }],
    }, ac.signal);
    assert.equal(c2.ok, true);
    if (c2.ok) assert.equal(c2.deduplicated, true);

    const veto = await transport.commit({
      storeId: 'alpha',
      clientOpId: 'op-veto',
      preconditions: [],
      ops: [{ NodePut: { id: 'n1', tags: [], body: {} } }],
    }, ac.signal);
    assert.equal(veto.ok, false);
    if (!veto.ok) assert.equal(veto.kind, 'vetoed');

    const cas = await transport.commit({
      storeId: 'alpha',
      clientOpId: 'op-cas',
      preconditions: [],
      ops: [{ NodePut: { id: 'n1', tags: [], body: {} } }],
    }, ac.signal);
    assert.equal(cas.ok, false);
    if (!cas.ok) {
      assert.equal(cas.kind, 'precondition');
      assert.equal(cas.code, 'E_CAS_CONFLICT');
      assert.equal(cas.serverVersion, 4);
    }

    const upgrade = await transport.commit({
      storeId: 'alpha',
      clientOpId: 'op-upgrade',
      preconditions: [],
      ops: [{ NodePut: { id: 'n1', tags: [], body: {} } }],
    }, ac.signal);
    assert.equal(upgrade.ok, false);
    if (!upgrade.ok) {
      assert.equal(upgrade.kind, 'backend');
      assert.equal(upgrade.code, 'E_UPGRADE_REQUIRED');
    }

    const probe = await transport.probeOp('alpha', 'op-dedupe-1', ac.signal);
    assert.equal(probe.status, 'committed');
    assert.equal((probe as { headSeq?: number }).headSeq, 13);

    // 3. SSE connect -> body_omitted hydration + Last-Event-ID tracking -> server drop -> Last-Event-ID resume -> store_changed clears cursor.
    const eventsA: InboundSyncEvent[] = [];
    transport.connect({ storeId: 'alpha', sinceSeq: 10, shouldHydrate: () => true }, (ev) => eventsA.push(ev), ac.signal);
    await waitFor(() => eventsA.some((e) => e.kind === 'delta' && e.ops.some((op) => op.kind === 'put_node' && op.node.body.text === 'hydrated')), 'alpha body_omitted hydrated');
    assert.equal(transport.lastEventIdFor('alpha'), '12');

    // Drop stream from server side so StoreHttpClient reconnects with Last-Event-ID: 12,
    // receives resync(store_changed) -> clears cursor, then receives id: 15 (non-empty cursor before switching).
    (sseResA as ServerResponse | null)?.end();
    await waitFor(() => eventsA.some((e) => e.kind === 'delta' && e.txSeq === 15), 'alpha post-resync seq 15');
    const sseReq2 = reqLogA.filter((r) => r.url.startsWith('/api/v1/events'))[1];
    assert.equal(sseReq2?.lastId, '12');
    assert.equal(transport.lastEventIdFor('alpha'), '15');

    // 4. Switch to beta: aborts alpha stream, uses tok-beta, zero Last-Event-ID/ETag bleed despite alpha=15.
    transport.switchStore('beta');
    assert.equal(transport.activeStoreId, 'beta');
    assert.deepEqual(switches, [['beta', 'alpha']]);
    await waitFor(() => sseClosedByClientA >= 1, 'alpha SSE aborted on switchStore');

    const eventsB: InboundSyncEvent[] = [];
    transport.connect({ storeId: 'beta', sinceSeq: 0 }, (ev) => eventsB.push(ev), ac.signal);
    await waitFor(() => eventsB.some((e) => e.kind === 'hello' && e.storeId === 'beta'), 'beta SSE hello');
    const projB = await transport.projection('beta', 'feed', undefined, ac.signal);
    assert.deepEqual(projB.data, { store: 'beta', count: 2 });
    const betaEventsReq = reqLogB.find((r) => r.url.startsWith('/api/v1/events'));
    assert.equal(betaEventsReq?.auth, 'Bearer tok-beta');
    assert.equal(betaEventsReq?.lastId, undefined);
    const betaProjReq = reqLogB.find((r) => r.url.startsWith('/api/v1/projections/feed'));
    assert.equal(betaProjReq?.inm, undefined);
    } finally {
      ac.abort();
      transport.close();
    }
  });

  it('clears Last-Event-ID on gap_exceeded/cursor_ahead resync and emits offline on fatal non-auth SSE error', async () => {
    const eventReqs: Array<{ url: string; lastId?: string }> = [];
    let mode: 'gap' | 'forbidden' = 'gap';
    const srv = await startServer((req, res) => {
      if (req.url?.startsWith('/api/v1/events')) {
        eventReqs.push({ url: req.url, lastId: req.headers['last-event-id'] as string | undefined });
        if (mode === 'forbidden') {
          return sendJson(res, 403, { error: 'permission denied' });
        }
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        res.write('event: hello\ndata: {"store_uid":"u1","schema_version":1,"head_seq":500,"events_floor_seq":450}\n\n');
        if (eventReqs.length === 1) {
          res.write('event: store_event\nid: 100\ndata: {"seq":100,"kind":"note.put","actor":"human:alice","target":"n1","payload":{"id":"n1","tags":[],"owner":"human:alice","body":{},"version":1},"created_at":1}\n\n');
          res.write('event: resync\ndata: {"reason":"gap_exceeded","head_seq":500}\n\n');
        }
        res.end();
        return;
      }
      sendJson(res, 404, { error: 'not found' });
    });

    const ac = new AbortController();
    const transport = createDirectStoreTransport({
      pool: new StoreConnectionPool(),
      stores: [{ id: 's1', url: srv.url }],
      authForStore: () => ({ kind: 'bearer', token: 'tok' }),
      signal: ac.signal,
    });
    try {
      const evs1: InboundSyncEvent[] = [];
      const c1 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 99 }, (ev) => evs1.push(ev), c1.signal);
      await waitFor(() => evs1.some((e) => e.kind === 'resync' && e.reason === 'gap_exceeded'), 'gap_exceeded resync');
      c1.abort();
      assert.equal(transport.lastEventIdFor('s1'), '');

      const evs2: InboundSyncEvent[] = [];
      const c2 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 500 }, (ev) => evs2.push(ev), c2.signal);
      await waitFor(() => evs2.some((e) => e.kind === 'hello'), 'post-gap reconnect hello');
      c2.abort();
      const req2 = eventReqs.find((r) => r.url.includes('since_seq=500'));
      assert.ok(req2, 'post-resync connect must send since_seq=500');
      assert.equal(req2.lastId, undefined, 'post-resync connect must not send stale Last-Event-ID');

      mode = 'forbidden';
      const evs3: InboundSyncEvent[] = [];
      const c3 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 500 }, (ev) => evs3.push(ev), c3.signal);
      await waitFor(() => evs3.some((e) => e.kind === 'status' && e.state === 'offline'), 'fatal 403 offline status');
      c3.abort();
    } finally {
      ac.abort();
      transport.close();
    }
  });

  it('fails closed on 401/403 auth errors across read, probeOp, and SSE without tight retry loops', async () => {
    let eventHits = 0;
    const srv = await startServer((req, res) => {
      if (req.url?.startsWith('/api/v1/events')) eventHits++;
      sendJson(res, 401, { ok: false, code: 'E_UNAUTHORIZED', error: 'bad token' });
    });

    const authEvents: string[] = [];
    const inbound: InboundSyncEvent[] = [];
    const ac = new AbortController();
    const transport = createDirectStoreTransport({
      pool: new StoreConnectionPool(),
      stores: [{ id: 's1', url: srv.url }],
      authForStore: () => ({ kind: 'bearer', token: 'expired' }),
      onAuthRequired: (id) => authEvents.push(id),
      signal: ac.signal,
    });

    await assert.rejects(transport.read('s1', { kind: 'node', id: 'n1' }, ac.signal));
    await assert.rejects(transport.probeOp('s1', 'op-auth-check', ac.signal));
    assert.deepEqual(authEvents, ['s1', 's1']);

    transport.connect({ storeId: 's1', sinceSeq: 0 }, (ev) => inbound.push(ev), ac.signal);
    await waitFor(() => inbound.some((e) => e.kind === 'status' && e.state === 'auth_required'), 'auth_required status');
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(eventHits, 1, '401 must fail closed without SSE retry storm');
    ac.abort();
  });

  it('forwards trimmed non-empty rev_epoch on SSE hello/resync and omits the key when absent or blank', async () => {
    let stage = 0;
    const srv = await startServer((req, res) => {
      if (req.url?.startsWith('/api/v1/events')) {
        stage++;
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
        if (stage === 1) {
          res.write('event: hello\ndata: {"store_uid":"uid-1","schema_version":3,"head_seq":10,"events_floor_seq":0,"rev_epoch":"  ep-direct-1  "}\n\n');
          res.write('event: resync\ndata: {"reason":"gap_exceeded","store_uid":"uid-1","schema_version":3,"head_seq":12,"events_floor_seq":1,"rev_epoch":" ep-direct-2 "}\n\n');
        } else if (stage === 2) {
          res.write('event: hello\ndata: {"store_uid":"uid-1","schema_version":3,"head_seq":12,"events_floor_seq":1,"rev_epoch":"   "}\n\n');
          res.write('event: resync\ndata: {"reason":"store_changed","store_uid":"uid-2","schema_version":3,"head_seq":13,"events_floor_seq":0}\n\n');
        } else {
          res.write('event: hello\ndata: {"store_uid":"uid-2","schema_version":3,"head_seq":13,"events_floor_seq":0}\n\n');
        }
        return;
      }
      sendJson(res, 200, { ok: true });
    });

    const ac = new AbortController();
    const transport = createDirectStoreTransport({
      pool: new StoreConnectionPool(),
      stores: [{ id: 's1', url: srv.url }],
      signal: ac.signal,
    });
    try {
      const evs1: InboundSyncEvent[] = [];
      const c1 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 0 }, (ev) => evs1.push(ev), c1.signal);
      await waitFor(() => evs1.some((e) => e.kind === 'resync'), 'stage 1 hello + resync');
      c1.abort();
      const h1 = evs1.find((e): e is Extract<InboundSyncEvent, { kind: 'hello' }> => e.kind === 'hello')!;
      const r1 = evs1.find((e): e is Extract<InboundSyncEvent, { kind: 'resync' }> => e.kind === 'resync')!;
      assert.equal((h1 as { revEpoch?: string }).revEpoch, 'ep-direct-1');
      assert.equal((r1 as { revEpoch?: string }).revEpoch, 'ep-direct-2');

      const evs2: InboundSyncEvent[] = [];
      const c2 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 12 }, (ev) => evs2.push(ev), c2.signal);
      await waitFor(() => evs2.some((e) => e.kind === 'resync'), 'stage 2 blank/absent rev_epoch');
      c2.abort();
      const h2 = evs2.find((e): e is Extract<InboundSyncEvent, { kind: 'hello' }> => e.kind === 'hello')!;
      const r2 = evs2.find((e): e is Extract<InboundSyncEvent, { kind: 'resync' }> => e.kind === 'resync')!;
      assert.equal('revEpoch' in h2, false, 'whitespace rev_epoch must be omitted on hello');
      assert.equal('revEpoch' in r2, false, 'absent rev_epoch must be omitted on resync');

      const evs3: InboundSyncEvent[] = [];
      const c3 = new AbortController();
      transport.connect({ storeId: 's1', sinceSeq: 13 }, (ev) => evs3.push(ev), c3.signal);
      await waitFor(() => evs3.some((e) => e.kind === 'hello'), 'stage 3 omitted rev_epoch');
      c3.abort();
      const h3 = evs3.find((e): e is Extract<InboundSyncEvent, { kind: 'hello' }> => e.kind === 'hello')!;
      assert.equal('revEpoch' in h3, false, 'omitted rev_epoch must not emit undefined key');
    } finally {
      ac.abort();
      transport.close();
    }
  });
});

describe('clients/web/core/sw.ts DENY_RE /stores/ & /config.json bypass (INV-TOPO-15)', () => {
  it('never caches /stores/{id}/*, /config.json, or /api/v1/* responses in Cache Storage', async () => {
    const cachesStore = new Map<string, Map<string, Response>>();
    const mockCaches = {
      async open(name: string) {
        let m = cachesStore.get(name);
        if (!m) cachesStore.set(name, (m = new Map()));
        return {
          async match(req: RequestInfo | URL) { return m!.get(typeof req === 'string' ? req : req.url); },
          async put(req: RequestInfo | URL, res: Response) { m!.set(typeof req === 'string' ? req : req.url, res); },
        };
      },
      async keys() { return [...cachesStore.keys()]; },
      async delete(name: string) { return cachesStore.delete(name); },
    };

    const swRoot = createSwController({
      caches: mockCaches as unknown as CacheStorage,
      fetch: async () => new Response('ok', { status: 200 }),
      origin: 'https://imp.example.test',
      basePath: '',
    });
    assert.notEqual(
      swRoot.handleFetch(new Request('https://imp.example.test/assets/0123456789abcdef/app.js')),
      null,
      'positive control: immutable same-origin asset must be handled by SW',
    );
    for (const url of [
      'https://imp.example.test/stores/alpha',
      'https://imp.example.test/stores/alpha/api/v1/read',
      'https://imp.example.test/stores/team-b/api/v1/events',
      'https://imp.example.test/config.json',
      'https://imp.example.test/api/v1/read',
    ]) {
      assert.equal(swRoot.handleFetch(new Request(url)), null, `SW must bypass ${url}`);
    }

    const swPrefixed = createSwController({
      caches: mockCaches as unknown as CacheStorage,
      fetch: async () => new Response('ok', { status: 200 }),
      origin: 'https://imp.example.test',
      basePath: '/imp',
    });
    assert.notEqual(
      swPrefixed.handleFetch(new Request('https://imp.example.test/imp/assets/0123456789abcdef/app.js')),
      null,
      'positive control: prefixed immutable same-origin asset must be handled by SW',
    );
    assert.equal(
      swPrefixed.handleFetch(new Request('https://imp.example.test/imp/stores/alpha/api/v1/read')),
      null,
      'SW must bypass basePath-prefixed /stores/',
    );
    assert.equal(
      swPrefixed.handleFetch(new Request('https://imp.example.test/imp/config.json')),
      null,
      'SW must bypass basePath-prefixed /config.json',
    );
  });

  it('sw.ts handleFetch converts offline/restart fetch rejections into 503 no-store without rejecting or purging auth', async () => {
    const { createSwController } = await import('../core/sw.ts');
    const puts: string[] = [];
    const msgs: Array<{ type: string }> = [];
    const mockCache = {
      match: async () => undefined,
      put: async (k: RequestInfo | URL) => { puts.push(String(k)); },
      delete: async () => false,
      keys: async () => [],
    };
    const mockCaches = {
      keys: async () => [],
      has: async () => false,
      delete: async () => false,
      open: async () => mockCache,
      match: async () => undefined,
    };
    let syncThrow = false;
    const sw = createSwController({
      caches: mockCaches as unknown as CacheStorage,
      origin: 'https://imp.example.test',
      basePath: '',
      broadcast: (m) => msgs.push(m),
      notifyClient: (_id, m) => msgs.push(m),
      fetch: (() => {
        if (syncThrow) throw new TypeError('Failed to fetch');
        return Promise.reject(new TypeError('Failed to fetch'));
      }) as typeof fetch,
    });

    const assetRes = await sw.handleFetch(new Request('https://imp.example.test/assets/0123456789abcdef/app.js'), 'c1');
    assert.equal(assetRes?.status, 503);
    assert.equal(assetRes?.headers.get('cache-control'), 'no-store');

    syncThrow = true;
    const syncRes = await sw.handleFetch(new Request('https://imp.example.test/assets/0123456789abcdef/chunk.css'), 'c1');
    assert.equal(syncRes?.status, 503);
    assert.equal(syncRes?.headers.get('cache-control'), 'no-store');
    syncThrow = false;

    const navReq = new Request('https://imp.example.test/chat');
    Object.defineProperty(navReq, 'mode', { value: 'navigate' });
    const navRes = await sw.handleFetch(navReq, '', 'c2', Promise.reject(new TypeError('preload failed')));
    assert.equal(navRes?.status, 503);
    assert.equal(navRes?.headers.get('cache-control'), 'no-store');

    assert.deepEqual(puts, [], '503 offline responses must never be cached');
    assert.deepEqual(msgs, [], '503 offline responses must not emit VERSION_MISS or AUTH_PURGED');
    assert.equal(sw.handleFetch(new Request('https://imp.example.test/stores/primary/api/v1/read')), null);
    assert.equal(sw.handleFetch(new Request('https://imp.example.test/api/auth/status')), null);

    // Offline logout still purges auth and resolves to 503 instead of rejecting respondWith.
    const logoutRes = await sw.handleFetch(new Request('https://imp.example.test/api/auth/logout', { method: 'POST' }));
    assert.equal(logoutRes?.status, 503);
    assert.equal(logoutRes?.headers.get('cache-control'), 'no-store');
    assert.ok(msgs.some((m) => m.type === 'AUTH_PURGED'));
  });
});
