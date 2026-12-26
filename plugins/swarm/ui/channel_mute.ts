// Persisted, store-scoped channel mute state and muted unread rollup helpers.
// Backed by `state.local('persisted', ...)` (zero raw Web Storage, cross-tab
// BroadcastChannel sync with replace semantics); never mutates read cursors.

import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import { IDB_PREFIX, type PurgeTarget, onCrossTabPurge } from '@imp/core/idb.js';
import { LOADING_DELAY_MS, MOTION_EASING, tierDurationMs } from '@imp/core/motion.js';
import { type ReadonlySignal, type Signal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, InboundSyncEvent, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { ReplySummary } from './graph.js';
import type { ProjectWaitingInput, WaitingProjection, WaitingStoreState } from './waiting.js';

/** Persisted `state.local('persisted', ...)` key for per-store muted channel IDs. */
export const CHANNEL_MUTE_STORAGE_KEY = 'swarm.channel.muted' as const;

const CHANNEL_PREFIX = 'channel:';
const MAX_CHANNEL_LEN = 64;
const MAX_MUTED_CHANNELS = 512;
const MAX_MUTED_STORES = 32;
const EMPTY_MUTED: ReadonlySet<string> = new Set();
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

const isObj = (v: unknown): v is Record<string, unknown> =>
  Boolean(v && typeof v === 'object' && !Array.isArray(v));
const ownList = (m: Record<string, string[]>, k: string): string[] | undefined =>
  Object.hasOwn(m, k) ? m[k] : undefined;
const normSid = (raw?: string): string => {
  const s = raw?.trim() || 'default';
  return PROTO_KEYS.has(s) ? 'default' : s;
};

/** Strips a single leading `channel:`, `>`, or `#` prefix without splitting on `::` namespaces. */
export function normalizeChannelParam(raw: string | null | undefined): string {
  if (typeof raw !== 'string') return '';
  const lower = raw.trim().toLowerCase();
  if (!lower) return '';
  if (lower.startsWith(CHANNEL_PREFIX)) return lower.slice(CHANNEL_PREFIX.length).trim();
  if (lower.startsWith('>') || lower.startsWith('#')) return lower.slice(1).trim();
  return lower;
}

const normMuteId = (raw: unknown): string => {
  const s = typeof raw === 'string' ? normalizeChannelParam(raw) : '';
  return s && s.length <= MAX_CHANNEL_LEN && !PROTO_KEYS.has(s) ? s : '';
};

/** Formats an unread count for compact badges (`99+` cap). */
export function formatUnreadCount(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return '';
  return count > 99 ? '99+' : String(Math.floor(count));
}

/** Validates persisted `swarm.channel.muted` JSON (`null` when malformed). */
export function parsePersistedChannelMutes(raw: unknown): Record<string, string[]> | null {
  if (!isObj(raw) || raw['v'] !== 1 || !isObj(raw['m'])) return null;
  const src = raw['m'];
  const out: Record<string, string[]> = {};
  let n = 0;
  for (const k of Object.keys(src)) {
    const arr = src[k];
    if (!k || PROTO_KEYS.has(k) || !Array.isArray(arr)) continue;
    const ids = new Set<string>();
    for (const x of arr) {
      const id = normMuteId(x);
      if (id) {
        ids.add(id);
        if (ids.size >= MAX_MUTED_CHANNELS) break;
      }
    }
    if (ids.size) {
      out[k] = [...ids].sort();
      if (++n >= MAX_MUTED_STORES) break;
    }
  }
  return out;
}

const setEq = (a: ReadonlySet<string>, b?: readonly string[]): boolean =>
  a.size === (b?.length ?? 0) && (!b || b.every((x) => a.has(x)));

const mapEq = (a: Record<string, string[]>, b: Record<string, string[]>): boolean => {
  const ak = Object.keys(a);
  return ak.length === Object.keys(b).length && ak.every((k) => {
    const av = a[k]!;
    const bv = ownList(b, k);
    return Boolean(bv && av.length === bv.length && av.every((x, i) => x === bv[i]));
  });
};

type MuteSig = { value: JsonValue; peek(): JsonValue };

/** Minimal persisted state surface used by `ChannelMuteStore.bind`. */
export interface ChannelMuteStateHost {
  readonly sync?: { readonly value: { readonly storeId?: string }; peek(): { readonly storeId?: string } };
  local<T extends JsonValue>(scope: 'persisted', key: string, fallback: T): { value: T; peek(): T };
}

/** Reactive, store-scoped muted-channel set (non-destructive to read cursors). */
export interface ChannelMuteStore {
  readonly muted: ReadonlySignal<ReadonlySet<string>>;
  bind(state: ChannelMuteStateHost, abortSignal: AbortSignal, keyPrefix?: string): void;
  isMuted(channelId: string): boolean;
  setMuted(channelId: string, muted: boolean): boolean;
  rename(fromId: string, toId: string): boolean;
  reconcile(
    users: readonly { readonly id: string }[],
    resolveRename: (id: string) => string | null,
    prevUsers?: ReadonlyMap<string, unknown>,
  ): boolean;
  subscribe(onChange: () => void, abortSignal: AbortSignal): void;
}

/** Creates an isolated `ChannelMuteStore` with replace-on-sync cross-tab semantics. */
export function createChannelMuteStore(): ChannelMuteStore {
  const mutedSig = signal<ReadonlySet<string>>(EMPTY_MUTED);
  const bound = new Set<MuteSig>();
  let byStore: Record<string, string[]> = {};
  let sid = 'default';
  let writing = false;
  let dirty = false;

  const syncActive = (): void => {
    const list = ownList(byStore, sid);
    if (!setEq(mutedSig.peek(), list)) mutedSig.value = list?.length ? new Set(list) : EMPTY_MUTED;
  };
  const flush = (skip?: MuteSig): void => {
    if (!bound.size) { dirty = true; return; }
    dirty = false;
    const payload: JsonValue = Object.keys(byStore).length ? { v: 1, m: { ...byStore } } : null;
    writing = true;
    try {
      for (const s of bound) {
        if (s !== skip) {
          try { s.value = payload; } catch { /* tainted widget */ }
        }
      }
    } finally {
      writing = false;
    }
  };
  const writeActive = (next: Set<string>): boolean => {
    const list = [...next].sort().slice(0, MAX_MUTED_CHANNELS);
    if (setEq(mutedSig.peek(), list)) return false;
    const copy: Record<string, string[]> = { ...byStore };
    if (list.length) {
      copy[sid] = list;
      const ks = Object.keys(copy);
      if (ks.length > MAX_MUTED_STORES) {
        const drop = ks.find((k) => k !== sid);
        if (drop) delete copy[drop];
      }
    } else {
      delete copy[sid];
    }
    byStore = copy;
    flush();
    syncActive();
    return true;
  };

  return {
    muted: mutedSig,
    bind(state, abortSignal, keyPrefix = '') {
      if (abortSignal.aborted) return;
      const ps = state.local<JsonValue>('persisted', `${keyPrefix}${CHANNEL_MUTE_STORAGE_KEY}`, null);
      bound.add(ps);
      abortSignal.addEventListener('abort', () => { bound.delete(ps); }, { once: true });
      let init = false;
      effect(() => {
        const raw = ps.value;
        const nextSid = state.sync ? normSid(state.sync.value.storeId) : sid;
        untrack(() => {
          const moved = nextSid !== sid;
          sid = nextSid;
          if (!writing) {
            const inc = parsePersistedChannelMutes(raw);
            if (inc) {
              dirty = false;
              if (!mapEq(byStore, inc)) { byStore = inc; flush(ps); }
            } else if (!init && dirty) {
              flush();
            } else if (raw === null && Object.keys(byStore).length) {
              byStore = {};
              flush(ps);
            }
            init = true;
          }
          if (moved || !writing) syncActive();
        });
      }, { signal: abortSignal });
    },
    isMuted: (id) => mutedSig.peek().has(normMuteId(id)),
    setMuted(channelId, want) {
      const id = normMuteId(channelId);
      const cur = mutedSig.peek();
      if (!id || cur.has(id) === want) return false;
      const next = new Set(cur);
      if (want) next.add(id); else next.delete(id);
      return writeActive(next);
    },
    rename(fromId, toId) {
      const from = normMuteId(fromId);
      const to = normMuteId(toId);
      const cur = mutedSig.peek();
      if (!from || !to || from === to || !cur.has(from)) return false;
      const next = new Set(cur);
      next.delete(from);
      next.add(to);
      return writeActive(next);
    },
    reconcile(users, resolveRename, prevUsers) {
      const cur = mutedSig.peek();
      if (!cur.size) return false;
      const live = new Set(users.map((u) => normMuteId(u.id)));
      const next = new Set<string>();
      for (const id of cur) {
        // Keep `main`, `::`-namespaced plugin channels (even when hidden), live user channels,
        // and newly cross-tab-muted channels not yet seen in `prevUsers` before their SSE arrives.
        if (id === 'main' || id.includes('::') || live.has(id) || (prevUsers && !prevUsers.has(id))) {
          next.add(id);
        } else {
          const to = normMuteId(resolveRename(id));
          if (to) next.add(to);
        }
      }
      return writeActive(next);
    },
    subscribe(onChange, abortSignal) {
      if (abortSignal.aborted) return;
      let init = false;
      effect(() => {
        void mutedSig.value;
        if (!init) { init = true; return; }
        untrack(onChange);
      }, { signal: abortSignal });
    },
  };
}

const MUTE_STORES = new WeakMap<object, ChannelMuteStore>();

/** Returns the shared `ChannelMuteStore` scoped to a `SwarmSharedBus`. */
export function acquireChannelMuteStore(bus: object): ChannelMuteStore {
  let s = MUTE_STORES.get(bus);
  if (!s) { s = createChannelMuteStore(); MUTE_STORES.set(bus, s); }
  return s;
}

/** Sums positive per-channel unread counts excluding muted channels and optional `excludeId`. */
export function sumUnmutedUnread(
  counts: ReadonlyMap<string, number>,
  muted?: ReadonlySet<string> | null,
  excludeId?: string,
): number {
  let total = 0;
  for (const [id, n] of counts) {
    if (id !== excludeId && n > 0 && !muted?.has(id)) total += n;
  }
  return total;
}

/** Stops bubbling pointer/click events on a row-menu trigger (preserving capture-phase dismiss). */
export function isolateChannelMenuTrigger(el: HTMLElement, abortSignal: AbortSignal): void {
  for (const ev of ['pointerdown', 'click'] as const) {
    el.addEventListener(ev, (e) => e.stopPropagation(), { signal: abortSignal });
  }
}

/** Builds a canonical shareable URL for a Chat channel, preserving an explicit `store_id` param. */
export function buildChannelLink(channelId: string, baseHref?: string): string {
  const norm = normalizeChannelParam(channelId) || 'main';
  const rel = norm === 'main' ? '/' : `/?channel=${encodeURIComponent(norm)}`;
  if (!baseHref) return rel;
  try {
    const u = new URL(baseHref);
    const sid = u.searchParams.get('store_id');
    u.search = '';
    u.hash = '';
    if (sid) u.searchParams.set('store_id', sid);
    if (norm !== 'main') u.searchParams.set('channel', norm);
    return u.toString();
  } catch {
    return rel;
  }
}

// Shared zero-DOM-eval SWR, partitioned 8-item L1 LRU, single-flight GET & 4-way load-state helpers.

/** Quiet delay (ms) before revealing delayed cold-load skeletons. */
export const SWARM_LOADING_DELAY_MS = LOADING_DELAY_MS;

/** Maximum recently opened thread/agent-detail scopes retained per partitioned L1 LRU. */
export const SWARM_DETAIL_LRU_MAX = 8;

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const PREFETCH_KEY = Symbol.for('imp.prefetch.v1');
type IdleWarmHintFn = (kind: 'unread_channel' | 'needs_you', value: string | null) => void;
const idleWarmHintByBus = new WeakMap<object, IdleWarmHintFn>();

/** Reads the host-published `@imp/core/prefetch` scheduler via `Symbol.for('imp.prefetch.v1')`. */
export function getSharedPrefetch(): import('@imp/core/prefetch.js').PrefetchScheduler | undefined {
  const raw = (globalThis as Record<symbol, unknown>)[PREFETCH_KEY];
  if (!raw || typeof raw !== 'object') return undefined;
  const p = raw as Partial<import('@imp/core/prefetch.js').PrefetchScheduler>;
  return typeof p.intent === 'function' && typeof p.cancel === 'function' && typeof p.consume === 'function'
    ? (p as import('@imp/core/prefetch.js').PrefetchScheduler)
    : undefined;
}

/** Registers the Workbench host's post-boot `idleWarm` hint callback on a Swarm bus. */
export function setBusIdleWarmHint(bus: object, fn: IdleWarmHintFn, signal?: AbortSignal): void {
  if (signal?.aborted) return;
  idleWarmHintByBus.set(bus, fn);
  signal?.addEventListener('abort', () => { if (idleWarmHintByBus.get(bus) === fn) idleWarmHintByBus.delete(bus); }, { once: true });
}

/** Publishes a top-3 `idleWarm` hint to the Workbench host if registered on `bus`. */
export function emitBusIdleWarmHint(bus: object | undefined, kind: 'unread_channel' | 'needs_you', value: string | null): void {
  if (bus) idleWarmHintByBus.get(bus)?.(kind, value);
}
const MAX_ETAG_ENTRIES = 64;
const JSON_ACCEPT = 'application/json';

type EffectOwner = NonNullable<Parameters<typeof effect>[1]>['owner'];

/** Canonical `(instanceId, principalHash, storeId)` tenant partition for Swarm L1 caches. */
export interface SwarmCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

/** Optional fence arguments forwarded to `OfflineCache.peekPage`. */
export interface SwarmPeekPageOptions {
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  readonly allowStale?: boolean;
  readonly maxAgeMs?: number;
}

/** Minimal cached page record returned by `peekPage` / `getPage`. */
export interface SwarmCachedPage<T = JsonValue> {
  readonly payload: T;
  readonly stale?: boolean;
  readonly asOfSeq?: number;
  readonly fetchedAt?: number;
}

/** Minimal structural contract for the host-published offline cache (zero cross-plugin imports). */
export interface SwarmOfflineCacheLike {
  readonly partition?: SwarmCachePartition;
  peekPage?<T = JsonValue>(key: string, opts?: SwarmPeekPageOptions): SwarmCachedPage<T> | null;
  getPage<T = JsonValue>(key: string): Promise<SwarmCachedPage<T> | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
  acquireBlobUrl(
    blobId: string,
    opts?: {
      readonly signal?: AbortSignal;
      readonly filename?: string;
      readonly thumbWidth?: 320 | 640;
      readonly element?: HTMLImageElement | null;
      readonly target?: HTMLImageElement | null;
    },
  ): Promise<{ readonly url: string; readonly safeInline: boolean; release(): void }>;
  clearMemory?(): void;
  handleAuthRequired?(): Promise<void>;
}

/** Reads the host-published offline cache structurally via `Symbol.for('imp.offlineCache.v1')`. */
export function getSharedOfflineCache(): SwarmOfflineCacheLike | null {
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!raw || typeof raw !== 'object') return null;
  const c = raw as Partial<SwarmOfflineCacheLike>;
  return typeof c.getPage === 'function' && typeof c.putPage === 'function' && typeof c.acquireBlobUrl === 'function'
    ? (c as SwarmOfflineCacheLike)
    : null;
}

/** True when `sync` indicates an auth-required / paused-for-auth session state. */
export function isSwarmAuthBlocked(sync: unknown): boolean {
  if (!isObj(sync)) return false;
  return sync['authRequired'] === true || sync['phase'] === 'paused_auth' || sync['phase'] === 'auth_required';
}

/** True when `cache` is scoped to the requested `storeId` (defaults to `'default'` when unpartitioned). */
export function cacheMatchesStore(cache: SwarmOfflineCacheLike | null | undefined, storeId?: string): boolean {
  if (!cache) return false;
  const want = normSid(storeId);
  const cp = cache.partition?.storeId;
  return cp ? normSid(cp) === want : want === 'default';
}

/** Resolves the normalized `(instanceId, principalHash, storeId)` tuple for a cache and store. */
export function resolveSwarmPartition(
  cache?: SwarmOfflineCacheLike | null,
  storeId?: string,
  override?: Partial<SwarmCachePartition>,
): SwarmCachePartition {
  const p = cache?.partition;
  const instanceId = override?.instanceId?.trim() || p?.instanceId?.trim() || 'default';
  const principalHash = override?.principalHash?.trim() || p?.principalHash?.trim() || 'anon';
  const sid = normSid(override?.storeId || storeId || p?.storeId);
  const dbName = override?.dbName?.trim() || (p?.dbName?.trim() && normSid(p.storeId) === sid ? p.dbName.trim() : '');
  return Object.freeze({ instanceId, principalHash, storeId: sid, ...(dbName ? { dbName } : {}) });
}

/** Formats a collision-free key for `(instanceId, principalHash, storeId)` plus optional viewer handle. */
export function formatSwarmPartitionKey(part: SwarmCachePartition, viewer?: string): string {
  return `${part.instanceId}\0${part.principalHash}\0${part.storeId}\0${(viewer ?? '').trim().toLowerCase()}`;
}

/** Synchronously peeks a partition-fenced page from `cache`'s L1 mirror (`null` on miss/mismatch). */
export function peekSwarmPage<T = JsonValue>(
  cache: SwarmOfflineCacheLike | null | undefined,
  key: string,
  storeId?: string,
): SwarmCachedPage<T> | null {
  if (!cache || !key || PROTO_KEYS.has(key) || typeof cache.peekPage !== 'function') return null;
  if (!cacheMatchesStore(cache, storeId)) return null;
  const p = cache.partition;
  try {
    return cache.peekPage<T>(key, {
      ...(p?.instanceId ? { instanceId: p.instanceId } : {}),
      ...(p?.principalHash ? { principalHash: p.principalHash } : {}),
      storeId: normSid(storeId),
    }) ?? null;
  } catch {
    return null;
  }
}

/** Synchronously peeks a raw `snap:<name>` page record when its partition matches `storeId`. */
export function peekSwarmSnapRaw(
  cache: SwarmOfflineCacheLike | null | undefined,
  name: string,
  storeId?: string,
): { readonly key: string; readonly payload: unknown; readonly fetchedAt?: number } | null {
  const key = `snap:${name}`;
  const hit = peekSwarmPage<unknown>(cache, key, storeId);
  if (!hit || hit.payload == null) return null;
  return { key, payload: hit.payload, ...(hit.fetchedAt !== undefined ? { fetchedAt: hit.fetchedAt } : {}) };
}

/** Synchronously peeks and parses a `snap:<name>` page from `cache`'s L1 mirror. */
export function peekSwarmSnap<T>(
  cache: SwarmOfflineCacheLike | null | undefined,
  name: string,
  storeId: string | undefined,
  map: (raw: unknown) => T | null,
): T | null {
  const hit = peekSwarmSnapRaw(cache, name, storeId);
  if (!hit) return null;
  try {
    return map(hit.payload);
  } catch {
    return null;
  }
}

/** Writes a `snap:<name>` page into `cache` when its partition matches `storeId`. */
export function putSwarmSnap(
  cache: SwarmOfflineCacheLike | null | undefined,
  name: string,
  storeId: string | undefined,
  payload: JsonValue,
  asOfSeq?: number,
): Promise<boolean> {
  if (!cache || !cacheMatchesStore(cache, storeId)) return Promise.resolve(false);
  return cache.putPage({
    key: `snap:${name}`,
    scopeKey: 'snap',
    kind: 'snap',
    payload,
    ...(asOfSeq !== undefined ? { asOfSeq } : {}),
  }).catch(() => false);
}

export type SwarmWipeTarget = PurgeTarget | Partial<SwarmCachePartition>;

interface WipeHook {
  readonly getPartition: () => SwarmCachePartition | null;
  readonly onWipe: () => void;
}

const wipeHooks = new Set<WipeHook>();
let unsubPurge: (() => void) | null = null;
let cachePurgeBc: BroadcastChannel | null = null;
let wipeEpoch = 0;

/** Current monotonic epoch incremented on every synchronous Swarm cache/auth wipe. */
export function getSwarmWipeEpoch(): number {
  return wipeEpoch;
}

function matchesWipeTarget(part: SwarmCachePartition | null, target?: SwarmWipeTarget): boolean {
  if (target == null) return true;
  if (typeof target === 'string') return !part?.dbName || part.dbName === target;
  if (!part) return true;
  if (target.instanceId && part.instanceId !== target.instanceId) return false;
  if ('principalHash' in target && target.principalHash && part.principalHash !== target.principalHash) return false;
  if ('storeId' in target && target.storeId && part.storeId !== target.storeId) return false;
  if ('dbName' in target && target.dbName && part.dbName && part.dbName !== target.dbName) return false;
  return true;
}

interface EtagEntry {
  readonly etag: string;
  readonly part: SwarmCachePartition;
  readonly url: string;
  readonly cacheRef: object | null;
  readonly cacheKey: string;
}

interface InflightGet {
  readonly ac: AbortController;
  readonly part: SwarmCachePartition;
  readonly url: string;
  promise: Promise<SwarmGetResult>;
  refs: number;
  settled: boolean;
  onPromote?: (() => void) | undefined;
}

const inflightByClient = new WeakMap<object, Map<string, InflightGet>>();
const etagsByClient = new WeakMap<object, Map<string, EtagEntry>>();
const trackedInflight = new Set<WeakRef<Map<string, InflightGet>>>();
const trackedEtags = new Set<WeakRef<Map<string, EtagEntry>>>();

function pruneTracked<V extends { readonly part: SwarmCachePartition }>(
  refs: Set<WeakRef<Map<string, V>>>,
  target?: SwarmWipeTarget,
): void {
  for (const ref of refs) {
    const m = ref.deref();
    if (!m) { refs.delete(ref); continue; }
    for (const [k, v] of m) {
      if (matchesWipeTarget(v.part, target)) m.delete(k);
    }
  }
}

/** Registers a synchronous wipe listener for 401/sign-out/cross-tab purge (auto-disposed on `sig`). */
export function registerSwarmWipeHook(
  onWipe: () => void,
  getPartition: () => SwarmCachePartition | null,
  sig?: AbortSignal,
): () => void {
  if (sig?.aborted) return () => {};
  const hook: WipeHook = { getPartition, onWipe };
  wipeHooks.add(hook);
  if (!unsubPurge) {
    unsubPurge = onCrossTabPurge((target) => { wipeSwarmCaches({ target }); });
    if (typeof BroadcastChannel === 'function') {
      try {
        const bc = new BroadcastChannel(`${IDB_PREFIX}:cache-purge`);
        bc.onmessage = (ev) => {
          const d: unknown = ev.data;
          if (isObj(d) && typeof d['instanceId'] === 'string' && typeof d['dbName'] === 'string') {
            wipeSwarmCaches({ target: { instanceId: d['instanceId'], dbName: d['dbName'] } });
          }
        };
        (bc as { unref?(): void }).unref?.();
        cachePurgeBc = bc;
      } catch { /* ignore unavailable BroadcastChannel */ }
    }
  }
  const stop = (): void => {
    if (!wipeHooks.delete(hook)) return;
    sig?.removeEventListener('abort', stop);
    if (wipeHooks.size === 0 && unsubPurge) {
      const fn = unsubPurge;
      unsubPurge = null;
      fn();
      if (cachePurgeBc) {
        const bc = cachePurgeBc;
        cachePurgeBc = null;
        try { bc.close(); } catch { /* ignore */ }
      }
    }
  };
  sig?.addEventListener('abort', stop, { once: true });
  return stop;
}

/** Synchronously wipes matching Swarm L1 LRUs, ETags, in-flight dedup slots, and optional host cache. */
export function wipeSwarmCaches(opts?: {
  readonly target?: SwarmWipeTarget;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly auth?: boolean;
}): void {
  wipeEpoch += 1;
  const target = opts?.target;
  pruneTracked(trackedEtags, target);
  pruneTracked(trackedInflight, target);
  const c = opts?.cache;
  if (c) {
    c.clearMemory?.();
    if (opts?.auth && typeof c.handleAuthRequired === 'function') {
      void Promise.resolve(c.handleAuthRequired()).catch(() => undefined);
    }
  }
  for (const h of [...wipeHooks]) {
    if (matchesWipeTarget(h.getPartition(), target)) h.onWipe();
  }
}

/** Synchronously wipes Swarm L1 caches for the caller's `(instanceId, principalHash)` after HTTP 401. */
export function wipeSwarmAuth(cache: SwarmOfflineCacheLike | null | undefined, storeId?: string): void {
  const p = resolveSwarmPartition(cache, storeId);
  wipeSwarmCaches({ target: { instanceId: p.instanceId, principalHash: p.principalHash }, cache: cache ?? null, auth: true });
}

/** Bounded, O(1), strictly `(instanceId, principalHash, storeId)`-partitioned in-memory L1 LRU. */
export interface ScopedLru<V> {
  readonly max: number;
  readonly size: number;
  readonly partitionKey: string;
  syncPartition(part: SwarmCachePartition, viewer?: string, cacheRef?: object | null): boolean;
  get(key: string, part: SwarmCachePartition, viewer?: string, cacheRef?: object | null): V | undefined;
  set(key: string, value: V, part: SwarmCachePartition, viewer?: string, cacheRef?: object | null): void;
  delete(key: string): boolean;
  clear(): void;
  dispose(): void;
  keys(): string[];
  entries(): Array<[string, V]>;
}

/** Creates a bounded partitioned L1 LRU wiped synchronously on scope change, purge/401, and abort. */
export function createScopedLru<V>(opts: {
  readonly max?: number;
  readonly signal?: AbortSignal;
  readonly onWipe?: () => void;
} = {}): ScopedLru<V> {
  const max = Math.max(0, Math.trunc(opts.max ?? SWARM_DETAIL_LRU_MAX));
  const map = new Map<string, V>();
  let curKey = '';
  let curPart: SwarmCachePartition | null = null;
  let curCache: object | null = null;
  let disposed = Boolean(opts.signal?.aborted);

  const clear = (): void => { map.clear(); };
  const syncPartition = (part: SwarmCachePartition, viewer?: string, cacheRef?: object | null): boolean => {
    const nextKey = formatSwarmPartitionKey(part, viewer);
    const nextCache = cacheRef ?? null;
    const changed = curKey !== '' && (curKey !== nextKey || (curCache !== null && nextCache !== curCache));
    if (changed) map.clear();
    curKey = nextKey;
    curPart = part;
    curCache = nextCache;
    return changed;
  };

  const stopWipe = !disposed
    ? registerSwarmWipeHook(() => { clear(); opts.onWipe?.(); }, () => curPart, opts.signal)
    : () => {};
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clear();
    stopWipe();
    opts.signal?.removeEventListener('abort', dispose);
  };
  if (!disposed) opts.signal?.addEventListener('abort', dispose, { once: true });

  return {
    max,
    get size() { return map.size; },
    get partitionKey() { return curKey; },
    syncPartition,
    get(key, part, viewer, cacheRef) {
      if (disposed) return undefined;
      syncPartition(part, viewer, cacheRef);
      if (!key || PROTO_KEYS.has(key) || !map.has(key)) return undefined;
      const val = map.get(key)!;
      map.delete(key);
      map.set(key, val);
      return val;
    },
    set(key, value, part, viewer, cacheRef) {
      if (disposed) return;
      syncPartition(part, viewer, cacheRef);
      if (!key || PROTO_KEYS.has(key) || max <= 0) return;
      map.delete(key);
      map.set(key, value);
      while (map.size > max) {
        const oldest = map.keys().next().value;
        if (oldest === undefined) break;
        map.delete(oldest);
      }
    },
    delete: (key) => map.delete(key),
    clear,
    dispose,
    keys: () => Array.from(map.keys()),
    entries: () => Array.from(map.entries()),
  };
}

export type SwarmScopeWipeReason = 'scope' | 'reset' | 'auth' | 'purge' | 'unmount';

/** Watches sync store/auth/epoch-reset, viewer, cache partition & purge without churning on store writes. */
export function watchSwarmCacheScope(opts: {
  readonly sync?: ReadonlySignal<{
    readonly storeId?: string;
    readonly phase?: string;
    readonly storeEpoch?: number;
    readonly authRequired?: boolean;
  }> | undefined;
  readonly getStoreId: () => string;
  readonly getViewer?: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly signal: AbortSignal;
  readonly owner?: EffectOwner;
  readonly onWipe: (reason: SwarmScopeWipeReason) => void;
  readonly onLive?: () => void;
}): void {
  const { signal: sig } = opts;
  if (sig.aborted) { opts.onWipe('unmount'); return; }
  let prevKey: string | null = null;
  let prevPart: SwarmCachePartition | null = null;
  let prevCache: object | null = null;
  let prevEpoch: number | null = null;
  let prevAuth = false;
  let prevPhase = '';

  registerSwarmWipeHook(() => opts.onWipe('purge'), () => prevPart, sig);
  sig.addEventListener('abort', () => opts.onWipe('unmount'), { once: true });

  effect(() => {
    const s = opts.sync?.value;
    const cache = opts.getCache ? opts.getCache() : getSharedOfflineCache();
    const sid = opts.getStoreId().trim() || s?.storeId?.trim() || 'default';
    const viewer = opts.getViewer?.() ?? '';
    const part = resolveSwarmPartition(cache, sid, opts.getPartition?.());
    const key = formatSwarmPartitionKey(part, viewer);
    const ep = typeof s?.storeEpoch === 'number' ? s.storeEpoch : 0;
    const phase = s?.phase ?? 'live';
    const auth = isSwarmAuthBlocked(s);
    const scopeChanged = prevKey !== null && (prevKey !== key || (prevCache !== null && cache !== prevCache));
    const seqReset = !scopeChanged && prevEpoch !== null && ep !== prevEpoch;
    const becameLive = prevPhase !== '' && (prevPhase !== 'live' || prevAuth) && phase === 'live' && !auth;
    const oldPart = prevPart;
    prevKey = key;
    prevPart = part;
    prevCache = cache;
    prevEpoch = ep;
    prevPhase = phase;
    if (auth) {
      if (!prevAuth) {
        prevAuth = true;
        wipeEpoch += 1;
        const tgt = { instanceId: part.instanceId, principalHash: part.principalHash };
        pruneTracked(trackedEtags, tgt);
        pruneTracked(trackedInflight, tgt);
        if (cache && (!cache.partition || matchesWipeTarget(cache.partition, tgt))) cache.clearMemory?.();
        untrack(() => opts.onWipe('auth'));
      }
      return;
    }
    prevAuth = false;
    if (scopeChanged || seqReset) {
      if (oldPart) {
        pruneTracked(trackedEtags, oldPart);
        pruneTracked(trackedInflight, oldPart);
      }
      untrack(() => opts.onWipe(scopeChanged ? 'scope' : 'reset'));
      return;
    }
    if (becameLive && opts.onLive) untrack(() => opts.onLive!());
  }, { signal: sig, ...(opts.owner !== undefined ? { owner: opts.owner } : {}) });
}

function makeAbortError(): Error {
  return Object.assign(new Error('The operation was aborted.'), { name: 'AbortError' });
}

function getBucket<V>(
  wm: WeakMap<object, Map<string, V>>,
  refs: Set<WeakRef<Map<string, V>>>,
  client: object,
): Map<string, V> {
  let m = wm.get(client);
  if (!m) {
    m = new Map();
    wm.set(client, m);
    refs.add(new WeakRef(m));
  }
  return m;
}

/** Records a response ETag bound to `(client, partition, url)` and its backing cache key (no payload retained). */
export function recordSwarmEtag(
  client: object,
  part: SwarmCachePartition,
  url: string,
  etag: string,
  cache: SwarmOfflineCacheLike | null | undefined,
  cacheKey = '',
): void {
  const clean = etag.trim();
  const key = `${formatSwarmPartitionKey(part)}\0${url}`;
  const m = getBucket(etagsByClient, trackedEtags, client);
  if (!clean) { m.delete(key); return; }
  m.delete(key);
  m.set(key, { etag: clean, part, url, cacheRef: cache ?? null, cacheKey });
  while (m.size > MAX_ETAG_ENTRIES) {
    const oldest = m.keys().next().value;
    if (oldest === undefined) break;
    m.delete(oldest);
  }
}

function readSwarmEtag(
  client: object,
  part: SwarmCachePartition,
  url: string,
  cache: SwarmOfflineCacheLike | null | undefined,
  cacheKey?: string,
): string {
  const m = etagsByClient.get(client);
  if (!m) return '';
  const key = `${formatSwarmPartitionKey(part)}\0${url}`;
  const ent = m.get(key);
  if (!ent) return '';
  if (ent.cacheRef !== (cache ?? null)) { m.delete(key); return ''; }
  const ck = cacheKey || ent.cacheKey;
  if (cache && ck && typeof cache.peekPage === 'function' && !peekSwarmPage(cache, ck, part.storeId)) {
    m.delete(key);
    return '';
  }
  return ent.etag;
}

/** Drops matching in-flight dedup slots (without aborting callers) and ETags after a mutation. */
export function invalidateSwarmGet(client: object, urlPrefix?: string): void {
  for (const m of [inflightByClient.get(client), etagsByClient.get(client)]) {
    if (!m) continue;
    for (const [k, v] of m) {
      if (!urlPrefix || v.url.startsWith(urlPrefix)) m.delete(k);
    }
  }
}

/** Parsed response envelope returned by `singleFlightGet`. */
export interface SwarmGetResult {
  readonly ok: boolean;
  readonly status: number;
  readonly notModified: boolean;
  readonly text: string;
  readonly json: unknown;
  readonly etag: string;
  readonly headers: Headers | null;
}

/** Options controlling `singleFlightGet` partitioning, abort, ETag/304 fallback, and cache bypass. */
export interface SwarmGetOptions {
  readonly partition?: SwarmCachePartition;
  readonly storeId?: string;
  readonly signal?: AbortSignal | undefined;
  readonly bypassCache?: boolean | undefined;
  readonly cache?: SwarmOfflineCacheLike | null | undefined;
  readonly cacheKey?: string | undefined;
  readonly fallbackJson?: unknown;
  readonly priority?: RequestPriority | undefined;
  readonly fetch?: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
  readonly onPromote?: (() => void) | undefined;
}

/** Coalesces concurrent identical GETs per `(client, partition, url)` with ref-counted per-caller abort. */
export function singleFlightGet(
  client: Pick<ImpClient, 'fetch'>,
  url: string,
  opts: SwarmGetOptions = {},
): Promise<SwarmGetResult> {
  const sig = opts.signal;
  if (sig?.aborted) return Promise.reject(makeAbortError());
  const cache = opts.cache ?? null;
  const part = opts.partition ?? resolveSwarmPartition(cache, opts.storeId);
  const bypass = opts.bypassCache === true;
  const key = `${formatSwarmPartitionKey(part)}\0${url}`;
  const bucket = getBucket(inflightByClient, trackedInflight, client);
  let entry = bypass ? undefined : bucket.get(key);

  if (!entry) {
    const ac = new AbortController();
    const hasFallback = !bypass && opts.fallbackJson !== undefined;
    const fallback = opts.fallbackJson;
    const sentEtag = hasFallback ? readSwarmEtag(client, part, url, cache, opts.cacheKey) : '';
    const myEpoch = wipeEpoch;
    const headers: Record<string, string> = { accept: JSON_ACCEPT };
    if (sentEtag) headers['if-none-match'] = sentEtag;
    const fn = opts.fetch ?? client.fetch.bind(client);
    const created: InflightGet = {
      ac,
      part,
      url,
      refs: 0,
      settled: false,
      onPromote: opts.fetch ? opts.onPromote : undefined,
      promise: null as unknown as Promise<SwarmGetResult>,
    };
    if (!bypass) bucket.set(key, created);
    created.promise = (async (): Promise<SwarmGetResult> => {
      try {
        const res = await fn(url, {
          method: 'GET', cache: 'no-store', headers, signal: ac.signal,
          ...(opts.priority ? { priority: opts.priority } : {}),
        });
        const hdrs = res.headers ?? null;
        if (res.status === 401) {
          const tgt = { instanceId: part.instanceId, principalHash: part.principalHash };
          const wipeCache = cache && (!cache.partition || matchesWipeTarget(cache.partition, tgt)) ? cache : null;
          wipeSwarmCaches({ target: tgt, cache: wipeCache, auth: true });
        }
        const etag = hdrs?.get?.('etag')?.trim() ?? '';
        if (res.status === 304 && sentEtag && hasFallback) {
          if (wipeEpoch !== myEpoch) throw makeAbortError();
          return { ok: true, status: 304, notModified: true, text: '', json: fallback, etag: etag || sentEtag, headers: hdrs };
        }
        let text = '';
        let json: unknown = null;
        if (typeof res.text === 'function') {
          try {
            text = await res.text();
            if (text) json = JSON.parse(text);
          } catch {
            json = null;
          }
        } else if (typeof res.json === 'function') {
          try { json = await res.json(); } catch { json = null; }
        }
        return { ok: res.ok, status: res.status, notModified: false, text, json, etag: wipeEpoch === myEpoch ? etag : '', headers: hdrs };
      } finally {
        created.settled = true;
        if (!bypass && bucket.get(key) === created) bucket.delete(key);
      }
    })();
    entry = created;
  }

  const shared = entry;
  shared.refs += 1;
  if (!opts.fetch && shared.onPromote) {
    const promote = shared.onPromote;
    shared.onPromote = undefined;
    promote();
  }
  return new Promise<SwarmGetResult>((resolve, reject) => {
    let done = false;
    const release = (): void => {
      if (done) return;
      done = true;
      sig?.removeEventListener('abort', onAbort);
      shared.refs = Math.max(0, shared.refs - 1);
    };
    const onAbort = (): void => {
      if (done) return;
      release();
      if (shared.refs === 0 && !shared.settled) {
        if (!bypass && bucket.get(key) === shared) bucket.delete(key);
        shared.ac.abort();
      }
      reject(makeAbortError());
    };
    sig?.addEventListener('abort', onAbort, { once: true });
    shared.promise.then(
      (val) => { if (!done) { release(); resolve(val); } },
      (err: unknown) => { if (!done) { release(); reject(err); } },
    );
  });
}

/** Fetches a `snap:<name>` JSON endpoint with single-flight dedup, ETag/304, and optional offline fallback. */
export async function fetchSwarmSnap<T>(opts: {
  readonly client: Pick<ImpClient, 'fetch'> | null;
  readonly url: string;
  readonly snapName: string;
  readonly storeId?: string | undefined;
  readonly cache: SwarmOfflineCacheLike | null;
  readonly signal?: AbortSignal | undefined;
  readonly fallbackOnError?: boolean;
  readonly awaitSave?: boolean;
  readonly getSeq?: (data: T) => number | undefined;
  readonly fetch?: ((path: string, init?: RequestInit) => Promise<Response>) | undefined;
  readonly onPromote?: (() => void) | undefined;
  readonly map: (raw: unknown) => T;
}): Promise<{ readonly ok: true; readonly status: number; readonly data: T } | { readonly ok: false; readonly status: number; readonly error: string }> {
  const { client, url, snapName, storeId, signal: sig, map } = opts;
  const allowFb = opts.fallbackOnError !== false;
  const cache = cacheMatchesStore(opts.cache, storeId) ? opts.cache : null;
  const key = `snap:${snapName}`;
  const myEpoch = wipeEpoch;
  const peeked = peekSwarmSnapRaw(cache, snapName, storeId);
  const readCached = async () => {
    if (!allowFb || wipeEpoch !== myEpoch) return null;
    if (peeked) return { ok: true as const, status: 200, data: map(peeked.payload) };
    if (!cache) return null;
    const hit = await cache.getPage<unknown>(key).catch(() => null);
    return hit && hit.payload != null && wipeEpoch === myEpoch ? { ok: true as const, status: 200, data: map(hit.payload) } : null;
  };
  if (allowFb && cache && globalThis.navigator?.onLine === false) {
    const cached = await readCached();
    if (cached) return cached;
  }
  if (!client) {
    return (await readCached()) ?? { ok: false, status: 0, error: 'HTTP transport unavailable.' };
  }
  const part = resolveSwarmPartition(opts.cache, storeId);
  try {
    const r = await singleFlightGet(client, url, {
      partition: part,
      signal: sig,
      cache: opts.cache,
      cacheKey: key,
      ...(opts.fetch ? { fetch: opts.fetch, priority: 'low' as const, ...(opts.onPromote ? { onPromote: opts.onPromote } : {}) } : {}),
      ...(peeked ? { fallbackJson: peeked.payload } : {}),
    });
    if (r.ok) {
      const data = map(r.json);
      if (!r.notModified && cache && r.json != null && data !== null && !sig?.aborted && wipeEpoch === myEpoch) {
        const saved = putSwarmSnap(cache, snapName, storeId, r.json as JsonValue, opts.getSeq?.(data));
        const commitEtag = (ok: boolean): void => {
          if (ok && r.etag && !sig?.aborted && wipeEpoch === myEpoch) recordSwarmEtag(client, part, url, r.etag, cache, key);
          else recordSwarmEtag(client, part, url, '', cache, key);
        };
        if (opts.awaitSave) {
          commitEtag(await saved);
        } else if (r.etag) {
          if (peekSwarmPage(cache, key, storeId)) recordSwarmEtag(client, part, url, r.etag, cache, key);
          void saved.then(commitEtag);
        } else {
          recordSwarmEtag(client, part, url, '', cache, key);
        }
      }
      return { ok: true, status: r.status, data };
    }
    if (!sig?.aborted && r.status >= 500) {
      const cached = await readCached();
      if (cached) return cached;
    }
    const errField = isObj(r.json) && typeof r.json['error'] === 'string' ? r.json['error'].trim() : '';
    return { ok: false, status: r.status, error: errField || r.text.trim() || `Request failed (HTTP ${r.status})` };
  } catch (err: unknown) {
    if (!allowFb) throw err;
    if (!sig?.aborted) {
      const cached = await readCached();
      if (cached) return cached;
    }
    return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
  }
}

/** True when a channel scope already has warm cached history matching the requested route channel. */
export function canShowWarmChannel(
  snap: { readonly fetched: boolean; readonly nodes: readonly unknown[] } | null,
  activeChannel: string,
  requestedChannel: string,
): boolean {
  if (!snap || (!snap.fetched && snap.nodes.length === 0)) return false;
  const req = normalizeChannelParam(requestedChannel);
  return !req || req === activeChannel;
}

const EMPTY_FROZEN_NODES: readonly NodeRecord[] = Object.freeze([]);

/** Merges revalidated nodes into `cur` without allocating when unchanged and never downgrading versions. */
export function mergeRevalidatedNodes(
  cur: readonly NodeRecord[],
  incoming: readonly NodeRecord[],
  live?: readonly NodeRecord[],
): readonly NodeRecord[] {
  if (incoming.length === 0) return cur;
  const deleted = new Set<string>();
  if (live) for (const n of live) if (n.deleted) deleted.add(n.id);
  const byId = new Map<string, NodeRecord>();
  for (const n of cur) if (!deleted.has(n.id)) byId.set(n.id, n);
  let changed = byId.size !== cur.length;
  for (const n of incoming) {
    if (deleted.has(n.id)) continue;
    const prev = byId.get(n.id);
    if (!prev || n.version > prev.version || n.deleted
      || (n.version === prev.version && (n.updated_at !== prev.updated_at || n.tags.length !== prev.tags.length
        || n.tags.some((t, i) => t !== prev.tags[i]) || JSON.stringify(n.body) !== JSON.stringify(prev.body)))) {
      byId.set(n.id, n);
      changed = true;
    }
  }
  return changed ? (byId.size > 0 ? Object.freeze(Array.from(byId.values())) : EMPTY_FROZEN_NODES) : cur;
}

/** Merges `incoming` edges into `cur`, returning `cur` unchanged when no new edge is added. */
export function mergeRevalidatedEdges(cur: readonly EdgeRecord[], incoming: readonly EdgeRecord[]): readonly EdgeRecord[] {
  if (incoming.length === 0) return cur;
  const seen = new Set<string>();
  const out: EdgeRecord[] = [];
  for (const e of cur) {
    const k = `${e.src}\0${e.kind}\0${e.dst}`;
    if (!seen.has(k)) { seen.add(k); out.push(e); }
  }
  const base = out.length;
  for (const e of incoming) {
    const k = `${e.src}\0${e.kind}\0${e.dst}`;
    if (!seen.has(k)) { seen.add(k); out.push(e); }
  }
  return out.length === base && base === cur.length ? cur : Object.freeze(out);
}

/** Explicit 4-way (+ quiet/offline) surface load state. */
export type SwarmLoadState = 'content' | 'quiet' | 'loading' | 'empty' | 'empty-filtered' | 'offline';

/** Inputs to `resolveSwarmLoadState`. */
export interface SwarmLoadStateInput {
  readonly hasContent: boolean;
  readonly loading: boolean;
  readonly offlineEmpty: boolean;
  readonly hasFilter: boolean;
  readonly delayElapsed?: boolean;
}

/** Resolves strict 4-way load state: cached content always suppresses skeleton and empty cards. */
export function resolveSwarmLoadState(inp: SwarmLoadStateInput): SwarmLoadState {
  if (inp.hasContent) return 'content';
  if (inp.loading) return inp.delayElapsed ? 'loading' : 'quiet';
  if (inp.offlineEmpty) return 'offline';
  return inp.hasFilter ? 'empty-filtered' : 'empty';
}

/** Mounts a `Clear filter` action strictly when a filtered-empty state is active; detaches otherwise. */
export function syncClearFilterAction(card: HTMLElement, btn: HTMLElement, show: boolean): void {
  if (show) {
    if (btn.hidden) btn.hidden = false;
    if (btn.parentNode !== card) card.appendChild(btn);
  } else {
    if (!btn.hidden) btn.hidden = true;
    if (btn.parentNode) btn.remove();
  }
}

/** Delayed skeleton pane holding a `0–120 ms` quiet window on cold uncached loads. */
export interface DelayedLoadingPane {
  readonly el: HTMLDivElement;
  readonly shown: boolean;
  sync(loading: boolean, target: HTMLElement): void;
  setState(inp: Omit<SwarmLoadStateInput, 'delayElapsed'>): SwarmLoadState;
}

/** Creates a `.swarm-loading` pane that stays hidden with 0 `<imp-skeleton>` nodes until `delayMs`. */
export function createDelayedLoader(
  doc: Document,
  rows: number,
  bottom: boolean,
  sig: AbortSignal,
  host?: HTMLElement,
  delayMs = SWARM_LOADING_DELAY_MS,
): DelayedLoadingPane {
  const el = doc.createElement('div');
  el.className = 'swarm-loading';
  el.dataset['part'] = 'loading';
  if (bottom) el.dataset['align'] = 'end';
  el.setAttribute('aria-hidden', 'true');
  el.hidden = true;
  const bones: HTMLElement[] = [];
  let active = false;
  let shown = false;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const stopTimer = (): void => {
    if (timer !== null) { clearTimeout(timer); timer = null; }
  };
  const detachBones = (): void => {
    if (typeof el.replaceChildren === 'function') el.replaceChildren();
    else for (const b of bones) if (b.parentNode) b.remove();
  };
  const reveal = (): void => {
    if (!active || sig.aborted || shown) return;
    shown = true;
    if (typeof customElements !== 'undefined' && !customElements.get('imp-skeleton')) {
      void import('@imp/components/skeleton.js').catch(() => undefined);
    }
    if (bones.length === 0) {
      for (let i = 0; i < rows; i++) {
        const sk = doc.createElement('imp-skeleton');
        sk.setAttribute('variant', 'rect');
        sk.setAttribute('delay', '0');
        bones.push(sk);
      }
    }
    for (const b of bones) el.appendChild(b);
    el.dataset['phase'] = 'skeleton';
    el.hidden = false;
    if (host && host.dataset['loadState'] === 'quiet') host.dataset['loadState'] = 'loading';
  };

  sig.addEventListener('abort', () => {
    active = false;
    shown = false;
    stopTimer();
    if (!el.hidden) el.hidden = true;
    detachBones();
  }, { once: true });

  return {
    el,
    get shown() { return shown; },
    sync(loading, target) {
      if (loading) {
        if (sig.aborted || active) return;
        active = true;
        shown = false;
        if (el.dataset['phase'] !== 'quiet') el.dataset['phase'] = 'quiet';
        timer = setTimeout(() => { timer = null; reveal(); }, Math.max(0, delayMs));
        return;
      }
      if (!active && !shown && el.hidden) return;
      const wasShown = shown;
      active = false;
      shown = false;
      stopTimer();
      if (!el.hidden) el.hidden = true;
      if (wasShown) detachBones();
      if (el.dataset['phase'] !== undefined) delete el.dataset['phase'];
      if (wasShown && !target.hidden && !sig.aborted && typeof target.animate === 'function') {
        const dur = tierDurationMs('normal', target);
        if (dur > 0) target.animate([{ opacity: 0 }, { opacity: 1 }], { duration: dur, easing: MOTION_EASING.standard });
      }
    },
    setState(inp) {
      const st = resolveSwarmLoadState({ ...inp, delayElapsed: shown });
      if (host && host.dataset['loadState'] !== st) host.dataset['loadState'] = st;
      return st;
    },
  };
}

/** Store sync delta or resync event inspected by the waiting projection for selective refreshes. */
export type WaitingStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
/** Subscribes to live Store sync delta/resync events from the host workbench shell. */
export type WaitingSubscribeStoreDelta = (
  listener: (ev: WaitingStoreDeltaEvent) => void,
  signal?: AbortSignal,
) => () => void;

const WAIT_EDGES: ReadonlySet<string> = new Set(['awaits', 'derived_from', 'about', 'relates_to', 'origin', 'reply_to', 'replies_to']);
const isWaitTag = (t: string): boolean => t.startsWith('waiting:') || t.startsWith('attention:');

/** Canonical `ScopedDeltaFilter` paired with `isWaitingRelevantDelta` (keeps `agent:*` wait-tag transitions). */
export const WAITING_SCOPED_FILTER = Object.freeze({
  prefixes: ['task:', 'task-', 'proposal:', 'goal:', 'goal-', 'triage:', 'inbox:', 'wait:', 'approval:', 'approve:', 'decision:', 'msg:', 'post-'],
  excludePrefixes: ['presence:', 'wm:', 'read_marker:', 'trace:', 'telemetry:', 'heartbeat:', 'quota:', 'usage:'],
  tags: ['waiting:', 'attention:', 'inbox', 'input_request', 'task', 'proposal', 'task_proposal', 'goal', 'tool_access_request', 'approval', 'review', 'decision', 'triage', 'flywheel_triage'],
  edgeKinds: [...WAIT_EDGES],
  eventKinds: ['wait.'],
});

/**
 * Returns `true` when a Store delta/resync can change `GET /api/waiting`, ignoring unrelated
 * `agent:*` heartbeats (including unchanged `waiting:`/`attention:` tags when `agentWaitTags` is set).
 */
export function isWaitingRelevantDelta(
  ev: Pick<WaitingStoreDeltaEvent, 'kind'> & { readonly ops?: readonly import('@imp/core/state').SyncDeltaOp[] },
  trackedNodeIds?: ReadonlySet<string> | ReadonlyMap<string, unknown>,
  agentWaitTags?: Map<string, string>,
): boolean {
  if (ev.kind === 'resync') { agentWaitTags?.clear(); return true; }
  const ops = ev.ops;
  if (!ops) return false;
  const has = (id: string): boolean => Boolean(trackedNodeIds?.has(id));
  const checkTags = (id: string, tags: readonly string[]): boolean => {
    if (agentWaitTags && id.startsWith('agent:')) {
      const m = tags.filter(isWaitTag);
      const next = m.length > 1 ? m.sort().join('\x01') : (m[0] ?? '');
      const prev = agentWaitTags.get(id);
      if (next) agentWaitTags.set(id, next); else agentWaitTags.delete(id);
      return prev !== next && Boolean(next || prev || has(id));
    }
    return tags.some(isWaitTag) || has(id);
  };
  const edgeHit = (k: string | undefined, src: string, dst: string, allowEmpty: boolean): boolean =>
    (allowEmpty && !k) || k === 'awaits' || (Boolean(k) && WAIT_EDGES.has(k!) && (has(src) || has(dst.replace(/^node:/, ''))));
  let hit = false;
  for (const op of ops) {
    if (op.kind === 'put_node') { if (checkTags(op.node.id, op.node.tags)) hit = true; }
    else if (op.kind === 'set_tags') { if (checkTags(op.id, op.tags) || op.delta?.some(isWaitTag)) hit = true; }
    else if (op.kind === 'patch_node') { if (has(op.id) && !(agentWaitTags && op.id.startsWith('agent:'))) hit = true; }
    else if (op.kind === 'delete_node') { if (agentWaitTags?.delete(op.id) || has(op.id) || op.tags?.some(isWaitTag)) hit = true; }
    else if (op.kind === 'put_edge') { if (edgeHit(op.edge.kind, op.edge.src, op.edge.dst, false)) hit = true; }
    else if (op.kind === 'delete_edge') { if (edgeHit(op.edgeKind, op.src, op.dst, true)) hit = true; }
    else if (op.kind === 'emit_event' && op.eventKind.startsWith('wait.')) hit = true;
  }
  return hit;
}

/** Builds the SWR + single-flight HTTP transport for `createHttpWaitingApi`. */
export function buildHttpWaitingApi<S extends { readonly asOfSeq: number }, W>(
  opts: { readonly client?: ImpClient; readonly fetchFn?: typeof fetch; readonly cache?: SwarmOfflineCacheLike | null },
  parseSnap: (raw: unknown) => S | null,
  parseWaits: (raw: unknown) => readonly W[],
  empty: readonly W[],
) {
  const fixed = opts.client ?? (opts.fetchFn ? createImpClient({ fetch: opts.fetchFn }) : null);
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : (opts.fetchFn ? null : getSharedOfflineCache());
  const getCl = (): ImpClient => {
    const cl = fixed ?? (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null);
    if (!cl) throw new Error('fetch unavailable');
    return cl;
  };
  const withSid = (p: string, sid?: string): string => {
    const s = sid?.trim();
    return !s || s === 'default' ? p : `${p}?store_id=${encodeURIComponent(s)}`;
  };
  return {
    peekActive: (storeId?: string) => peekSwarmSnap(cacheOf(), 'waiting', storeId, parseSnap),
    getPartition: (storeId?: string) => resolveSwarmPartition(cacheOf(), storeId),
    async listActive({ storeId, signal: sig }: { readonly storeId?: string; readonly signal: AbortSignal }): Promise<S | null> {
      const r = await fetchSwarmSnap({
        client: getCl(), url: withSid('/api/waiting', storeId), snapName: 'waiting',
        storeId, cache: cacheOf(), signal: sig, fallbackOnError: false, awaitSave: true,
        map: parseSnap, getSeq: (s) => s?.asOfSeq,
      });
      if (!r.ok) {
        if (r.status === 404) return null;
        throw new Error(`GET /api/waiting failed (${r.status})`);
      }
      if (!r.data) throw new Error('Invalid /api/waiting payload');
      return r.data;
    },
    async clearNode({ nodeId, remove, reason, storeId, signal: sig }: {
      readonly nodeId: string; readonly remove: readonly string[]; readonly reason?: string; readonly storeId?: string; readonly signal?: AbortSignal;
    }) {
      const cl = getCl(), fn = cl.fetch.bind(cl), url = withSid(`/api/nodes/${encodeURIComponent(nodeId)}/waiting`, storeId);
      const body = JSON.stringify({ remove, reason: reason || 'cleared' });
      for (let i = 0; i < 2; i++) {
        const res = await fn(url, {
          method: 'POST', cache: 'no-store', body,
          headers: { accept: JSON_ACCEPT, 'content-type': JSON_ACCEPT },
          ...(sig ? { signal: sig } : {}),
        });
        if (res.status === 401) wipeSwarmAuth(cacheOf(), storeId);
        if (res.status === 404) return { nodeId, version: 0, changed: false, waitingOn: empty, notFound: true };
        if (res.status === 409 && i === 0) continue;
        if (!res.ok) {
          if (res.status === 409) invalidateSwarmGet(cl, '/api/waiting');
          throw Object.assign(new Error(`POST ${url} failed (${res.status})`), { status: res.status });
        }
        invalidateSwarmGet(cl, '/api/waiting');
        const d: unknown = await res.json();
        if (!isObj(d)) throw new Error('Invalid waiting response');
        const v = d['version'];
        const version = typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : 0;
        return { nodeId, version, changed: d['changed'] === true, waitingOn: parseWaits(d['waiting_on']) };
      }
      throw new Error(`POST ${url} failed (409)`);
    },
  };
}

// --- Eager typed `waiting_on` node attachment + deferred lazy-module seams ---

export type WaitTargetKind = 'human' | 'agent' | 'role' | 'external';

export interface WaitTargetView {
  readonly kind: WaitTargetKind;
  readonly id: string;
  readonly wait_target: string;
  readonly since_ms?: number;
}

export const WAIT_TARGET_RANK: Readonly<Record<WaitTargetKind, number>> = Object.freeze({
  human: 1, agent: 2, role: 3, external: 4,
});
const EMPTY_WAITS: readonly WaitTargetView[] = Object.freeze([]);
const nodeWaits = new WeakMap<object, readonly WaitTargetView[]>();
const waitLow = (v: unknown): string => (typeof v === 'string' ? v.trim().toLowerCase() : '');

export function parseWaitTargetView(raw: unknown): WaitTargetView | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  const kind = waitLow(r['kind']), id = waitLow(r['id']);
  if (!Object.hasOwn(WAIT_TARGET_RANK, kind) || !id) return null;
  const wt = `${kind}:${id}`, got = waitLow(r['wait_target']);
  if (got && got !== wt) return null;
  const s = r['since_ms'];
  return Object.freeze({
    kind: kind as WaitTargetKind,
    id,
    wait_target: wt,
    ...(typeof s === 'number' && Number.isFinite(s) ? { since_ms: Math.trunc(s) } : {}),
  });
}

export function parseWaitingOn(raw: unknown): readonly WaitTargetView[] {
  if (!Array.isArray(raw) || !raw.length) return EMPTY_WAITS;
  const m = new Map<string, WaitTargetView>();
  for (const it of raw) {
    const v = parseWaitTargetView(it);
    if (!v) continue;
    const p = m.get(v.wait_target);
    if (!p || (v.since_ms !== undefined && (p.since_ms === undefined || v.since_ms < p.since_ms))) {
      m.set(v.wait_target, v);
    }
  }
  if (!m.size) return EMPTY_WAITS;
  return Object.freeze(Array.from(m.values()).sort((a, b) => (
    WAIT_TARGET_RANK[a.kind] - WAIT_TARGET_RANK[b.kind]
    || (a.wait_target < b.wait_target ? -1 : a.wait_target > b.wait_target ? 1 : 0)
  )));
}

export function attachNodeWaiting<T extends NodeRecord>(node: T, raw: unknown): T {
  nodeWaits.set(node, parseWaitingOn(raw));
  return node;
}

export function readNodeWaiting(node: NodeRecord): readonly WaitTargetView[] | undefined {
  const a = nodeWaits.get(node);
  if (a !== undefined) return a;
  const w = (node as unknown as Record<string, unknown>)['waiting_on'];
  return Array.isArray(w) ? parseWaitingOn(w) : undefined;
}

interface PendingWaitDeltaSub {
  readonly subscribe: WaitingSubscribeStoreDelta;
  readonly signal: AbortSignal;
  probeUnsub?: (() => void) | undefined;
}
interface BufferedWaitEvent {
  readonly kind: 'wait.opened' | 'wait.resolved';
  readonly seq: number;
  readonly target?: string;
  readonly payload?: Readonly<Record<string, unknown>>;
}
interface WaitDeltaSlot {
  readonly subs: Set<PendingWaitDeltaSub>;
  readonly hints: Set<() => void>;
  buffered: BufferedWaitEvent[];
  active: boolean;
  attach?: (subscribe: WaitingSubscribeStoreDelta, signal: AbortSignal) => void;
}
const waitDeltaSlots = new WeakMap<object, WaitDeltaSlot>();
const getWaitSlot = (bus: object): WaitDeltaSlot => {
  let s = waitDeltaSlots.get(bus);
  if (!s) waitDeltaSlots.set(bus, (s = { subs: new Set(), hints: new Set(), buffered: [], active: false }));
  return s;
};
const fireWaitHints = (s: WaitDeltaSlot): void => {
  s.active = true;
  for (const fn of [...s.hints]) fn();
};

/** Defers `WaitingStore.attachStoreDelta` until `waiting.js` loads, buffering live `wait.*` events. */
export function registerWaitingStoreDelta(
  bus: object,
  subscribe: WaitingSubscribeStoreDelta,
  sig: AbortSignal,
): void {
  if (sig.aborted) return;
  const slot = getWaitSlot(bus);
  if (slot.attach) {
    slot.attach(subscribe, sig);
    return;
  }
  const entry: PendingWaitDeltaSub = { subscribe, signal: sig };
  entry.probeUnsub = subscribe((ev) => {
    if (slot.attach) return;
    if (ev.kind !== 'delta') {
      if (ev.kind === 'resync') slot.buffered.length = 0;
      return;
    }
    let hit = false;
    for (const op of ev.ops) {
      if (op.kind === 'emit_event' && (op.eventKind === 'wait.opened' || op.eventKind === 'wait.resolved')) {
        if (slot.buffered.length >= 64) slot.buffered.shift();
        slot.buffered.push({
          kind: op.eventKind,
          seq: ev.lastSeq,
          ...(op.target !== undefined ? { target: op.target } : {}),
          ...(op.payload ? { payload: op.payload } : {}),
        });
        hit = true;
      }
    }
    if (hit) fireWaitHints(slot);
  }, sig);
  slot.subs.add(entry);
  sig.addEventListener('abort', () => {
    slot.subs.delete(entry);
    entry.probeUnsub?.();
    entry.probeUnsub = undefined;
  }, { once: true });
}

/** Binds a newly acquired `WaitingStore` to any deferred `registerWaitingStoreDelta` subscriptions. */
export function bindPendingWaitingStoreDelta(
  bus: object,
  attach: (subscribe: WaitingSubscribeStoreDelta, signal: AbortSignal) => void,
  ingest: (ev: BufferedWaitEvent) => void,
): void {
  const slot = getWaitSlot(bus);
  slot.attach = attach;
  for (const entry of [...slot.subs]) {
    entry.probeUnsub?.();
    entry.probeUnsub = undefined;
    if (!entry.signal.aborted) attach(entry.subscribe, entry.signal);
  }
  slot.subs.clear();
  const buf = slot.buffered;
  slot.buffered = [];
  for (const ev of buf) ingest(ev);
  fireWaitHints(slot);
}

/** True once `waiting.js` has been acquired on `bus` or a `wait.*` delta has already arrived. */
export const hasWaitingActivityHint = (bus: object): boolean => waitDeltaSlots.get(bus)?.active === true;

/** Invokes `fn` immediately (if already active) or once `waiting.js` is acquired or a `wait.*` delta arrives. */
export function onWaitingActivityHint(bus: object, fn: () => void, sig: AbortSignal): void {
  if (sig.aborted) return;
  const slot = getWaitSlot(bus);
  if (slot.active) { fn(); return; }
  const once = (): void => { slot.hints.delete(once); if (!sig.aborted) fn(); };
  slot.hints.add(once);
  sig.addEventListener('abort', () => { slot.hints.delete(once); }, { once: true });
}

const EMPTY_WAIT_MAP: ReadonlyMap<string, never> = new Map<string, never>();
const EMPTY_WAIT_SET: ReadonlySet<string> = new Set<string>();
export const EMPTY_WAITING_PROJECTION: WaitingProjection = Object.freeze({
  byMessage: EMPTY_WAIT_MAP, byThread: EMPTY_WAIT_MAP, viewerIds: EMPTY_WAIT_SET, viewerByThread: EMPTY_WAIT_MAP,
});
const busWaitProjs = new WeakMap<object, Signal<ReadonlySignal<WaitingProjection> | null>>();
const waitProjByMap = new WeakMap<object, WaitingProjection>();
export const waitingProjSigOf = (bus: object): Signal<ReadonlySignal<WaitingProjection> | null> => {
  let s = busWaitProjs.get(bus);
  if (!s) busWaitProjs.set(bus, (s = signal<ReadonlySignal<WaitingProjection> | null>(null)));
  return s;
};
export const setWaitingProjectionOf = (m: object, p: WaitingProjection): void => { waitProjByMap.set(m, p); };
export const waitingProjectionOf = (m?: object): WaitingProjection | undefined => (m ? waitProjByMap.get(m) : undefined);
export const readBusWaiting = (bus: object, track = true): WaitingProjection | null => {
  const r = waitingProjSigOf(bus), inner = track ? r.value : r.peek();
  return inner ? (track ? inner.value : inner.peek()) : null;
};
export interface SwarmWaitingBridge {
  readonly track: (bus: object) => WaitingStoreState;
  readonly resolve: (
    bus: object,
    messagesById: ProjectWaitingInput['messagesById'],
    selfId: string,
    replySummaries: ReadonlyMap<string, ReplySummary> | undefined,
    workNodes: readonly NodeRecord[] | undefined,
    track: boolean,
  ) => WaitingProjection;
}
const waitingBridgeSig = signal<SwarmWaitingBridge | null>(null);
export const registerWaitingBridge = (b: SwarmWaitingBridge): void => { waitingBridgeSig.value = b; };
export const trackBusWait = (bus: object): WaitingProjection | WaitingStoreState | null =>
  readBusWaiting(bus, true) ?? waitingBridgeSig.value?.track(bus) ?? null;
export function sameBusWait(a: WaitingProjection | WaitingStoreState | null, b: WaitingProjection | WaitingStoreState | null): boolean {
  if (a === b) return true;
  if (!a || !b || !('viewerIds' in a) || !('viewerIds' in b)) return false;
  if (a.viewerIds.size !== b.viewerIds.size || a.viewerByThread.size !== b.viewerByThread.size) return false;
  for (const id of a.viewerIds) if (!b.viewerIds.has(id)) return false;
  for (const [k, s] of a.viewerByThread) if (b.viewerByThread.get(k)?.size !== s.size) return false;
  return true;
}
export function resolveBusWaiting(
  bus: object | undefined,
  messagesById: ProjectWaitingInput['messagesById'],
  selfId: string,
  replySummaries?: ReadonlyMap<string, ReplySummary>,
  workNodes?: readonly NodeRecord[],
  track = true,
): WaitingProjection {
  if (!bus) return EMPTY_WAITING_PROJECTION;
  const bound = readBusWaiting(bus, track);
  if (bound) return bound;
  const br = track ? waitingBridgeSig.value : waitingBridgeSig.peek();
  return br ? br.resolve(bus, messagesById, selfId, replySummaries, workNodes, track) : EMPTY_WAITING_PROJECTION;
}

export interface SwarmProvenanceParsers {
  readonly parseDerivedGoalsMap: (raw: unknown) => ReadonlyMap<string, readonly import('./provenance.js').DerivedWorkRef[]>;
  readonly parseOriginMessages: (raw: unknown) => readonly import('./provenance.js').OriginMessageRef[];
  readonly bindFeedProvenance: typeof import('./provenance.js').bindFeedProvenance;
}
let provParsers: SwarmProvenanceParsers | null = null;
export const getProvenanceParsers = (): SwarmProvenanceParsers | null => provParsers;
export const registerProvenanceParsers = (p: SwarmProvenanceParsers): void => { provParsers = p; };

export interface SwarmEmbedPoolApi {
  readonly createPooledChatEmbed: typeof import('./embed_pool.js').createPooledChatEmbed;
  readonly createSandboxedEmbedFrame: typeof import('./embed_pool.js').createSandboxedEmbedFrame;
}
let embedPoolApi: SwarmEmbedPoolApi | null = null;
export const getEmbedPoolApi = (): SwarmEmbedPoolApi | null => embedPoolApi;
export const registerEmbedPoolApi = (api: SwarmEmbedPoolApi): void => { embedPoolApi = api; };

export interface ChatFilterShortcuts {
  readonly unread: boolean;
  readonly mentions: boolean;
  readonly working: boolean;
  readonly waiting: boolean;
}

export const EMPTY_CHAT_SHORTCUTS: ChatFilterShortcuts = Object.freeze({ unread: false, mentions: false, working: false, waiting: false });

/** Parses canonical `?filter=unread,mentions,working,waiting` URL parameter into shortcut toggle booleans. */
export function parseChatFilter(raw: string): ChatFilterShortcuts {
  if (!raw) return EMPTY_CHAT_SHORTCUTS;
  let unread = false, mentions = false, working = false, waiting = false;
  for (const tok of raw.toLowerCase().split(/[\s,]+/)) {
    if (tok === 'unread') unread = true;
    else if (tok === 'mentions') mentions = true;
    else if (tok === 'working') working = true;
    else if (tok === 'waiting') waiting = true;
  }
  return unread || mentions || working || waiting ? Object.freeze({ unread, mentions, working, waiting }) : EMPTY_CHAT_SHORTCUTS;
}

/** Serializes Chat shortcut toggles into a deterministic `?filter=` value (`""` when inactive). */
export function serializeChatFilter(s: ChatFilterShortcuts): string {
  const out: string[] = [];
  if (s.unread) out.push('unread');
  if (s.mentions) out.push('mentions');
  if (s.working) out.push('working');
  if (s.waiting) out.push('waiting');
  return out.join(',');
}

/** Calm 0-match description for active Chat filter criteria. */
export function describeEmptyChatFilter(q: string, shortcuts: ChatFilterShortcuts): string {
  const trimmed = q.trim();
  const parts: string[] = [];
  if (shortcuts.unread) parts.push('unread');
  if (shortcuts.mentions) parts.push('unread-mention');
  if (shortcuts.working) parts.push('working');
  if (shortcuts.waiting) parts.push('waiting-on-you');
  const scope = parts.length <= 2
    ? parts.join(' or ')
    : `${parts.slice(0, -1).join(', ')}, or ${parts[parts.length - 1]}`;
  if (trimmed) {
    if (parts.length === 0 && trimmed.toLowerCase() === 'waiting:me') return 'Nothing is waiting on you in this channel.';
    if (shortcuts.mentions && parts.length === 1) return `No unread mentions matched "${q}".`;
    if (shortcuts.waiting && parts.length === 1) return `No messages waiting on you matched "${q}".`;
    return scope ? `No ${scope} messages matched "${q}".` : `No messages matched "${q}".`;
  }
  if (shortcuts.mentions && parts.length === 1) return 'No unread mentions in this channel.';
  if (shortcuts.waiting && parts.length === 1) return 'Nothing is waiting on you in this channel.';
  if (shortcuts.working && parts.length === 1) return 'No messages are currently being worked on.';
  return scope ? `No ${scope} messages in this channel.` : 'No messages matched the current filter.';
}
