/**
 * Deterministic N=6 multi-tab headless Chrome CDP connection & latency budget gate.
 *
 * Runs against a strictly hermetic local HTTP/1.1 `127.0.0.1:0` server serving the compiled
 * `clients/web/core/dist`, `clients/web/core/host/dist`, and `clients/web/core/transports/dist` bundles (overridable via
 * `IMP_UI_ASSETS_ROOT` for staged build trees; never touches any live daemon port).
 *
 * Enforces Chrome's 6-socket-per-origin HTTP/1.1 headroom invariant under live store writes:
 *   - `<= 1` shared `/api/events` SSE connection per origin across 6 tabs (active, peak & total)
 *   - `<= 4` max concurrent `/api/*` GETs across 6 tabs (12 distinct barrier-held GETs queued),
 *     leaving `>= 1` HTTP/1.1 socket free for `/healthz` and `POST` mutations while 1 SSE + 4 GETs
 *     are pinned open simultaneously
 *   - identical 6-tab `/api/waiting` and `/api/tasks/summary` GETs coalesce to 1 origin GET each
 *   - `0` heartbeat-driven `/api/waiting` or `/api/tasks/summary` refetches and `0` post-mount
 *     plugin `state.sync` wakeups across 25 heartbeat ticks, live store writes, and O(1)
 *     `chrome_summary` SSE pushes
 *   - bounded p95 in-browser `/healthz`, live `POST /api/store/tx`, and foreground UI interaction
 *     latency while the 4-slot read semaphore is saturated
 *   - closing 5 of 6 tabs preserves the single shared SSE stream for the surviving tab
 *
 * Fail-closed when `IMP_REQUIRE_CDP=1` (exits 77 only when Chrome is absent and
 * `IMP_REQUIRE_CDP` is not `1`).
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync} from 'node:fs';
import {createServer, type IncomingMessage, type ServerResponse} from 'node:http';
import {type AddressInfo, type Socket} from 'node:net';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

const TAB_COUNT = 6;
const MAX_SSE_CONNS = 1;
const MAX_CONCURRENT_API_GETS = 4;
const HEARTBEAT_TICKS = 25;
const LATENCY_SAMPLES = 20;
const HEALTHZ_P95_BUDGET_MS = 200;
const WRITE_P95_BUDGET_MS = 200;
const UI_INTERACTION_P95_BUDGET_MS = 150;

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '..', '..', '..');
const ASSETS_ROOT = process.env['IMP_UI_ASSETS_ROOT']
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'])
  : REPO_ROOT;
const CORE_DIST = resolve(ASSETS_ROOT, 'clients', 'web', 'core', 'dist');
const HOST_DIST = resolve(ASSETS_ROOT, 'clients', 'web', 'core', 'host', 'dist');
const TR_DIST = resolve(ASSETS_ROOT, 'clients', 'web', 'core', 'transports', 'dist');

const CORE_FILES = new Set([
  'idb.js', 'sw.js', 'reactive.js', 'queue.js', 'state_ops.js', 'state.js',
  'dispatch.js', 'doors.js', 'drivable.js', 'floating.js', 'focus.js',
  'format.js', 'key.js', 'layout.js', 'mount.js', 'widgets.js',
]);
const HOST_FILES = new Set(['client.js', 'platform.js', 'sse_worker.js', 'store.js', 'sw.js']);
const TR_FILES = new Set(['frame.js', 'memory.js']);

const STORE_UID = '0123456789abcdef0123456789abcdef';

function findChromeBinary(): string | null {
  for (const candidate of [
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (candidate && existsSync(candidate)) return candidate;
  }
  return null;
}

function percentile(values: readonly number[], p: number): number {
  assert.ok(values.length > 0, 'percentile requires at least one sample');
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx]!;
}

async function waitUntil(
  predicate: () => boolean | Promise<boolean>,
  label: string,
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (true) {
    if (await predicate()) return;
    if (Date.now() >= deadline) throw new Error(`timed out waiting for: ${label}`);
    await new Promise<void>((ok) => setTimeout(ok, 10));
  }
}

async function readBody(req: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  return Buffer.concat(chunks).toString('utf8');
}

interface SseConn {
  readonly url: string;
  readonly excludePrefixes: readonly string[];
  readonly res: ServerResponse;
  closed: boolean;
}

interface BudgetServer {
  readonly baseUrl: string;
  readonly sseConns: SseConn[];
  readonly sseUrls: string[];
  readonly hits: Map<string, number>;
  readonly gates: Map<string, () => void>;
  headSeq: number;
  ssePeak: number;
  apiGetInFlight: number;
  apiGetPeak: number;
  holdChromeReads: boolean;
  filteredHeartbeats: number;
  activeSseCount(): number;
  waitFor(predicate: () => boolean, label: string, timeoutMs?: number): Promise<void>;
  releaseGate(key: string): boolean;
  releaseAllGates(): void;
  sendSse(event: string, data: unknown, id?: number): void;
  emitStoreEvent(kind: string, target: string, payload: Record<string, unknown>, clientOpId?: string): number;
  close(): Promise<void>;
}

async function startBudgetServer(): Promise<BudgetServer> {
  const sockets = new Set<Socket>();
  const waiters = new Set<() => void>();
  const notify = (): void => {
    for (const fn of [...waiters]) fn();
  };

  const state = {
    sseConns: [] as SseConn[],
    sseUrls: [] as string[],
    hits: new Map<string, number>(),
    gates: new Map<string, () => void>(),
    headSeq: 10,
    ssePeak: 0,
    apiGetInFlight: 0,
    apiGetPeak: 0,
    holdChromeReads: false,
    filteredHeartbeats: 0,
  };

  const activeSseCount = (): number => state.sseConns.filter((c) => !c.closed).length;

  const writeSse = (res: ServerResponse, event: string, data: unknown, id?: number): void => {
    if (res.writableEnded || res.destroyed) return;
    res.write(`${id !== undefined ? `id: ${id}\n` : ''}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
  };

  const sendJson = (res: ServerResponse, status: number, body: unknown): void => {
    if (res.writableEnded || res.destroyed) return;
    res.writeHead(status, {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
      'x-imp-store-uid': STORE_UID,
      'x-imp-store-schema-version': '1',
      'x-imp-store-seq': String(state.headSeq),
      'x-imp-store-floor-seq': '0',
    });
    res.end(JSON.stringify(body));
  };

  const serveJs = (res: ServerResponse, dir: string, allow: ReadonlySet<string>, name: string): boolean => {
    if (!allow.has(name)) return false;
    const full = join(dir, name);
    if (!existsSync(full)) return false;
    res.writeHead(200, {
      'content-type': 'text/javascript; charset=utf-8',
      'cache-control': 'no-cache',
    });
    res.end(readFileSync(full));
    return true;
  };

  const emitStoreEvent = (
    kind: string,
    target: string,
    payload: Record<string, unknown>,
    clientOpId?: string,
  ): number => {
    const seq = ++state.headSeq;
    const bareId = target.startsWith('node:') ? target.slice(5) : target;
    for (const conn of state.sseConns) {
      if (conn.closed) continue;
      if (conn.excludePrefixes.some((pfx) => bareId.startsWith(pfx) || target.startsWith(pfx))) {
        state.filteredHeartbeats += 1;
        continue;
      }
      writeSse(
        conn.res,
        'store_event',
        {
          store_id: 'default',
          seq,
          kind,
          actor: 'agent:worker-1',
          target,
          payload,
          created_at: Date.now(),
          ...(clientOpId ? { client_op_id: clientOpId } : {}),
        },
        seq,
      );
    }
    return seq;
  };

  const trackApiGet = (
    res: ServerResponse,
    key: string,
    run: (hit: number, finish: (status: number, body: unknown) => void) => void,
  ): void => {
    const hit = (state.hits.get(key) ?? 0) + 1;
    state.hits.set(key, hit);
    state.apiGetInFlight += 1;
    if (state.apiGetInFlight > state.apiGetPeak) state.apiGetPeak = state.apiGetInFlight;
    let settled = false;
    const releaseSlot = (): void => {
      if (settled) return;
      settled = true;
      state.apiGetInFlight -= 1;
      state.gates.delete(key);
      notify();
    };
    res.once('close', releaseSlot);
    notify();
    run(hit, (status, body) => {
      releaseSlot();
      sendJson(res, status, body);
    });
  };

  const server = createServer(async (req, res) => {
    const method = req.method ?? 'GET';
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const p = url.pathname;

    if (p === '/healthz') {
      const key = `${method} /healthz`;
      state.hits.set(key, (state.hits.get(key) ?? 0) + 1);
      sendJson(res, 200, { ok: true, seq: state.headSeq });
      return;
    }
    if (p === '/app') {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-cache' });
      res.end('<!doctype html><meta charset="utf-8"><title>Multi-tab Budget CDP</title><body></body>');
      return;
    }
    if (p === '/favicon.ico') {
      res.writeHead(204);
      res.end();
      return;
    }
    if (p.startsWith('/core/host/') && serveJs(res, HOST_DIST, HOST_FILES, p.slice('/core/host/'.length))) return;
    if (p.startsWith('/core/transports/') && serveJs(res, TR_DIST, TR_FILES, p.slice('/core/transports/'.length))) return;
    if (p.startsWith('/core/') && serveJs(res, CORE_DIST, CORE_FILES, p.slice('/core/'.length))) return;

    if (p === '/api/events') {
      const fullUrl = url.pathname + url.search;
      state.sseUrls.push(fullUrl);
      const excludePrefixes = url.searchParams
        .getAll('exclude_prefixes')
        .flatMap((v) => v.split(','))
        .map((s) => s.trim())
        .filter(Boolean);
      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'cache-control': 'no-cache',
        connection: 'keep-alive',
      });
      const conn: SseConn = { url: fullUrl, excludePrefixes, res, closed: false };
      state.sseConns.push(conn);
      const active = activeSseCount();
      if (active > state.ssePeak) state.ssePeak = active;
      res.on('close', () => {
        conn.closed = true;
        notify();
      });
      const storeMeta = {
        store_id: 'default',
        store_uid: STORE_UID,
        schema_version: 1,
        head_seq: state.headSeq,
        events_floor_seq: 0,
      };
      writeSse(res, 'hello', {
        ...storeMeta,
        max_gap: 1000,
        boot_id: 'boot-budget-1',
        ui_version: '2222222222222222',
        stores: [storeMeta],
      });
      notify();
      return;
    }

    if (method === 'GET' && (p === '/api/waiting' || p === '/api/tasks/summary')) {
      const key = `GET ${p}`;
      trackApiGet(res, key, (hit, finish) => {
        if (state.holdChromeReads) {
          state.gates.set(key, () => finish(200, { hit, path: p, seq: state.headSeq }));
          notify();
        } else {
          finish(200, { hit, path: p, seq: state.headSeq });
        }
      });
      return;
    }

    if (method === 'GET' && p.startsWith('/api/budget/hold/')) {
      const key = `GET ${p}${url.search}`;
      trackApiGet(res, key, (hit, finish) => {
        state.gates.set(key, () => finish(200, { hit, path: p, seq: state.headSeq }));
        notify();
      });
      return;
    }

    if (method === 'GET' && p === '/api/budget/ack') {
      const key = `GET ${p}${url.search}`;
      trackApiGet(res, key, (hit, finish) => {
        finish(200, { hit, ok: true, seq: state.headSeq });
      });
      return;
    }

    if (method === 'POST' && p === '/api/store/tx') {
      const key = 'POST /api/store/tx';
      state.hits.set(key, (state.hits.get(key) ?? 0) + 1);
      const raw = await readBody(req);
      const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
      const kind = typeof body['kind'] === 'string' ? body['kind'] : 'task.updated';
      const target = typeof body['target'] === 'string' ? body['target'] : 'node:task-1';
      const opId = typeof body['client_op_id'] === 'string' ? body['client_op_id'] : undefined;
      const seq = emitStoreEvent(kind, target, { step: body['step'] ?? 0 }, opId);
      sendJson(res, 200, { ok: true, head_seq: seq, ...(opId ? { client_op_id: opId } : {}) });
      return;
    }

    if (method === 'GET' && p.startsWith('/api/')) {
      const key = `GET ${p}${url.search}`;
      trackApiGet(res, key, (_hit, finish) => finish(404, { error: 'not_found', path: p }));
      return;
    }

    sendJson(res, 404, { error: 'not_found', path: p });
  });

  server.on('connection', (sock) => {
    sockets.add(sock);
    sock.on('close', () => sockets.delete(sock));
  });

  await new Promise<void>((ok) => server.listen(0, '127.0.0.1', ok));
  const { port } = server.address() as AddressInfo;
  assert.notEqual(port, 7700, 'hermetic test server must never bind live port 7700');

  return Object.assign(state, {
    baseUrl: `http://127.0.0.1:${port}`,
    activeSseCount,
    waitFor(predicate: () => boolean, label: string, timeoutMs = 10_000): Promise<void> {
      if (predicate()) return Promise.resolve();
      return new Promise<void>((ok, no) => {
        const check = (): void => {
          if (predicate()) {
            clearTimeout(timer);
            waiters.delete(check);
            ok();
          }
        };
        const timer = setTimeout(() => {
          waiters.delete(check);
          no(new Error(`timed out waiting for server condition: ${label}`));
        }, timeoutMs);
        waiters.add(check);
      });
    },
    releaseGate(key: string): boolean {
      const fn = state.gates.get(key);
      if (!fn) return false;
      state.gates.delete(key);
      fn();
      return true;
    },
    releaseAllGates(): void {
      const fns = [...state.gates.values()];
      state.gates.clear();
      for (const fn of fns) fn();
    },
    sendSse(event: string, data: unknown, id?: number): void {
      for (const conn of state.sseConns) {
        if (!conn.closed) writeSse(conn.res, event, data, id);
      }
    },
    emitStoreEvent,
    async close(): Promise<void> {
      const fns = [...state.gates.values()];
      state.gates.clear();
      for (const fn of fns) {
        try { fn(); } catch { /* ignore */ }
      }
      for (const conn of state.sseConns) {
        conn.closed = true;
        try { conn.res.end(); } catch { /* ignore */ }
      }
      for (const sock of sockets) sock.destroy();
      await new Promise<void>((ok) => server.close(() => ok()));
    },
  });
}

class CdpClient {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { ok: (v: Record<string, unknown>) => void; no: (e: Error) => void }>();
  readonly pageErrors = new Map<string, string[]>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: Record<string, unknown>;
        error?: { message: string };
        method?: string;
        sessionId?: string;
        params?: Record<string, unknown>;
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (p) {
          this.pending.delete(msg.id);
          if (msg.error) p.no(new Error(msg.error.message));
          else p.ok(msg.result ?? {});
        }
      } else if (msg.method === 'Runtime.exceptionThrown' && msg.sessionId) {
        const list = this.pageErrors.get(msg.sessionId) ?? [];
        list.push(JSON.stringify(msg.params?.['exceptionDetails'] ?? msg.params));
        this.pageErrors.set(msg.sessionId, list);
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
      const timer = setTimeout(() => {
        if (this.pending.delete(id)) no(new Error(`CDP timeout: ${method}`));
      }, 15_000);
      this.pending.set(id, {
        ok: (v) => { clearTimeout(timer); ok(v); },
        no: (e) => { clearTimeout(timer); no(e); },
      });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  async openTab(url: string): Promise<{ targetId: string; sessionId: string }> {
    const { targetId } = (await this.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    const { sessionId } = (await this.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
    this.pageErrors.set(sessionId, []);
    await this.send('Page.enable', {}, sessionId);
    await this.send('Runtime.enable', {}, sessionId);
    await this.send('Page.navigate', { url }, sessionId);
    await waitUntil(
      () => this.eval<boolean>(sessionId, `location.href !== 'about:blank' && document.readyState === 'complete'`).catch(() => false),
      `tab load ${url}`,
    );
    return { targetId, sessionId };
  }

  async closeTab(targetId: string): Promise<void> {
    await this.send('Target.closeTarget', { targetId }).catch(() => {});
  }

  async eval<T>(sessionId: string, expression: string): Promise<T> {
    const res = (await this.send(
      'Runtime.evaluate',
      { expression, awaitPromise: true, returnByValue: true },
      sessionId,
    )) as {
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    };
    if (res.exceptionDetails) {
      throw new Error(
        res.exceptionDetails.exception?.description
          ?? res.exceptionDetails.text
          ?? 'Runtime.evaluate failed',
      );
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
    // Keep the fresh profile hermetic so background extension loads cannot drop the loopback SSE stream.
    '--disable-background-networking',
    '--disable-extensions',
    '--remote-debugging-port=0',
    `--user-data-dir=${userDataDir}`,
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });

  const wsUrl = await new Promise<string>((ok, no) => {
    let buf = '';
    const timer = setTimeout(() => {
      try { proc.kill('SIGKILL'); } catch { /* ignore */ }
      no(new Error(`Chrome startup timeout: ${buf}`));
    }, 20_000);
    proc.stderr!.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) { clearTimeout(timer); ok(m[1]!); }
    });
    proc.once('exit', (code) => { clearTimeout(timer); no(new Error(`Chrome exited (${code}): ${buf}`)); });
  });
  return { proc, wsUrl };
}

const chromeBin = findChromeBinary();
if (!chromeBin) {
  if (process.env['IMP_REQUIRE_CDP'] === '1') {
    throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary was found');
  }
  process.stderr.write('SKIP multitab_budget_cdp.test.ts: Chrome binary not found\n');
  process.exit(77);
}

describe('N=6 multi-tab HTTP/1.1 connection & latency budget CDP gate', () => {
  let srv!: BudgetServer;
  let userDataDir = '';
  let proc: ChildProcess | null = null;
  let cdp: CdpClient | null = null;

  before(async () => {
    srv = await startBudgetServer();
    const tmpRoot = process.env['SWARM_TMP_ROOT'] || tmpdir();
    mkdirSync(tmpRoot, { recursive: true });
    userDataDir = mkdtempSync(join(tmpRoot, 'imp-multitab-budget-cdp-'));
    const launched = await launchChrome(chromeBin, userDataDir);
    proc = launched.proc;
    cdp = await CdpClient.connect(launched.wsUrl);
  });

  after(async () => {
    cdp?.close();
    if (proc && proc.exitCode === null) {
      proc.kill('SIGTERM');
      await new Promise<void>((ok) => {
        const timer = setTimeout(() => { proc?.kill('SIGKILL'); ok(); }, 3_000);
        proc!.once('exit', () => { clearTimeout(timer); ok(); });
      });
    }
    await srv?.close();
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true });
  });

  it('enforces <=1 SSE, <=4 concurrent /api/* GETs, 0 heartbeat chrome refetches, and bounded /healthz + UI p95 across 6 tabs', async () => {
    const tabs: Array<{ targetId: string; sessionId: string }> = [];
    try {
      for (let i = 0; i < TAB_COUNT; i++) {
        tabs.push(await cdp!.openTab(`${srv.baseUrl}/app?tab=${i + 1}`));
      }

      // Boot all 6 tabs onto the shared SharedWorker SSE mux + read coalescer and mount a
      // first-party widget with `state.read` + `reads: ['tasks']` and a reactive click target.
      await Promise.all(tabs.map((tab, i) => cdp!.eval(tab.sessionId, `(async () => {
        const [{ createImpClient }, { createStoreTransport }, { signal, effect }, { createWidgetRegistry }] = await Promise.all([
          import('/core/host/client.js'),
          import('/core/host/store.js'),
          import('/core/reactive.js'),
          import('/core/widgets.js'),
        ]);
        const client = createImpClient({ instanceId: 'budget-6tab', workerUrl: '/core/host/sse_worker.js' });
        const rawSync = signal({
          storeId: 'default',
          phase: 'live',
          lastSeq: 10,
          pendingCount: 0,
          conflictCount: 0,
          unknownCount: 0,
          lastSyncedAt: 1000,
        });
        const chromeSig = signal(null);
        const clicks = signal(0);
        const summaries = [];
        const deltas = [];
        const scopedListeners = new Set();
        const scopedHits = [];
        const syncWakeups = [];
        const waiters = new Set();
        const wake = () => { for (const fn of [...waiters]) fn(); };
        const waitFor = (pred, label, timeoutMs = 8000) => pred() ? Promise.resolve() : new Promise((ok, no) => {
          const check = () => { if (pred()) { clearTimeout(t); waiters.delete(check); ok(); } };
          const t = setTimeout(() => { waiters.delete(check); no(new Error('tab timeout: ' + label)); }, timeoutMs);
          waiters.add(check);
        });

        const reg = createWidgetRegistry({
          allowFirstParty: true,
          state: { sync: rawSync, mutate: async () => ({}), local: (_s, _k, fb) => signal(fb) },
          chromeSummary: chromeSig,
          subscribeScopedDelta(filter, listener, sig) {
            const entry = { filter, listener };
            scopedListeners.add(entry);
            const off = () => scopedListeners.delete(entry);
            sig?.addEventListener('abort', off, { once: true });
            return off;
          },
        });
        const ac = new AbortController();
        reg.register(
          {
            schemaVersion: 1,
            kind: 'budget.chrome',
            title: 'Budget Chrome',
            mode: 'module',
            capabilities: { capabilities: ['ui.read', 'state.read'], reads: ['tasks'] },
          },
          {
            trust: 'first-party',
            signal: ac.signal,
            factory(root, ctx) {
              let mountedOnce = false;
              const offSync = effect(() => {
                const s = ctx.state?.sync?.value;
                const hasLastSeq = Boolean(s && 'lastSeq' in s);
                syncWakeups.push({ phase: s?.phase, hasLastSeq, lastSeqUndef: s?.lastSeq === undefined });
                // Canary: any unexpected post-mount sync wakeup or leaked lastSeq triggers a
                // chrome refetch so the server-side zero-refetch assertion catches it immediately.
                if (mountedOnce || hasLastSeq) {
                  void client.json('/api/waiting');
                  void client.json('/api/tasks/summary');
                }
                mountedOnce = true;
              });
              const offScoped = ctx.subscribeScopedDelta(
                { prefixes: ['task-'], excludePrefixes: ['agent:'], eventKinds: ['task.'] },
                (ev) => { scopedHits.push(ev.kind); wake(); },
                ctx.signal,
              );
              const badge = document.createElement('span');
              badge.id = 'badge';
              const offSum = effect(() => {
                const cs = ctx.chromeSummary?.value;
                badge.textContent = cs ? \`w=\${cs.waitingCount},a=\${cs.openApprovals},t=\${cs.activeTasks}\` : 'empty';
              });
              const btn = document.createElement('button');
              btn.id = 'act';
              const out = document.createElement('span');
              out.id = 'count';
              btn.addEventListener('click', () => { clicks.value = clicks.peek() + 1; });
              const offClick = effect(() => { out.textContent = String(clicks.value); });
              root.append(badge, btn, out);
              ctx.signal.addEventListener('abort', () => { offSync(); offScoped(); offSum(); offClick(); }, { once: true });
            },
          },
        );
        const host = document.createElement('div');
        document.body.appendChild(host);
        await reg.mount({ kind: 'budget.chrome', root: host, paneId: 'p-${i}', signal: ac.signal });

        let sawHello = false;
        const tr = createStoreTransport({
          workerUrl: '/core/host/sse_worker.js',
          instanceId: 'budget-6tab',
          tabId: 'tab-${i + 1}',
          chromeSummary: true,
          watchFilter: { excludePrefixes: ['agent:'] },
          onChromeSummary(s) { summaries.push(s); chromeSig.value = s; wake(); },
        });
        tr.connect({ storeId: 'default', storeUid: '${STORE_UID}', sinceSeq: 10, schemaVersion: 1 }, (msg) => {
          if (msg.kind === 'hello' || msg.kind === 'status') { sawHello = true; wake(); }
          if (msg.kind === 'delta') {
            deltas.push(msg.lastSeq);
            rawSync.value = { ...rawSync.peek(), lastSeq: msg.lastSeq, lastSyncedAt: Date.now() };
            for (const { listener } of scopedListeners) {
              listener({ kind: 'delta', storeId: msg.storeId, ops: msg.ops });
            }
            wake();
          }
        }, ac.signal);

        window.__b = {
          client, tr, ac, rawSync, summaries, deltas, scopedHits, syncWakeups, waitFor,
          badge: host.querySelector('#badge'),
          btn: host.querySelector('#act'),
          out: host.querySelector('#count'),
          get sawHello() { return sawHello; },
          pendingChrome: null,
          pendingHolds: null,
        };
      })()`)));

      // 1. Wait for the single upstream SSE connection and verify all 6 tabs are subscribed to it
      //    via a deterministic `chrome_summary` handshake (seq=10).
      await srv.waitFor(() => srv.activeSseCount() >= 1, 'initial /api/events SSE open');
      srv.sendSse('chrome_summary', {
        seq: 10,
        store_id: 'default',
        waiting_count: 1,
        waiting_for_me_count: 1,
        open_approvals: 0,
        active_tasks: 2,
      });
      await Promise.all(tabs.map((tab, i) =>
        cdp!.eval(tab.sessionId, `window.__b.waitFor(() => window.__b.summaries.some((s) => s.seq === 10), 'init summary tab ${i}')`),
      ));
      assert.equal(srv.activeSseCount(), 1, 'all 6 tabs must share exactly 1 open /api/events SSE connection');
      assert.ok(srv.ssePeak <= MAX_SSE_CONNS, `peak SSE connections ${srv.ssePeak} exceeded ${MAX_SSE_CONNS}`);
      assert.equal(srv.sseUrls.length, 1, `expected 1 total /api/events open, got ${srv.sseUrls.length}`);
      assert.match(srv.sseUrls[0]!, /chrome_summary=1/);
      assert.match(srv.sseUrls[0]!, /exclude_prefixes=agent%3A/);

      // 2. Deterministic 6-tab read coalescing: hold `/api/waiting` & `/api/tasks/summary` (2 of 4
      //    slots), then await a FIFO `/api/budget/ack?t=i` on each tab's same SharedWorker port so
      //    all 6 tabs are guaranteed to have queued both chrome reads before releasing the barrier.
      srv.holdChromeReads = true;
      const modes = await Promise.all(tabs.map((tab, i) => cdp!.eval<string>(tab.sessionId, `(async () => {
        window.__b.pendingChrome = Promise.all([
          window.__b.client.json('/api/waiting'),
          window.__b.client.json('/api/tasks/summary'),
        ]);
        await window.__b.client.json('/api/budget/ack?t=${i}');
        return window.__b.client.readMode;
      })()`)));
      for (const mode of modes) assert.equal(mode, 'shared-worker');
      await srv.waitFor(
        () => srv.gates.has('GET /api/waiting') && srv.gates.has('GET /api/tasks/summary'),
        'held /api/waiting and /api/tasks/summary gates',
      );
      srv.holdChromeReads = false;
      assert.equal(srv.releaseGate('GET /api/waiting'), true);
      assert.equal(srv.releaseGate('GET /api/tasks/summary'), true);
      const chromeResults = await Promise.all(tabs.map((tab) =>
        cdp!.eval<Array<{ hit: number }>>(tab.sessionId, `window.__b.pendingChrome`),
      ));
      for (const [w, t] of chromeResults) {
        assert.equal(w!.hit, 1);
        assert.equal(t!.hit, 1);
      }
      assert.equal(srv.hits.get('GET /api/waiting'), 1, '6-tab /api/waiting must coalesce to 1 origin GET');
      assert.equal(srv.hits.get('GET /api/tasks/summary'), 1, '6-tab /api/tasks/summary must coalesce to 1 origin GET');
      assert.ok(srv.apiGetPeak <= MAX_CONCURRENT_API_GETS, `peak /api/* GETs ${srv.apiGetPeak} exceeded ${MAX_CONCURRENT_API_GETS}`);

      // 3. Saturate the cross-tab read semaphore with 12 distinct barrier-held GETs (2 per tab),
      //    then measure in-browser `/healthz`, live `POST /api/store/tx`, and foreground UI
      //    interaction latency while 1 SSE + 4 `/api/*` GETs are simultaneously pinned open.
      srv.apiGetPeak = 0;
      await Promise.all(tabs.map((tab, i) => cdp!.eval(tab.sessionId, `(() => {
        window.__b.pendingHolds = Promise.all([
          window.__b.client.json('/api/budget/hold/k${i * 2}'),
          window.__b.client.json('/api/budget/hold/k${i * 2 + 1}'),
        ]);
        return true;
      })()`)));
      await srv.waitFor(
        () => srv.gates.size === MAX_CONCURRENT_API_GETS,
        `semaphore saturated at ${MAX_CONCURRENT_API_GETS} held GETs`,
      );

      await cdp!.send('Page.bringToFront', {}, tabs[0]!.sessionId);
      const healthzMs: number[] = [];
      const writeMs: number[] = [];
      const uiMs: number[] = [];
      let lastWriteSeq = srv.headSeq;
      for (let s = 0; s < LATENCY_SAMPLES; s++) {
        const probeTab = tabs[s % TAB_COUNT]!;
        const hz = await cdp!.eval<{ status: number; ms: number }>(probeTab.sessionId, `(async () => {
          const t0 = performance.now();
          const r = await fetch('/healthz', { cache: 'no-store' });
          await r.json();
          return { status: r.status, ms: performance.now() - t0 };
        })()`);
        assert.equal(hz.status, 200);
        healthzMs.push(hz.ms);

        const wr = await cdp!.eval<{ seq: number; ms: number }>(probeTab.sessionId, `(async () => {
          const t0 = performance.now();
          const r = await window.__b.client.json('/api/store/tx', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ kind: 'task.updated', target: 'node:task-42', step: ${s}, client_op_id: 'tx-${s}' }),
          });
          return { seq: r.head_seq, ms: performance.now() - t0 };
        })()`);
        lastWriteSeq = wr.seq;
        writeMs.push(wr.ms);

        const ui = await cdp!.eval<{ count: string; ms: number }>(tabs[0]!.sessionId, `(async () => {
          const t0 = performance.now();
          window.__b.btn.click();
          const count = window.__b.out.textContent || '';
          void window.__b.out.offsetHeight;
          await new Promise((ok) => requestAnimationFrame(() => ok()));
          return { count, ms: performance.now() - t0 };
        })()`);
        assert.equal(ui.count, String(s + 1));
        uiMs.push(ui.ms);
      }

      // While all 4 held GETs remained pinned through 20 full round-trips, concurrency must stay
      // strictly capped at 4 and SSE strictly at 1.
      assert.equal(srv.apiGetInFlight, MAX_CONCURRENT_API_GETS);
      assert.equal(srv.apiGetPeak, MAX_CONCURRENT_API_GETS);
      assert.equal(srv.activeSseCount(), 1);
      assert.ok(srv.ssePeak <= MAX_SSE_CONNS);

      // Drain all 12 held GETs deterministically in waves as queued requests enter the semaphore.
      let released = 0;
      const totalHolds = TAB_COUNT * 2;
      while (released < totalHolds) {
        await srv.waitFor(() => srv.gates.size > 0, `next held GET (${released}/${totalHolds})`);
        const keys = [...srv.gates.keys()];
        for (const key of keys) {
          if (srv.releaseGate(key)) released += 1;
        }
      }
      const holdResults = await Promise.all(tabs.map((tab) =>
        cdp!.eval<Array<{ hit: number }>>(tab.sessionId, `window.__b.pendingHolds`),
      ));
      assert.equal(holdResults.flat().length, totalHolds);
      assert.ok(
        srv.apiGetPeak <= MAX_CONCURRENT_API_GETS,
        `peak concurrent /api/* GETs ${srv.apiGetPeak} exceeded cap ${MAX_CONCURRENT_API_GETS}`,
      );

      // 4. Emit 25 agent:* heartbeat ticks + 25 raw host sync.lastSeq bumps + final O(1)
      //    `chrome_summary` push; assert 0 `/api/waiting` or `/api/tasks/summary` refetches.
      const waitingBefore = srv.hits.get('GET /api/waiting') ?? 0;
      const tasksBefore = srv.hits.get('GET /api/tasks/summary') ?? 0;
      for (let h = 0; h < HEARTBEAT_TICKS; h++) {
        const hbSeq = srv.emitStoreEvent('agent.heartbeat', `node:agent:worker-${(h % 4) + 1}`, { beat: h });
        await Promise.all(tabs.map((tab) => cdp!.eval(
          tab.sessionId,
          `(window.__b.rawSync.value = { ...window.__b.rawSync.peek(), lastSeq: ${hbSeq}, lastSyncedAt: ${2000 + h} }, true)`,
        )));
      }
      assert.equal(srv.filteredHeartbeats, HEARTBEAT_TICKS, 'exclude_prefixes=agent: must filter all heartbeats');

      const finalSummarySeq = ++srv.headSeq;
      srv.sendSse('chrome_summary', {
        seq: finalSummarySeq,
        store_id: 'default',
        waiting_count: 4,
        waiting_for_me_count: 2,
        open_approvals: 2,
        active_tasks: 9,
        tasks: { store_id: 'default', active_count: 9, needs_you_count: 2, pending_tool_access_count: 2 },
      });

      const snapshots = await Promise.all(tabs.map((tab, i) => cdp!.eval<{
        badge: string;
        deltas: number;
        scopedHits: number;
        syncWakeups: Array<{ phase: string; hasLastSeq: boolean; lastSeqUndef: boolean }>;
      }>(tab.sessionId, `(async () => {
        await window.__b.waitFor(
          () => window.__b.summaries.some((s) => s.seq === ${finalSummarySeq}) && window.__b.deltas.includes(${lastWriteSeq}),
          'final summary + write delta tab ${i}',
        );
        // Flush any queued SharedWorker reads through the same port before checking refetch counts.
        await window.__b.client.json('/api/budget/ack?flush=${i}');
        return {
          badge: window.__b.badge.textContent || '',
          deltas: window.__b.deltas.length,
          scopedHits: window.__b.scopedHits.length,
          syncWakeups: window.__b.syncWakeups,
        };
      })()`)));

      for (const snap of snapshots) {
        assert.equal(snap.badge, 'w=4,a=2,t=9');
        assert.equal(snap.deltas, LATENCY_SAMPLES);
        assert.equal(snap.scopedHits, LATENCY_SAMPLES);
        assert.deepEqual(snap.syncWakeups, [{ phase: 'live', hasLastSeq: false, lastSeqUndef: true }]);
      }
      const waitingRefetches = (srv.hits.get('GET /api/waiting') ?? 0) - waitingBefore;
      const tasksSummaryRefetches = (srv.hits.get('GET /api/tasks/summary') ?? 0) - tasksBefore;
      assert.equal(waitingBefore, 1, 'live store writes must not refetch /api/waiting');
      assert.equal(tasksBefore, 1, 'live store writes must not refetch /api/tasks/summary');
      assert.equal(waitingRefetches, 0, '0 heartbeat-driven /api/waiting refetches');
      assert.equal(tasksSummaryRefetches, 0, '0 heartbeat-driven /api/tasks/summary refetches');

      const healthzP95 = percentile(healthzMs, 95);
      const writeP95 = percentile(writeMs, 95);
      const uiP95 = percentile(uiMs, 95);
      process.stdout.write(
        `[multitab-budget] tabs=${TAB_COUNT} sse_peak=${srv.ssePeak} sse_total=${srv.sseUrls.length} `
        + `api_get_peak=${srv.apiGetPeak} waiting_refetches=${waitingRefetches} `
        + `tasks_summary_refetches=${tasksSummaryRefetches} `
        + `healthz_p95_ms=${healthzP95.toFixed(2)} write_p95_ms=${writeP95.toFixed(2)} `
        + `ui_p95_ms=${uiP95.toFixed(2)}\n`,
      );
      assert.ok(healthzP95 <= HEALTHZ_P95_BUDGET_MS, `/healthz p95 ${healthzP95.toFixed(2)}ms > ${HEALTHZ_P95_BUDGET_MS}ms`);
      assert.ok(writeP95 <= WRITE_P95_BUDGET_MS, `POST /api/store/tx p95 ${writeP95.toFixed(2)}ms > ${WRITE_P95_BUDGET_MS}ms`);
      assert.ok(uiP95 <= UI_INTERACTION_P95_BUDGET_MS, `UI interaction p95 ${uiP95.toFixed(2)}ms > ${UI_INTERACTION_P95_BUDGET_MS}ms`);

      // 5. Closing 5 of 6 tabs keeps the single shared SSE stream alive for the survivor.
      for (let i = 0; i < TAB_COUNT - 1; i++) {
        await cdp!.closeTab(tabs[i]!.targetId);
      }
      const survivor = tabs[TAB_COUNT - 1]!;
      const survivorSeq = ++srv.headSeq;
      srv.sendSse('chrome_summary', {
        seq: survivorSeq,
        store_id: 'default',
        waiting_count: 0,
        waiting_for_me_count: 0,
        open_approvals: 0,
        active_tasks: 5,
      });
      const survivorBadge = await cdp!.eval<string>(survivor.sessionId, `(async () => {
        await window.__b.waitFor(() => window.__b.summaries.some((s) => s.seq === ${survivorSeq}), 'survivor summary');
        return window.__b.badge.textContent || '';
      })()`);
      assert.equal(survivorBadge, 'w=0,a=0,t=5');
      assert.equal(srv.activeSseCount(), 1);
      assert.equal(srv.sseUrls.length, 1, 'closing 5 tabs must not reopen /api/events');
      assert.ok(srv.apiGetPeak <= MAX_CONCURRENT_API_GETS);

      for (const tab of tabs) {
        assert.deepEqual(cdp!.pageErrors.get(tab.sessionId) ?? [], [], 'zero uncaught page errors');
      }
    } finally {
      srv.releaseAllGates();
      for (const tab of tabs) await cdp!.closeTab(tab.targetId);
    }
  });

  it('unions SharedWorker trace_subscribe scopes across tabs and reaps crashed-tab leases back to traces=0', async () => {
    const tabs: Array<{ targetId: string; sessionId: string }> = [];
    const lastSseQuery = (): URLSearchParams =>
      new URL(srv.sseUrls[srv.sseUrls.length - 1] ?? '/api/events', 'http://127.0.0.1').searchParams;
    // `open()` closes the prior EventSource before opening its replacement, but the old socket's
    // server-side `res.on('close')` can arrive after the new GET; wait until only the newest is open.
    const onlyLatestSseActive = (): boolean =>
      srv.activeSseCount() === 1 && srv.sseConns.at(-1)?.closed === false;
    const bootTab = async (label: string): Promise<{ targetId: string; sessionId: string }> => {
      const tab = await cdp!.openTab(`${srv.baseUrl}/app?trace_tab=${label}`);
      tabs.push(tab);
      await cdp!.eval(tab.sessionId, `(async () => {
        const { createStoreTransport } = await import('/core/host/store.js');
        const traces = [];
        let live = false;
        const tr = createStoreTransport({
          instanceId: 'budget-trace-mux',
          workerUrl: '/core/host/sse_worker.js',
          chromeSummary: true,
          onTrace(p) { traces.push(p); },
        });
        const ac = new AbortController();
        tr.connect({ storeId: 'default', sinceSeq: 10, storeUid: ${JSON.stringify(STORE_UID)} }, (ev) => {
          if (ev.kind === 'hello' || (ev.kind === 'status' && ev.state === 'live')) live = true;
        }, ac.signal);
        const t0 = Date.now();
        while (!live && Date.now() - t0 < 5000) await new Promise((r) => setTimeout(r, 15));
        if (!live) throw new Error('trace tab did not reach live');
        window.__tm = { tr, traces, unsub: null };
      })()`);
      return tab;
    };
    try {
      const beforeCount = srv.sseUrls.length;
      const tabIdle = await bootTab('idle');
      const tabA = await bootTab('a');
      const tabB = await bootTab('b');
      await srv.waitFor(() => srv.sseUrls.length > beforeCount && onlyLatestSseActive(), 'initial traces=0 SSE');
      assert.equal(lastSseQuery().get('traces'), null, `expected traces omitted by default: ${srv.sseUrls.at(-1)}`);
      assert.equal(lastSseQuery().get('trace_scopes'), null);

      // Tab A leases `agent:worker1`, Tab B leases `agent:worker2` -> shared upstream unions both scopes.
      await cdp!.eval(tabA.sessionId, `(() => { window.__tm.unsub = window.__tm.tr.subscribeTraces(['agent:worker1']); })()`);
      await srv.waitFor(
        () => lastSseQuery().get('traces') === '1'
          && lastSseQuery().get('trace_scopes') === 'agent:worker1'
          && onlyLatestSseActive(),
        'upgrade SSE to agent:worker1',
      );
      await cdp!.eval(tabB.sessionId, `(() => { window.__tm.unsub = window.__tm.tr.subscribeTraces(['agent:worker2']); })()`);
      await srv.waitFor(
        () => lastSseQuery().get('traces') === '1'
          && lastSseQuery().get('trace_scopes') === 'agent:worker1,agent:worker2'
          && onlyLatestSseActive(),
        'union SSE to agent:worker1,agent:worker2',
      );
      assert.equal(srv.activeSseCount(), 1, 'still a single upstream EventSource across 3 tabs');

      srv.sendSse('trace_delta', { agent_id: 'agent:worker1', kind: 'turn.start', seq: 1 });
      srv.sendSse('trace_delta', { agent_id: 'agent:worker2', kind: 'turn.start', seq: 2 });
      srv.sendSse('trace_delta', { agent_id: 'agent:worker3', kind: 'turn.start', seq: 3 });
      await waitUntil(async () => {
        const [a, b] = await Promise.all([
          cdp!.eval<number>(tabA.sessionId, 'window.__tm.traces.length'),
          cdp!.eval<number>(tabB.sessionId, 'window.__tm.traces.length'),
        ]);
        return a === 1 && b === 1;
      }, 'per-tab scoped trace fanout');
      assert.deepEqual(
        await cdp!.eval<string[]>(tabA.sessionId, 'window.__tm.traces.map((t) => t.agent_id)'),
        ['agent:worker1'],
      );
      assert.deepEqual(
        await cdp!.eval<string[]>(tabB.sessionId, 'window.__tm.traces.map((t) => t.agent_id)'),
        ['agent:worker2'],
      );
      assert.equal(await cdp!.eval<number>(tabIdle.sessionId, 'window.__tm.traces.length'), 0);

      // Edge Case 1 & 2: abruptly close Tab A (no trace_unsubscribe) -> SharedWorker reaps Tab A's
      // lease via Web Lock release, narrows to `agent:worker2`, and Tab B keeps receiving live traces.
      await cdp!.closeTab(tabA.targetId);
      tabs.splice(tabs.indexOf(tabA), 1);
      await srv.waitFor(
        () => lastSseQuery().get('traces') === '1'
          && lastSseQuery().get('trace_scopes') === 'agent:worker2'
          && onlyLatestSseActive(),
        'narrow SSE to agent:worker2 after Tab A close',
      );
      srv.sendSse('trace_delta', { agent_id: 'agent:worker1', kind: 'turn.end', seq: 4 });
      srv.sendSse('trace_delta', { agent_id: 'agent:worker2', kind: 'turn.end', seq: 5 });
      await waitUntil(
        async () => (await cdp!.eval<number>(tabB.sessionId, 'window.__tm.traces.length')) === 2,
        'Tab B receives post-close worker2 trace_delta',
      );
      assert.deepEqual(
        await cdp!.eval<number[]>(tabB.sessionId, 'window.__tm.traces.map((t) => t.seq)'),
        [2, 5],
      );
      assert.equal(await cdp!.eval<number>(tabIdle.sessionId, 'window.__tm.traces.length'), 0);

      // Abruptly close Tab B -> SharedWorker reaps last trace lease and downgrades back to traces=0
      // while the idle chat tab remains connected on a single EventSource with 0 leaked leases.
      await cdp!.closeTab(tabB.targetId);
      tabs.splice(tabs.indexOf(tabB), 1);
      await srv.waitFor(
        () => lastSseQuery().get('traces') === null
          && lastSseQuery().get('trace_scopes') === null
          && onlyLatestSseActive(),
        'downgrade SSE back to traces=0 after Tab B close',
      );
      assert.equal(await cdp!.eval<number>(tabIdle.sessionId, 'window.__tm.traces.length'), 0);
      assert.deepEqual(cdp!.pageErrors.get(tabIdle.sessionId) ?? [], []);
    } finally {
      for (const tab of [...tabs]) await cdp!.closeTab(tab.targetId);
    }
  });
});
