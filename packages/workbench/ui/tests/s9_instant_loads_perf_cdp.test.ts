// Instant Loads S9 shift-left perf, zero-flash, budget, and security/consistency CDP gate (task-378).
// Covers:
// 1. Static/bundle & 10k-scale budgets: 0 full-store Edges dumps, lazy settings/feedback split,
//    main-thread @imp/core <= 116 KiB gz (cumulative <= 124 KiB gz w/ off-main-thread sse_worker),
//    state.js <= 12 KiB gz, 10k snapshot index <= 15 ms, 10k single delta <= 3 ms, and 10k
//    encodeBootSnapshot <= 10 ms (<= 512 KiB CRC32).
// 2. Partitioning, wipe & durability invariants: (instanceId, principalHash, storeId) L1/IDB/SW
//    isolation, <= 100 ms sign-out/401/BroadcastChannel wipe, schemaVersion & QuotaExceededError
//    eviction preserving outbox/drafts/staged blobs, and SW 0 /api/* cache entries + atomic
//    per-client uiVersion chunk pinning + navigationPreload.
// 3. Real-server HTTP & viewer-scoped cache invariants: HTTP/2 (h2c), auth-fenced bfcache
//    `Cache-Control: private, max-age=0, must-revalidate` + ETag/304 + `Vary: Cookie` on `GET /`,
//    viewer-scoped private `ETag` + `304` + `Vary: Cookie` across `/api/*` (zero cross-principal
//    304 hit), and clean optional-plugin-disabled (`flywheel`, `models`, `diff`, `views`) omission.
// 4. Real-server headless Chrome CDP perf & zero-flash gate (proxied to observe page + SharedWorker):
//    0 duplicate GETs, <= 2 boot/reconnect `POST /api/read` (0 full-store Edges dumps), active
//    `/sw.js` + `navigationPreload` + 0 `/api/*` CacheStorage entries + warm SW hits, 0 warm
//    skeleton/empty/false-`Clear filter` flashes across Chat/Thread/Tasks/Task-detail/Flywheel/
//    Agents/Settings, CLS <= 0.02 cumulative (and <= 0.01 per-step/warm-F5 target) across desktop
//    1440x900 & 4x-CPU mobile 443x862, DOM <= 6,000 (and <= 4,000 desktop / <= 3,000 mobile active DOM), and <= 100 ms
//    in-browser BroadcastChannel + sign-out wipe across L1 + IDB + SW.
// 5. Real-server headless Chrome CDP 4-way cold/empty/filtered-empty/cached UI distinction
//    (0-120 ms quiet cold load, unfiltered-empty omits `Clear filter`, filtered-empty shows
//    `Clear filter`, warm-cached paints with 0 flashes) and Ring 2/3 `<imp-frame>` isolation
//    (opaque `null` origin, no host/IDB/SW/`/api/*` escape, Ring 3b declarative+tainted clamp).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import {
  Agent as HttpAgent,
  type IncomingMessage,
  type Server,
  type ServerResponse,
  createServer as createHttpServer,
  request as httpRequest,
} from 'node:http';
import * as http2 from 'node:http2';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

import type * as IdbMod from '../../../../clients/web/core/idb.ts';
import type {
  BootSnapshot,
  NodeRecord,
  OutboxEntry,
  PersistedCacheDump,
  PersistedMeta,
} from '../../../../clients/web/core/idb.ts';
import type * as StateMod from '../../../../clients/web/core/state.ts';
import type { InboundSyncEvent, StateStorage, SyncTransport } from '../../../../clients/web/core/state.ts';
import type * as StateOpsMod from '../../../../clients/web/core/state_ops.ts';
import type * as SwMod from '../../../../clients/web/core/sw.ts';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsCommit,
  dsEnsureTables,
  dsSeedTask,
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
  QUOTA_SNAPSHOTS_TABLE_SPEC,
  storeV1Url,
} from '../../../../clients/web/tests/direct_store_seed.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const ASSETS_ROOT = process.env['IMP_UI_ASSETS_ROOT']
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'])
  : REPO_ROOT;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

const loadUrl = <T>(absPath: string): Promise<T> => import(pathToFileURL(absPath).href) as Promise<T>;
const idbMod = await loadUrl<typeof IdbMod>(resolve(ASSETS_ROOT, 'clients/web/core/dist/idb.js'));
const stateMod = await loadUrl<typeof StateMod>(resolve(ASSETS_ROOT, 'clients/web/core/dist/state.js'));
const stateOpsMod = await loadUrl<typeof StateOpsMod>(resolve(ASSETS_ROOT, 'clients/web/core/dist/state_ops.js'));
const swMod = await loadUrl<typeof SwMod>(resolve(ASSETS_ROOT, 'clients/web/core/dist/sw.js'));

const CORE_MODULE_BUDGET_GZ = 12 * 1024;
const CORE_MAIN_THREAD_BUDGET_GZ = 116 * 1024;
const CORE_TOTAL_BUDGET_GZ = 124 * 1024;
const SNAPSHOT_10K_BUDGET_MS = 15;
const DELTA_10K_BUDGET_MS = 3;
const ENCODE_BOOT_10K_BUDGET_MS = 10;
const WIPE_BUDGET_MS = 100;
const MAX_BOOT_READS = 2;
const MAX_RECONNECT_READS = 2;
const CLS_HARD_CAP = 0.02;
const CLS_TARGET_CAP = 0.01;
const DOM_HARD_CAP = 6_000;
const DOM_DESKTOP_TARGET = 4_000;
const DOM_MOBILE_TARGET = 3_000;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function removeTmpDir(dir: string): Promise<void> {
  if (!dir) return;
  try {
    await rm(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  } catch {
    // Best-effort cleanup if a dying headless Chrome helper briefly races unlink.
  }
}

function median(values: readonly number[]): number {
  assert.ok(values.length > 0, 'median requires non-empty samples');
  const sorted = [...values].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return sorted.length % 2 === 1 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2;
}

function resolveImpBinary(): string | null {
  const targetDir = process.env['CARGO_TARGET_DIR']?.trim();
  const candidates = [
    process.env['IMP_BIN'],
    targetDir ? resolve(targetDir, 'debug/imp') : undefined,
    targetDir ? resolve(targetDir, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return candidates.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.on('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const port = (s.address() as AddressInfo).port;
      s.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

async function waitUntil(
  pred: () => boolean | Promise<boolean>,
  label: string,
  timeoutMs = 20_000,
  stepMs = 25,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await pred()) return;
    } catch {
      // Retry across transient navigation/reload execution-context swaps.
    }
    await sleep(stepMs);
  }
  throw new Error(`timed out after ${timeoutMs}ms waiting for: ${label}`);
}

interface CdpClient {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(event: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (err) => rej(err), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const slot = pending.get(msg.id);
      if (!slot) return;
      pending.delete(msg.id);
      if (msg.error) slot.rej(new Error(msg.error.message ?? 'CDP error'));
      else slot.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(event, fn) {
      const list = listeners.get(event) ?? [];
      list.push(fn);
      listeners.set(event, list);
    },
    close() {
      for (const slot of pending.values()) slot.rej(new Error('CDP closed'));
      pending.clear();
      try { ws.close(); } catch { /* ignore */ }
    },
  };
}

async function evalJs<T = unknown>(cdp: CdpClient, expression: string): Promise<T> {
  const res = await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res['exceptionDetails']) {
    throw new Error(`Runtime.evaluate failed: ${JSON.stringify(res['exceptionDetails'])}`);
  }
  const inner = res['result'] as { value?: T } | undefined;
  return (inner?.value ?? undefined) as T;
}

async function launchChrome(chromeBin: string, prefix: string): Promise<{
  cdp: CdpClient;
  close: () => Promise<void>;
}> {
  const userDataDir = mkdtempSync(join(resolveTmpParent(), prefix));
  const dbgPort = await allocPort();
  const proc = spawn(
    chromeBin,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--disable-background-networking',
      '--disable-extensions',
      '--disable-component-update',
      '--no-first-run',
      '--no-default-browser-check',
      `--user-data-dir=${userDataDir}`,
      `--remote-debugging-port=${dbgPort}`,
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'ignore'] },
  );
  let wsUrl = '';
  try {
    await waitUntil(async () => {
      const list = (await (await fetch(`http://127.0.0.1:${dbgPort}/json/list`)).json()) as Array<{
        type?: string;
        webSocketDebuggerUrl?: string;
      }>;
      const page = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
      if (!page?.webSocketDebuggerUrl) return false;
      wsUrl = page.webSocketDebuggerUrl;
      return true;
    }, 'chrome debugger target', 25_000, 40);
    const cdp = await openCdp(wsUrl);
    return {
      cdp,
      async close() {
        cdp.close();
        if (proc.exitCode === null && proc.signalCode === null) {
          const exited = new Promise<void>((r) => proc.once('exit', () => r()));
          proc.kill('SIGTERM');
          await Promise.race([exited, sleep(3_000)]);
          if (proc.exitCode === null && proc.signalCode === null) {
            proc.kill('SIGKILL');
            await Promise.race([exited, sleep(2_000)]);
          }
        }
        proc.unref();
        await removeTmpDir(userDataDir);
      },
    };
  } catch (err) {
    if (proc.exitCode === null && proc.signalCode === null) {
      const exited = new Promise<void>((r) => proc.once('exit', () => r()));
      proc.kill('SIGKILL');
      await Promise.race([exited, sleep(2_000)]);
    }
    proc.unref();
    await removeTmpDir(userDataDir);
    throw err;
  }
}

interface ProxyRecord {
  readonly method: string;
  readonly url: string;
  status: number;
  readonly reqBody: string;
  readonly hasInm: boolean;
  etag: string;
  vary: string;
  cacheControl: string;
  bytes: number;
}

interface LiveServerHandle {
  readonly tmp: string;
  readonly cfgPath: string;
  readonly upstreamUrl: string;
  readonly proxyUrl: string;
  readonly log: ProxyRecord[];
  readonly activeSse: Set<ServerResponse>;
  delayUrl: ((url: string, reqBody: string) => number) | null;
  close(): Promise<void>;
}

function isStoreReadUrl(url: string): boolean {
  return url.startsWith('/api/read') || /^\/stores\/[^/]+\/api\/v1\/read(?:\?|$)/.test(url);
}
function isStoreQueryUrl(url: string): boolean {
  return /^\/stores\/[^/]+\/api\/v1\/query(?:\?|$)/.test(url);
}
function isStoreEventsUrl(url: string): boolean {
  return url.startsWith('/api/events') || /^\/stores\/[^/]+\/api\/v1\/(?:relay\/)?events(?:\?|$)/.test(url);
}
function isApiUrl(url: string): boolean {
  return url.startsWith('/api/') || /^\/stores\/[^/]+\/api\//.test(url);
}

async function startProxiedImpServer(
  impBin: string,
  configToml: string,
  extraArgs: readonly string[] = ['--no-auth', '--no-hot-reload'],
  extraEnv: Readonly<Record<string, string>> = {},
  seedOwners: readonly string[] = [],
): Promise<LiveServerHandle> {
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-s9-srv-'));
  for (const sub of ['home', 'xdg', 'state', 'data']) {
    mkdirSync(join(tmp, sub), { recursive: true });
  }
  const cfgPath = join(tmp, 'xdg', 'config.toml');
  writeFileSync(cfgPath, configToml, { mode: 0o600 });
  const upstreamPort = await allocPort();
  const upstreamUrl = `http://127.0.0.1:${upstreamPort}`;
  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) {
    if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
  }
  Object.assign(env, {
    HOME: join(tmp, 'home'),
    XDG_CONFIG_HOME: join(tmp, 'xdg'),
    XDG_STATE_HOME: join(tmp, 'state'),
    IMP_REPO_ROOT: REPO_ROOT,
    IMP_UI_ASSETS_ROOT: ASSETS_ROOT,
    IMP_STORE_NO_DAEMON: '1',
    ...extraEnv,
  });
  if (env['IMP_UI_ASSETS_ROOT'] === '') delete env['IMP_UI_ASSETS_ROOT'];
  const dbPath = join(tmp, 'data', 'store.db');
  for (const owner of seedOwners) {
    const seed = spawnSync(
      impBin,
      ['state', '--config', cfgPath, '--state', dbPath, 'seed', '--owner', owner],
      { cwd: REPO_ROOT, env, encoding: 'utf8' },
    );
    assert.equal(seed.status, 0, `imp state seed --owner ${owner} failed: ${seed.stdout}${seed.stderr}`);
  }
  let srvLog = '';
  const srv: ChildProcess = spawn(
    impBin,
    [
      'serve', 'ui',
      '--config', cfgPath,
      '--state', dbPath,
      '--bind', '127.0.0.1',
      '--port', String(upstreamPort),
      ...extraArgs,
    ],
    { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
  srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });

  const log: ProxyRecord[] = [];
  const activeSse = new Set<ServerResponse>();
  const upAgent = new HttpAgent({ keepAlive: true });
  const delayTimers = new Set<ReturnType<typeof setTimeout>>();
  let proxyClosed = false;
  let handleRef: LiveServerHandle | null = null;
  const proxy: Server = createHttpServer((req: IncomingMessage, res: ServerResponse) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const raw = Buffer.concat(chunks);
      const method = req.method ?? 'GET';
      const url = req.url ?? '/';
      const headers = { ...req.headers, host: `127.0.0.1:${upstreamPort}` };
      if (headers['origin'] && headers['origin'] !== 'null') headers['origin'] = upstreamUrl;
      // Record on request arrival so slow in-flight responses from a prior window
      // cannot leak across `srv.log.length = 0` boundaries into the next gate.
      const rec: ProxyRecord = {
        method,
        url,
        status: 0,
        reqBody: (isStoreReadUrl(url) || isStoreQueryUrl(url)) ? raw.toString('utf8') : '',
        hasInm: Boolean(req.headers['if-none-match']),
        etag: '',
        vary: '',
        cacheControl: '',
        bytes: 0,
      };
      log.push(rec);
      const forward = (retried = false): void => {
        if (proxyClosed) {
          if (!res.headersSent) res.writeHead(502);
          res.end();
          return;
        }
        const up = httpRequest(
          { hostname: '127.0.0.1', port: upstreamPort, path: url, method, headers, agent: upAgent },
          (upRes) => {
            rec.status = upRes.statusCode ?? 0;
            rec.etag = String(upRes.headers['etag'] ?? '');
            rec.vary = String(upRes.headers['vary'] ?? '');
            rec.cacheControl = String(upRes.headers['cache-control'] ?? '');
            if (isStoreEventsUrl(url)) {
              activeSse.add(res);
              res.on('close', () => activeSse.delete(res));
            }
            upRes.on('data', (c: Buffer) => { rec.bytes += c.length; });
            res.writeHead(upRes.statusCode ?? 502, upRes.headers);
            upRes.pipe(res);
          },
        );
        up.on('error', (err: NodeJS.ErrnoException) => {
          if (!retried && !res.headersSent && !proxyClosed && up.reusedSocket && (method === 'GET' || method === 'HEAD')) {
            forward(true);
            return;
          }
          rec.status = 502;
          rec.reqBody = `proxy-err:${err.code ?? err.message}`;
          if (!res.headersSent) res.writeHead(502);
          res.end();
        });
        res.on('close', () => {
          if (!res.writableEnded) up.destroy();
        });
        up.end(raw);
      };
      const delayMs = handleRef?.delayUrl?.(url, rec.reqBody) ?? 0;
      if (delayMs > 0) {
        const tm = setTimeout(() => { delayTimers.delete(tm); forward(); }, delayMs);
        tm.unref();
        delayTimers.add(tm);
      } else {
        forward();
      }
    });
  });
  await new Promise<void>((r) => proxy.listen(0, '127.0.0.1', () => r()));
  const proxyUrl = `http://127.0.0.1:${(proxy.address() as AddressInfo).port}`;

  const close = async (): Promise<void> => {
    proxyClosed = true;
    for (const tm of delayTimers) clearTimeout(tm);
    delayTimers.clear();
    for (const sseRes of [...activeSse]) {
      try { sseRes.destroy(); } catch { /* ignore */ }
    }
    upAgent.destroy();
    proxy.closeAllConnections?.();
    await new Promise<void>((r) => proxy.close(() => r()));
    if (srv.exitCode === null && srv.signalCode === null) {
      const exited = new Promise<void>((r) => srv.once('exit', () => r()));
      srv.kill('SIGTERM');
      await Promise.race([exited, sleep(2_000)]);
      if (srv.exitCode === null && srv.signalCode === null) {
        srv.kill('SIGKILL');
        await Promise.race([exited, sleep(1_000)]);
      }
    }
    srv.stdout?.destroy();
    srv.stderr?.destroy();
    srv.unref();
    await removeTmpDir(tmp);
  };

  try {
    await waitUntil(async () => {
      if (srv.exitCode !== null) {
        throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog.slice(-1200)}`);
      }
      return (await fetch(`${upstreamUrl}/readyz`)).ok;
    }, 'imp ui /readyz', 20_000, 60);
    handleRef = { tmp, cfgPath, upstreamUrl, proxyUrl, log, activeSse, delayUrl: null, close };
    return handleRef;
  } catch (err) {
    await close();
    throw err;
  }
}

function isFullStoreEdgesDump(payload: unknown): boolean {
  if (!payload || typeof payload !== 'object') return false;
  const obj = payload as Record<string, unknown>;
  if (obj['read'] && typeof obj['read'] === 'object') {
    return isFullStoreEdgesDump(obj['read']);
  }
  const edges = obj['Edges'];
  if (edges && typeof edges === 'object') {
    const e = edges as Record<string, unknown>;
    if ((e['src'] ?? null) === null && (e['dst'] ?? null) === null) return true;
  }
  const snap = obj['Snapshot'];
  if (snap && typeof snap === 'object') {
    const reads = (snap as Record<string, unknown>)['reads'];
    if (Array.isArray(reads) && reads.some(isFullStoreEdgesDump)) return true;
  }
  return false;
}

function countFullEdgeDumps(records: readonly ProxyRecord[]): number {
  let hits = 0;
  for (const r of records) {
    if (!isStoreReadUrl(r.url) || !r.reqBody) continue;
    try {
      if (isFullStoreEdgesDump(JSON.parse(r.reqBody))) hits += 1;
    } catch {
      // Ignore malformed/aborted body.
    }
  }
  return hits;
}

function findDuplicateApiGets(records: readonly ProxyRecord[]): Array<[string, number]> {
  const counts = new Map<string, number>();
  for (const r of records) {
    if (r.method !== 'GET' || !isApiUrl(r.url) || isStoreEventsUrl(r.url)) continue;
    counts.set(r.url, (counts.get(r.url) ?? 0) + 1);
  }
  return [...counts.entries()].filter(([, n]) => n > 1);
}

function hasVaryToken(vary: string, token: string): boolean {
  const want = token.toLowerCase();
  return vary
    .split(',')
    .map((part) => part.trim().toLowerCase())
    .includes(want);
}

interface FakeStore {
  readonly keyPath: string;
  rows: Map<string, Record<string, unknown>>;
}

function makeFakeIdb() {
  const dbs = new Map<string, Map<string, FakeStore>>();
  let quotaRemaining = 0;
  let quotaStore: string | null = null;
  const deferReq = <T>(fn: () => T, onDone: () => void) => {
    const req = {
      result: undefined as unknown as T,
      error: null as unknown,
      onsuccess: null as ((ev: Event) => void) | null,
      onerror: null as ((ev: Event) => void) | null,
    };
    queueMicrotask(() => {
      try {
        req.result = fn();
        req.onsuccess?.(new Event('success'));
      } catch (err) {
        req.error = err;
        req.onerror?.(new Event('error'));
      } finally {
        onDone();
      }
    });
    return req;
  };
  const factory = {
    async databases() {
      return [...dbs.keys()].map((name) => ({ name, version: 1 }));
    },
    deleteDatabase(name: string) {
      const req = {
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        dbs.delete(name);
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    open(name: string) {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as unknown,
        onupgradeneeded: null as ((ev: Event) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      queueMicrotask(() => {
        const isNew = !dbs.has(name);
        const stores = dbs.get(name) ?? new Map<string, FakeStore>();
        if (isNew) dbs.set(name, stores);
        const db = {
          onversionchange: null,
          onclose: null,
          objectStoreNames: { contains: (s: string) => stores.has(s) },
          createObjectStore(s: string, cfg: { keyPath: string }) {
            stores.set(s, { keyPath: cfg.keyPath, rows: new Map() });
            return { createIndex() { /* noop */ } };
          },
          transaction(names: string | string[], mode: IDBTransactionMode = 'readonly') {
            const list = Array.isArray(names) ? names : [names];
            const backups = mode === 'readwrite'
              ? new Map(list.map((s) => [s, new Map(stores.get(s)!.rows)]))
              : null;
            let pending = 0;
            let aborted = false;
            const tx = {
              error: null as DOMException | null,
              oncomplete: null as ((ev: Event) => void) | null,
              onerror: null as ((ev: Event) => void) | null,
              onabort: null as ((ev: Event) => void) | null,
              objectStore(sn: string) {
                const st = stores.get(sn)!;
                const done = () => {
                  if (--pending === 0 && !aborted) {
                    queueMicrotask(() => { if (!aborted && pending === 0) tx.oncomplete?.(new Event('complete')); });
                  }
                };
                const wrap = <T>(fn: () => T) => {
                  pending += 1;
                  return deferReq(fn, done);
                };
                const checkQuota = () => {
                  if (mode === 'readwrite' && quotaRemaining > 0 && (!quotaStore || quotaStore === sn)) {
                    quotaRemaining -= 1;
                    aborted = true;
                    if (backups) for (const [k, snap] of backups) stores.get(k)!.rows = new Map(snap);
                    const err = new DOMException('Quota exceeded', 'QuotaExceededError');
                    tx.error = err;
                    queueMicrotask(() => tx.onabort?.(new Event('abort')));
                    throw err;
                  }
                };
                return {
                  get: (k: unknown) => wrap(() => structuredClone(st.rows.get(String(k)))),
                  getAll: () => wrap(() => [...st.rows.values()].map((v) => structuredClone(v))),
                  getAllKeys: () => wrap(() => [...st.rows.keys()]),
                  put: (v: Record<string, unknown>) => wrap(() => {
                    checkQuota();
                    const key = String(v[st.keyPath]);
                    st.rows.set(key, structuredClone(v));
                    return key;
                  }),
                  delete: (k: unknown) => wrap(() => { st.rows.delete(String(k)); }),
                  clear: () => wrap(() => { st.rows.clear(); }),
                };
              },
            };
            queueMicrotask(() => { if (pending === 0 && !aborted) tx.oncomplete?.(new Event('complete')); });
            return tx as unknown as IDBTransaction;
          },
          close() { /* noop */ },
        };
        req.result = db as unknown as IDBDatabase;
        if (isNew) req.onupgradeneeded?.(new Event('upgradeneeded'));
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;
  return {
    factory,
    dbs,
    storeRows: (dbName: string, storeName: string) => dbs.get(dbName)?.get(storeName)?.rows ?? null,
    injectQuota(count: number, storeName?: string) {
      quotaRemaining = count;
      quotaStore = storeName ?? null;
    },
  };
}

function makeMemoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() { return map.size; },
    clear() { map.clear(); },
    getItem: (k: string) => map.get(k) ?? null,
    key: (i: number) => [...map.keys()][i] ?? null,
    removeItem(k: string) { map.delete(k); },
    setItem(k: string, v: string) { map.set(k, String(v)); },
  };
}

function makeMemoryCaches(): { caches: CacheStorage; raw: Map<string, Map<string, Response>> } {
  const raw = new Map<string, Map<string, Response>>();
  const keyOf = (r: RequestInfo | URL): string =>
    typeof r === 'string' ? r : r instanceof URL ? r.href : r.url;
  const caches = {
    async keys() { return [...raw.keys()]; },
    async delete(name: string) { return raw.delete(name); },
    async has(name: string) { return raw.has(name); },
    async match(req: RequestInfo | URL) {
      const k = keyOf(req);
      for (const bucket of raw.values()) {
        const hit = bucket.get(k);
        if (hit) return hit.clone();
      }
      return undefined;
    },
    async open(name: string) {
      let bucket = raw.get(name);
      if (!bucket) { bucket = new Map(); raw.set(name, bucket); }
      const b = bucket;
      return {
        async keys() { return [...b.keys()].map((u) => new Request(u)); },
        async match(req: RequestInfo | URL) { return b.get(keyOf(req))?.clone(); },
        async put(req: RequestInfo | URL, res: Response) { b.set(keyOf(req), res.clone()); },
        async delete(req: RequestInfo | URL) { return b.delete(keyOf(req)); },
      } as unknown as Cache;
    },
  } as unknown as CacheStorage;
  return { caches, raw };
}

function scanUiSourcesForFullEdgesAndLazySplit(): {
  fullEdgeHits: string[];
  eagerLazyHits: string[];
} {
  const fullEdgeHits: string[] = [];
  const eagerLazyHits: string[] = [];
  const roots = [resolve(ASSETS_ROOT, 'clients/web/core'), resolve(ASSETS_ROOT, 'clients/web/components')];
  const agentUi = resolve(ASSETS_ROOT, 'agent/ui');
  if (existsSync(agentUi)) roots.push(agentUi);
  const pluginsDir = resolve(ASSETS_ROOT, 'packages');
  for (const name of readdirSync(pluginsDir)) {
    const pui = join(pluginsDir, name, 'ui');
    if (existsSync(pui)) roots.push(pui);
  }
  const walk = (dir: string): void => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      if (ent.name === 'tests' || ent.name === 'dist' || ent.name === 'node_modules') continue;
      const full = join(dir, ent.name);
      if (ent.isDirectory()) { walk(full); continue; }
      if (!ent.name.endsWith('.ts') || ent.name.endsWith('.test.ts') || ent.name.endsWith('.d.ts')) continue;
      const rel = full.slice(ASSETS_ROOT.length + 1);
      const stripped = readFileSync(full, 'utf8')
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .replace(/\/\/[^\n]*/g, '');
      if (/\bEdges\s*[:(]\s*\{[^}]*\bsrc\s*:\s*null\b[^}]*\bdst\s*:\s*null\b/.test(stripped)
        || /\bEdges\s*[:(]\s*\{[^}]*\bdst\s*:\s*null\b[^}]*\bsrc\s*:\s*null\b/.test(stripped)) {
        fullEdgeHits.push(rel);
      }
      if (ent.name === 'shell.ts' || ent.name === 'boot.ts') {
        const importRe = /(?:^|[;\n])\s*import\s+(?!type\b)([^;\n]*?from\s*)?['"](\.[^'"]*\/(?:settings|feedback)(?:\.(?:ts|m?js))?)['"]/g;
        let m: RegExpExecArray | null;
        while ((m = importRe.exec(stripped)) !== null) {
          const clause = (m[1] ?? '').trim();
          if (clause.startsWith('{') && clause.includes('}') && clause
            .slice(1, clause.indexOf('}'))
            .split(',')
            .map((s) => s.trim())
            .filter(Boolean)
            .every((s) => s.startsWith('type '))) {
            continue;
          }
          eagerLazyHits.push(`${rel}:${m[2]}`);
        }
      }
    }
  };
  for (const r of roots) if (existsSync(r)) walk(r);
  return { fullEdgeHits, eagerLazyHits };
}

describe('Instant Loads S9 — shift-left perf, zero-flash & security gates (task-378)', () => {
  it('1. enforces static bundle budgets (@imp/core <= 116 KiB main-thread / <= 124 KiB total gz, state.js <= 12 KiB gz), 0 full-store Edges, lazy settings/feedback & 10k-node <= 15/3/10 ms microbench', (t) => {
    const { fullEdgeHits, eagerLazyHits } = scanUiSourcesForFullEdgesAndLazySplit();
    assert.deepEqual(fullEdgeHits, [], `forbidden full-store Edges dump in production UI: ${fullEdgeHits.join(', ')}`);
    assert.deepEqual(eagerLazyHits, [], `forbidden eager settings/feedback import in boot/shell: ${eagerLazyHits.join(', ')}`);

    // Verify exact stripped-gzip budgets using the shared `tools/verify/_js_minify.py` oracle.
    const py = spawnSync(
      'python3',
      [
        '-B',
        '-c',
        [
          'import gzip, json, sys',
          'from pathlib import Path',
          'root, ver = Path(sys.argv[1]), Path(sys.argv[2])',
          'sys.path.insert(0, str(ver))',
          'from _js_minify import EXCLUDED_CORE_BUDGET_REL, minify_js_bytes',
          'ui = root / "clients" / "web" / "core"',
          'mods = {}',
          'for p in sorted((ui / "dist").rglob("*.js")):',
          '    rel = p.relative_to(ui / "dist").as_posix()',
          '    if rel not in EXCLUDED_CORE_BUDGET_REL: mods[rel] = p',
          'for sub in sorted(d for d in ui.iterdir() if d.is_dir() and d.name not in ("dist", "tests")):',
          '    sd = sub / "dist"',
          '    if sd.is_dir():',
          '        for p in sorted(sd.glob("*.js")):',
          '            rel = f"{sub.name}/{p.name}"',
          '            if rel not in EXCLUDED_CORE_BUDGET_REL: mods.setdefault(rel, p)',
          'stripped = {k: minify_js_bytes(v.read_text(encoding="utf-8")) for k, v in sorted(mods.items())}',
          'per_mod = {k: len(gzip.compress(b, compresslevel=9, mtime=0)) for k, b in stripped.items()}',
          'main_gz = len(gzip.compress(b"\\n".join(b for k, b in stripped.items() if k != "host/sse_worker.js"), compresslevel=9, mtime=0))',
          'total_gz = len(gzip.compress(b"\\n".join(stripped.values()), compresslevel=9, mtime=0))',
          'print(json.dumps({"count": len(mods), "main_gz": main_gz, "total_gz": total_gz, "state_gz": per_mod["state.js"], "max_mod": max(per_mod.items(), key=lambda x: x[1])}))',
        ].join('\n'),
        ASSETS_ROOT,
        resolve(REPO_ROOT, 'tools', 'verify'),
      ],
      { encoding: 'utf8' },
    );
    assert.equal(py.status, 0, py.stderr || py.stdout);
    const budget = JSON.parse(py.stdout.trim()) as {
      count: number;
      main_gz: number;
      total_gz: number;
      state_gz: number;
      max_mod: [string, number];
    };
    assert.ok(
      budget.state_gz <= CORE_MODULE_BUDGET_GZ,
      `state.js ${budget.state_gz}B stripped-gz > ${CORE_MODULE_BUDGET_GZ}B`,
    );
    assert.ok(
      budget.max_mod[1] <= CORE_MODULE_BUDGET_GZ,
      `${budget.max_mod[0]} ${budget.max_mod[1]}B stripped-gz > ${CORE_MODULE_BUDGET_GZ}B`,
    );
    assert.ok(
      budget.main_gz <= CORE_MAIN_THREAD_BUDGET_GZ,
      `main-thread @imp/core ${budget.main_gz}B stripped-gz > ${CORE_MAIN_THREAD_BUDGET_GZ}B (116 KiB)`,
    );
    assert.ok(
      budget.total_gz <= CORE_TOTAL_BUDGET_GZ,
      `cumulative @imp/core ${budget.total_gz}B stripped-gz > ${CORE_TOTAL_BUDGET_GZ}B (124 KiB)`,
    );
    // Sanity-check raw gzip of state.js directly as well.
    const rawStateGz = gzipSync(readFileSync(resolve(ASSETS_ROOT, 'clients/web/core/dist/state.js')), { level: 9 }).byteLength;
    assert.ok(budget.state_gz <= rawStateGz);

    // 10k-node snapshot index (<= 15 ms), single delta (<= 3 ms), and encodeBootSnapshot (<= 10 ms) warmed medians.
    const nodes10k: NodeRecord[] = Array.from({ length: 10_000 }, (_, i) => ({
      id: `n-${i}`,
      tags: [`channel:c${i % 20}`, 'message', i % 2 === 0 ? 'even' : 'odd'],
      owner: `human:u${i % 5}`,
      body: { body: `Synthetic 10k benchmark message ${i}`, ordinal: i },
      version: 1,
      updated_at: 1_000 + i,
    }));
    const meta: PersistedMeta = {
      storeId: 'default',
      schemaVersion: 1,
      storeUid: 's9-uid-10k',
      lastSeq: 500,
      lastTxSeq: 500,
      updatedAt: 10_000,
      completeScopes: [
        '*',
        '*:[null,["channel:c3"],null,null,null]',
        '*:[null,["channel:c3"],null,null,75]',
        '*:[null,null,null,null,200]',
      ],
    };
    const bootInput: BootSnapshot = { viewId: 'chat', meta, nodes: nodes10k, rows: [], edges: [] };
    const rankActive = (n: NodeRecord): number => (n.tags[0] === 'channel:c3' ? 0 : 1);

    const snapshotSamples: number[] = [];
    const encodeSamples: number[] = [];
    const deltaSamples: number[] = [];
    let encodedLen = 0;

    let emitSync: ((ev: InboundSyncEvent) => void) | null = null;
    let readsIssued = 0;
    const transport: SyncTransport = {
      connect(_cursor, emit) { emitSync = emit; },
      async read() { readsIssued += 1; return { kind: 'nodes', items: [], asOfSeq: 500 }; },
      async commit() { return { ok: true, seq: 501 }; },
    };
    const dump: PersistedCacheDump = { meta, nodes: nodes10k, rows: [], edges: [], outbox: [], localPersisted: {} };
    const noopStorage: StateStorage = {
      load: async () => dump,
      saveCheckpoint: async () => {},
      saveOutbox: async () => {},
      saveLocal: async () => {},
      clearRemoteCache: async () => {},
      purge: async () => {},
      close: () => {},
    };

    for (let i = 0; i < 15; i += 1) {
      const ix = stateOpsMod.stateOps.mkIdx();
      const s0 = performance.now();
      for (const n of nodes10k) ix.put(`node:${n.id}`, n);
      const sElapsed = performance.now() - s0;

      const e0 = performance.now();
      const bytes = idbMod.encodeBootSnapshot(bootInput, { rankNode: rankActive });
      const eElapsed = performance.now() - e0;
      encodedLen = bytes.byteLength;

      if (i >= 4) {
        snapshotSamples.push(sElapsed);
        encodeSamples.push(eElapsed);
      }
    }
    assert.ok(encodedLen > 0 && encodedLen <= idbMod.MAX_BOOT_SNAPSHOT_BYTES);
    const decoded = idbMod.decodeBootSnapshot(idbMod.encodeBootSnapshot(bootInput, { rankNode: rankActive }));
    assert.ok(decoded && decoded.truncated === true && decoded.nodes[0]?.tags[0] === 'channel:c3');

    return (async () => {
      const st = stateMod.createState({
        transport,
        storage: noopStorage,
        channelFactory: null,
        url: null,
        maxRecords: 20_000,
        checkpointDebounceMs: 60_000,
      });
      await st.ready;
      emitSync?.({ kind: 'hello', storeUid: 's9-uid-10k', headSeq: 500, schemaVersion: 1 });
      const ac = new AbortController();
      const qChan = st.query({ kind: 'nodes', tags: ['channel:c3'] }, { signal: ac.signal });
      const qAll = st.query({ kind: 'nodes' }, { signal: ac.signal });
      assert.equal(qChan.value.items.length, 500);
      assert.equal(qAll.value.items.length, 10_000);
      assert.equal(readsIssued, 0, 'seq-gated warm hello must skip redundant reads');

      for (let i = 0; i < 19; i += 1) {
        const seq = 501 + i;
        const d0 = performance.now();
        emitSync?.({
          kind: 'delta',
          txSeq: seq,
          lastSeq: seq,
          ops: [{
            kind: 'put_node',
            node: {
              id: 'n-3',
              tags: ['channel:c3', 'message', 'odd'],
              owner: 'human:u3',
              body: { body: `delta ${i}`, ordinal: i },
              version: 2 + i,
              updated_at: 50_000 + i,
            },
          }],
        });
        const dElapsed = performance.now() - d0;
        assert.equal(qChan.value.items[0]?.version, 2 + i);
        if (i >= 4) deltaSamples.push(dElapsed);
      }
      ac.abort();
      st.dispose();

      const snapMed = median(snapshotSamples);
      const encMed = median(encodeSamples);
      const deltaMed = median(deltaSamples);
      t.diagnostic(
        `[S9_10K_RECEIPT] ${JSON.stringify({
          coreModules: budget.count,
          coreMainGz: budget.main_gz,
          coreTotalGz: budget.total_gz,
          stateGz: budget.state_gz,
          snapshot10kMedMs: Number(snapMed.toFixed(2)),
          delta10kMedMs: Number(deltaMed.toFixed(2)),
          encodeBoot10kMedMs: Number(encMed.toFixed(2)),
          bootSnapshotBytes: encodedLen,
        })}`,
      );
      assert.ok(snapMed <= SNAPSHOT_10K_BUDGET_MS, `10k snapshot median ${snapMed.toFixed(2)}ms > ${SNAPSHOT_10K_BUDGET_MS}ms`);
      assert.ok(deltaMed <= DELTA_10K_BUDGET_MS, `10k delta median ${deltaMed.toFixed(2)}ms > ${DELTA_10K_BUDGET_MS}ms`);
      assert.ok(encMed <= ENCODE_BOOT_10K_BUDGET_MS, `10k encodeBootSnapshot median ${encMed.toFixed(2)}ms > ${ENCODE_BOOT_10K_BUDGET_MS}ms`);
    })();
  });

  it('2. enforces (instanceId, principalHash, storeId) IDB/SW partitioning, SW 0 /api/* cache + atomic uiVersion pinning, <= 100 ms wipe & outbox/drafts/staged-blob survival across schemaVersion + quota eviction', async () => {
    const fake = makeFakeIdb();
    const ls = makeMemoryStorage();
    const ss = makeMemoryStorage();

    // (a) Strict 3-tuple `(instanceId, principalHash, storeId)` IDB naming & data isolation.
    const dbAliceMain = idbMod.formatIdbName('ph-alice', 'default', 'inst-a');
    const dbBobMain = idbMod.formatIdbName('ph-bob', 'default', 'inst-a');
    const dbAliceAlt = idbMod.formatIdbName('ph-alice', 'archive', 'inst-a');
    const dbSiblingInst = idbMod.formatIdbName('ph-alice', 'default', 'inst-b');
    assert.equal(new Set([dbAliceMain, dbBobMain, dbAliceAlt, dbSiblingInst]).size, 4);
    for (const n of [dbAliceMain, dbBobMain, dbAliceAlt, dbSiblingInst]) {
      assert.ok(n.startsWith(`${idbMod.IDB_PREFIX}:`), `expected imp-ui-v2 prefix: ${n}`);
    }

    const mkStorage = (instanceId: string, principalHash: string, storeId: string) =>
      idbMod.createIdbStorage({ instanceId, principalHash, storeId, indexedDB: fake.factory });
    const sAlice = mkStorage('inst-a', 'ph-alice', 'default');
    const sBob = mkStorage('inst-a', 'ph-bob', 'default');
    const sAlt = mkStorage('inst-a', 'ph-alice', 'archive');
    const sSib = mkStorage('inst-b', 'ph-alice', 'default');

    const mkMeta = (uid: string, schemaVersion = 1, storeId = 'default'): PersistedMeta => ({
      storeId,
      schemaVersion,
      storeUid: uid,
      lastSeq: 10,
      lastTxSeq: 10,
      updatedAt: 1_000,
      completeScopes: ['*'],
    });
    const secretNode = (id: string, secret: string): NodeRecord => ({
      id,
      tags: ['message'],
      owner: 'human:alice',
      body: { body: secret },
      version: 1,
      updated_at: 1_000,
    });
    const stagedBlobId = 'a'.repeat(64);
    const cachedBlobId = 'b'.repeat(64);
    const outboxRow: OutboxEntry = {
      clientOpId: '01950000-0000-7000-8000-0000000000a1',
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [],
      ops: [{ PutNode: { id: 'msg-queued', tags: ['message'], body: { body: 'unsent queued write' } } }],
      baseSnapshot: {},
      status: 'queued',
      attempts: 0,
      createdAt: 1_000,
      blobRefs: [stagedBlobId],
    };

    await sAlice.saveCheckpoint({ meta: mkMeta('uid-a', 1), nodes: [secretNode('m-a', 'alice-only')], rows: [], edges: [] });
    await sAlice.saveOutbox([outboxRow]);
    await sAlice.saveBootSnapshot({ viewId: 'chat', meta: mkMeta('uid-a', 1), nodes: [secretNode('m-a', 'alice-only')], rows: [], edges: [] });
    await sSib.saveCheckpoint({ meta: mkMeta('uid-b', 1), nodes: [secretNode('m-sib', 'sibling-only')], rows: [], edges: [] });

    // Seed drafts + staged + cached blobs and an unpinned remote page directly in Alice's partition.
    fake.storeRows(dbAliceMain, 'drafts')!.set('chat:main', { key: 'chat:main', text: 'unsent draft body', updatedAt: 1_000 });
    fake.storeRows(dbAliceMain, 'blobs')!.set(stagedBlobId, {
      id: stagedBlobId, mime: 'image/png', bytes: 16, data: new Uint8Array(16), pinned: 1, state: 'staged', touchedAt: 900,
    });
    fake.storeRows(dbAliceMain, 'blobs')!.set(cachedBlobId, {
      id: cachedBlobId, mime: 'image/png', bytes: 64, data: new Uint8Array(64), pinned: 0, state: 'cached', touchedAt: 800,
    });
    fake.storeRows(dbAliceMain, 'pages')!.set('feed:main', {
      key: 'feed:main', payload: { posts: ['cached'] }, bytes: 32, touchedAt: 800, pinned: 0,
    });

    // Zero cross-principal or cross-store leakage.
    assert.deepEqual((await sBob.load()).nodes, []);
    assert.deepEqual((await sAlt.load()).nodes, []);
    assert.equal((await sBob.load()).outbox.length, 0);

    // (b) `schemaVersion` upgrade (clearRemoteCache(false)) wipes remote caches while preserving outbox/drafts/staged blobs.
    await sAlice.clearRemoteCache(false);
    assert.equal(fake.storeRows(dbAliceMain, 'records')!.size, 0);
    assert.equal(fake.storeRows(dbAliceMain, 'boot_snapshot')!.size, 0);
    assert.equal(fake.storeRows(dbAliceMain, 'pages')!.size, 0);
    assert.equal(fake.storeRows(dbAliceMain, 'outbox')!.size, 1, 'schemaVersion bump must preserve outbox');
    assert.equal(fake.storeRows(dbAliceMain, 'drafts')!.size, 1, 'schemaVersion bump must preserve drafts');
    assert.equal(fake.storeRows(dbAliceMain, 'blobs')!.has(stagedBlobId), true, 'schemaVersion bump must preserve staged blobs');

    // (c) `QuotaExceededError` cascade evicts unpinned caches while preserving outbox/drafts/staged blobs.
    await sAlice.saveCheckpoint({ meta: mkMeta('uid-a', 2), nodes: [secretNode('m-a2', 'v2')], rows: [], edges: [] });
    fake.storeRows(dbAliceMain, 'blobs')!.set(cachedBlobId, {
      id: cachedBlobId, mime: 'image/png', bytes: 64, data: new Uint8Array(64), pinned: 0, state: 'cached', touchedAt: 800,
    });
    fake.storeRows(dbAliceMain, 'pages')!.set('feed:main', {
      key: 'feed:main', payload: { posts: ['cached'] }, bytes: 32, touchedAt: 800, pinned: 0,
    });
    fake.injectQuota(2, 'records');
    await sAlice.saveCheckpoint({ meta: mkMeta('uid-a', 2), nodes: [secretNode('m-a3', 'v3')], rows: [], edges: [] });
    assert.equal(fake.storeRows(dbAliceMain, 'outbox')!.size, 1, 'quota eviction must preserve outbox');
    assert.equal(fake.storeRows(dbAliceMain, 'drafts')!.size, 1, 'quota eviction must preserve drafts');
    assert.equal(fake.storeRows(dbAliceMain, 'blobs')!.has(stagedBlobId), true, 'quota eviction must preserve staged blobs');
    assert.equal(fake.storeRows(dbAliceMain, 'blobs')!.has(cachedBlobId), false, 'quota eviction drops unpinned blobs first');

    // (d) Service Worker: instance-partitioned `imp-sw-v2:<instanceId>:ver:<uiVersion>`, 0 `/api/*` entries,
    //     atomic per-client `uiVersion` chunk pinning (0 mixed-version imports), auth-expired `ver:*` wipe,
    //     and `<= 100 ms` PURGE_AUTH + `purgeInstance` + cross-tab listener notification sparing sibling instance.
    const ORIGIN = 'http://127.0.0.1:7777';
    const memSw = makeMemoryCaches();
    const versionMisses: Array<{ clientId: string; ver: string }> = [];
    const V1 = '1111111111111111';
    const V2 = '2222222222222222';
    const assetTable = new Map<string, string>([
      [`${ORIGIN}/shell.html`, '<html>shell</html>'],
      [`${ORIGIN}/assets/${V1}/ui/core/chunk.js`, 'export const V = 1;'],
      [`${ORIGIN}/plugin-assets/workbench/${V1}/ui/dist/lazy.js`, 'export const L = 1;'],
      [`${ORIGIN}/assets/${V2}/ui/core/chunk.js`, 'export const V = 2;'],
      [`${ORIGIN}/plugin-assets/workbench/${V2}/ui/dist/lazy.js`, 'export const L = 2;'],
    ]);
    let apiFetchHits = 0;
    const swCtrl = swMod.createSwController({
      origin: ORIGIN,
      instanceId: 'inst-a',
      caches: memSw.caches,
      fetch: async (input) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (new URL(url).pathname.startsWith('/api/')) {
          apiFetchHits += 1;
          return new Response(JSON.stringify({ secret: apiFetchHits }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        const body = assetTable.get(url);
        if (body === undefined) return new Response('missing', { status: 404 });
        const immutable = !url.endsWith('/shell.html');
        return new Response(body, {
          status: 200,
          headers: {
            'content-type': url.endsWith('.html') ? 'text/html' : 'text/javascript',
            'cache-control': immutable ? 'public, max-age=31536000, immutable' : 'public, max-age=0, must-revalidate',
          },
        });
      },
      notifyClient: (clientId, msg) => {
        if (msg.type === 'VERSION_MISS') versionMisses.push({ clientId, ver: msg.uiVersion });
      },
    });
    // Sibling instance cache must survive `inst-a` purge untouched.
    const sibCacheName = `${swMod.instanceCachePrefix('inst-b')}ver:abababababababab`;
    await (await memSw.caches.open(sibCacheName)).put(`${ORIGIN}/shell.html`, new Response('sib'));

    // Attempting to include `/api/*` or `/api/blobs/*` in a precache list is rejected fail-closed (`ok: false`).
    const badApiAck = await swCtrl.precache(
      V1,
      [`/assets/${V1}/ui/core/chunk.js`, '/api/feed?channel=main', `/api/blobs/${stagedBlobId}`],
      '/shell.html',
      'tab-v1',
    );
    assert.equal(badApiAck.ok, false, 'SW precache must fail-closed when /api/* is supplied');

    const ack1 = await swCtrl.precache(
      V1,
      [`/assets/${V1}/ui/core/chunk.js`, `/plugin-assets/workbench/${V1}/ui/dist/lazy.js`],
      '/shell.html',
      'tab-v1',
    );
    assert.equal(ack1.ok, true);
    // Stage v2 while tab-v1 remains pinned to v1: tab-v1 keeps loading v1 lazy chunks with 0 mixed-version skew.
    const ack2 = await swCtrl.precache(
      V2,
      [`/assets/${V2}/ui/core/chunk.js`, `/plugin-assets/workbench/${V2}/ui/dist/lazy.js`],
      '/shell.html',
    );
    assert.equal(ack2.ok, true);
    await swCtrl.activate(V2);

    // `/api/*` requests return null (never intercepted or stored in CacheStorage).
    assert.equal(swCtrl.handleFetch(new Request(`${ORIGIN}/api/tasks`), 'tab-v1'), null);
    assert.equal(swCtrl.handleFetch(new Request(`${ORIGIN}/api/blobs/${stagedBlobId}`), 'tab-v1'), null);
    for (const [cacheKey, entries] of memSw.raw) {
      for (const reqUrl of entries.keys()) {
        assert.equal(
          new URL(reqUrl).pathname.startsWith('/api/'),
          false,
          `SW cache ${cacheKey} must store 0 /api/* entries, found ${reqUrl}`,
        );
      }
    }

    // Even after v2 is activated and v1 assets vanish from origin, tab-v1 serves pinned v1 chunks from
    // `imp-sw-v2:inst-a:ver:<V1>` (0 mixed-version skew); an uncached/evicted v1 lazy chunk triggers VERSION_MISS.
    assetTable.delete(`${ORIGIN}/plugin-assets/workbench/${V1}/ui/dist/lazy.js`);
    const pinnedHit = await swCtrl.handleFetch(
      new Request(`${ORIGIN}/plugin-assets/workbench/${V1}/ui/dist/lazy.js`),
      'tab-v1',
    );
    assert.equal(await pinnedHit?.text(), 'export const L = 1;');
    assert.equal(versionMisses.length, 0);
    const evictedHit = await swCtrl.handleFetch(
      new Request(`${ORIGIN}/plugin-assets/workbench/${V1}/ui/dist/evicted.js`),
      'tab-v1',
    );
    assert.equal(evictedHit?.status, 404, 'evicted pinned v1 lazy chunk returns 404 and notifies VERSION_MISS');
    assert.deepEqual(versionMisses, [{ clientId: 'tab-v1', ver: V1 }]);
    const mkNavReq = (url: string): Request => {
      const req = new Request(url);
      Object.defineProperty(req, 'mode', { value: 'navigate' });
      return req;
    };
    // A newly navigated tab-v2 receives v2 chunks cleanly while tab-v1 stayed pinned to v1
    // (cancelling the unused navigationPreload promise on cached shell hit).
    const navHit = await swCtrl.handleFetch(
      mkNavReq(`${ORIGIN}/`),
      '',
      'tab-v2',
      Promise.resolve(new Response('unused-preload', { status: 200 })),
    );
    assert.equal(await navHit?.text(), '<html>shell</html>');
    const v2Hit = await swCtrl.handleFetch(
      new Request(`${ORIGIN}/plugin-assets/workbench/${V2}/ui/dist/lazy.js`),
      'tab-v2',
    );
    assert.equal(await v2Hit?.text(), 'export const L = 2;');

    // 401 `authExpired()` drops `ver:*` in <= 100 ms and bypasses SW interception (`null`), while
    // an uncached navigate after `clearCaches()` consumes a 401 `navigationPreload` response verbatim.
    const authT0 = performance.now();
    await swCtrl.authExpired();
    assert.ok(performance.now() - authT0 <= WIPE_BUDGET_MS, 'SW authExpired exceeded 100 ms');
    assert.equal(memSw.raw.has(swMod.versionCacheName(V1, 'inst-a')), false);
    assert.equal(memSw.raw.has(swMod.versionCacheName(V2, 'inst-a')), false);
    assert.equal(
      swCtrl.handleFetch(
        mkNavReq(`${ORIGIN}/`),
        '',
        'tab-v2',
        Promise.resolve(new Response('login required', { status: 401 })),
      ),
      null,
      'authExpired SW must bypass interception so stale shell is never served',
    );
    await swCtrl.clearCaches();
    const nav401 = await swCtrl.handleFetch(
      mkNavReq(`${ORIGIN}/`),
      '',
      'tab-v2',
      Promise.resolve(new Response('login required', { status: 401 })),
    );
    assert.equal(nav401?.status, 401);

    // Sign-out + cross-tab wipe: <= 100 ms across IDB + storage + SW, leaving sibling `inst-b` intact.
    ls.setItem('imp.wb.v2:inst-a:session', '{"principalHash":"ph-alice"}');
    ls.setItem('imp.wb.v2:inst-b:session', '{"principalHash":"ph-alice"}');
    const crossTabEvents: Array<string | null> = [];
    const unsubPurge = idbMod.onCrossTabPurge((target) => {
      crossTabEvents.push(target && typeof target === 'object' ? target.instanceId : target);
    });
    try {
      const wipeT0 = performance.now();
      await Promise.all([
        swCtrl.purgeAuth(),
        idbMod.purgeInstance('inst-a', { indexedDB: fake.factory, localStorage: ls, sessionStorage: ss }),
      ]);
      const wipeMs = performance.now() - wipeT0;
      assert.ok(wipeMs <= WIPE_BUDGET_MS, `sign-out wipe ${wipeMs.toFixed(2)}ms > ${WIPE_BUDGET_MS}ms`);
    } finally {
      unsubPurge();
      sAlice.close();
      sBob.close();
      sAlt.close();
      sSib.close();
    }
    assert.deepEqual(crossTabEvents, ['inst-a']);
    assert.equal(fake.dbs.has(dbAliceMain), false);
    assert.equal(ls.getItem('imp.wb.v2:inst-a:session'), null);
    assert.equal(fake.dbs.has(dbSiblingInst), true, 'sibling instance IDB preserved');
    assert.equal(ls.getItem('imp.wb.v2:inst-b:session') !== null, true, 'sibling instance localStorage preserved');
    assert.deepEqual([...memSw.raw.keys()], [sibCacheName], 'only sibling instance SW cache remains');
  });

  it('3. enforces HTTP/2, auth-fenced bfcache GET / ETag/304, viewer-scoped private ETag/304 + Vary: Cookie, and clean optional-plugin-disabled omission on real server', async (t) => {
    const impBin = resolveImpBinary();
    if (!impBin) {
      if (REQUIRE_CDP) assert.fail('IMP_BIN (or target/debug/imp) required under IMP_REQUIRE_CDP=1');
      t.skip('prebuilt imp binary unavailable');
      return;
    }

    // 3a. Multi-viewer trusted-proxy + auth-token server: HTTP/2, stateless bfcache GET /,
    //     and auth-fenced viewer-scoped private ETags on Direct-Store `/stores/default/api/v1/*`.
    const authToken = 's9-viewer-etag-secret-token';
    const srv = await startProxiedImpServer(
      impBin,
      [
        '[ui]',
        'developer_mode = true',
        'user_name = "alice"',
        'hot_reload = false',
        'trusted_proxies = ["127.0.0.1/32"]',
        '[store.http]',
        'trusted_proxies = ["127.0.0.1/32"]',
        '[store.http.auth.proxy]',
        'enabled = true',
        'header = "x-auth-request-email"',
        'allowed_domains = ["example.com"]',
        '[plugins.flywheel]',
        'enabled = true',
        '',
      ].join('\n'),
      ['--no-hot-reload'],
      { IMP_UI_TOKEN: authToken },
      // External proxy SSO fails closed for unlisted principals, and IMP_UI_TOKEN
      // binds to human:owner on a shared (S > 1) store, so roster all three.
      ['human:owner', 'human:alice', 'human:bob'],
    );
    try {
      const aliceHdrs = { 'x-auth-request-email': 'alice@example.com' };
      const bobHdrs = { 'x-auth-request-email': 'bob@example.com' };
      const bearerHdrs = { authorization: `Bearer ${authToken}` };
      const postBaseHdrs = { origin: srv.upstreamUrl, 'content-type': 'application/json', accept: 'application/json' };

      // StaticUiHost serves a public stateless shell on GET / (`no-cache`, bfcache-eligible,
      // never `no-store`) with weak ETag/304 and zero secret/auth-token leakage, while fencing
      // all Direct-Store auth/data routes at `/stores/default/api/*` with 401.
      const rootRes = await fetch(`${srv.upstreamUrl}/`);
      const rootHtml = await rootRes.text();
      assert.equal(rootRes.status, 200);
      assert.equal(rootHtml.includes(authToken), false, 'GET / must never embed auth token');
      const rootCc = rootRes.headers.get('cache-control') ?? '';
      assert.equal(rootCc, 'no-cache', `GET / must be bfcache-eligible no-cache (got ${rootCc})`);
      assert.equal(rootCc.includes('no-store'), false, 'GET / must not set no-store');
      const rootEtag = rootRes.headers.get('etag') ?? '';
      assert.ok(rootEtag.startsWith('W/"'), `GET / missing weak ETag (${rootEtag})`);

      const root304 = await fetch(`${srv.upstreamUrl}/`, {
        headers: { 'if-none-match': rootEtag },
      });
      assert.equal(root304.status, 304, 'If-None-Match on GET / must return 304');
      assert.equal(root304.headers.get('cache-control'), 'no-cache');

      // Static plugin manifest also returns weak ETag + 304 with `no-cache`.
      const mvpRes = await fetch(`${srv.upstreamUrl}/api/mvp/plugins`);
      await mvpRes.arrayBuffer();
      assert.equal(mvpRes.status, 200, '/api/mvp/plugins initial GET');
      assert.equal(mvpRes.headers.get('cache-control'), 'no-cache');
      const mvpEtag = mvpRes.headers.get('etag') ?? '';
      assert.ok(mvpEtag.startsWith('W/"'), `/api/mvp/plugins missing weak ETag (${mvpEtag})`);
      const mvp304 = await fetch(`${srv.upstreamUrl}/api/mvp/plugins`, {
        headers: { 'if-none-match': mvpEtag },
      });
      await mvp304.arrayBuffer();
      assert.equal(mvp304.status, 304, '/api/mvp/plugins repeat If-None-Match must return 304');

      // Unauthenticated Direct-Store auth/status and retired legacy BFF routes fail closed.
      const unauthStatus = await fetch(`${srv.upstreamUrl}/stores/default/api/auth/status`);
      await unauthStatus.text();
      assert.equal(unauthStatus.status, 401, 'unauthenticated /stores/default/api/auth/status must return 401');
      const aliceStatus = (await (await fetch(`${srv.upstreamUrl}/stores/default/api/auth/status`, { headers: aliceHdrs })).json()) as { principal?: string };
      const bobStatus = (await (await fetch(`${srv.upstreamUrl}/stores/default/api/auth/status`, { headers: bobHdrs })).json()) as { principal?: string };
      assert.equal(aliceStatus.principal, 'human:alice');
      assert.equal(bobStatus.principal, 'human:bob');
      for (const retired of ['/api/settings', '/api/feed', '/api/tasks', '/api/inbox']) {
        const rr = await fetch(`${srv.upstreamUrl}${retired}`, { headers: bearerHdrs });
        await rr.arrayBuffer();
        assert.equal(rr.status, 404, `retired BFF route ${retired} must return 404`);
      }

      // HTTP/2 (h2c prior-knowledge) serves conditional 304 cleanly over a single multiplexed connection.
      const h2Status = await new Promise<number>((res, rej) => {
        const client = http2.connect(srv.upstreamUrl);
        client.once('error', rej);
        const req = client.request({
          ':method': 'GET',
          ':path': '/',
          'if-none-match': rootEtag,
        });
        req.on('response', (hdrs) => {
          req.resume();
          req.on('end', () => {
            client.destroy();
            res(Number(hdrs[':status'] ?? 0));
          });
        });
        req.once('error', (e) => { client.destroy(); rej(e); });
        req.end();
      });
      assert.equal(h2Status, 304);

      // Viewer-scoped private weak ETag + 304 + `Vary: Cookie, Authorization` across Direct-Store
      // data endpoints; zero unauthenticated or cross-principal/credential 304.
      const probes: ReadonlyArray<{ label: string; endpoint: string; body: unknown }> = [
        { label: 'settings', endpoint: 'read', body: { op: 'read', read: { Node: { id: 'policy:store.settings' } } } },
        { label: 'channels', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['user_channel'], limit: 25 } } } },
        { label: 'feed', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['message', 'channel:main'], limit: 25 } } } },
        { label: 'tasks', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['task'], limit: 25 } } } },
        { label: 'inbox', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['inbox', 'status:pending'], limit: 25 } } } },
        { label: 'agents', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['actor'], limit: 25 } } } },
        { label: 'flywheel', endpoint: 'read', body: { op: 'read', read: { Nodes: { tags: ['flywheel_binding'], limit: 25 } } } },
        { label: 'query:tasks', endpoint: 'query', body: { op: 'tagged_page', query: { tag: 'task', limit: 25 } } },
        { label: 'table_revs', endpoint: 'table_revs', body: { tables: ['ui_read_markers'] } },
      ];
      for (const probe of probes) {
        const url = storeV1Url(srv.upstreamUrl, probe.endpoint);
        const body = JSON.stringify(probe.body);

        const rUnauth = await fetch(url, { method: 'POST', headers: postBaseHdrs, body });
        await rUnauth.arrayBuffer();
        assert.equal(rUnauth.status, 401, `${probe.label} unauthenticated must return 401`);

        const r1 = await fetch(url, { method: 'POST', headers: { ...postBaseHdrs, ...aliceHdrs }, body });
        const r1Text = await r1.text();
        assert.equal(r1.status, 200, `${probe.label} initial POST: ${r1Text}`);
        const cc = r1.headers.get('cache-control') ?? '';
        const vary = r1.headers.get('vary') ?? '';
        const etag = r1.headers.get('etag') ?? '';
        assert.ok(cc.includes('private') && !cc.includes('public'), `${probe.label} Cache-Control must be private: ${cc}`);
        assert.ok(hasVaryToken(vary, 'Cookie'), `${probe.label} missing Vary: Cookie (${vary})`);
        assert.ok(hasVaryToken(vary, 'Authorization'), `${probe.label} missing Vary: Authorization (${vary})`);
        assert.ok(etag.startsWith('W/"'), `${probe.label} missing weak ETag (${etag})`);

        const r304 = await fetch(url, {
          method: 'POST',
          headers: { ...postBaseHdrs, ...aliceHdrs, 'if-none-match': etag },
          body,
        });
        await r304.arrayBuffer();
        assert.equal(r304.status, 304, `${probe.label} repeat If-None-Match must return 304`);

        const rUnauthEtag = await fetch(url, {
          method: 'POST',
          headers: { ...postBaseHdrs, 'if-none-match': etag },
          body,
        });
        await rUnauthEtag.arrayBuffer();
        assert.equal(rUnauthEtag.status, 401, `${probe.label} unauthenticated with prior ETag must fail closed with 401`);

        const rBob = await fetch(url, {
          method: 'POST',
          headers: { ...postBaseHdrs, ...bobHdrs, 'if-none-match': etag },
          body,
        });
        await rBob.arrayBuffer();
        assert.equal(rBob.status, 200, `${probe.label} Alice ETag must never 304 for Bob`);
        assert.notEqual(rBob.headers.get('etag'), etag, `${probe.label} viewer ETag must differ between Alice and Bob`);

        const rBearer = await fetch(url, {
          method: 'POST',
          headers: { ...postBaseHdrs, ...bearerHdrs, 'if-none-match': etag },
          body,
        });
        await rBearer.arrayBuffer();
        assert.equal(rBearer.status, 200, `${probe.label} proxy-viewer ETag must not 304 for Bearer credential`);
        assert.notEqual(rBearer.headers.get('etag'), etag, `${probe.label} viewer ETag must differ between Alice and Bearer`);
      }
    } finally {
      await srv.close();
    }

    // 3b. Clean optional-plugin-disabled omission (`flywheel`, `models`, `diff`, `views` all disabled).
    const minSrv = await startProxiedImpServer(
      impBin,
      [
        '[ui]',
        'user_name = "tester"',
        'hot_reload = false',
        '[flywheel]',
        'enabled = false',
        '[plugins.flywheel]',
        'enabled = false',
        '[plugins.models]',
        'enabled = false',
        '[plugins.gemini]',
        'enabled = false',
        '[plugins.quota_guard]',
        'enabled = false',
        '[plugins.diff]',
        'enabled = false',
        '[plugins.views]',
        'enabled = false',
        '',
      ].join('\n'),
    );
    try {
      const mvp = (await (await fetch(`${minSrv.upstreamUrl}/api/mvp/plugins`)).json()) as {
        enabled: Array<{ name: string }>;
        disabled: string[];
      };
      const enabledNames = mvp.enabled.map((p) => p.name);
      for (const off of ['flywheel', 'models', 'diff', 'views']) {
        assert.equal(enabledNames.includes(off), false, `disabled plugin ${off} leaked into enabled[]`);
      }
      const html = await (await fetch(`${minSrv.upstreamUrl}/`)).text();
      for (const off of ['flywheel', 'models', 'diff', 'views']) {
        assert.equal(
          html.includes(`/plugin-assets/${off}/`),
          false,
          `disabled plugin ${off} leaked into GET / preloads/styles`,
        );
      }

      const chromeBin = findChromeBin();
      if (chromeBin) {
        const chr = await launchChrome(chromeBin, 'imp-s9-min-chr-');
        try {
          const errors: string[] = [];
          chr.cdp.on('Runtime.exceptionThrown', (p) => errors.push(JSON.stringify(p['exceptionDetails'])));
          await Promise.all([chr.cdp.send('Page.enable'), chr.cdp.send('Runtime.enable')]);
          minSrv.log.length = 0;
          await chr.cdp.send('Page.navigate', { url: `${minSrv.proxyUrl}/` });
          await waitUntil(
            () => evalJs<boolean>(chr.cdp, `Boolean(window.__impWorkbench?.pluginsSettled?.peek())`),
            'minimal workbench settled',
          );
          await sleep(250);
          assert.deepEqual(errors, [], '0 runtime errors with optional plugins disabled');
          const leakedReqs = minSrv.log
            .map((r) => r.url)
            .filter((u) => /^\/(?:plugin-assets|api)\/(?:flywheel|models|quota|diff|views)\b/.test(u));
          assert.deepEqual(leakedReqs, [], `disabled optional plugins issued fetches: ${leakedReqs.join(', ')}`);
          assert.equal(countFullEdgeDumps(minSrv.log), 0);
        } finally {
          await chr.close();
        }
      }
    } finally {
      await minSrv.close();
    }
  });

  it('4. enforces warm 0-flash, 0 dup GETs, <= 2 boot/reconnect /api/read, active SW + navigationPreload + 0 /api/* cache, CLS <= 0.02, DOM <= 6,000, and <= 100 ms in-browser wipe on desktop & 4x-CPU mobile', async (t) => {
    const chromeBin = findChromeBin();
    const impBin = resolveImpBinary();
    if (!chromeBin || !impBin) {
      if (REQUIRE_CDP) assert.fail('headless Chrome and IMP_BIN required under IMP_REQUIRE_CDP=1');
      t.skip('headless Chrome or prebuilt imp binary unavailable');
      return;
    }

    const srv = await startProxiedImpServer(
      impBin,
      [
        '[ui]',
        'developer_mode = true',
        'user_name = "tester"',
        'hot_reload = false',
        'poll_ms = 250',
        '[flywheel]',
        'enabled = true',
        '[plugins.flywheel]',
        'enabled = true',
        '',
      ].join('\n'),
    );
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    try {
      // Seed realistic messages, a multi-reply thread, 2 channels, agents, and tasks.
      const now = Date.now();
      const ops: unknown[] = [];
      for (let i = 0; i < 30; i += 1) {
        ops.push({
          PutNode: {
            id: `msg-s9-${i}`,
            tags: ['message', 'channel:main'],
            body: {
              author: i % 2 === 0 ? 'human:tester' : 'agent:worker-1',
              body: `S9 instant-load verification message #${i}.`,
              channel: 'main',
              created_at: now - (90 - i) * 1_000,
            },
          },
        });
      }
      for (let i = 0; i < 8; i += 1) {
        ops.push({
          PutNode: {
            id: `msg-s9-reply-${i}`,
            tags: ['message', 'channel:main'],
            body: {
              author: i % 2 === 0 ? 'agent:worker-1' : 'human:tester',
              body: `S9 thread reply #${i} under msg-s9-20.`,
              channel: 'main',
              thread_id: 'msg-s9-20',
              reply_to: 'msg-s9-20',
              created_at: now - (30 - i) * 1_000,
            },
          },
        });
        ops.push({ PutEdge: { src: `msg-s9-reply-${i}`, dst: 'node:msg-s9-20', kind: 'replies_to' } });
      }
      for (let i = 0; i < 8; i += 1) {
        ops.push({
          PutNode: {
            id: `msg-s9-fw-${i}`,
            tags: ['message', 'channel:imp::flywheel'],
            body: {
              author: 'agent:lead',
              body: `S9 flywheel note #${i}.`,
              channel: 'imp::flywheel',
              created_at: now - (20 - i) * 1_000,
            },
          },
        });
      }
      for (let i = 1; i <= 4; i += 1) {
        ops.push({
          PutNode: {
            id: `agent:worker-${i}`,
            tags: ['actor', 'agent', 'role:worker', 'standing'],
            body: {
              id: `worker-${i}`,
              name: `worker-${i}`,
              role: 'worker',
              status: 'idle',
              heartbeat_ms: now,
              spec: { role: 'worker', model: 'demo' },
              meta: { status: 'idle', heartbeat_ms: now },
            },
          },
        });
      }
      await dsCommit(srv.upstreamUrl, ops, { clientOpId: 's9-cdp-seed-1' });

      const taskIds: string[] = [];
      for (let i = 1; i <= 12; i += 1) {
        const seeded = await dsSeedTask(srv.upstreamUrl, {
          title: `S9 task ${i}`,
          description: `S9 task ${i} description verifying zero-flash keep-alive detail and frame-0 SWR.`,
          status: i <= 3 ? 'needs_decision' : 'in_progress',
          priority: ((i - 1) % 3) + 1,
        });
        taskIds.push(seeded.id);
      }
      // Ensure ORM tables upfront and seed one silent read marker so fresh-store table creation
      // (`ui_read_markers`, `models`, `quota_profiles`, `quota_snapshots`) cannot bump `schema_version` mid-F5.
      await dsEnsureTables(srv.upstreamUrl, [
        MODELS_TABLE_SPEC,
        QUOTA_PROFILES_TABLE_SPEC,
        QUOTA_SNAPSHOTS_TABLE_SPEC,
      ]);
      const rmPrincipal = 'human:owner';
      const rmScope = 'channel:main';
      await dsCommit(
        srv.upstreamUrl,
        [{
          TablePut: {
            table: 'ui_read_markers',
            pk: { Text: `rm:${rmPrincipal.length}:${rmPrincipal}:${rmScope}` },
            values: {
              principal: { Text: rmPrincipal },
              scope_key: { Text: rmScope },
              last_read_seq: { Int: 0 },
            },
            silent: true,
          },
        }],
        { clientOpId: 's9-cdp-seed-rm' },
      );
      for (const warmEp of ['/', '/api/mvp/plugins', '/config.json', '/stores/default/api/hello']) {
        await (await fetch(`${srv.upstreamUrl}${warmEp}`)).arrayBuffer();
      }

      chr = await launchChrome(chromeBin, 'imp-s9-gate-chr-');
      const { cdp } = chr;
      const runtimeErrors: string[] = [];
      cdp.on('Runtime.exceptionThrown', (p) => runtimeErrors.push(JSON.stringify(p['exceptionDetails'])));
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
      });

      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          const isVis = (el) => {
            if (!el || el.hidden) return false;
            const st = getComputedStyle(el);
            if (st.display === 'none' || st.visibility === 'hidden' || Number(st.opacity) === 0) return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          };
          window.__s9Boot = {
            docId: Math.random().toString(36).slice(2),
            cls: 0,
            skelFrames: 0,
            emptyFrames: 0,
            clearFilterLeaks: 0,
            firstPaintLazy: null,
          };
          try {
            new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                if (!e.hadRecentInput) window.__s9Boot.cls += e.value || 0;
              }
            }).observe({ type: 'layout-shift', buffered: true });
          } catch {}
          const tick = () => {
            const chat = document.querySelector('#pane-chat');
            if (chat) {
              if (!window.__s9Boot.firstPaintLazy && document.querySelector('[data-surface="swarm.feed"]')) {
                const rn = performance.getEntriesByType('resource').map((r) => r.name);
                window.__s9Boot.firstPaintLazy = {
                  settings: rn.some((u) => /\\/workbench\\/[^/]+\\/ui\\/dist\\/settings\\.js$/.test(u)),
                  feedback: rn.some((u) => /\\/workbench\\/[^/]+\\/ui\\/dist\\/feedback\\.js$/.test(u)),
                };
              }
              if ([...chat.querySelectorAll('imp-skeleton')].some(isVis)) window.__s9Boot.skelFrames += 1;
              if ([...chat.querySelectorAll('imp-state-card')].some(isVis)) window.__s9Boot.emptyFrames += 1;
            }
            const ps = new URL(location.href).searchParams;
            const hasFilter = Boolean(ps.get('q') || ps.get('filter') || ps.get('status'));
            if (!hasFilter && [...document.querySelectorAll('button, imp-button')].some(
              (b) => /clear filter/i.test(b.textContent || '') && isVis(b),
            )) {
              window.__s9Boot.clearFilterLeaks += 1;
            }
            if (performance.now() < 4000) requestAnimationFrame(tick);
          };
          requestAnimationFrame(tick);
        })();`,
      });

      // Cold prime + wait for active `/sw.js`, `navigationPreload`, and IDB checkpoint + `boot_snapshot`.
      await cdp.send('Page.navigate', { url: `${srv.proxyUrl}/` });
      await waitUntil(
        () => evalJs<boolean>(
          cdp,
          `Boolean(window.__impWorkbench?.pluginsSettled?.peek() && document.querySelector('[data-surface="swarm.feed"] article.swarm-entry'))`,
        ),
        'cold prime feed + plugins settled',
      );
      await waitUntil(
        () => evalJs<boolean>(cdp, `Boolean(navigator.serviceWorker?.controller)`),
        'service worker controller active',
      );
      await waitUntil(
        () => evalJs<boolean>(cdp, `(async () => {
          const ks = await caches.keys();
          if (!ks.length || !ks.every((k) => k.includes(':ver:'))) return false;
          for (const k of ks) {
            const reqs = await (await caches.open(k)).keys();
            if (reqs.some((r) => new URL(r.url).pathname === '/shell.html')) return true;
          }
          return false;
        })()`),
        'service worker versioned precache populated',
      );
      assert.equal(countFullEdgeDumps(srv.log), 0, 'cold boot must issue 0 full-store Edges dumps');

      // Verify SW `navigationPreload`, `imp-sw-v2:<instanceId>:ver:<uiVersion>` naming, and 0 `/api/*` entries.
      const swAudit = await evalJs<{
        preloadEnabled: boolean;
        cacheKeys: string[];
        apiEntries: string[];
        assetCount: number;
        instanceId: string;
        uiVersion: string;
        idbNames: string[];
        lazySettingsLoaded: boolean;
        lazyFeedbackLoaded: boolean;
      }>(cdp, `(async () => {
        const reg = await navigator.serviceWorker.getRegistration();
        const preload = reg?.navigationPreload ? await reg.navigationPreload.getState() : null;
        const cacheKeys = await caches.keys();
        const apiEntries = [];
        let assetCount = 0;
        for (const k of cacheKeys) {
          const c = await caches.open(k);
          for (const req of await c.keys()) {
            assetCount += 1;
            const p = new URL(req.url).pathname;
            if (p.startsWith('/api/') || p.startsWith('/stores/')) apiEntries.push(p);
          }
        }
        const resNames = performance.getEntriesByType('resource').map((r) => r.name);
        const dbs = await indexedDB.databases();
        return {
          preloadEnabled: Boolean(preload?.enabled),
          cacheKeys,
          apiEntries,
          assetCount,
          instanceId: document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content')
            || window.__impWorkbench?.offlineCache?.partition?.instanceId
            || '',
          uiVersion: document.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content') || '',
          idbNames: dbs.map((d) => d.name || '').filter(Boolean),
          lazySettingsLoaded: window.__s9Boot?.firstPaintLazy
            ? window.__s9Boot.firstPaintLazy.settings
            : resNames.some((u) => /\\/workbench\\/[^/]+\\/ui\\/dist\\/settings\\.js$/.test(u)),
          lazyFeedbackLoaded: (window.__s9Boot?.firstPaintLazy?.feedback ?? false)
            || resNames.some((u) => /\\/workbench\\/[^/]+\\/ui\\/dist\\/feedback\\.js$/.test(u)),
        };
      })()`);
      assert.equal(swAudit.preloadEnabled, true, 'active /sw.js must enable navigationPreload');
      assert.deepEqual(swAudit.apiEntries, [], 'SW CacheStorage must hold 0 /api/* entries');
      assert.ok(swAudit.assetCount > 0 && swAudit.instanceId.length > 0 && swAudit.uiVersion.length > 0);
      assert.ok(
        swAudit.cacheKeys.every((k) => k.startsWith(`imp-sw-v2:${encodeURIComponent(swAudit.instanceId)}:ver:`)),
        `unexpected SW cache keys: ${JSON.stringify(swAudit.cacheKeys)}`,
      );
      assert.ok(
        swAudit.idbNames.some((n) => n.startsWith(`imp-ui-v2:${encodeURIComponent(swAudit.instanceId)}:`)),
        `expected partitioned imp-ui-v2 IDB: ${JSON.stringify(swAudit.idbNames)}`,
      );
      assert.equal(swAudit.lazySettingsLoaded, false, 'settings.js must stay lazy off cold chat boot');
      assert.equal(swAudit.lazyFeedbackLoaded, false, 'feedback.js must stay lazy off cold chat boot');

      // Allow initial lazy server-side table init / schema_version handshake on the fresh store to
      // settle, then wait until IDB `meta` and `boot_snapshot` match the steady-state schema_version
      // and live `lastSeq` (so a mid-boot schema bump cannot wipe the checkpoint right before F5).
      for (let i = 0; i < 30; i += 1) {
        const before = srv.log.length;
        await sleep(200);
        if (srv.log.length === before && i >= 3) break;
      }
      let lastIdbDiag = '';
      await waitUntil(async () => {
        const hello = (await (await fetch(`${srv.upstreamUrl}/stores/default/api/hello`)).json()) as {
          schema_version?: number;
        };
        const wantSv = hello.schema_version ?? 0;
        if (wantSv <= 0) {
          lastIdbDiag = `wantSv=${wantSv}`;
          return false;
        }
        await evalJs(cdp, `window.__impWorkbench?.state?.flushCheckpoint?.()`);
        const snap = await evalJs<{ ok: boolean; diag: string }>(cdp, `(async () => {
          const sync = window.__impWorkbench?.state?.sync?.peek();
          const names = (await indexedDB.databases()).map((d) => d.name).filter((n) => n && n.startsWith('imp-ui-v2:'));
          const details = [];
          let ok = false;
          for (const name of names) {
            const db = await new Promise((res, rej) => {
              const r = indexedDB.open(name); r.onsuccess = () => res(r.result); r.onerror = () => rej(r.error);
            });
            const meta = db.objectStoreNames.contains('meta') ? await new Promise((res) => {
              const r = db.transaction('meta').objectStore('meta').get('m');
              r.onsuccess = () => res(r.result?.v ?? null);
            }) : null;
            const count = db.objectStoreNames.contains('boot_snapshot') ? await new Promise((res) => {
              const r = db.transaction('boot_snapshot').objectStore('boot_snapshot').getAllKeys();
              r.onsuccess = () => res(r.result.length);
            }) : -1;
            db.close();
            details.push({ name, meta, count });
            if (sync && sync.phase === 'live' && sync.lastSeq > 0 && meta && meta.schemaVersion === ${wantSv} && meta.lastSeq >= sync.lastSeq && count > 0) {
              ok = true;
            }
          }
          return { ok, diag: JSON.stringify({ wantSv: ${wantSv}, sync, details }) };
        })()`);
        lastIdbDiag = snap.diag;
        return snap.ok;
      }, 'IDB meta + boot_snapshot committed at steady-state schema_version', 15_000, 150).catch((e: unknown) => {
        throw new Error(`${String(e)} (${lastIdbDiag})`);
      });

      // Warm F5 reload gate: 0 skeleton/empty/false-Clear-filter flashes, 0 dup GETs,
      // <= 2 /api/read, 0 full Edges, SW precache hits (> 0), and CLS <= 0.01 (<= 0.02 hard cap).
      const targetTaskId = taskIds[0]!;
      const prevDocId = await evalJs<string>(cdp, `window.__s9Boot.docId`);
      srv.log.length = 0;
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitUntil(
        () => evalJs<boolean>(
          cdp,
          `Boolean(window.__s9Boot?.docId && window.__s9Boot.docId !== ${JSON.stringify(prevDocId)} && window.__impWorkbench?.pluginsSettled?.peek() && document.querySelector('[data-surface="swarm.feed"] article.swarm-entry'))`,
        ),
        'warm F5 settled',
      );
      await sleep(300);
      const warmSnap = await evalJs<{
        cls: number;
        skelFrames: number;
        emptyFrames: number;
        clearFilterLeaks: number;
        swHits: number;
      }>(cdp, `(() => {
        const res = performance.getEntriesByType('resource');
        const nav = performance.getEntriesByType('navigation')[0];
        const swHits = res.filter((r) => r.workerStart > 0 && r.transferSize === 0).length
          + (nav && nav.workerStart > 0 && nav.transferSize === 0 ? 1 : 0);
        return { ...window.__s9Boot, swHits };
      })()`);
      const warmLog = [...srv.log];
      const warmReads = warmLog.filter((r) => isStoreReadUrl(r.url));
      const warmDupGets = findDuplicateApiGets(warmLog);
      assert.equal(countFullEdgeDumps(warmLog), 0, 'warm F5 must issue 0 full-store Edges dumps');
      assert.ok(
        warmReads.length <= MAX_BOOT_READS,
        `warm F5 /api/read ${warmReads.length} > ${MAX_BOOT_READS}: ${JSON.stringify(warmReads.map((r) => r.reqBody.slice(0, 160)))}`,
      );
      assert.deepEqual(warmDupGets, [], `warm F5 duplicate GETs: ${JSON.stringify(warmDupGets)}`);
      assert.equal(warmSnap.skelFrames, 0, 'warm F5 must render 0 skeleton flash frames');
      assert.equal(warmSnap.emptyFrames, 0, 'warm F5 must render 0 empty-state flash frames');
      assert.equal(warmSnap.clearFilterLeaks, 0, 'warm F5 must render 0 false Clear filter buttons');
      assert.ok(warmSnap.cls <= CLS_TARGET_CAP && warmSnap.cls <= CLS_HARD_CAP, `warm F5 CLS ${warmSnap.cls} > ${CLS_TARGET_CAP}`);
      assert.ok(warmSnap.swHits > 0, `expected warm F5 SW hits > 0, got ${warmSnap.swHits}`);

      // Prime all 7 surfaces in this document, then run a full warm tour on Desktop (1440x900) and
      // 4x-CPU Mobile (443x862) asserting 0 flashes, 0 false Clear filter, 0 dup GETs, CLS <= 0.02 (<= 0.01/step), DOM <= caps.
      const runWarmTour = async (label: string, width: number, height: number, mobile: boolean, cpu: number) => {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width, height, deviceScaleFactor: mobile ? 2 : 1, mobile,
        });
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
        // Prime each view once at current viewport so we measure purely warm switches across all 7 surfaces.
        await evalJs(cdp, `(async () => {
          const wb = window.__impWorkbench;
          const wait = async (fn, what) => {
            const dl = performance.now() + 15000;
            while (!fn() && performance.now() < dl) await new Promise((r) => setTimeout(r, 25));
            if (!fn()) throw new Error('warm-tour prime timed out: ' + what);
          };
          const hasLiveSkel = (root) => [...root.querySelectorAll('imp-skeleton')].some(
            (e) => !e.hidden && !e.closest('[hidden], [data-pane-inactive="true"]'),
          );
          wb.navigateView('chat');
          await wait(() => document.querySelector('[data-surface="swarm.feed"] article.swarm-entry'), 'chat');
          wb.openThread('msg-s9-20');
          await wait(() => document.querySelector('[data-surface="swarm.thread"] article.swarm-entry'), 'thread');
          wb.closeThread();
          wb.navigateView('tasks', { tab: 'pipeline' });
          await wait(() => {
            const tp = document.querySelector('#pane-tasks');
            return tp && tp.querySelector('[data-task-id]') && !hasLiveSkel(tp);
          }, 'tasks');
          wb.openDetail(${JSON.stringify(targetTaskId)});
          await wait(() => {
            const det = document.querySelector('#pane-tasks-detail');
            return det
              && det.querySelector('.imp-tasks-detail-title')
              && !det.querySelector('[data-seeded="true"], [aria-busy="true"]')
              && !hasLiveSkel(det);
          }, 'task-detail');
          await new Promise((r) => setTimeout(r, 80));
          wb.closeDetail();
          wb.navigateView('flywheel');
          await wait(() => {
            const fw = document.querySelector('#pane-flywheel, [data-wb-view="flywheel"]');
            return fw && !hasLiveSkel(fw) && fw.querySelector('[data-load-state="content"], .fw-root, .imp-fw');
          }, 'flywheel');
          wb.navigateView('agents');
          await wait(() => document.querySelector('[data-surface="swarm.agents"] [data-agent-id], [data-surface="swarm.agents"] [data-list-managed]'), 'agents');
          wb.navigateView('settings');
          await wait(() => document.querySelector('[data-setting-path], [data-widget="workbench.settings"]'), 'settings');
          wb.navigateView('chat');
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`);
        // Let in-flight priming SWR requests finish before throttling CPU and recording the warm tour.
        for (let i = 0; i < 30; i += 1) {
          const before = srv.log.length;
          await sleep(150);
          if (srv.log.length === before && i >= 1) break;
        }
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: cpu });

        srv.log.length = 0;
        const tourRes = await evalJs<{
          cls: number;
          maxStepCls: number;
          skelFlashes: string[];
          emptyFlashes: string[];
          clearFilterLeaks: string[];
          peakTotalDom: number;
          peakActiveDom: number;
          overflowPx: number;
        }>(cdp, `(async () => {
          const wb = window.__impWorkbench;
          const raf = () => new Promise((r) => requestAnimationFrame(r));
          const isVis = (el) => {
            if (!el || el.hidden || el.closest('[hidden], [data-pane-inactive="true"]')) return false;
            const st = getComputedStyle(el);
            if (st.display === 'none' || st.visibility === 'hidden' || Number(st.opacity) === 0) return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          };
          let cls = 0;
          let curStep = 'init';
          let allowPillF0 = false;
          let pillOpenY = null;
          let pillPreY = null;
          let pillPostY = null;
          const stepCls = Object.create(null);
          const stepSrc = [];
          const isPillChromeOnly = (e) => {
            const srcs = e.sources || [];
            if (!srcs.length) return false;
            return srcs.some((x) => x.node?.id === 'pane-bottombar')
              && srcs.every((x) => Boolean(x.node?.closest?.('#pane-bottombar, #pane-topbar')));
          };
          const recordShifts = (entries) => {
            for (const e of entries) {
              if (e.hadRecentInput) continue;
              // S6 (resolveOmniboxTargetPill) intentionally toggles the omnibox destination pill
              // ([data-part="target"], 44px coarse-pointer clear button) synchronously on
              // openDetail/closeDetail; real taps exempt that frame via hadRecentInput.
              // Exclude only that single synchronous chrome-only f0 frame; any content-pane
              // shift or post-f0 settle shift still counts against CLS_TARGET_CAP/CLS_HARD_CAP.
              if (allowPillF0 && isPillChromeOnly(e)) { allowPillF0 = false; continue; }
              const v = e.value || 0;
              cls += v;
              stepCls[curStep] = (stepCls[curStep] || 0) + v;
              if (v > 0.0005) stepSrc.push({ step: curStep, v: Number(v.toFixed(4)), s: (e.sources || []).map((x) => (x.node?.tagName || '?') + '#' + (x.node?.id || '') + '.' + String(x.node?.className || '').slice(0, 40) + ':' + Math.round(x.previousRect?.y ?? 0) + '->' + Math.round(x.currentRect?.y ?? 0) + ',' + Math.round(x.previousRect?.x ?? 0) + '->' + Math.round(x.currentRect?.x ?? 0)) });
            }
          };
          const po = new PerformanceObserver((list) => recordShifts(list.getEntries()));
          po.observe({ type: 'layout-shift' });

          const skelFlashes = [];
          const emptyFlashes = [];
          const clearFilterLeaks = [];
          let peakTotalDom = 0;
          let peakActiveDom = 0;
          let overflowPx = 0;

          const audit = (step, scopeSel, checkEmptyCards) => {
            const scope = document.querySelector(scopeSel) || document.body;
            if ([...scope.querySelectorAll('imp-skeleton')].some(isVis)) skelFlashes.push(step);
            if (checkEmptyCards && [...scope.querySelectorAll('imp-state-card')].some(isVis)) {
              emptyFlashes.push(step);
            }
            if ([...scope.querySelectorAll('button, imp-button')].some(
              (b) => /clear filter/i.test(b.textContent || '') && isVis(b),
            )) {
              clearFilterLeaks.push(step);
            }
            const all = document.getElementsByTagName('*');
            if (all.length > peakTotalDom) peakTotalDom = all.length;
            let active = 0;
            for (let i = 0; i < all.length; i++) {
              if (!all[i].closest('[hidden], [data-pane-inactive="true"]')) active += 1;
            }
            if (active > peakActiveDom) peakActiveDom = active;
            const ov = Math.max(0, Math.round(document.documentElement.scrollWidth - window.innerWidth));
            if (ov > overflowPx) overflowPx = ov;
          };

          const steps = [
            ['thread', () => wb.openThread('msg-s9-20'), '[data-surface="swarm.thread"]', true],
            ['chat-close-thread', () => wb.closeThread(), '[data-surface="swarm.feed"]', true],
            ['tasks', () => wb.navigateView('tasks', { tab: 'pipeline' }), '#pane-tasks', true],
            ['task-detail', () => wb.openDetail(${JSON.stringify(targetTaskId)}), '#pane-tasks-detail', true],
            ['tasks-close-detail', () => wb.closeDetail(), '#pane-tasks', true],
            ['flywheel', () => wb.navigateView('flywheel'), '[data-widget="workbench.shell"]', false],
            ['agents', () => wb.navigateView('agents'), '[data-surface="swarm.agents"]', true],
            ['settings', () => wb.navigateView('settings'), '[data-widget="workbench.settings"]', true],
            ['chat', () => wb.navigateView('chat'), '[data-surface="swarm.feed"]', true],
          ];
          const pillVis = () => {
            const t = document.querySelector('#workbench-omnibox [data-part="target"]');
            return Boolean(t && !t.hidden);
          };
          const botY = () => Math.round(document.getElementById('pane-bottombar')?.getBoundingClientRect().top ?? 0);
          for (const [name, go, sel, chkEmpty] of steps) {
            recordShifts(po.takeRecords());
            curStep = name;
            const pb = pillVis();
            if (name === 'task-detail') pillPreY = botY();
            go();
            const isPillStep = name === 'task-detail' || name === 'tasks-close-detail';
            const pillToggledF0 = isPillStep && pb !== pillVis();
            allowPillF0 = pillToggledF0;
            audit(name + ':f0', sel, chkEmpty);
            await raf();
            if (isPillStep && !pillToggledF0 && pb !== pillVis()) {
              allowPillF0 = true;
            }
            audit(name + ':f1', sel, chkEmpty);
            if (name === 'task-detail') pillOpenY = botY();
            if (name === 'tasks-close-detail') pillPostY = botY();
          }
          await raf();
          recordShifts(po.takeRecords());
          po.disconnect();
          const maxStepCls = Math.max(0, ...Object.values(stepCls));
          return {
            cls: Number(cls.toFixed(4)),
            maxStepCls: Number(maxStepCls.toFixed(4)),
            stepSrc,
            pillPreY,
            pillOpenY,
            pillPostY,
            skelFlashes,
            emptyFlashes,
            clearFilterLeaks,
            peakTotalDom,
            peakActiveDom,
            overflowPx,
          };
        })()`);
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });

        assert.equal(countFullEdgeDumps(srv.log), 0, `${label}: 0 full-store Edges dumps across flash tour`);
        // Distinct surfaces visited in one tour may each perform one SWR revalidation (e.g. `agents` and
        // `settings` both read `/api/models/catalog`; `tasks` and `tasks-close-detail` visit Tasks twice),
        // while every single warm transition must issue 0 duplicate GETs and 0 full-store Edges dumps.
        const perTransitionDups: Array<{ step: string; dups: Array<[string, number]> }> = [];
        let transitionFullEdges = 0;
        for (const [step, expr] of [
          ['thread', `window.__impWorkbench.openThread('msg-s9-20')`],
          ['close-thread', `window.__impWorkbench.closeThread()`],
          ['tasks', `window.__impWorkbench.navigateView('tasks', { tab: 'pipeline' })`],
          ['task-detail', `window.__impWorkbench.openDetail(${JSON.stringify(targetTaskId)})`],
          ['close-detail', `window.__impWorkbench.closeDetail()`],
          ['flywheel', `window.__impWorkbench.navigateView('flywheel')`],
          ['agents', `window.__impWorkbench.navigateView('agents')`],
          ['settings', `window.__impWorkbench.navigateView('settings')`],
          ['chat', `window.__impWorkbench.navigateView('chat')`],
        ] as const) {
          srv.log.length = 0;
          await evalJs(cdp, `(() => { ${expr}; return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); })()`);
          transitionFullEdges += countFullEdgeDumps(srv.log);
          const dups = findDuplicateApiGets(srv.log);
          if (dups.length > 0) perTransitionDups.push({ step, dups });
        }
        assert.equal(transitionFullEdges, 0, `${label}: 0 full-store Edges dumps`);
        assert.deepEqual(
          perTransitionDups,
          [],
          `${label}: 0 duplicate GETs on every warm transition (${JSON.stringify(perTransitionDups)})`,
        );
        assert.deepEqual(tourRes.skelFlashes, [], `${label}: 0 warm skeleton flashes across all 7 surfaces`);
        assert.deepEqual(tourRes.emptyFlashes, [], `${label}: 0 warm empty-state flashes across populated surfaces`);
        assert.deepEqual(tourRes.clearFilterLeaks, [], `${label}: 0 false Clear filter buttons across all 7 surfaces`);
        // Programmatic `wb.navigateView` skips the browser's 500 ms `hadRecentInput` window, so
        // per-view topbar button toggles accumulate across all 9 steps: enforce the <= 0.01 target
        // per transition and the <= 0.02 hard cap cumulatively across the full 9-step warm tour.
        assert.equal(
          (tourRes as { pillPostY?: number | null }).pillPostY,
          (tourRes as { pillPreY?: number | null }).pillPreY,
          `${label}: closing task-detail must symmetrically restore #pane-bottombar top`,
        );
        assert.ok(tourRes.cls <= CLS_HARD_CAP, `${label}: warm tour CLS ${tourRes.cls} > ${CLS_HARD_CAP} (${JSON.stringify((tourRes as { stepSrc?: unknown }).stepSrc)})`);
        assert.ok(
          tourRes.maxStepCls <= CLS_TARGET_CAP,
          `${label}: warm tour max per-step CLS ${tourRes.maxStepCls} > ${CLS_TARGET_CAP} (${JSON.stringify((tourRes as { stepSrc?: unknown }).stepSrc)})`,
        );
        assert.ok(tourRes.peakTotalDom <= DOM_HARD_CAP, `${label}: total DOM ${tourRes.peakTotalDom} > ${DOM_HARD_CAP}`);
        const domTarget = mobile ? DOM_MOBILE_TARGET : DOM_DESKTOP_TARGET;
        assert.ok(tourRes.peakActiveDom <= domTarget, `${label}: active DOM ${tourRes.peakActiveDom} > ${domTarget}`);
        assert.equal(tourRes.overflowPx, 0, `${label}: 0px horizontal overflow`);
        return tourRes;
      };

      const deskTour = await runWarmTour('desktop-1440x900', 1440, 900, false, 1);
      const mobTour = await runWarmTour('mobile-443x862-4x', 443, 862, true, 4);

      // SSE reconnect gate: force-drop active `/api/events` stream -> reconnects with <= 2 `/api/read`,
      // 0 full-store Edges dumps, and 0 duplicate GETs, with existing Chat DOM preserved untouched.
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
      });
      // Let trailing mobile-tour SWR requests and any post-tour SharedWorker SSE
      // re-subscription settle to a steady live stream before isolating reconnect.
      await waitUntil(() => srv.activeSse.size >= 1, 'active /api/events SSE stream before reconnect test');
      await waitUntil(
        () => evalJs<boolean>(cdp, `window.__impWorkbench?.state?.sync?.peek()?.phase === 'live'`),
        'state.sync live before reconnect test',
      );
      for (let i = 0; i < 30; i += 1) {
        const before = srv.log.length;
        await sleep(150);
        if (srv.log.length === before && srv.activeSse.size >= 1 && i >= 1) break;
      }
      await waitUntil(() => srv.activeSse.size >= 1, 'active /api/events SSE stream before reconnect drop');
      srv.log.length = 0;
      for (const sseRes of [...srv.activeSse]) {
        srv.activeSse.delete(sseRes);
        sseRes.destroy();
      }
      await waitUntil(() => srv.activeSse.size >= 1, 'SSE stream reconnected');
      await waitUntil(
        () => evalJs<boolean>(cdp, `window.__impWorkbench?.state?.sync?.peek()?.phase === 'live'`),
        'state.sync live after reconnect',
      );
      await sleep(300);
      const reconnReads = srv.log.filter((r) => isStoreReadUrl(r.url));
      const reconnDups = findDuplicateApiGets(srv.log);
      assert.equal(countFullEdgeDumps(srv.log), 0, 'SSE reconnect must issue 0 full-store Edges dumps');
      assert.ok(
        reconnReads.length <= MAX_RECONNECT_READS,
        `SSE reconnect /api/read ${reconnReads.length} > ${MAX_RECONNECT_READS}`,
      );
      assert.deepEqual(reconnDups, [], `SSE reconnect duplicate GETs: ${JSON.stringify(reconnDups)}`);

      // Real in-browser L1 3-tuple partitioning + sign-out / BroadcastChannel wipe across L1 + IDB + SW in <= 100 ms.
      const wipeReceipt = await evalJs<{
        l1Before: boolean;
        l1CrossLeak: boolean;
        l1AfterSync: boolean;
        lsAfter: boolean;
        bcNotified: boolean;
        wipeMs: number;
        signOutMs: number;
        swCachesAfter: string[];
        idbAfter: string[];
      }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const oc = wb.offlineCache;
        const inst = document.querySelector('meta[name="imp-instance-id"]')?.getAttribute('content') || oc.partition.instanceId;
        const swPfx = 'imp-sw-v2:' + encodeURIComponent(inst) + ':';
        const idbPfx = 'imp-ui-v2:' + encodeURIComponent(inst) + ':';
        let bcNotified = false;
        let resolveBc = null;
        const bcReady = new Promise((r) => { resolveBc = r; });
        const bc = new BroadcastChannel('imp-ui-v2:purge');
        bc.onmessage = (ev) => {
          const d = ev.data;
          if (d === null || (d && typeof d === 'object' && d.instanceId === inst)) {
            bcNotified = true;
            resolveBc?.();
          }
        };
        const probeKey = 'snap:s9_probe';
        await oc.putPage({ key: probeKey, scopeKey: probeKey, kind: 'snap', payload: { ok: true } });
        const part = oc.partition;
        const l1CrossLeak = Boolean(
          oc.peekPage(probeKey, { instanceId: 'other-inst' })
          || oc.peekPage(probeKey, { principalHash: 'other-principal' })
          || oc.peekPage(probeKey, { storeId: 'other-store' }),
        );
        const bcKey = 'imp.wb.v2:' + inst + ':s9_probe';
        localStorage.setItem(bcKey, 'must-wipe');
        const l1Before = Boolean(oc.peekPage(probeKey, part))
          && localStorage.getItem(bcKey) === 'must-wipe'
          && (await caches.keys()).some((k) => k.startsWith(swPfx))
          && (await indexedDB.databases()).some((d) => (d.name || '').startsWith(idbPfx));
        await new Promise((r) => setTimeout(r, 25));
        const t0 = performance.now();
        let done = false;
        const signOutP = wb.signOut({ navigate: false }).finally(() => { done = true; resolveBc?.(); });
        const l1AfterSync = oc.peekPage(probeKey, part) !== null;
        // Measure local L1 + Web Storage + SW CacheStorage + IDB wipe independently of the
        // trailing POST /api/auth/logout HTTP round-trip, then still await full signOut().
        const localWipeP = (async () => {
          await bcReady;
          while (!done) {
            if (localStorage.getItem(bcKey) === null) {
              const [sw, dbs] = await Promise.all([caches.keys(), indexedDB.databases()]);
              if (!sw.some((k) => k.startsWith(swPfx)) && !dbs.some((d) => (d.name || '').startsWith(idbPfx))) {
                return performance.now() - t0;
              }
            }
            await new Promise((r) => setTimeout(r, 4));
          }
          return null;
        })();
        const [, observedLocalMs] = await Promise.all([signOutP, localWipeP]);
        const signOutMs = Number((performance.now() - t0).toFixed(2));
        const wipeMs = Number((observedLocalMs ?? signOutMs).toFixed(2));
        const lsAfter = localStorage.getItem(bcKey) !== null;
        for (let i = 0; i < 10 && !bcNotified; i++) await new Promise((r) => setTimeout(r, 10));
        bc.close();
        const swCachesAfter = (await caches.keys()).filter((k) => k.startsWith(swPfx));
        const idbAfter = (await indexedDB.databases())
          .map((d) => d.name || '')
          .filter((n) => n.startsWith(idbPfx));
        return { l1Before, l1CrossLeak, l1AfterSync, lsAfter, bcNotified, wipeMs, signOutMs, swCachesAfter, idbAfter };
      })()`);
      assert.equal(wipeReceipt.l1Before, true);
      assert.equal(wipeReceipt.l1CrossLeak, false, 'L1 peekPage must isolate (instanceId, principalHash, storeId)');
      assert.equal(wipeReceipt.l1AfterSync, false, 'signOut must clear L1 peekPage synchronously');
      assert.equal(wipeReceipt.lsAfter, false, 'signOut must wipe instance-scoped localStorage');
      assert.equal(wipeReceipt.bcNotified, true, 'signOut must broadcast cross-tab imp-ui-v2:purge');
      assert.ok(wipeReceipt.wipeMs <= WIPE_BUDGET_MS, `in-browser signOut wipe ${wipeReceipt.wipeMs}ms > ${WIPE_BUDGET_MS}ms`);
      assert.deepEqual(wipeReceipt.swCachesAfter, [], 'signOut must wipe all instance SW caches');
      assert.deepEqual(wipeReceipt.idbAfter, [], 'signOut must wipe all instance IDB partitions');
      assert.deepEqual(runtimeErrors, [], `unexpected runtime errors: ${runtimeErrors.join('\n')}`);

      t.diagnostic(
        `[S9_CDP_GATE_RECEIPT] ${JSON.stringify({
          warmF5: { ...warmSnap, reads: warmReads.length, dupGets: warmDupGets.length },
          deskTour: { cls: deskTour.cls, maxStepCls: deskTour.maxStepCls, totalDom: deskTour.peakTotalDom, activeDom: deskTour.peakActiveDom },
          mobTour: { cls: mobTour.cls, maxStepCls: mobTour.maxStepCls, totalDom: mobTour.peakTotalDom, activeDom: mobTour.peakActiveDom },
          reconnect: { reads: reconnReads.length, dupGets: reconnDups.length },
          wipeMs: wipeReceipt.wipeMs,
          signOutMs: wipeReceipt.signOutMs,
        })}`,
      );
    } finally {
      try {
        if (chr) await chr.close();
      } finally {
        await srv.close();
      }
    }
  });

  it('5. enforces 4-way cold/empty/filtered-empty/cached UI distinction and Ring 2/3 <imp-frame> isolation on real server', async (t) => {
    const chromeBin = findChromeBin();
    const impBin = resolveImpBinary();
    if (!chromeBin || !impBin) {
      if (REQUIRE_CDP) assert.fail('headless Chrome and IMP_BIN required under IMP_REQUIRE_CDP=1');
      t.skip('headless Chrome or prebuilt imp binary unavailable');
      return;
    }

    // Prepare isolated `ui_dir` (`[ui].frontend_dir`) holding Ring 2 `imp.frame@1` plugin
    // and tainted Ring 3b declarative plugin assets for `StaticUiHost`'s `mvp_plugins.json` contract.
    const extRoot = mkdtempSync(join(resolveTmpParent(), 'imp-s9-ring-'));
    const r2Sha = '0123456789abcdef';
    const r3bSha = 'fedcba9876543210';
    const r2Dir = join(extRoot, 'plugin-assets', 'r2_guest', r2Sha);
    const r3bDir = join(extRoot, 'plugin-assets', 'r3b_local', r3bSha);
    mkdirSync(join(r2Dir, 'ui/dist'), { recursive: true });
    mkdirSync(join(r3bDir, 'ui/dist'), { recursive: true });

    writeFileSync(
      join(r2Dir, 'ui/dist/index.js'),
      [
        'const bf = window.impFrame;',
        'await bf.ready;',
        'await bf.registerTools([{',
        '  name: "audit_isolation",',
        '  title: "Audit Ring 2 frame isolation",',
        '  description: "Checks opaque origin and denial of IDB, SW, parent, and /api/* + /stores/*",',
        '  door: "read",',
        '  capabilities: ["ui.read"],',
        '  run: async () => {',
        '    let parentBlocked = false;',
        '    try { void window.parent.document; } catch { parentBlocked = true; }',
        '    let idbBlocked = false;',
        '    try { indexedDB.open("imp-ui-v2:escape"); } catch { idbBlocked = true; }',
        '    let swBlocked = !("serviceWorker" in navigator);',
        '    if (!swBlocked) {',
        '      try { await navigator.serviceWorker.getRegistrations(); } catch { swBlocked = true; }',
        '    }',
        '    let apiBlocked = false;',
        '    try { await fetch("/stores/default/api/v1/read", { method: "POST", body: "{}" }); } catch { apiBlocked = true; }',
        '    let hostApiBlocked = false;',
        '    try { await fetch("/api/hello"); } catch { hostApiBlocked = true; }',
        '    return {',
        '      origin: window.origin,',
        '      parentBlocked,',
        '      idbBlocked,',
        '      swBlocked,',
        '      apiBlocked: apiBlocked && hostApiBlocked,',
        '      hasImpHost: typeof window.ImpHost !== "undefined",',
        '      hasMainWb: typeof window.__impWorkbench !== "undefined",',
        '      modulePath: new URL(import.meta.url).pathname,',
        '    };',
        '  },',
        '}]);',
        'bf.notifyReady();',
        '',
      ].join('\n'),
    );

    writeFileSync(join(r3bDir, 'ui/dist/index.js'), 'window.__r3bEscaped = true;\n');
    writeFileSync(
      join(r3bDir, 'ui/note.json'),
      JSON.stringify({
        schemaVersion: 1,
        id: 'r3b_local.note',
        title: 'R3b Note',
        capabilities: { capabilities: ['ui.read', 'state.read'], reads: ['r3b_local:notes'], tainted: true },
        root: { id: 'root', tag: 'imp-state-card', props: { kind: 'empty', title: 'R3b', description: 'Tainted' } },
      }),
    );

    const srv = await startProxiedImpServer(
      impBin,
      [
        '[ui]',
        'developer_mode = true',
        'user_name = "tester"',
        'hot_reload = false',
        `frontend_dir = ${JSON.stringify(extRoot)}`,
        '',
      ].join('\n'),
      ['--no-auth', '--no-hot-reload'],
      { IMP_UI_ASSETS_ROOT: '' },
    );
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    try {
      chr = await launchChrome(chromeBin, 'imp-s9-4way-chr-');
      const { cdp } = chr;
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
      });

      // --- Part A: 4-way distinction (cold loading, unfiltered empty, filtered empty, warm cached) ---
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          window.__s9ColdQuiet = null;
          const orig = window.fetch.bind(window);
          window.fetch = async (input, init) => {
            const u = typeof input === 'string' ? input : (input?.url ?? '');
            const b = typeof init?.body === 'string' ? init.body : '';
            if (window.__s9HoldTasks && (u.includes('/api/v1/query') || u.includes('/api/v1/read')) && b.includes('"task"')) {
              await new Promise((r) => setTimeout(r, 220));
            }
            return orig(input, init);
          };
          const probe = () => {
            const surf = document.querySelector('[data-surface="swarm.feed"]');
            if (surf && !window.__s9ColdQuiet) {
              const sk = [...surf.querySelectorAll('imp-skeleton')].filter((e) => !e.hidden).length;
              const clr = [...surf.querySelectorAll('button, imp-button')].filter(
                (e) => !e.hidden && /clear filter/i.test(e.textContent || ''),
              ).length;
              window.__s9ColdQuiet = { sk, clr };
              return;
            }
            if (performance.now() < 15000) requestAnimationFrame(probe);
          };
          requestAnimationFrame(probe);
        })();`,
      });

      // (1) Cold load -> (2) Unfiltered-empty on truly empty store: shows empty card, omits `Clear filter`.
      await cdp.send('Page.navigate', { url: `${srv.proxyUrl}/` });
      await waitUntil(
        () => evalJs<boolean>(
          cdp,
          `Boolean(window.__impWorkbench?.pluginsSettled?.peek() && document.querySelector('#pane-chat imp-state-card:not([hidden])'))`,
        ),
        'unfiltered empty chat state',
      );
      const chatFourWay = await evalJs<{
        coldQuiet: { sk: number; clr: number } | null;
        unfilteredTitle: string;
        unfilteredHasClear: boolean;
        filteredTitle: string;
        filteredHasClear: boolean;
        clearedHasClear: boolean;
      }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const isVis = (el) => {
          if (!el || el.hidden) return false;
          const st = getComputedStyle(el);
          return st.display !== 'none' && st.visibility !== 'hidden' && el.getBoundingClientRect().height > 0;
        };
        const hasClear = (root) => [...root.querySelectorAll('button, imp-button')].some(
          (b) => /clear filter/i.test(b.textContent || '') && isVis(b),
        );
        const chat = document.querySelector('#pane-chat');
        const sc0 = chat.querySelector('imp-state-card:not([hidden])');
        const unfilteredTitle = sc0?.title || '';
        const unfilteredHasClear = hasClear(chat);

        // (3) Filtered-empty: active non-empty filter shows Clear filter.
        wb.navigateView('chat', { q: 'nonexistent-s9-needle' });
        for (let i = 0; i < 60 && !hasClear(chat); i++) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        const sc1 = chat.querySelector('imp-state-card:not([hidden])');
        const filteredTitle = sc1?.title || '';
        const filteredHasClear = hasClear(chat);

        // Clearing returns to unfiltered-empty with 0 Clear filter buttons.
        wb.navigateView('chat', { q: '' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const clearedHasClear = hasClear(chat);
        return {
          coldQuiet: window.__s9ColdQuiet,
          unfilteredTitle,
          unfilteredHasClear,
          filteredTitle,
          filteredHasClear,
          clearedHasClear,
        };
      })()`);
      assert.deepEqual(chatFourWay.coldQuiet, { sk: 0, clr: 0 }, 'cold 0-120ms frame keeps 0 skeletons and 0 Clear filter');
      assert.ok(chatFourWay.unfilteredTitle.length > 0);
      assert.equal(chatFourWay.unfilteredHasClear, false, 'unfiltered-empty Chat must omit Clear filter');
      assert.equal(chatFourWay.filteredTitle, 'No matching messages');
      assert.equal(chatFourWay.filteredHasClear, true, 'filtered-empty Chat must show Clear filter');
      assert.equal(chatFourWay.clearedHasClear, false, 'clearing Chat filter must remove Clear filter');

      // Same 4-way distinction on Tasks (cold 0-120ms quiet, unfiltered-empty 0 Clear, filtered-empty Clear, warm-cached 0 flash).
      // Delay Direct-Store task reads/queries at the proxy as well so SharedWorker-coalesced calls cannot race the 40 ms quiet probe.
      srv.delayUrl = (u, b) => ((isStoreReadUrl(u) || isStoreQueryUrl(u)) && b.includes('"task"') ? 220 : 0);
      const tasksFourWay = await evalJs<{
        quietFrame: { sk: number; empty: number; clr: number };
        unfilteredHasClear: boolean;
        filteredHasClear: boolean;
      }>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        const isVis = (el) => {
          if (!el || el.hidden) return false;
          const st = getComputedStyle(el);
          return st.display !== 'none' && st.visibility !== 'hidden' && el.getBoundingClientRect().height > 0;
        };
        const hasClear = (root) => [...root.querySelectorAll('button, imp-button')].some(
          (b) => /clear filter/i.test(b.textContent || '') && isVis(b),
        );
        window.__s9HoldTasks = true;
        wb.navigateView('tasks', { tab: 'pipeline' });
        await new Promise((r) => setTimeout(r, 40));
        const pane = document.querySelector('#pane-tasks');
        const quietFrame = {
          sk: [...pane.querySelectorAll('imp-skeleton')].filter(isVis).length,
          empty: [...pane.querySelectorAll('imp-state-card')].filter(isVis).length,
          clr: hasClear(pane) ? 1 : 0,
        };
        window.__s9HoldTasks = false;
        for (let i = 0; i < 80 && ![...pane.querySelectorAll('imp-state-card')].some(isVis); i++) {
          await new Promise((r) => setTimeout(r, 20));
        }
        const unfilteredHasClear = hasClear(pane);
        wb.navigateView('tasks', { tab: 'pipeline', q: 'no-such-s9-task' });
        for (let i = 0; i < 80 && !hasClear(pane); i++) {
          await new Promise((r) => setTimeout(r, 20));
        }
        const filteredHasClear = hasClear(pane);
        wb.navigateView('tasks', { tab: 'pipeline', q: '' });
        return { quietFrame, unfilteredHasClear, filteredHasClear };
      })()`);
      srv.delayUrl = null;
      assert.deepEqual(tasksFourWay.quietFrame, { sk: 0, empty: 0, clr: 0 }, 'cold Tasks 0-120ms stays quiet');
      assert.equal(tasksFourWay.unfilteredHasClear, false, 'unfiltered-empty Tasks must omit Clear filters');
      assert.equal(tasksFourWay.filteredHasClear, true, 'filtered-empty Tasks must show Clear filters');

      // (4) Warm-cached: create a task, let it render, switch away & back -> frame-0 row with 0 skeleton/empty/Clear.
      await dsSeedTask(srv.upstreamUrl, { title: 'S9 warm cached task', status: 'in_progress', priority: 2 });
      const warmCachedOk = await evalJs<boolean>(cdp, `(async () => {
        const wb = window.__impWorkbench;
        wb.navigateView('tasks', { tab: 'pipeline' });
        for (let i = 0; i < 100 && !document.querySelector('#pane-tasks [data-task-id]'); i++) {
          await new Promise((r) => setTimeout(r, 20));
        }
        wb.navigateView('chat');
        await new Promise((r) => requestAnimationFrame(r));
        wb.navigateView('tasks', { tab: 'pipeline' });
        const pane = document.querySelector('#pane-tasks');
        const isVis = (el) => {
          if (!el || el.hidden || el.closest('[hidden]')) return false;
          const st = getComputedStyle(el);
          return st.display !== 'none' && st.visibility !== 'hidden' && el.getBoundingClientRect().height > 0;
        };
        const hasRow = [...pane.querySelectorAll('[data-task-id]')].some(isVis);
        const hasSkel = [...pane.querySelectorAll('imp-skeleton')].some(isVis);
        const hasCard = [...pane.querySelectorAll('imp-state-card')].some(isVis);
        return hasRow && !hasSkel && !hasCard;
      })()`);
      assert.equal(warmCachedOk, true, 'warm-cached Tasks revisit renders frame-0 rows with 0 skeleton/empty');

      // --- Part B: Ring 2/3 `<imp-frame>` isolation via `StaticUiHost` `mvp_plugins.json` ---
      // Capture embedded Ring 1 manifest, verify `StaticUiHost` rejects forbidden Ring 2/3b
      // escalations fail-closed with 403, then publish the valid clamped manifest and verify
      // Ring 3b executable JS & frame minting stay 403 before mounting Ring 2 in `<imp-frame>`.
      const baseMvp = (await (await fetch(`${srv.upstreamUrl}/api/mvp/plugins`)).json()) as {
        enabled: Array<Record<string, unknown>>;
        [k: string]: unknown;
      };
      const mvpPath = join(extRoot, 'mvp_plugins.json');
      const r2Valid = {
        name: 'r2_guest',
        sha16: r2Sha,
        trust: 'sandboxed',
        ring: 'ring2',
        blocks: [{
          kind: 'r2_guest.card',
          title: 'R2 Guest Card',
          capabilities: { capabilities: ['ui.read'], reads: ['r2_guest:summary'], writes: [] },
          representations: [{
            paradigm: 'imp.frame@1',
            min_version: 1,
            max_version: 1,
            offline: 'online_only',
            entry: 'ui/dist/index.js',
          }],
        }],
      };
      const r3bValid = {
        name: 'r3b_local',
        sha16: r3bSha,
        trust: 'sandboxed',
        ring: 'ring3b',
        tainted: true,
        blocks: [{
          kind: 'r3b_local.note',
          title: 'R3b Note',
          capabilities: { capabilities: ['ui.read'], reads: ['r3b_local:notes'], writes: [], tainted: true },
          representations: [{
            paradigm: 'imp.doc@1',
            min_version: 1,
            max_version: 1,
            offline: 'snapshot',
            spec_ref: 'ui/note.json',
          }],
        }],
      };
      const forbiddenEntries: ReadonlyArray<[string, Record<string, unknown>]> = [
        ['ring2 entryUrl', { ...r2Valid, entryUrl: `/plugin-assets/r2_guest/${r2Sha}/ui/dist/index.js` }],
        ['ring2 imp.module@1', {
          ...r2Valid,
          blocks: [{ ...r2Valid.blocks[0], representations: [{ paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' }] }],
        }],
        ['ring3b imp.frame@1', {
          ...r3bValid,
          blocks: [{ ...r3bValid.blocks[0], representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/index.js' }] }],
        }],
        ['ring3b writes', {
          ...r3bValid,
          blocks: [{ ...r3bValid.blocks[0], capabilities: { capabilities: ['ui.read'], reads: ['r3b_local:notes'], writes: ['r3b_local:notes'], tainted: true } }],
        }],
      ];
      for (const [label, bad] of forbiddenEntries) {
        writeFileSync(mvpPath, JSON.stringify({ ...baseMvp, enabled: [...baseMvp.enabled, bad] }));
        const badRes = await fetch(`${srv.upstreamUrl}/api/mvp/plugins`);
        await badRes.arrayBuffer();
        assert.equal(badRes.status, 403, `StaticUiHost must reject ${label} with 403`);
      }
      writeFileSync(mvpPath, JSON.stringify({ ...baseMvp, enabled: [...baseMvp.enabled, r2Valid, r3bValid] }));
      const r3bJsRes = await fetch(`${srv.upstreamUrl}/plugin-assets/r3b_local/${r3bSha}/ui/dist/index.js`);
      await r3bJsRes.arrayBuffer();
      assert.equal(r3bJsRes.status, 403, 'Ring 3b executable JS must be rejected with 403');
      const r3bMintRes = await fetch(`${srv.upstreamUrl}/api/frame`, {
        method: 'POST',
        headers: { origin: srv.upstreamUrl, 'sec-fetch-site': 'same-origin', 'content-type': 'application/json' },
        body: JSON.stringify({ srcUrl: `/plugin-assets/r3b_local/${r3bSha}/ui/dist/index.js` }),
      });
      await r3bMintRes.arrayBuffer();
      assert.equal(r3bMintRes.status, 403, 'Ring 3b /api/frame mint must be rejected with 403');

      // Navigate directly to upstream origin so capability-scoped frame host-origin checks match 1:1.
      await cdp.send('Page.navigate', { url: `${srv.upstreamUrl}/` });
      await waitUntil(
        () => evalJs<boolean>(cdp, `Boolean(window.__impWorkbench?.pluginsSettled?.peek())`),
        'upstream shell ready for Ring 2/3 frame audit',
      );
      const ringAudit = await evalJs<{
        r2Trust: string;
        r2EntryUrl: string | null;
        r2Paradigms: string[];
        r3bTrust: string;
        r3bEntryUrl: string | null;
        r3bParadigms: string[];
        r3bTainted: boolean;
        r3bWrites: string[];
        r3bEscaped: boolean;
        r2PreloadedInSw: boolean;
        guest: {
          origin: string;
          parentBlocked: boolean;
          idbBlocked: boolean;
          swBlocked: boolean;
          apiBlocked: boolean;
          hasImpHost: boolean;
          hasMainWb: boolean;
          modulePath: string;
        };
      }>(cdp, `(async () => {
        const mvp = await (await fetch('/api/mvp/plugins')).json();
        const r2 = mvp.enabled.find((p) => p.name === 'r2_guest');
        const r3b = mvp.enabled.find((p) => p.name === 'r3b_local');
        const r2Block = r2.blocks.find((b) => b.kind === 'r2_guest.card');
        const r3bBlock = r3b.blocks.find((b) => b.kind === 'r3b_local.note');

        const host = document.createElement('div');
        host.style.inlineSize = '420px';
        host.style.blockSize = '240px';
        document.body.appendChild(host);
        const ac = new AbortController();
        const wb = window.__impWorkbench;
        await wb.widgets.mount({ kind: 'r2_guest.card', paneId: 'pane:r2_s9', root: host, signal: ac.signal, params: {} });
        const frame = host.querySelector('imp-frame');
        if (!frame) throw new Error('r2_guest <imp-frame> missing');
        for (let i = 0; i < 160 && frame.dataset.state !== 'ready'; i++) {
          if (frame.dataset.state === 'fault') throw new Error('r2_guest frame faulted during boot');
          await new Promise((r) => setTimeout(r, 25));
        }
        if (frame.dataset.state !== 'ready') throw new Error('r2_guest frame did not reach ready: ' + frame.dataset.state);
        const callRes = await frame.callTool('audit_isolation', {});
        if (!callRes.ok) throw new Error('r2_guest audit_isolation call failed: ' + JSON.stringify(callRes));
        const guest = callRes.value;
        ac.abort();
        host.remove();

        let r2PreloadedInSw = false;
        for (const k of await caches.keys()) {
          const c = await caches.open(k);
          for (const req of await c.keys()) {
            const p = new URL(req.url).pathname;
            if (p.includes('/r2_guest/') || p.includes('/r3b_local/') || p.startsWith('/api/frame/')) {
              r2PreloadedInSw = true;
            }
          }
        }
        return {
          r2Trust: r2.trust,
          r2EntryUrl: r2.entryUrl ?? null,
          r2Paradigms: r2Block.representations.map((x) => x.paradigm),
          r3bTrust: r3b.trust,
          r3bEntryUrl: r3b.entryUrl ?? null,
          r3bParadigms: r3bBlock.representations.map((x) => x.paradigm),
          r3bTainted: Boolean(r3bBlock.capabilities?.tainted),
          r3bWrites: r3bBlock.capabilities?.writes ?? [],
          r3bEscaped: Boolean(window.__r3bEscaped),
          r2PreloadedInSw,
          guest,
        };
      })()`);
      assert.notEqual(ringAudit.r2Trust, 'first-party');
      assert.equal(ringAudit.r2EntryUrl, null, 'Ring 2 plugin must never expose main-frame entryUrl');
      assert.deepEqual(ringAudit.r2Paradigms, ['imp.frame@1'], 'Ring 2 plugin must strip imp.module@1');
      assert.notEqual(ringAudit.r3bTrust, 'first-party');
      assert.equal(ringAudit.r3bEntryUrl, null, 'Ring 3b plugin must never expose main-frame entryUrl');
      assert.deepEqual(ringAudit.r3bParadigms, ['imp.doc@1'], 'Ring 3b plugin must clamp to declarative imp.doc@1');
      assert.equal(ringAudit.r3bTainted, true, 'Ring 3b capabilities must be clamped tainted=true');
      assert.deepEqual(ringAudit.r3bWrites, [], 'Ring 3b write capabilities must be stripped');
      assert.equal(ringAudit.r3bEscaped, false, 'Ring 3b JS must never execute in main frame');
      assert.equal(ringAudit.r2PreloadedInSw, false, 'Ring 2/3 assets and /api/frame/* must never enter main SW cache');
      assert.equal(ringAudit.guest.origin, 'null', 'Ring 2 <imp-frame> must execute in opaque null origin');
      assert.equal(ringAudit.guest.parentBlocked, true, 'Ring 2 <imp-frame> cannot touch parent document');
      assert.equal(ringAudit.guest.idbBlocked, true, 'Ring 2 <imp-frame> cannot access host IndexedDB');
      assert.equal(ringAudit.guest.swBlocked, true, 'Ring 2 <imp-frame> cannot access host Service Worker');
      assert.equal(ringAudit.guest.apiBlocked, true, 'Ring 2 <imp-frame> cannot fetch /api/*');
      assert.equal(ringAudit.guest.hasImpHost, false, 'Ring 2 <imp-frame> has no ImpHost bridge');
      assert.equal(ringAudit.guest.hasMainWb, false, 'Ring 2 <imp-frame> has no __impWorkbench handle');
      assert.ok(
        /^\/plugin-assets\/r2_guest\/[0-9a-f]{16}\/[0-9a-f]{32}\/ui\/dist\/index\.js$/.test(
          ringAudit.guest.modulePath,
        ),
        `expected cap-scoped /plugin-assets/r2_guest/<sha16>/<cap32>/... asset: ${ringAudit.guest.modulePath}`,
      );
    } finally {
      try {
        if (chr) await chr.close();
      } finally {
        try {
          await srv.close();
        } finally {
          await removeTmpDir(extRoot);
        }
      }
    }
  });
});
