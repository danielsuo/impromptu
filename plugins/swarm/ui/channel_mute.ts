// Persisted, store-scoped channel mute state and muted unread rollup helpers.
// Backed by `state.local('persisted', ...)` (zero raw Web Storage, cross-tab
// BroadcastChannel sync with replace semantics); never mutates read cursors.

import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';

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
