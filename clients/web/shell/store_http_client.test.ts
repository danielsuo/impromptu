/**
 * Hermetic unit and wire-parity suite for `clients/web/shell/store_http_client.ts`
 * against a local `node:http` server mirroring `packages/store_http`.
 */

import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import type {AddressInfo} from 'node:net';
import {afterEach, describe, it} from 'node:test';

import {
  type CommitResult,
  type HelloResponse,
  type ResyncReason,
  type SseHeartbeatPayload,
  type SseHelloPayload,
  type SseResyncPayload,
  StoreConnectionPool,
  type StoreEvent,
  StoreHttpClient,
  StoreHttpError,
  loadStoreConfigJson,
  parseStoreConfigJson,
} from './store_http_client.ts';

// Exact CORS_ALLOW_HEADERS from packages/store_http/src/auth.rs.
const CORS_ALLOW_HEADERS = new Set([
  'authorization',
  'content-type',
  'accept',
  'cache-control',
  'last-event-id',
  'idempotency-key',
  'if-none-match',
  'x-impromptu-principal',
  'x-imp-protocol-version',
]);

// Exact CommitRequest fields (deny_unknown_fields) from packages/store_http/src/handlers.rs.
const COMMIT_FIELDS = new Set([
  'caller',
  'preconditions',
  'ops',
  'client_op_id',
  'request_hash',
  'delegated_tags',
  'initiating_principal',
  'provenance',
  'wake_token',
  'caller_privilege',
]);

const CLIENT_OP_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;

const servers: Server[] = [];
afterEach(async () => {
  while (servers.length) {
    const s = servers.pop()!;
    s.closeAllConnections();
    await new Promise<void>((r) => s.close(() => r()));
  }
});

type Handler = (req: IncomingMessage, res: ServerResponse, body: Buffer) => void | Promise<void>;

async function startServer(handler: Handler): Promise<{ url: string; server: Server }> {
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      void Promise.resolve(handler(req, res, Buffer.concat(chunks))).catch((err: unknown) => {
        if (!res.headersSent) {
          res.writeHead(500, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ ok: false, code: 'E_INTERNAL', error: String(err) }));
        } else {
          res.destroy();
        }
      });
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  servers.push(server);
  const { port } = server.address() as AddressInfo;
  return { url: `http://127.0.0.1:${port}`, server };
}

function sendJson(
  res: ServerResponse,
  status: number,
  body: unknown,
  headers: Record<string, string> = {},
): void {
  res.writeHead(status, {
    'content-type': 'application/json',
    'x-imp-protocol-version': '2',
    ...headers,
  });
  res.end(JSON.stringify(body));
}

function syncHeaders(seq = 10, uid = 'uid_alpha_01'): Record<string, string> {
  return {
    'x-imp-store-uid': uid,
    'x-imp-store-schema-version': '3',
    'x-imp-store-seq': String(seq),
    'x-imp-store-floor-seq': '1',
    'x-imp-protocol-version': '2',
  };
}

function sampleHello(overrides: Partial<Record<string, unknown>> = {}): Record<string, unknown> {
  return {
    service: 'impromptu',
    role: 'store',
    instance_id: 'inst_0123456789abcdef01234567',
    display_name: null,
    protocol_version: 2,
    min_protocol_version: 1,
    server_version: '0.1.0',
    store_api_prefix: '/api/v1',
    ui_version: 'none',
    asset_manifest_hash: 'none',
    schema_version: 3,
    min_client_schema: 1,
    base_path: '',
    auth_modes: ['bearer_token', 'cookie'],
    capabilities: ['store.http_v1', 'ops.dedupe_v1', 'blobs.v1', 'projections.v1'],
    limits: { max_blob_bytes: 2_097_152, sse_max_gap: 2_000 },
    push: { enabled: false, modes: [], webpush_vapid_pubkey: null },
    oidc: null,
    ...overrides,
  };
}

function sampleCommitResult(opId: string, deduped = false): CommitResult {
  return {
    nodes: [{ id: 'n1' }],
    edges: [],
    table_rows: [],
    deleted_rows: [],
    events: [{ seq: 11, kind: 'node.put', actor: 'human:alice', target: 'n1', payload: {}, created_at: 1000, client_op_id: opId }],
    head_seq: 11,
    client_op_id: opId,
    ...(deduped ? { deduped: true } : {}),
  };
}

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

async function waitFor(pred: () => boolean, label: string, timeoutMs = 2000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!pred()) {
    if (Date.now() >= deadline) throw new Error(`timed out waiting for: ${label}`);
    await sleep(5);
  }
}

function assertCorsHeaders(init: RequestInit): void {
  const h = new Headers(init.headers);
  for (const key of h.keys()) {
    assert.ok(CORS_ALLOW_HEADERS.has(key.toLowerCase()), `header '${key}' not in CORS_ALLOW_HEADERS`);
  }
}

describe('StoreHttpClient configuration & auth hygiene', () => {
  it('normalizes valid baseUrls and rejects unsafe ones', () => {
    assert.equal(new StoreHttpClient({ baseUrl: '' }).baseUrl, '');
    assert.equal(new StoreHttpClient({ baseUrl: ' / ' }).baseUrl, '');
    assert.equal(new StoreHttpClient({ baseUrl: '/stores/team-a/' }).baseUrl, '/stores/team-a');
    assert.equal(new StoreHttpClient({ baseUrl: 'https://store-a.example:443/' }).baseUrl, 'https://store-a.example');
    assert.equal(new StoreHttpClient({ baseUrl: 'http://127.0.0.1:7710/sub/' }).baseUrl, 'http://127.0.0.1:7710/sub');

    for (const bad of [
      '//evil.example',
      '///',
      '/stores//a',
      '/stores/a//',
      '/stores/../b',
      '/stores/.',
      'https://a.example/x/../y',
      'https://a.example//b',
      'https://a.example?token=x',
      'https://a.example#frag',
      'https://user:pass@a.example',
      'https://@a.example',
      'https://a.example\\b',
      'ftp://a.example',
      'javascript:alert(1)',
      'https://a.example/has space',
      'https://a.example/\x00',
      'relative/path',
    ]) {
      assert.throws(() => new StoreHttpClient({ baseUrl: bad }), `expected rejection for ${JSON.stringify(bad)}`);
    }
  });

  it('validates Bearer tokens and never exposes them on enumerable properties', () => {
    for (const token of ['', '   ', 'a b', 'tok\nx', 'tok\r\nx', 'tok\x00', 'tok\x7f']) {
      assert.throws(() => new StoreHttpClient({ baseUrl: '/stores/a', auth: { kind: 'bearer', token } }));
    }
    const c = new StoreHttpClient({ baseUrl: '/stores/a', auth: { kind: 'bearer', token: '  secret-tok-123  ' } });
    assert.equal(c.hasToken, true);
    assert.equal(c.protocolVersion, 2);
    assert.ok(!JSON.stringify(c).includes('secret-tok-123'));
    assert.deepEqual(Object.keys(c).sort(), ['baseUrl', 'protocolVersion']);

    // Invalid setAuth leaves existing token intact.
    assert.throws(() => c.setAuth({ kind: 'bearer', token: 'bad tok' }));
    assert.equal(c.hasToken, true);
  });

  it('uses credentials omit for Bearer, same-origin for cookie, and only CORS-allowed headers', async () => {
    const seen: Array<{ url: string; init: RequestInit }> = [];
    const { url } = await startServer((req, res) => {
      if (req.url === '/api/hello') return sendJson(res, 200, sampleHello());
      sendJson(res, 200, { revs: {} }, syncHeaders());
    });
    const spy = (input: string, init: RequestInit): Promise<Response> => {
      assertCorsHeaders(init);
      seen.push({ url: input, init });
      return fetch(input, init);
    };

    const bearer = new StoreHttpClient({
      baseUrl: url,
      auth: { kind: 'bearer', token: 'tok-1' },
      principal: 'human:alice',
      fetch: spy,
    });
    await bearer.hello();
    await bearer.tableRevs(['t1']);

    assert.equal(seen[0]!.init.credentials, 'omit');
    assert.equal(new Headers(seen[0]!.init.headers).get('authorization'), null);
    assert.equal(new Headers(seen[0]!.init.headers).get('x-impromptu-principal'), null);
    assert.equal(new Headers(seen[0]!.init.headers).get('x-imp-protocol-version'), '2');

    assert.equal(seen[1]!.init.credentials, 'omit');
    assert.equal(seen[1]!.init.redirect, 'manual');
    assert.equal(new Headers(seen[1]!.init.headers).get('authorization'), 'Bearer tok-1');
    assert.equal(new Headers(seen[1]!.init.headers).get('x-impromptu-principal'), 'human:alice');

    const cookie = new StoreHttpClient({ baseUrl: url, auth: { kind: 'cookie' }, fetch: spy });
    await cookie.hello();
    await cookie.tableRevs(['t1']);
    assert.equal(seen[2]!.init.credentials, 'omit');
    assert.equal(seen[3]!.init.credentials, 'same-origin');
    assert.equal(new Headers(seen[3]!.init.headers).get('authorization'), null);

    const override = new StoreHttpClient({ baseUrl: url, credentials: 'omit', fetch: spy });
    await override.tableRevs(['t1']);
    assert.equal(seen[4]!.init.credentials, 'omit');
  });
});

describe('hello() discovery & 426 version negotiation', () => {
  it('parses HelloResponse v2 without sending credentials', async () => {
    let sawAuth: string | undefined;
    let sawProto: string | undefined;
    const { url } = await startServer((req, res) => {
      assert.equal(req.method, 'GET');
      assert.equal(req.url, '/api/hello');
      sawAuth = req.headers.authorization;
      sawProto = req.headers['x-imp-protocol-version'] as string | undefined;
      sendJson(res, 200, sampleHello());
    });
    const c = new StoreHttpClient({ baseUrl: url, auth: { kind: 'bearer', token: 'no-leak' } });
    const h: HelloResponse = await c.hello();
    assert.equal(sawAuth, undefined);
    assert.equal(sawProto, '2');
    assert.equal(h.service, 'impromptu');
    assert.equal(h.role, 'store');
    assert.equal(h.protocol_version, 2);
    assert.equal(h.min_protocol_version, 1);
    assert.equal(h.store_api_prefix, '/api/v1');
    assert.equal(h.limits.sse_max_gap, 2000);
  });

  it('surfaces typed 426 on HTTP 426 and incompatible/invalid protocol ranges', async () => {
    let mode: 'http426' | 'old' | 'new' | 'inverted' | 'zero' | 'nonint' | 'badsvc' = 'http426';
    const { url } = await startServer((_req, res) => {
      if (mode === 'http426') {
        return sendJson(
          res,
          426,
          { ok: false, code: 'E_UPGRADE_REQUIRED', error: 'unsupported protocol version 2; supported range is 3..=4' },
          { 'x-imp-protocol-version': '4' },
        );
      }
      if (mode === 'old') return sendJson(res, 200, sampleHello({ protocol_version: 1, min_protocol_version: 1 }));
      if (mode === 'new') return sendJson(res, 200, sampleHello({ protocol_version: 4, min_protocol_version: 3 }));
      if (mode === 'inverted') return sendJson(res, 200, sampleHello({ protocol_version: 2, min_protocol_version: 3 }));
      if (mode === 'zero') return sendJson(res, 200, sampleHello({ protocol_version: 2, min_protocol_version: 0 }));
      if (mode === 'nonint') return sendJson(res, 200, sampleHello({ protocol_version: '2', min_protocol_version: 1 }));
      sendJson(res, 200, sampleHello({ service: 'other' }));
    });
    const c = new StoreHttpClient({ baseUrl: url });

    await assert.rejects(c.hello(), (e: unknown) => {
      assert.ok(e instanceof StoreHttpError);
      assert.equal(e.status, 426);
      assert.equal(e.code, 'E_UPGRADE_REQUIRED');
      assert.equal(e.isUpgradeRequired, true);
      assert.equal(e.serverVersion, 4);
      return true;
    });

    for (const [m, sv, mv] of [
      ['old', 1, 1],
      ['new', 4, 3],
      ['inverted', 2, 3],
      ['zero', 2, 0],
      ['nonint', undefined, 1],
    ] as const) {
      mode = m;
      await assert.rejects(c.hello(), (e: unknown) => {
        assert.ok(e instanceof StoreHttpError);
        assert.equal(e.status, 426);
        assert.equal(e.code, 'E_UPGRADE_REQUIRED');
        assert.equal(e.isUpgradeRequired, true);
        assert.equal(e.serverVersion, sv);
        assert.equal(e.minVersion, mv);
        return true;
      });
    }

    mode = 'badsvc';
    await assert.rejects(c.hello(), (e: unknown) => {
      assert.ok(e instanceof StoreHttpError);
      assert.equal(e.status, 502);
      assert.equal(e.isUpgradeRequired, false);
      return true;
    });
  });
});

describe('commit() wire format & idempotent retry safety', () => {
  it('auto-generates client_op_id, retries network drops with identical body, and preserves sync headers', async () => {
    const bodies: string[] = [];
    const { url } = await startServer((req, res, raw) => {
      assert.equal(req.method, 'POST');
      assert.equal(req.url, '/api/v1/commit');
      assert.equal(req.headers['content-type'], 'application/json');
      assert.equal(req.headers.authorization, 'Bearer tok-c');
      assert.equal(req.headers['x-imp-protocol-version'], '2');
      const text = raw.toString('utf8');
      bodies.push(text);
      const parsed = JSON.parse(text) as Record<string, unknown>;
      for (const k of Object.keys(parsed)) {
        assert.ok(COMMIT_FIELDS.has(k), `unexpected CommitRequest field: ${k}`);
      }
      if (bodies.length === 1) {
        // Drop before headers.
        req.socket.destroy();
        return;
      }
      if (bodies.length === 2) {
        // Drop mid-body after 200 chunked headers.
        res.writeHead(200, { 'content-type': 'application/json', 'transfer-encoding': 'chunked' });
        res.write('{"nodes":[');
        setTimeout(() => req.socket.destroy(), 5);
        return;
      }
      sendJson(res, 200, sampleCommitResult(parsed['client_op_id'] as string, true), syncHeaders(11));
    });

    const c = new StoreHttpClient({
      baseUrl: url,
      auth: { kind: 'bearer', token: 'tok-c' },
      retryMs: 5,
      maxRetryMs: 10,
      random: () => 0,
    });
    const out = await c.commit({
      preconditions: [{ NodeVersion: { id: 'n1', expected: 0 } }],
      ops: [{ PutNode: { id: 'n1', tags: ['note'], body: { text: 'hi' } } }],
      provenance: 'directive',
    });

    assert.equal(bodies.length, 3);
    assert.equal(bodies[0], bodies[1]);
    assert.equal(bodies[1], bodies[2]);
    assert.match(out.client_op_id, CLIENT_OP_ID_RE);
    assert.equal(out.data.client_op_id, out.client_op_id);
    assert.equal(out.data.deduped, true);
    assert.equal(out.data.head_seq, 11);
    assert.equal(out.headers.get('x-imp-store-seq'), '11');
    assert.equal(out.headers.get('x-imp-store-uid'), 'uid_alpha_01');
  });

  it('preserves explicit client_op_id, stops after maxRetries, and does not retry malformed 200 JSON', async () => {
    let mode: 'ok' | 'drop' | 'badjson' = 'ok';
    let hits = 0;
    const { url } = await startServer((req, res, raw) => {
      hits++;
      if (mode === 'drop') return void req.socket.destroy();
      if (mode === 'badjson') {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end('{not-json');
        return;
      }
      const parsed = JSON.parse(raw.toString('utf8')) as { client_op_id: string };
      sendJson(res, 200, sampleCommitResult(parsed.client_op_id), syncHeaders(11));
    });
    const c = new StoreHttpClient({ baseUrl: url, retryMs: 1, maxRetryMs: 2 });

    const r = await c.commit({ ops: [], client_op_id: 'op:custom_1.0' });
    assert.equal(r.client_op_id, 'op:custom_1.0');
    assert.equal(hits, 1);

    mode = 'drop';
    hits = 0;
    await assert.rejects(c.commit({ ops: [] }, { maxRetries: 1 }));
    assert.equal(hits, 2);

    mode = 'badjson';
    hits = 0;
    await assert.rejects(c.commit({ ops: [] }, { maxRetries: 3 }), SyntaxError);
    assert.equal(hits, 1);
  });

  it('never retries 400/401/403/409/426/500 or non-JSON error responses', async () => {
    const cases: Array<{ status: number; code: string; func?: string; raw?: string }> = [
      { status: 400, code: 'E_VALIDATION' },
      { status: 401, code: 'E_UNAUTHORIZED' },
      { status: 403, code: 'E_PERMISSION_DENIED' },
      { status: 403, code: 'E_VETOED', func: 'guard.policy' },
      { status: 409, code: 'E_PRECONDITION_FAILED' },
      { status: 409, code: 'E_IDEMPOTENCY_MISMATCH' },
      { status: 426, code: 'E_UPGRADE_REQUIRED' },
      { status: 500, code: 'E_INTERNAL' },
      { status: 401, code: 'E_UNAUTHORIZED', raw: 'plain unauthorized' },
      { status: 403, code: 'E_PERMISSION_DENIED', raw: 'plain forbidden' },
      { status: 426, code: 'E_UPGRADE_REQUIRED', raw: 'plain upgrade' },
      { status: 500, code: 'E_INTERNAL', raw: '<html>boom</html>' },
    ];
    let cur = cases[0]!;
    let hits = 0;
    const { url } = await startServer((_req, res) => {
      hits++;
      if (cur.raw !== undefined) {
        res.writeHead(cur.status, { 'content-type': 'text/plain', 'x-imp-protocol-version': '2' });
        res.end(cur.raw);
        return;
      }
      sendJson(res, cur.status, {
        ok: false,
        code: cur.code,
        error: `err-${cur.code}`,
        ...(cur.func ? { func: cur.func } : {}),
      });
    });
    const c = new StoreHttpClient({ baseUrl: url, retryMs: 1, maxRetryMs: 2 });

    for (const tc of cases) {
      cur = tc;
      hits = 0;
      await assert.rejects(c.commit({ ops: [] }, { maxRetries: 4 }), (e: unknown) => {
        assert.ok(e instanceof StoreHttpError);
        assert.equal(e.status, tc.status);
        assert.equal(e.code, tc.code);
        assert.equal(e.func, tc.func);
        assert.equal(e.serverVersion, 2);
        assert.equal(e.isUpgradeRequired, tc.status === 426);
        assert.equal(e.message, tc.raw !== undefined ? `HTTP ${tc.status}` : `err-${tc.code}`);
        return true;
      });
      assert.equal(hits, 1, `expected 0 retries for ${tc.status} ${tc.code}`);
    }
  });

  it('aborts cleanly during commit retry backoff and refuses 302 redirects', async () => {
    let targetHits = 0;
    const target = await startServer((_req, res) => {
      targetHits++;
      sendJson(res, 200, sampleCommitResult('nope'));
    });

    let mode: 'drop' | 'redir' = 'drop';
    let hits = 0;
    const { url } = await startServer((req, res) => {
      hits++;
      if (mode === 'drop') return void req.socket.destroy();
      res.writeHead(302, { location: `${target.url}/api/v1/commit` });
      res.end();
    });

    const c = new StoreHttpClient({
      baseUrl: url,
      auth: { kind: 'bearer', token: 'secret-a' },
      retryMs: 5000,
      maxRetryMs: 5000,
    });
    const ac = new AbortController();
    const p = c.commit({ ops: [] }, { signal: ac.signal, maxRetries: 3 });
    await waitFor(() => hits === 1, 'first commit attempt');
    await sleep(15);
    ac.abort();
    await assert.rejects(p, (e: unknown) => e instanceof Error && e.name === 'AbortError');
    assert.equal(hits, 1);

    mode = 'redir';
    hits = 0;
    await assert.rejects(c.commit({ ops: [] }, { maxRetries: 3 }), (e: unknown) => {
      assert.ok(e instanceof StoreHttpError);
      assert.equal(e.status, 302);
      assert.equal(e.code, 'E_PERMISSION_DENIED');
      return true;
    });
    assert.equal(hits, 1);
    assert.equal(targetHits, 0);
  });
});

describe('read/query/tableRevs/projection & weak ETag LRU cache', () => {
  it('matches exact routes/envelopes, short-circuits 304, updates on ETag change, and handles {} vs null', async () => {
    let rev = 1;
    let seq = 10;
    let strongOn304 = false;
    const seen: Array<{ method: string; url: string; inm: string | undefined; body: unknown }> = [];
    const { url } = await startServer((req, res, raw) => {
      const body = raw.length ? (JSON.parse(raw.toString('utf8')) as Record<string, unknown>) : null;
      const inm = req.headers['if-none-match'];
      seen.push({ method: req.method!, url: req.url!, inm, body });
      const etag = `W/"dom:uid_alpha_01:v1:${rev}:0:q1"`;
      if (inm === etag) {
        res.writeHead(304, {
          etag: strongOn304 ? etag.slice(2) : etag,
          'cache-control': 'private, no-cache',
          ...syncHeaders(seq),
        });
        res.end();
        return;
      }
      if (req.url === '/api/v1/read') {
        if (body?.['op'] === 'table_revs') {
          return sendJson(res, 200, { revs: { items: rev } }, { etag, ...syncHeaders(seq) });
        }
        return sendJson(res, 200, { result: { rev, op: body?.['op'] }, body_truncated: true }, { etag, ...syncHeaders(seq) });
      }
      if (req.url === '/api/v1/query') {
        return sendJson(res, 200, { result: { items: [rev], exhausted: true } }, { etag, ...syncHeaders(seq) });
      }
      if (req.url === '/api/v1/table_revs') {
        assert.deepEqual(Object.keys(body!), ['tables']);
        const tables = body!['tables'] as string[];
        const revs = tables[0] === 'none' ? null : {};
        return sendJson(res, 200, { revs }, { etag, ...syncHeaders(seq) });
      }
      if (req.url?.startsWith('/api/v1/projections/')) {
        return sendJson(res, 200, { view: req.url, rev }, { etag, ...syncHeaders(seq) });
      }
      sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'not found' });
    });

    const c = new StoreHttpClient({ baseUrl: url, auth: { kind: 'bearer', token: 'tok' } });

    // read: 200 -> 304 (weak) -> 304 (strong match) -> 200 (new ETag)
    const rReq = { op: 'read', read: { Node: { id: 'n1' } }, fields: ['/title'], max_body_bytes: 256 } as const;
    const r1 = await c.read<{ rev: number; op: string }>(rReq);
    assert.equal(r1.fromCache, false);
    assert.deepEqual(r1.data, { result: { rev: 1, op: 'read' }, body_truncated: true });
    assert.equal(r1.etag, 'W/"dom:uid_alpha_01:v1:1:0:q1"');

    seq = 12;
    const r2 = await c.read<{ rev: number; op: string }>(rReq);
    assert.equal(r2.fromCache, true);
    assert.deepEqual(r2.data, r1.data);
    assert.equal(r2.headers.get('x-imp-store-seq'), '12');
    assert.equal(seen[1]!.inm, r1.etag);

    strongOn304 = true;
    const r3 = await c.read<{ rev: number; op: string }>(rReq);
    assert.equal(r3.fromCache, true);
    assert.equal(r3.etag, '"dom:uid_alpha_01:v1:1:0:q1"');
    strongOn304 = false;

    rev = 2;
    const r4 = await c.read<{ rev: number; op: string }>(rReq);
    assert.equal(r4.fromCache, false);
    assert.equal(r4.data.result.rev, 2);
    assert.equal(r4.etag, 'W/"dom:uid_alpha_01:v1:2:0:q1"');

    // read variants
    const rt = await c.read({ op: 'try_read_table', spec: { name: 't' }, read: { TableGet: {} } });
    assert.equal(rt.fromCache, false);
    const rr = await c.read({ op: 'table_revs', tables: ['items'] });
    assert.deepEqual(rr.data, { revs: { items: 2 } });

    // query variants + 304
    const q1 = await c.query({ op: 'tagged_page', query: { tag: 'note', limit: 10 } });
    const q2 = await c.query({ op: 'tagged_page', query: { tag: 'note', limit: 10 } });
    assert.equal(q1.fromCache, false);
    assert.equal(q2.fromCache, true);
    await c.query({ op: 'incoming_tree', query: { root_id: 'n1', max_nodes: 50 } });
    await c.query({ op: 'active_nodes_page', after_id: null, limit: 20 });

    // tableRevs preserves {} vs null
    const trEmpty = await c.tableRevs([]);
    const trEmptyHit = await c.tableRevs([]);
    const trNull = await c.tableRevs(['none']);
    assert.deepEqual(trEmpty.data, { revs: {} });
    assert.equal(trEmptyHit.fromCache, true);
    assert.deepEqual(trNull.data, { revs: null });

    // projection sorts query params and shares cache entry
    const p1 = await c.projection<{ view: string; rev: number }>('summary.v1', { b: '2', a: '1' });
    const p2 = await c.projection<{ view: string; rev: number }>('summary.v1', { a: '1', b: '2' });
    assert.equal(p1.fromCache, false);
    assert.equal(p1.data.view, '/api/v1/projections/summary.v1?a=1&b=2');
    assert.equal(p2.fromCache, true);

    // projection path-segment safety
    for (const bad of ['', '.', '..']) {
      await assert.rejects(c.projection(bad));
    }
    const pEnc = await c.projection<{ view: string }>('a/b');
    assert.equal(pEnc.data.view, '/api/v1/projections/a%2Fb');
  });

  it('rejects mismatched/unsolicited 304, skips no-store/missing ETag, and evicts on 401/403', async () => {
    let mode: 'ok' | 'mismatch304' | 'raw304' | 'nostore' | 'noetag' | '403' = 'raw304';
    const { url } = await startServer((_req, res) => {
      if (mode === 'raw304') {
        res.writeHead(304, { etag: 'W/"x"' });
        return void res.end();
      }
      if (mode === 'ok') return sendJson(res, 200, { v: 1 }, { etag: 'W/"e1"', 'cache-control': 'private, no-cache' });
      if (mode === 'mismatch304') {
        res.writeHead(304, { etag: 'W/"other"' });
        return void res.end();
      }
      if (mode === 'nostore') return sendJson(res, 200, { v: 2 }, { etag: 'W/"e2"', 'cache-control': 'private, NO-STORE' });
      if (mode === 'noetag') return sendJson(res, 200, { v: 3 }, { 'cache-control': 'private, no-cache' });
      sendJson(res, 403, { ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' });
    });
    const c = new StoreHttpClient({ baseUrl: url });

    await assert.rejects(c.projection('p'), (e: unknown) => e instanceof StoreHttpError && e.status === 304 && e.code === 'E_INTERNAL');

    mode = 'ok';
    await c.projection('p');
    assert.equal(c.cacheSize, 1);

    mode = 'mismatch304';
    await assert.rejects(c.projection('p'), (e: unknown) => e instanceof StoreHttpError && e.status === 304);
    assert.equal(c.cacheSize, 0);

    mode = 'ok';
    await c.projection('p');
    mode = 'nostore';
    await c.projection('p');
    assert.equal(c.cacheSize, 0);

    mode = 'ok';
    await c.projection('p');
    mode = 'noetag';
    await c.projection('p');
    assert.equal(c.cacheSize, 0);

    mode = 'ok';
    await c.projection('p');
    mode = '403';
    await assert.rejects(c.projection('p'), (e: unknown) => e instanceof StoreHttpError && e.status === 403);
    assert.equal(c.cacheSize, 0);
  });

  it('enforces bounded LRU eviction (default 128, refresh on 304, and maxEntries=0)', async () => {
    const inms: Array<string | undefined> = [];
    const { url } = await startServer((req, res) => {
      const inm = req.headers['if-none-match'];
      inms.push(inm);
      const etag = `W/"${req.url}"`;
      if (inm === etag) {
        res.writeHead(304, { etag });
        return void res.end();
      }
      sendJson(res, 200, { u: req.url }, { etag });
    });

    const small = new StoreHttpClient({ baseUrl: url, maxEntries: 2 });
    await small.projection('a');
    await small.projection('b');
    assert.equal((await small.projection('a')).fromCache, true); // refreshes 'a'; 'b' is now LRU
    await small.projection('c'); // evicts 'b'
    assert.equal(small.cacheSize, 2);
    assert.equal((await small.projection('a')).fromCache, true);
    assert.equal((await small.projection('b')).fromCache, false);

    const off = new StoreHttpClient({ baseUrl: url, maxEntries: 0 });
    await off.projection('a');
    assert.equal(off.cacheSize, 0);
    assert.equal((await off.projection('a')).fromCache, false);

    const def = new StoreHttpClient({ baseUrl: url });
    for (let i = 0; i < 129; i++) await def.projection(`p${i}`);
    assert.equal(def.cacheSize, 128);
    inms.length = 0;
    assert.equal((await def.projection('p0')).fromCache, false);
    assert.equal(inms[0], undefined);
    assert.equal((await def.projection('p128')).fromCache, true);
  });

  it('prevents stale in-flight reads from populating cache after clearCache() or setAuth()', async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const c = new StoreHttpClient({
      baseUrl: 'http://store.example',
      auth: { kind: 'bearer', token: 'viewer-a' },
      fetch: async () => {
        await gate;
        return new Response(JSON.stringify({ secret: 'a' }), {
          status: 200,
          headers: { 'content-type': 'application/json', etag: 'W/"va"' },
        });
      },
    });
    const pending = c.projection('inbox');
    c.setAuth({ kind: 'bearer', token: 'viewer-b' });
    release();
    await pending;
    assert.equal(c.cacheSize, 0);
  });
});

describe('putBlob() and getBlob()', () => {
  it('uploads via PUT /api/v1/blobs/{sha256} and POST /api/v1/blobs, and downloads raw bytes', async () => {
    const store = new Map<string, { data: Buffer; mime: string }>();
    const { url } = await startServer((req, res, body) => {
      if (req.method === 'POST' && req.url === '/api/v1/blobs') {
        const sha = createHash('sha256').update(body).digest('hex');
        const mime = req.headers['content-type'] ?? 'application/octet-stream';
        const created = !store.has(sha);
        if (created) store.set(sha, { data: body, mime });
        return sendJson(res, created ? 201 : 200, { id: sha, sha256: sha, mime_type: mime, size_bytes: body.length, created });
      }
      if (req.url?.startsWith('/api/v1/blobs/')) {
        const sha = req.url.slice('/api/v1/blobs/'.length);
        if (req.method === 'PUT') {
          if (body.length > 64) {
            return sendJson(res, 413, { ok: false, code: 'E_PAYLOAD_TOO_LARGE', error: 'too large' });
          }
          const mime = req.headers['content-type'] ?? 'application/octet-stream';
          const created = !store.has(sha);
          if (created) store.set(sha, { data: body, mime });
          return sendJson(res, created ? 201 : 200, { id: sha, sha256: sha, mime_type: mime, size_bytes: body.length, created });
        }
        if (req.method === 'GET') {
          assert.equal(req.headers.accept, '*/*');
          const entry = store.get(sha);
          if (!entry) return sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'blob not found' });
          res.writeHead(200, {
            'content-type': entry.mime,
            etag: `"${sha}"`,
            'x-content-type-options': 'nosniff',
            'content-disposition': 'attachment',
            'content-security-policy': 'sandbox',
          });
          res.end(entry.data);
          return;
        }
      }
      sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'not found' });
    });

    const c = new StoreHttpClient({ baseUrl: url, auth: { kind: 'bearer', token: 'tok-b' } });
    const bytes = new Uint8Array([0x00, 0x89, 0x50, 0x4e, 0x47, 0xff, 0x80]);
    const sha = createHash('sha256').update(bytes).digest('hex');

    const m1 = await c.putBlob(bytes, { sha256: sha, contentType: 'image/png' });
    assert.deepEqual(m1, { id: sha, sha256: sha, mime_type: 'image/png', size_bytes: 7, created: true });
    const m2 = await c.putBlob(bytes, { sha256: sha, contentType: 'image/png' });
    assert.equal(m2.created, false);

    const got = await c.getBlob(sha);
    assert.deepEqual(got.bytes, bytes);
    assert.equal(got.contentType, 'image/png');
    assert.equal(got.etag, `"${sha}"`);
    assert.equal(c.cacheSize, 0);

    const posted = await c.putBlob(new Uint8Array([1, 2, 3]));
    assert.equal(posted.mime_type, 'application/octet-stream');
    assert.equal(posted.size_bytes, 3);
    assert.equal(posted.created, true);

    await assert.rejects(c.getBlob('0'.repeat(64)), (e: unknown) => e instanceof StoreHttpError && e.status === 404 && e.code === 'E_NOT_FOUND');
    await assert.rejects(c.putBlob(new Uint8Array(65), { sha256: sha }), (e: unknown) => e instanceof StoreHttpError && e.status === 413 && e.code === 'E_PAYLOAD_TOO_LARGE');
    for (const bad of ['', '.', '..']) {
      await assert.rejects(c.getBlob(bad));
      await assert.rejects(c.putBlob(bytes, { sha256: bad }));
    }
  });
});

describe('openEventStream() SSE parsing, resume, resync & teardown', () => {
  it('handles split BOM, mid-UTF8, mid-line, split CRLF, multi-line data, comments, NUL id, and hello without id', async () => {
    const hellos: SseHelloPayload[] = [];
    const events: Array<{ ev: StoreEvent; id: string }> = [];
    const heartbeats: SseHeartbeatPayload[] = [];
    const seenReqs: Array<{ url: string; auth: string | undefined; lastId: string | undefined; proto: string | undefined }> = [];

    const { url } = await startServer(async (req, res) => {
      seenReqs.push({
        url: req.url!,
        auth: req.headers.authorization,
        lastId: req.headers['last-event-id'] as string | undefined,
        proto: req.headers['x-imp-protocol-version'] as string | undefined,
      });
      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'cache-control': 'no-cache, no-store',
        'x-imp-protocol-version': '2',
      });
      if (seenReqs.length === 1) {
        // Split UTF-8 BOM + comment + hello (no id:) + CRLF-split + multi-line data + 4-byte emoji & CJK.
        const payload =
          ':keepalive\n\n' +
          'event: hello\n' +
          'data: {"store_uid":"u1","schema_version":3,"head_seq":9,"events_floor_seq":0,"rev_epoch":"r1"}\n\n' +
          'event: store_event\r\n' +
          'id: 5\r\n' +
          'id: 99\0ignored\r\n' +
          'data: {"seq":5,"kind":"note.put","actor":"human:a","target":"n1",\r\n' +
          'data:  "payload":{"text":"hi 😀 漢字"},"created_at":42}\r\n\r\n' +
          'event: heartbeat\nid: 6\ndata: {"head_seq":6}\n\n' +
          // Incomplete frame before disconnect must NOT advance lastEventId to 7.
          'event: store_event\nid: 7\ndata: {"seq":7';
        const full = Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(payload, 'utf8')]);
        // Cut specifically mid-BOM, mid-CRLF, and mid-emoji (1-2 byte slices around them, then small chunks).
        const emojiIdx = full.indexOf(Buffer.from('😀', 'utf8'));
        const crlfIdx = full.indexOf(Buffer.from('\r\n', 'utf8'));
        const cuts = [0, 2, crlfIdx + 1, emojiIdx + 2, emojiIdx + 3, emojiIdx + 6, full.length];
        for (let i = 0; i < cuts.length - 1; i++) {
          res.write(full.subarray(cuts[i]!, cuts[i + 1]!));
          await sleep(2);
        }
        res.end();
        return;
      }
      // Second connection: hello without id must keep lastEventId === '6', then deliver seq 7.
      res.write('event: hello\ndata: {"store_uid":"u1","schema_version":3,"head_seq":9,"events_floor_seq":0,"rev_epoch":"r1"}\n\n');
      res.write('event: store_event\nid: 7\ndata: {"seq":7,"kind":"note.put","actor":"agent:b","target":"n2","payload":{},"created_at":43}\n\n');
    });

    const c = new StoreHttpClient({
      baseUrl: url,
      auth: { kind: 'bearer', token: 'sse-tok' },
      retryMs: 5,
      maxRetryMs: 10,
      random: () => 0,
    });
    const lastIdAtHello: string[] = [];
    const stream = c.openEventStream({
      query: {
        since_seq: 0,
        store_uid: 'u1',
        schema_version: 3,
        handles: ['human:a', 'agent:b'],
        filter: { include_prefixes: ['note.'] },
      },
      onHello: (h) => {
        hellos.push(h);
        lastIdAtHello.push(stream.lastEventId);
      },
      onEvent: (ev, id) => events.push({ ev, id }),
      onHeartbeat: (hb) => heartbeats.push(hb),
    });

    await waitFor(() => events.length === 2, 'reconnected event 7');
    stream.close();
    assert.equal(await stream.done, null);
    assert.equal(stream.closed, true);

    assert.equal(seenReqs[0]!.auth, 'Bearer sse-tok');
    assert.equal(seenReqs[0]!.proto, '2');
    assert.equal(seenReqs[0]!.lastId, undefined);
    const q0 = new URL(seenReqs[0]!.url, 'http://x').searchParams;
    assert.equal(q0.get('since_seq'), '0');
    assert.equal(q0.get('store_uid'), 'u1');
    assert.equal(q0.get('schema_version'), '3');
    assert.equal(q0.get('handles'), 'human:a,agent:b');
    assert.equal(q0.get('include_tags'), null);
    assert.deepEqual(JSON.parse(q0.get('filter')!), { include_prefixes: ['note.'] });

    assert.equal(seenReqs[1]!.lastId, '6');
    assert.equal(new URL(seenReqs[1]!.url, 'http://x').searchParams.get('since_seq'), null);

    assert.deepEqual(lastIdAtHello, ['', '6']);
    assert.equal(hellos.length, 2);
    assert.equal(events[0]!.id, '5');
    assert.deepEqual(events[0]!.ev.payload, { text: 'hi 😀 漢字' });
    assert.deepEqual(heartbeats, [{ head_seq: 6 }]);
    assert.equal(events[1]!.id, '7');
  });

  it('preserves id: 0, drops empty id: on reconnect, and does not advance id on malformed JSON', async () => {
    const lastIds: Array<string | undefined> = [];
    const errors: boolean[] = [];
    const { url } = await startServer((req, res) => {
      lastIds.push(req.headers['last-event-id'] as string | undefined);
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      if (lastIds.length === 1) {
        res.write('event: heartbeat\nid: 0\ndata: {"head_seq":0}\n\n');
        res.write('event: store_event\nid: 2\ndata: {broken\n\n');
        return;
      }
      if (lastIds.length === 2) {
        res.write('event: heartbeat\nid:\ndata: {"head_seq":0}\n\n');
        res.end();
        return;
      }
      res.write('event: heartbeat\nid: 3\ndata: {"head_seq":3}\n\n');
    });

    const c = new StoreHttpClient({ baseUrl: url, retryMs: 2, maxRetryMs: 5, random: () => 0 });
    const s = c.openEventStream({ onError: (_e, fatal) => errors.push(fatal) });
    await waitFor(() => lastIds.length === 3 && s.lastEventId === '3', '3rd connect');
    s.close();
    await s.done;

    assert.deepEqual(lastIds, [undefined, '0', undefined]);
    assert.deepEqual(errors, [false]);
  });

  it('dispatches resync deterministically, clears cache on *_changed, and supports cookie mode', async () => {
    const reasons: ResyncReason[] = [
      'gap_exceeded',
      'cursor_ahead',
      'store_changed',
      'schema_changed',
      'acl_changed',
    ];
    let curReason: ResyncReason = 'gap_exceeded';
    let sawCookie = '';
    const { url } = await startServer((req, res) => {
      if (req.url === '/api/v1/projections/p') {
        return sendJson(res, 200, { ok: true }, { etag: 'W/"p1"' });
      }
      sawCookie = req.headers.cookie ?? '';
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const payload: SseResyncPayload = {
        store_uid: 'u2',
        schema_version: 4,
        rev_epoch: 'r2',
        requested_since: 1,
        head_seq: 50,
        events_floor_seq: 40,
        max_gap: 2000,
        reason: curReason,
      };
      res.write(`event: resync\nid: 50\ndata: ${JSON.stringify(payload)}\n\n`);
    });

    const c = new StoreHttpClient({
      baseUrl: url,
      auth: { kind: 'cookie' },
      fetch: (input, init) => {
        assert.equal(init.credentials, 'same-origin');
        assertCorsHeaders(init);
        const h = new Headers(init.headers);
        h.set('cookie', 'imp_ui_session=sess-1');
        return fetch(input, { ...init, headers: h });
      },
    });

    for (const reason of reasons) {
      curReason = reason;
      await c.projection('p');
      assert.equal(c.cacheSize, 1);
      let got: { reason: ResyncReason; payload: SseResyncPayload } | undefined;
      const s = c.openEventStream({
        onResync: (r, p) => {
          got = { reason: r, payload: p };
          s.close();
        },
      });
      assert.equal(await s.done, null);
      assert.equal(got?.reason, reason);
      assert.equal(got?.payload.head_seq, 50);
      assert.equal(s.lastEventId, '50');
      assert.equal(c.cacheSize, reason.endsWith('_changed') ? 0 : 1, `cache after ${reason}`);
    }
    assert.equal(sawCookie, 'imp_ui_session=sess-1');
  });

  it('stops immediately on fatal 400/401/403/426/204/302 without retry storm', async () => {
    for (const [status, code] of [
      [400, 'E_VALIDATION'],
      [401, 'E_UNAUTHORIZED'],
      [403, 'E_PERMISSION_DENIED'],
      [426, 'E_UPGRADE_REQUIRED'],
      [204, 'E_INTERNAL'],
      [302, 'E_PERMISSION_DENIED'],
    ] as const) {
      let hits = 0;
      const { url } = await startServer((_req, res) => {
        hits++;
        if (status === 204) {
          res.writeHead(204);
          return void res.end();
        }
        if (status === 302) {
          res.writeHead(302, { location: 'http://127.0.0.1:1/other' });
          return void res.end();
        }
        sendJson(res, status, { ok: false, code, error: `stop-${status}` });
      });

      const c = new StoreHttpClient({ baseUrl: url, retryMs: 1, maxRetryMs: 2 });
      let closedInCb = false;
      let cbErr: unknown;
      let cbFatal = false;
      const s = c.openEventStream({
        onError: (err, fatal) => {
          closedInCb = s.closed;
          cbErr = err;
          cbFatal = fatal;
        },
      });
      const doneErr = await s.done;
      await sleep(15);
      assert.equal(hits, 1, `expected 1 attempt for ${status}`);
      assert.equal(closedInCb, true);
      assert.equal(cbFatal, true);
      assert.ok(doneErr instanceof StoreHttpError);
      assert.equal(doneErr, cbErr);
      assert.equal(doneErr.status, status);
      assert.equal(doneErr.code, code);
    }
  });

  it('retries 500 with bounded jittered exponential backoff and respects AbortSignal teardown', async () => {
    const delays: number[] = [];
    const origSetTimeout = globalThis.setTimeout;
    let hits = 0;
    const rands = [0, 1, 99, -5]; // clamped to [0, 1]
    const c = new StoreHttpClient({
      baseUrl: 'http://store.example',
      retryMs: 100,
      maxRetryMs: 250,
      random: () => rands.shift() ?? 0.5,
      fetch: async () => {
        hits++;
        if (hits <= 4) {
          return new Response(JSON.stringify({ ok: false, code: 'E_INTERNAL', error: 'err' }), {
            status: 500,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ ok: false, code: 'E_UNAUTHORIZED', error: 'done' }), {
          status: 401,
          headers: { 'content-type': 'application/json' },
        });
      },
    });

    globalThis.setTimeout = ((fn: () => void, ms?: number) => {
      delays.push(ms ?? 0);
      return origSetTimeout(fn, 0);
    }) as typeof setTimeout;
    try {
      const s = c.openEventStream();
      const err = await s.done;
      assert.equal(err?.status, 401);
    } finally {
      globalThis.setTimeout = origSetTimeout;
    }
    // n=0: cap=100, j=0 -> 50; n=1: cap=200, j=1 -> 200; n=2: cap=250, j=1 -> 250; n=3: cap=250, j=0 -> 125
    assert.deepEqual(delays, [50, 200, 250, 125]);

    // Pre-aborted signal makes 0 requests.
    let preHits = 0;
    const preAc = new AbortController();
    preAc.abort();
    const c2 = new StoreHttpClient({
      baseUrl: 'http://store.example',
      fetch: async () => {
        preHits++;
        throw new Error('should not run');
      },
    });
    const preStream = c2.openEventStream({ signal: preAc.signal });
    assert.equal(preStream.closed, true);
    assert.equal(await preStream.done, null);
    assert.equal(preHits, 0);

    // Closing inside onEvent stops remaining frames in the same chunk; aborting mid-backoff exits fast.
    let serverHits = 0;
    const { url } = await startServer((_req, res) => {
      serverHits++;
      if (serverHits === 1) {
        res.writeHead(200, { 'content-type': 'text/event-stream' });
        res.write(
          'event: store_event\nid: 1\ndata: {"seq":1,"kind":"k","actor":"a","target":"t","payload":null,"created_at":1}\n\n' +
          'event: store_event\nid: 2\ndata: {"seq":2,"kind":"k","actor":"a","target":"t","payload":null,"created_at":2}\n\n',
        );
        return;
      }
      sendJson(res, 500, { ok: false, code: 'E_INTERNAL', error: 'down' });
    });
    const c3 = new StoreHttpClient({ baseUrl: url, retryMs: 5000, maxRetryMs: 5000 });
    const seqs: number[] = [];
    const s1 = c3.openEventStream({
      onEvent: (ev) => {
        seqs.push(ev.seq);
        s1.close();
      },
    });
    assert.equal(await s1.done, null);
    assert.deepEqual(seqs, [1]);

    const ac = new AbortController();
    const s2 = c3.openEventStream({ signal: ac.signal });
    await waitFor(() => serverHits === 2, '500 before backoff');
    await sleep(10);
    ac.abort();
    assert.equal(await s2.done, null);
    assert.equal(serverHits, 2);
  });

  it('honors Retry-After on 429/503, clears pending SSE reconnect timer on close() and pool.dispose()', async () => {
    const delays: number[] = [];
    const cleared: unknown[] = [];
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    let hits = 0;
    const c = new StoreHttpClient({
      baseUrl: 'http://store.example',
      retryMs: 25,
      maxRetryMs: 100,
      random: () => 0,
      fetch: async () => {
        hits++;
        if (hits === 1) {
          return new Response(JSON.stringify({ ok: false, code: 'E_UNAVAILABLE', error: 'rate' }), {
            status: 429,
            headers: { 'content-type': 'application/json', 'retry-after': '2' },
          });
        }
        if (hits === 2) {
          return new Response(JSON.stringify({ ok: false, code: 'E_UNAVAILABLE', error: 'busy' }), {
            status: 503,
            headers: { 'content-type': 'application/json', 'retry-after': '5' },
          });
        }
        return new Response(JSON.stringify({ ok: false, code: 'E_PERMISSION_DENIED', error: 'revoked' }), {
          status: 403,
          headers: { 'content-type': 'application/json' },
        });
      },
    });

    globalThis.setTimeout = ((fn: () => void, ms?: number) => {
      delays.push(ms ?? 0);
      return origSetTimeout(fn, 0);
    }) as typeof setTimeout;
    try {
      const err = await c.openEventStream().done;
      assert.equal(err?.status, 403);
      assert.equal(hits, 3);
    } finally {
      globalThis.setTimeout = origSetTimeout;
    }
    assert.deepEqual(delays, [2000, 5000]);

    // Pending reconnect timer is explicitly cleared via clearTimeout on stream.close() and pool.dispose().
    const activeTimers = new Set<unknown>();
    globalThis.setTimeout = ((fn: () => void, ms?: number) => {
      const id = origSetTimeout(() => {
        activeTimers.delete(id);
        fn();
      }, ms);
      if ((ms ?? 0) >= 1000) activeTimers.add(id);
      return id;
    }) as typeof setTimeout;
    globalThis.clearTimeout = ((id: ReturnType<typeof setTimeout>) => {
      activeTimers.delete(id);
      cleared.push(id);
      return origClearTimeout(id);
    }) as typeof clearTimeout;
    try {
      const pool = new StoreConnectionPool();
      const sClient = pool.register('s1', {
        baseUrl: 'http://store.example',
        retryMs: 60_000,
        maxRetryMs: 60_000,
        fetch: async () =>
          new Response(JSON.stringify({ ok: false, code: 'E_UNAVAILABLE', error: 'wait' }), {
            status: 503,
            headers: { 'content-type': 'application/json', 'retry-after': '30' },
          }),
      });
      const st1 = sClient.openEventStream();
      await waitFor(() => activeTimers.size > 0, 'reconnect timer armed for close()');
      st1.close();
      assert.equal(await st1.done, null);
      assert.equal(activeTimers.size, 0);

      const st2 = sClient.openEventStream();
      await waitFor(() => activeTimers.size > 0, 'reconnect timer armed for pool.dispose()');
      pool.dispose();
      assert.equal(await st2.done, null);
      assert.equal(activeTimers.size, 0);
      assert.ok(cleared.length >= 2);
    } finally {
      globalThis.setTimeout = origSetTimeout;
      globalThis.clearTimeout = origClearTimeout;
    }
  });

  it('supports probeOp() and lease() against store_http wire contracts', async () => {
    const { url } = await startServer((req, res, body) => {
      if (req.url === '/api/v1/ops/op-pending') {
        return sendJson(res, 202, { record: { client_op_id: 'op-pending', status: 'pending', boot_id: 'b1' } });
      }
      if (req.url === '/api/v1/ops/op-committed') {
        return sendJson(res, 200, { record: { client_op_id: 'op-committed', status: 'committed', seq: 42, boot_id: 'b1' } });
      }
      if (req.url === '/api/v1/ops/op-unknown') {
        return sendJson(res, 409, { ok: false, code: 'E_OP_UNKNOWN', error: 'boot changed' });
      }
      if (req.url === '/api/v1/ops/op-missing') {
        return sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'missing' });
      }
      if (req.url === '/api/v1/leases/acquire') {
        const j = JSON.parse(body.toString('utf8')) as { namespace: string; key: string; holder_boot_id: string };
        return sendJson(res, 200, {
          id: `lease:${j.namespace}:${j.key}`,
          version: 1,
          completed: false,
          lease: {
            holder_principal: 'human:alice',
            holder_boot_id: j.holder_boot_id,
            fencing_token: 1,
            acquired_at_ms: 100,
            expires_at_ms: 60100,
            ttl_ms: 60000,
          },
        });
      }
      sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'nope' });
    });
    const c = new StoreHttpClient({ baseUrl: url, auth: { kind: 'bearer', token: 'tok' } });
    assert.deepEqual(await c.probeOp('op-pending'), { status: 'pending', committed: false, bootId: 'b1' });
    assert.deepEqual(await c.probeOp('op-committed'), { status: 'committed', committed: true, headSeq: 42, bootId: 'b1' });
    assert.deepEqual(await c.probeOp('op-unknown'), { status: 'unknown', committed: false, code: 'E_OP_UNKNOWN', error: 'boot changed' });
    assert.deepEqual(await c.probeOp('op-missing'), { status: 'not_found', committed: false, notFound: true });
    const leased = await c.lease('acquire', { namespace: 'sync', key: 'tab1', holder_boot_id: 'boot-1', ttl_ms: 60000 });
    assert.equal(leased.id, 'lease:sync:tab1');
    assert.equal(leased.lease.fencing_token, 1);
  });
});

describe('StoreConnectionPool multi-store isolation', () => {
  it('isolates tokens, ETags, and streams across direct and /stores/{id} stores, and wipes on clearStore()', async () => {
    const reqsA: Array<{ url: string; auth: string | undefined; inm: string | undefined }> = [];
    const reqsB: Array<{ url: string; auth: string | undefined; inm: string | undefined }> = [];
    let redirectAToB = false;

    const srvB = await startServer((req, res) => {
      reqsB.push({ url: req.url!, auth: req.headers.authorization, inm: req.headers['if-none-match'] });
      if (req.url === '/stores/team-b/api/v1/projections/feed') {
        const etag = 'W/"feed:uidB:vb:1:0:qb"';
        if (req.headers['if-none-match'] === etag) {
          res.writeHead(304, { etag });
          return void res.end();
        }
        return sendJson(res, 200, { store: 'B' }, { etag });
      }
      sendJson(res, 404, { ok: false, code: 'E_NOT_FOUND', error: 'nope' });
    });

    const srvA = await startServer((req, res) => {
      reqsA.push({ url: req.url!, auth: req.headers.authorization, inm: req.headers['if-none-match'] });
      if (redirectAToB) {
        res.writeHead(302, { location: `${srvB.url}/stores/team-b/api/v1/projections/feed` });
        return void res.end();
      }
      if (req.url === '/api/v1/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream' });
        res.write('event: hello\ndata: {"store_uid":"uidA","schema_version":1,"head_seq":0,"events_floor_seq":0,"rev_epoch":"r"}\n\n');
        return;
      }
      const etag = 'W/"feed:uidA:va:1:0:qa"';
      if (req.headers['if-none-match'] === etag) {
        res.writeHead(304, { etag });
        return void res.end();
      }
      sendJson(res, 200, { store: 'A' }, { etag });
    });

    const pool = new StoreConnectionPool();
    for (const bad of ['', '../b', 'TeamA', '-bad', 'a'.repeat(33)]) {
      assert.throws(() => pool.register(bad, { baseUrl: srvA.url }));
    }

    const a = pool.register('personal', { baseUrl: srvA.url, auth: { kind: 'bearer', token: 'token-A' } });
    const b = pool.register('team-b', { baseUrl: `${srvB.url}/stores/team-b`, auth: { kind: 'bearer', token: 'token-B' } });
    const c = pool.register('project-c', { auth: { kind: 'cookie' } });
    assert.equal(c.baseUrl, '/stores/project-c');
    assert.deepEqual(pool.ids(), ['personal', 'team-b', 'project-c']);

    const ra = await a.projection<{ store: string }>('feed');
    const rb = await b.projection<{ store: string }>('feed');
    assert.equal(ra.data.store, 'A');
    assert.equal(rb.data.store, 'B');
    assert.equal(reqsA[0]!.auth, 'Bearer token-A');
    assert.equal(reqsB[0]!.auth, 'Bearer token-B');
    assert.equal(reqsB[0]!.inm, undefined); // Store A's ETag never sent to Store B

    // Cross-store redirect from A -> B never forwards token-A to B.
    redirectAToB = true;
    await assert.rejects(a.projection('other'), (e: unknown) => e instanceof StoreHttpError && e.status === 302);
    assert.equal(reqsB.length, 1);
    redirectAToB = false;

    // Open SSE on Store A, then clearStore('personal').
    let sawHello = false;
    const streamA = a.openEventStream({ onHello: () => { sawHello = true; } });
    await waitFor(() => sawHello, 'store A SSE hello');

    const aHitsBeforeClear = reqsA.length;
    assert.equal(pool.clearStore('personal'), true);
    assert.equal(pool.clearStore('personal'), false);
    assert.equal(pool.get('personal'), undefined);
    assert.equal(a.hasToken, false);
    assert.equal(a.cacheSize, 0);
    assert.equal(streamA.closed, true);
    assert.equal(await streamA.done, null);

    // Retained reference to cleared client fails closed with 401 and 0 requests.
    await assert.rejects(a.projection('feed'), (e: unknown) => e instanceof StoreHttpError && e.status === 401);
    const deadStream = a.openEventStream();
    assert.equal((await deadStream.done)?.status, 401);
    assert.equal(reqsA.length, aHitsBeforeClear);

    // Store B remains completely intact with its own token and cached ETag.
    assert.equal(b.hasToken, true);
    assert.equal(b.cacheSize, 1);
    const rb2 = await b.projection<{ store: string }>('feed');
    assert.equal(rb2.fromCache, true);
    assert.equal(reqsB[1]!.auth, 'Bearer token-B');
    assert.equal(reqsB[1]!.inm, 'W/"feed:uidB:vb:1:0:qb"');

    // Re-registering wipes the prior client instance.
    const b2 = pool.register('team-b', { baseUrl: `${srvB.url}/stores/team-b`, auth: { kind: 'bearer', token: 'token-B2' } });
    assert.equal(b.hasToken, false);
    assert.equal(b.cacheSize, 0);
    assert.equal(b2.hasToken, true);

    pool.clearAll();
    assert.equal(b2.hasToken, false);
    assert.deepEqual(pool.ids(), []);
  });
});

describe('parseStoreConfigJson() & loadStoreConfigJson() /config.json discovery', () => {
  it('parses valid direct and /stores/{id} entries, returns null on empty/404/204, and rejects unsafe configs', async () => {
    assert.equal(parseStoreConfigJson({ stores: [] }), null);
    const ok = parseStoreConfigJson({
      activeStoreId: 'team-b',
      stores: [
        { id: 'personal', url: 'https://store.example.com/', label: ' Personal ' },
        { id: 'team-b', url: '/stores/team-b/' },
      ],
    });
    assert.deepEqual(ok, {
      activeStoreId: 'team-b',
      stores: [
        { id: 'personal', url: 'https://store.example.com', label: 'Personal' },
        { id: 'team-b', url: '/stores/team-b' },
      ],
    });
    assert.deepEqual(
      parseStoreConfigJson({
        default_store: 'primary',
        stores: [{ id: 'primary', url: '/stores/primary' }],
      }),
      {
        activeStoreId: 'primary',
        stores: [{ id: 'primary', url: '/stores/primary' }],
      },
    );
    assert.deepEqual(
      parseStoreConfigJson({
        activeStoreId: 'missing',
        default_store: 'primary',
        stores: [{ id: 'primary', url: '/stores/primary' }],
      }),
      {
        activeStoreId: 'primary',
        stores: [{ id: 'primary', url: '/stores/primary' }],
      },
    );

    for (const bad of [
      null,
      [],
      {},
      { stores: [{ id: 'BadId', url: 'https://example.com' }] },
      { stores: [{ id: 'a', url: 'https://a.example.com' }, { id: 'a', url: 'https://b.example.com' }] },
      { stores: [{ id: 's1', url: 'javascript:alert(1)' }] },
      { stores: [{ id: 's1', url: 'file:///etc/passwd' }] },
      { stores: [{ id: 's1', url: 'https://user:pass@example.com' }] },
      { stores: [{ id: 's1', url: 'https://example.com?q=1' }] },
      { stores: [{ id: 's1', url: 'https://example.com#frag' }] },
      { stores: [{ id: 's1', url: '/stores/../secret' }] },
      { stores: [{ id: 's1', url: '/api/v1' }] },
    ]) {
      assert.throws(() => parseStoreConfigJson(bad));
    }

    let mode: 'ok' | '404' | '204' | 'empty' | '500' | '302' = 'ok';
    const { url } = await startServer((req, res) => {
      assert.equal(req.url, '/config.json');
      if (mode === '404') return void (res.writeHead(404), res.end());
      if (mode === '204') return void (res.writeHead(204), res.end());
      if (mode === '302') return void (res.writeHead(302, { location: '/sso' }), res.end());
      if (mode === '500') return void (res.writeHead(500), res.end());
      if (mode === 'empty') return sendJson(res, 200, { stores: [] });
      sendJson(res, 200, { stores: [{ id: 's1', url: '/stores/s1' }] });
    });

    assert.deepEqual(await loadStoreConfigJson({ baseUrl: url }), {
      stores: [{ id: 's1', url: '/stores/s1' }],
    });
    mode = '404';
    assert.equal(await loadStoreConfigJson({ baseUrl: url }), null);
    mode = '204';
    assert.equal(await loadStoreConfigJson({ baseUrl: url }), null);
    mode = 'empty';
    assert.equal(await loadStoreConfigJson({ baseUrl: url }), null);
    mode = '302';
    await assert.rejects(loadStoreConfigJson({ baseUrl: url }), (e: unknown) => e instanceof StoreHttpError && e.status === 302);
    mode = '500';
    await assert.rejects(loadStoreConfigJson({ baseUrl: url }), (e: unknown) => e instanceof StoreHttpError && e.status === 500);
  });
});
