/**
 * Real headless Chrome CDP end-to-end verification suite for all 6 M2a modules:
 * `ui/core/{idb,sw}.ts` and `ui/core/transports/{sse_worker,store,frame,memory}.ts`.
 *
 * Fail-closed when `IMP_REQUIRE_CDP=1` (exits 77 only when Chrome is absent and
 * `IMP_REQUIRE_CDP` is not `1`). Exercises real IndexedDB (`<= 12 ms` p95 `boot_snapshot`,
 * non-destructive schema bump, `<= 100 ms` cross-tab `purgeAll()`, `5s`-bounded `navigator.locks`
 * multi-tab handoff + Safari no-locks fallback), real `StoreTransport` via both multi-tab
 * `SharedWorker` (1 upstream `/api/events` stream, `tabId` routing, abrupt tab close, monotonic
 * cursors) and Safari direct-`EventSource` fallback against a live `127.0.0.1:0` HTTP/SSE server
 * matching `clients/web/SPEC.md` §4.3-§4.4, real sandboxed `<iframe sandbox="allow-scripts">` private
 * `MessageChannel` `FrameTransport` (size/rate/spoof rejection, 0 uncaught errors), and real
 * root-scoped Service Worker (`clients/web/core/sw.ts`) atomic `ui_version` precache, zero split-brain,
 * `0`-RTT offline navigation, `/api/*` denylist, and `<= 100 ms` acked `PURGE_AUTH`, with zero
 * leaked temp dirs, sockets, or processes.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { type IncomingMessage, type ServerResponse, createServer } from 'node:http';
import { type AddressInfo, type Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from './craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const CORE_DIST = resolve(TEST_DIR, '..', 'core', 'dist');
const HOST_DIST = resolve(TEST_DIR, '..', 'core', 'host', 'dist');
const TR_DIST = resolve(TEST_DIR, '..', 'core', 'transports', 'dist');
const CORE_FILES = new Set([
  'idb.js', 'sw.js', 'reactive.js', 'queue.js', 'state_ops.js', 'state.js',
  'dispatch.js', 'doors.js', 'drivable.js', 'floating.js', 'focus.js', 'format.js', 'key.js', 'layout.js', 'mount.js', 'widgets.js',
]);
const HOST_FILES = new Set(['client.js', 'platform.js', 'sse_worker.js', 'store.js', 'sw.js']);
const TR_FILES = new Set(['frame.js', 'memory.js']);

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function findChromeBinary(): string | null {
  for (const c of [
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

interface SseConn { readonly url: string; readonly res: ServerResponse; closed: boolean; }

interface TestServer {
  readonly baseUrl: string;
  storeUid: string;
  schemaVersion: number;
  headSeq: number;
  floorSeq: number;
  bootId: string;
  uiVersion: string;
  requireAuth: boolean;
  readonly sseConns: SseConn[];
  readonly sseUrls: string[];
  readonly assetHits: Map<string, number>;
  readonly nodes: Map<string, { id: string; tags: string[]; owner: string; body: Record<string, unknown>; version: number; updated_at: number }>;
  readonly rows: Map<number, { columns: Record<string, unknown>; version: number }>;
  readonly ops: Map<string, { hash: string; status: 'pending' | 'committed' | 'rejected' | 'unknown'; bootId: string; seq?: number; outcome?: unknown; error?: string; result?: unknown }>;
  readonly readHits: Map<string, number>;
  readonly readAborts: Set<string>;
  readonly readGates: Map<string, () => void>;
  readInFlight: number;
  readPeakInFlight: number;
  dropAssets: boolean;
  sendSse(event: string, data: unknown, id?: number): void;
  dropSse(): void;
  resetState(): void;
  close(): Promise<void>;
}

async function readBody(req: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  return Buffer.concat(chunks).toString('utf8');
}

function rfc7396(base: Record<string, unknown>, patch: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else if (v && typeof v === 'object' && !Array.isArray(v) && out[k] && typeof out[k] === 'object' && !Array.isArray(out[k])) {
      out[k] = rfc7396(out[k] as Record<string, unknown>, v as Record<string, unknown>);
    } else out[k] = v;
  }
  return out;
}

async function startTestServer(): Promise<TestServer> {
  const sockets = new Set<Socket>();
  const state = {
    storeUid: 'a1b2c3d4e5f60718a1b2c3d4e5f60718',
    schemaVersion: 1,
    headSeq: 0,
    floorSeq: 0,
    bootId: 'boot-1',
    uiVersion: '1111111111111111',
    requireAuth: false,
    sseConns: [] as SseConn[],
    sseUrls: [] as string[],
    assetHits: new Map<string, number>(),
    navHits: [] as Array<{ path: string; preload: string | null }>,
    evictedVersions: new Set<string>(),
    navDelayMs: 0,
    nodes: new Map<string, { id: string; tags: string[]; owner: string; body: Record<string, unknown>; version: number; updated_at: number }>(),
    rows: new Map<number, { columns: Record<string, unknown>; version: number }>(),
    ops: new Map<string, { hash: string; status: 'pending' | 'committed' | 'rejected' | 'unknown'; bootId: string; seq?: number; outcome?: unknown; error?: string; result?: unknown }>(),
    readHits: new Map<string, number>(),
    readAborts: new Set<string>(),
    readGates: new Map<string, () => void>(),
    readInFlight: 0,
    readPeakInFlight: 0,
    dropAssets: false,
  };

  const writeSse = (res: ServerResponse, event: string, data: unknown, id?: number): void => {
    if (res.writableEnded || res.destroyed) return;
    res.write(`${id !== undefined ? `id: ${id}\n` : ''}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
  };

  const json = (res: ServerResponse, status: number, body: unknown, extra: Record<string, string> = {}): void => {
    res.writeHead(status, {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
      'x-imp-store-uid': state.storeUid,
      'x-imp-store-schema-version': String(state.schemaVersion),
      'x-imp-store-seq': String(state.headSeq),
      'x-imp-store-floor-seq': String(state.floorSeq),
      ...extra,
    });
    res.end(JSON.stringify(body));
  };

  const evalRead = (q: unknown): unknown => {
    if (q === 'SyncMeta') {
      return { SyncMeta: { store_uid: state.storeUid, schema_version: state.schemaVersion, head_seq: state.headSeq, events_floor_seq: state.floorSeq } };
    }
    if (!q || typeof q !== 'object') return null;
    const o = q as Record<string, Record<string, unknown>>;
    if (o['Node']) return { Node: state.nodes.get(String(o['Node']['id'])) ?? null };
    if (o['Nodes']) return { Nodes: [...state.nodes.values()] };
    if (o['TagCounts']) {
      const counts = new Map<string, number>();
      for (const n of state.nodes.values()) for (const t of n.tags) counts.set(t, (counts.get(t) ?? 0) + 1);
      return { TagCounts: [...counts].map(([tag, count]) => ({ tag, count })) };
    }
    if (o['TableGet']) {
      const pk = o['TableGet']['pk'] as Record<string, unknown>;
      if (!pk || typeof pk['Int'] !== 'number') return 'ERR_INT';
      return { TableRow: state.rows.get(pk['Int']) ?? null };
    }
    if (o['TableQuery']) return { TableRows: [...state.rows.values()] };
    if (o['Snapshot']) {
      const reads = o['Snapshot']['reads'] as unknown[];
      return {
        Snapshot: {
          store_uid: state.storeUid, schema_version: state.schemaVersion,
          seq: state.headSeq, events_floor_seq: state.floorSeq,
          results: reads.map(evalRead),
        },
      };
    }
    return {};
  };

  const server = createServer(async (req, res) => {
    const u = new URL(req.url ?? '/', 'http://127.0.0.1');
    const p = u.pathname;

    if (p === '/' || p === '/tab' || p === '/sw-app' || p.startsWith('/sw-app/') || p === '/shell.html') {
      const preloadHdr = typeof req.headers['service-worker-navigation-preload'] === 'string'
        ? req.headers['service-worker-navigation-preload']
        : null;
      state.navHits.push({ path: `${p}${u.search}`, preload: preloadHdr });
      if (state.navDelayMs > 0 && p !== '/shell.html') await sleep(state.navDelayMs);
      const cc = p === '/shell.html' ? 'public, max-age=0, must-revalidate' : 'no-cache';
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': cc });
      res.end(`<!doctype html><meta charset="utf-8"><title>M2a CDP ${state.uiVersion}</title><body data-ver="${state.uiVersion}">shell:${state.uiVersion}</body>`);
      return;
    }
    if (p === '/sw.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-cache', 'service-worker-allowed': '/' });
      res.end(readFileSync(join(CORE_DIST, 'sw.js')));
      return;
    }
    if (p.startsWith('/core/host/')) {
      const name = p.slice('/core/host/'.length);
      if (HOST_FILES.has(name)) {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store' });
        res.end(readFileSync(join(HOST_DIST, name)));
        return;
      }
    }
    if (p.startsWith('/core/transports/')) {
      const name = p.slice('/core/transports/'.length);
      if (TR_FILES.has(name)) {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store', 'access-control-allow-origin': '*' });
        res.end(readFileSync(join(TR_DIST, name)));
        return;
      }
    }
    if (p.startsWith('/core/')) {
      const name = p.slice('/core/'.length);
      if (CORE_FILES.has(name)) {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store', 'access-control-allow-origin': '*' });
        res.end(readFileSync(join(CORE_DIST, name)));
        return;
      }
    }
    if (p === '/pair') {
      if (state.navDelayMs > 0) await sleep(state.navDelayMs);
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
      res.end('<!doctype html><title>Pair</title><body>pair-page</body>');
      return;
    }
    if (p.startsWith('/stores/')) {
      json(res, 200, { ok: true, bypassed: p });
      return;
    }
    if (p.startsWith('/assets/')) {
      if (state.dropAssets) { req.socket.destroy(); return; }
      state.assetHits.set(p, (state.assetHits.get(p) ?? 0) + 1);
      const sha = p.split('/')[2] ?? '';
      if (p.endsWith('/missing.js') || state.evictedVersions.has(sha)) { res.writeHead(404); res.end('missing'); return; }
      res.writeHead(200, {
        'content-type': 'text/javascript; charset=utf-8',
        'cache-control': 'public, max-age=31536000, immutable',
        'access-control-allow-origin': '*',
        'x-content-type-options': 'nosniff',
      });
      res.end(`export const version = ${JSON.stringify(sha)}; export const path = ${JSON.stringify(p)};\n`);
      return;
    }
    if (p === '/api/secret') {
      state.assetHits.set(p, (state.assetHits.get(p) ?? 0) + 1);
      // Intentionally cacheable headers to verify SW denylist NEVER caches /api/*.
      res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'public, max-age=3600' });
      res.end(JSON.stringify({ secret: state.assetHits.get(p) }));
      return;
    }
    if (p === '/api/auth/status') {
      // Exact clients/web/src/auth.rs:254-267 public 200 OK JSON shape.
      json(res, 200, { auth_required: true, authenticated: !state.requireAuth });
      return;
    }
    if (state.requireAuth && p.startsWith('/api/')) {
      json(res, 401, { ok: false, error: 'auth required' });
      return;
    }
    if (p === '/api/events') {
      state.sseUrls.push(u.pathname + u.search);
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
      const conn: SseConn = { url: u.pathname + u.search, res, closed: false };
      state.sseConns.push(conn);
      res.on('close', () => { conn.closed = true; });
      const storeMeta = { store_id: 'default', store_uid: state.storeUid, schema_version: state.schemaVersion, head_seq: state.headSeq, events_floor_seq: state.floorSeq };
      writeSse(res, 'hello', { ...storeMeta, max_gap: 1000, boot_id: state.bootId, ui_version: state.uiVersion, stores: [storeMeta] });

      // Parse `cursors=<sid>.<uid>.<seq>[@<sv>]` vector and emit resync if mismatched.
      const rawCur = u.searchParams.get('cursors');
      if (rawCur) {
        const [sid, uid, seqAt] = rawCur.split('.');
        const [seqRaw, svRaw] = (seqAt ?? '0').split('@');
        const reqSeq = Number(seqRaw ?? 0);
        const reqSv = svRaw !== undefined ? Number(svRaw) : undefined;
        const reason = uid && uid !== state.storeUid ? 'store_changed'
          : reqSv !== undefined && reqSv !== state.schemaVersion ? 'schema_changed'
          : reqSeq > state.headSeq ? 'cursor_ahead'
          : reqSeq < state.floorSeq ? 'gap_exceeded' : null;
        if (sid === 'default' && reason) {
          writeSse(res, 'resync', { ...storeMeta, requested_since: reqSeq, max_gap: 1000, reason }, state.headSeq);
        }
      }
      return;
    }
    if (p === '/api/read' && req.method === 'POST') {
      const q: unknown = JSON.parse(await readBody(req));
      const out = evalRead(q);
      if (out === 'ERR_INT') { json(res, 400, { error: 'expected Int pk' }); return; }
      json(res, 200, out);
      return;
    }
    if (p === '/api/commit' && req.method === 'POST') {
      const body = JSON.parse(await readBody(req)) as { client_op_id?: string; preconditions: Record<string, Record<string, unknown>>[]; ops: Record<string, Record<string, unknown>>[] };
      const opId = body.client_op_id ?? '';
      const hash = JSON.stringify([body.preconditions, body.ops]);
      const prev = opId ? state.ops.get(opId) : undefined;
      if (prev) {
        if (prev.hash !== hash) { json(res, 409, { ok: false, code: 'E_IDEMPOTENCY_MISMATCH', error: 'payload mismatch' }); return; }
        if (prev.status === 'committed' && prev.result) { json(res, 200, { ...(prev.result as Record<string, unknown>), deduped: true }); return; }
        if (prev.status === 'pending') { json(res, 202, { ok: false, status: 'pending' }); return; }
      }
      for (const pre of body.preconditions) {
        const nv = pre['NodeVersion'];
        if (nv) {
          const cur = state.nodes.get(String(nv['id'])) ?? null;
          if ((cur?.version ?? 0) !== Number(nv['expected'])) {
            json(res, 409, { ok: false, code: 'E_CAS_CONFLICT', error: 'version mismatch', seq: state.headSeq, store_uid: state.storeUid, server_version: cur?.version ?? 0, server_record: cur });
            return;
          }
        }
      }
      const outNodes: unknown[] = [];
      const outRows: unknown[] = [];
      const pendingEvents: { kind: string; target: string; payload: unknown }[] = [];
      for (const op of body.ops) {
        if (op['PutNode'] || op['PatchNode']) {
          const put = op['PutNode'];
          const pat = op['PatchNode'];
          const id = String((put ?? pat)!['id'] ?? `n-${state.headSeq + 1}`);
          const cur = state.nodes.get(id);
          const next = {
            id,
            tags: put && Array.isArray(put['tags']) ? (put['tags'] as string[]) : (cur?.tags ?? ['note']),
            owner: 'human:alice',
            body: put ? (put['body'] as Record<string, unknown>) : rfc7396(cur?.body ?? {}, pat!['patch'] as Record<string, unknown>),
            version: (cur?.version ?? 0) + 1,
            updated_at: Date.now(),
          };
          state.nodes.set(id, next);
          outNodes.push(next);
          // Match state/store::node_put_event_payload (omits full body -> exercises client hydration!).
          pendingEvents.push({ kind: 'node.put', target: `node:${id}`, payload: { id, tags: next.tags, owner: next.owner, version: next.version } });
        } else if (op['TablePut']) {
          const tp = op['TablePut'];
          const pk = Number((tp['pk'] as Record<string, unknown>)['Int']);
          const row = { columns: tp['values'] as Record<string, unknown>, version: (state.rows.get(pk)?.version ?? 0) + 1 };
          state.rows.set(pk, row);
          outRows.push({ table: String(tp['table']), row });
          // Match state/store::table_event_payload (stringified display_key pk!).
          pendingEvents.push({ kind: 'table.put', target: `${String(tp['table'])}:${pk}`, payload: { table: String(tp['table']), pk: String(pk), version: row.version } });
        }
      }
      const seq = ++state.headSeq;
      const result = { head_seq: seq, client_op_id: opId || undefined, nodes: outNodes, edges: [], table_rows: outRows, deleted_rows: [], events: [] };
      if (opId) state.ops.set(opId, { hash, status: 'committed', bootId: state.bootId, seq, result });
      for (const ev of pendingEvents) {
        for (const c of state.sseConns) {
          if (!c.closed) {
            writeSse(c.res, 'store_event', { store_id: 'default', seq, kind: ev.kind, actor: 'human:alice', target: ev.target, payload: ev.payload, created_at: Date.now(), ...(opId ? { client_op_id: opId } : {}) }, seq);
          }
        }
      }
      json(res, 200, result);
      return;
    }
    if (p.startsWith('/api/ops/') && req.method === 'GET') {
      const id = decodeURIComponent(p.slice('/api/ops/'.length));
      const rec = state.ops.get(id);
      if (!rec) { json(res, 404, { ok: false, code: 'E_OP_NOT_FOUND', client_op_id: id, error: 'not found' }); return; }
      if (rec.status === 'pending' && rec.bootId !== state.bootId) { rec.status = 'unknown'; rec.error = 'process restarted before completion'; }
      json(res, 200, {
        ok: true, store_id: 'default', boot_id: state.bootId, client_op_id: id, status: rec.status,
        created_at: 1, updated_at: 2,
        ...(rec.seq !== undefined ? { seq: rec.seq } : {}),
        ...(rec.outcome !== undefined ? { outcome: rec.outcome } : {}),
        ...(rec.error ? { error: rec.error } : {}),
      });
      return;
    }
    if (p === '/api/waiting' || p === '/api/tasks/summary' || p.startsWith('/api/coalesce/')) {
      const full = `${req.method ?? 'GET'} ${u.pathname}${u.search}`;
      const hit = (state.readHits.get(full) ?? 0) + 1;
      state.readHits.set(full, hit);
      state.readInFlight++;
      if (state.readInFlight > state.readPeakInFlight) state.readPeakInFlight = state.readInFlight;
      let done = false;
      const dec = (): void => { if (!done) { done = true; state.readInFlight--; } };
      res.on('close', () => { if (!res.writableEnded) state.readAborts.add(full); dec(); });
      if (p === '/api/coalesce/flaky' && hit === 1) {
        await sleep(25);
        dec();
        json(res, 500, { ok: false, error: 'transient 500' });
        return;
      }
      if (p.startsWith('/api/coalesce/hold/')) {
        await new Promise<void>((r) => {
          state.readGates.set(full, r);
          res.once('close', r);
        });
        dec();
        if (!res.writableEnded && !res.destroyed) json(res, 200, { ok: true, full, hit });
        return;
      }
      const delayMs = Number(u.searchParams.get('ms') ?? 45);
      await sleep(Number.isFinite(delayMs) ? delayMs : 45);
      dec();
      if (!res.writableEnded && !res.destroyed) {
        json(res, 200, { ok: true, path: u.pathname + u.search, hit, auth: req.headers['authorization'] ?? null });
      }
      return;
    }

    res.writeHead(404);
    res.end('not found');
  });

  server.on('connection', (sock) => {
    sockets.add(sock);
    sock.on('close', () => sockets.delete(sock));
  });
  await new Promise<void>((ok) => server.listen(0, '127.0.0.1', ok));
  const port = (server.address() as AddressInfo).port;

  return Object.assign(state, {
    baseUrl: `http://127.0.0.1:${port}`,
    sendSse(event: string, data: unknown, id?: number) {
      for (const c of state.sseConns) if (!c.closed) writeSse(c.res, event, data, id);
    },
    dropSse() {
      for (const c of state.sseConns) if (!c.closed) { c.closed = true; c.res.end(); }
    },
    resetState() {
      state.requireAuth = false;
      state.sseUrls.length = 0;
      state.assetHits.clear();
      state.navHits.length = 0;
      state.evictedVersions.clear();
      state.navDelayMs = 0;
      state.dropAssets = false;
      state.nodes.clear();
      state.rows.clear();
      state.ops.clear();
      state.readHits.clear();
      state.readAborts.clear();
      for (const r of state.readGates.values()) r();
      state.readGates.clear();
      state.readInFlight = 0;
      state.readPeakInFlight = 0;
      state.storeUid = 'a1b2c3d4e5f60718a1b2c3d4e5f60718';
      state.schemaVersion = 1;
      state.headSeq = 0;
      state.floorSeq = 0;
      state.bootId = 'boot-1';
      state.uiVersion = '1111111111111111';
    },
    async close() {
      for (const c of state.sseConns) { c.closed = true; try { c.res.end(); } catch { /* ignore */ } }
      for (const s of sockets) s.destroy();
      await new Promise<void>((ok) => server.close(() => ok()));
    },
  });
}

class CdpClient {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { ok: (v: Record<string, unknown>) => void; no: (e: Error) => void }>();
  readonly pageErrors = new Map<string, string[]>();
  readonly logEntries: string[] = [];
  readonly swErrors: string[] = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string }; method?: string; sessionId?: string; params?: Record<string, unknown> };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (p) { this.pending.delete(msg.id); msg.error ? p.no(new Error(msg.error.message)) : p.ok(msg.result ?? {}); }
      } else if (msg.method === 'Runtime.exceptionThrown' && msg.sessionId) {
        const list = this.pageErrors.get(msg.sessionId) ?? [];
        list.push(JSON.stringify(msg.params?.['exceptionDetails'] ?? msg.params));
        this.pageErrors.set(msg.sessionId, list);
      } else if (msg.method === 'Log.entryAdded') {
        const entry = msg.params?.['entry'] as { text?: string; level?: string } | undefined;
        if (entry?.text) this.logEntries.push(`${entry.level ?? 'info'}: ${entry.text}`);
      } else if (msg.method === 'ServiceWorker.workerErrorReported') {
        this.swErrors.push(JSON.stringify(msg.params?.['errorMessage'] ?? msg.params));
      }
    });
  }

  static async connect(wsUrl: string): Promise<CdpClient> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((ok, no) => {
      ws.addEventListener('open', () => ok(), { once: true });
      ws.addEventListener('error', () => no(new Error('CDP WebSocket failed')), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((ok, no) => {
      const t = setTimeout(() => { if (this.pending.delete(id)) no(new Error(`CDP timeout: ${method}`)); }, 20_000);
      this.pending.set(id, { ok: (v) => { clearTimeout(t); ok(v); }, no: (e) => { clearTimeout(t); no(e); } });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  async openTab(url: string): Promise<{ targetId: string; sessionId: string }> {
    const { targetId } = (await this.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    const { sessionId } = (await this.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
    this.pageErrors.set(sessionId, []);
    await this.send('Page.enable', {}, sessionId);
    await this.send('Runtime.enable', {}, sessionId);
    await this.send('Log.enable', {}, sessionId);
    await this.send('Page.navigate', { url }, sessionId);
    for (let i = 0; i < 100; i++) {
      const ok = await this.eval<boolean>(sessionId, `location.href !== 'about:blank' && document.readyState === 'complete'`).catch(() => false);
      if (ok) break;
      await sleep(20);
    }
    return { targetId, sessionId };
  }

  async closeTab(targetId: string): Promise<void> {
    await this.send('Target.closeTarget', { targetId }).catch(() => {});
  }

  async eval<T>(sessionId: string, expression: string): Promise<T> {
    const res = (await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sessionId)) as {
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    };
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text ?? 'Runtime.evaluate failed');
    }
    return res.result?.value as T;
  }

  close(): void {
    for (const p of this.pending.values()) p.no(new Error('CDP closed'));
    this.pending.clear();
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

async function launchChrome(chromeBin: string, userDataDir: string): Promise<{ proc: ChildProcess; wsUrl: string }> {
  const proc = spawn(chromeBin, [
    '--headless=new',
    '--no-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    '--no-first-run',
    '--no-default-browser-check',
    '--remote-debugging-port=0',
    `--user-data-dir=${userDataDir}`,
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });

  const wsUrl = await new Promise<string>((ok, no) => {
    let buf = '';
    const t = setTimeout(() => no(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
    proc.stderr!.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) { clearTimeout(t); ok(m[1]!); }
    });
    proc.once('exit', (code) => { clearTimeout(t); no(new Error(`Chrome exited (${code}): ${buf}`)); });
  });
  return { proc, wsUrl };
}

const chromeBin = findChromeBinary();
if (!chromeBin) {
  if (process.env['IMP_REQUIRE_CDP'] === '1') {
    throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary was found');
  }
  process.stderr.write('SKIP m2a_sync_cdp.test.ts: Chrome binary not found\n');
  process.exit(77);
}

describe('M2a live headless Chrome CDP suite', () => {
  let srv!: TestServer;
  let userDataDir = '';
  let proc: ChildProcess | null = null;
  let cdp: CdpClient | null = null;

  before(async () => {
    srv = await startTestServer();
    const tmpRoot = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpRoot, { recursive: true });
    userDataDir = mkdtempSync(join(tmpRoot, 'imp-m2a-cdp-'));
    const launched = await launchChrome(chromeBin, userDataDir);
    proc = launched.proc;
    cdp = await CdpClient.connect(launched.wsUrl);
  });

  after(async () => {
    if (cdp) {
      await cdp.send('Browser.close').catch(() => {});
      cdp.close();
    }
    try {
      await stopChromeAndCleanProfile(proc, userDataDir);
    } finally {
      await srv?.close();
    }
  });

  it('idb.ts: real IndexedDB persistence, <= 12 ms p95 boot_snapshot, schema-bump outbox survival, <= 100 ms cross-tab purgeAll, and 5s Web Locks handoff', async () => {
    const tabA = await cdp!.openTab(`${srv.baseUrl}/tab`);
    const tabB = await cdp!.openTab(`${srv.baseUrl}/tab`);
    try {
      const idbRes = await cdp!.eval<{
        p95Ms: number;
        fromSnap: boolean;
        nodeCount: number;
        colCount: number;
        otherIsolated: boolean;
        bumpedOutbox: number;
        bumpedNodes: number;
        bumpedLocal: string;
        lockTimedOut: boolean;
        fallbackOrder: string[];
      }>(tabA.sessionId, `(async () => {
        const IDB = await import('/core/idb.js');
        const st = IDB.createIdbStorage({ principalHash: 'sha256:alice', storeId: 'default', schemaVersion: 1 });
        const other = IDB.createIdbStorage({ principalHash: 'sha256:bob', storeId: 'default', schemaVersion: 1 });
        const meta = { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: 50, lastTxSeq: 50, updatedAt: Date.now() };
        const pad = 'm'.repeat(900);
        const nodes = Array.from({ length: 120 }, (_, i) => ({ id: 'n-' + i, tags: ['msg'], owner: 'human:alice', body: { text: pad, i }, version: 1, updated_at: 1000 + i }));
        const rows = [{ table: 'prefs', pk: 'p1', fields: { id: 'p1', v: 42 }, version: 1 }];
        const outbox = [{
          clientOpId: 'op-persist-1', storeId: 'default', door: 'two-way', dependsOn: [],
          preconditions: [{ NodeVersion: { id: 'n-0', expected: 1 } }],
          ops: [{ PatchNode: { id: 'n-0', patch: { text: 'offline-edit' } } }],
          baseSnapshot: { 'node:n-0': { text: pad } }, status: 'queued', attempts: 0, createdAt: Date.now(),
        }];
        await st.saveCheckpoint({ meta, nodes, rows, edges: [] });
        await st.saveOutbox(outbox);
        await st.saveLocal('draft', 'keep-me');
        await st.saveBootSnapshot({ viewId: 'omni', meta, nodes, rows, edges: [] });
        const colCount = (await st.readCollection('table:prefs')).length;
        const otherDump = await other.load('omni');
        other.close();
        st.close();

        // Measure 15 single-read boot_snapshot hydrates (~120 KiB) -> p95 <= 12 ms! Other suites share the CPU and can
        // only add time, so an over-budget round is re-measured (at most 3 rounds); a real slowdown fails every round.
        const reader = IDB.createIdbStorage({ principalHash: 'sha256:alice', storeId: 'default', schemaVersion: 1 });
        await reader.loadBootSnapshot('omni'); // warm open connection
        let p95Ms = Infinity;
        for (let round = 0; round < 3 && p95Ms > 12; round++) {
          const samples = [];
          for (let i = 0; i < 15; i++) {
            const t0 = performance.now();
            const s = await reader.loadBootSnapshot('omni');
            samples.push(performance.now() - t0);
            if (!s || s.nodes.length !== 120) throw new Error('bad snapshot');
          }
          samples.sort((a, b) => a - b);
          p95Ms = Math.min(p95Ms, samples[Math.min(samples.length - 1, Math.floor(samples.length * 0.95))]);
        }
        const full = await reader.load('omni');
        reader.close();

        // Schema bump v1 -> v2 preserves outbox + local while clearing stale records & boot_snapshot.
        const v2 = IDB.createIdbStorage({ principalHash: 'sha256:alice', storeId: 'default', schemaVersion: 2 });
        const bumped = await v2.load('omni');
        await v2.saveLocal('tabA', 'alive');
        window.__stA = v2;

        // Real navigator.locks bounded timeout + Safari no-locks fallback.
        const lk = IDB.createLeaderLock();
        if (!lk.usesWebLocks || IDB.DEFAULT_LEADER_TIMEOUT_MS !== 5000) throw new Error('expected Web Locks + 5000ms');
        let rel;
        const held = lk.withLock('test-to', 5000, () => new Promise((r) => { rel = r; }));
        await new Promise((r) => setTimeout(r, 15));
        const attempt = await lk.tryLock('test-to', 40, async () => 'nope');
        rel();
        await held;

        const fb = IDB.createLeaderLock({ locks: null });
        const fallbackOrder = [];
        await Promise.all([
          fb.withLock('fb', 500, async () => { fallbackOrder.push('1a'); await new Promise((r) => setTimeout(r, 20)); fallbackOrder.push('1b'); }),
          (async () => { await new Promise((r) => setTimeout(r, 5)); await fb.withLock('fb', 500, async () => { fallbackOrder.push('2a'); fallbackOrder.push('2b'); }); })(),
        ]);

        return {
          p95Ms,
          fromSnap: !!full.fromBootSnapshot,
          nodeCount: full.nodes.length,
          colCount,
          otherIsolated: otherDump.nodes.length === 0 && otherDump.outbox.length === 0,
          bumpedOutbox: bumped.outbox.length,
          bumpedNodes: bumped.nodes.length,
          bumpedLocal: String(bumped.localPersisted.draft),
          lockTimedOut: attempt.acquired === false,
          fallbackOrder,
        };
      })()`);

      assert.ok(idbRes.p95Ms <= 12, `boot_snapshot hydrate p95=${idbRes.p95Ms.toFixed(2)} ms > 12 ms`);
      assert.equal(idbRes.fromSnap, true);
      assert.equal(idbRes.nodeCount, 120);
      assert.equal(idbRes.colCount, 1);
      assert.equal(idbRes.otherIsolated, true);
      assert.equal(idbRes.bumpedOutbox, 1);
      assert.equal(idbRes.bumpedNodes, 0);
      assert.equal(idbRes.bumpedLocal, 'keep-me');
      assert.equal(idbRes.lockTimedOut, true);
      assert.deepEqual(idbRes.fallbackOrder, ['1a', '1b', '2a', '2b']);

      // Multi-tab real Web Locks handoff when Tab B holds lock and closes abruptly!
      const tabCrash = await cdp!.openTab(`${srv.baseUrl}/tab`);
      await cdp!.eval(tabCrash.sessionId, `(async () => {
        const IDB = await import('/core/idb.js');
        const lk = IDB.createLeaderLock();
        window.__hold = lk.withLock('multi-tab-leader', 5000, () => new Promise(() => {}));
        await new Promise((r) => setTimeout(r, 25));
      })()`);
      const handoffPromise = cdp!.eval<number>(tabA.sessionId, `(async () => {
        const IDB = await import('/core/idb.js');
        const t0 = performance.now();
        return IDB.createLeaderLock().withLock('multi-tab-leader', 5000, async () => performance.now() - t0);
      })()`);
      await sleep(30);
      await cdp!.closeTab(tabCrash.targetId);
      const handoffMs = await handoffPromise;
      assert.ok(handoffMs < 2_000, `leader handoff took ${handoffMs.toFixed(1)} ms`);

      // Cross-tab purgeAll() <= 100 ms: Tab B holds open DB + purge listener; Tab A calls purgeAll().
      await cdp!.eval(tabB.sessionId, `(async () => {
        const IDB = await import('/core/idb.js');
        window.__tabBPurged = false;
        window.__stB = IDB.createIdbStorage({ principalHash: 'sha256:alice', storeId: 'default', schemaVersion: 2, onPurge: () => { window.__tabBPurged = true; } });
        await window.__stB.load();
        sessionStorage.setItem('tok', 'secret');
        localStorage.setItem('imp-ui-v1:test', 'wipe');
        localStorage.setItem('unrelated', 'keep');
      })()`);

      const purgeCheck = await cdp!.eval<{ purgeMs: number; remainingDbs: string[]; unrelated: string | null; impKey: string | null }>(tabA.sessionId, `(async () => {
        const IDB = await import('/core/idb.js');
        // Wait for Tab B's localStorage writes to reach Tab A's renderer before purging.
        for (let i = 0; i < 200; i++) {
          if (localStorage.getItem('imp-ui-v1:test') === 'wipe' && localStorage.getItem('unrelated') === 'keep') break;
          await new Promise((r) => setTimeout(r, 10));
        }
        sessionStorage.setItem('tok', 'secret');
        const t0 = performance.now();
        await IDB.purgeAll();
        const purgeMs = performance.now() - t0;
        const dbs = (await indexedDB.databases()).map((d) => d.name || '').filter((n) => n.startsWith('imp-ui-v1:') || n.startsWith('imp-ui-v2:'));
        window.__stA.close();
        return { purgeMs, remainingDbs: dbs, unrelated: localStorage.getItem('unrelated'), impKey: localStorage.getItem('imp-ui-v1:test') };
      })()`);
      await sleep(30);
      const tabBPurged = await cdp!.eval<boolean>(tabB.sessionId, `window.__stB.close(), window.__tabBPurged`);

      assert.ok(purgeCheck.purgeMs <= 100, `purgeAll took ${purgeCheck.purgeMs.toFixed(2)} ms > 100 ms`);
      assert.deepEqual(purgeCheck.remainingDbs, []);
      assert.equal(purgeCheck.impKey, null);
      assert.equal(purgeCheck.unrelated, 'keep');
      assert.equal(tabBPurged, true);
      assert.deepEqual(cdp!.pageErrors.get(tabA.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tabB.sessionId), []);
    } finally {
      await cdp!.closeTab(tabA.targetId);
      await cdp!.closeTab(tabB.targetId);
    }
  });

  it('store.ts + sse_worker.ts: real SharedWorker 2-tab single-SSE mux, abrupt close, Safari EventSource fallback, 409/resync/probeOp/reconnect/401 wipe', async () => {
    srv.resetState();
    const tab1 = await cdp!.openTab(`${srv.baseUrl}/tab`);
    const tab2 = await cdp!.openTab(`${srv.baseUrl}/tab`);
    let tabSafari: { targetId: string; sessionId: string } | null = null;
    try {
      const bootScript = (tabId: string) => `(async () => {
        const { createStoreTransport } = await import('/core/host/store.js');
        const { createIdbStorage, purgeAll } = await import('/core/idb.js');
        window.__evs = [];
        window.__drives = [];
        window.__authWiped = 0;
        window.__ac = new AbortController();
        window.__st = createIdbStorage({ principalHash: 'p1', storeId: 'default', schemaVersion: 1 });
        await window.__st.saveLocal('session', 'active');
        window.__tr = createStoreTransport({
          tabId: ${JSON.stringify(tabId)},
          silentWindowMs: 500,
          baseDelayMs: 60,
          maxDelayMs: 200,
          onDriveRequest: (p) => window.__drives.push(p),
          onAuthRequired: () => { window.__authWiped++; void purgeAll(); },
        });
        window.__tr.connect({ storeId: 'default', storeUid: null, sinceSeq: 0, schemaVersion: 1 }, (e) => window.__evs.push(e), window.__ac.signal);
        for (let i = 0; i < 60 && !window.__evs.some((e) => e.kind === 'hello'); i++) await new Promise((r) => setTimeout(r, 25));
        return { mode: window.__tr.mode, uiVersion: window.__tr.uiVersion, hello: window.__evs.find((e) => e.kind === 'hello') };
      })()`;

      const [b1, b2] = await Promise.all([
        cdp!.eval<{ mode: string; uiVersion: string; hello: { storeUid: string; headSeq: number; eventsFloorSeq: number } }>(tab1.sessionId, bootScript('tab-one')),
        cdp!.eval<{ mode: string; uiVersion: string; hello: { storeUid: string; headSeq: number; eventsFloorSeq: number } }>(tab2.sessionId, bootScript('tab-two')),
      ]);
      assert.equal(b1.mode, 'shared-worker');
      assert.equal(b2.mode, 'shared-worker');
      assert.equal(b1.hello.storeUid, srv.storeUid);
      assert.equal(b2.hello.storeUid, srv.storeUid);
      assert.equal(b1.uiVersion, '1111111111111111');
      // Strictly ONE upstream /api/events SSE stream shared by both tabs!
      assert.equal(srv.sseConns.filter((c) => !c.closed).length, 1, `sseConns=${srv.sseConns.length} urls=${JSON.stringify(srv.sseUrls)} b1=${JSON.stringify(b1)}`);
      assert.equal(srv.sseUrls.length, 1);

      // tabId-routed ui_drive_req only hits tab-two.
      srv.sendSse('ui_drive_req', { tab_id: 'tab-two', action: 'inspect' });
      await sleep(40);
      assert.equal(await cdp!.eval<number>(tab1.sessionId, `window.__drives.length`), 0);
      assert.equal(await cdp!.eval<number>(tab2.sessionId, `window.__drives.length`), 1);

      // Commit PutNode + PatchNode + TablePut + op_dedupe + 409 E_CAS_CONFLICT + 409 E_IDEMPOTENCY_MISMATCH + Snapshot read.
      const txRes = await cdp!.eval<{
        c1Seq: number; c2Seq: number; c3Seq: number; dedup: boolean;
        casCode: string; casVer: number; idemCode: string; snapSeq: number; patchedBody: Record<string, unknown>;
      }>(tab1.sessionId, `(async () => {
        const sig = window.__ac.signal;
        const c1 = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-1', preconditions: [{ NodeVersion: { id: 'n1', expected: 0 } }], ops: [{ PutNode: { id: 'n1', tags: ['chat'], body: { text: 'hi', meta: { a: 1, b: 2 } } } }] }, sig);
        const dup = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-1', preconditions: [{ NodeVersion: { id: 'n1', expected: 0 } }], ops: [{ PutNode: { id: 'n1', tags: ['chat'], body: { text: 'hi', meta: { a: 1, b: 2 } } } }] }, sig);
        const idem = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-1', preconditions: [], ops: [] }, sig);
        const c2 = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-2', preconditions: [{ NodeVersion: { id: 'n1', expected: 1 } }], ops: [{ PatchNode: { id: 'n1', patch: { meta: { b: null, c: 3 } } } }] }, sig);
        const cas = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-stale', preconditions: [{ NodeVersion: { id: 'n1', expected: 1 } }], ops: [{ PatchNode: { id: 'n1', patch: { text: 'stale' } } }] }, sig);
        const c3 = await window.__tr.commit({ storeId: 'default', clientOpId: 'op-3', preconditions: [], ops: [{ TablePut: { table: 'items', pk: 9, values: { id: 9, title: 'row9' } } }] }, sig);
        const snap = await window.__tr.read('default', { kind: 'snapshot', reads: [{ kind: 'node', id: 'n1' }, { kind: 'tag_counts' }] }, sig);
        return {
          c1Seq: c1.headSeq, c2Seq: c2.headSeq, c3Seq: c3.headSeq, dedup: !!dup.deduplicated,
          casCode: cas.code, casVer: cas.serverVersion, idemCode: idem.code,
          snapSeq: snap.asOfSeq, patchedBody: snap.results[0].node.body,
        };
      })()`);
      assert.equal(txRes.c1Seq, 1);
      assert.equal(txRes.c2Seq, 2);
      assert.equal(txRes.c3Seq, 3);
      assert.equal(txRes.dedup, true);
      assert.equal(txRes.casCode, 'E_CAS_CONFLICT');
      assert.equal(txRes.casVer, 2);
      assert.equal(txRes.idemCode, 'E_IDEMPOTENCY_MISMATCH');
      assert.equal(txRes.snapSeq, 3);
      assert.deepEqual(txRes.patchedBody, { text: 'hi', meta: { a: 1, c: 3 } });

      // Close Tab 1 abruptly -> Tab 2 survives and keeps receiving hydrated deltas + echoedOpIds + reconnects with monotonic cursor!
      await cdp!.closeTab(tab1.targetId);
      await sleep(40);
      // Drop SSE -> SharedWorker reconnects silently (<2s) carrying monotonic `cursors=default.<uid>.3@1`!
      srv.floorSeq = 5;
      srv.headSeq = 5;
      srv.dropSse();
      for (let i = 0; i < 40 && srv.sseUrls.length < 2; i++) await sleep(30);
      assert.ok(srv.sseUrls.length >= 2);
      assert.ok(decodeURIComponent(srv.sseUrls[1]!).includes(`cursors=default.${srv.storeUid}.3@1`), `got ${srv.sseUrls[1]}`);

      // Verify probeOp 2-phase pending -> unknown on boot_id change + committed + rejected.
      srv.ops.set('op-2phase', { hash: 'h', status: 'pending', bootId: 'boot-1' });
      assert.equal(await cdp!.eval<string>(tab2.sessionId, `window.__tr.probeOp('default', 'op-2phase', window.__ac.signal).then((r) => r.status)`), 'pending');
      srv.bootId = 'boot-2';
      assert.equal(await cdp!.eval<string>(tab2.sessionId, `window.__tr.probeOp('default', 'op-2phase', window.__ac.signal).then((r) => r.status)`), 'unknown');

      // Check Tab 2 received deltas 1..3 (with echoedOpIds + int-PK row hydration), silent reconnect, and gap_exceeded resync!
      const tab2Summary = await cdp!.eval<{ deltaSeqs: number[]; echoed: string[]; silentSeen: boolean; resyncReason: string | null; rowPk: unknown }>(tab2.sessionId, `(() => {
        const ds = window.__evs.filter((e) => e.kind === 'delta');
        const rs = window.__evs.find((e) => e.kind === 'resync');
        const rowOp = ds.flatMap((d) => d.ops).find((o) => o.kind === 'table_put');
        return {
          deltaSeqs: ds.map((d) => d.txSeq),
          echoed: ds.flatMap((d) => d.echoedOpIds || []),
          silentSeen: window.__evs.some((e) => e.kind === 'status' && e.state === 'reconnecting' && e.silent === true),
          resyncReason: rs ? rs.reason : null,
          rowPk: rowOp ? rowOp.row.pk : null,
        };
      })()`);
      assert.deepEqual(tab2Summary.deltaSeqs, [1, 2, 3]);
      assert.deepEqual(tab2Summary.echoed, ['op-1', 'op-2', 'op-3']);
      assert.equal(tab2Summary.rowPk, 9);
      assert.equal(tab2Summary.silentSeen, true);
      assert.equal(tab2Summary.resyncReason, 'gap_exceeded');

      // 401 flip pauses SSE with auth_required and wipes IDB cleanly!
      srv.requireAuth = true;
      srv.dropSse();
      await sleep(120);
      const authState = await cdp!.eval<{ wiped: number; authEv: boolean; dbs: number }>(tab2.sessionId, `(async () => ({
        wiped: window.__authWiped,
        authEv: window.__evs.some((e) => e.kind === 'status' && e.state === 'auth_required'),
        dbs: (await indexedDB.databases()).filter((d) => (d.name || '').startsWith('imp-ui-v1:') || (d.name || '').startsWith('imp-ui-v2:')).length,
      }))()`);
      assert.equal(authState.wiped, 1);
      assert.equal(authState.authEv, true);
      assert.equal(authState.dbs, 0);
      const urlsAtPause = srv.sseUrls.length;
      await sleep(150);
      assert.equal(srv.sseUrls.length, urlsAtPause); // paused, zero retry storm!

      // Safari fallback (`typeof SharedWorker === 'undefined'`) produces identical direct EventSource semantics!
      srv.requireAuth = false;
      tabSafari = await cdp!.openTab(`${srv.baseUrl}/tab`);
      const safariRes = await cdp!.eval<{ mode: string; hasHello: boolean; committedSeq: number; deltaEcho: boolean }>(tabSafari.sessionId, `(async () => {
        delete window.SharedWorker;
        const { createStoreTransport } = await import('/core/host/store.js');
        const ac = new AbortController();
        const evs = [];
        const tr = createStoreTransport({ tabId: 'safari-tab' });
        tr.connect({ storeId: 'default', storeUid: ${JSON.stringify(srv.storeUid)}, sinceSeq: ${srv.headSeq}, schemaVersion: 1 }, (e) => evs.push(e), ac.signal);
        for (let i = 0; i < 60 && !evs.some((e) => e.kind === 'hello'); i++) await new Promise((r) => setTimeout(r, 25));
        const c = await tr.commit({ storeId: 'default', clientOpId: 'op-safari', preconditions: [], ops: [{ PutNode: { id: 'ns', body: { ok: true } } }] }, ac.signal);
        for (let i = 0; i < 60 && !evs.some((e) => e.kind === 'delta'); i++) await new Promise((r) => setTimeout(r, 25));
        const mode = tr.mode;
        ac.abort();
        tr.close();
        return { mode, hasHello: evs.some((e) => e.kind === 'hello'), committedSeq: c.headSeq, deltaEcho: evs.some((e) => e.kind === 'delta' && (e.echoedOpIds || []).includes('op-safari')) };
      })()`);
      assert.equal(safariRes.mode, 'direct');
      assert.equal(safariRes.hasHello, true);
      assert.equal(safariRes.committedSeq, 6);
      assert.equal(safariRes.deltaEcho, true);
      assert.deepEqual(cdp!.pageErrors.get(tab2.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tabSafari.sessionId), []);
    } finally {
      await cdp!.closeTab(tab1.targetId);
      await cdp!.closeTab(tab2.targetId);
      if (tabSafari) await cdp!.closeTab(tabSafari.targetId);
    }
  });

  it('frame.ts: private MessageChannel RPC inside opaque-origin sandboxed iframe with size/rate/spoof rejection and 0 errors', async () => {
    const tab = await cdp!.openTab(`${srv.baseUrl}/tab`);
    try {
      const res = await cdp!.eval<{
        origin: string; readTitle: string; theme: string; resized: number[]; escaped: string[];
        windowSpoofIgnored: boolean; violations: string[]; abortedClosed: boolean;
      }>(tab.sessionId, `(async () => {
        const { FRAME_VERSION, bindFramePort, createFrameChannel, createFrameTransport } = await import('/core/transports/frame.js');
        const { createMemoryTransport } = await import('/core/transports/memory.js');
        const mem = createMemoryTransport({ storeUid: 'frame-uid' });
        const resized = [];
        const escaped = [];
        let dispatches = 0;

        const iframe = document.createElement('iframe');
        iframe.setAttribute('sandbox', 'allow-scripts');
        iframe.srcdoc = \`<!doctype html><script type="module">
          import { createFrameTransport } from '${srv.baseUrl}/core/transports/frame.js';
          window.addEventListener('message', async (ev) => {
            const port = ev.ports[0];
            if (!port) return;
            // Attempt untrusted window.postMessage('*') spoof -> host must ignore completely!
            parent.postMessage({ v: 1, type: 'frame.dispatch', reqId: '99', command: 'spoof' }, '*');
            const ac = new AbortController();
            const tr = createFrameTransport(port, { signal: ac.signal });
            let gotTheme = '';
            tr.onTheme((t) => { gotTheme = String(t.name); });
            await tr.commit({ storeId: 'default', clientOpId: 'op-leaf', preconditions: [], ops: [{ PutNode: { id: 'leaf-1', body: { title: 'from-sandbox' } } }] }, ac.signal);
            const rd = await tr.read('default', { kind: 'node', id: 'leaf-1' }, ac.signal);
            tr.resize(320);
            tr.escapeFocus('region');
            const out = await tr.dispatch('report', { origin: window.origin, readTitle: rd.node.body.title });
            await new Promise((r) => setTimeout(r, 20));
            await tr.dispatch('theme', { theme: gotTheme, echo: out.command });
          }, { once: true });
        <\\/script>\`;
        let report = null;
        let theme = '';
        const ac2 = new AbortController();
        const ch2 = createFrameChannel();
        let finish;
        const finished = new Promise((r) => { finish = r; });
        const host2 = bindFramePort(ch2.port1, { signal: ac2.signal }, async (m, bad) => {
          if (m.type === 'frame.resize') resized.push(m.height);
          else if (m.type === 'frame.escape_focus') escaped.push(m.dir);
          else if (m.type === 'frame.state' && m.method === 'commit' && m.payload.storeId === 'default') {
            host2.send({ type: 'host.rpc_result', reqId: m.reqId, ok: true, data: await mem.commit(m.payload, ac2.signal) });
          } else if (m.type === 'frame.state' && m.method === 'read' && m.payload.storeId === 'default' && m.payload.query.kind === 'node') {
            host2.send({ type: 'host.rpc_result', reqId: m.reqId, ok: true, data: await mem.read(m.payload.storeId, m.payload.query, ac2.signal) });
          } else if (m.type === 'frame.dispatch') {
            dispatches++;
            if (m.command === 'report') { report = m.args; host2.send({ type: 'host.theme', theme: { name: 'obsidian' } }); }
            if (m.command === 'theme') { theme = m.args.theme; finish(); }
            host2.send({ type: 'host.rpc_result', reqId: m.reqId, ok: true, data: { command: m.command } });
          } else bad('unknown_type');
        });
        document.body.appendChild(iframe);
        await new Promise((r) => iframe.addEventListener('load', r, { once: true }));
        iframe.contentWindow.postMessage('init', '*', [ch2.port2]);
        await finished;
        const windowSpoofIgnored = dispatches === 2;
        ac2.abort();
        iframe.remove();

        // E_CAP_DENIED commit maps to permission + sent:false; read rejects; adversarial & rate-flood over real MessageChannel:
        const cf0 = createFrameChannel();
        const fh0 = bindFramePort(cf0.port1, {}, (m) => {
          fh0.send({ type: 'host.rpc_result', reqId: m.reqId, ok: false, error: { code: 'E_CAP_DENIED', message: 'E_CAP_DENIED' } });
        });
        const fl0 = createFrameTransport(cf0.port2, { timeoutMs: 100 });
        const defAc = new AbortController();
        const defCommit = await fl0.commit({ storeId: 'default', clientOpId: 'op-def', preconditions: [], ops: [] }, defAc.signal);
        let defReadDenied = false;
        try { await fl0.read('default', { kind: 'nodes' }, defAc.signal); } catch { defReadDenied = true; }
        fl0.close(); fh0.close();
        if (defCommit.ok || defCommit.kind !== 'permission' || defCommit.sent !== false || !defReadDenied) throw new Error('fail-closed broken');

        const violations = [];
        for (const [msg, cfg] of [
          [{ hello: 'spoof' }, {}],
          [{ v: FRAME_VERSION, type: 'frame.confirm', reqId: '1' }, {}],
          [{ v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'big', args: { payload: 'a'.repeat(2000) } }, { maxBytes: 512 }],
          [{ v: FRAME_VERSION, type: 'frame.dispatch', reqId: '1', command: 'cjk', args: { payload: ['中'.repeat(100), '中'.repeat(100)] } }, { maxBytes: 512 }],
        ]) {
          const c = createFrameChannel();
          bindFramePort(c.port1, { ...cfg, onViolation: (r) => violations.push(r) }, () => {});
          c.port2.postMessage(msg);
          await new Promise((r) => setTimeout(r, 20));
          c.port2.close();
        }
        const cf = createFrameChannel();
        bindFramePort(cf.port1, { burst: 3, ratePerSec: 1, onViolation: (r) => violations.push(r) }, () => {});
        for (let i = 0; i < 8; i++) cf.port2.postMessage({ v: FRAME_VERSION, type: 'frame.escape_focus', dir: 'next' });
        await new Promise((r) => setTimeout(r, 20));
        cf.port2.close();

        return {
          origin: report.origin,
          readTitle: report.readTitle,
          theme,
          resized,
          escaped,
          windowSpoofIgnored,
          violations,
          abortedClosed: host2.closed,
        };
      })()`);

      assert.equal(res.origin, 'null');
      assert.equal(res.readTitle, 'from-sandbox');
      assert.equal(res.theme, 'obsidian');
      assert.deepEqual(res.resized, [320]);
      assert.deepEqual(res.escaped, ['region']);
      assert.equal(res.windowSpoofIgnored, true);
      assert.deepEqual(res.violations, ['bad_envelope', 'forbidden_confirm', 'max_bytes', 'max_bytes', 'rate_limit']);
      assert.equal(res.abortedClosed, true);
      assert.deepEqual(cdp!.pageErrors.get(tab.sessionId), []);
    } finally {
      await cdp!.closeTab(tab.targetId);
    }
  });

  it('sw.ts: real root-scoped Service Worker atomic ui_version, zero split-brain across tabs, 0-RTT offline shell, /api denylist, and <= 100 ms PURGE_AUTH', async () => {
    srv.resetState();
    const V1 = '1111111111111111';
    const V2 = '2222222222222222';
    const tab1 = await cdp!.openTab(`${srv.baseUrl}/sw-app`);
    let tab2: { targetId: string; sessionId: string } | null = null;
    try {
      // 1. Register root-scoped /sw.js and atomically precache V1.
      const reg = await cdp!.eval<{ supported: boolean; controlled: boolean; keys: string[]; bootVer: string; api1: number; api2: number; failedOk: boolean }>(tab1.sessionId, `(async () => {
        const SW = await import('/core/sw.js');
        window.__updates = [];
        window.__purged = false;
        window.__sw = await SW.registerServiceWorker({
          scriptUrl: '/sw.js',
          scope: '/',
          uiVersion: '${V1}',
          assets: ['/assets/${V1}/ui/boot.js', '/assets/${V1}/ui/chunk.js'],
          shellUrl: '/sw-app',
          onUpdateReady: (v) => window.__updates.push(v),
          onAuthPurged: () => { window.__purged = true; },
        });
        if (!navigator.serviceWorker.controller) {
          await new Promise((r) => navigator.serviceWorker.addEventListener('controllerchange', r, { once: true }));
        }
        const m = await import('/assets/${V1}/ui/boot.js');
        // Failed manifest rolls back cleanly.
        const failedOk = await window.__sw.precache('badver', ['/assets/${V1}/ui/boot.js', '/assets/${V1}/ui/missing.js'], '/sw-app');
        // /api/* must NEVER be put into CacheStorage by SW even with Cache-Control: public, max-age=3600!
        const api1 = (await (await fetch('/api/secret', { cache: 'no-cache' })).json()).secret;
        const api2 = (await (await fetch('/api/secret', { cache: 'no-cache' })).json()).secret;
        if ((await caches.match('/api/secret')) !== undefined) throw new Error('/api/secret leaked into CacheStorage');
        return {
          supported: window.__sw.supported,
          controlled: !!navigator.serviceWorker.controller,
          keys: await caches.keys(),
          bootVer: m.version,
          api1,
          api2,
          failedOk,
        };
      })()`);

      assert.equal(reg.supported, true);
      assert.equal(reg.controlled, true);
      assert.equal(reg.bootVer, V1);
      assert.equal(reg.failedOk, false);
      assert.equal(srv.assetHits.get(`/assets/${V1}/ui/boot.js`), 1); // 1 for V1 precache; badver reuses hashed asset from active V1, 0 for dynamic import!
      assert.equal(reg.api1, 1);
      assert.equal(reg.api2, 2);
      assert.deepEqual(reg.keys, [`imp-sw-v2:default:ver:${V1}`]);

      // 2. Stage V2 while Tab 1 stays booted on V1 -> Tab 1 stays pinned to V1 (zero split-brain!), Tab 2 navigates and boots V2!
      srv.uiVersion = V2;
      const staged = await cdp!.eval<{ ok: boolean; updates: string[]; chunkVer: string }>(tab1.sessionId, `(async () => {
        const ok = await window.__sw.precache('${V2}', ['/assets/${V2}/ui/boot.js', '/assets/${V2}/ui/chunk.js'], '/sw-app');
        await new Promise((r) => setTimeout(r, 25));
        const chunk = await import('/assets/${V1}/ui/chunk.js');
        return { ok, updates: window.__updates, chunkVer: chunk.version };
      })()`);
      assert.equal(staged.ok, true);
      assert.deepEqual(staged.updates, [V2]);
      assert.equal(staged.chunkVer, V1);
      assert.equal(srv.assetHits.get(`/assets/${V1}/ui/chunk.js`), 1); // served from pinned V1 cache, 0 network!

      // Tab 2 opens and navigates offline -> gets 0-RTT cached V2 shell while Tab 1 STILL has its pinned V1 chunks!
      tab2 = await cdp!.openTab(`${srv.baseUrl}/sw-app/deep`);
      const tab2Shell = await cdp!.eval<string>(tab2.sessionId, `document.body.textContent || ''`);
      assert.equal(tab2Shell, `shell:${V2}`);

      // Emulate full offline on Tab 2 and navigate to a deep route -> 0-RTT offline shell reload succeeds, while /api/secret rejects (never cached)!
      await cdp!.send('Network.enable', {}, tab2.sessionId);
      await cdp!.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 }, tab2.sessionId);
      await cdp!.send('Page.navigate', { url: `${srv.baseUrl}/sw-app/offline-reload` }, tab2.sessionId);
      await sleep(80);
      const offlineRes = await cdp!.eval<{ body: string; v2Boot: string; apiFailed: boolean; rePrecacheOk: boolean; hasV2: boolean }>(tab2.sessionId, `(async () => {
        const { registerServiceWorker } = await import('/core/sw.js');
        // Second offline tab calling registerServiceWorker({ uiVersion: V2, assets }) must NOT wipe live V2 cache!
        const sw2 = await registerServiceWorker({ scriptUrl: '/sw.js', scope: '/', uiVersion: '${V2}', assets: ['/assets/${V2}/ui/boot.js', '/assets/${V2}/ui/chunk.js'], shellUrl: '/sw-app' });
        const failExtra = await sw2.precache('${V2}', ['/assets/${V2}/ui/boot.js', '/assets/${V2}/ui/missing.js'], '/sw-app');
        const hasV2 = !failExtra && await caches.has('imp-sw-v2:default:ver:${V2}');
        sw2.dispose();
        const m = await import('/assets/${V2}/ui/boot.js');
        let apiFailed = false;
        try { await fetch('/api/secret', { cache: 'no-store' }); } catch { apiFailed = true; }
        return { body: document.body.textContent || '', v2Boot: m.version, apiFailed, rePrecacheOk: sw2.supported, hasV2 };
      })()`);
      assert.equal(offlineRes.body, `shell:${V2}`);
      assert.equal(offlineRes.v2Boot, V2);
      assert.equal(offlineRes.apiFailed, true);
      assert.equal(offlineRes.rePrecacheOk, true);
      assert.equal(offlineRes.hasV2, true);
      await cdp!.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 }, tab2.sessionId);

      // 3. <= 100 ms logout PURGE_AUTH wipes every cache and broadcasts AUTH_PURGED with client ack!
      const purge = await cdp!.eval<{ purgeMs: number; keys: string[]; purgedFlag: boolean }>(tab1.sessionId, `(async () => {
        const t0 = performance.now();
        await window.__sw.purgeAuth();
        const purgeMs = performance.now() - t0;
        await new Promise((r) => setTimeout(r, 20));
        const keys = await caches.keys();
        window.__sw.dispose();
        const regs = await navigator.serviceWorker.getRegistrations();
        await Promise.all(regs.map((r) => r.unregister()));
        return { purgeMs, keys, purgedFlag: window.__purged };
      })()`);
      assert.ok(purge.purgeMs <= 100, `SW purgeAuth took ${purge.purgeMs.toFixed(2)} ms > 100 ms`);
      assert.deepEqual(purge.keys, []);
      assert.equal(purge.purgedFlag, true);
      assert.deepEqual(cdp!.pageErrors.get(tab1.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tab2.sessionId), []);
    } finally {
      await cdp!.closeTab(tab1.targetId);
      if (tab2) await cdp!.closeTab(tab2.targetId);
    }
  });

  it('sw.ts (S3b): real Chromium navigationPreload 1-hop miss & 0-RTT warm hit, allowHotReload V1->V2->V3 rollover, and evicted-pin VERSION_MISS', async () => {
    srv.resetState();
    const V1 = 'aaaa1111aaaa1111';
    const V2 = 'bbbb2222bbbb2222';
    const V3 = 'cccc3333cccc3333';
    srv.uiVersion = V1;
    const tab1 = await cdp!.openTab(`${srv.baseUrl}/sw-app`);
    let tab2: { targetId: string; sessionId: string } | null = null;
    try {
      // 1. Default hotReload:true stays disabled; explicit allowHotReload:true registers and enables navigationPreload on activate.
      const setup = await cdp!.eval<{ defaultSupported: boolean; hotSupported: boolean; preloadEnabled: boolean }>(tab1.sessionId, `(async () => {
        const SW = await import('/core/sw.js');
        const def = await SW.registerServiceWorker({ scriptUrl: '/sw.js', scope: '/', hotReload: true });
        window.__updates1 = [];
        window.__misses1 = [];
        window.__sw1 = await SW.registerServiceWorker({
          scriptUrl: '/sw.js',
          scope: '/',
          hotReload: true,
          allowHotReload: true,
          onUpdateReady: (v) => window.__updates1.push(v),
          onVersionMiss: (m) => window.__misses1.push(m),
        });
        if (!navigator.serviceWorker.controller) {
          await new Promise((r) => navigator.serviceWorker.addEventListener('controllerchange', r, { once: true }));
        }
        const reg = await navigator.serviceWorker.getRegistration('/');
        const np = reg?.navigationPreload ? await reg.navigationPreload.getState() : { enabled: false };
        return { defaultSupported: def.supported, hotSupported: window.__sw1.supported, preloadEnabled: !!np.enabled };
      })()`);
      assert.equal(setup.defaultSupported, false);
      assert.equal(setup.hotSupported, true);
      assert.equal(setup.preloadEnabled, true, 'activate must enable registration.navigationPreload in Chromium');

      // 2. Uncached navigation consumes FetchEvent.preloadResponse in exactly 1 server hop (with Service-Worker-Navigation-Preload header).
      srv.navHits.length = 0;
      tab2 = await cdp!.openTab(`${srv.baseUrl}/sw-app/cold-miss`);
      const missHits = srv.navHits.filter((h) => h.path === '/sw-app/cold-miss');
      assert.equal(missHits.length, 1, `expected single 1-hop preloaded nav request, got ${JSON.stringify(missHits)}`);
      assert.equal(missHits[0]!.preload, 'true', 'expected Service-Worker-Navigation-Preload: true on uncached navigation');
      assert.equal(await cdp!.eval<string>(tab2.sessionId, `document.body.textContent || ''`), `shell:${V1}`);

      // ?token= navigation and /widget_frame strictly bypass SW (no caching, no preload header leak into cache).
      const bypassCheck = await cdp!.eval<{ wfStatus: number; keys: string[] }>(tab2.sessionId, `(async () => {
        const wf = await fetch('/widget_frame');
        return { wfStatus: wf.status, keys: await caches.keys() };
      })()`);
      assert.equal(bypassCheck.wfStatus, 404);
      assert.deepEqual(bypassCheck.keys, []);
      await cdp!.closeTab(tab2.targetId);
      tab2 = null;

      // 3. Precache & pin V1 on tab1, then warm-navigate with artificial server nav delay: 0-RTT cached /shell.html settles
      //    unused preload cleanly with zero unhandled rejections; rapid hot-reload V1 -> V2 -> V3 stages V3 while keeping V1 pinned.
      const rollover = await cdp!.eval<{ ok1: boolean; ok2: boolean; ok3: boolean; updates: string[]; keys: string[]; v1Chunk: string }>(tab1.sessionId, `(async () => {
        const ok1 = await window.__sw1.precache('${V1}', ['/assets/${V1}/ui/boot.js', '/assets/${V1}/ui/chunk.js', '/assets/${V1}/ui/lazy.js'], '/shell.html', true);
        return { ok1, ok2: false, ok3: false, updates: [], keys: await caches.keys(), v1Chunk: '' };
      })()`);
      assert.equal(rollover.ok1, true);
      assert.deepEqual(rollover.keys, [`imp-sw-v2:default:ver:${V1}`]);

      // Rapid hot-reload rebuilds V2 then V3 while tab1 remains open & pinned on V1.
      srv.uiVersion = V2;
      assert.equal(await cdp!.eval<boolean>(tab1.sessionId, `window.__sw1.precache('${V2}', ['/assets/${V2}/ui/boot.js', '/assets/${V2}/ui/chunk.js'], '/shell.html')`), true);
      srv.uiVersion = V3;
      const afterV3 = await cdp!.eval<{ ok3: boolean; updates: string[]; keys: string[]; v1Chunk: string }>(tab1.sessionId, `(async () => {
        const ok3 = await window.__sw1.precache('${V3}', ['/assets/${V3}/ui/boot.js', '/assets/${V3}/ui/chunk.js'], '/shell.html');
        await new Promise((r) => setTimeout(r, 25));
        const m = await import('/assets/${V1}/ui/chunk.js');
        return { ok3, updates: window.__updates1.slice(), keys: (await caches.keys()).sort(), v1Chunk: m.version };
      })()`);
      assert.equal(afterV3.ok3, true);
      assert.deepEqual(afterV3.updates, [V2, V3]);
      assert.equal(afterV3.v1Chunk, V1);
      assert.equal(srv.assetHits.get(`/assets/${V1}/ui/chunk.js`), 1, 'pinned V1 chunk served from cache without network');
      assert.deepEqual(afterV3.keys, [`imp-sw-v2:default:ver:${V1}`, `imp-sw-v2:default:ver:${V3}`].sort());

      // Tab 2 warm navigation promotes V3 atomically in 0-RTT (while a slow preload is in flight and cancelled cleanly).
      srv.navDelayMs = 60;
      const t0 = performance.now();
      tab2 = await cdp!.openTab(`${srv.baseUrl}/sw-app/warm-v3`);
      const tab2Body = await cdp!.eval<string>(tab2.sessionId, `(async () => {
        const SW = await import('/core/sw.js');
        window.__misses2 = [];
        window.__sw2 = await SW.registerServiceWorker({
          scriptUrl: '/sw.js', scope: '/', hotReload: true, allowHotReload: true, uiVersion: '${V3}',
          onVersionMiss: (m) => window.__misses2.push(m),
        });
        const m = await import('/assets/${V3}/ui/boot.js');
        return (document.body.textContent || '') + '|' + m.version;
      })()`);
      assert.equal(tab2Body, `shell:${V3}|${V3}`);
      assert.ok(performance.now() - t0 < 5_000);
      srv.navDelayMs = 0;
      await sleep(80); // Allow any background preload stream to finish/cancel cleanly.

      // 4. Evict tab1's pinned V1 cache bucket and mark V1 404 on server -> lazy V1 import rejects cleanly (zero V3 mix),
      //    no zombie ver:V1 bucket is recreated, and targeted VERSION_MISS fires on tab1 only (not tab2).
      srv.evictedVersions.add(V1);
      const evicted = await cdp!.eval<{ importFailed: boolean; hasV1: boolean; hasV3: boolean; misses: Array<{ uiVersion: string; url: string; activeVersion: string | null; stagedVersion: string | null }> }>(tab1.sessionId, `(async () => {
        await caches.delete('imp-sw-v2:default:ver:${V1}');
        let importFailed = false;
        try { await import('/assets/${V1}/ui/lazy.js?evicted=1'); } catch { importFailed = true; }
        await new Promise((r) => setTimeout(r, 30));
        return {
          importFailed,
          hasV1: await caches.has('imp-sw-v2:default:ver:${V1}'),
          hasV3: await caches.has('imp-sw-v2:default:ver:${V3}'),
          misses: window.__misses1.slice(),
        };
      })()`);
      assert.equal(evicted.importFailed, true);
      assert.equal(evicted.hasV1, false, 'evicted V1 cache must not resurrect as a zombie bucket');
      assert.equal(evicted.hasV3, true);
      assert.equal(evicted.misses.length, 1);
      assert.equal(evicted.misses[0]!.uiVersion, V1);
      assert.equal(evicted.misses[0]!.activeVersion, V3);
      assert.equal(evicted.misses[0]!.stagedVersion, null);
      assert.match(evicted.misses[0]!.url, new RegExp(`/assets/${V1}/ui/lazy\\.js`));
      const tab2Misses = await cdp!.eval<number>(tab2.sessionId, `window.__misses2.length`);
      assert.equal(tab2Misses, 0, 'VERSION_MISS must target only the evicted pinned client');

      // 5. Purge cleanup <= 100 ms + zero page errors across both tabs.
      const cleaned = await cdp!.eval<{ ms: number; keys: string[] }>(tab1.sessionId, `(async () => {
        const t = performance.now();
        await window.__sw1.purgeAuth(true);
        const ms = performance.now() - t;
        window.__sw1.dispose();
        const regs = await navigator.serviceWorker.getRegistrations();
        await Promise.all(regs.map((r) => r.unregister()));
        return { ms, keys: await caches.keys() };
      })()`);
      assert.ok(cleaned.ms <= 100, `purgeAuth took ${cleaned.ms.toFixed(2)} ms > 100 ms`);
      assert.deepEqual(cleaned.keys, []);
      assert.deepEqual(cdp!.pageErrors.get(tab1.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tab2.sessionId), []);
    } finally {
      srv.navDelayMs = 0;
      await cdp!.closeTab(tab1.targetId);
      if (tab2) await cdp!.closeTab(tab2.targetId);
    }
  });

  it('sw.ts (task-7523): 16x dropped asset fetches return 503 with 0 unhandled rejections & 0 preloadResponse warnings', async () => {
    srv.resetState();
    const V1 = 'dddd4444dddd4444';
    srv.uiVersion = V1;
    cdp!.logEntries.length = 0;
    cdp!.swErrors.length = 0;
    const tab1 = await cdp!.openTab(`${srv.baseUrl}/sw-app`);
    await cdp!.send('ServiceWorker.enable', {}, tab1.sessionId).catch(() => {});
    let tab2: { targetId: string; sessionId: string } | null = null;
    let tab3: { targetId: string; sessionId: string } | null = null;
    const swSessions: string[] = [];
    try {
      const primed = await cdp!.eval<boolean>(tab1.sessionId, `(async () => {
        const SW = await import('/core/sw.js');
        window.__sw7523 = await SW.registerServiceWorker({ scriptUrl: '/sw.js', scope: '/', hotReload: true, allowHotReload: true });
        if (!navigator.serviceWorker.controller) {
          await new Promise((r) => navigator.serviceWorker.addEventListener('controllerchange', r, { once: true }));
        }
        return await window.__sw7523.precache('${V1}', ['/assets/${V1}/ui/boot.js'], '/shell.html', true);
      })()`);
      assert.equal(primed, true);

      // Attach to the active service_worker target to catch any SW-side Runtime.exceptionThrown.
      const targets = (await cdp!.send('Target.getTargets')) as { targetInfos?: Array<{ targetId: string; type: string; url: string }> };
      for (const info of targets.targetInfos ?? []) {
        if (info.type === 'service_worker' && info.url.startsWith(srv.baseUrl)) {
          const { sessionId } = (await cdp!.send('Target.attachToTarget', { targetId: info.targetId, flatten: true })) as { sessionId: string };
          cdp!.pageErrors.set(sessionId, []);
          await cdp!.send('Runtime.enable', {}, sessionId);
          await cdp!.send('Log.enable', {}, sessionId).catch(() => {});
          swSessions.push(sessionId);
        }
      }
      cdp!.logEntries.length = 0;
      cdp!.swErrors.length = 0;

      // 1. Warm-hit navigation with slow server preload + bypassed /pair navigation: 0 preloadResponse warnings.
      srv.navDelayMs = 150;
      tab2 = await cdp!.openTab(`${srv.baseUrl}/sw-app/warm-preload`);
      assert.equal(await cdp!.eval<string>(tab2.sessionId, `document.body.textContent || ''`), `shell:${V1}`);
      tab3 = await cdp!.openTab(`${srv.baseUrl}/pair`);
      assert.equal(await cdp!.eval<string>(tab3.sessionId, `document.body.textContent || ''`), 'pair-page');
      await sleep(250);
      srv.navDelayMs = 0;

      // 2. Simulate server restart dropping 16 concurrent uncached asset sockets.
      srv.dropAssets = true;
      const results = await cdp!.eval<{ statuses: number[]; ccs: string[]; storeStatus: number; cachedStores: string[] }>(tab1.sessionId, `(async () => {
        const reqs = Array.from({ length: 16 }, (_, i) =>
          fetch('/assets/${V1}/ui/drop-' + i + '.js').then((r) => ({ s: r.status, cc: r.headers.get('cache-control') || '' }))
        );
        const out = await Promise.all(reqs);
        const sr = await fetch('/stores/primary/api/v1/read', { method: 'POST' });
        const cachedStores = [];
        for (const k of await caches.keys()) {
          const c = await caches.open(k);
          for (const rq of await c.keys()) {
            if (rq.url.includes('/stores/') || rq.url.includes('/api/') || rq.url.includes('/drop-')) cachedStores.push(rq.url);
          }
        }
        return { statuses: out.map((x) => x.s), ccs: out.map((x) => x.cc), storeStatus: sr.status, cachedStores };
      })()`);
      srv.dropAssets = false;
      await sleep(100);

      assert.deepEqual(results.statuses, Array(16).fill(503), 'all 16 dropped fetches must resolve to 503');
      assert.deepEqual(results.ccs, Array(16).fill('no-store'));
      assert.equal(results.storeStatus, 200, '/stores/* must bypass SW cleanly');
      assert.deepEqual(results.cachedStores, [], 'neither /stores/*, /api/*, nor 503 responses may be cached');

      const badLogs = cdp!.logEntries.filter((l) =>
        /preloadResponse|FetchEvent.*promise was rejected|Uncaught \(in promise\)|Failed to fetch/i.test(l),
      );
      assert.deepEqual(badLogs, [], `unexpected SW console/log warnings: ${JSON.stringify(badLogs)}`);
      assert.deepEqual(cdp!.swErrors, [], `unexpected ServiceWorker.workerErrorReported: ${JSON.stringify(cdp!.swErrors)}`);
      assert.deepEqual(cdp!.pageErrors.get(tab1.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tab2.sessionId), []);
      assert.deepEqual(cdp!.pageErrors.get(tab3.sessionId), []);
      for (const sid of swSessions) {
        assert.deepEqual(cdp!.pageErrors.get(sid), [], `unexpected SW exception on ${sid}`);
      }

      await cdp!.eval<void>(tab1.sessionId, `(async () => {
        await window.__sw7523.purgeAuth(true);
        window.__sw7523.dispose();
        for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister();
      })()`);
    } finally {
      srv.navDelayMs = 0;
      srv.dropAssets = false;
      await cdp!.closeTab(tab1.targetId);
      if (tab2) await cdp!.closeTab(tab2.targetId);
      if (tab3) await cdp!.closeTab(tab3.targetId);
    }
  });

  it('state.ts + idb.ts (Offline M2.1): real IndexedDB same-frame enqueue, blob pins, edit/cancel cascade, 2-tab non-stealing Web Lock, and probeOp reload recovery', async () => {
    const tabA = await cdp!.openTab(`${srv.baseUrl}/tab`);
    const tabB = await cdp!.openTab(`${srv.baseUrl}/tab`);
    try {
      const offlineRes = await cdp!.eval<{
        syncTx: Array<{ names: string[]; mode: string }>;
        editedText: string | undefined;
        noCascadeReason: string;
        cancelled: string[];
        orphanGone: boolean;
        draftKept: boolean;
      }>(tabA.sessionId, `(async () => {
        const { createIdbStorage, createLeaderLock } = await import('/core/idb.js');
        const { createState } = await import('/core/state.js');
        const idb = createIdbStorage({ instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default' });
        await idb.runWrite((d) => new Promise((ok, no) => {
          const tx = d.transaction('blobs', 'readwrite');
          const s = tx.objectStore('blobs');
          s.put({ id: 'b1', mime: 'image/png', filename: '1.png', size: 2, data: new Blob(['ok']), state: 'staged', pinned: 0, pinRefs: [], createdAt: 1, touchedAt: 1 });
          s.put({ id: 'b2', mime: 'image/png', filename: '2.png', size: 2, data: new Blob(['ok']), state: 'staged', pinned: 1, pinRefs: ['draft:x'], createdAt: 1, touchedAt: 1 });
          tx.oncomplete = ok; tx.onerror = () => no(tx.error);
        }));
        window.__commitsA = [];
        window.__emitA = null;
        const tr = {
          connect(_c, fn) { window.__emitA = fn; fn({ kind: 'status', state: 'offline' }); },
          read: async () => ({ kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 0 }),
          commit: async (req) => {
            window.__commitsA.push(req.clientOpId);
            if (req.clientOpId === 'op-hold') await new Promise((r) => { window.__relA = r; });
            return { ok: true, headSeq: 1 };
          },
          probeOp: async () => ({ status: 'not_found' }),
        };
        const st = createState({
          transport: tr, storage: idb, instanceId: 'inst_cdp', principalHash: 'ph_cdp',
          url: null, locks: createLeaderLock(),
        });
        window.__stA = st; window.__idbA = idb;
        await st.ready;
        const db = await idb.open();
        const syncTx = [];
        const origTx = db.transaction.bind(db);
        db.transaction = (names, mode) => { syncTx.push({ names: Array.isArray(names) ? names : [names], mode }); return origTx(names, mode); };
        const p = st.enqueue({ clientOpId: 'up-1', door: 'two-way', ops: [], action: { kind: 'blob.upload', payload: {} }, blobRefs: ['b1', 'b2'], quiet: true });
        const snap = syncTx.slice();
        db.transaction = origTx;
        await p;
        await st.enqueue({ clientOpId: 'm-1', door: 'two-way', dependsOn: ['up-1'], ops: [{ PutNode: { id: 'n1', body: { text: 'a' } } }], blobRefs: ['b1'] });
        await st.enqueue({ clientOpId: 'm-2', door: 'two-way', dependsOn: ['m-1'], ops: [{ PutNode: { id: 'n2', body: { text: 'b' } } }] });
        const ed = await st.editQueued('m-1', { ops: [{ PutNode: { id: 'n1', body: { text: 'edited' } } }] });
        const noCas = await st.cancelQueued('m-1');
        const cas = await st.cancelQueued('m-1', { cascade: true });
        const orphanGone = (await idb.getBlob('b1')) === null;
        const draftKept = (await idb.getBlob('b2'))?.pinned === 1;
        await st.enqueue({ clientOpId: 'op-hold', door: 'two-way', ops: [{ PutNode: { id: 'nh', body: {} } }] });
        await st.enqueue({ clientOpId: 'op-next', door: 'two-way', dependsOn: ['op-hold'], ops: [{ PutNode: { id: 'nn', body: {} } }] });
        return {
          syncTx: snap,
          editedText: ed.ok ? ed.entry.ops[0].PutNode.body.text : undefined,
          noCascadeReason: noCas.ok ? 'ok' : noCas.reason,
          cancelled: cas.ok ? cas.cancelled.map((e) => e.clientOpId).sort() : [],
          orphanGone, draftKept,
        };
      })()`);
      assert.deepEqual(offlineRes.syncTx, [{ names: ['outbox', 'blobs'], mode: 'readwrite' }]);
      assert.equal(offlineRes.editedText, 'edited');
      assert.equal(offlineRes.noCascadeReason, 'has_dependents');
      assert.deepEqual(offlineRes.cancelled, ['m-1', 'm-2', 'up-1']);
      assert.equal(offlineRes.orphanGone, true);
      assert.equal(offlineRes.draftKept, true);

      // Tab A goes live and holds the real scoped Web Lock on op-hold.
      const heldLocks = await cdp!.eval<string[]>(tabA.sessionId, `(async () => {
        window.__emitA({ kind: 'hello', storeId: 'default', storeUid: 'u1', headSeq: 0, schemaVersion: 1 });
        for (let i = 0; i < 60 && !window.__commitsA.includes('op-hold'); i++) await new Promise((r) => setTimeout(r, 10));
        return (await navigator.locks.query()).held.map((l) => l.name);
      })()`);
      assert.ok(heldLocks.includes('imp-ui-v2:lock:inst_cdp:ph_cdp:default:ob'), `held=${JSON.stringify(heldLocks)}`);

      // Tab B opens live on the same scope: must NOT steal, and edit/cancel return already_sending.
      const followerRes = await cdp!.eval<{ commitsB: string[]; editReason: string; cancelReason: string }>(tabB.sessionId, `(async () => {
        const { createIdbStorage, createLeaderLock } = await import('/core/idb.js');
        const { createState } = await import('/core/state.js');
        window.__commitsB = []; window.__probesB = [];
        const idb = createIdbStorage({ instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'default' });
        const tr = {
          connect(_c, fn) { fn({ kind: 'hello', storeId: 'default', storeUid: 'u1', headSeq: 1, schemaVersion: 1 }); },
          read: async () => ({ kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 1 }),
          commit: async (req) => { window.__commitsB.push(req.clientOpId); return { ok: true, headSeq: 2 }; },
          probeOp: async (_s, id) => {
            window.__probesB.push(id);
            return id === 'op-hold' ? { status: 'committed', seq: 1 } : { status: 'not_found' };
          },
        };
        window.__stB = createState({
          transport: tr, storage: idb, instanceId: 'inst_cdp', principalHash: 'ph_cdp',
          url: null, locks: createLeaderLock(),
        });
        await window.__stB.ready;
        await new Promise((r) => setTimeout(r, 150));
        const er = await window.__stB.editQueued('op-next', { label: 'race' });
        const cr = await window.__stB.cancelQueued('op-next');
        return { commitsB: window.__commitsB.slice(), editReason: er.ok ? 'ok' : er.reason, cancelReason: cr.ok ? 'ok' : cr.reason };
      })()`);
      assert.deepEqual(followerRes, { commitsB: [], editReason: 'already_sending', cancelReason: 'already_sending' });

      // Crash/close Tab A mid-flight: Tab B acquires the Web Lock, probes op-hold (committed, 0 resend), then drains op-next.
      await cdp!.closeTab(tabA.targetId);
      const takeover = await cdp!.eval<{ probesB: string[]; commitsB: string[]; staleStatus: string | undefined; freshResent: string[] }>(tabB.sessionId, `(async () => {
        for (let i = 0; i < 80 && !window.__commitsB.includes('op-next'); i++) await new Promise((r) => setTimeout(r, 25));
        const probesB = window.__probesB.slice(), commitsB = window.__commitsB.slice();
        window.__stB.dispose();

        // Reload probeOp 6-day TTL check against real IndexedDB.
        const { createIdbStorage, purgeInstance } = await import('/core/idb.js');
        const { createState } = await import('/core/state.js');
        const now = 1_700_000_000_000, sixD = 518_400_000;
        const idb2 = createIdbStorage({ instanceId: 'inst_cdp', principalHash: 'ph_cdp', storeId: 'ttl' });
        await idb2.saveOutbox([
          { clientOpId: 'f', storeId: 'ttl', door: 'two-way', dependsOn: [], preconditions: [], ops: [{ PutNode: { id: 'f', body: {} } }], baseSnapshot: {}, status: 'inflight', attempts: 1, createdAt: now - sixD, lastAttemptAt: now - (sixD - 1) },
          { clientOpId: 's', storeId: 'ttl', door: 'two-way', dependsOn: [], preconditions: [], ops: [{ PutNode: { id: 's', body: {} } }], baseSnapshot: {}, status: 'inflight', attempts: 1, createdAt: now - sixD, lastAttemptAt: now - sixD },
        ]);
        const freshResent = [];
        const st2 = createState({
          storeId: 'ttl', instanceId: 'inst_cdp', principalHash: 'ph_cdp', storage: idb2, url: null, now: () => now,
          transport: {
            connect(_c, fn) { fn({ kind: 'hello', storeId: 'ttl', storeUid: 'u1', headSeq: 0, schemaVersion: 1 }); },
            read: async () => ({ kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 0 }),
            commit: async (req) => { freshResent.push(req.clientOpId); return { ok: true, headSeq: 0 }; },
            probeOp: async () => ({ status: 'not_found' }),
          },
        });
        await st2.ready;
        for (let i = 0; i < 60 && st2.outbox.value.find((e) => e.clientOpId === 's')?.status !== 'unknown'; i++) await new Promise((r) => setTimeout(r, 15));
        const staleStatus = st2.outbox.value.find((e) => e.clientOpId === 's')?.status;
        st2.dispose();
        await purgeInstance('inst_cdp');
        return { probesB, commitsB, staleStatus, freshResent };
      })()`);
      assert.deepEqual(takeover.probesB, ['op-hold']);
      assert.deepEqual(takeover.commitsB, ['op-next']);
      assert.equal(takeover.staleStatus, 'unknown');
      assert.deepEqual(takeover.freshResent, ['f']);
      assert.deepEqual(cdp!.pageErrors.get(tabB.sessionId), []);
    } finally {
      await cdp!.closeTab(tabA.targetId).catch(() => {});
      await cdp!.closeTab(tabB.targetId).catch(() => {});
    }
  });

  it('task-6772: N=5 tabs coalesce identical reads to 1 origin GET, cap concurrency <= 4, push O(1) chrome_summary with 0 heartbeat refetches, hide lastSeq & degrade without SharedWorker', async () => {
    srv.dropSse();
    srv.resetState();
    srv.headSeq = 10;
    const tabs: { targetId: string; sessionId: string }[] = [];
    let fallbackTab: { targetId: string; sessionId: string } | null = null;
    try {
      for (let i = 0; i < 5; i++) {
        tabs.push(await cdp!.openTab(`${srv.baseUrl}/app?tab=c${i + 1}`));
      }
      // Boot all 5 tabs against the shared `/core/host/sse_worker.js` SharedWorker (`chrome_summary=1` + `WatchFilter`),
      // plus `createImpClient` and a mounted first-party widget whose `state.sync` must never expose `lastSeq`.
      await Promise.all(tabs.map((tab, i) => cdp!.eval(tab.sessionId, `(async () => {
        const [{ createImpClient }, { createStoreTransport }, { signal, effect }, { createWidgetRegistry }] = await Promise.all([
          import('/core/host/client.js'),
          import('/core/host/store.js'),
          import('/core/reactive.js'),
          import('/core/widgets.js'),
        ]);
        const client = createImpClient({ instanceId: 'step2-5tab', workerUrl: '/core/host/sse_worker.js' });
        const summaries = [];
        const events = [];
        const rawSync = signal({ storeId: 'default', phase: 'live', lastSeq: 10, pendingCount: 0, conflictCount: 0, unknownCount: 0, lastSyncedAt: 1000 });
        const chromeSig = signal(null);
        const pluginWakeups = [];
        const reg = createWidgetRegistry({
          allowFirstParty: true,
          state: { sync: rawSync, mutate: async () => ({}), local: (_s, _k, fb) => signal(fb) },
          chromeSummary: chromeSig,
        });
        const wAc = new AbortController();
        reg.register(
          { schemaVersion: 1, kind: 'step2.badge', title: 'Step 2 Badge', mode: 'module', capabilities: { capabilities: ['ui.read'] } },
          {
            trust: 'first-party',
            signal: wAc.signal,
            factory(root, ctx) {
              const off = effect(() => {
                const s = ctx.state?.sync?.value;
                pluginWakeups.push({ phase: s?.phase, lastSeqUndef: s?.lastSeq === undefined, hasLastSeq: s ? ('lastSeq' in s) : false, lastSyncedUndef: s?.lastSyncedAt === undefined });
              });
              const el = document.createElement('span');
              const offSum = effect(() => {
                const cs = ctx.chromeSummary?.value;
                el.textContent = cs ? \`w=\${cs.waitingCount},a=\${cs.openApprovals},t=\${cs.activeTasks}\` : 'empty';
              });
              root.appendChild(el);
              ctx.signal.addEventListener('abort', () => { off(); offSum(); }, { once: true });
            },
          },
        );
        const host = document.createElement('div');
        document.body.appendChild(host);
        const mounted = await reg.mount({ kind: 'step2.badge', root: host, paneId: 'p${i}', signal: wAc.signal });
        const tr = createStoreTransport({
          workerUrl: '/core/host/sse_worker.js',
          instanceId: 'step2-5tab',
          tabId: 'tab-${i + 1}',
          chromeSummary: true,
          watchFilter: { excludePrefixes: ['agent:'] },
          onChromeSummary(s) { summaries.push(s); chromeSig.value = s; },
        });
        tr.connect({ storeId: 'default', storeUid: '${srv.storeUid}', sinceSeq: 10, schemaVersion: 1 }, (msg) => {
          if (msg.kind === 'delta') { events.push(msg); rawSync.value = { ...rawSync.value, lastSeq: msg.seq, lastSyncedAt: Date.now() }; }
        }, wAc.signal);
        window.__t = { client, tr, mounted, host, rawSync, summaries, events, pluginWakeups };
        return client.readMode;
      })()`)));

      for (let i = 0; i < 60 && srv.sseConns.filter((c) => !c.closed).length === 0; i++) await sleep(20);
      assert.equal(srv.sseConns.filter((c) => !c.closed).length, 1, 'all 5 tabs must share 1 upstream /api/events SSE stream');
      assert.equal(srv.sseUrls.length, 1);
      assert.match(srv.sseUrls[0]!, /chrome_summary=1/);
      assert.match(srv.sseUrls[0]!, /exclude_prefixes=agent%3A/);

      // 1. N=5 concurrent identical GETs coalesce to EXACTLY 1 origin GET per resource.
      const coalesced = await Promise.all(tabs.map((tab) => cdp!.eval<{
        mode: string;
        waiting: { hit: number; path: string };
        tasks: { hit: number; path: string };
      }>(tab.sessionId, `(async () => {
        const [waiting, tasks] = await Promise.all([
          window.__t.client.json('/api/waiting'),
          window.__t.client.json('/api/tasks/summary'),
        ]);
        return { mode: window.__t.client.readMode, waiting, tasks };
      })()`)));
      for (const r of coalesced) {
        assert.equal(r.mode, 'shared-worker');
        assert.equal(r.waiting.hit, 1);
        assert.equal(r.tasks.hit, 1);
      }
      assert.equal(srv.readHits.get('GET /api/waiting'), 1, '5-tab /api/waiting must hit origin once');
      assert.equal(srv.readHits.get('GET /api/tasks/summary'), 1, '5-tab /api/tasks/summary must hit origin once');

      // 2. Cross-tab semaphore caps concurrent distinct origin reads at <= 4 across 10 simultaneous GETs (2 per tab).
      srv.readPeakInFlight = 0;
      const distinct = await Promise.all(tabs.map((tab, i) => cdp!.eval<number[]>(tab.sessionId, `(async () => {
        const [a, b] = await Promise.all([
          window.__t.client.json('/api/coalesce/slow?ms=60&k=${i * 2}'),
          window.__t.client.json('/api/coalesce/slow?ms=60&k=${i * 2 + 1}'),
        ]);
        return [a.hit, b.hit];
      })()`)));
      assert.equal(distinct.flat().length, 10);
      assert.ok(srv.readPeakInFlight >= 2 && srv.readPeakInFlight <= 4, `peak concurrent reads ${srv.readPeakInFlight} exceeded cap 4`);

      // 3. Auth-header isolation, POST mutation bypass, non-sticky 500 retry, and partial vs all-caller AbortSignal.
      const authRes = await Promise.all([
        cdp!.eval<{ auth: string }>(tabs[0]!.sessionId, `window.__t.client.json('/api/coalesce/auth?ms=50', { headers: { authorization: 'Bearer tok-a' } })`),
        cdp!.eval<{ auth: string }>(tabs[1]!.sessionId, `window.__t.client.json('/api/coalesce/auth?ms=50', { headers: { authorization: 'Bearer tok-b' } })`),
        cdp!.eval<{ auth: string }>(tabs[2]!.sessionId, `window.__t.client.json('/api/coalesce/auth?ms=50', { headers: { authorization: 'Bearer tok-a' } })`),
      ]);
      assert.deepEqual(authRes.map((r) => r.auth), ['Bearer tok-a', 'Bearer tok-b', 'Bearer tok-a']);
      assert.equal(srv.readHits.get('GET /api/coalesce/auth?ms=50'), 2, 'distinct auth headers must never coalesce');

      await Promise.all(tabs.map((tab) => cdp!.eval(tab.sessionId, `window.__t.client.json('/api/coalesce/mut?ms=30', { method: 'POST', body: '{}' })`)));
      assert.equal(srv.readHits.get('POST /api/coalesce/mut?ms=30'), 5, 'POST mutations must never coalesce');

      const flakyFirst = await Promise.all(tabs.slice(0, 3).map((tab) =>
        cdp!.eval<number>(tab.sessionId, `window.__t.client.fetch('/api/coalesce/flaky').then((r) => r.status)`)));
      assert.deepEqual(flakyFirst, [500, 500, 500]);
      const flakyRetry = await cdp!.eval<number>(tabs[0]!.sessionId, `window.__t.client.fetch('/api/coalesce/flaky').then((r) => r.status)`);
      assert.equal(flakyRetry, 200, 'failed 500 read must never stick across retry');
      assert.equal(srv.readHits.get('GET /api/coalesce/flaky'), 2);

      // Partial abort: 4 of 5 tabs abort -> origin stays alive and 5th tab gets 200.
      const partialKey = 'GET /api/coalesce/hold/partial';
      const partialPromises = tabs.map((tab) => cdp!.eval<string>(tab.sessionId, `(async () => {
        const ac = window.__pac = new AbortController();
        return await window.__t.client.json('/api/coalesce/hold/partial', { signal: ac.signal }).then(() => 'ok', (e) => e.name);
      })()`));
      for (let i = 0; i < 60 && !srv.readGates.has(partialKey); i++) await sleep(15);
      await sleep(25);
      await Promise.all(tabs.slice(0, 4).map((tab) => cdp!.eval(tab.sessionId, `(window.__pac.abort(), true)`)));
      assert.deepEqual(await Promise.all(partialPromises.slice(0, 4)), ['AbortError', 'AbortError', 'AbortError', 'AbortError']);
      await sleep(30);
      assert.equal(srv.readAborts.has(partialKey), false, 'partial abort must NOT cancel origin GET');
      srv.readGates.get(partialKey)?.();
      assert.equal(await partialPromises[4], 'ok');
      assert.equal(srv.readHits.get(partialKey), 1);

      // Full abort: all 5 tabs abort -> origin fetch IS canceled!
      const allKey = 'GET /api/coalesce/hold/all';
      const allPromises = tabs.map((tab) => cdp!.eval<string>(tab.sessionId, `(async () => {
        const ac = window.__aac = new AbortController();
        return await window.__t.client.json('/api/coalesce/hold/all', { signal: ac.signal }).then(() => 'ok', (e) => e.name);
      })()`));
      for (let i = 0; i < 60 && !srv.readGates.has(allKey); i++) await sleep(15);
      await sleep(25);
      await Promise.all(tabs.map((tab) => cdp!.eval(tab.sessionId, `(window.__aac.abort(), true)`)));
      assert.deepEqual(await Promise.all(allPromises), ['AbortError', 'AbortError', 'AbortError', 'AbortError', 'AbortError']);
      for (let i = 0; i < 60 && !srv.readAborts.has(allKey); i++) await sleep(15);
      assert.equal(srv.readAborts.has(allKey), true, 'aborting all waiting callers must cancel origin GET');

      // 4. Push 20 heartbeat ticks + 1 `chrome_summary` delta: 0 `/api/waiting` or `/api/tasks/summary` refetches,
      // 0 plugin `state.sync` wakeups (and `lastSeq === undefined`), and O(1) badge update across all 5 tabs!
      for (let s = 11; s <= 30; s++) {
        srv.headSeq = s;
        await Promise.all(tabs.map((tab) => cdp!.eval(tab.sessionId, `(window.__t.rawSync.value = { ...window.__t.rawSync.value, lastSeq: ${s}, lastSyncedAt: ${1000 + s} }, true)`)));
      }
      srv.headSeq = 31;
      srv.sendSse('chrome_summary', {
        seq: 31,
        store_id: 'default',
        waiting_count: 3,
        waiting_for_me_count: 2,
        open_approvals: 1,
        active_tasks: 7,
        tasks: { store_id: 'default', active_count: 7, needs_you_count: 2, pending_tool_access_count: 1 },
      });
      await sleep(80);
      const chromeStates = await Promise.all(tabs.map((tab) => cdp!.eval<{
        badge: string;
        count: number;
        wakeups: { phase: string; lastSeq: unknown; hasLastSeq: boolean; lastSyncedAt: unknown }[];
      }>(tab.sessionId, `({
        badge: window.__t.host.textContent || '',
        count: window.__t.summaries.length,
        wakeups: window.__t.pluginWakeups,
      })`)));
      for (const st of chromeStates) {
        assert.equal(st.badge, 'w=3,a=1,t=7');
        assert.equal(st.count, 1);
        assert.deepEqual(st.wakeups, [{ phase: 'live', lastSeqUndef: true, hasLastSeq: false, lastSyncedUndef: true }]);
      }
      assert.equal(srv.readHits.get('GET /api/waiting'), 1, '0 heartbeat-driven /api/waiting refetches');
      assert.equal(srv.readHits.get('GET /api/tasks/summary'), 1, '0 heartbeat-driven /api/tasks/summary refetches');

      // 5. Graceful non-SharedWorker fallback (Safari / iOS WKWebView): identical coalescing + <= 4 cap + 0 errors.
      fallbackTab = await cdp!.openTab(`${srv.baseUrl}/app?tab=safari`);
      srv.readPeakInFlight = 0;
      const fb = await cdp!.eval<{ mode: string; hits: number[]; distinctCount: number }>(fallbackTab.sessionId, `(async () => {
        delete globalThis.SharedWorker;
        const { createImpClient } = await import('/core/host/client.js');
        const c = createImpClient({ instanceId: 'safari-fb' });
        const same = await Promise.all(Array.from({ length: 5 }, () => c.json('/api/coalesce/safari-same?ms=40')));
        const many = await Promise.all(Array.from({ length: 8 }, (_, k) => c.json('/api/coalesce/safari-cap?ms=45&k=' + k)));
        return { mode: c.readMode, hits: same.map((r) => r.hit), distinctCount: many.length };
      })()`);
      assert.equal(fb.mode, 'in-tab');
      assert.deepEqual(fb.hits, [1, 1, 1, 1, 1]);
      assert.equal(fb.distinctCount, 8);
      assert.equal(srv.readHits.get('GET /api/coalesce/safari-same?ms=40'), 1);
      assert.ok(srv.readPeakInFlight >= 2 && srv.readPeakInFlight <= 4, `fallback peak ${srv.readPeakInFlight} exceeded cap 4`);
      assert.deepEqual(cdp!.pageErrors.get(fallbackTab.sessionId), []);

      for (const tab of tabs) {
        await cdp!.eval(tab.sessionId, `(window.__t.mounted.unmount(), window.__t.tr.close(), true)`);
        assert.deepEqual(cdp!.pageErrors.get(tab.sessionId), []);
      }
    } finally {
      if (fallbackTab) await cdp!.closeTab(fallbackTab.targetId).catch(() => {});
      for (const tab of tabs) await cdp!.closeTab(tab.targetId).catch(() => {});
    }
  });
});
