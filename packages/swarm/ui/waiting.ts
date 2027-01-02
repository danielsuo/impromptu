// Typed waiting_on store, query matcher, rollup, and preserveDom UI (zero raw tag-string parsing).

import type { ConfirmGateOptions } from '@imp/components/confirm_gate.js';
import type { ImpIcon } from '@imp/components/icon.js';
import type { ImpToast, ToastAction, ToastOptions, WorkingToastScope } from '@imp/components/toast.js';
import { type ImpClient, createImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord, SyncDeltaOp } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type SwarmSharedBus, collectGraphEdges } from './bus.js';
import {
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  WAIT_EDGES,
  WAIT_TARGET_RANK as RANK,
  type WaitTargetKind,
  type WaitTargetView,
  type WaitingStoreDeltaEvent,
  type WaitingSubscribeStoreDelta,
  attachNodeWaiting,
  bindPendingWaitingStoreDelta,
  fetchSwarmSnap,
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  invalidateSwarmGet,
  isSwarmAuthBlocked,
  normalizeChannelParam,
  isWaitingRelevantDelta,
  parseWaitTargetView,
  parseWaitingOn,
  peekSwarmSnap,
  EMPTY_WAITING_PROJECTION,
  readNodeWaiting,
  registerSwarmWipeHook,
  registerWaitingBridge,
  resolveSwarmPartition,
  setWaitingProjectionOf,
  swarmFetch,
  waitingProjSigOf as projSigOf,
  wipeSwarmAuth,
} from './channel_mute.js';
import { EDGE_DERIVED_FROM, type GraphMessage, type ReplySummary } from './graph.js';
import {
  type AgentLinkOptions,
  createAgentLink,
  createMentionChip,
  isGenericHumanHandle,
  normalizeUserHandle,
} from './tokens.js';

export type { WaitTargetKind, WaitTargetView };
export { attachNodeWaiting, parseWaitingOn, readNodeWaiting };
export type ActiveWaitNodeKind = 'message' | 'task' | 'goal' | 'other';

export interface ActiveWaitNode {
  readonly nodeId: string;
  readonly version: number;
  readonly kind: ActiveWaitNodeKind;
  readonly threadId?: string;
  readonly channel?: string;
  readonly linkedChannels?: Readonly<Record<string, string>>;
  readonly linkedMessageIds: readonly string[];
  readonly waitingOn: readonly WaitTargetView[];
}

export interface ActiveWaitsSnapshot {
  readonly asOfSeq: number;
  readonly items: readonly ActiveWaitNode[];
}

export interface WaitMutationResult {
  readonly nodeId: string;
  readonly version: number;
  readonly changed: boolean;
  readonly waitingOn: readonly WaitTargetView[];
  readonly notFound?: boolean;
}

export interface WaitingApiClient {
  peekActive?(storeId?: string): ActiveWaitsSnapshot | null;
  getPartition?(storeId?: string): SwarmCachePartition;
  listActive(opts: { readonly storeId?: string; readonly signal: AbortSignal; readonly forceRevalidate?: boolean }): Promise<ActiveWaitsSnapshot | null>;
  clearNode(opts: {
    readonly nodeId: string;
    readonly remove: readonly string[];
    readonly reason?: string;
    readonly cancelLinkedDecision?: boolean;
    readonly storeId?: string;
    readonly signal?: AbortSignal;
  }): Promise<WaitMutationResult>;
}

export interface WaitSource {
  readonly nodeId: string;
  readonly waitTarget: string;
}

export interface RolledWait {
  readonly key: string;
  readonly target: WaitTargetView;
  readonly targets: readonly WaitTargetView[];
  readonly isMe: boolean;
  readonly sinceMs?: number;
  readonly sources: readonly WaitSource[];
}

export interface WaitingProjection {
  readonly byMessage: ReadonlyMap<string, readonly RolledWait[]>;
  readonly byThread: ReadonlyMap<string, readonly RolledWait[]>;
  readonly viewerIds: ReadonlySet<string>;
  readonly viewerByThread: ReadonlyMap<string, ReadonlySet<string>>;
  readonly channelByThread?: ReadonlyMap<string, string>;
}

export interface WaitingWorkRef {
  readonly id: string;
  readonly status: string;
  readonly waitingOn?: readonly WaitTargetView[];
}

export interface WaitStoreEvent {
  readonly kind: 'wait.opened' | 'wait.resolved';
  readonly seq?: number;
  readonly target?: string;
  readonly version?: number;
  readonly created_at?: number;
  readonly payload?: Readonly<Record<string, unknown>>;
}

interface WaitOverride {
  readonly version: number;
  readonly exact?: boolean;
  readonly seq: number;
  readonly waitingOn: readonly WaitTargetView[];
}

export interface WaitingStoreState {
  readonly snapshotLoaded: boolean;
  readonly snapshotSeq: number;
  readonly byNode: ReadonlyMap<string, ActiveWaitNode>;
  readonly overrides: ReadonlyMap<string, WaitOverride>;
  readonly pendingClears: ReadonlySet<string>;
}

export { type WaitingStoreDeltaEvent, type WaitingSubscribeStoreDelta, isWaitingRelevantDelta };

export interface OpenDecisionDetail {
  readonly decisionId: string;
  readonly nodeId: string;
  readonly storeId?: string;
}

export interface WaitingStoreConfig {
  readonly client?: ImpClient | undefined;
  readonly api?: WaitingApiClient | undefined;
  readonly autoSync?: boolean | undefined;
  readonly getStoreId?: (() => string) | undefined;
  readonly fastDebounceMs?: number | undefined;
  readonly seqDebounceMs?: number | undefined;
  readonly minIntervalMs?: number | undefined;
  readonly confirm?: ((opts: ConfirmGateOptions) => Promise<boolean>) | undefined;
  readonly onToast?: ((opts: ToastOptions) => void) | undefined;
}

export interface WaitingStore {
  readonly state: ReadonlySignal<WaitingStoreState>;
  configure(cfg: WaitingStoreConfig): void;
  attachStoreDelta(subscribe: WaitingSubscribeStoreDelta, signal?: AbortSignal): () => void;
  reset(): void;
  applySnapshot(snap: ActiveWaitsSnapshot): boolean;
  ingestEvent(ev: WaitStoreEvent): boolean;
  refresh(storeId?: string): Promise<boolean>;
  clearSources(sources: readonly WaitSource[], opts?: {
    readonly reason?: string;
    readonly cancelLinkedDecision?: boolean;
    readonly storeId?: string;
    readonly doc?: Document;
    readonly signal?: AbortSignal;
    readonly nav?: {
      readonly getNode?: ((id: string) => unknown) | undefined;
      readonly threadId?: string | undefined;
      readonly isThread?: boolean | undefined;
      readonly dispatch?: ((cmd: string, args: Record<string, unknown>) => unknown) | undefined;
      readonly openThread?: ((tid: string) => void) | undefined;
    };
  }): Promise<boolean>;
  watch(opts: {
    readonly doc: Document;
    readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'> & { readonly subscribeScopedDelta?: WidgetContext['subscribeScopedDelta'] };
    readonly nodeQueries: readonly NodeItemsSig[];
    readonly getStoreId?: (() => string) | undefined;
  }): void;
}

export type NodeItemsSig = ReadonlySignal<{ readonly items: readonly NodeRecord[] }>;

const TERMINAL_WORK_STATUSES: ReadonlySet<string> = new Set(
  'done closed resolved completed shipped cancelled canceled archived superseded'.split(' '),
);
export const WORK_LINK_KEYS = 'thread_id threadId origin_message_id origin_thread_id origin_node origin_thread source_message_id feedback_id message_id node_id'.split(' ');
export const WORK_LINK_EDGE_KINDS: ReadonlySet<string> = new Set([EDGE_DERIVED_FROM, 'about', 'relates_to', 'origin']);

const frz = Object.freeze, isArr = Array.isArray, trunc = Math.trunc, max = Math.max, from = Array.from;
const NKINDS = new Set(['message', 'task', 'goal', 'other']);
const EMPTY_ARR: readonly never[] = frz([]);
const EMPTY_MAP: ReadonlyMap<string, never> = new Map<string, never>();
const EMPTY_SET: ReadonlySet<string> = new Set();
const Q_PFX = 'waiting:', Q_RE = /(?:^|\s)waiting:\S*/i, CANCEL_DEC_REASON = 'cancelled from chat';

const EMPTY_STATE: WaitingStoreState = frz({
  snapshotLoaded: false, snapshotSeq: 0, byNode: EMPTY_MAP, overrides: EMPTY_MAP, pendingClears: EMPTY_SET,
});

const busStores = new WeakMap<object, WaitingStore>();
const storeReplayers = new WeakMap<WaitingStore, (ev: WaitingStoreDeltaEvent) => void>();
export interface WaitPillActionOptions {
  readonly onActivate: (rw: RolledWait, messageId?: string) => void;
  readonly getLabel?: ((rw: RolledWait, messageId?: string) => string) | undefined;
}

export type ThreadWaitTarget =
  | { readonly kind: 'message'; readonly messageId: string }
  | { readonly kind: 'task'; readonly taskId: string };

const pillMeta = new WeakMap<HTMLElement, {
  rw: RolledWait;
  onClear: (rw: RolledWait, messageId?: string) => void;
  linkOpts: AgentLinkOptions | undefined;
  onActivate: WaitPillActionOptions['onActivate'] | undefined;
  messageId: string | undefined;
}>();

const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !isArr(v);
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const low = (v: unknown): string => str(v).toLowerCase();
const refId = (v: unknown): string => str(v).replace(/^node:/i, '');
const cmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);
const skey = (n: string, t: string): string => `${n}\0${t}`;
const isKind = (v: string): v is WaitTargetKind => Object.hasOwn(RANK, v);
const isPerson = (k: string): boolean => k === 'agent' || k === 'human';
const isWorkTag = (t: string): boolean => t === 'task' || t === 'goal';
const isWorkNode = (n: NodeRecord): boolean => (n.tags ?? []).some((t) => isWorkTag(t.toLowerCase()));
const isStatusActive = (s: string): boolean => { const l = low(s); return !l || !TERMINAL_WORK_STATUSES.has(l); };
const cmpT = (a: WaitTargetView, b: WaitTargetView): number => RANK[a.kind] - RANK[b.kind] || cmp(a.wait_target, b.wait_target);
const nonNeg = (v: unknown): number => (isFin(v) && v >= 0 ? trunc(v) : 0);
const uniqSort = (xs: Iterable<string>): string[] => from(new Set(xs)).filter(Boolean).sort(cmp);
const mapOrEmpty = <V>(m: Map<string, V>): ReadonlyMap<string, V> => (m.size ? m : EMPTY_MAP);
const mergeLists = (a: readonly NodeRecord[], b: readonly NodeRecord[]): readonly NodeRecord[] =>
  (!b.length ? a : !a.length ? b : [...a, ...b]);
const earlier = (a?: number, b?: number): boolean => a !== undefined && (b === undefined || a < b);

export function isActiveWorkNode(node: NodeRecord): boolean {
  if (node.deleted) return false;
  let work = false;
  for (const t of node.tags ?? []) {
    const l = t.toLowerCase();
    if (isWorkTag(l)) work = true;
    else if (TERMINAL_WORK_STATUSES.has(l.startsWith('status:') ? l.slice(7).trim() : l)) return false;
  }
  if (!work) return false;
  const b = isRec(node.body) ? node.body : null;
  return b?.['resolved'] !== true && !str(b?.['superseded_by']) && isStatusActive(str(b?.['status']));
}

const sameWaits = (a: readonly WaitTargetView[], b: readonly WaitTargetView[]): boolean =>
  a === b || (a.length === b.length && a.every((w, i) => w.wait_target === b[i]!.wait_target && w.since_ms === b[i]!.since_ms));

const sameEntry = (a: ActiveWaitNode | undefined, b: ActiveWaitNode): boolean => Boolean(
  a && a.version === b.version && a.kind === b.kind && a.threadId === b.threadId && a.channel === b.channel
  && a.linkedMessageIds.length === b.linkedMessageIds.length
  && a.linkedMessageIds.every((x, i) => x === b.linkedMessageIds[i] && a.linkedChannels?.[x] === b.linkedChannels?.[x])
  && sameWaits(a.waitingOn, b.waitingOn),
);

export function isWaitingOnViewer(target: WaitTargetView, selfId?: string): boolean {
  if (target.kind === 'role') return low(target.id) === 'human';
  if (target.kind !== 'human') return false;
  const tid = normalizeUserHandle(target.id);
  if (!tid) return false;
  if (isGenericHumanHandle(tid)) return true;
  const v = normalizeUserHandle(selfId ?? '');
  return Boolean(v) && !isGenericHumanHandle(v) && tid === v;
}

export function splitWaitingQuery(rawQuery: string): { readonly tokens: readonly string[]; readonly rest: string } {
  const t = rawQuery.trim();
  if (!t || !Q_RE.test(t)) return { tokens: EMPTY_ARR, rest: rawQuery };
  const tokens: string[] = [], keep: string[] = [];
  for (const p of t.split(/\s+/)) {
    const l = p.toLowerCase();
    if (l.startsWith(Q_PFX)) tokens.push(l); else keep.push(p);
  }
  return { tokens, rest: keep.join(' ') };
}

function matchTarget(w: WaitTargetView, rest: string, selfId?: string): boolean {
  if (!rest || rest === '*' || rest === 'any') return true;
  if (rest === 'me') return isWaitingOnViewer(w, selfId);
  if (rest.startsWith('@')) {
    const who = rest.slice(1);
    if (who.startsWith('role:')) return w.kind === 'role' && (!who.slice(5) || w.id === who.slice(5));
    return isPerson(w.kind) && (!who || w.id === who);
  }
  const ci = rest.indexOf(':');
  if (ci > 0) {
    const ns = rest.slice(0, ci);
    if (!isKind(ns)) return false;
    const raw = rest.slice(ci + 1), val = isPerson(ns) ? raw.replace(/^@+/, '') : raw;
    return w.kind === ns && (!val || w.id === val);
  }
  return isKind(rest) ? w.kind === rest : w.id === rest;
}

export function matchesWaitingToken(waits: readonly RolledWait[] | undefined, token: string, selfId?: string): boolean {
  const l = low(token);
  if (!waits?.length || !l.startsWith(Q_PFX)) return false;
  const rest = l.slice(Q_PFX.length);
  return waits.some((rw) => rw.targets.some((t) => matchTarget(t, rest, selfId)));
}

export const hasViewerWait = (waits: readonly RolledWait[] | undefined): boolean => Boolean(waits?.some((r) => r.isMe));

export function formatWaitingLabel(rw: Pick<RolledWait, 'target' | 'isMe'>): string {
  if (rw.isMe) return 'Needs you';
  const { kind, id } = rw.target;
  return `Waiting on ${isPerson(kind) ? '@' : kind === 'role' ? 'role:' : ''}${id}`;
}

export function parseActiveWaitsSnapshot(raw: unknown): ActiveWaitsSnapshot | null {
  if (!isRec(raw) || !isArr(raw['items'])) return null;
  const items: ActiveWaitNode[] = [];
  for (const it of raw['items']) {
    if (!isRec(it)) continue;
    const nodeId = str(it['node_id']), waitingOn = parseWaitingOn(it['waiting_on']);
    if (!nodeId || !waitingOn.length) continue;
    const rk = low(it['kind']), tid = refId(it['thread_id']);
    const ch = normalizeChannelParam(str(it['channel']));
    let lch: Record<string, string> | undefined;
    if (isRec(it['linked_channels'])) {
      for (const [k, v] of Object.entries(it['linked_channels'])) {
        const mid = refId(k), c = normalizeChannelParam(str(v));
        if (mid && c) (lch ??= Object.create(null) as Record<string, string>)[mid] = c;
      }
    }
    const links = isArr(it['linked_message_ids']) ? uniqSort(it['linked_message_ids'].map(refId)) : [];
    items.push(frz({
      nodeId, version: nonNeg(it['version']),
      kind: (NKINDS.has(rk) ? rk : 'other') as ActiveWaitNodeKind,
      ...(tid && tid !== nodeId ? { threadId: tid } : {}),
      ...(ch ? { channel: ch } : {}),
      ...(lch ? { linkedChannels: frz(lch) } : {}),
      linkedMessageIds: links.length ? frz(links) : EMPTY_ARR,
      waitingOn,
    }));
  }
  return frz({ asOfSeq: nonNeg(raw['as_of_seq']), items: frz(items) });
}

/** Canonical `ScopedDeltaFilter` paired with `isWaitingRelevantDelta` (keeps `agent:*` wait-tag transitions). */
const WAITING_SCOPED_FILTER = frz({
  prefixes: 'task: task- proposal: goal: goal- triage: inbox: inbox- inbox_ wait: approval: approve: decision: msg: post-'.split(' '),
  excludePrefixes: 'presence: wm: read_marker: trace: telemetry: heartbeat: quota: usage:'.split(' '),
  tags: 'waiting: attention: inbox input_request task proposal task_proposal goal tool_access_request approval review decision triage flywheel_triage'.split(' '),
  edgeKinds: [...WAIT_EDGES],
  eventKinds: ['wait.', 'decision.', 'tool_access.'],
});

const JSON_ACCEPT = 'application/json';

export function createHttpWaitingApi(opts: {
  readonly client?: ImpClient;
  readonly fetchFn?: typeof fetch;
  readonly cache?: SwarmOfflineCacheLike | null;
} = {}): WaitingApiClient {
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
    peekActive: (storeId?: string) => peekSwarmSnap(cacheOf(), 'waiting', storeId, parseActiveWaitsSnapshot),
    getPartition: (storeId?: string) => resolveSwarmPartition(cacheOf(), storeId),
    async listActive({ storeId, signal: sig, forceRevalidate }): Promise<ActiveWaitsSnapshot | null> {
      const r = await fetchSwarmSnap({
        client: getCl(), url: withSid('/api/waiting', storeId), snapName: 'waiting',
        storeId, cache: cacheOf(), signal: sig, fallbackOnError: false, awaitSave: true,
        ...(forceRevalidate ? { forceRevalidate: true } : {}),
        map: parseActiveWaitsSnapshot, getSeq: (s) => s?.asOfSeq,
      });
      if (!r.ok) {
        if (r.status === 404) return null;
        throw new Error(`GET /api/waiting failed (${r.status})`);
      }
      if (!r.data) throw new Error('Invalid /api/waiting payload');
      return r.data;
    },
    async clearNode({ nodeId, remove, reason, cancelLinkedDecision, storeId, signal: sig }) {
      const cl = getCl(), url = withSid(`/api/nodes/${encodeURIComponent(nodeId)}/waiting`, storeId);
      const rsn = reason?.trim() || (cancelLinkedDecision ? CANCEL_DEC_REASON : 'cleared');
      const body = JSON.stringify({ remove, reason: rsn, ...(cancelLinkedDecision ? { cancel_linked_decision: true } : {}) });
      for (let i = 0; i < 2; i++) {
        const res = await swarmFetch(cl, url, {
          method: 'POST', cache: 'no-store', body,
          headers: { accept: JSON_ACCEPT, 'content-type': JSON_ACCEPT },
          ...(sig ? { signal: sig } : {}),
        });
        if (res.status === 401) wipeSwarmAuth(cacheOf(), storeId);
        if (res.status === 404) return { nodeId, version: 0, changed: false, waitingOn: EMPTY_ARR, notFound: true };
        if (res.status === 409) {
          const eb: unknown = await res.json().catch(() => null);
          const did = isRec(eb) && typeof eb['decision_id'] === 'string' ? eb['decision_id'].trim() : '';
          if (did) {
            throw Object.assign(new Error(`POST ${url} failed (409)`), { status: 409, decisionId: did, code: isRec(eb) ? eb['code'] : undefined });
          }
          if (i === 0) continue;
        }
        if (!res.ok) {
          if (res.status === 409) invalidateSwarmGet(cl, '/api/waiting');
          throw Object.assign(new Error(`POST ${url} failed (${res.status})`), { status: res.status });
        }
        invalidateSwarmGet(cl, '/api/waiting');
        const d: unknown = await res.json();
        if (!isRec(d)) throw new Error('Invalid waiting response');
        return { nodeId, version: nonNeg(d['version']), changed: d['changed'] === true, waitingOn: parseWaitingOn(d['waiting_on']) };
      }
      throw new Error(`POST ${url} failed (409)`);
    },
  };
}

function keepSince(next: readonly WaitTargetView[], prev?: readonly WaitTargetView[]): readonly WaitTargetView[] {
  if (!prev?.length || !next.length) return next;
  return frz(next.map((w) => {
    const s = w.since_ms ?? prev.find((p) => p.wait_target === w.wait_target)?.since_ms;
    return s === w.since_ms || s === undefined ? w : frz({ ...w, since_ms: s });
  }));
}

function tagDigest(qs: readonly NodeItemsSig[]): string {
  const out: string[] = [];
  for (const q of qs) for (const n of q.value.items) if (!n.deleted) out.push(`${n.id}\x01${(n.tags ?? []).join('\x02')}`);
  return out.join('\x03');
}

const dropKeys = (set: ReadonlySet<string>, keys: readonly string[]): ReadonlySet<string> => {
  const next = new Set(set);
  for (const k of keys) next.delete(k);
  return next.size ? next : EMPTY_SET;
};

export function createWaitingStore(init: WaitingStoreConfig = {}): WaitingStore {
  const state = signal<WaitingStoreState>(EMPTY_STATE);
  let client = init.client, api = init.api, autoSync = init.autoSync, getSid = init.getStoreId, confirmFn = init.confirm, onToast = init.onToast;
  let fastMs = init.fastDebounceMs ?? 50;
  let minMs = init.minIntervalMs, lastFetchAt = 0, deltaSubs = 0;
  const deltaVersion = signal(0);
  let disabled = false, storeKey = '', epoch = 0, snapSeq = 0, gen = 0, rerun = false, rerunForce = false, due = 0, watchers = 0, dirty = false, dirtyForce = false, seeded = false, dueRerun = false, dueForce = false;
  let curPart: SwarmCachePartition | null = null;
  let ac: AbortController | null = null, inflight: Promise<boolean> | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const clearing = new Map<string, Promise<boolean>>();
  const nodeVersions = new Map<string, { readonly v: number; readonly hasWait: boolean }>();
  const toastScopes = new Map<Document, WorkingToastScope>();
  let mkToasts: ((d: Document) => WorkingToastScope) | null = null;
  const loadToasts = (): Promise<((d: Document) => WorkingToastScope) | null> =>
    mkToasts ? Promise.resolve(mkToasts) : import('@imp/components/toast.js').then((m) => (mkToasts = m.createWorkingToasts), () => null);
  const scopeOf = (d: Document): WorkingToastScope | null => {
    if (!mkToasts) return null;
    let s = toastScopes.get(d);
    if (!s) toastScopes.set(d, (s = mkToasts(d)));
    return s;
  };
  const clearToasts = (): void => { for (const s of toastScopes.values()) s.clear(); toastScopes.clear(); };

  const apiOf = (): WaitingApiClient => api ?? createHttpWaitingApi(client ? { client } : undefined);
  const stopTimer = (): void => { if (timer !== null) { clearTimeout(timer); timer = null; due = 0; dueRerun = false; dueForce = false; } };
  const cancel = (): void => {
    gen++; rerun = false; rerunForce = false; inflight = null; stopTimer();
    if (ac) { const a = ac; ac = null; a.abort(); }
  };
  const reset = (): void => {
    cancel(); epoch++; snapSeq = 0; dirty = false; dirtyForce = false; seeded = false; nodeVersions.clear(); clearToasts();
    if (state.peek() !== EMPTY_STATE) state.value = EMPTY_STATE;
  };

  const recordNodeVer = (id: string, v: number, hasWait: boolean): void => {
    if (!id || v <= 0) return;
    const prev = nodeVersions.get(id);
    if (prev && v < prev.v) return;
    if (prev) nodeVersions.delete(id);
    nodeVersions.set(id, { v, hasWait });
    while (nodeVersions.size > 256) {
      const oldest = nodeVersions.keys().next().value;
      if (oldest === undefined) break;
      nodeVersions.delete(oldest);
    }
  };

  const applySnapshot = (snap: ActiveWaitsSnapshot): boolean => {
    const cur = state.peek();
    if (cur.snapshotLoaded && snap.asOfSeq > 0 && snap.asOfSeq < snapSeq) return false;
    const byNode = new Map<string, ActiveWaitNode>();
    for (const it of snap.items) byNode.set(it.nodeId, it);
    const ovs = new Map<string, WaitOverride>();
    for (const [id, ov] of cur.overrides) {
      const it = byNode.get(id);
      if (
        (ov.seq > 0 && snap.asOfSeq > 0 && ov.seq > snap.asOfSeq)
        || (it && ((ov.version > 0 && ov.version > it.version) || (snap.asOfSeq === 0 && !ov.exact && it.version <= ov.version)))
      ) {
        ovs.set(id, ov);
      }
    }
    for (const [id, rec] of nodeVersions) {
      if (ovs.has(id)) continue;
      const it = byNode.get(id);
      if (!it || it.version >= rec.v) nodeVersions.delete(id);
    }
    let same = byNode.size === cur.byNode.size;
    if (same) for (const [id, it] of byNode) if (!sameEntry(cur.byNode.get(id), it)) { same = false; break; }
    const ovSame = ovs.size === cur.overrides.size;
    snapSeq = max(snapSeq, snap.asOfSeq);
    if (cur.snapshotLoaded && same && ovSame) return false;
    state.value = frz({
      snapshotLoaded: true, snapshotSeq: snapSeq,
      byNode: same ? cur.byNode : mapOrEmpty(byNode),
      overrides: ovSame ? cur.overrides : mapOrEmpty(ovs),
      pendingClears: cur.pendingClears,
    });
    return true;
  };

  const ingestEvent = (ev: WaitStoreEvent): boolean => {
    const open = ev.kind === 'wait.opened', p = ev.payload;
    if ((!open && ev.kind !== 'wait.resolved') || !isRec(p)) return false;
    const nodeId = refId(str(p['node_id']) || str(ev.target)), wt = low(p['wait_target']), ci = wt.indexOf(':');
    const view = parseWaitTargetView({
      kind: low(p['target_kind']) || (ci > 0 ? wt.slice(0, ci) : ''),
      id: low(p['id']) || (ci > 0 ? wt.slice(ci + 1) : ''),
      ...(wt ? { wait_target: wt } : {}),
      ...(open && isFin(ev.created_at) ? { since_ms: ev.created_at } : {}),
    });
    if (!nodeId || !view) return false;
    const cur = state.peek(), seq = nonNeg(ev.seq), prev = cur.overrides.get(nodeId), ent = cur.byNode.get(nodeId);
    if (seq > 0 && ((cur.snapshotLoaded && seq <= snapSeq) || (prev && seq < prev.seq))) return false;
    const base = prev?.waitingOn ?? ent?.waitingOn ?? EMPTY_ARR;
    const next = open ? parseWaitingOn([...base, view]) : frz(base.filter((w) => w.wait_target !== view.wait_target));
    const evVer = nonNeg(ev.version) || nonNeg(p['version']);
    const seen = nodeVersions.get(nodeId);
    const baseVer = max(prev?.version ?? 0, ent?.version ?? 0);
    const seenMatch = Boolean(!evVer && seen && seen.v > baseVer && seen.hasWait === (next.length > 0));
    const ver = max(evVer, seenMatch ? seen!.v : 0, baseVer);
    const exact = evVer > 0 || seenMatch || Boolean(prev?.exact && seq > 0 && seq === prev.seq && ver === prev.version);
    if (sameWaits(base, next) && (open || (cur.snapshotLoaded && !prev) || (prev && !(ver > prev.version || (exact && !prev.exact))))) return false;
    const ovs = new Map(cur.overrides).set(nodeId, frz({
      version: ver,
      ...(exact ? { exact: true } : {}),
      seq: max(prev?.seq ?? 0, seq),
      waitingOn: next.length ? next : EMPTY_ARR,
    }));
    state.value = frz({ ...cur, overrides: ovs });
    return true;
  };

  const runRefresh = (storeId?: string, queueAgain = false, force = false): Promise<boolean> => {
    if (disabled) return Promise.resolve(false);
    if (inflight) {
      if (queueAgain || force) { rerun = true; if (force) rerunForce = true; }
      return inflight;
    }
    stopTimer();
    lastFetchAt = Date.now();
    const my = ++gen, curAc = (ac = new AbortController()), sid = (storeId ?? getSid?.() ?? '').trim();
    return (inflight = (async () => {
      try {
        const snap = await apiOf().listActive({
          ...(sid ? { storeId: sid } : {}),
          signal: curAc.signal,
          ...(force ? { forceRevalidate: true } : {}),
        });
        if (my !== gen || curAc.signal.aborted) return false;
        if (snap === null) { disabled = true; return false; }
        seeded = false;
        return applySnapshot(snap);
      } catch {
        return false;
      } finally {
        if (my === gen) {
          const again = rerun && !disabled && watchers > 0;
          const againForce = rerunForce;
          ac = null; inflight = null; rerun = false; rerunForce = false;
          if (again) schedule(fastMs, sid || undefined, false, false, againForce);
        }
      }
    })());
  };
  const refresh = (storeId?: string): Promise<boolean> => runRefresh(storeId, false, false);

  const schedule = (ms: number, sid?: string, respectMin = false, queueAgain = false, force = false): void => {
    if (disabled) return;
    if (inflight) {
      if (queueAgain || force) { rerun = true; if (force) rerunForce = true; }
      return;
    }
    let d = max(0, ms);
    const effMin = minMs ?? (deltaSubs > 0 ? 1_200 : 0);
    if (respectMin && effMin > 0 && lastFetchAt > 0) d = max(d, effMin - (Date.now() - lastFetchAt));
    const at = Date.now() + d;
    if (timer !== null && due <= at) {
      if (queueAgain) dueRerun = true;
      if (force) dueForce = true;
      return;
    }
    const qa = queueAgain || dueRerun;
    const fr = force || dueForce;
    stopTimer();
    due = at; dueRerun = qa; dueForce = fr;
    timer = setTimeout(() => {
      const q = dueRerun, f = dueForce;
      timer = null; due = 0; dueRerun = false; dueForce = false;
      if (watchers > 0 && !disabled) void runRefresh(sid, q, f);
    }, d);
  };

  type AnyWaitDeltaEvent =
    | WaitingStoreDeltaEvent
    | { readonly kind: 'delta'; readonly storeId?: string; readonly lastSeq?: number; readonly ops: readonly SyncDeltaOp[] }
    | { readonly kind: 'resync'; readonly storeId?: string; readonly reason: string };

  const trackedOf = (): ReadonlySet<string> | ReadonlyMap<string, unknown> => {
    const c = state.peek();
    return c.overrides.size ? new Set([...c.byNode.keys(), ...c.overrides.keys()]) : c.byNode;
  };

  const handleDelta = (ev: AnyWaitDeltaEvent, agentWaitTags: Map<string, string>, bump = true): void => {
    if (disabled) return;
    let inboxEv = false;
    if (ev.kind === 'delta') {
      const seq = 'lastSeq' in ev ? nonNeg(ev.lastSeq) : 0;
      const dVers = new Map<string, { readonly v: number; readonly hasWait: boolean; readonly waitDelta: boolean }>();
      const waitEvs: Array<readonly [Extract<SyncDeltaOp, { kind: 'emit_event' }>, string]> = [];
      const waitEvIds = new Set<string>();
      for (const op of ev.ops) {
        if (op.kind === 'emit_event') {
          const ek = op.eventKind;
          if (ek === 'wait.opened' || ek === 'wait.resolved') {
            const nid = refId(str(op.payload?.['node_id']) || str(op.target));
            if (nid) waitEvIds.add(nid);
            waitEvs.push([op, nid]);
          } else if (ek.startsWith('decision.') || ek.startsWith('tool_access.')) inboxEv = true;
        } else if (op.kind === 'set_tags' || op.kind === 'put_node' || op.kind === 'delete_node') {
          const put = op.kind === 'put_node', src = put ? op.node : op, id = src.id, v = nonNeg(src.version);
          if (!id || !v) continue;
          const hasWt = (ts: readonly string[]): boolean => ts.some((t) => t.startsWith('waiting:'));
          const tags = src.tags, th = Boolean(tags && hasWt(tags)), hw = op.kind !== 'delete_node' && th;
          const wd = th || Boolean(op.kind === 'set_tags' && op.delta && hasWt(op.delta));
          const prev = dVers.get(id);
          if (!prev || v >= prev.v) dVers.set(id, { v, hasWait: hw, waitDelta: wd || Boolean(prev?.waitDelta) });
        }
      }
      for (const [op, nid] of waitEvs) {
        const ver = dVers.get(nid)?.v;
        ingestEvent({ kind: op.eventKind as WaitStoreEvent['kind'], seq, target: op.target, ...(ver ? { version: ver } : {}), ...(op.payload ? { payload: op.payload } : {}) });
      }
      if (dVers.size) {
        const cur = state.peek();
        let nextOvs: Map<string, WaitOverride> | null = null;
        for (const [id, info] of dVers) {
          const tracked = waitEvIds.has(id) || cur.byNode.has(id) || cur.overrides.has(id);
          if (tracked || info.waitDelta) recordNodeVer(id, info.v, info.hasWait);
          if (!waitEvIds.has(id) && !info.hasWait) {
            const ov = cur.overrides.get(id);
            if (ov && !ov.exact && ov.waitingOn.length === 0 && info.v > ov.version) {
              (nextOvs ??= new Map(cur.overrides)).set(id, frz({ ...ov, version: info.v, exact: true }));
            }
          }
        }
        if (nextOvs) state.value = frz({ ...cur, overrides: nextOvs });
      }
    }
    if (bump && (isWaitingRelevantDelta(ev, trackedOf(), agentWaitTags) || inboxEv)) deltaVersion.value = deltaVersion.peek() + 1;
  };

  const attachStoreDelta: WaitingStore['attachStoreDelta'] = (subscribe, sig) => {
    if (sig?.aborted) return () => {};
    deltaSubs++;
    let active = true;
    const agentWaitTags = new Map<string, string>();
    const unsub = subscribe((ev) => { if (active) handleDelta(ev, agentWaitTags); }, sig);
    const detach = (): void => {
      if (!active) return;
      active = false;
      deltaSubs = max(0, deltaSubs - 1);
      agentWaitTags.clear();
      sig?.removeEventListener('abort', detach);
      unsub();
    };
    sig?.addEventListener('abort', detach, { once: true });
    return detach;
  };

  const clearOne = (nodeId: string, targets: readonly string[], reason: string | undefined, sid: string, cancelDec: boolean, onDec?: (did: string, nid: string) => void): Promise<boolean> => {
    const remove = uniqSort(targets);
    if (!nodeId || !remove.length) return Promise.resolve(true);
    const key = `${sid}\0${nodeId}\0${remove.join(',')}\0${cancelDec ? 1 : 0}`, hit = clearing.get(key);
    if (hit) return hit;
    const keys = remove.map((t) => skey(nodeId, t)), b = state.peek(), ep = epoch;
    state.value = frz({ ...b, pendingClears: new Set([...b.pendingClears, ...keys]) });
    const run = (async (): Promise<boolean> => {
      try {
        const res = await apiOf().clearNode({ nodeId, remove, ...(reason ? { reason } : {}), ...(cancelDec ? { cancelLinkedDecision: true } : {}), ...(sid ? { storeId: sid } : {}) });
        if (epoch !== ep) return true;
        const cur = state.peek(), prev = cur.overrides.get(nodeId), ent = cur.byNode.get(nodeId);
        const ovs = new Map(cur.overrides), ver = max(res.version, prev?.version ?? 0, ent?.version ?? 0);
        if (res.notFound || ((!prev || res.version >= prev.version) && (!ent || !res.version || res.version >= ent.version))) {
          const exact = res.notFound || res.version > 0;
          ovs.set(nodeId, frz({
            version: res.notFound ? ver + 1 : ver,
            ...(exact ? { exact: true } : {}),
            seq: prev?.seq ?? 0,
            waitingOn: res.notFound ? EMPTY_ARR : keepSince(res.waitingOn, prev?.waitingOn ?? ent?.waitingOn),
          }));
        }
        let byNode = cur.byNode;
        if (res.notFound && ent) { const m = new Map(byNode); m.delete(nodeId); byNode = mapOrEmpty(m); }
        state.value = frz({ ...cur, byNode, overrides: ovs, pendingClears: dropKeys(cur.pendingClears, keys) });
        return true;
      } catch (e) {
        if (epoch === ep) {
          const cur = state.peek();
          state.value = frz({ ...cur, pendingClears: dropKeys(cur.pendingClears, keys) });
          const er = e as { status?: unknown; decisionId?: unknown } | null;
          if (typeof er?.decisionId === 'string' && er.decisionId) onDec?.(er.decisionId, nodeId);
          else if (er?.status === 409) void runRefresh(sid || 'default', true, true);
        }
        return false;
      }
    })();
    clearing.set(key, run);
    return run.then((ok) => { if (clearing.get(key) === run) clearing.delete(key); return ok; });
  };

  const clearSources: WaitingStore['clearSources'] = async (sources, opts) => {
    const grp = new Map<string, string[]>();
    for (const s of sources) {
      const nid = s.nodeId.trim(), wt = low(s.waitTarget);
      if (nid && wt) grp.set(nid, [...(grp.get(nid) ?? []), wt]);
    }
    if (!grp.size) return true;
    const sid = (opts?.storeId ?? getSid?.() ?? '').trim(), ep = epoch, cd = Boolean(opts?.cancelLinkedDecision), doc = opts?.doc;
    const rsn = opts?.reason?.trim() || (cd ? CANCEL_DEC_REASON : undefined);
    const fresh = from(grp).some(([n, ts]) => !clearing.has(`${sid}\0${n}\0${uniqSort(ts).join(',')}\0${cd ? 1 : 0}`));
    const d = fresh && doc?.defaultView && doc.body ? doc : null;
    let done = false, wt: ImpToast | null = null;
    if (d && !onToast) {
      const s = scopeOf(d);
      if (s) wt = s.open('Clearing wait\u2026');
      else void loadToasts().then(() => { if (!done && epoch === ep) wt = scopeOf(d)?.open('Clearing wait\u2026') ?? null; });
    }
    const linked: OpenDecisionDetail[] = [];
    const ok = (await Promise.all(from(grp, ([n, ts]) => clearOne(n, ts, rsn, sid, cd, (did, nid) => {
      linked.push({ decisionId: did, nodeId: nid, ...(sid ? { storeId: sid } : {}) });
    })))).every(Boolean);
    done = true;
    const ld = linked[0];
    let act: ToastAction | undefined;
    if (ld) {
      const bs = await import('./brief_sources.js');
      for (const det of linked) {
        if (doc && det === ld) bs.pendingDecisionFocus(doc, sid, det);
        bs.emitDocEvent(doc, 'imp:open-decision', det);
      }
      if (epoch === ep && !opts?.signal?.aborted) {
        const tp = await import('./thread_prompts.js');
        if (epoch === ep && !opts?.signal?.aborted) {
          const ent = state.peek().byNode.get(ld.nodeId), nv = opts?.nav;
          act = tp.buildLinkedDecisionAction({
            det: ld, doc, signal: opts?.signal, alive: () => epoch === ep, confirm: confirmFn,
            node: nv?.getNode?.(ld.decisionId), channel: ent?.channel,
            threadId: nv?.threadId || ent?.threadId, isThread: nv?.isThread,
            dispatch: nv?.dispatch, openThread: nv?.openThread,
            runCancel: () => clearSources(sources.filter((s) => s.nodeId.trim() === ld.nodeId), {
              reason: CANCEL_DEC_REASON, cancelLinkedDecision: true, ...(sid ? { storeId: sid } : {}), ...(doc ? { doc } : {}),
            }),
          });
        }
      }
    }
    if (d || (fresh && onToast)) {
      const to: ToastOptions = ok
        ? { message: 'Wait cleared', tone: 'neutral', durationMs: 2_000 }
        : ld
          ? { message: 'Resolve or cancel linked decision first', tone: 'warn', durationMs: 6_000, ...(act ? { action: act } : {}) }
          : { message: 'Could not clear wait', tone: 'warn', durationMs: 2_500 };
      if (onToast) { if (epoch === ep) onToast(to); }
      else if (d) {
        const fin = (): void => {
          if (epoch !== ep) { toastScopes.get(d)?.dismiss(wt); return; }
          scopeOf(d)?.settle(wt, to);
        };
        if (mkToasts) fin(); else if (epoch === ep) void loadToasts().then(fin);
      }
    }
    return ok;
  };

  const watch: WaitingStore['watch'] = ({ doc, ctx, nodeQueries, getStoreId: paneSid }) => {
    const sig = ctx.signal;
    if (sig.aborted) return;
    if (doc.defaultView && doc.body && typeof HTMLElement !== 'undefined') void loadToasts();
    // Gate default HTTP sync on the real shell manifest so in-memory harnesses emit zero 404s.
    const canSync = (): boolean => autoSync ?? (Boolean(api)
      || (typeof globalThis.fetch === 'function' && Boolean(doc.querySelector?.('meta[name="imp-asset-manifest"]'))));
    const sidOf = (s?: string): string => paneSid?.().trim() || getSid?.().trim() || s?.trim() || 'default';
    watchers++;
    let live = false, offline = false, lastTag: string | null = null, lastEpoch = -1, lastDelta = -1, lastCache: object | null = null;
    const clr = (dv: number): void => { reset(); live = offline = false; lastTag = null; lastDelta = dv; };
    registerSwarmWipeHook(() => clr(deltaVersion.peek()), () => curPart, sig);
    const waitAgents = new Map<string, string>();
    const localUnsub = !deltaSubs && ctx.subscribeScopedDelta?.(
      WAITING_SCOPED_FILTER,
      (ev) => { if (!deltaSubs && !disabled) handleDelta(ev, waitAgents); },
      sig,
    );
    doc.addEventListener?.('imp-domain-rev', (ev) => {
      if (sig.aborted || disabled || !canSync()) return;
      const d = (ev as CustomEvent<{
        readonly storeId?: string;
        readonly domains?: readonly string[];
        readonly resync?: boolean;
      } | null>).detail;
      if (!isRec(d)) return;
      const s = ctx.state.sync?.peek();
      if ((s?.phase ?? 'live') !== 'live' || isSwarmAuthBlocked(s)) return;
      const sid = sidOf(s?.storeId);
      const evSid = str(d['storeId']);
      if (evSid && evSid !== sid) return;
      const doms = d['domains'];
      if (d['resync'] !== true && !(isArr(doms) && doms.includes('waiting'))) return;
      if (doc.visibilityState === 'hidden') { dirty = true; return; }
      schedule(0, sid, true, true, false);
    }, { signal: sig });
    doc.addEventListener?.('visibilitychange', () => {
      if (sig.aborted || doc.visibilityState === 'hidden' || !dirty || !canSync()) return;
      const f = dirtyForce;
      dirty = false; dirtyForce = false;
      const s = ctx.state.sync?.peek();
      if ((s?.phase ?? 'live') === 'live' && !isSwarmAuthBlocked(s)) schedule(0, sidOf(s?.storeId), false, true, f);
    }, { signal: sig });
    sig.addEventListener('abort', () => { if (localUnsub) localUnsub(); if ((watchers = max(0, watchers - 1)) === 0) reset(); }, { once: true });

    effect(() => {
      const s = ctx.state.sync?.value, sid = sidOf(s?.storeId), ep = s?.storeEpoch ?? 0, on = canSync();
      const dVer = deltaVersion.value, filtered = deltaSubs > 0 || Boolean(localUnsub);
      const tag = on && !filtered ? tagDigest(nodeQueries) : '';
      const c = api ? null : getSharedOfflineCache();
      const part = api?.getPartition?.(sid) ?? resolveSwarmPartition(c, sid);
      const pkey = formatSwarmPartitionKey(part);
      if (isSwarmAuthBlocked(s)) { curPart = part; storeKey = pkey; lastCache = c; lastEpoch = ep; clr(dVer); return; }
      if ((storeKey && (storeKey !== pkey || (lastCache !== null && c !== lastCache))) || (lastEpoch >= 0 && ep !== lastEpoch)) clr(dVer);
      lastEpoch = ep; curPart = part; storeKey = pkey; lastCache = c;
      if (!on || disabled) return;
      if (!state.peek().snapshotLoaded) {
        const warm = apiOf().peekActive?.(sid);
        if (warm && applySnapshot(warm)) seeded = true;
      }
      if ((s?.phase ?? 'live') !== 'live') { if (live) offline = true; live = false; return; }
      const req = (ms: number, rm = false, qa = rm, force = false): void => {
        if (doc.visibilityState === 'hidden') { dirty = true; if (force) dirtyForce = true; }
        else schedule(ms, sid, rm, qa, force);
      };
      if (!live) {
        const deltaArrived = filtered && dVer !== lastDelta && lastDelta >= 0;
        const need = !state.peek().snapshotLoaded || seeded || offline || deltaArrived;
        live = true; offline = false; lastTag = tag; lastDelta = dVer;
        if (need) req(0, false, false, deltaArrived);
        return;
      }
      if (filtered) {
        if (dVer !== lastDelta) { lastDelta = dVer; req(fastMs, true, true, true); }
        return;
      }
      const changed = lastTag !== null && tag !== lastTag;
      lastTag = tag;
      if (changed) req(fastMs, true, true, true);
    }, { signal: sig, owner: ctx.owner });
  };

  const store: WaitingStore = {
    state,
    configure(c) {
      if (c.client) client = c.client;
      if (c.api) { api = c.api; disabled = false; }
      if (c.autoSync !== undefined) autoSync = c.autoSync;
      if (c.getStoreId) getSid = c.getStoreId;
      if (c.fastDebounceMs !== undefined) fastMs = c.fastDebounceMs;
      if (c.minIntervalMs !== undefined) minMs = c.minIntervalMs;
      if (c.confirm !== undefined) confirmFn = c.confirm;
      if (c.onToast !== undefined) onToast = c.onToast;
    },
    attachStoreDelta,
    reset, applySnapshot, ingestEvent, refresh, clearSources, watch,
  };
  storeReplayers.set(store, (ev) => handleDelta(ev, new Map(), false));
  return store;
}

export function acquireWaitingStore(bus: object): WaitingStore {
  let s = busStores.get(bus);
  if (!s) {
    s = createWaitingStore();
    busStores.set(bus, s);
    bindPendingWaitingStoreDelta(bus, (sub, sig) => { s!.attachStoreDelta(sub, sig); }, (ev) => { storeReplayers.get(s!)?.(ev); });
  }
  return s;
}

export interface ProjectWaitingInput {
  readonly messagesById: ReadonlyMap<string, { readonly id: string; readonly rootId?: string | null; readonly about?: readonly string[] }>;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly workNodes?: readonly NodeRecord[];
  readonly edges?: readonly EdgeRecord[];
  readonly derivedByThread?: ReadonlyMap<string, readonly WaitingWorkRef[]>;
  readonly derivedByMessage?: ReadonlyMap<string, readonly WaitingWorkRef[]>;
  readonly storeState?: WaitingStoreState;
  readonly seededNodes?: readonly NodeRecord[];
  readonly liveMsgNodes?: readonly NodeRecord[];
  readonly selfId?: string;
}

interface Bucket {
  target: WaitTargetView;
  readonly targets: Map<string, WaitTargetView>;
  readonly isMe: boolean;
  sinceMs: number | undefined;
  readonly sources: Map<string, WaitSource>;
}
type Buckets = Map<string, Map<string, Bucket>>;

function finish(raw: Buckets): ReadonlyMap<string, readonly RolledWait[]> {
  if (!raw.size) return EMPTY_MAP;
  const out = new Map<string, readonly RolledWait[]>();
  for (const [id, m] of raw) {
    out.set(id, frz(from(m, ([key, b]) => frz({
      key, target: b.target, isMe: b.isMe,
      targets: frz(from(b.targets.values()).sort(cmpT)),
      ...(b.sinceMs !== undefined ? { sinceMs: b.sinceMs } : {}),
      sources: frz(from(b.sources.values()).sort((x, y) => cmp(x.nodeId, y.nodeId) || cmp(x.waitTarget, y.waitTarget))),
    })).sort((a, b) => Number(b.isMe) - Number(a.isMe) || cmpT(a.target, b.target))));
  }
  return out;
}

const hasSeeded = (i: ProjectWaitingInput): boolean =>
  [i.seededNodes, i.liveMsgNodes, i.workNodes].some((xs) => xs?.some((n) => readNodeWaiting(n)?.length))
  || [i.derivedByThread, i.derivedByMessage].some((m) => m && from(m.values()).some((xs) => xs.some((r) => r.waitingOn?.length)));

export function projectWaiting(input: ProjectWaitingInput): WaitingProjection {
  const st = input.storeState ?? EMPTY_STATE, msgs = input.messagesById;
  if (!st.byNode.size && !st.overrides.size && (st.snapshotLoaded || !hasSeeded(input))) return EMPTY_WAITING_PROJECTION;

  const dead = new Set<string>(), active = new Set<string>();
  for (const n of input.liveMsgNodes ?? EMPTY_ARR) if (n.deleted) dead.add(n.id);
  for (const n of input.workNodes ?? EMPTY_ARR) {
    if (n.deleted) dead.add(n.id);
    else if (isWorkNode(n)) (isActiveWorkNode(n) ? active : dead).add(n.id);
  }
  for (const m of [input.derivedByThread, input.derivedByMessage]) {
    if (m) for (const xs of m.values()) for (const r of xs) if (!active.has(r.id) && !isStatusActive(r.status)) dead.add(r.id);
  }

  const waitsFor = (id: string, fb?: readonly WaitTargetView[]): readonly WaitTargetView[] => {
    if (!id || dead.has(id)) return EMPTY_ARR;
    const raw = st.overrides.get(id)?.waitingOn ?? st.byNode.get(id)?.waitingOn ?? (st.snapshotLoaded ? EMPTY_ARR : fb ?? EMPTY_ARR);
    return raw.length && st.pendingClears.size ? raw.filter((w) => !st.pendingClears.has(skey(id, w.wait_target))) : raw;
  };

  const mb: Buckets = new Map(), tb: Buckets = new Map();
  const add = (dest: Buckets, bid: string, nodeId: string, ws: readonly WaitTargetView[]): void => {
    if (!bid || !ws.length) return;
    let m = dest.get(bid);
    if (!m) dest.set(bid, (m = new Map()));
    for (const w of ws) {
      const isMe = isWaitingOnViewer(w, input.selfId), k = isMe ? 'me' : w.wait_target;
      let b = m.get(k);
      if (!b) m.set(k, (b = { target: w, targets: new Map(), isMe, sinceMs: w.since_ms, sources: new Map() }));
      else {
        if (cmpT(w, b.target) < 0) b.target = w;
        if (earlier(w.since_ms, b.sinceMs)) b.sinceMs = w.since_ms;
      }
      if (!b.targets.has(w.wait_target)) b.targets.set(w.wait_target, w);
      const sk = skey(nodeId, w.wait_target);
      if (!b.sources.has(sk)) b.sources.set(sk, frz({ nodeId, waitTarget: w.wait_target }));
    }
  };

  let sr: Map<string, string> | null = null;
  if (input.replySummaries?.size) {
    sr = new Map();
    for (const [rid, s] of input.replySummaries) {
      if (s.lastReplyId) sr.set(s.lastReplyId, rid);
      for (const e of s.replies ?? EMPTY_ARR) if (e.id) sr.set(e.id, rid);
    }
  }
  const hasMsg = (id: string): boolean => msgs.has(id) || Boolean(sr?.has(id));
  const rootOf = (id: string): string => msgs.get(id)?.rootId || sr?.get(id) || id;
  const vd = new Map<string, Set<string>>(), vw = new Map<string, Set<string>>(), chByT = new Map<string, string>();
  const putCh = (tid: string, ch?: string): void => { if (tid && ch && !chByT.has(tid)) chByT.set(tid, ch); };
  const putV = (m: Map<string, Set<string>>, k: string, v: string, ws: readonly WaitTargetView[]): void => {
    if (!ws.some((w) => isWaitingOnViewer(w, input.selfId))) return;
    let s = m.get(k); if (!s) m.set(k, (s = new Set())); s.add(v);
  };
  const addMsg = (id: string, ws: readonly WaitTargetView[], hint?: string, ch?: string): void => {
    if (!ws.length) return;
    add(mb, id, id, ws);
    const r = rootOf(id), tid = r !== id ? r : (hint ? rootOf(hint) : id);
    add(tb, tid, id, ws);
    putV(vd, tid, id, ws);
    putCh(tid, ch);
  };
  const addWork = (mid: string, wid: string, ws: readonly WaitTargetView[], toMsg = false, ch?: string): void => {
    if (!mid || !ws.length) return;
    const tid = rootOf(mid);
    if (toMsg) add(mb, mid, wid, ws);
    add(tb, tid, wid, ws);
    putV(vw, tid, mid, ws);
    putCh(tid, ch);
  };

  for (const [id, e] of st.byNode) {
    const ws = waitsFor(id);
    if (!ws.length) continue;
    if (e.kind === 'message' || hasMsg(id)) addMsg(id, ws, e.threadId, e.channel);
    else {
      for (const mid of e.linkedMessageIds) {
        addWork(mid, id, ws, false, e.linkedChannels?.[mid] ?? e.channel);
      }
    }
  }
  for (const id of st.overrides.keys()) if (!st.byNode.has(id) && hasMsg(id)) addMsg(id, waitsFor(id));

  if (!st.snapshotLoaded) {
    const ver = new Map<string, number>();
    for (const n of input.liveMsgNodes ?? EMPTY_ARR) { ver.set(n.id, n.version); addMsg(n.id, waitsFor(n.id, readNodeWaiting(n))); }
    for (const n of input.seededNodes ?? EMPTY_ARR) {
      const lv = ver.get(n.id);
      if (lv === undefined || lv <= n.version) addMsg(n.id, waitsFor(n.id, readNodeWaiting(n)));
    }
  }

  const addDerived = (map: ReadonlyMap<string, readonly WaitingWorkRef[]> | undefined, toMsg: boolean): void => {
    if (map) for (const [id, xs] of map) for (const r of xs) addWork(id, r.id, waitsFor(r.id, r.waitingOn), toMsg);
  };
  addDerived(input.derivedByMessage, true);
  addDerived(input.derivedByThread, false);

  const ww = new Map<string, readonly WaitTargetView[]>();
  const linkTo = (raw: unknown, wid: string, ws: readonly WaitTargetView[]): void => {
    const id = refId(raw);
    if (id && hasMsg(id)) addWork(id, wid, ws);
  };
  for (const n of input.workNodes ?? EMPTY_ARR) {
    if (!active.has(n.id)) continue;
    const ws = waitsFor(n.id, readNodeWaiting(n));
    if (!ws.length) continue;
    ww.set(refId(n.id), ws);
    if (!isRec(n.body)) continue;
    for (const k of WORK_LINK_KEYS) linkTo(n.body[k], n.id, ws);
    for (const k of ['origin_message_ids', 'origins']) {
      const arr = n.body[k];
      if (isArr(arr)) for (const v of arr) linkTo(v, n.id, ws);
    }
  }
  if (ww.size) {
    for (const e of input.edges ?? EMPTY_ARR) {
      if (!WORK_LINK_EDGE_KINDS.has(e.kind)) continue;
      const s = refId(e.src), d = refId(e.dst), sw = ww.get(s), dw = ww.get(d);
      if (sw) linkTo(d, s, sw);
      if (dw) linkTo(s, d, dw);
    }
    for (const m of msgs.values()) for (const a of m.about ?? EMPTY_ARR) {
      const wid = refId(a), ws = ww.get(wid);
      if (ws) addWork(m.rootId || m.id, wid, ws);
    }
  }

  if (!mb.size && !tb.size) return EMPTY_WAITING_PROJECTION;
  for (const [tid, s] of vw) {
    if (vd.has(tid)) continue;
    if (s.size > 1) s.delete(tid);
    vd.set(tid, s);
  }
  const vids = new Set<string>();
  for (const s of vd.values()) for (const id of s) vids.add(id);
  const byThread = finish(tb);
  const proj = frz({
    byMessage: finish(mb), byThread, viewerIds: vids.size ? vids : EMPTY_SET,
    viewerByThread: mapOrEmpty(vd), channelByThread: mapOrEmpty(chByT),
  });
  if (byThread.size) setWaitingProjectionOf(byThread, proj);
  return proj;
}

const setAttr = (el: HTMLElement, k: string, v: string): boolean => {
  if ((el.getAttribute(k) ?? '') === v) return false;
  if (v) el.setAttribute(k, v); else el.removeAttribute(k);
  return true;
};
const setData = (el: HTMLElement, k: string, v: string): boolean => {
  if ((el.dataset[k] ?? '') === v) return false;
  if (v) el.dataset[k] = v; else delete el.dataset[k];
  return true;
};
const stop = (ev: Event): void => ev.stopPropagation();
const stopKey = (ev: KeyboardEvent): void => { if (ev.key === 'Enter' || ev.key === ' ') ev.stopPropagation(); };
const mk = <K extends keyof HTMLElementTagNameMap>(doc: Document, tag: K, cls = ''): HTMLElementTagNameMap[K] => {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  return el;
};

function mkHumanLink(doc: Document, id: string, pill: HTMLElement): HTMLElement {
  const a = createMentionChip(doc, `@${id}`, `human:${id}`, false, {
    onOpenHuman: () => {
      const o = pillMeta.get(pill)?.linkOpts;
      if (!o?.onOpenHuman && !o?.onOpenProfile) return;
      o.onBeforeNavigate?.();
      if (o.onOpenHuman) o.onOpenHuman(id); else o.onOpenProfile!(id, 'human');
    },
  });
  a.className = 'swarm-agent-ref';
  return a;
}

/** Resolves where activating a `Waiting on you` pill inside an open thread should navigate. */
export function resolveThreadWaitTarget(
  rw: Pick<RolledWait, 'sources'>,
  opts: {
    readonly rootId: string;
    readonly messagesById: ReadonlyMap<string, { readonly seq?: number | null; readonly createdAt?: number | null }>;
    readonly rowMessageId?: string | undefined;
    readonly getNodeKind?: ((id: string) => ActiveWaitNodeKind | undefined) | undefined;
  },
): ThreadWaitTarget | null {
  const { rootId, messagesById, rowMessageId, getNodeKind } = opts;
  const ids = from(new Set(rw.sources.map((s) => s.nodeId))).filter(Boolean);
  const msgIds = ids.filter((id) => messagesById.has(id) || getNodeKind?.(id) === 'message');
  if (msgIds.length) {
    if (rowMessageId && msgIds.includes(rowMessageId)) return { kind: 'message', messageId: rowMessageId };
    const rank = (id: string): readonly [number, number, number] => {
      const m = messagesById.get(id);
      return [m ? 1 : 0, isFin(m?.seq) ? m.seq : -1, isFin(m?.createdAt) ? m.createdAt : -1];
    };
    let best = msgIds[0]!, br = rank(best);
    for (let i = 1; i < msgIds.length; i++) {
      const cur = msgIds[i]!, cr = rank(cur);
      const d = (cr[0] - br[0]) || (cr[1] - br[1]) || (cr[2] - br[2]) || cmp(cur, best);
      if (d > 0) { best = cur; br = cr; }
    }
    return { kind: 'message', messageId: best };
  }
  if (ids.length && ids.every((id) => getNodeKind?.(id) === 'task')) {
    return { kind: 'task', taskId: ids[0]! };
  }
  const fb = rowMessageId || rootId;
  return fb ? { kind: 'message', messageId: fb } : null;
}

function mkIcon(doc: Document, name: string, size: string, cls = ''): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  if (cls) ic.className = cls;
  ic.setAttribute('name', name);
  ic.setAttribute('size', size);
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function mkPillBtn(doc: Document, pill: HTMLElement, cls: string, part: string, act: string, isAct: boolean): HTMLButtonElement {
  const b = mk(doc, 'button', cls);
  b.type = 'button';
  b.dataset['part'] = part;
  b.dataset['action'] = act;
  for (const e of ['pointerdown', 'dblclick'] as const) b.addEventListener(e, stop);
  for (const e of ['keyup', 'keydown'] as const) b.addEventListener(e, stopKey);
  b.addEventListener('click', (ev) => { stop(ev); const m = pillMeta.get(pill); (isAct ? m?.onActivate : m?.onClear)?.(m!.rw, m!.messageId); });
  return b;
}

function mkPill(doc: Document): HTMLElement {
  const pill = mk(doc, 'span', 'swarm-wait-pill');
  pill.dataset['part'] = 'waiting-pill';
  const btn = mkPillBtn(doc, pill, 'swarm-wait-clear', 'waiting-clear', 'clear-waiting', false);
  btn.appendChild(mkIcon(doc, 'x', 'sm'));
  pill.append(mkIcon(doc, 'hourglass', '12', 'swarm-wait-icon'), mk(doc, 'span', 'swarm-prov-label swarm-wait-label'), btn);
  return pill;
}

function patchPill(
  pill: HTMLElement, rw: RolledWait, onClear: (rw: RolledWait, messageId?: string) => void,
  linkOpts?: AgentLinkOptions, actOpts?: WaitPillActionOptions, messageId?: string,
): boolean {
  const onActivate = rw.isMe ? actOpts?.onActivate : undefined;
  const wantBtn = Boolean(onActivate);
  pillMeta.set(pill, { rw, onClear, linkOpts, onActivate, messageId });
  const isBtn = pill.children[0]?.tagName === 'BUTTON';
  const btn = pill.children[isBtn ? 1 : 2] as HTMLButtonElement;
  const icon = (isBtn ? pill.children[0]!.children[0] : pill.children[0]) as HTMLElement;
  const lbl = (isBtn ? pill.children[0]!.children[1] : pill.children[1]) as HTMLElement;
  let c = false;
  let actBtn: HTMLButtonElement | null = isBtn ? (pill.children[0] as HTMLButtonElement) : null;
  if (wantBtn !== isBtn) {
    if (wantBtn) {
      actBtn = mkPillBtn(pill.ownerDocument, pill, 'swarm-wait-action', 'waiting-action', 'open-waiting', true);
      actBtn.append(icon, lbl);
      pill.insertBefore(actBtn, btn);
    } else {
      pill.insertBefore(icon, btn);
      pill.insertBefore(lbl, btn);
      actBtn?.remove();
      actBtn = null;
    }
    c = true;
  }
  const { kind, id } = rw.target, text = formatWaitingLabel(rw);
  const tone = rw.isMe || kind === 'human' ? 'warn' : kind === 'external' ? 'neutral' : 'info';
  const clr = `Clear ${text[0]!.toLowerCase()}${text.slice(1)}`;
  const linkH = !rw.isMe && kind === 'human' && Boolean(linkOpts?.onOpenHuman || linkOpts?.onOpenProfile);
  const sig = `${rw.isMe ? 'me' : kind}:${id}:${linkH ? 1 : 0}`;
  c = setData(pill, 'waitKey', rw.key) || c;
  c = setData(pill, 'waitKind', kind) || c;
  c = setData(pill, 'tone', tone) || c;
  c = setData(pill, 'clickable', wantBtn ? 'true' : '') || c;
  c = setAttr(pill, 'title', wantBtn ? '' : (kind === 'external' ? `Waiting on external:${id}` : text)) || c;
  if (actBtn) {
    const actLbl = actOpts?.getLabel?.(rw, messageId) || text;
    c = setAttr(actBtn, 'aria-label', actLbl) || c;
    c = setAttr(actBtn, 'title', actLbl) || c;
  }
  c = setAttr(btn, 'aria-label', clr) || c;
  c = setAttr(btn, 'title', clr) || c;
  if (lbl.dataset['sig'] !== sig) {
    lbl.dataset['sig'] = sig;
    while (lbl.firstChild) lbl.removeChild(lbl.firstChild);
    lbl.textContent = '';
    if (!rw.isMe && (kind === 'agent' || linkH)) {
      const doc = pill.ownerDocument, pre = mk(doc, 'span');
      pre.textContent = 'Waiting on ';
      lbl.append(pre, kind === 'agent' ? createAgentLink(doc, id, linkOpts) : mkHumanLink(doc, id, pill));
    } else lbl.textContent = text;
    c = true;
  }
  return c;
}

function reconcile(
  slot: HTMLElement, waits: readonly RolledWait[], onClear: (rw: RolledWait, messageId?: string) => void,
  linkOpts?: AgentLinkOptions, actOpts?: WaitPillActionOptions, messageId?: string,
): boolean {
  const byKey = new Map<string, HTMLElement>();
  for (const ch of from(slot.children) as HTMLElement[]) if (ch.dataset['waitKey']) byKey.set(ch.dataset['waitKey'], ch);
  let c = false;
  const want = waits.map((rw) => {
    let p = byKey.get(rw.key);
    if (!p) { p = mkPill(slot.ownerDocument); c = true; }
    if (patchPill(p, rw, onClear, linkOpts, actOpts, messageId)) c = true;
    return p;
  });
  const keep = new Set(want);
  for (const ch of from(slot.children) as HTMLElement[]) if (!keep.has(ch)) { pillMeta.delete(ch); ch.remove(); c = true; }
  const act = slot.ownerDocument.activeElement;
  for (let i = 0; i < want.length; i++) {
    const n = want[i]!, cur = slot.children[i];
    if (cur === n) continue;
    if (slot.insertBefore) slot.insertBefore(n, cur ?? null); else slot.appendChild(n);
    if (act && n.contains?.(act)) (act as HTMLElement).focus?.({ preventScroll: true });
    c = true;
  }
  return c;
}

export function applyEntryWaiting(
  article: HTMLElement, waits: readonly RolledWait[] | null | undefined,
  onClear: (rw: RolledWait, messageId?: string) => void, linkOpts?: AgentLinkOptions,
  actOpts?: WaitPillActionOptions, messageId = article.dataset['messageId'],
): boolean {
  const list = article.dataset['status'] === 'failed' || !waits?.length ? null : waits;
  let slot = article.querySelector<HTMLElement>(':scope > .swarm-entry-waiting');
  if (!list) {
    if (!slot) return setData(article, 'hasWaiting', '');
    slot.remove();
    setData(article, 'hasWaiting', '');
    return true;
  }
  let c = false;
  if (!slot) {
    slot = mk(article.ownerDocument, 'div', 'swarm-entry-waiting');
    slot.dataset['part'] = 'message-waiting';
    article.appendChild(slot);
    c = true;
  }
  c = reconcile(slot, list, onClear, linkOpts, actOpts, messageId) || c;
  return setData(article, 'hasWaiting', 'true') || c;
}

export function syncMountedWaiting(
  container: ParentNode, prev: ReadonlyMap<string, readonly RolledWait[]>, next: ReadonlyMap<string, readonly RolledWait[]>,
  onClear: (rw: RolledWait, messageId?: string) => void, linkOpts?: AgentLinkOptions, actOpts?: WaitPillActionOptions,
): boolean {
  if (!prev.size && !next.size) return false;
  let c = false;
  const visit = (id: string, list: readonly RolledWait[] | null): void => {
    const art = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${id.replace(/["\\]/g, '\\$&')}"]`);
    if (art && applyEntryWaiting(art, list, onClear, linkOpts, actOpts, id)) c = true;
  };
  for (const [id, list] of next) visit(id, list);
  for (const id of prev.keys()) if (!next.has(id)) visit(id, null);
  return c;
}

export interface PaneWaitingOptions {
  readonly doc: Document;
  readonly feed: ParentNode;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'> & { readonly dispatch?: WidgetContext['dispatch'] };
  readonly bus: SwarmSharedBus;
  readonly getSelf: () => string;
  readonly getEdges?: (() => readonly EdgeRecord[]) | undefined;
  readonly client?: ImpClient | undefined;
  readonly getStoreId?: (() => string) | undefined;
  readonly onActivateWait?: WaitPillActionOptions['onActivate'] | undefined;
  readonly getWaitActionLabel?: WaitPillActionOptions['getLabel'] | undefined;
}

interface ProvLike {
  readonly byMessage: ReadonlyMap<string, readonly WaitingWorkRef[]>;
  readonly byThread: ReadonlyMap<string, readonly WaitingWorkRef[]>;
}
interface HistLike { readonly nodes?: readonly NodeRecord[]; }

function makePane(opts: PaneWaitingOptions, linkOpts: AgentLinkOptions | undefined, goalQ: NodeItemsSig, isThread = false) {
  const store = acquireWaitingStore(opts.bus);
  store.configure({ client: opts.client, getStoreId: opts.getStoreId });
  let latest: ReadonlyMap<string, readonly RolledWait[]> = EMPTY_MAP;
  const actOpts: WaitPillActionOptions | undefined = opts.onActivateWait
    ? { onActivate: opts.onActivateWait, getLabel: opts.getWaitActionLabel }
    : undefined;
  const onClear = (rw: RolledWait, mid?: string): void => {
    const sid = opts.getStoreId?.().trim() || opts.ctx.state.sync?.peek().storeId?.trim() || '';
    void store.clearSources(rw.sources, {
      reason: 'cleared', doc: opts.doc, signal: opts.ctx.signal, ...(sid ? { storeId: sid } : {}),
      nav: {
        getNode: (id) => opts.ctx.state.node?.(id).peek(),
        threadId: mid, isThread, dispatch: opts.ctx.dispatch,
        openThread: opts.onActivateWait ? (tid) => opts.onActivateWait!(rw, tid) : undefined,
      },
    });
  };
  return {
    onClear,
    actOpts,
    getNodeKind: (id: string): ActiveWaitNodeKind | undefined => store.state.peek().byNode.get(id)?.kind,
    applyRow: (a: HTMLElement, id: string): boolean => applyEntryWaiting(a, latest.get(id) ?? null, onClear, linkOpts, actOpts, id),
    sync: (next: ReadonlyMap<string, readonly RolledWait[]>): boolean => {
      const prev = latest; latest = next;
      return syncMountedWaiting(opts.feed, prev, next, onClear, linkOpts, actOpts);
    },
    resync: (): boolean => (latest.size ? syncMountedWaiting(opts.feed, latest, latest, onClear, linkOpts, actOpts) : false),
    watch: (msgQ: NodeItemsSig, taskQ: NodeItemsSig): void =>
      store.watch({ doc: opts.doc, ctx: opts.ctx, nodeQueries: [msgQ, taskQ, goalQ], getStoreId: opts.getStoreId }),
    project: (
      messagesById: ReadonlyMap<string, GraphMessage>, taskQ: NodeItemsSig,
      prov: ProvLike, hd: HistLike, liveMsgNodes: readonly NodeRecord[], selfId: string,
      replySummaries?: ReadonlyMap<string, ReplySummary>,
    ): WaitingProjection => {
      const st = store.state.value, workNodes = mergeLists(taskQ.value.items, goalQ.value.items);
      const ww = workNodes.filter((n) => isActiveWorkNode(n)
        && (st.byNode.has(n.id) || st.overrides.has(n.id) || (!st.snapshotLoaded && Boolean(readNodeWaiting(n)?.length))));
      const edges = ww.length ? collectGraphEdges(opts.ctx.state, ww, [], undefined, opts.getEdges) : undefined;
      return projectWaiting({
        messagesById, ...(replySummaries ? { replySummaries } : {}), workNodes, ...(edges ? { edges } : {}),
        derivedByThread: prov.byThread, derivedByMessage: prov.byMessage,
        storeState: st, ...(hd.nodes ? { seededNodes: hd.nodes } : {}), liveMsgNodes, selfId,
      });
    },
  };
}

export function bindFeedWaiting(opts: PaneWaitingOptions, linkOpts: AgentLinkOptions | undefined, goalQ: NodeItemsSig) {
  const pane = makePane(opts, linkOpts, goalQ);
  const ref = projSigOf(opts.bus);
  return {
    applyRow: pane.applyRow, resync: pane.resync,
    byThread: (): ReadonlyMap<string, readonly RolledWait[]> => ref.value?.value.byThread ?? EMPTY_MAP,
    start(
      taskQ: NodeItemsSig, msgQ: NodeItemsSig,
      projection: ReadonlySignal<{ readonly graph: { readonly messagesById: ReadonlyMap<string, GraphMessage>; readonly replySummaries?: ReadonlyMap<string, ReplySummary> }; readonly selfId?: string }>,
      hist: ReadonlySignal<HistLike>, provSig: ReadonlySignal<ProvLike>, onChange: () => void,
      preserveBottom?: (mutate: () => boolean) => boolean,
    ): void {
      pane.watch(msgQ, taskQ);
      const blocked = computed(() => isSwarmAuthBlocked(opts.ctx.state.sync?.value));
      const ws = computed(() => {
        if (blocked.value) return EMPTY_WAITING_PROJECTION;
        const p = projection.value;
        return pane.project(p.graph.messagesById, taskQ, provSig.value, hist.value, msgQ.value.items, p.selfId ?? opts.getSelf(), p.graph.replySummaries);
      });
      ref.value = ws;
      opts.ctx.signal.addEventListener('abort', () => { if (ref.peek() === ws) ref.value = null; }, { once: true });
      effect(() => {
        const next = ws.value.byThread;
        const run = (): boolean => pane.sync(next);
        if (preserveBottom ? preserveBottom(run) : run()) onChange();
      }, { signal: opts.ctx.signal, owner: opts.ctx.owner });
    },
  };
}

const threadWaitHosts = new WeakMap<ParentNode, ReadonlySignal<WaitingProjection>>();

/** Reads the reactive typed waiting projection bound to a `swarm.thread` feed element. */
export const readThreadWaitingProj = (host: ParentNode): WaitingProjection =>
  threadWaitHosts.get(host)?.value ?? EMPTY_WAITING_PROJECTION;
export const readThreadWaiting = (host: ParentNode): ReadonlyMap<string, readonly RolledWait[]> =>
  readThreadWaitingProj(host).byMessage;

export function bindThreadWaiting(
  opts: PaneWaitingOptions, linkOpts: AgentLinkOptions | undefined, goalQ: NodeItemsSig, barEl: HTMLElement,
) {
  const pane = makePane(opts, linkOpts, goalQ, true);
  const projSig = signal<WaitingProjection>(EMPTY_WAITING_PROJECTION);
  threadWaitHosts.set(opts.feed, projSig);
  const slot = mk(opts.doc, 'span', 'swarm-wait-list');
  slot.dataset['part'] = 'thread-waiting';
  slot.hidden = true;
  barEl.appendChild(slot);
  const syncBar = (waits: readonly RolledWait[]): boolean => {
    const has = waits.length > 0;
    let c = reconcile(slot, waits, pane.onClear, linkOpts, pane.actOpts);
    if (slot.hidden === has) { slot.hidden = !has; c = true; }
    setData(barEl, 'hasWaiting', has ? 'true' : '');
    const hide = !has && barEl.dataset['hasProv'] !== 'true';
    if (barEl.hidden !== hide) { barEl.hidden = hide; c = true; }
    return c;
  };
  const clear = (): boolean => {
    if (projSig.peek() !== EMPTY_WAITING_PROJECTION) projSig.value = EMPTY_WAITING_PROJECTION;
    const c = syncBar(EMPTY_ARR);
    return pane.sync(EMPTY_MAP) || c;
  };
  return {
    applyRow: pane.applyRow, resync: pane.resync, clear, getNodeKind: pane.getNodeKind,
    start(
      taskQ: NodeItemsSig,
      viewModel: ReadonlySignal<{
        readonly open: boolean; readonly missing: boolean; readonly hydrating: boolean;
        readonly rootId: string; readonly replies: readonly { readonly id: string }[];
        readonly messagesById: ReadonlyMap<string, GraphMessage>; readonly selfId: string;
      }>,
      source: ReadonlySignal<{ readonly rootNode: NodeRecord | undefined; readonly msgNodes: readonly NodeRecord[] } | null>,
      hist: ReadonlySignal<HistLike>, provSig: ReadonlySignal<ProvLike>,
      preserveBottom: (mutate: () => boolean) => void, onChange: () => void,
    ): void {
      pane.watch(computed(() => ({ items: source.value?.msgNodes ?? EMPTY_ARR })), taskQ);
      effect(() => {
        const vm = viewModel.value, src = source.value;
        if (!vm.open || vm.missing || !src || (vm.hydrating && !src.rootNode)) { if (clear()) onChange(); return; }
        const proj = pane.project(vm.messagesById, taskQ, provSig.value, hist.value, src.msgNodes, vm.selfId);
        if (projSig.peek() !== proj) projSig.value = proj;
        const tw = proj.byThread.get(vm.rootId) ?? EMPTY_ARR, rw = proj.byMessage.get(vm.rootId);
        const same = Boolean(rw && rw.length === tw.length && rw.every((w, i) => w.key === tw[i]?.key));
        const rows = new Map<string, readonly RolledWait[]>();
        if (!same && rw?.length) rows.set(vm.rootId, rw);
        for (const r of vm.replies) { const l = proj.byMessage.get(r.id); if (l?.length) rows.set(r.id, l); }
        let c = false;
        preserveBottom(() => {
          const was = barEl.hidden;
          const bc = syncBar(tw);
          const rc = pane.sync(rows);
          c = bc || rc;
          return (bc && (!was || !barEl.hidden)) || rc;
        });
        if (c) onChange();
      }, { signal: opts.ctx.signal, owner: opts.ctx.owner });
    },
  };
}

registerWaitingBridge({
  track: (bus) => acquireWaitingStore(bus).state.value,
  resolve: (bus, messagesById, selfId, replySummaries, workNodes, track) => {
    const s = acquireWaitingStore(bus).state, st = track ? s.value : s.peek();
    return st.byNode.size || st.overrides.size
      ? projectWaiting({ messagesById, ...(replySummaries ? { replySummaries } : {}), ...(workNodes ? { workNodes } : {}), storeState: st, selfId })
      : EMPTY_WAITING_PROJECTION;
  },
});
