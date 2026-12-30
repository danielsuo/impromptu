/**
 * Zero-dependency, seeded deterministic simulation suite for:
 *   1. `clients/web/core/state.ts` + `clients/web/core/idb.ts` + `clients/web/core/transports/memory.ts`:
 *      causal `OutboxEntry` DAG (incl. diamond DAGs, edit/cancel, 3-way disjoint
 *      rebase vs CAS conflict, `retire()` barrier), `probeOp` dedupe/recovery,
 *      4xx permanent vs 5xx/429 transient retry, out-of-order retry, SSE
 *      cursor-gap/compaction/reorder catch-up, mid-flight crash/timeout, and
 *      multi-tab leader-lock handoff (Web Locks + `localStorage` lease fallback).
 *   2. `clients/web/core/host/store.ts` + `clients/web/core/state.ts`:
 *      HTTP 4xx permanent vs 408/429/5xx/202 transient retry classification.
 *   3. `clients/web/core/idb.ts`:
 *      partitioned read-through cache, CRC32 boot-snapshot LRU & corruption
 *      fallback, record LRU & quota-pressure eviction cascade, and
 *      `purge` / `purgeInstance` / `purgeAll` sign-out wipes (incl. mid-flight).
 *   4. `clients/web/core/sw.ts`:
 *      atomic `ui_version` precache staging, partial-fetch & `cache.put` failure
 *      rollback (zero mixed-version module graphs), offline navigation fallback,
 *      concurrent `precache`/`sweep`/`activate`/`navigate`, SW restart, and
 *      `purgeAuth` / `authExpired` / `clearCaches` sign-out cache wipes.
 *
 * Replay controls:
 *   IMP_SIM_SEED=<seed>[,<seed>...]   Replay exact decimal or 0x-hex uint32 seed(s).
 *   IMP_SIM_COUNT=<n>                 Override seed count per scenario (with a single
 *                                     IMP_SIM_SEED, derives <n> seeds starting at it).
 *   IMP_SIM_TRACE=1                   Print the full event trace (instead of last 40) on failure.
 */

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

import type {
  BootSnapshot,
  CachedBlobRecord,
  CommitErrorKind,
  CommitOp,
  EdgeRecord,
  IdbStorage,
  NodeRecord,
  OutboxEntry,
  PersistedMeta,
  TableRowRecord,
} from '../core/idb.ts';
import type { QueueHost } from '../core/queue.ts';
import type {
  InboundSyncEvent,
  OpProbeResult,
  QueryResult,
  StateController,
  SyncCursor,
  SyncTransport,
  TabChannel,
  TransportCommitResult,
  TransportReadQuery,
  TransportReadResult,
} from '../core/state.ts';
import type { ReadonlySignal } from '../core/reactive.ts';
import type { SwAckMsg, SwController } from '../core/sw.ts';
import type { MemoryTransport } from '../core/transports/memory.ts';

// ---------------------------------------------------------------------------
// Deterministic virtual clock (installed before importing `clients/web/core/dist/*` so
// every module observes virtual timers even if captured at module init time).
// ---------------------------------------------------------------------------

interface ScheduledTimer {
  readonly id: number;
  readonly fn: (...args: unknown[]) => void;
  readonly args: unknown[];
  readonly intervalMs: number | null;
  at: number;
  cancelled: boolean;
  readonly owner: number;
}

interface TimerHandle {
  readonly __simId: number;
  unref(): TimerHandle;
  ref(): TimerHandle;
  hasRef(): boolean;
  refresh(): TimerHandle;
  [Symbol.toPrimitive](): number;
}

class VirtualClock {
  nowMs: number;
  private nextId = 1;
  private readonly timers = new Map<number, ScheduledTimer>();
  private currentOwner = 0;
  private readonly deadOwners = new Set<number>();

  constructor(startMs = 1_700_000_000_000) {
    this.nowMs = startMs;
  }

  withOwner<T>(owner: number, fn: () => T): T {
    const prev = this.currentOwner;
    this.currentOwner = owner;
    try {
      return fn();
    } finally {
      this.currentOwner = prev;
    }
  }

  killOwner(owner: number): void {
    this.deadOwners.add(owner);
    for (const [id, t] of this.timers) {
      if (t.owner === owner) {
        t.cancelled = true;
        this.timers.delete(id);
      }
    }
  }

  schedule(fn: (...args: unknown[]) => void, delayMs: number, intervalMs: number | null, args: unknown[]): TimerHandle {
    const id = this.nextId++;
    const wait = Number.isFinite(delayMs) ? Math.max(0, Math.trunc(delayMs)) : 0;
    const owner = this.currentOwner;
    const entry: ScheduledTimer = {
      id,
      fn,
      args,
      intervalMs: intervalMs !== null ? Math.max(1, Math.trunc(intervalMs)) : null,
      at: this.nowMs + wait,
      cancelled: this.deadOwners.has(owner),
      owner,
    };
    if (!entry.cancelled) this.timers.set(id, entry);
    const handle: TimerHandle = {
      __simId: id,
      unref: () => handle,
      ref: () => handle,
      hasRef: () => !entry.cancelled,
      refresh: () => {
        if (!entry.cancelled) entry.at = this.nowMs + wait;
        return handle;
      },
      [Symbol.toPrimitive]: () => id,
    };
    return handle;
  }

  cancel(raw: unknown): boolean {
    const id = typeof raw === 'number'
      ? raw
      : raw && typeof raw === 'object' && '__simId' in raw
        ? (raw as { __simId: number }).__simId
        : -1;
    if (id < 0) return false;
    const t = this.timers.get(id);
    if (t) {
      t.cancelled = true;
      this.timers.delete(id);
    }
    return true;
  }

  private nextDue(): ScheduledTimer | null {
    let best: ScheduledTimer | null = null;
    for (const t of this.timers.values()) {
      if (t.cancelled) continue;
      if (!best || t.at < best.at || (t.at === best.at && t.id < best.id)) best = t;
    }
    return best;
  }

  async flushMicrotasks(rounds = 3): Promise<void> {
    for (let i = 0; i < rounds; i++) {
      await new Promise<void>((r) => nativeSetImmediate(r));
    }
  }

  async advance(ms: number, maxFires = 20_000): Promise<number> {
    const target = this.nowMs + Math.max(0, Math.trunc(ms));
    let fires = 0;
    await this.flushMicrotasks(1);
    for (;;) {
      const next = this.nextDue();
      if (!next || next.at > target) break;
      if (++fires > maxFires) {
        throw new Error(`VirtualClock exceeded ${maxFires} timer fires advancing to ${target} (now=${this.nowMs})`);
      }
      this.nowMs = next.at;
      if (next.intervalMs !== null) {
        next.at = this.nowMs + next.intervalMs;
      } else {
        next.cancelled = true;
        this.timers.delete(next.id);
      }
      if (!this.deadOwners.has(next.owner)) {
        this.withOwner(next.owner, () => next.fn(...next.args));
      }
      await this.flushMicrotasks(1);
    }
    this.nowMs = target;
    await this.flushMicrotasks(1);
    return fires;
  }

  sleep(ms: number): Promise<void> {
    return new Promise<void>((r) => {
      this.schedule(() => r(), ms, null, []);
    });
  }

  async drive<T>(promise: Promise<T>, maxMs = 10_000, maxFires = 5_000): Promise<T> {
    let settled = false;
    let ok = false;
    let val!: T;
    let err: unknown;
    promise.then(
      (v) => { settled = true; ok = true; val = v; },
      (e) => { settled = true; err = e; },
    );
    const deadline = this.nowMs + maxMs;
    let fires = 0;
    await this.flushMicrotasks(1);
    while (!settled) {
      const next = this.nextDue();
      if (!next || next.at > deadline) {
        throw new Error(`VirtualClock.drive stalled (now=${this.nowMs}, next=${next?.at ?? 'none'}, deadline=${deadline})`);
      }
      if (++fires > maxFires) {
        throw new Error(`VirtualClock.drive exceeded ${maxFires} timer fires`);
      }
      this.nowMs = next.at;
      if (next.intervalMs !== null) {
        next.at = this.nowMs + next.intervalMs;
      } else {
        next.cancelled = true;
        this.timers.delete(next.id);
      }
      if (!this.deadOwners.has(next.owner)) {
        this.withOwner(next.owner, () => next.fn(...next.args));
      }
      await this.flushMicrotasks(1);
    }
    if (!ok) throw err;
    return val;
  }

  queueHost(): Partial<QueueHost> {
    return {
      now: () => this.nowMs,
      setTimeout: (cb, ms) => this.schedule(cb, ms, null, []).__simId,
      clearTimeout: (id) => { this.cancel(id); },
      requestAnimationFrame: (cb) => this.schedule(() => cb(this.nowMs), 16, null, []).__simId,
      cancelAnimationFrame: (id) => { this.cancel(id); },
      requestIdleCallback: undefined,
      cancelIdleCallback: undefined,
      isHidden: () => false,
      onVisibilityChange: () => () => {},
      isInputPending: () => false,
    };
  }

  clearAll(): void {
    for (const t of this.timers.values()) t.cancelled = true;
    this.timers.clear();
  }
}

const nativeSetTimeout = globalThis.setTimeout;
const nativeClearTimeout = globalThis.clearTimeout;
const nativeSetInterval = globalThis.setInterval;
const nativeClearInterval = globalThis.clearInterval;
const nativeSetImmediate = globalThis.setImmediate;
const nativeDateNow = Date.now;
const nativeBroadcastChannel = globalThis.BroadcastChannel;
const nativeRandomUUID = globalThis.crypto.randomUUID.bind(globalThis.crypto);

let activeClock: VirtualClock | null = null;
let activeUuidRng: Rng | null = null;

const gAny = globalThis as unknown as Record<string, unknown>;
gAny['setTimeout'] = (fn: (...args: unknown[]) => void, ms = 0, ...args: unknown[]) =>
  activeClock ? activeClock.schedule(fn, ms, null, args) : nativeSetTimeout(fn, ms, ...args);
gAny['clearTimeout'] = (id: unknown) => {
  if (activeClock && activeClock.cancel(id)) return;
  if (id && typeof id === 'object' && '__simId' in id) return;
  nativeClearTimeout(id as ReturnType<typeof setTimeout>);
};
gAny['setInterval'] = (fn: (...args: unknown[]) => void, ms = 1, ...args: unknown[]) =>
  activeClock ? activeClock.schedule(fn, ms, ms, args) : nativeSetInterval(fn, ms, ...args);
gAny['clearInterval'] = (id: unknown) => {
  if (activeClock && activeClock.cancel(id)) return;
  if (id && typeof id === 'object' && '__simId' in id) return;
  nativeClearInterval(id as ReturnType<typeof setInterval>);
};
Date.now = () => (activeClock ? activeClock.nowMs : nativeDateNow());

const loadDist = <T>(rel: string): Promise<T> => import(rel) as Promise<T>;
const [idbMod, stateMod, queueMod, swMod, memMod, storeMod] = await Promise.all([
  loadDist<typeof import('../core/idb.ts')>('../core/dist/idb.js'),
  loadDist<typeof import('../core/state.ts')>('../core/dist/state.js'),
  loadDist<typeof import('../core/queue.ts')>('../core/dist/queue.js'),
  loadDist<typeof import('../core/sw.ts')>('../core/dist/sw.js'),
  loadDist<typeof import('../core/transports/memory.ts')>('../core/transports/dist/memory.js'),
  loadDist<typeof import('../core/host/store.ts')>('../core/host/dist/store.js'),
]);

const {
  IDB_PREFIX,
  MAX_BOOT_SNAPSHOT_BYTES,
  createIdbStorage,
  createLeaderLock,
  decodeBootSnapshot,
  encodeBootSnapshot,
  formatIdbName,
  purgeAll,
  purgeInstance,
} = idbMod;
const { StateError, createState } = stateMod;
const { createQueue } = queueMod;
const {
  LEGACY_SW_CACHE_PREFIX,
  createSwController,
  instanceCachePrefix,
  purgeServiceWorkerCaches,
  versionCacheName,
} = swMod;
const { createMemoryTransport } = memMod;
const { createStoreTransport } = storeMod;

// ---------------------------------------------------------------------------
// Seeded PRNG (Mulberry32 + SplitMix32), seed parsing, and failure wrapper.
// ---------------------------------------------------------------------------

function splitMix32(x: number): number {
  let z = (x + 0x9e3779b9) >>> 0;
  z = Math.imul(z ^ (z >>> 16), 0x85ebca6b) >>> 0;
  z = Math.imul(z ^ (z >>> 13), 0xc2b2ae35) >>> 0;
  return (z ^ (z >>> 16)) >>> 0;
}

class Rng {
  private state: number;
  constructor(seed: number) {
    this.state = seed >>> 0;
  }
  nextU32(): number {
    this.state = (this.state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(this.state ^ (this.state >>> 15), 1 | this.state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return (t ^ (t >>> 14)) >>> 0;
  }
  next(): number {
    return this.nextU32() / 0x1_0000_0000;
  }
  int(min: number, maxInclusive: number): number {
    if (maxInclusive <= min) return min;
    return min + (this.nextU32() % (maxInclusive - min + 1));
  }
  chance(p: number): boolean {
    return this.next() < p;
  }
  pick<T>(items: readonly T[]): T {
    if (!items.length) throw new Error('Rng.pick on empty array');
    return items[this.nextU32() % items.length]!;
  }
  uuidV4(): `${string}-${string}-${string}-${string}-${string}` {
    const h = (n: number, w: number) => (n >>> 0).toString(16).padStart(w, '0').slice(-w);
    const a = this.nextU32();
    const b = this.nextU32();
    const c = this.nextU32();
    const d = this.nextU32();
    const p1 = h(a, 8);
    const p2 = h(b >>> 16, 4);
    const p3 = '4' + h(b & 0xfff, 3);
    const p4 = h(((c >>> 16) & 0x3fff) | 0x8000, 4);
    const p5 = h(c & 0xffff, 4) + h(d, 8);
    return `${p1}-${p2}-${p3}-${p4}-${p5}`;
  }
}

function parseUint32Seed(raw: string): number {
  const s = raw.trim();
  if (!/^(?:0x[0-9a-fA-F]{1,8}|\d{1,10})$/.test(s)) {
    throw new Error(`Invalid IMP_SIM_SEED entry "${raw}" (expected uint32 decimal or 0x-hex)`);
  }
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < 0 || n > 0xffff_ffff) {
    throw new Error(`IMP_SIM_SEED entry "${raw}" out of uint32 range [0, 4294967295]`);
  }
  return n >>> 0;
}

function parseSimSeeds(
  env: Readonly<Record<string, string | undefined>>,
  defaultBase: number,
  defaultCount: number,
): number[] {
  let count: number | null = null;
  const envCount = env['IMP_SIM_COUNT'];
  if (envCount !== undefined && envCount.trim() !== '') {
    const rawC = envCount.trim();
    if (!/^\d{1,6}$/.test(rawC)) throw new Error(`Invalid IMP_SIM_COUNT "${envCount}"`);
    count = Number(rawC);
    if (count < 1 || count > 100_000) throw new Error(`IMP_SIM_COUNT "${rawC}" must be in [1, 100000]`);
  }
  const envSeed = env['IMP_SIM_SEED'];
  if (envSeed !== undefined && envSeed.trim() !== '') {
    const parts = envSeed.split(',').map(parseUint32Seed);
    if (parts.length === 1 && count !== null && count > 1) {
      const out = [parts[0]!];
      let cur = parts[0]!;
      while (out.length < count) {
        cur = splitMix32(cur);
        out.push(cur);
      }
      return out;
    }
    return parts;
  }
  const n = count ?? defaultCount;
  const out: number[] = [];
  let cur = defaultBase >>> 0;
  for (let i = 0; i < n; i++) {
    cur = splitMix32(cur);
    out.push(cur);
  }
  return out;
}

function formatSeedHex(seed: number): string {
  return '0x' + (seed >>> 0).toString(16).padStart(8, '0');
}

function cloneVal<T>(v: T): T {
  if (v === null || typeof v !== 'object') return v;
  if (Array.isArray(v)) {
    const out = new Array<unknown>(v.length);
    for (let i = 0; i < v.length; i++) out[i] = cloneVal(v[i]);
    return out as T;
  }
  if (v instanceof Uint8Array) return v.slice() as T;
  const proto: unknown = Object.getPrototypeOf(v);
  if (proto === Object.prototype || proto === null) {
    const src = v as Record<string, unknown>;
    const out: Record<string, unknown> = proto === null ? Object.create(null) as Record<string, unknown> : {};
    for (const k of Object.keys(src)) out[k] = cloneVal(src[k]);
    return out as T;
  }
  return structuredClone(v);
}

function makeFakeBroadcastChannelClass() {
  const rooms = new Map<string, Set<FakeBC>>();
  class FakeBC {
    readonly name: string;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    private closed = false;
    constructor(name: string) {
      this.name = name;
      let set = rooms.get(name);
      if (!set) rooms.set(name, set = new Set());
      set.add(this);
    }
    postMessage(data: unknown): void {
      if (this.closed) return;
      const copy = cloneVal(data);
      const set = rooms.get(this.name);
      if (!set) return;
      queueMicrotask(() => {
        for (const peer of [...set]) {
          if (peer !== this && !peer.closed) {
            peer.onmessage?.({ data: cloneVal(copy) });
          }
        }
      });
    }
    close(): void {
      this.closed = true;
      this.onmessage = null;
      rooms.get(this.name)?.delete(this);
    }
    unref(): void {}
  }
  return FakeBC;
}

interface SimEnv {
  readonly clock: VirtualClock;
  readonly rng: Rng;
  readonly trace: string[];
  readonly log: (msg: string) => void;
  readonly windowEvents: EventTarget;
}

async function withSimEnv<T>(seed: number, fn: (env: SimEnv) => Promise<T>): Promise<T> {
  const clock = new VirtualClock(1_700_000_000_000);
  const rng = new Rng(seed);
  const uuidRng = new Rng(splitMix32(seed ^ 0x51f1_5eed));
  const trace: string[] = [];
  const log = (msg: string) => {
    trace.push(`t=${clock.nowMs - 1_700_000_000_000} ${msg}`);
  };
  const windowEvents = new EventTarget();
  const prevAdd = gAny['addEventListener'];
  const prevRm = gAny['removeEventListener'];
  const prevDisp = gAny['dispatchEvent'];
  const prevBC = gAny['BroadcastChannel'];
  const prevClock = activeClock;
  const prevUuidRng = activeUuidRng;
  const prevUuidDesc = Object.getOwnPropertyDescriptor(globalThis.crypto, 'randomUUID');

  activeClock = clock;
  activeUuidRng = uuidRng;
  gAny['BroadcastChannel'] = makeFakeBroadcastChannelClass();
  gAny['addEventListener'] = windowEvents.addEventListener.bind(windowEvents);
  gAny['removeEventListener'] = windowEvents.removeEventListener.bind(windowEvents);
  gAny['dispatchEvent'] = windowEvents.dispatchEvent.bind(windowEvents);
  Object.defineProperty(globalThis.crypto, 'randomUUID', {
    configurable: true,
    writable: true,
    value: () => (activeUuidRng ? activeUuidRng.uuidV4() : nativeRandomUUID()),
  });

  try {
    return await fn({ clock, rng, trace, log, windowEvents });
  } finally {
    clock.clearAll();
    activeClock = prevClock;
    activeUuidRng = prevUuidRng;
    gAny['BroadcastChannel'] = prevBC ?? nativeBroadcastChannel;
    if (prevAdd === undefined) delete gAny['addEventListener']; else gAny['addEventListener'] = prevAdd;
    if (prevRm === undefined) delete gAny['removeEventListener']; else gAny['removeEventListener'] = prevRm;
    if (prevDisp === undefined) delete gAny['dispatchEvent']; else gAny['dispatchEvent'] = prevDisp;
    if (prevUuidDesc) Object.defineProperty(globalThis.crypto, 'randomUUID', prevUuidDesc);
    else delete (globalThis.crypto as unknown as Record<string, unknown>)['randomUUID'];
  }
}

async function runSeeded<T>(
  scenario: string,
  seed: number,
  fn: (env: SimEnv) => Promise<T>,
  opts?: { readonly silent?: boolean },
): Promise<T> {
  let capturedTrace: string[] = [];
  try {
    return await withSimEnv(seed, async (env) => {
      capturedTrace = env.trace;
      return await fn(env);
    });
  } catch (err) {
    const u = seed >>> 0;
    const msg = err instanceof Error ? err.message : String(err);
    const tailLimit = process.env['IMP_SIM_TRACE'] === '1' ? capturedTrace.length : 40;
    const tail = capturedTrace.slice(-tailLimit).join('\n  ');
    const replay = `IMP_SIM_SEED=${u} node --experimental-strip-types --no-warnings clients/web/tests/offline_sim.test.ts`;
    const full =
      `[offline-sim FAIL] scenario=${scenario} seed=${u} (${formatSeedHex(u)})\n` +
      `Replay: ${replay}\n` +
      `Reason: ${msg}` +
      (tail ? `\nTrace tail (${Math.min(tailLimit, capturedTrace.length)}/${capturedTrace.length}):\n  ${tail}` : '');
    if (!opts?.silent) process.stderr.write(full + '\n');
    throw new Error(full, { cause: err });
  }
}

// ---------------------------------------------------------------------------
// Deterministic browser-API fakes (IDB, Storage, Web Locks, Bus, CacheStorage)
// ---------------------------------------------------------------------------

function makeSimStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() { return m.size; },
    clear: () => m.clear(),
    getItem: (k: string) => m.get(k) ?? null,
    key: (i: number) => [...m.keys()][i] ?? null,
    removeItem: (k: string) => { m.delete(k); },
    setItem: (k: string, v: string) => { m.set(k, String(v)); },
  };
}

interface SimStoreBag {
  keyPath: string;
  idx: Map<string, string>;
  rows: Map<string, unknown>;
}

interface SimTxRecord {
  stores: readonly string[];
  mode: IDBTransactionMode;
  started: boolean;
  settled: boolean;
  start: () => void;
}

interface SimDbEntry {
  stores: Map<string, SimStoreBag>;
  conns: Set<IDBDatabase>;
  txQueue: SimTxRecord[];
}

/**
 * Spec-faithful deterministic in-memory `IDBFactory`:
 * - Serializes overlapping `readwrite` transactions (and `readonly` behind prior `readwrite`).
 * - Atomically rolls back `readwrite` mutations on `QuotaExceededError`.
 * - Keeps a transaction alive for follow-up requests queued inside `onsuccess`.
 * - Supports deterministic virtual-clock delays on `open` and transaction commit.
 */
function makeSimIdb(opts: {
  openDelay?: () => number;
  txCommitDelay?: () => number;
  onBeforeTxComplete?: (dbName: string, stores: readonly string[], mode: IDBTransactionMode) => void;
} = {}) {
  const dbs = new Map<string, SimDbEntry>();
  let quotaLeft = 0;
  let quotaStores: Set<string> | null = null;

  const overlaps = (a: readonly string[], b: readonly string[]) => a.some((s) => b.includes(s));

  const pump = (entry: SimDbEntry) => {
    for (const tx of entry.txQueue) {
      if (tx.started || tx.settled) continue;
      let blocked = false;
      for (const prior of entry.txQueue) {
        if (prior === tx) break;
        if (prior.settled) continue;
        if ((prior.mode === 'readwrite' || tx.mode === 'readwrite') && overlaps(prior.stores, tx.stores)) {
          blocked = true;
          break;
        }
      }
      if (!blocked) {
        tx.started = true;
        tx.start();
      }
    }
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
        const entry = dbs.get(name);
        if (entry) {
          for (const c of [...entry.conns]) {
            (c as { onversionchange?: ((ev: Event) => void) | null }).onversionchange?.(new Event('versionchange'));
          }
          dbs.delete(name);
        }
        req.onsuccess?.(new Event('success'));
      });
      return req as unknown as IDBOpenDBRequest;
    },
    open(name: string, _version?: number) {
      const req = {
        result: undefined as unknown as IDBDatabase,
        error: null as DOMException | null,
        onupgradeneeded: null as ((ev: Event) => void) | null,
        onsuccess: null as ((ev: Event) => void) | null,
        onerror: null as ((ev: Event) => void) | null,
        onblocked: null as ((ev: Event) => void) | null,
      };
      const finishOpen = () => {
        let entry = dbs.get(name);
        const created = !entry;
        if (!entry) dbs.set(name, entry = { stores: new Map(), conns: new Set(), txQueue: [] });
        const dbEntry = entry;
        let closed = false;
        const db = {
          onversionchange: null as ((ev: Event) => void) | null,
          onclose: null as ((ev: Event) => void) | null,
          objectStoreNames: { contains: (n: string) => dbEntry.stores.has(n) },
          createObjectStore(n: string, cfg: { keyPath: string }) {
            const st: SimStoreBag = { keyPath: cfg.keyPath, idx: new Map(), rows: new Map() };
            dbEntry.stores.set(n, st);
            return { createIndex: (iname: string, kp: string) => { st.idx.set(iname, kp); } };
          },
          transaction(names: string | string[], mode: IDBTransactionMode = 'readonly') {
            if (closed) throw new DOMException('Connection closed', 'InvalidStateError');
            const list = Array.isArray(names) ? [...names] : [names];
            for (const sn of list) {
              if (!dbEntry.stores.has(sn)) throw new DOMException(`Missing store ${sn}`, 'NotFoundError');
            }
            let backup: Map<string, Map<string, unknown>> | null = null;
            let pending = 0;
            let aborted = false;
            let completing = false;
            const queuedOps: Array<() => void> = [];

            const tx = {
              error: null as DOMException | null,
              oncomplete: null as ((ev: Event) => void) | null,
              onerror: null as ((ev: Event) => void) | null,
              onabort: null as ((ev: Event) => void) | null,
              objectStore(sn: string) {
                if (!list.includes(sn)) throw new Error(`store ${sn} not in tx`);
                const st = dbEntry.stores.get(sn)!;
                const guardWrite = (checkQuota: boolean) => {
                  if (mode !== 'readwrite') throw new DOMException('ReadOnlyError', 'ReadOnlyError');
                  if (aborted) throw tx.error ?? new DOMException('Aborted', 'AbortError');
                  if (checkQuota && quotaLeft > 0 && (!quotaStores || quotaStores.has(sn))) {
                    quotaLeft--;
                    throw new DOMException('Quota exceeded', 'QuotaExceededError');
                  }
                };
                const enqueue = <T>(fn: () => T): IDBRequest<T> => {
                  if (rec.settled || aborted) throw new DOMException('TransactionInactiveError', 'TransactionInactiveError');
                  pending++;
                  const r = {
                    result: undefined as unknown as T,
                    error: null as DOMException | null,
                    onsuccess: null as ((ev: Event) => void) | null,
                    onerror: null as ((ev: Event) => void) | null,
                  };
                  const exec = () => {
                    if (aborted) {
                      pending--;
                      r.error = tx.error ?? new DOMException('Aborted', 'AbortError');
                      r.onerror?.(new Event('error'));
                      return;
                    }
                    try {
                      r.result = fn();
                      r.onsuccess?.(new Event('success'));
                      pending--;
                      maybeComplete();
                    } catch (e) {
                      pending--;
                      const de = e instanceof DOMException ? e : new DOMException(String(e), 'UnknownError');
                      r.error = de;
                      r.onerror?.(new Event('error'));
                      abortTx(de);
                    }
                  };
                  if (rec.started) queueMicrotask(exec);
                  else queuedOps.push(exec);
                  return r as unknown as IDBRequest<T>;
                };
                return {
                  get: (k: unknown) => enqueue(() => cloneVal(st.rows.get(String(k)))),
                  getAll: () => enqueue(() => [...st.rows.values()].map((v) => cloneVal(v))),
                  put: (v: Record<string, unknown>) => enqueue(() => {
                    guardWrite(true);
                    const key = v[st.keyPath];
                    st.rows.set(String(key), cloneVal(v));
                    return key;
                  }),
                  delete: (k: unknown) => enqueue(() => {
                    guardWrite(false);
                    st.rows.delete(String(k));
                  }),
                  clear: () => enqueue(() => {
                    guardWrite(false);
                    st.rows.clear();
                  }),
                  index: (iname: string) => {
                    const kp = st.idx.get(iname)!;
                    return {
                      getAll: (val: unknown) => enqueue(() =>
                        [...st.rows.values()]
                          .filter((row) => (row as Record<string, unknown>)[kp] === val)
                          .map((row) => cloneVal(row)),
                      ),
                    };
                  },
                };
              },
            };

            const finishRec = () => {
              rec.settled = true;
              const idx = dbEntry.txQueue.indexOf(rec);
              if (idx >= 0) dbEntry.txQueue.splice(idx, 1);
              pump(dbEntry);
            };

            const abortTx = (err: DOMException) => {
              if (aborted || rec.settled) return;
              aborted = true;
              tx.error = err;
              if (backup) {
                for (const [bn, rows] of backup) dbEntry.stores.get(bn)!.rows = rows;
              }
              queueMicrotask(() => {
                finishRec();
                tx.onabort?.(new Event('abort'));
              });
            };

            const maybeComplete = () => {
              if (!rec.started || pending > 0 || aborted || rec.settled || completing) return;
              completing = true;
              const done = () => {
                completing = false;
                if (pending > 0 || aborted || rec.settled) return;
                opts.onBeforeTxComplete?.(name, list, mode);
                finishRec();
                tx.oncomplete?.(new Event('complete'));
              };
              const d = opts.txCommitDelay?.() ?? 0;
              if (d > 0) setTimeout(done, d);
              else queueMicrotask(done);
            };

            const rec: SimTxRecord = {
              stores: list,
              mode,
              started: false,
              settled: false,
              start: () => {
                if (mode === 'readwrite') {
                  backup = new Map(list.map((sn) => [sn, new Map(dbEntry.stores.get(sn)!.rows)]));
                }
                const ops = queuedOps.splice(0);
                if (ops.length) {
                  for (const op of ops) queueMicrotask(op);
                } else {
                  queueMicrotask(maybeComplete);
                }
              },
            };

            dbEntry.txQueue.push(rec);
            queueMicrotask(() => pump(dbEntry));
            return tx as unknown as IDBTransaction;
          },
          close() {
            closed = true;
            dbEntry.conns.delete(db as unknown as IDBDatabase);
          },
        } as unknown as IDBDatabase;
        dbEntry.conns.add(db);
        req.result = db;
        if (created) req.onupgradeneeded?.(new Event('upgradeneeded'));
        req.onsuccess?.(new Event('success'));
      };
      const delay = opts.openDelay?.() ?? 0;
      if (delay > 0) setTimeout(finishOpen, delay);
      else queueMicrotask(finishOpen);
      return req as unknown as IDBOpenDBRequest;
    },
  } as unknown as IDBFactory;

  return {
    factory,
    dbs,
    setQuotaFailures(n: number, stores?: Iterable<string> | null) {
      quotaLeft = n;
      quotaStores = stores ? new Set(stores) : null;
    },
    rawStore(dbName: string, store: string) {
      return dbs.get(dbName)?.stores.get(store)?.rows;
    },
  };
}

function makeSimWebLocks() {
  interface Holder { tabId: string; token: number; }
  let nextTok = 1;
  const held = new Map<string, Holder>();
  const activeCount = new Map<string, number>();
  let maxConcurrent = 0;

  const forTab = (tabId: string): LockManager => ({
    request(name: string, opts: LockOptions, cb: (l: Lock | null) => Promise<unknown>) {
      if (held.has(name)) {
        if (opts.ifAvailable) return Promise.resolve().then(() => cb(null));
        return Promise.reject(Object.assign(new Error('busy'), { name: 'TimeoutError' }));
      }
      const token = nextTok++;
      held.set(name, { tabId, token });
      const c = (activeCount.get(name) ?? 0) + 1;
      activeCount.set(name, c);
      if (c > maxConcurrent) maxConcurrent = c;
      const release = () => {
        if (held.get(name)?.token === token) {
          held.delete(name);
          activeCount.set(name, Math.max(0, (activeCount.get(name) ?? 1) - 1));
        }
      };
      return Promise.resolve()
        .then(() => cb({ name, mode: 'exclusive' } as Lock))
        .finally(release);
    },
  } as unknown as LockManager);

  return {
    forTab,
    holderOf: (name: string) => held.get(name)?.tabId ?? null,
    crashTab(tabId: string) {
      for (const [name, h] of [...held]) {
        if (h.tabId === tabId) {
          held.delete(name);
          activeCount.set(name, Math.max(0, (activeCount.get(name) ?? 1) - 1));
        }
      }
    },
    get maxConcurrent() { return maxConcurrent; },
  };
}

function makeSimBus(delayMs: () => number) {
  const rooms = new Map<string, Set<TabChannel>>();
  const factory = (name: string): TabChannel => {
    let set = rooms.get(name);
    if (!set) rooms.set(name, set = new Set());
    let closed = false;
    let lastAt = 0;
    const ch: TabChannel = {
      onmessage: null,
      postMessage(data: unknown) {
        if (closed) return;
        const copy = cloneVal(data);
        const now = Date.now();
        const d = Math.max(0, delayMs());
        const deliverAt = Math.max(now + d, lastAt);
        lastAt = deliverAt;
        const wait = deliverAt - now;
        const deliver = () => {
          for (const peer of [...set!]) {
            if (peer !== ch) peer.onmessage?.({ data: cloneVal(copy) });
          }
        };
        if (wait > 0) setTimeout(deliver, wait);
        else queueMicrotask(deliver);
      },
      close() {
        closed = true;
        ch.onmessage = null;
        set!.delete(ch);
      },
    };
    set.add(ch);
    return ch;
  };
  return { factory };
}

interface SimCachedResponse {
  readonly body: Uint8Array;
  readonly status: number;
  readonly statusText: string;
  readonly headers: ReadonlyArray<readonly [string, string]>;
}

const simTextEncoder = new TextEncoder();
const simTextDecoder = new TextDecoder();

function materializeCachedResponse(entry: SimCachedResponse): Response {
  const nullBody = entry.status === 204 || entry.status === 205 || entry.status === 304;
  const headers = new Headers();
  for (const [k, v] of entry.headers) headers.append(k, v);
  return new Response(nullBody ? null : new Uint8Array(entry.body), {
    status: entry.status,
    statusText: entry.statusText,
    headers,
  });
}

function makeSimCaches(opts: {
  opDelay?: (op: string, name?: string) => number;
  shouldFailPut?: (cacheName: string, url: string) => boolean;
} = {}) {
  // Store serialized bytes and metadata like browser CacheStorage instead of
  // repeatedly calling Response.clone() on a retained live Response (whose
  // teed ReadableStream breaks across GC in Node 23 undici).
  const map = new Map<string, Map<string, SimCachedResponse>>();
  const pause = async (op: string, name?: string) => {
    const d = opts.opDelay?.(op, name) ?? 0;
    if (d > 0) await new Promise<void>((r) => setTimeout(r, d));
  };
  const caches = {
    async keys() {
      await pause('keys');
      return [...map.keys()];
    },
    async delete(name: string) {
      await pause('delete', name);
      return map.delete(name);
    },
    async has(name: string) {
      await pause('has', name);
      return map.has(name);
    },
    async match(req: RequestInfo | URL) {
      await pause('match');
      const k = req instanceof Request ? req.url : String(req);
      for (const c of map.values()) {
        const hit = c.get(k);
        if (hit) return materializeCachedResponse(hit);
      }
      return undefined;
    },
    async open(name: string) {
      await pause('open', name);
      let c = map.get(name);
      if (!c) map.set(name, c = new Map());
      const bucket = c;
      return {
        async match(req: RequestInfo | URL) {
          await pause('cmatch', name);
          const k = req instanceof Request ? req.url : String(req);
          const hit = bucket.get(k);
          return hit ? materializeCachedResponse(hit) : undefined;
        },
        async put(req: RequestInfo | URL, res: Response) {
          const k = req instanceof Request ? req.url : String(req);
          const body = new Uint8Array(await res.arrayBuffer());
          const headers: Array<readonly [string, string]> = [];
          res.headers.forEach((v, hk) => headers.push([hk, v]));
          await pause('put', name);
          if (opts.shouldFailPut?.(name, k)) {
            throw new DOMException('Cache quota exceeded', 'QuotaExceededError');
          }
          bucket.set(k, { body, status: res.status, statusText: res.statusText, headers });
        },
        async delete(req: RequestInfo | URL) {
          await pause('cdelete', name);
          const k = req instanceof Request ? req.url : String(req);
          return bucket.delete(k);
        },
        async keys() {
          await pause('ckeys', name);
          return [...bucket.keys()].map((u) => new Request(u));
        },
      } as unknown as Cache;
    },
  } as unknown as CacheStorage;

  return { caches, raw: map };
}

// ---------------------------------------------------------------------------
// Suite 1: `state.ts` + `idb.ts` + `memory.ts` causal outbox simulation.
// ---------------------------------------------------------------------------

interface OutboxSimStats {
  committed: number;
  permFailed: number;
  blockedByFail: number;
  cancelled: number;
  edited: number;
  rebased: number;
  conflictsResolved: number;
  dropAfterCommit: number;
  probeRecovered: number;
  outOfOrderRetries: number;
  sseGaps: number;
  leaderCrashes: number;
  coldReloads: number;
  oneWayChecked: number;
  leaseSeeds: number;
  concurrentEnqueues: number;
  retireHeld: number;
}

function emptyOutboxStats(): OutboxSimStats {
  return {
    committed: 0,
    permFailed: 0,
    blockedByFail: 0,
    cancelled: 0,
    edited: 0,
    rebased: 0,
    conflictsResolved: 0,
    dropAfterCommit: 0,
    probeRecovered: 0,
    outOfOrderRetries: 0,
    sseGaps: 0,
    leaderCrashes: 0,
    coldReloads: 0,
    oneWayChecked: 0,
    leaseSeeds: 0,
    concurrentEnqueues: 0,
    retireHeld: 0,
  };
}

interface LogicalOp {
  readonly logicalId: string;
  readonly initialOpId: string;
  readonly kind: 'put' | 'patch_disjoint' | 'patch_hot' | 'one_way';
  readonly nodeId: string;
  readonly field?: string;
  readonly deps: string[]; // logicalIds
  readonly permFail: CommitErrorKind | null;
  rev: number;
  cancelled: boolean;
  permFailSeen: boolean;
  attemptsAfterPermFail: number;
  firstAttemptOrder: number;
  commitOrder: number;
  appliedCount: number;
  committedRev: number | null;
  committedAtSeq: number | null;
  knownCommittedBeforeRetry: boolean;
  probePendingLeft: number;
  probeFailLeft: number;
  transientFailLeft: number;
  dropAfterCommitLeft: number;
  dropBeforeLeft: number;
  authFailLeft: number;
  enqueueSeq: number;
}

function extractLogical(ops: readonly CommitOp[]): { logicalId: string; rev: number } | null {
  const op = ops[0];
  if (!op) return null;
  if ('PutNode' in op) {
    const b = op.PutNode.body;
    if (typeof b['logicalId'] === 'string' && typeof b['rev'] === 'number') {
      return { logicalId: b['logicalId'], rev: b['rev'] };
    }
  }
  if ('PatchNode' in op) {
    for (const v of Object.values(op.PatchNode.patch)) {
      if (typeof v === 'string' && v.startsWith('val:')) {
        const parts = v.split(':');
        if (parts.length === 3) return { logicalId: parts[1]!, rev: Number(parts[2]) };
      }
    }
  }
  return null;
}

async function runOutboxSimulation(env: SimEnv, stats: OutboxSimStats): Promise<string[]> {
  const { clock, rng, trace, log, windowEvents } = env;
  const useLeaseLock = rng.chance(0.3);
  if (useLeaseLock) stats.leaseSeeds++;
  const instanceId = 'inst_a';
  const principalHash = 'ph_alice';
  const storeId = 'default';
  const lockName = `imp-ui-v2:lock:${instanceId}:${principalHash}:${storeId}:ob`;
  const leaseTtlMs = 240;

  let faultsEnabled = true;
  let globalOffline = false;
  let failReadsLeft = 0;
  let holdSse = false;
  let attemptCounter = 0;
  let commitCounter = 0;
  let nextTabNum = 1;
  let nextOpNum = 1;
  let extCounter = 0;
  let activeCommits = 0;
  let maxActiveCommits = 0;
  let repostAfterKnownCommit = 0;

  const idb = makeSimIdb({
    txCommitDelay: () => (faultsEnabled && rng.chance(0.35) ? rng.int(1, 8) : 0),
  });
  const localStorage = makeSimStorage();
  const sessionStorage = makeSimStorage();
  const webLocks = makeSimWebLocks();
  const bus = makeSimBus(() => (faultsEnabled && rng.chance(0.45) ? rng.int(1, 15) : 0));

  const server: MemoryTransport = createMemoryTransport({
    storeId,
    storeUid: 'uid-alice-1',
    schemaVersion: 2,
    bootId: 'boot-1',
    maxRetainedEvents: 256,
    now: () => clock.nowMs,
  });

  // Seed shared doc node for 3-way disjoint rebase and CAS conflict checks.
  const seedAc = new AbortController();
  const seedRes = await server.commit({
    storeId,
    clientOpId: 'seed-doc',
    preconditions: [],
    ops: [{ PutNode: { id: 'doc-shared', tags: ['doc'], body: { hot: 'init', ext: 0 } } }],
  }, seedAc.signal);
  assert.equal(seedRes.ok, true);

  // Sibling principal (same instance) and sibling instance sharing IDB/locks/storage/bus.
  const bobServer = createMemoryTransport({ storeId, storeUid: 'uid-bob-1', schemaVersion: 2, now: () => clock.nowMs });
  const bobIdb = createIdbStorage({ instanceId, principalHash: 'ph_bob', storeId, indexedDB: idb.factory });
  const bobQueue = createQueue({ host: clock.queueHost() });
  const bobState = createState({
    transport: bobServer as unknown as SyncTransport,
    storage: bobIdb,
    queue: bobQueue,
    instanceId,
    principalHash: 'ph_bob',
    storeId,
    channelFactory: bus.factory,
    url: null,
    now: () => clock.nowMs,
    random: () => rng.next(),
    locks: createLeaderLock(
      useLeaseLock
        ? { locks: null, storage: localStorage, leaseTtlMs, tabId: 'bob' }
        : { locks: webLocks.forTab('bob'), tabId: 'bob' },
    ),
  });
  const sibIdb = createIdbStorage({ instanceId: 'inst_b', principalHash, storeId, indexedDB: idb.factory });
  await clock.drive(sibIdb.saveCheckpoint({
    meta: { storeId, storeUid: 'uid-sib', schemaVersion: 2, lastSeq: 1, lastTxSeq: 1, updatedAt: clock.nowMs },
    nodes: [{ id: 'sib-node', tags: ['sib'], owner: 'human:alice', body: { secret: 'inst-b-only' }, version: 1, updated_at: clock.nowMs }],
    rows: [],
    edges: [],
  }));
  await clock.drive(sibIdb.saveLocal('sib.pref', 'keep'));
  localStorage.setItem('imp-ui-v2:lock:inst_b:ph_alice:default:ob', '["sib",1]');
  await clock.drive(bobState.ready);
  await clock.flushMicrotasks();
  const bobPref = bobState.local<string>('persisted', 'who', 'none');
  bobPref.value = 'bob-secret';
  await clock.drive(bobState.enqueue({
    clientOpId: 'bob-op-1',
    door: 'two-way',
    ops: [{ PutNode: { id: 'bob-node', tags: ['bob'], body: { secret: 'bob-only' } } }],
  }));
  await clock.advance(20);

  const logicalOps = new Map<string, LogicalOp>();
  const logicalOrder: LogicalOp[] = [];
  const committedOpIds = new Set<string>();
  const probedCommittedOpIds = new Set<string>();
  const opIdToLogical = new Map<string, string>();
  const commitSequence: string[] = [];

  interface PendingCommit {
    readonly tabId: string;
    readonly logicalId: string;
    readonly clientOpId: string;
    readonly abort: () => void;
  }
  const inFlightCommits = new Set<PendingCommit>();

  interface SimTab {
    readonly id: string;
    readonly owner: number;
    readonly state: StateController;
    readonly idb: IdbStorage;
    readonly queue: ReturnType<typeof createQueue>;
    readonly qAc: AbortController;
    readonly query: ReadonlySignal<QueryResult<NodeRecord>>;
    offline: boolean;
    alive: boolean;
    emit: ((ev: InboundSyncEvent) => void) | null;
    heldDeltas: InboundSyncEvent[];
    reconnectSse: () => void;
  }

  const tabs: SimTab[] = [];

  const isTabOffline = (t: SimTab) => globalOffline || t.offline;

  const sleepAbortable = (ms: number, sig: AbortSignal): Promise<boolean> => {
    if (sig.aborted) return Promise.resolve(false);
    if (ms <= 0) return Promise.resolve(true);
    return new Promise<boolean>((resolve) => {
      const onAb = () => { clearTimeout(tm); resolve(false); };
      const tm = setTimeout(() => { sig.removeEventListener('abort', onAb); resolve(true); }, ms);
      sig.addEventListener('abort', onAb, { once: true });
    });
  };

  const spawnTab = async (reason: string): Promise<SimTab> => {
    const num = nextTabNum++;
    const tabId = `T${num}`;
    const owner = num;
    const tIdb = createIdbStorage({
      instanceId,
      principalHash,
      storeId,
      indexedDB: idb.factory,
    });
    const tQueue = createQueue({ host: clock.queueHost() });
    const qAc = new AbortController();
    let subAc: AbortController | null = null;
    let lastCursor: SyncCursor | null = null;
    let outerSig: AbortSignal | null = null;

    const tabRef: SimTab = {
      id: tabId,
      owner,
      state: null as unknown as StateController,
      idb: tIdb,
      queue: tQueue,
      qAc,
      query: null as unknown as ReadonlySignal<QueryResult<NodeRecord>>,
      offline: false,
      alive: true,
      emit: null,
      heldDeltas: [],
      reconnectSse: () => {
        if (!tabRef.alive || !tabRef.emit || !outerSig || outerSig.aborted) return;
        subAc?.abort();
        const myAc = subAc = new AbortController();
        const sinceSeq = tabRef.state.sync.peek().lastSeq;
        const cur: SyncCursor = {
          storeId,
          storeUid: lastCursor?.storeUid ?? null,
          schemaVersion: 2,
          sinceSeq,
        };
        server.connect(cur, (ev) => {
          if (!tabRef.alive || myAc.signal.aborted || outerSig!.aborted) return;
          if (isTabOffline(tabRef)) return;
          deliverEv(ev);
        }, myAc.signal);
      },
    };

    const deliverEv = (ev: InboundSyncEvent) => {
      if (!tabRef.alive || !tabRef.emit) return;
      if (ev.kind === 'delta') {
        if (holdSse) {
          tabRef.heldDeltas.push(ev);
          return;
        }
        if (faultsEnabled) {
          const r = rng.next();
          if (r < 0.08) {
            // Drop delta to induce an SSE txSeq gap.
            stats.sseGaps++;
            log(`${tabId} drop-delta seq=${ev.lastSeq}`);
            return;
          }
          if (r < 0.16) {
            // Hold briefly to reorder with subsequent deltas.
            tabRef.heldDeltas.push(ev);
            setTimeout(() => {
              const idx = tabRef.heldDeltas.indexOf(ev);
              if (idx >= 0) {
                tabRef.heldDeltas.splice(idx, 1);
                if (tabRef.alive && !isTabOffline(tabRef)) tabRef.emit?.(ev);
              }
            }, rng.int(5, 40));
            return;
          }
          if (r < 0.22) {
            // Duplicate delta delivery.
            tabRef.emit(ev);
            tabRef.emit(cloneVal(ev));
            return;
          }
        }
      }
      tabRef.emit(ev);
    };

    const transport: SyncTransport = {
      connect(cursor, onEvent, signal) {
        lastCursor = cursor;
        outerSig = signal;
        tabRef.emit = onEvent;
        subAc?.abort();
        const myAc = subAc = new AbortController();
        signal.addEventListener('abort', () => myAc.abort(), { once: true });
        if (isTabOffline(tabRef)) {
          queueMicrotask(() => {
            if (!signal.aborted && tabRef.alive) onEvent({ kind: 'status', state: 'offline', silent: false });
          });
          return;
        }
        server.connect(cursor, (ev) => {
          if (!tabRef.alive || myAc.signal.aborted || signal.aborted) return;
          if (isTabOffline(tabRef)) return;
          deliverEv(ev);
        }, myAc.signal);
      },
      async read(sid, query: TransportReadQuery, signal): Promise<TransportReadResult> {
        if (faultsEnabled && rng.chance(0.3)) {
          const ok = await sleepAbortable(rng.int(1, 15), signal);
          if (!ok) throw new DOMException('Aborted', 'AbortError');
        }
        if (!tabRef.alive || isTabOffline(tabRef)) throw new Error('offline read');
        if (faultsEnabled && failReadsLeft > 0) {
          failReadsLeft--;
          log(`${tabId} fail-read`);
          throw new Error('transient 503 read');
        }
        return await server.read(sid, query, signal) as TransportReadResult;
      },
      async commit(req, signal): Promise<TransportCommitResult> {
        const info = extractLogical(req.ops);
        const lop = info ? logicalOps.get(info.logicalId) : undefined;
        if (lop) {
          opIdToLogical.set(req.clientOpId, lop.logicalId);
          if (lop.firstAttemptOrder < 0) lop.firstAttemptOrder = ++attemptCounter;
          if (lop.permFailSeen) lop.attemptsAfterPermFail++;
          if (committedOpIds.has(req.clientOpId)) {
            repostAfterKnownCommit++;
            log(`${tabId} REPOST-AFTER-COMMIT ${lop.logicalId} opId=${req.clientOpId}`);
          }
          if (req.clientOpId !== lop.initialOpId && lop.kind === 'patch_disjoint') {
            stats.rebased++;
          }
        }
        if (!tabRef.alive || isTabOffline(tabRef)) {
          return { ok: false, kind: 'network', message: 'offline', sent: false };
        }

        const localAc = new AbortController();
        const onSig = () => localAc.abort();
        signal.addEventListener('abort', onSig, { once: true });
        const pc: PendingCommit = {
          tabId,
          logicalId: lop?.logicalId ?? req.clientOpId,
          clientOpId: req.clientOpId,
          abort: () => localAc.abort(),
        };
        inFlightCommits.add(pc);
        activeCommits++;
        if (activeCommits > maxActiveCommits) maxActiveCommits = activeCommits;

        try {
          const latency = faultsEnabled ? rng.int(1, 35) : rng.int(0, 3);
          const okWait = await sleepAbortable(latency, localAc.signal);
          if (!okWait || !tabRef.alive) {
            return { ok: false, kind: 'network', message: 'aborted/crashed', sent: true };
          }
          if (isTabOffline(tabRef)) {
            return { ok: false, kind: 'network', message: 'dropped offline', sent: true };
          }

          if (faultsEnabled && lop) {
            if (lop.dropBeforeLeft > 0) {
              lop.dropBeforeLeft--;
              log(`${tabId} drop-before ${lop.logicalId}`);
              return { ok: false, kind: 'network', message: 'dropped before server', sent: false };
            }
            if (lop.authFailLeft > 0) {
              lop.authFailLeft--;
              const sent = rng.chance(0.5);
              log(`${tabId} 401 ${lop.logicalId} sent=${sent}`);
              return { ok: false, kind: 'auth_required', message: '401 unauthorized', sent };
            }
            if (lop.transientFailLeft > 0) {
              lop.transientFailLeft--;
              const withRa = rng.chance(0.5);
              const retryAfterMs = withRa ? rng.int(120, 600) : undefined;
              log(`${tabId} 5xx ${lop.logicalId} ra=${retryAfterMs ?? 'jitter'}`);
              return {
                ok: false,
                kind: 'backend',
                message: '503 transient',
                sent: true,
                ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
              };
            }
          }

          if (lop?.permFail) {
            lop.permFailSeen = true;
            log(`${tabId} 4xx-${lop.permFail} ${lop.logicalId}`);
            return { ok: false, kind: lop.permFail, message: `permanent ${lop.permFail}`, sent: true };
          }

          const res = await server.commit(req, seedAc.signal);
          if (res.ok && !res.deduplicated && lop) {
            lop.appliedCount++;
            lop.commitOrder = ++commitCounter;
            lop.committedRev = info!.rev;
            lop.committedAtSeq = res.headSeq;
            committedOpIds.add(req.clientOpId);
            commitSequence.push(lop.logicalId);
            const tag = req.clientOpId === lop.initialOpId ? req.clientOpId : 'rebased';
            log(`${tabId} commit-ok ${lop.logicalId} rev=${info!.rev} seq=${res.headSeq} op=${tag}`);
          } else if (!res.ok) {
            log(`${tabId} commit-err ${lop?.logicalId ?? req.clientOpId} kind=${res.kind}`);
          }

          if (res.ok && faultsEnabled && lop && lop.dropAfterCommitLeft > 0) {
            lop.dropAfterCommitLeft--;
            lop.knownCommittedBeforeRetry = true;
            stats.dropAfterCommit++;
            log(`${tabId} drop-after-commit ${lop.logicalId}`);
            return { ok: false, kind: 'network', message: 'timeout after commit', sent: true };
          }

          if (res.ok && faultsEnabled && rng.chance(0.2)) {
            const okTail = await sleepAbortable(rng.int(1, 20), localAc.signal);
            if (!okTail || !tabRef.alive) {
              if (lop) {
                lop.knownCommittedBeforeRetry = true;
                stats.dropAfterCommit++;
              }
              return { ok: false, kind: 'network', message: 'crashed after commit', sent: true };
            }
          }
          return res as TransportCommitResult;
        } finally {
          signal.removeEventListener('abort', onSig);
          inFlightCommits.delete(pc);
          activeCommits--;
        }
      },
      async probeOp(sid, clientOpId, signal): Promise<OpProbeResult> {
        if (faultsEnabled && rng.chance(0.3)) {
          const ok = await sleepAbortable(rng.int(1, 12), signal);
          if (!ok) throw new DOMException('Aborted', 'AbortError');
        }
        if (!tabRef.alive || isTabOffline(tabRef)) throw new Error('offline probe');
        const lid = opIdToLogical.get(clientOpId);
        const lop = lid ? logicalOps.get(lid) : undefined;
        if (faultsEnabled && lop) {
          if (lop.probeFailLeft > 0) {
            lop.probeFailLeft--;
            log(`${tabId} probe-err ${lop.logicalId}`);
            throw new Error('probe 502');
          }
          if (lop.probePendingLeft > 0) {
            lop.probePendingLeft--;
            log(`${tabId} probe-pending ${lop.logicalId}`);
            return { status: 'pending', committed: false };
          }
        }
        const r = await server.probeOp!(sid, clientOpId, seedAc.signal);
        if (r.status === 'committed' && !probedCommittedOpIds.has(clientOpId)) {
          probedCommittedOpIds.add(clientOpId);
          stats.probeRecovered++;
          log(`${tabId} probe-committed ${lid ?? clientOpId}`);
        }
        return r;
      },
    };

    const locks = createLeaderLock(
      useLeaseLock
        ? { locks: null, storage: localStorage, leaseTtlMs, tabId }
        : { locks: webLocks.forTab(tabId), tabId },
    );

    const state = clock.withOwner(owner, () => createState({
      transport,
      storage: tIdb,
      queue: tQueue,
      instanceId,
      principalHash,
      storeId,
      channelFactory: bus.factory,
      url: null,
      retryBaseMs: 25,
      reconnectMaskMs: 80,
      gapHoldMs: 60,
      checkpointDebounceMs: 120,
      now: () => clock.nowMs,
      random: () => rng.next(),
      locks,
    }));
    (tabRef as { state: StateController }).state = state;
    await clock.drive(state.ready);
    (tabRef as { query: ReadonlySignal<QueryResult<NodeRecord>> }).query = state.query(
      { kind: 'nodes', orderBy: { field: 'id', dir: 'asc' } },
      { signal: qAc.signal },
    );
    tabs.push(tabRef);
    log(`spawn ${tabId} (${reason}) lease=${useLeaseLock}`);
    return tabRef;
  };

  const crashTab = (tab: SimTab, reason: string) => {
    if (!tab.alive) return;
    const wasLeader = [...inFlightCommits].some((c) => c.tabId === tab.id) || webLocks.holderOf(lockName) === tab.id;
    if (wasLeader) stats.leaderCrashes++;
    tab.alive = false;
    tab.heldDeltas.length = 0;
    const idx = tabs.indexOf(tab);
    if (idx >= 0) tabs.splice(idx, 1);
    tab.qAc.abort();
    tab.state.dispose();
    tab.queue.dispose();
    for (const pc of [...inFlightCommits]) {
      if (pc.tabId === tab.id) pc.abort();
    }
    if (!useLeaseLock) webLocks.crashTab(tab.id);
    clock.killOwner(tab.owner);
    log(`crash ${tab.id} (${reason}) wasLeader=${wasLeader}`);
  };

  const currentOpIdFor = (tab: SimTab, lop: LogicalOp): string => {
    for (const e of tab.state.outbox.peek()) {
      const info = extractLogical(e.ops);
      if (info?.logicalId === lop.logicalId) return e.clientOpId;
    }
    return lop.initialOpId;
  };

  const enqueueOn = async (
    tab: SimTab,
    kind: LogicalOp['kind'],
    opts?: { permFail?: CommitErrorKind | null; depCandidates?: LogicalOp[]; useMutate?: boolean },
  ): Promise<LogicalOp | null> => {
    if (!tab.alive) return null;
    if (kind === 'one_way' && tab.state.sync.peek().phase !== 'live') return null;
    const n = nextOpNum++;
    const logicalId = `L${n}`;
    const initialOpId = `op-${n}`;
    const deps: string[] = [];
    const depOpIds: string[] = [];
    const cands = opts?.depCandidates ?? logicalOrder.filter((o) => !o.cancelled && o.kind !== 'one_way');
    if (cands.length && kind !== 'one_way' && rng.chance(0.55)) {
      const k = rng.int(1, Math.min(3, cands.length));
      for (let i = 0; i < k; i++) {
        const pick = cands[rng.int(Math.max(0, cands.length - 8), cands.length - 1)]!;
        if (!deps.includes(pick.logicalId)) {
          deps.push(pick.logicalId);
          depOpIds.push(currentOpIdFor(tab, pick));
        }
      }
    }
    const permFail = opts?.permFail ?? null;
    const lop: LogicalOp = {
      logicalId,
      initialOpId,
      kind,
      nodeId: kind === 'put' || kind === 'one_way' ? `n-${logicalId}` : 'doc-shared',
      ...(kind === 'patch_disjoint' ? { field: `f_${logicalId}` } : kind === 'patch_hot' ? { field: 'hot' } : {}),
      deps,
      permFail,
      rev: 1,
      cancelled: false,
      permFailSeen: false,
      attemptsAfterPermFail: 0,
      firstAttemptOrder: -1,
      commitOrder: -1,
      appliedCount: 0,
      committedRev: null,
      committedAtSeq: null,
      knownCommittedBeforeRetry: false,
      probePendingLeft: kind !== 'one_way' && rng.chance(0.2) ? 1 : 0,
      probeFailLeft: kind !== 'one_way' && rng.chance(0.2) ? 1 : 0,
      transientFailLeft: kind !== 'one_way' && rng.chance(0.35) ? rng.int(1, 2) : 0,
      dropAfterCommitLeft: rng.chance(kind === 'one_way' ? 0.6 : 0.25) ? 1 : 0,
      dropBeforeLeft: rng.chance(0.15) ? 1 : 0,
      authFailLeft: kind !== 'one_way' && rng.chance(0.06) ? 1 : 0,
      enqueueSeq: n,
    };

    const ops: CommitOp[] = kind === 'put' || kind === 'one_way'
      ? [{ PutNode: { id: lop.nodeId, tags: ['sim', 'alice'], body: { logicalId, rev: 1, principal: 'alice' } } }]
      : [{ PatchNode: { id: 'doc-shared', patch: { [lop.field!]: `val:${logicalId}:1` } } }];

    // For patch_disjoint / patch_hot, pass explicit NodeVersion so ops don't silently fold into an
    // earlier queued patch (keeping each logicalId individually observable for causal/rebase checks).
    const docVer = tab.state.node('doc-shared').peek()?.version ?? 1;
    const preconditions = kind === 'patch_disjoint' || kind === 'patch_hot'
      ? [{ NodeVersion: { id: 'doc-shared', expected: docVer } }]
      : [];

    logicalOps.set(logicalId, lop);
    logicalOrder.push(lop);
    opIdToLogical.set(initialOpId, logicalId);
    log(`${tab.id} enq ${logicalId} kind=${kind} deps=[${deps.join(',')}] pf=${permFail ?? '-'}`);

    try {
      if (opts?.useMutate) {
        const p = tab.state.mutate({
          clientOpId: initialOpId,
          door: kind === 'one_way' ? 'one-way' : 'two-way',
          dependsOn: depOpIds,
          preconditions,
          ops,
        });
        p.catch(() => {});
        await clock.flushMicrotasks(1);
      } else {
        await tab.state.enqueue({
          clientOpId: initialOpId,
          door: kind === 'one_way' ? 'one-way' : 'two-way',
          dependsOn: depOpIds,
          preconditions,
          ops,
        });
      }
      return lop;
    } catch (e) {
      // Only expected if one-way while raw !== live, or tab disposed during await.
      if (e instanceof StateError && (e.code === 'E_OFFLINE_ONE_WAY' || e.code === 'E_AUTH_REQUIRED' || e.code === 'E_DISPOSED')) {
        lop.cancelled = true;
        return null;
      }
      throw e;
    }
  };

  try {
    const t1 = await spawnTab('init');
    await clock.advance(30);
    const alicePref = t1.state.local<string>('persisted', 'who', 'none');
    alicePref.value = 'alice-secret';

    // Verify self-cycle rejection.
    await assert.rejects(
      t1.state.enqueue({
        clientOpId: 'cyc-self',
        door: 'two-way',
        dependsOn: ['cyc-self'],
        ops: [{ PutNode: { id: 'n-cyc', body: {} } }],
      }),
      (e: unknown) => e instanceof StateError && e.code === 'E_CYCLE_DEP',
    );

    const permKinds: readonly CommitErrorKind[] = ['validation', 'permission', 'vetoed', 'idempotency', 'depth'];
    const steps = rng.int(40, 58);

    for (let step = 0; step < steps; step++) {
      if (!tabs.length) {
        stats.coldReloads++;
        await spawnTab('cold-reload');
      }
      const tab = rng.pick(tabs);
      const roll = rng.next();

      if (roll < 0.24) {
        // Enqueue standard PutNode (occasionally permanent 4xx).
        const pf = rng.chance(0.14) ? rng.pick(permKinds) : null;
        await clock.drive(enqueueOn(tab, 'put', { permFail: pf, useMutate: rng.chance(0.25) }));
      } else if (roll < 0.32) {
        // Enqueue disjoint patch (auto-rebase candidate) + bump server doc on another field.
        if (rng.chance(0.6)) {
          extCounter++;
          await server.commit({
            storeId,
            clientOpId: `ext-${extCounter}`,
            preconditions: [],
            ops: [{ PatchNode: { id: 'doc-shared', patch: { ext: extCounter } } }],
          }, seedAc.signal);
        }
        const p = await clock.drive(enqueueOn(tab, 'patch_disjoint'));
        if (p && rng.chance(0.6) && tab.alive) {
          await clock.drive(enqueueOn(tab, 'put', { depCandidates: [p] }));
        }
      } else if (roll < 0.37) {
        // Enqueue conflicting hot-field patch (only if no other unresolved hot patch is queued).
        const hasHot = logicalOrder.some((o) => o.kind === 'patch_hot' && !o.cancelled && o.appliedCount === 0);
        if (!hasHot) {
          const p = await clock.drive(enqueueOn(tab, 'patch_hot'));
          if (p && rng.chance(0.7)) {
            extCounter++;
            await server.commit({
              storeId,
              clientOpId: `ext-hot-${extCounter}`,
              preconditions: [],
              ops: [{ PatchNode: { id: 'doc-shared', patch: { hot: `srv-${extCounter}` } } }],
            }, seedAc.signal);
          }
        }
      } else if (roll < 0.42) {
        // Concurrent multi-tab enqueue before BroadcastChannel settles!
        if (tabs.length < 2) await spawnTab('for-concurrent');
        const a = tabs[0]!;
        const b = tabs[1]!;
        stats.concurrentEnqueues++;
        const pA = enqueueOn(a, 'put');
        const pB = enqueueOn(b, 'put');
        await clock.drive(Promise.all([pA, pB]));
      } else if (roll < 0.48) {
        // editQueued or cancelQueued on an unsent queued PutNode.
        const queuedPuts = tab.state.outbox.peek().filter((e) => {
          const info = extractLogical(e.ops);
          const lop = info ? logicalOps.get(info.logicalId) : undefined;
          return e.status === 'queued' && e.attempts === 0 && lop?.kind === 'put';
        });
        if (queuedPuts.length) {
          const target = rng.pick(queuedPuts);
          const info = extractLogical(target.ops)!;
          const lop = logicalOps.get(info.logicalId)!;
          if (rng.chance(0.5)) {
            const nextRev = lop.rev + 1;
            const res = await clock.drive(tab.state.editQueued(target.clientOpId, {
              ops: [{ PutNode: { id: lop.nodeId, tags: ['sim', 'alice'], body: { logicalId: lop.logicalId, rev: nextRev, principal: 'alice' } } }],
            }));
            if (res.ok) {
              lop.rev = nextRev;
              stats.edited++;
              log(`${tab.id} edit-ok ${lop.logicalId} rev=${nextRev}`);
            }
          } else {
            const cascade = rng.chance(0.7);
            const res = await clock.drive(tab.state.cancelQueued(target.clientOpId, { cascade }));
            if (res.ok) {
              for (const ce of res.cancelled) {
                const ci = extractLogical(ce.ops);
                const clop = ci ? logicalOps.get(ci.logicalId) : undefined;
                if (clop) {
                  clop.cancelled = true;
                  stats.cancelled++;
                }
              }
              log(`${tab.id} cancel-ok ${lop.logicalId} count=${res.cancelled.length}`);
            }
          }
        }
      } else if (roll < 0.52) {
        // one-way op: rejected offline, at-most-once online.
        if (isTabOffline(tab) && tab.state.sync.peek().phase !== 'live') {
          await assert.rejects(
            tab.state.enqueue({
              clientOpId: `ow-off-${step}`,
              door: 'one-way',
              ops: [{ PutNode: { id: `n-ow-off-${step}`, body: {} } }],
            }),
            (e: unknown) => e instanceof StateError && (e.code === 'E_OFFLINE_ONE_WAY' || e.code === 'E_AUTH_REQUIRED'),
          );
        } else {
          await clock.drive(enqueueOn(tab, 'one_way'));
        }
      } else if (roll < 0.62) {
        // Toggle global or per-tab offline/online.
        if (rng.chance(0.6)) {
          globalOffline = !globalOffline;
          log(`net globalOffline=${globalOffline}`);
          for (const t of tabs) {
            if (isTabOffline(t)) t.emit?.({ kind: 'status', state: 'offline', silent: false });
            else t.reconnectSse();
          }
          if (!globalOffline) windowEvents.dispatchEvent(new Event('online'));
        } else {
          tab.offline = !tab.offline;
          log(`net ${tab.id}.offline=${tab.offline}`);
          if (isTabOffline(tab)) tab.emit?.({ kind: 'status', state: 'offline', silent: false });
          else tab.reconnectSse();
        }
      } else if (roll < 0.70) {
        // SSE faults: hold/release deltas, compact events, external write, or transient resync read fail.
        const sub = rng.next();
        if (sub < 0.35) {
          holdSse = !holdSse;
          log(`sse hold=${holdSse}`);
          if (!holdSse) {
            for (const t of tabs) {
              const batch = t.heldDeltas.splice(0);
              for (const ev of batch) if (!isTabOffline(t)) t.emit?.(ev);
            }
          }
        } else if (sub < 0.7) {
          extCounter++;
          await server.commit({
            storeId,
            clientOpId: `ext-gap-${extCounter}`,
            preconditions: [],
            ops: [{ PutNode: { id: `ext-n-${extCounter}`, tags: ['ext'], body: { v: extCounter } } }],
          }, seedAc.signal);
          const head = server.inspect().headSeq;
          server.compactEvents(head);
          stats.sseGaps++;
          if (rng.chance(0.3)) failReadsLeft = 1;
          log(`sse compact floor=${head} failReads=${failReadsLeft}`);
          if (!isTabOffline(tab)) tab.reconnectSse();
        } else {
          if (rng.chance(0.35)) failReadsLeft = 1;
          stats.sseGaps++;
          log(`sse trigger-resync failReads=${failReadsLeft}`);
          server.triggerResync(rng.chance(0.8) ? 'gap_exceeded' : 'cursor_ahead');
        }
      } else if (roll < 0.80) {
        // Multi-tab spawn, leader crash, or full cold reload.
        const sub = rng.next();
        if (sub < 0.45 && tabs.length < 3) {
          await spawnTab('scale-up');
        } else if (sub < 0.82 && tabs.length >= 1) {
          const inflightTabId = [...inFlightCommits][0]?.tabId ?? webLocks.holderOf(lockName);
          const victim = tabs.find((t) => t.id === inflightTabId) ?? tab;
          // Ensure any queued IDB writes from already-awaited enqueues finish; mutate() may be in-flight.
          crashTab(victim, 'failover');
          if (!tabs.length) {
            stats.coldReloads++;
            await spawnTab('post-crash');
          }
        } else {
          for (const t of [...tabs]) crashTab(t, 'cold-all');
          stats.coldReloads++;
          await spawnTab('cold-reload');
        }
      } else if (roll < 0.85) {
        // Resume auth / retryNow / flushCheckpoint.
        for (const t of tabs) {
          if (t.state.sync.peek().authRequired) t.state.resumeAuth();
          else if (rng.chance(0.5)) t.state.retryNow();
          else void t.state.flushCheckpoint();
        }
      } else {
        // Advance virtual clock and check retire() barrier while SSE is held.
        await clock.advance(rng.int(1, 220));
      }

      // Check retire() barrier invariant on every live tab.
      for (const t of tabs) {
        const lseq = t.state.sync.peek().lastSeq;
        for (const e of t.state.outbox.peek()) {
          if (e.status === 'acked') {
            assert.ok(e.ackSeq !== undefined && lseq < e.ackSeq, `${t.id} kept acked ${e.clientOpId} with ackSeq=${e.ackSeq} <= lastSeq=${lseq}`);
            stats.retireHeld++;
          }
        }
      }

      // Small tick between steps so timers/microtasks interleave naturally.
      if (rng.chance(0.65)) await clock.advance(rng.int(0, 45));
    }

    // -----------------------------------------------------------------------
    // Quiescence / recovery phase: heal network & faults, drain, converge.
    // -----------------------------------------------------------------------
    log('--- HEAL ---');
    faultsEnabled = false;
    globalOffline = false;
    failReadsLeft = 0;
    holdSse = false;
    if (!tabs.length) await spawnTab('heal-spawn');
    for (const t of tabs) {
      t.offline = false;
      t.heldDeltas.length = 0;
      if (t.state.sync.peek().authRequired) t.state.resumeAuth();
      else t.reconnectSse();
      t.state.retryNow();
    }
    windowEvents.dispatchEvent(new Event('online'));
    await clock.advance(200);

    // Resolve conflicts & check unknown one-way ops in bounded rounds.
    for (let round = 0; round < 30; round++) {
      let acted = false;
      for (const t of tabs) {
        if (t.state.sync.peek().authRequired) {
          t.state.resumeAuth();
          acted = true;
        }
        for (const e of t.state.outbox.peek()) {
          if (e.status === 'conflict') {
            const info = extractLogical(e.ops);
            log(`${t.id} resolve-conflict ${info?.logicalId ?? e.clientOpId}`);
            void t.state.resolveConflict(e.clientOpId, 'keep-mine').catch(() => {});
            stats.conflictsResolved++;
            acted = true;
          } else if (e.status === 'unknown') {
            const info = extractLogical(e.ops);
            const lop = info ? logicalOps.get(info.logicalId) : undefined;
            await clock.drive(t.state.checkUnknown(e.clientOpId));
            if (lop?.kind === 'one_way') {
              stats.oneWayChecked++;
              // If the one-way op truly never reached the server, it legitimately stays `unknown` (at-most-once).
            }
            acted = true;
          }
        }
      }
      await clock.advance(500);
      for (const t of tabs) t.state.retryNow();
      await clock.advance(1_000);
      const anyActive = tabs.some((t) => {
        const ob = t.state.outbox.peek();
        return ob.some((e) => e.status === 'inflight' || e.status === 'acked' || e.status === 'conflict')
          || t.state.sync.peek().lastSeq < server.inspect().headSeq;
      });
      if (!acted && !anyActive) {
        // Also check if any queued op is still runnable (not blocked by failed/unknown).
        const hasRunnable = tabs.some((t) => {
          const ob = t.state.outbox.peek();
          const byId = new Map(ob.map((e) => [e.clientOpId, e]));
          return ob.some((e) => e.status === 'queued' && e.dependsOn.every((d) => !byId.has(d)));
        });
        if (!hasRunnable) break;
      }
    }

    // -----------------------------------------------------------------------
    // Assert global invariants.
    // -----------------------------------------------------------------------
    if (!useLeaseLock) {
      assert.ok(webLocks.maxConcurrent <= 1, `Web Locks violated mutual exclusion: ${webLocks.maxConcurrent}`);
      assert.ok(maxActiveCommits <= 1, `Concurrent commits under Web Locks: ${maxActiveCommits}`);
    }
    assert.equal(repostAfterKnownCommit, 0, `Expected 0 blind re-POSTs after known commit, got ${repostAfterKnownCommit}`);

    // Compute transitive blocked set from permanent-4xx failed ops (and unresolved unknown one-way ops).
    const blocked = new Set<string>();
    let changed = true;
    while (changed) {
      changed = false;
      for (const lop of logicalOrder) {
        if (lop.cancelled || blocked.has(lop.logicalId)) continue;
        if (lop.permFail || lop.deps.some((d) => blocked.has(d))) {
          blocked.add(lop.logicalId);
          changed = true;
        }
      }
    }

    // Detect out-of-order retry (earlier-enqueued op committed after later-enqueued op).
    for (let i = 0; i < commitSequence.length; i++) {
      const a = logicalOps.get(commitSequence[i]!)!;
      for (let j = i + 1; j < commitSequence.length; j++) {
        const b = logicalOps.get(commitSequence[j]!)!;
        if (a.enqueueSeq > b.enqueueSeq && b.firstAttemptOrder >= 0 && b.firstAttemptOrder < a.firstAttemptOrder) {
          stats.outOfOrderRetries++;
        }
      }
    }

    for (const lop of logicalOrder) {
      if (lop.cancelled) {
        assert.equal(lop.appliedCount, 0, `Cancelled op ${lop.logicalId} was committed!`);
        continue;
      }
      if (lop.kind === 'one_way') {
        assert.ok(lop.appliedCount <= 1, `one-way op ${lop.logicalId} applied ${lop.appliedCount} times!`);
        if (lop.appliedCount === 1) stats.committed++;
        continue;
      }
      if (lop.permFail && !lop.deps.some((d) => blocked.has(d))) {
        assert.equal(lop.appliedCount, 0, `4xx op ${lop.logicalId} committed!`);
        assert.equal(lop.permFailSeen, true, `4xx op ${lop.logicalId} was never attempted!`);
        assert.equal(lop.attemptsAfterPermFail, 0, `4xx op ${lop.logicalId} was retried ${lop.attemptsAfterPermFail} times after permanent ${lop.permFail}!`);
        stats.permFailed++;
        continue;
      }
      if (blocked.has(lop.logicalId)) {
        assert.equal(lop.appliedCount, 0, `Blocked dependent ${lop.logicalId} (deps=[${lop.deps.join(',')}]) committed despite failed ancestor!`);
        stats.blockedByFail++;
        continue;
      }
      // Must be committed exactly once with its latest accepted revision.
      assert.equal(lop.appliedCount, 1, `Logical op ${lop.logicalId} (${lop.kind}, deps=[${lop.deps.join(',')}]) appliedCount=${lop.appliedCount} (expected 1)`);
      assert.equal(lop.committedRev, lop.rev, `Logical op ${lop.logicalId} committed rev=${lop.committedRev}, expected edited rev=${lop.rev}`);
      stats.committed++;

      // Strict causal ordering.
      for (const depId of lop.deps) {
        const dep = logicalOps.get(depId)!;
        assert.equal(dep.appliedCount, 1, `Dep ${depId} of committed ${lop.logicalId} not committed`);
        assert.ok(
          dep.commitOrder < lop.commitOrder,
          `Causal violation: ${lop.logicalId} (order=${lop.commitOrder}) committed before dep ${depId} (order=${dep.commitOrder})`,
        );
      }
    }

    // Compare every live tab against authoritative server state.
    const headSeq = server.inspect().headSeq;
    const srvNodesRes = await server.read(storeId, { kind: 'nodes', orderBy: { field: 'id', dir: 'asc' } }, seedAc.signal);
    assert.equal(srvNodesRes.kind, 'nodes');
    const srvById = new Map(srvNodesRes.items.map((n) => [n.id, n]));

    for (const t of tabs) {
      const sy = t.state.sync.peek();
      assert.equal(sy.lastSeq, headSeq, `${t.id} lastSeq=${sy.lastSeq} != server headSeq=${headSeq}`);
      const ob = t.state.outbox.peek();
      for (const e of ob) {
        assert.notEqual(e.status, 'inflight', `${t.id} stuck inflight: ${e.clientOpId}`);
        assert.notEqual(e.status, 'acked', `${t.id} unretired acked: ${e.clientOpId} (ackSeq=${e.ackSeq}, seq=${sy.lastSeq})`);
        assert.notEqual(e.status, 'conflict', `${t.id} unresolved conflict: ${e.clientOpId}`);
        const info = extractLogical(e.ops);
        const lop = info ? logicalOps.get(info.logicalId) : undefined;
        if (e.status === 'queued') {
          assert.ok(
            lop && (blocked.has(lop.logicalId) || lop.kind === 'one_way'),
            `${t.id} stuck queued op ${lop?.logicalId ?? e.clientOpId} deps=[${e.dependsOn.join(',')}]`,
          );
        }
        if (e.status === 'failed') {
          assert.ok(lop && (lop.permFail !== null || lop.kind === 'one_way'), `${t.id} unexpected failed op ${lop?.logicalId ?? e.clientOpId}`);
        }
      }
      // Query must match server exactly (failed ops & blocked dependents must NOT leak into overlay).
      const qItems = t.query.peek().items;
      assert.deepEqual(
        qItems.map((n) => n.id),
        [...srvById.keys()],
        `${t.id} query node IDs diverged from server`,
      );
      for (const item of qItems) {
        const sn = srvById.get(item.id)!;
        assert.equal(item.version, sn.version, `${t.id} node ${item.id} version mismatch`);
        assert.deepEqual(item.body, sn.body, `${t.id} node ${item.id} body mismatch`);
        assert.deepEqual(item.tags, [...sn.tags].sort(), `${t.id} node ${item.id} tags mismatch`);
      }
      // Zero cross-principal leak into alice.
      assert.equal(t.state.node('bob-node').peek(), undefined);
      assert.equal(t.state.node('sib-node').peek(), undefined);
    }

    // Zero cross-principal leak into bob.
    assert.equal(bobState.node('doc-shared').peek(), undefined);
    assert.equal(bobPref.peek(), 'bob-secret');
    assert.ok(bobState.outbox.peek().every((e) => !e.clientOpId.startsWith('op-')));

    // Sign-out wipe: purge alice's state -> bob and inst_b remain intact; reopened alice is empty.
    const purger = tabs[0]!;
    await clock.drive(purger.state.purgeAll());
    await clock.advance(50);
    assert.equal(purger.state.outbox.peek().length, 0);
    assert.equal(purger.state.node('doc-shared').peek(), undefined);
    assert.equal(purger.state.sync.peek().lastSeq, 0);
    const aliceReopen = createIdbStorage({ instanceId, principalHash, storeId, indexedDB: idb.factory });
    const aliceDump = await clock.drive(aliceReopen.load());
    assert.equal(aliceDump.nodes.length, 0, 'alice IDB retained nodes after purgeAll');
    assert.equal(aliceDump.outbox.length, 0, 'alice IDB retained outbox after purgeAll');
    assert.deepEqual(aliceDump.localPersisted, {}, 'alice IDB retained local prefs after purgeAll');
    aliceReopen.close();

    // Bob (different principal, same instance) survived alice's single-DB state.purgeAll().
    assert.equal(bobPref.peek(), 'bob-secret');
    assert.ok(bobState.node('bob-node').peek() !== undefined);

    // Instance-wide sign-out wipes inst_a (alice + bob) while preserving inst_b.
    await clock.drive(purgeInstance(instanceId, { indexedDB: idb.factory, localStorage, sessionStorage }));
    await clock.advance(50);
    const bobDump = await clock.drive(bobIdb.load());
    assert.equal(bobDump.nodes.length, 0);
    assert.deepEqual(bobDump.localPersisted, {});
    const sibDump = await clock.drive(sibIdb.load());
    assert.deepEqual(sibDump.nodes.map((n) => n.id), ['sib-node']);
    assert.equal(sibDump.localPersisted['sib.pref'], 'keep');
    assert.equal(localStorage.getItem('imp-ui-v2:lock:inst_b:ph_alice:default:ob'), '["sib",1]');

    return [...trace];
  } finally {
    for (const t of [...tabs]) {
      t.alive = false;
      t.qAc.abort();
      t.state.dispose();
      t.queue.dispose();
    }
    tabs.length = 0;
    bobState.dispose();
    bobQueue.dispose();
    sibIdb.close();
  }
}

// ---------------------------------------------------------------------------
// Suite 2: `StoreTransport` HTTP 4xx vs 408/429/5xx/202 retry simulation.
// ---------------------------------------------------------------------------

async function runStoreHttpSimulation(env: SimEnv): Promise<void> {
  const { clock, rng, log } = env;
  const permStatuses = [400, 403, 404, 413, 415, 422, 508] as const;
  const transientStatuses = [202, 408, 429, 500, 502, 503, 504] as const;

  interface Plan {
    id: string;
    permanent: number | null;
    permMsg?: string;
    transients: number[];
    commitAfterTransient: boolean;
    authOnce: boolean;
    attempts: number;
    committedSeq: number | null;
  }

  const plans = new Map<string, Plan>();
  const count = rng.int(10, 18);
  for (let i = 1; i <= count; i++) {
    const id = `http-${i}`;
    const isPerm = rng.chance(0.45);
    const permanent = isPerm ? rng.pick(permStatuses) : null;
    const permMsg = permanent === 403 ? (rng.chance(0.5) ? 'permission denied: rbac' : 'vetoed by policy') : `err ${permanent}`;
    const transients: number[] = [];
    const tc = rng.int(0, 2);
    for (let j = 0; j < tc; j++) transients.push(rng.pick(transientStatuses));
    plans.set(id, {
      id,
      permanent,
      permMsg,
      transients,
      commitAfterTransient: !isPerm && transients.length > 0 && rng.chance(0.35),
      authOnce: i === 1 && rng.chance(0.5),
      attempts: 0,
      committedSeq: null,
    });
  }

  let headSeq = 0;
  let emitSse: ((ev: InboundSyncEvent) => void) | null = null;
  const fakeFetch: typeof fetch = async (input, init) => {
    const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, 'https://imp.test');
    if (url.pathname === '/api/commit') {
      const body = JSON.parse(String(init?.body ?? '{}')) as { client_op_id: string };
      const p = plans.get(body.client_op_id)!;
      p.attempts++;
      if (p.authOnce) {
        p.authOnce = false;
        log(`http ${p.id} -> 401`);
        return new Response(JSON.stringify({ error: 'expired' }), { status: 401 });
      }
      if (p.transients.length) {
        const st = p.transients.shift()!;
        if (p.commitAfterTransient && p.transients.length === 0) {
          p.committedSeq = ++headSeq;
        }
        log(`http ${p.id} -> ${st} (committed=${p.committedSeq ?? '-'})`);
        const headers: Record<string, string> = { 'content-type': 'application/json' };
        if (st === 429) headers['retry-after'] = '1';
        return new Response(JSON.stringify({ error: `transient ${st}` }), { status: st, headers });
      }
      if (p.permanent !== null) {
        log(`http ${p.id} -> perm ${p.permanent}`);
        return new Response(JSON.stringify({ error: p.permMsg }), { status: p.permanent });
      }
      assert.equal(p.committedSeq, null, `Duplicate POST for already-committed ${p.id}`);
      p.committedSeq = ++headSeq;
      log(`http ${p.id} -> 200 seq=${p.committedSeq}`);
      const seq = p.committedSeq;
      queueMicrotask(() => emitSse?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [p.id] }));
      return new Response(JSON.stringify({ head_seq: seq }), { status: 200 });
    }
    if (url.pathname.startsWith('/api/ops/')) {
      const id = decodeURIComponent(url.pathname.slice('/api/ops/'.length));
      const p = plans.get(id);
      if (p?.committedSeq !== null && p?.committedSeq !== undefined) {
        const seq = p.committedSeq;
        queueMicrotask(() => emitSse?.({ kind: 'delta', storeId: 'default', txSeq: seq, lastSeq: seq, ops: [], echoedOpIds: [id] }));
        return new Response(JSON.stringify({ status: 'committed', seq }), { status: 200 });
      }
      return new Response(JSON.stringify({ code: 'E_OP_NOT_FOUND' }), { status: 404 });
    }
    return new Response(JSON.stringify({ nodes: [], as_of_seq: headSeq }), { status: 200 });
  };

  const storeTr = createStoreTransport({
    baseUrl: 'https://imp.test',
    useSharedWorker: false,
    fetch: fakeFetch,
    random: () => rng.next(),
  });
  const queue = createQueue({ host: clock.queueHost() });
  const wl = makeSimWebLocks();
  const state = createState({
    transport: {
      connect(_c, onEv) {
        emitSse = onEv;
        queueMicrotask(() => {
          onEv({ kind: 'hello', storeId: 'default', storeUid: 'u-http', schemaVersion: 1, headSeq, lastTxSeq: headSeq });
        });
      },
      read: async () => ({ kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: headSeq }),
      commit: (req, sig) => storeTr.commit(req, sig),
      probeOp: (sid, id, sig) => storeTr.probeOp!(sid, id, sig),
    },
    queue,
    channelFactory: null,
    url: null,
    retryBaseMs: 20,
    now: () => clock.nowMs,
    random: () => rng.next(),
    locks: createLeaderLock({ locks: wl.forTab('h1'), tabId: 'h1' }),
  });

  try {
    await state.ready;
    await clock.flushMicrotasks();
    for (const p of plans.values()) {
      await state.enqueue({
        clientOpId: p.id,
        door: 'two-way',
        preconditions: [],
        ops: [{ PutNode: { id: `n-${p.id}`, body: { id: p.id } } }],
      });
    }
    for (let i = 0; i < 20; i++) {
      await clock.advance(1_500);
      if (state.sync.peek().authRequired) {
        storeTr.resumeAuth();
        state.resumeAuth();
      }
    }
    const obById = new Map(state.outbox.peek().map((e) => [e.clientOpId, e]));
    for (const p of plans.values()) {
      const e = obById.get(p.id);
      if (p.permanent !== null) {
        assert.equal(e?.status, 'failed', `HTTP ${p.permanent} for ${p.id} should be permanent failed, got ${e?.status} (attempts=${p.attempts})`);
        assert.equal(p.committedSeq, null);
      } else {
        assert.ok(p.committedSeq !== null, `Transient-only ${p.id} never committed (status=${e?.status})`);
        assert.ok(!e || e.status === 'acked', `Transient-only ${p.id} stuck in ${e?.status}`);
      }
    }
  } finally {
    state.dispose();
    storeTr.close();
    queue.dispose();
  }
}

// ---------------------------------------------------------------------------
// Suite 3: `clients/web/core/idb.ts` read-through, LRU, quota cascade & wipe simulation.
// ---------------------------------------------------------------------------

async function runIdbSimulation(env: SimEnv): Promise<string[]> {
  const { clock, rng, trace, log } = env;
  const degradedMode = rng.chance(0.25);
  let openDelayMs = 0;
  let commitDelayMs = 0;
  const idb = makeSimIdb({
    openDelay: () => openDelayMs,
    txCommitDelay: () => commitDelayMs,
  });
  const ls = makeSimStorage();
  const ss = makeSimStorage();

  const maxRecords = rng.int(3, 8);
  const maxBytes = rng.int(450, 1_800);
  const makeNode = (id: string, ts: number, padLen: number, deleted = false): NodeRecord => ({
    id,
    tags: ['item'],
    owner: 'human:alice',
    body: { p: 'x'.repeat(padLen) },
    version: 1,
    updated_at: ts,
    ...(deleted ? { deleted: true } : {}),
  });
  const makeOp = (id: string, nodeId: string, blobRefs?: string[]): OutboxEntry => ({
    clientOpId: id,
    storeId: 's1',
    door: 'two-way',
    dependsOn: [],
    preconditions: [{ NodeVersion: { id: nodeId, expected: 1 } }],
    ops: [{ PatchNode: { id: nodeId, patch: { p: 'edit' } } }],
    baseSnapshot: {},
    status: 'queued',
    attempts: 0,
    createdAt: clock.nowMs,
    ...(blobRefs ? { blobRefs } : {}),
  });

  const stAlice = createIdbStorage({
    instanceId: 'inst_a',
    principalHash: 'alice',
    storeId: 's1',
    maxRecords,
    maxBytes,
    indexedDB: degradedMode ? null : idb.factory,
  });
  const stBob = createIdbStorage({
    instanceId: 'inst_a',
    principalHash: 'bob',
    storeId: 's1',
    indexedDB: degradedMode ? null : idb.factory,
  });
  const stSib = createIdbStorage({
    instanceId: 'inst_b',
    principalHash: 'alice',
    storeId: 's1',
    indexedDB: degradedMode ? null : idb.factory,
  });

  try {
    // Seed bob and sibling instance.
    const metaFor = (uid: string, sv: number, seq: number): PersistedMeta => ({
      storeId: 's1', storeUid: uid, schemaVersion: sv, lastSeq: seq, lastTxSeq: seq, updatedAt: clock.nowMs,
    });
    await stBob.saveCheckpoint({ meta: metaFor('u-bob', 2, 1), nodes: [makeNode('bob-1', 10, 4)], rows: [], edges: [] });
    await stBob.saveLocal('k', 'bob');
    await stSib.saveCheckpoint({ meta: metaFor('u-sib', 2, 1), nodes: [makeNode('sib-1', 10, 4)], rows: [], edges: [] });
    await stSib.saveLocal('k', 'sib');

    // 1. Randomized boot-snapshot LRU (max 5 views, including re-touching existing views!).
    const snapOrder: string[] = [];
    const viewPool = ['v0', 'v1', 'v2', 'v3', 'v4', 'v5', 'v6', 'v7'];
    for (let i = 0; i < 18; i++) {
      await clock.advance(1);
      const vid = rng.pick(viewPool);
      const snap: BootSnapshot = {
        viewId: vid,
        meta: metaFor('u-a', 3, i + 1),
        nodes: [makeNode(`sn-${vid}`, clock.nowMs, 8)],
        rows: [],
        edges: [],
      };
      await stAlice.saveBootSnapshot(snap);
      const prev = snapOrder.indexOf(vid);
      if (prev >= 0) snapOrder.splice(prev, 1);
      snapOrder.push(vid);
      if (snapOrder.length > 5) snapOrder.shift();
      log(`snap ${vid} keep=[${snapOrder.join(',')}] deg=${degradedMode}`);
    }
    for (const vid of viewPool) {
      const got = await stAlice.loadBootSnapshot(vid);
      assert.equal(got !== null, snapOrder.includes(vid), `boot_snapshot LRU mismatch for ${vid} (degraded=${degradedMode}, expected=${snapOrder.includes(vid)})`);
    }

    // 2. Oversize boot snapshot truncation & 1-bit CRC32 corruption check.
    if (rng.chance(0.3)) {
      const bigNodes = Array.from({ length: 12 }, (_, i) => makeNode(`big-${i}`, i, 60_000));
      const enc = encodeBootSnapshot({ viewId: 'big', meta: metaFor('u-a', 3, 1), nodes: bigNodes, rows: [], edges: [] });
      assert.ok(enc.byteLength <= MAX_BOOT_SNAPSHOT_BYTES);
      const dec = decodeBootSnapshot(enc);
      assert.ok(dec && dec.truncated);
      const bad = enc.slice();
      const flipIdx = rng.int(0, bad.byteLength - 1);
      bad[flipIdx] = bad[flipIdx]! ^ (1 << rng.int(0, 7));
      assert.equal(decodeBootSnapshot(bad), null, 'CRC32 failed to reject 1-bit flip');
    }

    // 3. Randomized checkpoint LRU with outbox-pinned + explicit-pinned records, int vs string pk, deleted nodes.
    let seq = 20;
    let outbox: OutboxEntry[] = [];
    for (let round = 0; round < 12; round++) {
      seq++;
      await clock.advance(1);
      const nCount = rng.int(2, 14);
      const nodes: NodeRecord[] = [];
      for (let i = 0; i < nCount; i++) {
        nodes.push(makeNode(`n${i}`, 100 + i * 10 + rng.int(0, 5), rng.int(5, 120), rng.chance(0.1)));
      }
      const rows: TableRowRecord[] = [
        { table: 't', pk: 1, fields: { v: 'int' }, version: 1 },
        { table: 't', pk: '1', fields: { v: 'str' }, version: 1 },
      ];
      const edges: EdgeRecord[] = [{ src: 'n0', dst: 'node:n1', kind: 'relates_to', created_at: 50 }];
      const liveNodes = nodes.filter((n) => !n.deleted);
      const pinnedOpNode = liveNodes.length ? rng.pick(liveNodes).id : 'n0';
      outbox = [makeOp(`ob-${round}`, pinnedOpNode)];
      await stAlice.saveOutbox(outbox);
      const extraPin = liveNodes.length && rng.chance(0.5) ? [`node:${rng.pick(liveNodes).id}`] : [];
      const pinnedSet = new Set([`node:${pinnedOpNode}`, ...extraPin]);

      await stAlice.saveCheckpoint({
        meta: metaFor('u-a', 3, seq),
        nodes,
        rows,
        edges,
        pinnedKeys: extraPin,
      });
      const dump = await stAlice.load();
      assert.equal(dump.meta?.schemaVersion, 3);
      assert.equal(dump.outbox.length, 1);
      assert.ok(dump.nodes.every((n) => !n.deleted));

      const keptKeys = new Set([
        ...dump.nodes.map((n) => `node:${n.id}`),
        ...dump.rows.map((r) => `row:${r.table}:${JSON.stringify(r.pk)}`),
        ...dump.edges.map((e) => `edge:${e.src}:${e.kind}:${e.dst}`),
      ]);
      for (const pk of pinnedSet) {
        if (liveNodes.some((n) => `node:${n.id}` === pk)) {
          assert.ok(keptKeys.has(pk), `Pinned record ${pk} was evicted by LRU!`);
        }
      }
      const unpinnedKept = [...keptKeys].filter((k) => !pinnedSet.has(k));
      if (unpinnedKept.length > 0) {
        assert.ok(keptKeys.size <= maxRecords, `LRU kept ${keptKeys.size} > maxRecords=${maxRecords} with unpinned remaining`);
        let bytes = 0;
        for (const n of dump.nodes) bytes += (`node:${n.id}`).length + JSON.stringify(n).length;
        for (const r of dump.rows) bytes += (`row:${r.table}:${JSON.stringify(r.pk)}`).length + JSON.stringify(r).length;
        for (const e of dump.edges) bytes += (`edge:${e.src}:${e.kind}:${e.dst}`).length + JSON.stringify(e).length;
        assert.ok(bytes <= maxBytes, `LRU kept ${bytes} > maxBytes=${maxBytes} with unpinned remaining`);
      }
      // Every kept unpinned node must be >= every evicted unpinned node in updated_at.
      const keptUnpinnedTs = dump.nodes.filter((n) => !pinnedSet.has(`node:${n.id}`)).map((n) => n.updated_at);
      const evictedUnpinnedTs = liveNodes.filter((n) => !pinnedSet.has(`node:${n.id}`) && !keptKeys.has(`node:${n.id}`)).map((n) => n.updated_at);
      if (keptUnpinnedTs.length && evictedUnpinnedTs.length) {
        assert.ok(Math.min(...keptUnpinnedTs) >= Math.max(...evictedUnpinnedTs), 'LRU evicted a newer node before an older node');
      }
      log(`cp r=${round} kept=${keptKeys.size} pin=${pinnedSet.size}`);
    }

    if (!degradedMode) {
      // 4. schemaVersion > 1 reload without explicit schemaVersion preserves cache; corrupt boot snapshot falls back.
      const snapView = 'boot-v';
      await stAlice.saveBootSnapshot({
        viewId: snapView,
        meta: metaFor('u-a', 3, seq),
        nodes: [makeNode('snap-only', 999, 4)],
        rows: [],
        edges: [],
      });
      const stReload = createIdbStorage({ instanceId: 'inst_a', principalHash: 'alice', storeId: 's1', indexedDB: idb.factory });
      const fast = await stReload.load(snapView);
      assert.equal(fast.fromBootSnapshot, true);
      assert.equal(fast.meta?.schemaVersion, 3);
      // Corrupt raw snapshot bytes in IDB -> must fall back to full records and not claim fromBootSnapshot.
      const rawB = idb.rawStore(stAlice.dbName, 'boot_snapshot')!;
      const rec = rawB.get(snapView) as { viewId: string; b: Uint8Array; touchedAt: number };
      rec.b[rec.b.length - 1] = rec.b[rec.b.length - 1]! ^ 0xff;
      const fallback = await stReload.load(snapView);
      assert.notEqual(fallback.fromBootSnapshot, true);
      assert.equal(fallback.meta?.lastSeq, seq);
      stReload.close();

      // 5. Quota-pressure cascade (1..4 failures) preserves outbox, drafts, pinned blobs/pages/records.
      await stAlice.runWrite((d) => new Promise<void>((ok, no) => {
        const tx = d.transaction(['pages', 'blobs', 'drafts'], 'readwrite');
        tx.objectStore('pages').put({ key: 'p-pin', scopeKey: 's', kind: 'snap', pinned: 1, touchedAt: 1, bytes: 10, payload: {} });
        tx.objectStore('pages').put({ key: 'p-feed', scopeKey: 's', kind: 'feed', pinned: 0, touchedAt: 2, bytes: 10, payload: {} });
        const mkBlob = (id: string, state: 'cached' | 'staged', pinRefs: string[]): CachedBlobRecord => ({
          id, mime: 'text/plain', filename: id, size: 3, data: new Blob(['abc']),
          state, pinned: pinRefs.length ? 1 : 0, pinRefs, createdAt: 1, touchedAt: 1,
        });
        tx.objectStore('blobs').put(mkBlob('b-staged', 'staged', ['op:ob-q']));
        tx.objectStore('blobs').put(mkBlob('b-draft', 'staged', ['draft:d1']));
        tx.objectStore('blobs').put(mkBlob('b-cache', 'cached', []));
        tx.objectStore('drafts').put({ key: 'd1', text: 'unsent' });
        tx.oncomplete = () => ok();
        tx.onabort = () => no(tx.error);
      }));
      await stAlice.saveOutbox([makeOp('ob-q', 'n-pin', ['b-staged'])]);
      await stAlice.saveCheckpoint({
        meta: metaFor('u-a', 3, ++seq),
        nodes: [makeNode('n-pin', 10, 4), makeNode('n-free', 20, 4)],
        rows: [],
        edges: [],
      });
      const qFails = rng.int(1, 4);
      idb.setQuotaFailures(qFails, ['local']);
      await stAlice.saveLocal('after-q', qFails);
      idb.setQuotaFailures(0);
      assert.equal(stAlice.degraded, false, `Quota cascade of ${qFails} should recover without degrading`);
      assert.equal(idb.rawStore(stAlice.dbName, 'drafts')?.has('d1'), true);
      assert.equal(idb.rawStore(stAlice.dbName, 'pages')?.has('p-pin'), true);
      assert.equal(idb.rawStore(stAlice.dbName, 'blobs')?.has('b-staged'), true);
      assert.equal(idb.rawStore(stAlice.dbName, 'blobs')?.has('b-draft'), true);
      assert.equal(idb.rawStore(stAlice.dbName, 'records')?.has('node:n-pin'), true);
      assert.equal((await stAlice.loadOutbox()).length, 1);
      if (qFails >= 2) assert.equal(idb.rawStore(stAlice.dbName, 'blobs')?.has('b-cache'), false);
      if (qFails >= 4) assert.equal(idb.rawStore(stAlice.dbName, 'records')?.has('node:n-free'), false);

      // 5th consecutive quota failure on saveOutbox must throw and roll back (never silently drop).
      const stStrict = createIdbStorage({ instanceId: 'inst_a', principalHash: 'alice', storeId: 's1', indexedDB: idb.factory });
      await stStrict.loadOutbox();
      idb.setQuotaFailures(5, ['outbox']);
      await assert.rejects(stStrict.saveOutbox([makeOp('ob-q', 'n-pin', ['b-staged']), makeOp('ob-fail', 'n-pin')]));
      idb.setQuotaFailures(0);
      assert.deepEqual((await stStrict.loadOutbox()).map((e) => e.clientOpId), ['ob-q']);
      stStrict.close();

      // 6. clearRemoteCache preserves outbox, drafts, local, pinned pages/blobs.
      const includeBlobs = rng.chance(0.5);
      await stAlice.clearRemoteCache(includeBlobs);
      const statsAfter = await stAlice.stats();
      assert.equal(statsAfter.records.count, 0);
      assert.equal(statsAfter.outbox.count, 1);
      assert.equal(statsAfter.drafts.count, 1);
      assert.equal(statsAfter.stagedBlobs.count, 2);
      assert.equal(statsAfter.pages.count, 1); // p-pin

      // 7. Race purge() against mid-flight saveCheckpoint during quota retry (st === 3)!
      const stRace = createIdbStorage({ instanceId: 'inst_a', principalHash: 'alice', storeId: 's-race', indexedDB: idb.factory });
      await stRace.open();
      idb.setQuotaFailures(3, ['records']);
      commitDelayMs = 10;
      const cpP = stRace.saveCheckpoint({
        meta: { ...metaFor('u-r', 1, 1), storeId: 's-race' },
        nodes: [makeNode('secret-1', 1, 4), makeNode('secret-2', 2, 4)],
        rows: [],
        edges: [],
      });
      // Wait until the 3 quota-eviction retries finish (3 * 10ms) and the st=3 write tx is mid-commit.
      await clock.advance(35);
      const purgeP = stRace.purge();
      await clock.advance(100);
      await Promise.all([cpP, purgeP]);
      commitDelayMs = 0;
      idb.setQuotaFailures(0);
      // Force degraded/closed read check & fresh load: zero secret records may survive in memory or IDB!
      stRace.close();
      const raceDumpClosed = await stRace.load();
      assert.equal(raceDumpClosed.nodes.length, 0, 'Pre-purge checkpoint resurrected records in memory after purge()!');
      const stRaceFresh = createIdbStorage({ instanceId: 'inst_a', principalHash: 'alice', storeId: 's-race', indexedDB: idb.factory });
      assert.equal((await stRaceFresh.load()).nodes.length, 0, 'Pre-purge checkpoint resurrected records in IDB!');
      stRaceFresh.close();

      // 8. Race purgeAll() against slow mid-open saveOutbox/saveCheckpoint.
      openDelayMs = 30;
      const stSlow = createIdbStorage({ instanceId: 'inst_a', principalHash: 'alice', storeId: 's-slow', indexedDB: idb.factory });
      const wP = stSlow.saveOutbox([makeOp('slow-secret', 'n1')]);
      await clock.advance(10);
      ls.setItem('imp.wb.v2:inst_a:pref', 'a');
      ls.setItem('imp.wb.v2:inst_b:pref', 'b');
      ss.setItem('imp.wb.v2:inst_a:tok', 'a');
      ss.setItem('imp.wb.v2:inst_b:tok', 'b');
      const piP = purgeInstance('inst_a', { indexedDB: idb.factory, localStorage: ls, sessionStorage: ss });
      await clock.advance(100);
      await Promise.all([wP, piP]);
      openDelayMs = 0;
      assert.equal((await stSlow.load()).outbox.length, 0);
      stSlow.close();
      assert.equal(ls.getItem('imp.wb.v2:inst_a:pref'), null);
      assert.equal(ls.getItem('imp.wb.v2:inst_b:pref'), 'b');
      assert.equal(ss.getItem('imp.wb.v2:inst_a:tok'), null);
      assert.equal(ss.getItem('imp.wb.v2:inst_b:tok'), 'b');
      assert.deepEqual((await stSib.load()).nodes.map((n) => n.id), ['sib-1']);
      assert.equal((await stBob.load()).nodes.length, 0);
    }

    // 9. Cross-principal partition naming & final purgeAll.
    assert.notEqual(formatIdbName('alice', 's1', 'inst_a'), formatIdbName('bob', 's1', 'inst_a'));
    assert.ok(stAlice.dbName.startsWith(IDB_PREFIX + ':'));
    await purgeAll({ indexedDB: degradedMode ? null : idb.factory, localStorage: ls, sessionStorage: ss });
    await clock.advance(50);
    assert.equal((await stAlice.load()).nodes.length, 0);
    assert.equal((await stSib.load()).nodes.length, 0);
    if (!degradedMode) {
      const rem = (await idb.factory.databases()).filter((d) => d.name?.startsWith(IDB_PREFIX));
      // Only empty DBs created by `stAlice.load()`/`stSib.load()` above may exist, with 0 rows.
      for (const d of rem) {
        assert.equal(idb.rawStore(d.name!, 'records')?.size ?? 0, 0);
        assert.equal(idb.rawStore(d.name!, 'outbox')?.size ?? 0, 0);
        assert.equal(idb.rawStore(d.name!, 'local')?.size ?? 0, 0);
      }
    }
    return [...trace];
  } finally {
    stAlice.close();
    stBob.close();
    stSib.close();
  }
}

// ---------------------------------------------------------------------------
// Suite 4: `clients/web/core/sw.ts` atomic `ui_version` swap & wipe simulation.
// ---------------------------------------------------------------------------

interface SwSimStats {
  precached: number;
  failedPrecaches: number;
  putFailures: number;
  navigations: number;
  offlineNavs: number;
  graphChecks: number;
  purges: number;
  midFlightPurges: number;
  restarts: number;
  concurrentPrecaches: number;
  sameMsActivates: number;
  reusedShared: number;
}

function emptySwStats(): SwSimStats {
  return {
    precached: 0,
    failedPrecaches: 0,
    putFailures: 0,
    navigations: 0,
    offlineNavs: 0,
    graphChecks: 0,
    purges: 0,
    midFlightPurges: 0,
    restarts: 0,
    concurrentPrecaches: 0,
    sameMsActivates: 0,
    reusedShared: 0,
  };
}

interface SwVersionSpec {
  readonly ver: string;
  readonly hash: string;
  readonly shellUrl: string;
  readonly assets: readonly string[];
  readonly requiredHrefs: readonly string[];
  readonly hasSharedRuntime: boolean;
}

async function runSwSimulation(env: SimEnv, stats: SwSimStats): Promise<string[]> {
  const { clock, rng, trace, log } = env;
  const origin = 'https://imp.example.test';
  const base = rng.pick(['', '/a', '/sub/app']);
  const iid = 'inst_a';
  const pfx = instanceCachePrefix(iid);
  const metaUrl = `${origin}/__imp_sw_meta__`;
  const sharedHash = '0000111122223333';
  const sharedPlugin = `${base}/plugin-assets/workbench/${sharedHash}/ui/shared.js`;
  const sharedRuntime = `${base}/ui/runtime.js`;

  let offline = false;
  let failPutTarget: { cacheName: string; remaining: number } | null = null;
  let failFetchMode: Map<string, '404' | '500' | 'throw' | 'redirect' | 'no-store' | 'private' | 'cookie' | 'vary'> = new Map();
  let runtimeVerForReload = '';
  let activePrecaches = 0;
  let inFlightFetches = 0;
  let maxSinglePrecacheFetches = 0;
  let sharedPluginFetches = 0;
  let nextVerNum = 1;
  let nextClientNum = 1;
  let epoch = 0;
  let delayEnabled = true;

  const { caches, raw } = makeSimCaches({
    opDelay: () => (delayEnabled && rng.chance(0.45) ? rng.int(1, 6) : 0),
    shouldFailPut: (cacheName, url) => {
      if (failPutTarget && failPutTarget.cacheName === cacheName) {
        if (failPutTarget.remaining <= 0) {
          failPutTarget = null;
          stats.putFailures++;
          log(`sw fail-put ${cacheName} ${url}`);
          return true;
        }
        failPutTarget.remaining--;
      }
      return false;
    },
  });

  // Seed sibling instance and a legacy v1 cache.
  const sibSw = createSwController({
    origin,
    caches,
    instanceId: 'inst_b',
    basePath: '/b',
    fetch: (async () => new Response('sib-ok', { status: 200, headers: { 'cache-control': 'public, max-age=60' } })) as typeof fetch,
  });
  delayEnabled = false;
  const sibAck = await sibSw.precache('sib-v1', ['/b/assets/ffffffffffffffff/ui/app.js'], '/b/shell.html');
  assert.equal(sibAck.type === 'PRECACHE_ACK' && sibAck.ok, true);
  await (await caches.open(`${LEGACY_SW_CACHE_PREFIX}old`)).put(`${origin}/old.js`, new Response('old'));
  delayEnabled = true;

  const versions = new Map<string, SwVersionSpec>();
  const makeVersion = (withSharedRuntime: boolean): SwVersionSpec => {
    const n = nextVerNum++;
    const hash = n.toString(16).padStart(16, 'a');
    const ver = `v${n}`;
    const shellUrl = `${base}/shell.html?v=${ver}`;
    const modCount = rng.int(3, 8);
    const mods = Array.from({ length: modCount }, (_, i) => `${base}/assets/${hash}/ui/m${i}.js`);
    const entry = `${base}/ui/entry.js?v=${ver}`;
    const includeManifest = rng.chance(0.4);
    const assets = [
      sharedPlugin,
      entry,
      ...(withSharedRuntime ? [sharedRuntime] : []),
      ...mods,
      ...(includeManifest ? [`${base}/manifest.webmanifest`] : []),
    ];
    const requiredHrefs = [shellUrl, sharedPlugin, entry, ...(withSharedRuntime ? [sharedRuntime] : []), ...mods]
      .map((p) => `${origin}${p}`);
    const spec: SwVersionSpec = { ver, hash, shellUrl, assets, requiredHrefs, hasSharedRuntime: withSharedRuntime };
    versions.set(ver, spec);
    return spec;
  };

  const liveClients = new Set<string>();
  const clientBoot = new Map<string, { ver: string; epoch: number }>();
  const broadcasts: SwAckMsg[] = [];
  const pendingOps = new Set<Promise<unknown>>();
  let asyncErr: unknown = null;

  const track = <T>(p: Promise<T>): Promise<T> => {
    pendingOps.add(p);
    p.then(
      () => { pendingOps.delete(p); },
      (e) => { pendingOps.delete(p); asyncErr ??= e; },
    );
    return p;
  };

  const settleAll = async () => {
    for (let i = 0; i < 60 && pendingOps.size > 0; i++) {
      await clock.advance(25);
    }
    await clock.advance(50);
    if (asyncErr) throw asyncErr;
    assert.equal(pendingOps.size, 0, `SW ops did not settle (${pendingOps.size} pending)`);
  };

  const liveReqs = new WeakSet<Request>();
  const trackLiveReq = (req: Request): Request => {
    liveReqs.add(req);
    return req;
  };

  const navReq = (path: string, authStatus: 200 | 401 | 403 = 200): Request =>
    trackLiveReq(Object.defineProperty(
      new Request(`${origin}${path}`, authStatus !== 200 ? { headers: { 'x-sim-auth': String(authStatus) } } : undefined),
      'mode',
      { value: 'navigate' },
    ));

  const swFetch: typeof fetch = async (input) => {
    const req = input instanceof Request ? input : new Request(String(input));
    const u = new URL(req.url);
    const isPrecache = !liveReqs.has(req);
    if (isPrecache) {
      const relPath = base && u.pathname.startsWith(`${base}/`) ? u.pathname.slice(base.length) : u.pathname;
      const isImmPath = /^\/(?:assets\/[0-9a-f]{16}|plugin-assets\/[A-Za-z0-9._-]+\/[0-9a-f]{16})\//.test(relPath);
      assert.equal(
        req.cache,
        isImmPath ? 'default' : 'reload',
        `precache fetch for ${u.pathname} used unexpected cache mode ${req.cache}`,
      );
      inFlightFetches++;
    }
    if (isPrecache && activePrecaches === 1 && inFlightFetches > maxSinglePrecacheFetches) {
      maxSinglePrecacheFetches = inFlightFetches;
    }
    try {
      if (delayEnabled) await clock.sleep(rng.int(1, 10));
      if (offline) throw new TypeError('network offline');
      if (!isPrecache) {
        // Live network fallback (for uncached navigation or unexpected cache miss).
        const authHdr = req.headers.get('x-sim-auth');
        const authSt = authHdr === '401' ? 401 : authHdr === '403' ? 403 : 200;
        if (req.mode === 'navigate' && authSt !== 200) {
          return new Response(`auth-${authSt}`, { status: authSt });
        }
        return new Response('NET_LIVE_UNPINNED', {
          status: 200,
          headers: { 'x-src': 'network', 'cache-control': 'public, max-age=0' },
        });
      }
      const mode = failFetchMode.get(u.href);
      if (mode) {
        failFetchMode.delete(u.href);
        if (mode === 'throw') throw new TypeError('fetch reset');
        if (mode === '404') return new Response('nope', { status: 404 });
        if (mode === '500') return new Response('boom', { status: 500 });
        if (mode === 'redirect') return Object.defineProperty(new Response('sso', { status: 200 }), 'redirected', { value: true });
        if (mode === 'no-store') return new Response('ns', { status: 200, headers: { 'cache-control': 'no-store' } });
        if (mode === 'private') return new Response('priv', { status: 200, headers: { 'cache-control': 'private, max-age=60' } });
        if (mode === 'cookie') return new Response('ck', { status: 200, headers: { 'set-cookie': 's=1' } });
        if (mode === 'vary') return new Response('vy', { status: 200, headers: { vary: '*' } });
      }
      if (u.pathname.endsWith('/manifest.webmanifest')) {
        return new Response('{}', { status: 200, headers: { 'cache-control': 'no-store' } });
      }
      if (u.pathname === sharedPlugin) {
        sharedPluginFetches++;
        return new Response(`shared:${sharedHash}`, {
          status: 200,
          headers: { 'cache-control': 'private, max-age=31536000, immutable' },
        });
      }
      if (u.pathname === sharedRuntime) {
        return new Response(`runtime:${runtimeVerForReload}`, {
          status: 200,
          headers: { 'cache-control': 'public, max-age=0' },
        });
      }
      const qv = u.searchParams.get('v');
      if (qv && u.pathname.endsWith('/shell.html')) {
        return new Response(`shell:${qv}`, {
          status: 200,
          headers: { 'content-type': 'text/html', 'cache-control': 'public, max-age=0, must-revalidate' },
        });
      }
      if (qv && u.pathname.endsWith('/entry.js')) {
        return new Response(`entry:${qv}`, {
          status: 200,
          headers: { 'cache-control': 'public, max-age=0' },
        });
      }
      const m = u.pathname.match(/\/assets\/([0-9a-f]{16})\/ui\/(m\d+\.js)$/);
      if (m) {
        return new Response(`mod:${m[1]}:${m[2]}`, {
          status: 200,
          headers: { 'cache-control': 'public, max-age=31536000, immutable' },
        });
      }
      return new Response('unknown', { status: 404 });
    } finally {
      if (isPrecache) inFlightFetches--;
    }
  };

  const makeCtrl = (): SwController => createSwController({
    origin,
    caches,
    instanceId: iid,
    basePath: base,
    fetch: swFetch,
    listClientIds: async () => {
      if (delayEnabled && rng.chance(0.4)) await clock.sleep(rng.int(1, 5));
      return [...liveClients];
    },
    broadcast: (m) => broadcasts.push(m),
  });

  let sw = makeCtrl();
  let expectExpired = false;
  let lastPurgeHadNoNewPrecache = false;

  const startPrecache = (spec: SwVersionSpec, pinCid = ''): Promise<SwAckMsg> => {
    lastPurgeHadNoNewPrecache = false;
    activePrecaches++;
    const myEp = epoch;
    const hadActive = sw.activeVersion !== null && !expectExpired;
    const beforeShared = sharedPluginFetches;
    const p = sw.precache(spec.ver, spec.assets, spec.shellUrl, pinCid).then((ack) => {
      if (ack.type === 'PRECACHE_ACK' && ack.ok) {
        stats.precached++;
        if (myEp === epoch) expectExpired = false;
        if (hadActive && sharedPluginFetches === beforeShared) stats.reusedShared++;
        log(`sw precache-ok ${spec.ver} active=${ack.active}`);
      } else {
        stats.failedPrecaches++;
        log(`sw precache-no ${spec.ver} err=${ack.type === 'PRECACHE_ACK' ? ack.error : ''}`);
      }
      return ack;
    }).finally(() => {
      activePrecaches--;
    });
    return track(p);
  };

  const checkCacheIntegrity = async (label: string) => {
    // Sibling instance must always be untouched.
    assert.equal(raw.has(versionCacheName('sib-v1', 'inst_b')), true, `${label}: sibling inst_b cache wiped!`);
    const ownKeys = [...raw.keys()].filter((k) => k.startsWith(pfx));
    if (lastPurgeHadNoNewPrecache) {
      assert.deepEqual(ownKeys, [], `${label}: leftover/zombie caches after purge: ${ownKeys.join(', ')}`);
      assert.equal(sw.activeVersion, null, `${label}: activeVersion not null after purge`);
      assert.equal(sw.stagedVersion, null, `${label}: stagedVersion not null after purge`);
      return;
    }
    for (const k of ownKeys) {
      const bucket = raw.get(k)!;
      const metaRes = bucket.get(metaUrl);
      assert.ok(metaRes, `${label}: bucket ${k} missing sentinel ${metaUrl} (partial/zombie cache, size=${bucket.size})`);
      const meta = JSON.parse(simTextDecoder.decode(metaRes.body)) as { v: string; state: string };
      assert.equal(k, versionCacheName(meta.v, iid));
      const spec = versions.get(meta.v)!;
      for (const href of spec.requiredHrefs) {
        assert.ok(bucket.has(href), `${label}: bucket ${k} missing required asset ${href}`);
      }
    }
    if (sw.activeVersion) {
      assert.ok(raw.has(versionCacheName(sw.activeVersion, iid)), `${label}: activeVersion ${sw.activeVersion} missing from CacheStorage!`);
    }
    if (sw.stagedVersion) {
      assert.ok(raw.has(versionCacheName(sw.stagedVersion, iid)), `${label}: stagedVersion ${sw.stagedVersion} missing from CacheStorage!`);
    }
  };

  const checkClientGraph = async (cid: string) => {
    const boot = clientBoot.get(cid);
    if (!boot || boot.epoch !== epoch || !liveClients.has(cid)) return;
    const spec = versions.get(boot.ver)!;
    const myEp = epoch;
    stats.graphChecks++;
    for (const href of spec.requiredHrefs) {
      if (href === `${origin}${spec.shellUrl}`) continue;
      const resP = sw.handleFetch(trackLiveReq(new Request(href)), cid);
      if (myEp !== epoch) return;
      assert.ok(resP, `handleFetch bypassed cached asset ${href} for ${cid}`);
      let res: Response;
      try {
        res = await resP;
      } catch (e) {
        if (myEp !== epoch || !liveClients.has(cid)) return;
        throw e;
      }
      if (myEp !== epoch || !liveClients.has(cid)) return;
      const txt = await res.text();
      if (href.endsWith(sharedPlugin)) {
        assert.equal(txt, `shared:${sharedHash}`, `${cid} (${boot.ver}) mixed shared plugin: ${txt}`);
      } else if (href.endsWith(sharedRuntime)) {
        assert.equal(txt, `runtime:${boot.ver}`, `${cid} (${boot.ver}) mixed unhashed runtime: ${txt}`);
      } else if (href.includes('/entry.js')) {
        assert.equal(txt, `entry:${boot.ver}`, `${cid} (${boot.ver}) mixed entry: ${txt}`);
      } else {
        assert.ok(txt.startsWith(`mod:${spec.hash}:`), `${cid} (${boot.ver}) mixed module ${href}: ${txt}`);
      }
    }
  };

  // Verify bypass rules up front.
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/api/read`)), null);
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/?token=abc`)), null);
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/sw.js`)), null);
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/shell.html`, { headers: { authorization: 'Bearer x' } })), null);
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/shell.html`, { headers: { range: 'bytes=0-1' } })), null);
  assert.equal(sw.handleFetch(new Request(`${origin}${base}/shell.html`, { method: 'POST' })), null);

  const failModes = ['404', '500', 'throw', 'redirect', 'no-store', 'private', 'cookie', 'vary'] as const;
  const steps = rng.int(35, 55);

  for (let step = 0; step < steps; step++) {
    const roll = rng.next();

    if (roll < 0.22) {
      // Sequential or single precache (includes shared unhashed runtime when alone).
      const alone = activePrecaches === 0 && rng.chance(0.5);
      const spec = makeVersion(alone);
      if (alone) runtimeVerForReload = spec.ver;
      const p = startPrecache(spec);
      if (alone) await settleAll().then(() => p);
    } else if (roll < 0.32) {
      // Concurrent precache: duplicate same version OR two different versions!
      stats.concurrentPrecaches++;
      if (rng.chance(0.5)) {
        const spec = makeVersion(false);
        log(`sw conc-dup ${spec.ver}`);
        void startPrecache(spec);
        void startPrecache(spec);
      } else {
        const s1 = makeVersion(false);
        const s2 = makeVersion(false);
        log(`sw conc-pair ${s1.ver} ${s2.ver}`);
        void startPrecache(s1);
        void startPrecache(s2);
      }
    } else if (roll < 0.44) {
      // Partial-fetch failure, denied asset, invalid version, or mid-write cache.put failure.
      const sub = rng.next();
      if (sub < 0.15) {
        const bad = await clock.drive(sw.precache('bad/ver', [`${base}/x.js`]));
        assert.equal(bad.type === 'PRECACHE_ACK' && bad.ok, false);
        const den = await clock.drive(sw.precache('vden', [`${base}/api/secret`]));
        assert.equal(den.type === 'PRECACHE_ACK' && den.ok, false);
      } else if (sub < 0.65) {
        const spec = makeVersion(false);
        const nonPlugin = spec.requiredHrefs.filter((h) => !h.endsWith(sharedPlugin));
        const victim = rng.pick(nonPlugin);
        failFetchMode.set(victim, rng.pick(failModes));
        log(`sw precache-fail-fetch ${spec.ver}`);
        void startPrecache(spec);
      } else {
        const spec = makeVersion(false);
        failPutTarget = { cacheName: versionCacheName(spec.ver, iid), remaining: rng.int(0, spec.requiredHrefs.length) };
        log(`sw precache-fail-put ${spec.ver} after=${failPutTarget.remaining}`);
        void startPrecache(spec);
      }
    } else if (roll < 0.58) {
      // Navigate a new client (online or offline, deep link).
      const cid = `c${nextClientNum++}`;
      liveClients.add(cid);
      const path = `${base}${rng.pick(['/', '/settings', '/c/42', '/tasks?tab=all'])}`;
      const myEp = epoch;
      const wasOffline = offline;
      const hadActive = sw.activeVersion !== null || sw.stagedVersion !== null;
      const expectedAuth: 200 | 401 | 403 = !hadActive && !wasOffline && rng.chance(0.4)
        ? (rng.chance(0.5) ? 401 : 403)
        : 200;
      const resP = sw.handleFetch(navReq(path, expectedAuth), '', cid);
      if (expectExpired && !hadActive) {
        assert.equal(resP, null, 'handleFetch must return null while AUTH_EXPIRED before a new precache activates');
        liveClients.delete(cid);
      } else if (resP) {
        if (expectExpired) {
          assert.equal(lastPurgeHadNoNewPrecache, false, 'SW exited AUTH_EXPIRED without a new precache');
        }
        stats.navigations++;
        if (wasOffline) stats.offlineNavs++;
        void track(resP.then(async (res) => {
          if (myEp !== epoch) return;
          const txt = await res.text();
          if (txt.startsWith('shell:')) {
            const v = txt.slice('shell:'.length);
            clientBoot.set(cid, { ver: v, epoch: myEp });
            log(`sw nav-cached ${cid} -> ${v} off=${wasOffline}`);
          } else {
            assert.equal(hadActive, false, `Navigation ${cid} missed cache despite ready version (got ${txt})`);
            if (!wasOffline && expectedAuth !== 200 && txt.startsWith('auth-')) {
              assert.equal(res.status, expectedAuth);
            }
            liveClients.delete(cid);
          }
        }, (err) => {
          liveClients.delete(cid);
          if (myEp === epoch && hadActive) {
            throw new Error(`Offline navigation ${cid} failed despite ready active/staged shell: ${String(err)}`);
          }
        }));
      }
    } else if (roll < 0.70) {
      // Verify full module graph of a live pinned client (zero mixed versions!).
      const pinned = [...clientBoot.keys()].filter((c) => liveClients.has(c) && clientBoot.get(c)!.epoch === epoch);
      if (pinned.length) {
        const cid = rng.pick(pinned);
        void track(checkClientGraph(cid));
      }
    } else if (roll < 0.78) {
      // Activate (staged or an existing pinned version, possibly same-ms) + concurrent sweep.
      const pinnedVers = [...new Set([...clientBoot.values()].filter((b) => b.epoch === epoch).map((b) => b.ver))];
      if (pinnedVers.length && rng.chance(0.4)) {
        const target = rng.pick(pinnedVers);
        stats.sameMsActivates++;
        log(`sw activate ${target}`);
        void track(sw.activate(target));
      } else {
        log('sw activate staged');
        void track(sw.activate());
      }
      if (rng.chance(0.5)) void track(sw.sweep());
    } else if (roll < 0.84) {
      // Close/release a client and sweep.
      if (liveClients.size) {
        const cid = rng.pick([...liveClients]);
        liveClients.delete(cid);
        clientBoot.delete(cid);
        if (rng.chance(0.7)) sw.releaseClient(cid);
        log(`sw close ${cid}`);
      }
      void track(sw.sweep());
    } else if (roll < 0.88) {
      offline = !offline;
      log(`sw offline=${offline}`);
    } else if (roll < 0.94) {
      // Explicit sign-out wipe (often mid-flight!).
      const kind = rng.pick(['purgeAuth', 'authExpired', 'clearCaches'] as const);
      if (pendingOps.size > 0) stats.midFlightPurges++;
      stats.purges++;
      epoch++;
      clientBoot.clear();
      liveClients.clear();
      const bBefore = broadcasts.filter((m) => m.type === 'AUTH_PURGED').length;
      log(`sw ${kind} ep=${epoch} inflight=${pendingOps.size}`);
      const wp = kind === 'purgeAuth' ? sw.purgeAuth() : kind === 'authExpired' ? sw.authExpired() : sw.clearCaches();
      expectExpired = kind === 'authExpired';
      lastPurgeHadNoNewPrecache = true;
      void track(wp);
      if (rng.chance(0.35) && !offline) {
        // Immediately start a fresh precache in the new epoch (even reusing a version name!).
        const reuseSpec = versions.size && rng.chance(0.5)
          ? [...versions.values()].filter((s) => !s.hasSharedRuntime).at(-1) ?? makeVersion(false)
          : makeVersion(false);
        log(`sw post-purge-precache ${reuseSpec.ver}`);
        void startPrecache(reuseSpec);
      } else {
        await settleAll();
        if (kind === 'purgeAuth') {
          assert.ok(broadcasts.filter((m) => m.type === 'AUTH_PURGED').length > bBefore, 'purgeAuth did not broadcast AUTH_PURGED');
        }
        await checkCacheIntegrity(`after-${kind}`);
      }
    } else {
      // Settle, verify integrity, inject a corrupt/partial bucket, and cold-restart SW!
      await settleAll();
      await checkCacheIntegrity('pre-restart');
      const prevActive = sw.activeVersion;
      const prevStaged = sw.stagedVersion;
      // Inject sentinel-less partial bucket simulating crash mid-precache.
      const partialName = versionCacheName('v-partial-crash', iid);
      raw.set(partialName, new Map([[`${origin}${base}/half.js`, { body: simTextEncoder.encode('half'), status: 200, statusText: '', headers: [] }]]));
      sw = makeCtrl();
      expectExpired = false;
      // After SW restart, in-memory pins map is fresh.
      clientBoot.clear();
      liveClients.clear();
      stats.restarts++;
      void track(sw.sweep());
      await settleAll();
      assert.equal(raw.has(partialName), false, 'SW init failed to delete sentinel-less partial bucket');
      assert.equal(sw.activeVersion, prevActive, `SW restart activeVersion=${sw.activeVersion} != ${prevActive}`);
      assert.equal(sw.stagedVersion, prevStaged, `SW restart stagedVersion=${sw.stagedVersion} != ${prevStaged}`);
      log(`sw restart ok active=${prevActive} staged=${prevStaged}`);
    }

    if (rng.chance(0.7)) await clock.advance(rng.int(0, 12));
  }

  // Final settle + check all live pinned client graphs offline + integrity + purgeServiceWorkerCaches.
  await settleAll();
  await checkCacheIntegrity('final');
  offline = true;
  for (const cid of [...clientBoot.keys()]) {
    await clock.drive(checkClientGraph(cid));
  }
  if (sw.activeVersion && !expectExpired) {
    const cid = `c-off-final`;
    liveClients.add(cid);
    const resP = sw.handleFetch(navReq(`${base}/offline/deep/link`), '', cid);
    assert.ok(resP, 'offline navigation returned null with activeVersion ready');
    const res = await clock.drive(resP);
    const txt = await res.text();
    assert.ok(txt.startsWith('shell:'), `offline navigation did not serve cached shell: ${txt}`);
    clientBoot.set(cid, { ver: txt.slice('shell:'.length), epoch });
    await clock.drive(checkClientGraph(cid));
    stats.offlineNavs++;
  }
  assert.ok(maxSinglePrecacheFetches <= 1, `Single precache exceeded concurrency 1: ${maxSinglePrecacheFetches}`);

  await clock.drive(purgeServiceWorkerCaches({ instanceId: iid, caches, serviceWorker: null }));
  await clock.advance(100);
  assert.deepEqual([...raw.keys()].filter((k) => k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX)), []);
  assert.equal(raw.has(versionCacheName('sib-v1', 'inst_b')), true, 'purgeServiceWorkerCaches wiped sibling inst_b');

  return [...trace];
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe('offline deterministic simulation (R6a)', () => {
  it('parses IMP_SIM_SEED / IMP_SIM_COUNT strictly and logs exact seed on failure', async () => {
    assert.deepEqual(parseSimSeeds({ IMP_SIM_SEED: '42' }, 1, 10), [42]);
    assert.deepEqual(parseSimSeeds({ IMP_SIM_SEED: '0x0000002a, 7' }, 1, 10), [42, 7]);
    assert.equal(parseSimSeeds({ IMP_SIM_SEED: '99', IMP_SIM_COUNT: '4' }, 1, 10).length, 4);
    assert.equal(parseSimSeeds({ IMP_SIM_SEED: '99', IMP_SIM_COUNT: '4' }, 1, 10)[0], 99);
    assert.equal(parseSimSeeds({}, 123, 5).length, 5);
    assert.throws(() => parseSimSeeds({ IMP_SIM_SEED: 'nope' }, 1, 5));
    assert.throws(() => parseSimSeeds({ IMP_SIM_SEED: '-1' }, 1, 5));
    assert.throws(() => parseSimSeeds({ IMP_SIM_SEED: '4294967296' }, 1, 5));
    assert.throws(() => parseSimSeeds({ IMP_SIM_COUNT: '0' }, 1, 5));

    await assert.rejects(
      runSeeded('probe-fail', 0xdeadbeef, async ({ log }) => {
        log('step-1');
        throw new Error('boom');
      }, { silent: true }),
      (e: unknown) =>
        e instanceof Error
        && e.message.includes('seed=3735928559 (0xdeadbeef)')
        && e.message.includes('IMP_SIM_SEED=3735928559')
        && e.message.includes('step-1'),
    );
  });

  it('handles deep diamond DAGs without exponential blowup and enforces 6-day probeOp TTL', async () => {
    await runSeeded('diamond-dag-and-ttl', 0x0d1a_0001, async ({ clock, rng }) => {
      const server = createMemoryTransport({ storeId: 'default', now: () => clock.nowMs });
      const idb = makeSimIdb();
      const stg = createIdbStorage({ instanceId: 'i', principalHash: 'p', storeId: 'default', indexedDB: idb.factory });
      const queue = createQueue({ host: clock.queueHost() });
      const wl = makeSimWebLocks();
      const order: string[] = [];
      server.setFaults({ offline: true });
      const st = createState({
        transport: {
          connect: (c, fn, s) => server.connect(c, fn, s),
          read: (sid, q, s) => server.read(sid, q, s) as Promise<TransportReadResult>,
          commit: async (req, s) => {
            const r = await server.commit(req, s);
            if (r.ok) order.push(req.clientOpId);
            return r as TransportCommitResult;
          },
          probeOp: (sid, id, s) => server.probeOp!(sid, id, s),
        },
        storage: stg,
        queue,
        instanceId: 'i',
        principalHash: 'p',
        channelFactory: null,
        url: null,
        now: () => clock.nowMs,
        random: () => rng.next(),
        locks: createLeaderLock({ locks: wl.forTab('d'), tabId: 'd' }),
      });
      try {
        await st.ready;
        await clock.flushMicrotasks();
        // 32-layer diamond DAG (65 ops): unmemoized DFS would take > 2^32 steps.
        let prev = ['d-root'];
        await st.enqueue({ clientOpId: 'd-root', door: 'two-way', preconditions: [], ops: [{ PutNode: { id: 'd-root', body: {} } }] });
        const layers = 32;
        for (let i = 0; i < layers; i++) {
          const a = `d-${i}-a`;
          const b = `d-${i}-b`;
          await st.enqueue({ clientOpId: a, door: 'two-way', dependsOn: prev, preconditions: [], ops: [{ PutNode: { id: a, body: {} } }] });
          await st.enqueue({ clientOpId: b, door: 'two-way', dependsOn: prev, preconditions: [], ops: [{ PutNode: { id: b, body: {} } }] });
          prev = [a, b];
        }
        server.setFaults({ offline: false });
        await clock.advance(500);
        assert.equal(order.length, 1 + layers * 2);
        assert.equal(order[0], 'd-root');
        for (let i = 1; i < layers; i++) {
          const pa = order.indexOf(`d-${i - 1}-a`);
          const pb = order.indexOf(`d-${i - 1}-b`);
          assert.ok(Math.max(pa, pb) < order.indexOf(`d-${i}-a`));
          assert.ok(Math.max(pa, pb) < order.indexOf(`d-${i}-b`));
        }
        // 6-day probeOp TTL boundary: stale inflight op with 404 probe moves to `unknown` (no resend);
        // fresh op (1ms inside 6 days) resends with the same clientOpId.
        const sixDays = 6 * 24 * 60 * 60 * 1_000;
        const seedTtl = (id: string, ageMs: number): OutboxEntry => ({
          clientOpId: id, storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
          ops: [{ PutNode: { id, body: {} } }], baseSnapshot: {}, status: 'inflight',
          attempts: 1, createdAt: clock.nowMs - sixDays - 1_000, lastAttemptAt: clock.nowMs - ageMs,
        });
        await stg.saveOutbox([seedTtl('ttl-fresh', sixDays - 1), seedTtl('ttl-stale', sixDays)]);
        st.retryNow();
        await clock.advance(100);
        assert.ok(order.includes('ttl-fresh'));
        assert.ok(!order.includes('ttl-stale'));
        assert.equal(st.outbox.peek().find((e) => e.clientOpId === 'ttl-stale')?.status, 'unknown');
      } finally {
        st.dispose();
        queue.dispose();
      }
    });
  });

  it('preserves causal dependsOn across auto-rebase + crash/reload', async () => {
    await runSeeded('rebase-reload-causal', 0x05eb_a5e1, async ({ clock, rng }) => {
      const server = createMemoryTransport({ storeId: 'default', now: () => clock.nowMs });
      const ac = new AbortController();
      await server.commit({
        storeId: 'default',
        clientOpId: 'init',
        preconditions: [],
        ops: [{ PutNode: { id: 'doc', tags: [], body: { a: 0, b: 0 } } }],
      }, ac.signal);
      const idb = makeSimIdb();
      const wl = makeSimWebLocks();
      const commits: string[] = [];
      let failRebasedOnce = true;

      const mkTab = async (tid: string) => {
        const stg = createIdbStorage({ instanceId: 'i', principalHash: 'p', storeId: 'default', indexedDB: idb.factory });
        const queue = createQueue({ host: clock.queueHost() });
        const st = createState({
          transport: {
            connect: (c, fn, s) => server.connect(c, fn, s),
            read: (sid, q, s) => server.read(sid, q, s) as Promise<TransportReadResult>,
            commit: async (req, s) => {
              const isParent = 'PatchNode' in req.ops[0]!;
              if (isParent && req.clientOpId !== 'parent' && failRebasedOnce) {
                failRebasedOnce = false;
                return { ok: false, kind: 'backend', message: '503', sent: true, retryAfterMs: 500 };
              }
              const r = await server.commit(req, s);
              if (r.ok) commits.push(isParent ? 'parent' : 'child');
              return r as TransportCommitResult;
            },
            probeOp: (sid, id, s) => server.probeOp!(sid, id, s),
          },
          storage: stg,
          queue,
          instanceId: 'i',
          principalHash: 'p',
          channelFactory: null,
          url: null,
          retryBaseMs: 50,
          now: () => clock.nowMs,
          random: () => rng.next(),
          locks: createLeaderLock({ locks: wl.forTab(tid), tabId: tid }),
        });
        await st.ready;
        return { st, queue };
      };

      const t1 = await mkTab('t1');
      await clock.advance(20);
      server.setFaults({ offline: true });
      await clock.flushMicrotasks();
      await t1.st.enqueue({
        clientOpId: 'parent',
        door: 'two-way',
        preconditions: [{ NodeVersion: { id: 'doc', expected: 1 } }],
        ops: [{ PatchNode: { id: 'doc', patch: { a: 1 } } }],
      });
      await t1.st.enqueue({
        clientOpId: 'child',
        door: 'two-way',
        dependsOn: ['parent'],
        preconditions: [],
        ops: [{ PutNode: { id: 'child-node', body: { ok: true } } }],
      });
      // Bump disjoint field `b` on server while offline, then reconnect so `parent` rebases to a new clientOpId.
      server.setFaults({ offline: false });
      await server.commit({
        storeId: 'default',
        clientOpId: 'srv-b',
        preconditions: [],
        ops: [{ PatchNode: { id: 'doc', patch: { b: 2 } } }],
      }, ac.signal);
      await clock.advance(50);
      // Crash t1 while rebased parent is backed off (500ms), before it commits.
      t1.st.dispose();
      t1.queue.dispose();
      wl.crashTab('t1');
      // On reload, fail parent once more with 500ms backoff so `child` would jump ahead if alias was lost!
      failRebasedOnce = true;
      const t2 = await mkTab('t2');
      await clock.advance(1_500);
      t2.st.dispose();
      t2.queue.dispose();
      assert.deepEqual(commits, ['parent', 'child'], `Causal order broken across rebase+reload: ${commits.join(',')}`);
    });
  });

  it('simulates state.ts causal outbox, probeOp, SSE gaps, and multi-tab failover across seeds', async () => {
    const seeds = parseSimSeeds(process.env, 0xa11c_e001, 16);
    const stats = emptyOutboxStats();
    for (const seed of seeds) {
      await runSeeded('outbox', seed, (env) => runOutboxSimulation(env, stats));
    }
    if (!process.env['IMP_SIM_SEED']?.trim() && seeds.length >= 16) {
      assert.ok(stats.committed > 50, `expected >50 commits, got ${stats.committed}`);
      assert.ok(stats.permFailed > 0, 'expected permanent 4xx failures exercised');
      assert.ok(stats.blockedByFail > 0, 'expected blocked dependents exercised');
      assert.ok(stats.dropAfterCommit > 0, 'expected drop-after-commit exercised');
      assert.ok(stats.probeRecovered > 0, 'expected probeOp recovery exercised');
      assert.ok(stats.outOfOrderRetries > 0, 'expected out-of-order retries exercised');
      assert.ok(stats.sseGaps > 0, 'expected SSE gaps exercised');
      assert.ok(stats.leaderCrashes > 0, 'expected leader crashes exercised');
      assert.ok(stats.leaseSeeds > 0, 'expected localStorage lease fallback exercised');
      assert.ok(stats.concurrentEnqueues > 0, 'expected concurrent multi-tab enqueues exercised');
    }
  });

  it('simulates StoreTransport HTTP 4xx permanent vs 408/429/5xx/202 transient retries across seeds', async () => {
    const seeds = parseSimSeeds(process.env, 0x4005_0001, 10);
    for (const seed of seeds) {
      await runSeeded('store-http', seed, runStoreHttpSimulation);
    }
  });

  it('simulates idb.ts read-through, boot-snapshot LRU, quota cascade, and sign-out wipe across seeds', async () => {
    const seeds = parseSimSeeds(process.env, 0x1db0_0001, 16);
    for (const seed of seeds) {
      await runSeeded('idb', seed, runIdbSimulation);
    }
  });

  it('simulates sw.ts atomic ui_version swap, rollback, offline nav, and sign-out wipe across seeds', async () => {
    const seeds = parseSimSeeds(process.env, 0x5700_0001, 22);
    const stats = emptySwStats();
    for (const seed of seeds) {
      await runSeeded('sw', seed, (env) => runSwSimulation(env, stats));
    }
    if (!process.env['IMP_SIM_SEED']?.trim() && seeds.length >= 22) {
      assert.ok(stats.precached > 30, `expected >30 precaches, got ${stats.precached}`);
      assert.ok(stats.failedPrecaches > 0, 'expected failed precaches exercised');
      assert.ok(stats.putFailures > 0, 'expected cache.put failures exercised');
      assert.ok(stats.offlineNavs > 0, 'expected offline navigations exercised');
      assert.ok(stats.graphChecks > 0, 'expected module-graph checks exercised');
      assert.ok(stats.midFlightPurges > 0, 'expected mid-flight purges exercised');
      assert.ok(stats.restarts > 0, 'expected SW restarts exercised');
      assert.ok(stats.concurrentPrecaches > 0, 'expected concurrent precaches exercised');
    }
  });

  it('replays identical deterministic traces for the same seed', async () => {
    const seed = 0x2026_1223;
    const a1 = await runSeeded('replay-outbox-1', seed, (env) => runOutboxSimulation(env, emptyOutboxStats()));
    const a2 = await runSeeded('replay-outbox-2', seed, (env) => runOutboxSimulation(env, emptyOutboxStats()));
    assert.deepEqual(a1, a2, 'outbox simulation trace was not deterministic across identical seeds');

    const b1 = await runSeeded('replay-idb-1', seed, runIdbSimulation);
    const b2 = await runSeeded('replay-idb-2', seed, runIdbSimulation);
    assert.deepEqual(b1, b2, 'idb simulation trace was not deterministic across identical seeds');

    const c1 = await runSeeded('replay-sw-1', seed, (env) => runSwSimulation(env, emptySwStats()));
    const c2 = await runSeeded('replay-sw-2', seed, (env) => runSwSimulation(env, emptySwStats()));
    assert.deepEqual(c1, c2, 'sw simulation trace was not deterministic across identical seeds');
  });
});
