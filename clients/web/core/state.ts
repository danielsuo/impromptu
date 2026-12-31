// Three-stratum (remote | pending | local) domain-free local-first state & causal-DAG outbox (clients/web/SPEC.md).

import { type ReadonlySignal, type Signal, batch, isTracking, signal, untrack } from './reactive.js';
import { type Queue, createQueue } from './queue.js';
import {
  type CommitBadge, type CommitBadgeContext, type CommitBadgeState, type CommitBadgeTone,
  DEFAULT_ATTEMPT_TIMEOUT_MS, MAX_L1_CACHE_BYTES, type OpBag, collectParkedOpIds, resolveCommitBadge, runTimed, stateOps as SO,
} from './state_ops.js';
import {
  CANONICAL_WRITE_EDGE_KINDS, type CachedBlobRecord, type CanonicalWriteEdgeKind,
  type CommitErrorKind, type CommitOp, type EdgeRecord, type EntityKey, type Handle,
  type JsonObject, type JsonValue, type MergePolicy, type NodeRecord, type OutboxAction,
  type OutboxEntry, type OutboxEntryExt, type PendingStatus, type Precondition, type PutEdgeOp,
  type SaveOutboxOptions, type SqlScalar, type TableRowRecord, createLeaderLock,
  isCanonicalWriteEdgeKind, putEdge, putRepliesToEdge,
} from './idb.js';

export { CANONICAL_WRITE_EDGE_KINDS, DEFAULT_ATTEMPT_TIMEOUT_MS, MAX_L1_CACHE_BYTES, collectParkedOpIds, isCanonicalWriteEdgeKind, putEdge, putRepliesToEdge, resolveCommitBadge };
export type {
  CachedBlobRecord, CanonicalWriteEdgeKind, CommitBadge, CommitBadgeContext, CommitBadgeState, CommitBadgeTone,
  CommitErrorKind, CommitOp, EdgeRecord, EntityKey,
  Handle, JsonObject, JsonValue, MergePolicy, NodeRecord, OutboxAction, OutboxEntry, OutboxEntryExt,
  PendingStatus, Precondition, PutEdgeOp, SaveOutboxOptions, SqlScalar, TableRowRecord,
};
export interface NodeQuerySpec {
  readonly kind: 'nodes'; readonly owner?: string; readonly tags?: readonly string[];
  readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly omitBody?: readonly string[];
  readonly orderBy?: { readonly field: 'updated_at' | 'id' | `body.${string}`; readonly dir: 'asc' | 'desc' };
  readonly limit?: number; readonly cursor?: string;
}
export type TableFilter =
  | { readonly op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte' | 'like'; readonly col: string; readonly val: SqlScalar }
  | { readonly op: 'in'; readonly col: string; readonly vals: readonly SqlScalar[] }
  | { readonly op: 'is_null' | 'is_not_null'; readonly col: string };
export interface TableQuerySpec {
  readonly kind: 'table'; readonly table: string; readonly filters?: readonly TableFilter[];
  readonly orderBy?: readonly { readonly col: string; readonly dir: 'asc' | 'desc' }[];
  readonly limit?: number; readonly cursor?: string;
}
export type QuerySpec = NodeQuerySpec | TableQuerySpec;
export type QueryCompleteness = 'loading' | 'partial-cache' | 'stale-offline' | 'complete';
export interface QueryResult<T> {
  readonly items: readonly T[]; readonly completeness: QueryCompleteness;
  readonly totalKnown: number; readonly totalExact: number | null;
  readonly hasMore: boolean; readonly asOfSeq: number; readonly nextCursor: string | null;
  readonly loadMore: () => Promise<void>;
}
export type OpStatusKind = 'pending' | 'committed' | 'rejected' | 'unknown';
export type SyncPhase = 'hydrating' | 'live' | 'reconnecting' | 'offline';
export interface SyncStatus {
  readonly storeId: string; readonly phase: SyncPhase; readonly lastSeq: number;
  readonly pendingCount: number; readonly conflictCount: number; readonly unknownCount: number;
  readonly uiUpdateAvailable: string | null; readonly authRequired?: boolean; readonly lastSyncedAt?: number | null;
  readonly failedCount?: number; readonly visiblePendingCount?: number; readonly visibleQueuedCount?: number; readonly storageDegraded?: boolean;
  readonly storeEpoch?: number;
}
export interface PluginSyncStatus extends Omit<SyncStatus, 'lastSeq'> {
  readonly storeEpoch?: number; readonly lastSeq?: undefined;
}
export type SyncDeltaOp =
  | { readonly kind: 'put_node'; readonly node: NodeRecord }
  | { readonly kind: 'patch_node'; readonly id: string; readonly patch: JsonObject; readonly version: number; readonly updated_at: number }
  | { readonly kind: 'delete_node'; readonly id: string; readonly tags?: readonly string[]; readonly version?: number }
  | { readonly kind: 'set_tags'; readonly id: string; readonly tags: readonly string[]; readonly delta?: readonly string[]; readonly version: number; readonly updated_at: number; readonly owner?: string; readonly bodyOmitted?: boolean }
  | { readonly kind: 'put_edge'; readonly edge: EdgeRecord }
  | { readonly kind: 'delete_edge'; readonly src: string; readonly dst: Handle; readonly edgeKind?: string }
  | { readonly kind: 'table_put'; readonly row: TableRowRecord }
  | { readonly kind: 'table_patch'; readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number }
  | { readonly kind: 'table_delete'; readonly table: string; readonly pk: string | number }
  | { readonly kind: 'emit_event'; readonly eventKind: string; readonly target: string; readonly payload?: JsonObject };
export type ResyncReason = 'store_changed' | 'schema_changed' | 'cursor_ahead' | 'gap_exceeded';
export type InboundSyncEvent =
  | { readonly kind: 'hello'; readonly storeId: string; readonly storeUid?: string; readonly headSeq: number; readonly eventsFloorSeq?: number; readonly revEpoch?: string; readonly maxGap?: number; readonly lastTxSeq?: number; readonly schemaVersion?: number; readonly bootId?: string; readonly uiVersion?: string }
  | { readonly kind: 'delta'; readonly storeId?: string; readonly txSeq: number; readonly lastSeq: number; readonly ops: readonly SyncDeltaOp[]; readonly echoedOpIds?: readonly string[] }
  | { readonly kind: 'resync'; readonly storeId?: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly revEpoch?: string; readonly lastTxSeq?: number; readonly schemaVersion?: number }
  | { readonly kind: 'status'; readonly state: 'live' | 'reconnecting' | 'offline' | 'auth_required'; readonly silent?: boolean };
export type TransportReadQuery = QuerySpec | { readonly kind: 'node'; readonly id: string } | { readonly kind: 'edges'; readonly nodeId: string; readonly dir: 'out' | 'in' } | { readonly kind: 'tag_counts'; readonly prefix?: string };
export type TransportReadResult =
  | { readonly kind: 'nodes'; readonly items: readonly NodeRecord[]; readonly totalExact: number | null; readonly hasMore: boolean; readonly nextCursor: string | null; readonly asOfSeq: number }
  | { readonly kind: 'table'; readonly items: readonly TableRowRecord[]; readonly totalExact: number | null; readonly hasMore: boolean; readonly nextCursor: string | null; readonly asOfSeq: number }
  | { readonly kind: 'node'; readonly node: NodeRecord | null; readonly asOfSeq: number }
  | { readonly kind: 'edges'; readonly edges: readonly EdgeRecord[]; readonly asOfSeq: number }
  | { readonly kind: 'tag_counts'; readonly counts: Readonly<Record<string, number>>; readonly asOfSeq: number };
export type TransportCommitResult =
  | { readonly ok: true; readonly headSeq: number; readonly clientOpId?: string; readonly deduped?: boolean; readonly deduplicated?: boolean; readonly outcomeTruncated?: boolean }
  | { readonly ok: false; readonly kind: CommitErrorKind | 'network' | 'auth_required' | 'unknown'; readonly code?: string; readonly message: string; readonly sent?: boolean; readonly retryAfterMs?: number; readonly serverVersion?: number; readonly serverNode?: NodeRecord | null; readonly serverRow?: TableRowRecord | null };
export interface OpProbeResult {
  readonly status: OpStatusKind | 'not_found'; readonly committed?: boolean; readonly code?: string;
  readonly seq?: number; readonly headSeq?: number; readonly outcome?: JsonValue; readonly error?: string;
}
export interface SyncCursor { readonly storeId: string; readonly storeUid: string | null; readonly schemaVersion?: number | null; readonly sinceSeq: number; readonly shouldHydrate?: (hint: { readonly storeId: string; readonly id?: string; readonly tags?: readonly string[]; readonly owner?: string; readonly table?: string; readonly pk?: string | number; readonly seq?: number }) => boolean; }
export interface SyncTransport {
  connect(cursor: SyncCursor, onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void;
  read(storeId: string, query: TransportReadQuery, signal: AbortSignal): Promise<TransportReadResult>;
  commit(req: { readonly storeId: string; readonly clientOpId: string; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[] }, signal: AbortSignal): Promise<TransportCommitResult>;
  probeOp?(storeId: string, clientOpId: string, signal: AbortSignal): Promise<OpProbeResult>;
}
export interface PersistedMeta {
  readonly storeId: string; readonly storeUid?: string | null; readonly schemaVersion: number;
  readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; readonly lastSyncedAt?: number | null;
  readonly truncated?: boolean; readonly completeScopes?: readonly string[];
}
export interface PersistedCacheDump {
  readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[];
  readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>;
  readonly fromBootSnapshot?: boolean;
}
export interface StateStorage {
  readonly degraded?: boolean; readonly inc?: boolean; readonly dirty?: boolean;
  load(viewId?: string): Promise<PersistedCacheDump>;
  loadOutbox?(): Promise<readonly OutboxEntry[]>;
  getBlob?(id: string): Promise<CachedBlobRecord | null>;
  saveCheckpoint(cp: { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[]; readonly incremental?: boolean; readonly deletedKeys?: Iterable<string> }): Promise<void>;
  saveOutbox(entries: readonly OutboxEntry[], opts?: SaveOutboxOptions): Promise<void>;
  saveLocal(key: string, value: JsonValue | undefined): Promise<void>;
  clearRemoteCache(includeBlobs?: boolean): Promise<void>;
  purge(): Promise<void>;
  close(): void;
}
export interface LockProvider {
  withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<T>;
  tryLock?<T>(name: string, timeoutMs: number, fn: () => Promise<T>, signal?: AbortSignal): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }>;
}
export interface TabChannel { onmessage: ((ev: { readonly data: unknown }) => void) | null; postMessage(msg: unknown): void; close(): void; }
export interface UrlAdapter { read(key: string): string | null; write(key: string, value: string | null): void; subscribe?(cb: () => void): () => void; }
export type ConflictChoice = 'keep-mine' | 'take-server' | { readonly merged: readonly CommitOp[]; readonly payload?: JsonObject };
export interface OutboxActionContext {
  readonly storeId: string; readonly signal: AbortSignal;
  getBlob(id: string): Promise<CachedBlobRecord | null>;
  resolveId(id: string): string;
}
export type OutboxActionExecutor = (entry: OutboxEntry, ctx: OutboxActionContext) => Promise<TransportCommitResult>;
export interface MutateInput {
  readonly clientOpId?: string; readonly door: 'two-way' | 'one-way';
  readonly dependsOn?: readonly string[]; readonly preconditions?: readonly Precondition[]; readonly ops: readonly CommitOp[];
  readonly action?: OutboxAction; readonly blobRefs?: readonly string[]; readonly mergePolicy?: MergePolicy;
  readonly coalesceKey?: string; readonly quiet?: boolean; readonly label?: string;
}
export interface EditQueuedPatch {
  readonly ops?: readonly CommitOp[]; readonly payload?: JsonObject; readonly blobRefs?: readonly string[];
  readonly label?: string; readonly dependsOn?: readonly string[]; readonly preconditions?: readonly Precondition[];
}
export type EditQueuedResult =
  | { readonly ok: true; readonly entry: OutboxEntry }
  | { readonly ok: false; readonly reason: 'already_sending' | 'not_found' };
export interface CancelQueuedOptions { readonly cascade?: boolean; readonly force?: boolean; }
export type CancelQueuedResult =
  | { readonly ok: true; readonly cancelled: readonly OutboxEntry[] }
  | { readonly ok: false; readonly reason: 'already_sending' | 'not_found' | 'has_dependents'; readonly dependents?: readonly string[] };
export interface UiState {
  readonly sync: ReadonlySignal<SyncStatus>;
  node(id: string): ReadonlySignal<NodeRecord | undefined>;
  nodeField<T extends JsonValue = JsonValue>(id: string, field: string): ReadonlySignal<T | undefined>;
  row(table: string, pk: string | number): ReadonlySignal<TableRowRecord | undefined>;
  rowField<T extends SqlScalar = SqlScalar>(table: string, pk: string | number, col: string): ReadonlySignal<T | undefined>;
  edges(nodeId: string, dir?: 'out' | 'in', kind?: string): ReadonlySignal<readonly EdgeRecord[]>;
  query(spec: NodeQuerySpec, opts: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<NodeRecord>>;
  queryTable(spec: TableQuerySpec, opts: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<TableRowRecord>>;
  mutate(tx: MutateInput): Promise<OutboxEntry>;
  enqueue?(tx: MutateInput): Promise<OutboxEntry>;
  resolveConflict(clientOpId: string, choice: ConflictChoice): Promise<void>;
  dismissOp(clientOpId: string): void;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T>;
  clearLocalPrefix?(scope: 'transient' | 'persisted', prefix: string, exact?: boolean): number;
}
export interface StateController extends UiState {
  readonly ready: Promise<void>;
  readonly cacheBytes?: number;
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  editQueued(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  registerActionExecutor(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
  setActionsSettled(settled?: boolean): void;
  retryNow(): void;
  checkUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  resumeAuth(): void;
  flushCheckpoint(): Promise<void>;
  purgeAll(): Promise<void>;
  dispose(): void;
}
export interface StateOptions {
  readonly transport: SyncTransport; readonly storeId?: string; readonly instanceId?: string; readonly principalHash?: string;
  readonly schemaVersion?: number; readonly currentUiVersion?: string; readonly queue?: Queue; readonly storage?: StateStorage | null;
  readonly locks?: LockProvider; readonly channelFactory?: ((name: string) => TabChannel | null) | null;
  readonly url?: UrlAdapter | null; readonly maxRecords?: number; readonly maxBytes?: number; readonly retryBaseMs?: number;
  readonly reconnectMaskMs?: number; readonly gapHoldMs?: number; readonly checkpointDebounceMs?: number; readonly attemptTimeoutMs?: number;
  readonly actionExecutors?: Readonly<Record<string, OutboxActionExecutor>>; readonly actionsSettled?: boolean;
  readonly onPurge?: () => void | Promise<void>; readonly now?: () => number; readonly random?: () => number;
  readonly viewId?: string;
}
export type StateErrorCode = 'E_OFFLINE_ONE_WAY' | 'E_INVALID_OP' | 'E_CYCLE_DEP' | 'E_OUTBOX_FULL' | 'E_AUTH_REQUIRED' | 'E_DISPOSED';
export class StateError extends Error {
  readonly code!: StateErrorCode;
  constructor(e: StateErrorCode) { super(e); this.code = e; }
}

type Entity = NodeRecord | TableRowRecord;
type Slot = {
  e: OutboxEntry; rb: number; na: number; pa: number; pw: number; cp?: OutboxEntry | null; own?: boolean | undefined;
  ws: Array<[(entry: OutboxEntry) => void, (err: unknown) => void]>;
};
type TabMsg = {
  tab: string; id?: string; entry?: OutboxEntry | null; final?: OutboxEntry; na?: number;
  to?: string | undefined; key?: string; val?: JsonValue | undefined; purge?: true;
};
type LiveQuery = {
  sc: string; qk: string; sp: QuerySpec; wt?: Set<string> | undefined; it: Entity[];
  ld?: boolean; hm?: boolean; cur: string | null; tot: number | null;
  ok(v: Entity): boolean; pb(): void; load(cursor?: string): Promise<void>;
};
type DeltaEv = Extract<InboundSyncEvent, { kind: 'delta' }>;
type Timer = ReturnType<typeof setTimeout>;

const { RK, isO, isS, eq, fOf, kOf, sOf, oOf, mkPut, mp, step, stepAt, tOk, badB, buB, mintUuidV7, normalizeTags, sqlLike } = SO,
  U = undefined, N = null, G = globalThis, O = Object, K = O.keys, H = O.hasOwn, SC = structuredClone, mx = Math.max, mn = Math.min,
  safe = <T>(e?: Promise<T> | void) => Promise.resolve(e).catch(() => U),
  clr = (e?: Timer) => (clearTimeout(e), U),
  die = (e: StateErrorCode): never => { throw new StateError(e); },
  isP = (e: OutboxEntry) => RK[e.status] === 1 || RK[e.status] === 2,
  mkS = (e: OutboxEntry, own?: boolean): Slot => ({ e, rb: 0, na: 0, pa: 0, pw: 0, own, ws: [] });
export { mintUuidV7, normalizeTags, sqlLike };
export const applyMergePatch = (t: JsonValue, p: JsonValue): JsonValue => mp(t, p)!;

export function createState(cfg: StateOptions): StateController {
  let { transport: f, storeId: s = 'default', storage: o, now: d = Date.now } = cfg,
    ec: UrlAdapter | null = cfg.url !== U ? cfg.url : SO.mkUrl(),
    ep = cfg.queue ?? createQueue(), y = mintUuidV7(d()), ts = new AbortController(), c = ts.signal,
    e: Slot[] = [], a = new Set<LiveQuery>(),
    en = SO.mkIdx(), u = en.map, em = new Map<EntityKey, Entity>(), x = new Map<string, EdgeRecord>(), er = new Map<EntityKey, number>(),
    h = new Map<string, string>(), eb = new Map<string, [Signal<JsonValue>, JsonValue]>(),
    m = new Map<string, { g: string; s: Signal<unknown>; r(): unknown }>(),
    ef: DeltaEv[] = [], el = new Map<string, number>(), l = new Set<string>(),
    ta = signal<readonly OutboxEntry[]>([]), to = signal<SyncStatus>(N!, { equals: eq }), sep = 0,
    ew = [cfg.instanceId?.trim() || 'default', cfg.principalHash?.trim() || 'anon', s].map(encodeURIComponent).join(':'),
    ej: LockProvider = cfg.locks ?? createLeaderLock({ tabId: y }),
    es = ((e) => cfg.channelFactory === U ? G.BroadcastChannel && new BroadcastChannel(e) : cfg.channelFactory?.(e))('imp-state-v2:' + ew),
    eg = new Map<string, OutboxActionExecutor>(O.entries(cfg.actionExecutors ?? {})), te = !!cfg.actionsSettled,
    k: Record<string, JsonValue> = O.create(N), p: string | null = N, ti: string | null = N, ea: number | null = N,
    z = cfg.schemaVersion ?? 1, n = 0, r = 0, w = -1, t = 0, ev = 0,
    ed = !1, b = !1, q = !1, tt = !1, eh = 0, tn = !1, ey = !1, ek = !1,
    i: SyncPhase | 'auth_required' = 'hydrating', tr: SyncPhase = i,
    g: Timer | undefined, j: Timer | undefined, eu: Timer | undefined, v: Promise<void> | undefined, eo: Promise<void> | undefined,
    ex: AbortController | undefined, ee: Slot | undefined, et: Set<string | LiveQuery> | undefined,

    post = (e: TabMsg) => { try { es?.postMessage(e); } catch {} },
    okN = (e = n) => !t && e === n, ldQ = () => { for (let e of a) e.ld || e.load(); }, clrB = () => { for (let t of e) t.na = t.pa = 0; },
    wM = (e?: string, t?: string) => [...m.values()].some((n) => n.g === e || n.g === t),
    wN = (e?: readonly string[], t?: string) => [...a].some((n) => { let s = n.sp as NodeQuerySpec; return n.sc === '*' && !(t && s.owner && s.owner !== t) && (!e || tOk(s, normalizeTags(e))); }),
    iK = (e?: string, t?: unknown) => { let n = +t!; return e != N && '' + n === t && Number.isSafeInteger(n) ? `row:${e}:${n}` as EntityKey : U; },
    live = () => !t && b && !v && i === 'live',
    can = (e = ''): string => { for (let t = 0; t <= h.size && h.has(e); t++) e = h.get(e)!; return e; },
    fSl = (t?: string) => t ? e.find((e) => e.e.clientOpId === can(t)) : U,
    eSl = (e?: string) => t ? die('E_DISPOSED') : fSl(e),
    atSl = (s: number, r: Slot, a: string, o = 2) => okN(s) && r.e.clientOpId === a && RK[r.e.status] === o && e.includes(r),
    wSl = (n: Slot, r?: boolean) => new Promise<OutboxEntry>((e, t) => { n.ws.push([e, t]); if (r) kick(); }),
    uns = (e: Slot) => e !== ee && e.e.status === 'queued' && !e.e.attempts && !e.e.needsProbe,
    fresh = (e: OutboxEntry) => d() - (e.lastAttemptAt ?? e.createdAt) < 5184e5,
    fL = (n: (e: OutboxEntry) => boolean) => { for (let t = e.length - 1; t >= 0; t--) if (n(e[t]!.e)) return t; return -1; },
    bk = (t: number, e?: number) => d() + (e != N ? mn(3e5, mx(0, e)) : ((cfg.random ?? Math.random)() * mn(3e4, (cfg.retryBaseMs ?? 250) * 2 ** mn(10, t))) | 0),
    rUrl = (n: string, t: JsonValue): JsonValue => {
      let e = ec?.read(n);
      try { return e == N || isS(t) ? (e ?? t) : (JSON.parse(e) as JsonValue); } catch { return t ?? e!; }
    },
    pub = (t?: boolean) => {
      if (t) ta.value = e.map((e) => e.e);
      to.value = { storeId: s, phase: tr, lastSeq: r, ...SO.counts(e), uiUpdateAvailable: ti, authRequired: i === 'auth_required', lastSyncedAt: ea, storageDegraded: ek || !!o?.degraded, ...(sep && { storeEpoch: sep }) };
    },
    flV = (e?: Set<string | LiveQuery> | null) => {
      if (e !== N) for (let t of m.values()) if (!e || e.has(t.g)) t.s.value = t.r();
      for (let t of a) if (!e || e.has(t)) t.pb();
    },
    setP = (e: SyncPhase | 'auth_required', s?: boolean) => {
      let n = e === 'reconnecting' && s, r = n && i === 'live' ? cfg.reconnectMaskMs ?? 2e3 : 0;
      i = e; e !== 'live' && (w = -1);
      r > 0 ? g = setTimeout(() => (g = U, i === e && !t && setP(e)), r) : (!n || !g) && (g = clr(g), tr = e === 'auth_required' ? 'offline' : e);
      pub(); flV(N);
    },
    dRk = (t: readonly string[], a: string, n = new Map([[a, 9]])): number => {
      let s = 0;
      for (let e of t) {
        let t = n.get(e = can(e)), r = t === U && fSl(e);
        r && (n.set(e, 9), n.set(e, t = mx(RK[r.e.status], dRk(r.e.dependsOn, a, n))));
        t && (s = mx(s, t));
      }
      return s;
    },
    ovl = (a: (at: number, tg: string, p: OpBag, k?: EntityKey, x?: unknown) => void, n?: Slot) => {
      for (let t of e) {
        if (t === n) break;
        let e = t.e, s = RK[e.status];
        if (e.door !== 'one-way' && s < 3 && (s || r < e.ackSeq!) && dRk(e.dependsOn, e.clientOpId) < 3) for (let s of e.ops) a(e.createdAt, ...oOf(s));
      }
    },
    eAt = (t: EntityKey, n?: Slot, e = u.get(t)) => (ovl((n, r, s, a) => { a === t && (e = stepAt(e, r, s, n)); }, n), e),
    wHit = (t: LiveQuery) => !t.sp.cursor && l.has(t.qk) && (t.sp.limit == N || (!e.length && t.it.length < t.sp.limit)) && (!q && (t.ld = !0, t.hm = !1, t.cur = t.tot = N), t.pb(), !0),
    mE = (t: string, e: Handle) => { for (let n of [t, e, e.replace(/^node:/, '')]) et?.add('e:' + n); },
    pE = (e: EdgeRecord) => (x.set(SO.ek(e), e), mE(e.src, e.dst)),
    rmE = (e: string, t?: Handle, n?: string) => SO.rmE(x, e, t, n, mE),
    mK = (t: string, n?: string[], i?: boolean, r?: Entity, s?: Entity) => {
      if (!et) return; if (m.size) et.add(t); let o = sOf(t);
      for (let t of a) if (t.sc === o && (e.length || !(r || s) || (r && t.ok(r)) || (s && t.ok(s)))) {
        if (!n && tn) t.tot = N;
        if (!n || (i && t.wt ? n.some((e) => t.wt!.has(e)) : n.length)) et.add(t);
      }
    },
    dE = (e: EntityKey, t = u.get(e)) => { if (t) { em.set(e, t); en.put(e); mK(e, U, U, t); } },
    mOps = (t: readonly CommitOp[]) => {
      for (let a of t) {
        let [r, t, n, s] = oOf(a);
        if (s) mK(n!, K(s), r === 'TablePatch');
        else if (t.src != N) mE(t.src, t.dst!);
        else if (n) {
          mK(n);
          if (r === 'DeleteNode' && t.id) {
            et?.add('e:' + t.id); let n = (e: OpBag) => { if (e.src === t.id || e.dst === 'node:' + t.id) mE(e.src!, e.dst!); };
            x.forEach(n); for (let t of e) for (let e of t.e.ops) n(oOf(e)[1]);
          }
        }
      }
    },
    wD = (e: () => void, n = !1) => {
      if (et) return e(); let t = et = new Set(); tn = n;
      try { batch(() => (e(), flV(t))); } finally { et = U; tn = !1; }
    },
    ret = (e?: OutboxEntry | null) => e && !RK[e.status] && (e.door === 'one-way' || r >= e.ackSeq!) ? N : e ?? N,
    lOb = () => !!o?.loadOutbox && !o.degraded,
    sOb = (a: readonly string[], n?: readonly string[], r?: readonly [string, string]): Promise<void> =>
      !b || t || !o ? safe() : eo = Promise.resolve(o.saveOutbox(e.map((e) => e.e), { touch: a, ...(n?.length && { promoteBlobs: n }), ...(r && { rename: r }) })).catch((e) => { !t && (ek = !0, pub()); throw e; }),
    apSl = (t: Slot, r: OutboxEntry | null, a = t.e, s?: string, o?: boolean) => {
      let { ops: c, clientOpId: n } = t.e; ev++;
      wD(() => {
        if (r) t.e = r; else { e = e.filter((e) => e !== t); t.e = a; }
        if (s && s !== n) { h.set(n, s); for (let t of e) if (t.e.dependsOn.includes(n)) t.e = { ...t.e, dependsOn: t.e.dependsOn.map((e) => e === n ? s : e) }; }
        pub(!0); mOps(c); if (r) mOps(r.ops); for (let t of e) if (t.e.dependsOn.length) mOps(t.e.ops);
      });
      if (o) for (let [e] of t.ws.splice(0)) e(r ?? a);
      return n;
    },
    pSl = async (r: Slot, i: OutboxEntry | null, p?: boolean, l = r.e, s?: string, c = !0, m?: readonly string[]) => {
      let u = n, a = apSl(r, i, l, s, p), o = s && s !== a ? [a, s] as const : U;
      await (c || !lOb() ? safe(sOb(o ?? [a], m, o)) : U);
      if (c && o) await recOb(u);
      if (c && !t && (!o || (e.includes(r) && r.e.clientOpId === s))) post({ tab: y, id: a, entry: i, final: l, to: s, ...(i && r.na > d() && { na: r.na }) });
    },
    uSl = (t: Slot, r: Partial<OutboxEntry>, n?: boolean, s?: readonly string[]) => { let e: OutboxEntry = { ...t.e, ...r }; return pSl(t, n ? ret(e) : e, n, e, U, !0, s); },
    aSl = (e: Slot, s = e.e.ackSeq ?? r) => uSl(e, { status: 'acked', ackSeq: s }, !0, buB(e.e)),
    xSl = (n: Slot, t: CommitErrorKind, s: string = t, e?: OutboxEntry['conflict']) =>
      uSl(n, { status: e ? 'conflict' : 'failed', ...(e && { conflict: e }), error: { kind: t, message: s } }, !0),
    qSl = async (t: Slot, r: Partial<OutboxEntry>, s?: boolean) => {
      let { ackSeq: _a, conflict: _c, error: _e, needsProbe: _p, lastAttemptAt: _l, ...o } = t.e, n = mintUuidV7(d());
      t.na = t.pa = 0; await pSl(t, { ...o, status: 'queued', attempts: 0, ...r, clientOpId: n }, !1, t.e, n);
      return s && e.includes(t) && isP(t.e) && live() && !dRk(t.e.dependsOn, n) ? wSl(t, !0) : t.e;
    },
    pEnt = (r: Entity, o?: boolean, i?: number) => {
      let n = kOf(r as OpBag)!, e = u.get(n);
      if ((i && i < er.get(n)!) || e?.version! > r.version!) return;
      if ((r as NodeRecord).deleted) return dE(n);
      let t = SO.clE(r), s = fOf(e), a = fOf(t)!;
      en.put(n, t);
      mK(n, s && (!('body' in r) || ((e as NodeRecord).owner === (t as NodeRecord).owner && eq((e as NodeRecord).tags, (t as NodeRecord).tags)))
        ? o ? K(a).filter((e) => !eq(s[e], a[e])) : eq(e, t) ? [] : [''] : U, o, e, t);
    },
    mb = cfg.maxBytes ?? MAX_L1_CACHE_BYTES,
    evict = () => { if (SO.evict(cfg.maxRecords ?? 1e4, e, en, em, er, m.values(), a, mb)) w = -1, l.clear(); },
    fCp = async () => {
      eu = clr(eu); if ((!ed && !o?.dirty) || !o || !b || q || t) return;
      let c = n, e = ed = !1, a: NodeRecord[] = [], i: TableRowRecord[] = [];
      for (let e of u.values()) (('body' in e ? a : i) as Entity[]).push(e);
      await safe(o.saveCheckpoint({ meta: { storeId: s, storeUid: p, schemaVersion: z, lastSeq: r, lastTxSeq: ei.lastTxSeq, updatedAt: d(), lastSyncedAt: ea, ...(!el.size && l.size && { completeScopes: [...l] }) }, nodes: a, rows: i, edges: [...x.values()] }).then(() => e = !0));
      if (okN(c)) { ed ||= !e || !!o.dirty; pub(); }
    },
    armCp = () => { if (o && b && !t) ed = !0, eu ??= setTimeout(() => (eu = U, ep.schedule('P2', fCp, { key: 'cp:' + s })), cfg.checkpointDebounceMs ?? 1e3); },
    retire = (s?: readonly string[]) => {
      let n = 0;
      for (let t of [...e]) { let e = RK[t.e.status]; if ((!e && r >= t.e.ackSeq!) || (s?.includes(t.e.clientOpId) && (!e || e === 4 || (e === 2 && t !== ee) || (e === 1 && t.e.needsProbe)))) n = 1, aSl(t); }
      return n;
    },
    aRd = (e: TransportReadResult, t?: LiveQuery, n?: boolean) => {
      ea = d(); armCp();
      if ('items' in e) {
        let om = t?.sp.kind === 'nodes' ? t.sp.omitBody : U;
        for (let r of e.items) pEnt(om?.length ? SO.keepOmit(u.get(kOf(r as OpBag)!), r, om) : r, !1, e.asOfSeq);
        if (t) { t.ld = !0; t.hm = e.hasMore; t.cur = e.nextCursor; if (!n || e.totalExact != N) t.tot = e.totalExact; if (!n && !t.sp.cursor) l[e.hasMore ? 'delete' : 'add'](t.qk); }
      } else if ('node' in e) e.node && pEnt(e.node, !1, e.asOfSeq);
      else if ('edges' in e) for (let t of e.edges) pE(t);
      if (en.bytes > mb) evict();
    },
    runH = (e: string, s: number, a: () => Promise<unknown>) => { let r = el.get(e); el.set(e, r ? 2 : 1); r || a().finally(() => { let r = el.get(e)! > 1; el.delete(e); if (r && okN(s)) runH(e, s, a); }); },
    pushD = (e: DeltaEv) => ei.push({ ...e, payload: e }),
    ei = ep.createIngestor<DeltaEv>({
      maxHoldMs: cfg.gapHoldMs ?? 500, onGap: () => void resync('gap_exceeded'),
      onApply: ({ payload: b }) => !t && wD(() => {
        for (let d of b.ops) {
          let e = d as OpBag & { node?: NodeRecord; row?: TableRowRecord; edge?: EdgeRecord; updated_at?: number; version?: number; owner?: string; bodyOmitted?: boolean; eventKind?: string; payload?: JsonObject },
            q = e.bodyOmitted || (/^table\.(put|patch)$/.test(e.eventKind!) && isO(e.payload) && !!(e = e.payload as typeof e)),
            o = e.table, g = kOf(e), i = u.has(g!) ? U : iK(o, e.pk), r = i && u.has(i) ? i : g,
            v = !q && (e.node ?? e.row ?? (r && step(u.get(r), d.kind, r === i ? { ...e, pk: +e.pk! } : e, e.updated_at ?? 0, e.version)));
          if (v) pEnt(v, d.kind === 'table_patch');
          else if (e.edge) pE(e.edge);
          else if (d.kind === 'delete_edge') rmE(e.src!, e.dst, e.edgeKind);
          else if (r && d.kind.includes('delete')) [r, i].forEach((e) => e && er.set(e, mx(er.get(e) ?? 0, b.lastSeq))), dE(r), e.id && rmE(e.id);
          else if (r) {
            let d = n, m = wM(r, i), h = (e: TransportReadQuery) => safe(f.read(s, e, c)).then((e) => okN(d) && (e ? wD(() => aRd(e), !0) : l.clear()));
            if (e.id) m || wN(e.tags, e.owner) ? runH(r, d, () => h({ kind: 'node', id: e.id! })) : (l.clear(), q && dE(r));
            else if (o != N) {
              let i = !q && K(e.fields ?? {}), t = [...a].filter((e) => e.sc === o && (!i || !e.wt || i.some((t) => e.wt!.has(t))));
              m || l.clear(); m || t.length ? runH('r:' + o, d, () => m ? h({ kind: 'table', table: o }) : Promise.all(t.map((e) => e.load()))) : q && dE(r);
            }
          }
        }
        r = mx(r, b.lastSeq); ea = d(); retire(b.echoedOpIds) ? kick() : pub();
        en.bytes > mb ? evict() : ep.schedule('P2', evict, { key: 'ev:' + s }); armCp();
      }, !0),
    }),
    rt = <T>(e: (g: AbortSignal) => Promise<T>) => runTimed(c, cfg.attemptTimeoutMs ?? DEFAULT_ATTEMPT_TIMEOUT_MS, e),
    apP = (n: Slot, e: OpProbeResult) => { if (e.committed || e.status === 'committed') return aSl(n, e.seq ?? e.headSeq); if (e.status !== 'rejected') return; let [r, t] = SO.rej(e); return xSl(n, t ? 'precondition' : 'backend', r, t); },
    probe = async (e?: Slot, a = n) => {
      if (!e) return;
      let t = e.e.clientOpId, n = atSl(a, e, t, 4) && f.probeOp && await safe(rt((g) => f.probeOp!(s, t, g)));
      if (!n || !atSl(a, e, t, 4)) return;
      let r = apP(e, n);
      if (r) await r;
      else if (n.status === 'not_found' && e.e.door !== 'one-way' && fresh(e.e)) { e.na = e.pa = 0; await uSl(e, { status: 'queued', needsProbe: !1 }); kick(); }
    },
    resume = (r = n, t?: boolean) => { t && clrB(); e.forEach((t) => probe(t, r)); kick(lOb()); },
    resync = (d: ResyncReason, ed?: string, ee = 0, k?: number, y?: boolean, et?: number | null) => {
      const b = n;
      const ng = d !== 'gap_exceeded';
      if (ng) ef.length = 0;
      let j: Promise<void> = (v ?? safe()).then(async () => {
        if (!okN(b)) return;
        let h = d === 'store_changed', es = [...a], ea = et != N && et !== z;
        if (h) for (let t of [...e]) if (RK[t.e.status] < 3) await xSl(t, 'precondition', d, { serverVersion: 0, serverFields: {}, reason: d });
        if (!okN(b)) return;
        let u = await safe(Promise.all(SO.rsyReqs<TransportReadQuery>(es, m.values()).map((e) => f.read(s, e, c))));
        if ((h || (d === 'schema_changed' && u)) && okN(b)) await safe(o?.clearRemoteCache(h));
        if (!okN(b)) return;
        if (ey = !u) { w = -1; l.clear(); for (let e of a) { e.ld = !1; e.tot = N; } if (!h) return flV(N); }
        let eu = r, ep = p; q = !1; w = -1;
        batch(() => {
          if (ed) p = ed;
          if (u && ea) z = et!;
          for (const e of [en, x, er, l]) e.clear(); if (ng) sep++;
          r = u ? mx(ng ? 0 : r, ee, u.length && mn(...u.map((e, t) => (aRd(e, es[t]), e.asOfSeq)))) : ee;
          if (y && i !== 'offline' && i !== 'auth_required') { g = clr(g); i = tr = 'live'; }
          retire(); pub(); flV();
        });
        let eo = k ?? r, ec = r === eu && p === ep, el = d[1] === 'c' ? !y && u && ea : (!y || !ec) && !(d[0] === 'c' && ec && r > ee);
        ei.reset(eo);
        if (v === j) for (let e of ef.splice(0)) if (e.txSeq > eo && (k != N || e.txSeq === e.lastSeq)) pushD(e);
        k == N && el && conn(); evict(); armCp(); y && (k != N || !el) && resume(b, !0);
      }).finally(() => {
        if (v === j) { v = U; ef.splice(0).forEach(pushD); if (live()) { ldQ(); kick(lOb()); } }
      });
      return v = j;
    },
    conn = () => {
      ex?.abort();
      if (t || i === 'auth_required') return;
      const g = ex = new AbortController();
      const j = n;
      let y = -1;
      let k = '';
      let yp = p;
      let yz = z;
      const m0 = r;
      f.connect({
        storeId: s, storeUid: p, sinceSeq: r, schemaVersion: z,
        shouldHydrate: (e) => wM(kOf(e)!, iK(e.table, e.pk)) || (e.id ? wN(e.tags, e.owner) : [...a].some((t) => t.sc === e.table)),
      }, (e): void => {
        if (!okN(j) || g.signal.aborted) return;
        if (e.kind === 'status') return setP(e.state, e.silent !== !1), void (e.state === 'live' ? resume(j) : y = -1);
        if (e.storeId && e.storeId !== s) return;
        if (e.kind === 'delta') return void (e.lastSeq > y && (y = -1), v ? ef.push(e) : pushD(e));
        const u0 = e.kind === 'hello';
        let o = e.headSeq ?? 0, n = e.schemaVersion, x = e.storeUid, d0 = e.lastTxSeq, h = [...a],
          c0 = u0 && !p && !r && !u.size && !h.some((e) => e.ld), q = u0 ? mx(e.eventsFloorSeq ?? 0, o - (e.maxGap ?? o)) : 0;
        if (u0 && e.uiVersion && cfg.currentUiVersion && e.uiVersion !== cfg.currentUiVersion) ti = e.uiVersion;
        const z0 = z;
        const u1 = u0 && !p && !r;
        if (u1) z = cfg.schemaVersion ?? n ?? z;
        const sc = u1 && z !== z0;
        const t = !u0 ? e.reason : p && x && x !== p ? 'store_changed' : (n ?? z) !== z ? 'schema_changed' : r > o ? 'cursor_ahead' : !c0 && r < q ? 'gap_exceeded' : N;
        if (!u0 && y === e.headSeq && (t === k || (t![0] === 'g' && k[0] !== 'c')) && (x || yp) === yp && (n ?? yz) === yz) return void (y = -1);
        if (t) return void (y = u0 ? (k = sc ? 'schema_changed' : t, yp = x || p, yz = n ?? z, o) : -1, resync(t, x, o, d0, u0, n));
        let i = u0 && !ey && !v && r === o, b = i && !c0 && !!l.size, e0 = q > 0 && (c0 || (i && m0 < q && !m.size && h.every((e) => e.ld)));
        p = x || p; y = sc || e0 ? (k = sc ? 'schema_changed' : 'gap_exceeded', yp = p, yz = z, o) : -1; ea = d();
        if ((d0 != N && (c0 || r === o)) || e0) { if (d0 != N || !ei.lastTxSeq) ei.reset(d0 ?? o); r = o; }
        batch(() => { setP('live'); w = b ? o : -1; for (let e of a) e.ld || (b && wHit(e)) || e.load(); });
        if (c0 && m.size) for (let e of SO.rsyReqs<TransportReadQuery>(h, m.values()).slice(h.length)) safe(f.read(s, e, c)).then((e) => e && okN(j) && wD(() => aRd(e), !0));
        armCp(); resume(j, !0);
      }, g.signal);
    },
    prep = (e: readonly CommitOp[], n: boolean, r?: readonly Precondition[], t?: Slot | true) =>
      SO.prep(e, n, r, u, em, (e) => t === !0 ? u.get(e) : eAt(e, t), d),
    tLk = async <T>(e: () => Promise<T>): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }> => {
      let k = `imp-ui-v2:lock:${ew}:ob`, t = !1;
      if (ej.tryLock) return ej.tryLock(k, 0, e, c);
      try { return { acquired: !0, value: await ej.withLock(k, 0, () => (t = !0, e()), c) }; }
      catch (e) { if (!t && (e as Error)?.name === 'TimeoutError') return { acquired: !1 }; throw e; }
    },
    recOb = async (r: number) => {
      if (!b || !lOb()) return;
      await safe(eo);
      let c = ev, a = okN(r) && await safe(o!.loadOutbox!());
      if (!a || !okN(r) || c !== ev) return;
      let i = new Set<string>();
      for (let r of a) if (r.storeId === s) {
        let s = can(r.clientOpId), n = fSl(s), t = ret(r);
        i.add(s).add(r.clientOpId);
        if (n ? n !== ee && !n.pw && !eq(n.e, t) : t) { if (t) h.delete(t.clientOpId); apSl(n ?? (e[e.length] = mkS(t!)), t, r, U, !t || !isP(t)); }
      }
      for (let t of [...e]) if (t !== ee && !t.pw && !i.has(t.e.clientOpId)) apSl(t, N, t.e, U, !0);
    },
    armR = (e: number, t?: boolean) => { j = clr(j); if (e < 1 / 0) j = setTimeout(() => (j = U, kick(t)), e); },
    nextS = (a = d()): [Slot | undefined, number] => {
      let n = 1 / 0;
      for (let t of e) {
        let e = t.e, r = e.door === 'one-way', s = e.action?.kind;
        if (!t.pw && isP(e) && (!s || te || eg.has(s))
          && ((r && e.status === 'inflight') || ((!r || (t.own && !e.attempts)) && !dRk(e.dependsOn, e.clientOpId)))) {
          if (t.na <= a) return [t, 0];
          n = mn(n, t.na - a);
        }
      }
      return [U, n];
    },
    drain = async (i: number) => {
      await recOb(i); let m = !1;
      while (live() && i === n) {
        let k = d(), [e, z] = nextS(k);
        if (!e) { armR(z); return m; }
        j = clr(j); m = !0;
        let t = e.e, l = t.clientOpId, a = t.door === 'one-way', w = k - t.createdAt, p = t.action?.kind,
          b = async (t = !0) => { await uSl(e, { status: 'unknown' }, !0); if (t) await probe(e, i); };
        if (a && t.status === 'inflight') { await b(); continue; }
        if (a && w > 9e5) { await xSl(e, 'validation', 'stale'); continue; }
        if (!a && (t.needsProbe || t.status === 'inflight') && p !== 'blob.upload') {
          if (f.probeOp) {
            let a = RK[t.status], n = await safe(rt((g) => f.probeOp!(s, l, g)));
            if (!atSl(i, e, l, a)) continue;
            if (!n || n.status === 'pending') { e.na = bk(t.attempts + e.pa++); await uSl(e, { status: 'queued', needsProbe: !0 }); continue; }
            let r = apP(e, n); if (r) { await r; continue; }
            if (n.status === 'unknown' || !fresh(t)) { await b(!1); continue; }
            if (!live()) continue;
          } else if (!fresh(t)) { await b(!1); continue; }
        }
        let v = p ? eg.get(p) : U;
        if (p && !v) { if (te) await xSl(e, 'validation', 'no executor'); continue; }
        let g = !a && !p && !t.attempts && !t.preconditions.length && (t.mergePolicy ?? 'cas') === 'cas' && w > 864e5 ? prep(t.ops, !0, U, !0).pre : t.preconditions;
        ee = e; e.pa = 0;
        await uSl(e, { preconditions: g, status: 'inflight', attempts: t.attempts + 1, lastAttemptAt: d(), ...(t.needsProbe && { needsProbe: !1 }) });
        let n: TransportCommitResult | false = !1;
        if (atSl(i, e, l)) try {
          n = await rt((q) => v ? v(e.e, { storeId: s, signal: q, getBlob: (e) => safe(o?.getBlob?.(e)).then((e) => e ?? N), resolveId: can }) : f.commit({ storeId: s, clientOpId: l, preconditions: g, ops: t.ops }, q));
        } catch (e) { n = { ok: !1, kind: 'network', message: '' + e, sent: !0 }; }
        ee = U;
        if (!n || !atSl(i, e, l)) continue;
        if (n.ok) { await aSl(e, n.headSeq); continue; }
        if (n.kind === 'precondition') {
          let r = await SO.cas(t, g, e.rb, n, u, (e) => wD(() => pEnt(e)), (e) => wD(() => dE(e)), (e) => safe(rt((q) => f.read(s, { kind: 'node', id: e }, q))).then((e) => e && 'node' in e ? e : U), () => atSl(i, e, l));
          if (!r) return m;
          await (r.ack ? aSl(e) : r.pre ? (e.rb++, qSl(e, { preconditions: r.pre })) : xSl(e, 'precondition', r.cf!.reason, r.cf)); continue;
        }
        let r = n.kind, y = /^(backend|network|unknown)$/.test(r), h = n.sent !== !1, x = a && (r[0] === 'u' || h);
        if (r === 'auth_required') return await (x ? uSl(e, { status: 'unknown' }, !0) : h ? uSl(e, { status: 'queued', needsProbe: !0 }) : pSl(e, { ...t, preconditions: g, status: 'queued' })), setP(r), m;
        if (!y || (a && !x)) { await xSl(e, (y ? 'backend' : r) as CommitErrorKind, n.message); continue; }
        if (a || n.code === 'E_OP_UNKNOWN') { await b(r[0] !== 'n'); continue; }
        e.na = bk(t.attempts, n.retryAfterMs);
        await uSl(e, { status: 'queued', ...(h && { needsProbe: !0 }), error: { kind: 'backend', message: n.message } });
      }
      return m;
    },
    hP = () => e.some((e) => isP(e.e)),
    kick = (t?: boolean) => {
      if (!live()) return;
      if (tt) return void (eh = mx(eh, t ? 2 : +hP()));
      if (!t) { let [e, t] = nextS(); if (!e) return armR(t); }
      tt = !0; eh = 0; let a = n, r = !1, s = !1;
      safe(tLk(async () => { r = !0; s = await drain(a); })).finally(() => (tt = !1, r ? ((s || !live()) && hP() && post({ tab: y }), eh && kick(eh > 1)) : live() && (hP() || t) && armR(100, t)));
    },
    setL = (n: string, e?: JsonValue, r?: boolean) => { e === U && !r ? delete k[n] : k[n] = e!; let t = eb.get('p' + n); t && (t[0].value = e === U ? t[1] : e); },
    pL = (e: string, n?: JsonValue) => (setL(e, n, !b), !t && (safe(o?.saveLocal(e, n)).then(() => !t && pub()), post({ tab: y, key: e, val: n }))),
    wipe = (s?: boolean) => {
      s && !t && (t = 1); es && (es.onmessage = N, s && post({ tab: y, purge: s }), es.close(), es = N);
      n++; ev++; sep++; ex?.abort(); ex = g = clr(g); j = clr(j); eu = clr(eu);
      ed = q = ey = ek = !1; w = -1; r = ef.length = 0; p = ea = N; k = O.create(N);
      ei.reset(0); [en, em, x, er, h, el, l].forEach((e) => e.clear());
      a.forEach((e) => (e.ld = e.hm = !1, e.cur = e.tot = N));
      let o = new StateError('E_DISPOSED'); e.splice(0).forEach((t) => t.ws.forEach((e) => e[1](o)));
      eb.forEach(([t, n], e) => (s && e[0] === 'u' && ec?.write(e.slice(1), N), (s || e[0] !== 'u') && (t.value = n)));
      pub(!0); flV();
    },
    onUp = () => {
      if (t || !b || i === 'auth_required') return;
      i !== 'live' ? (setP('reconnecting', !0), conn()) : !v && (ey ? resync('gap_exceeded') : ldQ());
      clrB(); kick(lOb());
    },
    lQ = <T extends Entity>(k: QuerySpec, { signal: m }: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<T>> => {
      let { sc, qk, ok, wt, run } = SO.mkQ(k), d = k.limit,
        p = async (r?: string) => {
          if (!r && !k.cursor && [...a].some((e) => e !== o && e.ld && !e.hm && e.qk === qk)) return o.ld = !0, l.add(qk), o.pb();
          let i = n, e = a.has(o) && await safe(f.read(s, r ? { ...k, cursor: r } : k, m));
          if (e && okN(i) && a.has(o)) wD(() => { if (r && d != N && 'items' in e) d += e.items.length; aRd(e, o, !!r); o.pb(); });
        },
        b = (): QueryResult<T> => {
          let t: Map<EntityKey, Entity | undefined> | undefined;
          if (e.length) ovl((n, r, s, e) => { if (e && sOf(e) === sc) { t ??= new Map(); t.set(e, stepAt(t.has(e) ? t.get(e) : u.get(e), r, s, n)); } });
          let c = !!t, n = run<T>(en, t), l = (o.it = d == N ? n : n.slice(0, mx(0, d | 0))) as T[], s = l.length,
            a = n.length > s || !!o.hm, m = !!(o.ld && (i === 'live' || g)), b = !!(o.ld || n.length || c);
          return {
            items: l, totalKnown: s, hasMore: a, asOfSeq: r, nextCursor: a ? o.cur : N,
            completeness: m ? 'complete' : i === 'offline' ? 'stale-offline' : !b && i === 'hydrating' ? 'loading' : 'partial-cache',
            totalExact: m ? (!c && o.tot != N ? o.tot : a ? N : s) : N,
            loadMore: () => o.hm && o.cur ? p(o.cur) : safe(),
          };
        },
        o: LiveQuery = { sc, qk, ok, sp: k, wt, it: [], cur: N, tot: N, pb: () => { if (a.has(o)) h.value = b(); }, load: p },
        h = signal(untrack(b), { equals: (e, t) => eq({ ...e, asOfSeq: 0, loadMore: 0 }, { ...t, asOfSeq: 0, loadMore: 0 }) });
      if (!t && !m.aborted) a.add(o), m.addEventListener?.('abort', () => a.delete(o), { once: !0, signal: c }), i === 'live' && !v && (w === r && wHit(o) || p());
      return h;
    },
    lC = <T>(e: string, g: string, r: () => T): ReadonlySignal<T> => ({
      get value() {
        if (!isTracking()) return r();
        let t = m.get(e) ?? { g, r, s: signal<unknown>(0, { equals: eq, onWatched: (n) => (m.set(e, t), n(r())), onUnwatched: () => m.get(e) === t && m.delete(e) }) }, n = t.s.value;
        return m.get(e) === t ? n as T : r();
      },
      peek: r,
    }),
    selE = <T>(e: EntityKey, t?: string): ReadonlySignal<T | undefined> =>
      lC(t === U ? e : `${e}\0${t}`, e, () => (en.touch(e), (t === U ? eAt(e) : fOf(eAt(e))?.[t]) as T)),
    onUrl = () => batch(() => { for (let [e, [t, n]] of eb) if (e[0] === 'u') t.value = rUrl(e.slice(1), n); }),
    fin = async (n: Slot, r: OutboxEntry | null, c: OutboxEntry | null, l: number, o: boolean, s: OutboxEntry, a: string | undefined, d: boolean, u?: boolean) => {
      if (a && a !== n.e.clientOpId) h.set(a, n.e.clientOpId);
      if (d) return pSl(n, r, o, s), o ? n.e : wSl(n, !0);
      if (!n.pw++) n.cp = c;
      let i = apSl(n, r, s);
      try { await (b ? sOb([i]) : ez.then(() => eo)); }
      catch (r) {
        if (!t) ek = !0; if (a && a !== i) h.delete(a);
        if (!--n.pw) { let t = n.cp ?? N; if (t && !e.includes(n)) e.splice(mn(l, e.length), 0, n); apSl(n, t, t ?? s); if (!t) for (let e of n.ws.splice(0)) e[1](r); }
        throw r;
      }
      n.cp = r; n.pw--; if (t) die('E_DISPOSED');
      if (o) for (let [e] of n.ws.splice(0)) e(r ?? s);
      post({ tab: y, id: i, entry: r, final: s });
      if (!n.pw && !o && !u) kick();
      return r ?? s;
    },
    wQ = async <T>(r: string, i: (s: Slot) => Promise<T>, o: (s: Slot) => boolean = uns): Promise<T | { readonly ok: false; readonly reason: 'already_sending' | 'not_found' }> => {
      let e = eSl(r), s = n, b = { ok: !1 as false, reason: 'already_sending' as const };
      if (e && !o(e)) return b;
      let a = await tLk(async () => {
        await recOb(s); okN(s) || die('E_DISPOSED');
        let e = eSl(r); if (e?.pw) { await safe(eo); e = eSl(r); }
        return !e ? { ok: !1 as false, reason: 'not_found' as const } : o(e) && !e.pw ? i(e) : b;
      });
      return a.acquired ? (kick(), a.value) : b;
    },
    canAnn = (t: Slot, n: readonly CommitOp[]) => SO.canAnn(t.e, n, (e) => u.has(e) || !!eAt(e, t), (t) => e.some((e) => e.e.dependsOn.some((e) => can(e) === t))),
    sub = async (t: MutateInput, l: boolean): Promise<OutboxEntry> => {
      eSl();
      let f = t.clientOpId, g = t.door === 'one-way', a = t.action, k = t.coalesceKey, o = f ?? mintUuidV7(d()), n = fSl(o), p = [...new Set(t.dependsOn?.map(can))];
      if ((!t.ops.length && !a) || (a && (!isS(a.kind) || !a.kind || !isO(a.payload))) || badB(t.blobRefs) || (f != N && !SO.okId(f))) die('E_INVALID_OP');
      if (g && i !== 'live') die(i === 'auth_required' ? 'E_AUTH_REQUIRED' : 'E_OFFLINE_ONE_WAY');
      if (n) return l ? isP(n.e) ? wSl(n) : n.e : (b || await ez, n.pw && await eo, n.e);
      if (dRk(p, o) > 8) die('E_CYCLE_DEP');
      let v = !t.preconditions && !g && !a,
        h = (c: string, n: readonly string[], e: ReturnType<typeof prep>, i = d()): OutboxEntry => ({
          clientOpId: c, storeId: s, door: t.door, dependsOn: n, preconditions: e.pre, ops: e.ops, baseSnapshot: e.base, status: 'queued', attempts: 0, createdAt: i,
          ...(a && { action: SC(a) }), ...(t.blobRefs && { blobRefs: [...new Set(t.blobRefs)] }),
          ...(t.mergePolicy && { mergePolicy: t.mergePolicy }), ...(k && { coalesceKey: k }),
          ...(t.quiet !== U && { quiet: t.quiet }), ...(t.label !== U && { label: t.label }),
        });
      if (!g && k) {
        let i = fL((e) => e.coalesceKey === k), n = e[i];
        if (n && n.e.door !== 'one-way' && uns(n)) {
          let e = n.e, s = e.clientOpId, c = [...new Set([...e.dependsOn, ...p])].filter((e) => can(e) !== s);
          if (dRk(c, s) > 8) die('E_CYCLE_DEP');
          let d = prep(t.ops, v, t.preconditions, n);
          return !a && canAnn(n, d.ops) ? fin(n, N, n.e, i, !0, { ...n.e, status: 'acked', ackSeq: r }, o, l) : fin(n, h(s, c, d, e.createdAt), e, i, !1, e, o, l);
        }
      }
      if (e.length >= 1e4) die('E_OUTBOX_FULL');
      let c = prep(t.ops, v, t.preconditions);
      if (v && !k && !p.length && c.ops.length === 1) {
        let a = oOf(c.ops[0]!)[2], s = a ? fL((e) => e.ops.some((e) => oOf(e)[2] === a)) : -1, n = e[s], t = n?.e;
        if (n && t && t.door !== 'one-way' && uns(n) && !t.action && !t.coalesceKey && t.ops.length === 1 && !t.dependsOn.length) {
          if (canAnn(n, c.ops)) return fin(n, N, n.e, s, !0, { ...n.e, status: 'acked', ackSeq: r }, o, l);
          let e = SO.fold(t, c.ops[0]!, c.base); if (e) return fin(n, e, t, s, !1, t, o, l);
        }
      }
      let m = mkS(h(o, p, c), !0); return fin(m, m.e, N, e.push(m) - 1, !1, m.e, U, l);
    };

  pub();
  ec?.subscribe ? c.addEventListener('abort', ec.subscribe(onUrl)) : ec && G.addEventListener?.('popstate', onUrl, { signal: c });
  if (es) es.onmessage = ({ data }: { readonly data: unknown }) => {
    let n = data as TabMsg;
    if (t || !n || n.tab === y) return;
    if (n.purge) return void tc.purgeAll();
    if (n.key != N) return setL(n.key, n.val);
    let a = fSl(n.id) ?? fSl(n.entry?.clientOpId),
      r = ret(n.entry || (n.final && !RK[n.final.status] ? n.final : N));
    if (a ? a !== ee : n.entry && r) {
      let s = a ?? (e[e.length] = mkS(r!)), t = n.entry ?? n.final;
      if (n.na !== U) s.na = n.na; else if (r && !r.attempts) s.na = 0;
      pSl(s, r, !n.entry || !isP(n.entry), t, n.to, !1, t && !RK[t.status] ? buB(t) : U);
    } else if (n.to && n.id && n.to !== n.id) h.set(n.id, n.to);
    n.entry?.status === 'inflight' ? (live() && armR(100)) : kick(!n.id && !n.entry && lOb());
  };
  for (let [e, n] of [['online', onUp], ['offline', () => !t && setP('offline')], ['pagehide', fCp], ['pageshow', onUp]] as const) G.addEventListener?.(e, n, { signal: c });
  G.document?.addEventListener?.('visibilitychange', () => G.document?.hidden ? fCp() : onUp(), { signal: c });

  let ez = safe(o?.load(cfg.viewId)).then(async (c) => {
      let i = c?.meta, m = !!(i && cfg.schemaVersion != N && i.schemaVersion !== z);
      if (m && okN(0)) await safe(o?.clearRemoteCache());
      if (!okN(0)) return;
      let f = e.splice(0), g = new Set(f.map((e) => can(e.e.clientOpId))), d = [...g];
      batch(() => {
        if (c) {
          for (let e of K(c.localPersisted)) if (!H(k, e)) setL(e, c.localPersisted[e]);
          if (!m && (!i || i.storeId === s)) {
            if (i) {
              p = i.storeUid ?? N; z = i.schemaVersion; r = i.lastSeq; ea = i.lastSyncedAt ?? i.updatedAt; ei.reset(i.lastTxSeq);
              i.truncated || i.completeScopes?.forEach((e) => l.add(e));
            }
            [...c.nodes, ...c.rows].forEach((e) => pEnt(e)); c.edges.forEach(pE);
            q = !!c.fromBootSnapshot;
          }
          for (let t of c.outbox) if (t.storeId === s && !g.has(can(t.clientOpId)) && !fSl(t.clientOpId)) {
            let n = t.door === 'one-way' && t.status === 'inflight';
            if (n) d.push(t.clientOpId);
            e.push(mkS(n ? { ...t, status: 'unknown' } : t));
          }
        }
        for (let e of K(k)) if (k[e] === U) delete k[e];
        e.push(...f); b = !0; evict();
        retire();
        pub(!0); flV();
      });
      await safe(d.length ? sOb(d) : eo);
      if (q) ep.schedule('P2', async () => {
        let i = p, e = await safe(o!.load()), s = e?.meta;
        if (!okN(0) || !q) return;
        q = !1;
        if (!e || p !== i || !s || s.truncated || s.lastSeq !== r) { w = -1; l.clear(); }
        else l = new Set(s.completeScopes);
        if (e && p === i) batch(() => {
          for (let t of [...e.nodes, ...e.rows]) { let e = kOf(t as OpBag)!; u.has(e) || er.has(e) || pEnt(t); }
          for (let t of e.edges) x.has(SO.ek(t)) || pE(t);
          evict();
          flV();
          if (live() && w === r) for (let e of a) e.ld || wHit(e);
        });
        live() && ldQ();
        ed && armCp();
      });
      okN(0) && conn();
    }),
    tc: StateController = {
      ready: ez, sync: to, outbox: ta, get cacheBytes() { return en.bytes; },
      node: (e) => selE(`node:${e}`), nodeField: (e, t) => selE(`node:${e}`, t),
      row: (e, t) => selE(kOf({ table: e, pk: t })!), rowField: (e, t, n) => selE(kOf({ table: e, pk: t })!, n),
      edges: (e, n = 'out', t) => lC(`e:${e}\0${n}\0${t == N ? '*' : '=' + t}`, 'e:' + e, () => SO.edges(e, n, t, x, ovl)),
      query: lQ, queryTable: lQ, mutate: (e) => sub(e, !0), enqueue: (e) => sub(e, !1),
      editQueued: (t, e) => wQ(t, async (s) => {
        let t = s.e, r = e.payload !== U ? (t.action && isO(e.payload) ? { kind: t.action.kind, payload: SC(e.payload) } : die('E_INVALID_OP')) : t.action,
          a = e.ops ? SO.keepIds(e.ops, t.ops) : t.ops, o = e.dependsOn ? [...new Set(e.dependsOn.map(can))] : t.dependsOn;
        if ((!a.length && !r) || badB(e.blobRefs)) die('E_INVALID_OP');
        if (e.dependsOn && dRk(o, t.clientOpId) > 8) die('E_CYCLE_DEP');
        let n = e.ops && prep(a, !1, e.preconditions ?? t.preconditions, s);
        return { ok: !0 as true, entry: await fin(s, { ...t, ...(n ? { ops: n.ops, baseSnapshot: n.base, preconditions: n.pre } : e.preconditions && { preconditions: SC([...e.preconditions]) }), dependsOn: o, ...(r && { action: r }), ...(e.blobRefs && { blobRefs: [...new Set(e.blobRefs)] }), ...(e.label !== U && { label: e.label }) }, t, 0, !1, t, U, !1, !0) };
      }),
      cancelQueued: (n, c, i = (e: Slot) => c?.force ? e !== ee && e.e.status === 'queued' : uns(e)) => wQ(n, async (k) => {
        let { drop: n, deps: s, busy: l } = SO.planDrop(e, k.e.clientOpId, can, (e) => i(e) && !e.pw);
        if (s.length && !c?.cascade) return { ok: !1 as false, reason: 'has_dependents' as const, dependents: s };
        if (l) return { ok: !1 as false, reason: 'already_sending' as const };
        let a = [...e], r = e.filter((e) => n.has(e.e.clientOpId)),
          o = (t: Slot[]) => { ev++; wD(() => { e = t; pub(!0); for (let e of r) mOps(e.e.ops); for (let t of e) if (t.e.dependsOn.length) mOps(t.e.ops); }); };
        o(e.filter((e) => !n.has(e.e.clientOpId)));
        try { await (b ? sOb([...n]) : ez.then(() => eo)); } catch (n) { if (!t) ek = !0; o([...a, ...e.filter((e) => !a.includes(e))]); throw n; }
        if (t) die('E_DISPOSED');
        for (let e of r) { for (let [t] of e.ws.splice(0)) t(e.e); post({ tab: y, id: e.e.clientOpId, entry: N, final: e.e }); }
        return { ok: !0 as true, cancelled: r.map((e) => e.e) };
      }, i),
      registerActionExecutor(e, r, s) {
        if (t || s?.aborted) return () => {};
        eg.set(e, r); kick();
        let n = () => { if (eg.get(e) === r) eg.delete(e); };
        s?.addEventListener?.('abort', n, { once: !0, signal: c }); return n;
      },
      setActionsSettled(e = !0) { if (te = e) kick(); },
      retryNow() { !t && (clrB(), kick(lOb())); },
      async resolveConflict(c, s) {
        let e = eSl(c), r = e?.e.conflict, o = !!r?.serverFields.__deleted, t = isO(s) && s;
        if (!e || e.e.status !== 'conflict') return;
        if (s === 'take-server') return pSl(e, N, !0).then(() => kick());
        let a = t ? t.merged : e.e.ops.map((a) => {
          let [, n, t, r] = oOf(a), s = t ? em.get(t) : U;
          return t && r && (!u.has(t) || o) ? mkPut(n, mp(fOf(s) ?? e.e.baseSnapshot[t] ?? {}, r, !n.patch), (s as NodeRecord)?.tags) : a;
        }), k = e.e.action?.kind;
        if (!a.length && !k) die('E_INVALID_OP');
        let { ops: l, base: m, pre: n } = prep(a, !k, U, !0);
        if (r && n.length === 1 && e.e.ops.length === 1) { let [, t, s] = oOf(n[0]!); if (s === oOf(e.e.ops[0]!)[2]) n = [SO.vPre(t, o ? 0 : mx(t.expected!, r.serverVersion))]; }
        e.rb = 0; await qSl(e, { ops: l, baseSnapshot: m, preconditions: n, ...(t && k && isO(t.payload) && { action: { kind: k, payload: SC(t.payload) } }) }, !0);
      },
      dismissOp(n) { let e = fSl(n), s = e && RK[e.e.status]; !t && s && s > 2 && s < 5 && pSl(e!, N, !0).then(() => kick()); },
      checkUnknown: (e) => probe(fSl(e)).then(() => fSl(e)?.e),
      retryUnknown: async (t) => { let e = eSl(t); return e?.e.status === 'unknown' ? (e.own = !0, qSl(e, { createdAt: d() }, !0)) : e?.e; },
      resumeAuth() { !t && i === 'auth_required' && (clrB(), setP('reconnecting'), conn()); },
      local<T extends JsonValue>(s: 'transient' | 'persisted' | 'url', e: string, c: T): Signal<T> {
        let r = s[0]!, n = eb.get(r + e);
        if (!n) { let t = SC(c); eb.set(r + e, n = [signal(r === 'p' && k[e] !== U ? k[e]! : r === 'u' ? rUrl(e, t) : t, { equals: eq }), t]); }
        let [a, i] = n;
        return {
          get value() { return a.value as T; },
          set value(c: T) {
            let s = SC(c), n = eq(s, i) ? U : s; a.value = s;
            r === 'p' ? pL(e, n) : r === 'u' && !t && ec?.write(e, n === U ? N : isS(i) && isS(n) ? n : JSON.stringify(n));
          },
          peek: () => a.peek() as T,
        };
      },
      clearLocalPrefix(s, p, x) {
        let r = s[0]!, n = 0, m = (e: string) => p && (x ? e === p : e.startsWith(p));
        if (r === 'p') for (let e of K(k)) k[e] !== U && m(e) && (pL(e), n++);
        for (let [e, [a, i]] of eb) if (e[0] === r && m(e.slice(1)) && !eq(a.peek(), i)) { r === 'p' ? pL(e.slice(1)) : (a.value = SC(i)); n++; }
        return n;
      },
      flushCheckpoint: fCp,
      async purgeAll() { batch(() => (wipe(!0), setP('offline'))); try { G.sessionStorage?.clear(); } catch {} await safe(o?.purge()); await safe(cfg.onPurge?.()); },
      dispose() { t > 1 || (t = 2, ts.abort(), a.clear(), m.clear(), wipe(), ei.dispose(), o?.close(), cfg.queue || ep.dispose()); },
    };
  return tc;
}
