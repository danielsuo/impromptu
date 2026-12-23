// Three-stratum (remote | pending | local) domain-free local-first state & causal-DAG outbox (ui/SPEC.md §4.3-§4.4).

import { type ReadonlySignal, type Signal, batch, isTracking, signal, untrack } from './reactive.js';
import { type Queue, createQueue } from './queue.js';
import { type OpBag, stateOps as SO } from './state_ops.js';
import {
  CANONICAL_WRITE_EDGE_KINDS, type CachedBlobRecord, type CanonicalWriteEdgeKind,
  type CommitErrorKind, type CommitOp, type EdgeRecord, type EntityKey, type Handle,
  type JsonObject, type JsonValue, type MergePolicy, type NodeRecord, type OutboxAction,
  type OutboxEntry, type OutboxEntryExt, type PendingStatus, type Precondition, type PutEdgeOp,
  type SaveOutboxOptions, type SqlScalar, type TableRowRecord, createLeaderLock,
  isCanonicalWriteEdgeKind, putEdge, putRepliesToEdge,
} from './idb.js';

export { CANONICAL_WRITE_EDGE_KINDS, isCanonicalWriteEdgeKind, putEdge, putRepliesToEdge };
export type {
  CachedBlobRecord, CanonicalWriteEdgeKind, CommitErrorKind, CommitOp, EdgeRecord, EntityKey,
  Handle, JsonObject, JsonValue, MergePolicy, NodeRecord, OutboxAction, OutboxEntry, OutboxEntryExt,
  PendingStatus, Precondition, PutEdgeOp, SaveOutboxOptions, SqlScalar, TableRowRecord,
};
export interface NodeQuerySpec {
  readonly kind: 'nodes'; readonly owner?: string; readonly tags?: readonly string[];
  readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[];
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
  readonly failedCount?: number; readonly visiblePendingCount?: number; readonly storageDegraded?: boolean;
}
export type SyncDeltaOp =
  | { readonly kind: 'put_node'; readonly node: NodeRecord }
  | { readonly kind: 'patch_node'; readonly id: string; readonly patch: JsonObject; readonly version: number; readonly updated_at: number }
  | { readonly kind: 'delete_node'; readonly id: string; readonly version?: number }
  | { readonly kind: 'set_tags'; readonly id: string; readonly tags: readonly string[]; readonly version: number; readonly updated_at: number }
  | { readonly kind: 'put_edge'; readonly edge: EdgeRecord }
  | { readonly kind: 'delete_edge'; readonly src: string; readonly dst: Handle; readonly edgeKind?: string }
  | { readonly kind: 'table_put'; readonly row: TableRowRecord }
  | { readonly kind: 'table_patch'; readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number }
  | { readonly kind: 'table_delete'; readonly table: string; readonly pk: string | number }
  | { readonly kind: 'emit_event'; readonly eventKind: string; readonly target: string; readonly payload?: JsonObject };
export type ResyncReason = 'store_changed' | 'schema_changed' | 'cursor_ahead' | 'gap_exceeded';
export type InboundSyncEvent =
  | { readonly kind: 'hello'; readonly storeId: string; readonly storeUid?: string; readonly headSeq: number; readonly eventsFloorSeq?: number; readonly lastTxSeq?: number; readonly schemaVersion?: number; readonly bootId?: string; readonly uiVersion?: string }
  | { readonly kind: 'delta'; readonly storeId?: string; readonly txSeq: number; readonly lastSeq: number; readonly ops: readonly SyncDeltaOp[]; readonly echoedOpIds?: readonly string[] }
  | { readonly kind: 'resync'; readonly storeId?: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly lastTxSeq?: number; readonly schemaVersion?: number }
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
export interface SyncCursor { readonly storeId: string; readonly storeUid: string | null; readonly schemaVersion?: number | null; readonly sinceSeq: number; }
export interface SyncTransport {
  connect(cursor: SyncCursor, onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void;
  read(storeId: string, query: TransportReadQuery, signal: AbortSignal): Promise<TransportReadResult>;
  commit(req: { readonly storeId: string; readonly clientOpId: string; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[] }, signal: AbortSignal): Promise<TransportCommitResult>;
  probeOp?(storeId: string, clientOpId: string, signal: AbortSignal): Promise<OpProbeResult>;
}
export interface PersistedMeta {
  readonly storeId: string; readonly storeUid?: string | null; readonly schemaVersion: number;
  readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number; readonly lastSyncedAt?: number | null;
}
export interface PersistedCacheDump {
  readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[];
  readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>;
  readonly fromBootSnapshot?: boolean;
}
export interface StateStorage {
  readonly degraded?: boolean;
  load(viewId?: string): Promise<PersistedCacheDump>;
  loadOutbox?(): Promise<readonly OutboxEntry[]>;
  getBlob?(id: string): Promise<CachedBlobRecord | null>;
  saveCheckpoint(cp: { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[] }): Promise<void>;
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
}
export interface StateController extends UiState {
  readonly ready: Promise<void>;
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
  readonly url?: UrlAdapter | null; readonly maxRecords?: number; readonly retryBaseMs?: number;
  readonly reconnectMaskMs?: number; readonly gapHoldMs?: number; readonly checkpointDebounceMs?: number;
  readonly actionExecutors?: Readonly<Record<string, OutboxActionExecutor>>; readonly actionsSettled?: boolean;
  readonly onPurge?: () => void | Promise<void>; readonly now?: () => number; readonly random?: () => number;
  readonly viewId?: string;
}
export type StateErrorCode = 'E_OFFLINE_ONE_WAY' | 'E_INVALID_OP' | 'E_CYCLE_DEP' | 'E_OUTBOX_FULL' | 'E_AUTH_REQUIRED' | 'E_DISPOSED';
export class StateError extends Error {
  readonly code!: StateErrorCode;
  constructor(code: StateErrorCode) { super(code); this.code = code; }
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
  sc: string; sp: QuerySpec; wt?: Set<string> | undefined; it: Entity[];
  ld?: boolean; hm?: boolean; cur: string | null; tot: number | null;
  pb(): void; load(cursor?: string): Promise<void>;
};
type DeltaEv = Extract<InboundSyncEvent, { kind: 'delta' }>;
type Timer = ReturnType<typeof setTimeout>;

const { RK, BU, isO, isS, eq, fOf, kOf, sOf, oOf, mkPut, mp, step, stepAt, tOk, badB, buB, mintUuidV7, normalizeTags, sqlLike } = SO,
  U = undefined, N = null, G = globalThis, O = Object, K = O.keys, H = O.hasOwn, SC = structuredClone, Pr = Promise, mx = Math.max, mn = Math.min,
  OW = 'one-way' as const, AR = 'auth_required' as const, GE = 'gap_exceeded' as const, SH = 'schema_changed' as const, TC = 'store_changed' as const,
  PC = 'precondition' as const, RC = 'reconnecting' as const, UK = 'unknown' as const, OF = 'offline' as const, IF = 'inflight' as const, QD = 'queued' as const, LV = 'live' as const,
  AS = { ok: !1 as false, reason: 'already_sending' as const },
  safe = <T>(p?: Promise<T> | void) => Pr.resolve(p).catch(() => U),
  clr = (t?: Timer) => (clearTimeout(t), U),
  die = (c: StateErrorCode): never => { throw new StateError(c); },
  isP = (e: OutboxEntry) => RK[e.status] === 1 || RK[e.status] === 2,
  mkS = (e: OutboxEntry, own?: boolean): Slot => ({ e, rb: 0, na: 0, pa: 0, pw: 0, own, ws: [] });
export { mintUuidV7, normalizeTags, sqlLike };
export const applyMergePatch = (t: JsonValue, p: JsonValue): JsonValue => mp(t, p)!;

export function createState(cfg: StateOptions): StateController {
  let { transport: tr, storeId = 'default', storage: stg, now = Date.now, random: rnd = Math.random } = cfg,
    url: UrlAdapter | null = cfg.url !== U ? cfg.url : SO.mkUrl(),
    qu = cfg.queue ?? createQueue(), tab = mintUuidV7(now()), life = new AbortController(), lSig = life.signal,
    sl: Slot[] = [], qs = new Set<LiveQuery>(),
    en = new Map<EntityKey, Entity>(), sn = new Map<EntityKey, Entity>(), ed = new Map<string, EdgeRecord>(), dSq = new Map<EntityKey, number>(),
    al = new Map<string, string>(), lc = new Map<string, [Signal<JsonValue>, JsonValue]>(),
    cs = new Map<string, { g: string; s: Signal<unknown>; r(): unknown }>(),
    rBuf: DeltaEv[] = [], hyd = new Map<string, number>(),
    outbox = signal<readonly OutboxEntry[]>([]), sync = signal<SyncStatus>(N!, { equals: eq }),
    sc = [cfg.instanceId?.trim() || 'default', cfg.principalHash?.trim() || 'anon', storeId].map(encodeURIComponent).join(':'),
    cn = 'imp-state-v2:' + sc, lkN = `imp-ui-v2:lock:${sc}:ob`, lk: LockProvider = cfg.locks ?? createLeaderLock({ tabId: tab }),
    ch = cfg.channelFactory === U ? (G.BroadcastChannel ? new BroadcastChannel(cn) : N) : cfg.channelFactory?.(cn) ?? N,
    execs = new Map<string, OutboxActionExecutor>(O.entries(cfg.actionExecutors ?? {})), actDone = !!cfg.actionsSettled,
    ldb: Record<string, JsonValue> = O.create(N), storeUid: string | null = N, uiUp: string | null = N, lastSyncedAt: number | null = N,
    schemaVersion = cfg.schemaVersion ?? 1, gen = 0, seq = 0, cl = 0, obV = 0,
    cpD = !1, hy = !1, p2 = !1, drn = !1, drn2 = !1, rem = !1, rFail = !1, sDeg = !1,
    raw: SyncPhase | 'auth_required' = 'hydrating', phase: SyncPhase = raw,
    mT: Timer | undefined, rT: Timer | undefined, cT: Timer | undefined, rsy: Promise<void> | undefined, obW: Promise<void> | undefined,
    cAc: AbortController | undefined, inf: Slot | undefined, dt: Set<string | LiveQuery> | undefined,

    on = (t: EventTarget | undefined, ev: string, fn: () => void, once = !1) => t?.addEventListener?.(ev, fn, { once, signal: lSig }),
    post = (m: TabMsg) => { try { ch?.postMessage(m); } catch {} },
    okG = (g: number) => !cl && g === gen,
    rd = (q: TransportReadQuery, s = lSig) => tr.read(storeId, q, s),
    live = () => !cl && hy && !rsy && raw === LV,
    can = (id = ''): string => { for (let n = 0; n <= al.size && al.has(id); n++) id = al.get(id)!; return id; },
    fSl = (id?: string) => id ? sl.find((s) => s.e.clientOpId === can(id)) : U,
    eSl = (id?: string) => cl ? die('E_DISPOSED') : fSl(id),
    atSl = (g: number, s: Slot, id: string, r = 2) => okG(g) && s.e.clientOpId === id && RK[s.e.status] === r && sl.includes(s),
    wSl = (s: Slot, run?: boolean) => new Pr<OutboxEntry>((res, rej) => { s.ws.push([res, rej]); if (run) kick(); }),
    uns = (s: Slot) => s !== inf && s.e.status === QD && !s.e.attempts && !s.e.needsProbe,
    fresh = (e: OutboxEntry) => now() - (e.lastAttemptAt ?? e.createdAt) < 5184e5,
    hasQ = () => sl.some((s) => isP(s.e)),
    rstNa = () => { for (let s of sl) s.na = s.pa = 0; },
    resW = (s: Slot, v: OutboxEntry) => { for (let [r] of s.ws.splice(0)) r(v); },
    mDep = () => { for (let o of sl) if (o.e.dependsOn.length) mOps(o.e.ops); },
    fL = (fn: (e: OutboxEntry) => boolean) => { for (let i = sl.length - 1; i >= 0; i--) if (fn(sl[i]!.e)) return i; return -1; },
    bk = (n: number, ra?: number) => now() + (ra != N ? mn(3e5, mx(0, ra)) : Math.trunc(rnd() * mn(3e4, (cfg.retryBaseMs ?? 250) * 2 ** mn(10, n)))),
    rUrl = (k: string, fb: JsonValue): JsonValue => {
      let v = url?.read(k);
      try { return v == N || isS(fb) ? (v ?? fb) : (JSON.parse(v) as JsonValue); } catch { return fb ?? v!; }
    },
    pub = (ob?: boolean) => {
      if (ob) outbox.value = sl.map((s) => s.e);
      sync.value = { storeId, phase, lastSeq: seq, ...SO.counts(sl), uiUpdateAvailable: uiUp, authRequired: raw === AR, lastSyncedAt, storageDegraded: sDeg || !!stg?.degraded };
    },
    flV = (f?: Set<string | LiveQuery> | null) => {
      if (f !== N) for (let c of cs.values()) if (!f || f.has(c.g)) c.s.value = c.r();
      for (let q of qs) if (!f || f.has(q)) q.pb();
    },
    setP = (nx: SyncPhase | 'auth_required', sil?: boolean) => {
      let mk = nx === RC && sil, dl = mk && raw === LV ? (cfg.reconnectMaskMs ?? 2e3) : 0;
      raw = nx;
      if (dl > 0) mT = setTimeout(() => { mT = U; if (raw === nx && !cl) setP(nx); }, dl);
      else if (!mk || !mT) { mT = clr(mT); phase = nx === AR ? OF : nx; }
      pub(); flV(N);
    },
    dRk = (ids: readonly string[], self: string, seen = new Set([self])): number => {
      let hi = 0;
      for (let id of ids) {
        if (seen.has(id = can(id))) return 9;
        let p = fSl(id);
        if (p) { seen.add(id); hi = mx(hi, RK[p.e.status], dRk(p.e.dependsOn, self, seen)); seen.delete(id); }
      }
      return hi;
    },
    ovl = (fn: (at: number, tg: string, p: OpBag, k?: EntityKey) => void, stop?: Slot) => {
      for (let s of sl) {
        if (s === stop) break;
        let e = s.e;
        if (e.door !== OW && RK[e.status] < 3 && (RK[e.status] > 0 || seq < e.ackSeq!) && dRk(e.dependsOn, e.clientOpId) < 3) {
          for (let op of e.ops) { let [tg, p, k] = oOf(op); fn(e.createdAt, tg, p, k); }
        }
      }
    },
    eAt = (key: EntityKey, stop?: Slot): Entity | undefined => {
      let c = en.get(key);
      ovl((at, tg, p, k) => { if (k === key) c = stepAt(c, tg, p, at); }, stop);
      return c;
    },
    mE = (s: string, d: Handle) => { dt?.add('e:' + s).add('e:' + d).add('e:' + d.replace(/^node:/, '')); },
    pE = (m: Map<string, EdgeRecord>, e: EdgeRecord) => { m.set(SO.ek(e), e); mE(e.src, e.dst); },
    rmE = (m: Map<string, EdgeRecord>, s: string, d?: Handle, kd?: string) => SO.rmE(m, s, d, kd, mE),
    mK = (k: string, fs?: string[], sel?: boolean) => {
      if (!dt) return;
      dt.add(k);
      for (let q of qs) if (q.sc === sOf(k)) {
        if (!fs && rem) q.tot = N;
        if (!fs || (sel && q.wt ? fs.some((f) => q.wt!.has(f)) : fs.length)) dt.add(q);
      }
    },
    dE = (k: EntityKey) => { let pv = en.get(k); if (pv) { sn.set(k, pv); en.delete(k); mK(k); } },
    mOps = (ops: readonly CommitOp[]) => {
      for (let op of ops) {
        let [tg, p, k, pt] = oOf(op);
        if (pt) mK(k!, K(pt), tg === 'TablePatch');
        else if (p.src != N) mE(p.src, p.dst!);
        else if (k) {
          mK(k);
          if (tg === 'DeleteNode' && p.id) {
            dt?.add('e:' + p.id);
            let chk = (e: OpBag) => { if (e.src === p.id || e.dst === 'node:' + p.id) mE(e.src!, e.dst!); };
            ed.forEach(chk); for (let o of sl) for (let x of o.e.ops) chk(oOf(x)[1]);
          }
        }
      }
    },
    wD = (fn: () => void, r = !1) => {
      if (dt) return fn();
      let set = dt = new Set(); rem = r;
      try { batch(() => { fn(); flV(set); }); } finally { dt = U; rem = !1; }
    },
    ret = (e?: OutboxEntry | null) => e && !RK[e.status] && (e.door === OW || seq >= e.ackSeq!) ? N : (e ?? N),
    sOb = (pr?: readonly string[]): Promise<void> => {
      if (!hy || cl || !stg) return Pr.resolve();
      let es = sl.map((s) => s.e);
      return obW = Pr.resolve(pr?.length ? stg.saveOutbox(es, { promoteBlobs: pr }) : stg.saveOutbox(es))
        .catch((e) => { if (!cl) { sDeg = !0; pub(); } throw e; });
    },
    wOb = () => hy ? sOb() : ready.then(() => obW),
    apSl = (s: Slot, nx: OutboxEntry | null, final = s.e, to?: string, done?: boolean) => {
      let { ops, clientOpId: id } = s.e; obV++;
      wD(() => {
        if (nx) s.e = nx; else { let i = sl.indexOf(s); if (i >= 0) sl.splice(i, 1); s.e = final; }
        if (to && to !== id) al.set(id, to);
        pub(!0); mOps(ops); if (nx) mOps(nx.ops); mDep();
      });
      if (done) resW(s, nx ?? final);
      return id;
    },
    pSl = async (s: Slot, nx: OutboxEntry | null, done?: boolean, final = s.e, to?: string, bc = !0, pr?: readonly string[]) => {
      let id = apSl(s, nx, final, to, done), p = bc || !stg?.loadOutbox || stg.degraded ? safe(sOb(pr)) : U;
      await p;
      if (bc && !cl) post({ tab, id, entry: nx, final, to, ...(nx && s.na > now() && { na: s.na }) });
    },
    uSl = (s: Slot, pt: Partial<OutboxEntry>, done?: boolean, pr?: readonly string[]) => { let f: OutboxEntry = { ...s.e, ...pt }; return pSl(s, done ? ret(f) : f, done, f, U, !0, pr); },
    aSl = (s: Slot, ackSeq = s.e.ackSeq ?? seq) => uSl(s, { status: 'acked', ackSeq }, !0, buB(s.e)),
    xSl = (s: Slot, kind: CommitErrorKind, message: string = kind, conflict?: OutboxEntry['conflict']) =>
      uSl(s, { status: conflict ? 'conflict' : 'failed', ...(conflict && { conflict }), error: { kind, message } }, !0),
    qSl = async (s: Slot, pt: Partial<OutboxEntry>, wait?: boolean) => {
      let { ackSeq: _a, conflict: _c, error: _e, needsProbe: _p, lastAttemptAt: _l, ...rest } = s.e, id = mintUuidV7(now());
      s.na = s.pa = 0;
      await pSl(s, { ...rest, status: QD, attempts: 0, ...pt, clientOpId: id }, !1, s.e, id);
      return wait && isP(s.e) && live() && !dRk(s.e.dependsOn, s.e.clientOpId) ? wSl(s, !0) : s.e;
    },
    pEnt = (rec: Entity, sel?: boolean, asOf?: number) => {
      let k = kOf(rec as OpBag)!, pv = en.get(k);
      if ((asOf && asOf < dSq.get(k)!) || pv?.version! > rec.version!) return;
      if ((rec as NodeRecord).deleted) return dE(k);
      let isN = 'body' in rec, val = SC(rec), a = fOf(pv), b = fOf(val)!;
      if (isN) (val as unknown as { tags: string[] }).tags = normalizeTags((rec as NodeRecord).tags);
      en.delete(k); en.set(k, val);
      mK(k, a && (!isN || ((pv as NodeRecord).owner === (val as NodeRecord).owner && eq((pv as NodeRecord).tags, (val as NodeRecord).tags)))
        ? (sel ? K(b).filter((f) => !eq(a[f], b[f])) : eq(pv, val) ? [] : ['']) : U, sel);
    },
    evict = () => SO.evict(cfg.maxRecords ?? 1e4, sl, en, sn, dSq, cs.values(), qs),
    flushCheckpoint = async () => {
      cT = clr(cT);
      if (!cpD || !stg || !hy || p2 || cl) return;
      cpD = !1;
      let nodes: NodeRecord[] = [], rows: TableRowRecord[] = [];
      for (let v of en.values()) (('body' in v ? nodes : rows) as Entity[]).push(v);
      await safe(stg.saveCheckpoint({ meta: { storeId, storeUid, schemaVersion, lastSeq: seq, lastTxSeq: ing.lastTxSeq, updatedAt: now(), lastSyncedAt }, nodes, rows, edges: [...ed.values()] }));
      if (!cl && stg.degraded) pub();
    },
    armCp = () => {
      if (stg && hy && !cl) { cpD = !0; cT ??= setTimeout(() => { cT = U; qu.schedule('P2', flushCheckpoint, { key: 'cp:' + storeId }); }, cfg.checkpointDebounceMs ?? 1e3); }
    },
    retire = (echo?: readonly string[]) => {
      let any = !1;
      for (let s of [...sl]) {
        let r = RK[s.e.status];
        if ((!r && seq >= s.e.ackSeq!) || (echo?.includes(s.e.clientOpId) && (!r || r === 4 || (r === 2 && s !== inf) || (r === 1 && s.e.needsProbe)))) { any = !0; aSl(s); }
      }
      return any;
    },
    aRd = (r: TransportReadResult, q?: LiveQuery, pg?: boolean) => {
      lastSyncedAt = now(); armCp();
      if ('items' in r) {
        for (let i of r.items) pEnt(i, !1, r.asOfSeq);
        if (q) { q.ld = !0; q.hm = r.hasMore; q.cur = r.nextCursor; if (!pg || r.totalExact != N) q.tot = r.totalExact; }
      } else if ('node' in r) { if (r.node) pEnt(r.node, !1, r.asOfSeq); }
      else if ('edges' in r) for (let e of r.edges) pE(ed, e);
    },
    runH = (hk: string, g: number, fn: () => Promise<unknown>) => {
      let n = hyd.get(hk); hyd.set(hk, n ? 2 : 1);
      if (!n) fn().finally(() => { let m = hyd.get(hk)! > 1; hyd.delete(hk); if (m && okG(g)) runH(hk, g, fn); });
    },
    fill = (q: TransportReadQuery, g: number) => safe(rd(q)).then((r) => { if (r && okG(g)) wD(() => aRd(r), !0); }),
    pushD = (d: DeltaEv) => ing.push({ txSeq: d.txSeq, lastSeq: d.lastSeq, payload: d }),
    ldAll = () => { for (let q of qs) if (!q.ld) q.load(); },
    ing = qu.createIngestor<DeltaEv>({
      maxHoldMs: cfg.gapHoldMs ?? 500,
      onGap: () => { void resync(GE); },
      onApply: ({ payload: ev }) => !cl && wD(() => {
        for (let op of ev.ops) {
          let b = op as OpBag & { node?: NodeRecord; row?: TableRowRecord; edge?: EdgeRecord; updated_at?: number; version?: number },
            t = b.table, rk = kOf(b), np = +b.pk!,
            ak = t != N && !en.has(rk!) && '' + np === b.pk && Number.isSafeInteger(np) ? `row:${t}:${np}` as EntityKey : U,
            k = ak && en.has(ak) ? ak : rk,
            nx = b.node ?? b.row ?? (k && step(en.get(k), op.kind, k === ak ? { ...b, pk: np } : b, b.updated_at ?? 0, b.version));
          if (nx) pEnt(nx, op.kind === 'table_patch');
          else if (b.edge) pE(ed, b.edge);
          else if (op.kind === 'delete_edge') rmE(ed, b.src!, b.dst, b.edgeKind);
          else if (k && op.kind.includes('delete')) {
            for (let x of [k, ak]) if (x) dSq.set(x, mx(dSq.get(x) ?? 0, ev.lastSeq));
            dE(k); if (b.id) rmE(ed, b.id);
          } else if (k) {
            let g = gen, hc = [...cs.values()].some((c) => c.g === k || c.g === ak);
            if (b.id && (hc || [...qs].some((q) => q.sc === '*' && (!b.tags || tOk(q.sp as NodeQuerySpec, normalizeTags(b.tags)))))) runH(k, g, () => fill({ kind: 'node', id: b.id! }, g));
            else if (t != N) {
              let fs = K(b.fields ?? {}), mq = [...qs].filter((q) => q.sc === t && (!q.wt || fs.some((f) => q.wt!.has(f))));
              if (hc || mq.length) runH('r:' + t, g, () => hc ? fill({ kind: 'table', table: t }, g) : Promise.all(mq.map((q) => q.load())));
            }
          }
        }
        seq = mx(seq, ev.lastSeq); lastSyncedAt = now();
        retire(ev.echoedOpIds) ? kick() : pub();
        qu.schedule('P2', evict, { key: 'ev:' + storeId }); armCp();
      }, !0),
    }),
    rejP = (s: Slot, r: OpProbeResult) => { let [m, cf] = SO.rej(r); return xSl(s, cf ? PC : 'backend', m, cf); },
    apP = (s: Slot, r: OpProbeResult) => r.committed || r.status === 'committed' ? aSl(s, r.seq ?? r.headSeq) : r.status === 'rejected' ? rejP(s, r) : U,
    probe = async (s?: Slot, g = gen) => {
      if (!s) return;
      let id = s.e.clientOpId, r = atSl(g, s, id, 4) && await safe(tr.probeOp?.(storeId, id, lSig));
      if (!r || !atSl(g, s, id, 4)) return;
      let p = apP(s, r);
      if (p) await p;
      else if (r.status === 'not_found' && s.e.door !== OW && fresh(s.e)) { s.na = s.pa = 0; await uSl(s, { status: QD, needsProbe: !1 }); kick(); }
    },
    resume = (g = gen, rst?: boolean) => { if (rst) rstNa(); for (let s of sl) probe(s, g); kick(!!stg?.loadOutbox); },
    resync = (reason: ResyncReason, nUid?: string, head = 0, tx?: number, fH?: boolean, nSc?: number | null) => {
      let g = gen;
      if (reason !== GE) rBuf.length = 0;
      let run: Promise<void> = (rsy ?? safe()).then(async () => {
        if (!okG(g)) return;
        let chg = reason === TC, qL = [...qs], sAdv = nSc != N && nSc !== schemaVersion;
        if (chg) for (let s of [...sl]) if (RK[s.e.status] < 3) await xSl(s, PC, reason, { serverVersion: 0, serverFields: {}, reason });
        if (!okG(g)) return;
        let got = await safe(Pr.all(SO.rsyReqs<TransportReadQuery>(qL, cs.values()).map((r) => rd(r))));
        if ((chg || reason === SH) && (got || chg) && okG(g)) await safe(stg?.clearRemoteCache(chg));
        if (!okG(g)) return;
        if (rFail = !got) { for (let q of qs) { q.ld = !1; q.tot = N; } if (!chg) return flV(N); }
        let pSeq = seq, pUid = storeUid; p2 = !1;
        batch(() => {
          if (nUid) storeUid = nUid;
          if (got && sAdv) schemaVersion = nSc!;
          for (let m of [en, ed, dSq]) m.clear();
          seq = got ? mx(reason === GE ? seq : 0, head, got.length && mn(...got.map((r, i) => (aRd(r, qL[i]), r.asOfSeq)))) : head;
          if (fH && raw !== OF && raw !== AR) { mT = clr(mT); raw = phase = LV; }
          retire(); pub(); flV();
        });
        let bt = tx ?? seq, same = seq === pSeq && storeUid === pUid,
          rec = reason === SH ? !fH && got && sAdv : (!fH || !same) && !(reason === 'cursor_ahead' && same && seq > head);
        ing.reset(bt);
        if (rsy === run) for (let d of rBuf.splice(0)) if (d.txSeq > bt && (tx != N || d.txSeq === d.lastSeq)) pushD(d);
        if (tx == N && rec) conn();
        evict(); armCp();
        if (fH && (tx != N || !rec)) resume(g, !0);
      }).finally(() => {
        if (rsy === run) { rsy = U; rBuf.splice(0).forEach(pushD); if (live()) { ldAll(); kick(); } }
      });
      return rsy = run;
    },
    conn = () => {
      cAc?.abort();
      if (cl || raw === AR) return;
      let ac = cAc = new AbortController(), g = gen;
      tr.connect({ storeId, storeUid, sinceSeq: seq, schemaVersion }, (ev): void => {
        if (!okG(g) || ac.signal.aborted) return;
        if (ev.kind === 'status') { setP(ev.state, ev.silent !== !1); if (ev.state === LV) resume(g); return; }
        if (ev.storeId && ev.storeId !== storeId) return;
        if (ev.kind === 'delta') return void (rsy ? rBuf.push(ev) : pushD(ev));
        const isH = ev.kind === 'hello', head = ev.headSeq ?? 0;
        if (isH && cfg.currentUiVersion && ev.uiVersion && ev.uiVersion !== cfg.currentUiVersion) uiUp = ev.uiVersion;
        let rsn = !isH ? ev.reason : storeUid && ev.storeUid && ev.storeUid !== storeUid ? TC
          : (ev.schemaVersion ?? schemaVersion) !== schemaVersion ? SH
          : seq > head ? 'cursor_ahead' : seq < (ev.eventsFloorSeq ?? 0) ? GE : N;
        if (rsn) return void resync(rsn, ev.storeUid, head, ev.lastTxSeq, isH, ev.schemaVersion);
        let cold = !storeUid && !seq && ![...qs].some((q) => q.ld);
        if (ev.storeUid) storeUid = ev.storeUid;
        if (ev.lastTxSeq != N && (cold || seq === head)) { ing.reset(ev.lastTxSeq); if (cold) seq = head; }
        lastSyncedAt = now();
        batch(() => { setP(LV); for (let q of qs) q.ld ? q.pb() : q.load(); });
        armCp(); resume(g, !0);
      }, ac.signal);
    },
    prep = (src: readonly CommitOp[], aPre: boolean, exp?: readonly Precondition[], stop?: Slot | true) =>
      SO.prep(src, aPre, exp, en, sn, (k) => stop === !0 ? en.get(k) : eAt(k, stop), now),
    tLk = async <T>(fn: () => Promise<T>): Promise<{ readonly acquired: true; readonly value: T } | { readonly acquired: false }> => {
      if (lk.tryLock) return lk.tryLock(lkN, 0, fn, lSig);
      let got = !1;
      try { return { acquired: !0, value: await lk.withLock(lkN, 0, () => ((got = !0), fn()), lSig) }; }
      catch (e) { if (!got && (e as Error)?.name === 'TimeoutError') return { acquired: !1 }; throw e; }
    },
    recOb = async (g: number) => {
      if (!hy || !stg?.loadOutbox || stg.degraded) return;
      await safe(obW);
      let v = obV, ds = okG(g) && await safe(stg.loadOutbox());
      if (!ds || !okG(g) || v !== obV) return;
      let seen = new Set<string>();
      for (let e of ds) if (e.storeId === storeId) {
        let id = can(e.clientOpId), s = fSl(id), nx = ret(e);
        seen.add(id);
        if (s ? s !== inf && !s.pw && !eq(s.e, nx) : nx) apSl(s ?? (sl[sl.length] = mkS(nx!)), nx, e, U, !nx || !isP(nx));
      }
      for (let s of [...sl]) if (s !== inf && !s.pw && !seen.has(s.e.clientOpId)) apSl(s, N, s.e, U, !0);
    },
    armR = (ms: number, fc?: boolean) => { rT = clr(rT); if (ms < Infinity) rT = setTimeout(() => { rT = U; kick(fc); }, ms); },
    nextS = (t = now()): [Slot | undefined, number] => {
      let na = Infinity;
      for (let r of sl) {
        let e = r.e, ow = e.door === OW, ak = e.action?.kind;
        if (!r.pw && isP(e) && (!ak || actDone || execs.has(ak))
          && ((ow && e.status === IF) || ((!ow || (r.own && !e.attempts)) && !dRk(e.dependsOn, e.clientOpId)))) {
          if (r.na <= t) return [r, 0];
          na = mn(na, r.na - t);
        }
      }
      return [U, na];
    },
    drain = async (g: number) => {
      if (stg?.loadOutbox && !stg.degraded) await recOb(g);
      let did = !1;
      while (live() && g === gen) {
        let t = now(), [s, dl] = nextS(t);
        if (!s) { armR(dl); return did; }
        rT = clr(rT);
        let e = s.e, id = e.clientOpId, ow = e.door === OW, age = t - e.createdAt, ak = e.action?.kind,
          hUnk = async (dp = !0) => { await uSl(s, { status: UK }, !0); if (dp) await probe(s, g); };
        did = !0;
        if (ow && e.status === IF) { await hUnk(); continue; }
        if (ow && age > 9e5) { await xSl(s, 'validation', 'stale'); continue; }
        if (!ow && (e.needsProbe || e.status === IF) && ak !== BU) {
          if (tr.probeOp) {
            let rk = RK[e.status], r = await safe(tr.probeOp(storeId, id, lSig));
            if (!atSl(g, s, id, rk)) continue;
            if (!r || r.status === 'pending') { s.na = bk(e.attempts + s.pa++); await uSl(s, { status: QD, needsProbe: !0 }); continue; }
            let p = apP(s, r); if (p) { await p; continue; }
            if (r.status === UK || !fresh(e)) { await hUnk(!1); continue; }
            if (!live()) continue;
          } else if (!fresh(e)) { await hUnk(!1); continue; }
        }
        let ex = ak ? execs.get(ak) : U;
        if (ak && !ex) { if (actDone) await xSl(s, 'validation', 'no executor'); continue; }
        let pre = !ow && !ak && !e.attempts && !e.preconditions.length && (e.mergePolicy ?? 'cas') === 'cas' && age > 864e5 ? prep(e.ops, !0, U, !0).pre : e.preconditions;
        inf = s; s.pa = 0;
        await uSl(s, { preconditions: pre, status: IF, attempts: e.attempts + 1, lastAttemptAt: now(), ...(e.needsProbe && { needsProbe: !1 }) });
        let res: TransportCommitResult | false = !1;
        if (atSl(g, s, id)) try {
          res = await (ex ? ex(s.e, { storeId, signal: lSig, getBlob: (b) => stg?.getBlob?.(b) ?? Pr.resolve(N), resolveId: can })
            : tr.commit({ storeId, clientOpId: id, preconditions: pre, ops: e.ops }, lSig));
        } catch (err) { res = { ok: !1, kind: 'network', message: String(err), sent: !0 }; }
        inf = U;
        if (!res || !atSl(g, s, id)) continue;
        if (res.ok) { await aSl(s, res.headSeq); continue; }
        if (res.kind === PC) {
          let cr = await SO.cas(e, pre, s.rb, res, en, (r) => wD(() => pEnt(r)), (k) => wD(() => dE(k)),
            (nid) => safe(rd({ kind: 'node', id: nid })).then((r) => r && 'node' in r ? r : U), () => atSl(g, s, id));
          if (!cr) return did;
          await (cr.ack ? aSl(s) : cr.pre ? (s.rb++, qSl(s, { preconditions: cr.pre })) : xSl(s, PC, cr.cf!.reason, cr.cf));
          continue;
        }
        let k = res.kind, retry = k === 'backend' || k === 'network' || k === UK, sent = res.sent !== !1, unk = ow && (k === UK || sent);
        if (k === AR) {
          await (unk ? uSl(s, { status: UK }, !0) : sent ? uSl(s, { status: QD, needsProbe: !0 }) : pSl(s, { ...e, preconditions: pre, status: QD }));
          setP(k); return did;
        }
        if (!retry || (ow && !unk)) { await xSl(s, (retry ? 'backend' : k) as CommitErrorKind, res.message); continue; }
        if (ow || res.code === 'E_OP_UNKNOWN') { await hUnk(k !== 'network'); continue; }
        s.na = bk(e.attempts, res.retryAfterMs);
        await uSl(s, { status: QD, ...(sent && { needsProbe: !0 }), error: { kind: 'backend', message: res.message } });
      }
      return did;
    },
    kick = (fc?: boolean) => {
      if (!live()) return;
      if (drn) { if (fc || hasQ()) drn2 = !0; return; }
      if (!fc) { let [s, dl] = nextS(); if (!s) return armR(dl); }
      drn = !0; drn2 = !1;
      let g = gen, got = !1, did = !1;
      void safe(tLk(async () => { got = !0; did = await drain(g); })).finally(() => {
        drn = !1;
        if (got) { if ((did || !live()) && hasQ()) post({ tab }); if (drn2) kick(); }
        else if (live() && (hasQ() || fc)) armR(100, fc);
      });
    },
    setL = (k: string, v?: JsonValue, keep?: boolean) => {
      v === U && !keep ? delete ldb[k] : (ldb[k] = v!);
      let h = lc.get('p' + k);
      if (h) h[0].value = v === U ? h[1] : v;
    },
    wipe = (purge?: boolean) => {
      if (purge && !cl) cl = 1;
      if (ch) { ch.onmessage = N; if (purge) post({ tab, purge }); ch.close(); ch = N; }
      gen++; obV++; cAc?.abort(); cAc = mT = clr(mT); rT = clr(rT); cT = clr(cT);
      cpD = p2 = rFail = sDeg = !1; seq = rBuf.length = 0; storeUid = lastSyncedAt = N; ldb = O.create(N);
      ing.reset(0); for (let m of [en, sn, ed, dSq, al, hyd]) m.clear();
      for (let q of qs) { q.ld = q.hm = !1; q.cur = q.tot = N; }
      let err = new StateError('E_DISPOSED');
      for (let s of sl.splice(0)) for (let w of s.ws) w[1](err);
      for (let [k, [sig, fb]] of lc) { if (purge && k[0] === 'u') url?.write(k.slice(1), N); if (purge || k[0] !== 'u') sig.value = fb; }
      pub(!0); flV();
    },
    onUp = () => {
      if (cl || !hy || raw === AR) return;
      if (raw !== LV) { setP(RC, !0); conn(); }
      else if (!rsy) rFail ? void resync(GE) : ldAll();
      rstNa(); kick(!!stg?.loadOutbox);
    },
    lQ = <T extends Entity>(sp: QuerySpec, { signal: sig }: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<T>> => {
      let { sc, wt, run } = SO.mkQ(sp), lim = sp.limit,
        load = async (cursor?: string) => {
          let g = gen, r = qs.has(q) && await safe(rd(cursor ? { ...sp, cursor } : sp, sig));
          if (r && okG(g) && qs.has(q)) wD(() => {
            if (cursor && lim != N && 'items' in r) lim += r.items.length;
            aRd(r, q, !!cursor); q.pb();
          });
        },
        comp = (): QueryResult<T> => {
          let map = new Map<EntityKey, Entity>(), pend = !1;
          for (let [k, v] of en) if (sOf(k) === sc) map.set(k, v);
          ovl((at, tg, p, k) => { if (k && sOf(k) === sc) { let nx = stepAt(map.get(k), tg, p, at); pend = !0; nx ? map.set(k, nx) : map.delete(k); } });
          let all = run<T>(map.values()), items = (q.it = lim == N ? all : all.slice(0, mx(0, lim | 0))) as T[], n = items.length,
            hasMore = all.length > n || !!q.hm, done = !!(q.ld && (raw === LV || mT)), has = !!(q.ld || all.length || pend);
          return {
            items, totalKnown: n, hasMore, asOfSeq: seq, nextCursor: hasMore ? q.cur : N,
            completeness: done ? 'complete' : raw === OF ? 'stale-offline' : !has && raw === 'hydrating' ? 'loading' : 'partial-cache',
            totalExact: done ? (!pend && q.tot != N ? q.tot : hasMore ? N : n) : N,
            loadMore: () => q.hm && q.cur ? load(q.cur) : safe(),
          };
        },
        q: LiveQuery = { sc, sp, wt, it: [], cur: N, tot: N, pb: () => { if (qs.has(q)) out.value = comp(); }, load },
        out = signal(untrack(comp), { equals: (a, b) => eq({ ...a, asOfSeq: 0, loadMore: 0 }, { ...b, asOfSeq: 0, loadMore: 0 }) });
      if (!cl && !sig.aborted) { qs.add(q); on(sig, 'abort', () => qs.delete(q), !0); if (raw === LV && !rsy) load(); }
      return out;
    },
    lC = <T>(id: string, g: string, r: () => T): ReadonlySignal<T> => ({
      get value() {
        if (!isTracking()) return r();
        let c = cs.get(id) ?? { g, r, s: signal<unknown>(0, {
          equals: eq,
          onWatched(init) { cs.set(id, c); init(r()); },
          onUnwatched() { if (cs.get(id) === c) cs.delete(id); },
        }) }, v = c.s.value;
        return cs.get(id) === c ? (v as T) : r();
      },
      peek: r,
    }),
    selE = <T>(k: EntityKey, f?: string): ReadonlySignal<T | undefined> =>
      lC(f === U ? k : `${k}\0${f}`, k, () => (f === U ? eAt(k) : fOf(eAt(k))?.[f]) as T | undefined),
    onUrl = () => batch(() => { for (let [k, [sig, fb]] of lc) if (k[0] === 'u') sig.value = rUrl(k.slice(1), fb); }),
    rmSl = (s: Slot) => pSl(s, N, !0).then(() => kick()),
    fin = async (s: Slot, nx: OutboxEntry | null, prev: OutboxEntry | null, idx: number, done: boolean, final: OutboxEntry, aid: string | undefined, wait: boolean, noK?: boolean) => {
      if (aid && aid !== s.e.clientOpId) al.set(aid, s.e.clientOpId);
      if (wait) { pSl(s, nx, done, final); return done ? s.e : wSl(s, !0); }
      if (!s.pw++) s.cp = prev;
      let id = apSl(s, nx, final);
      try { await wOb(); }
      catch (err) {
        if (!cl) sDeg = !0;
        if (aid && aid !== id) al.delete(aid);
        if (!--s.pw) {
          let cp = s.cp ?? N;
          if (cp && !sl.includes(s)) sl.splice(mn(idx, sl.length), 0, s);
          apSl(s, cp, cp ?? final);
          if (!cp) for (let w of s.ws.splice(0)) w[1](err);
        }
        throw err;
      }
      s.cp = nx; s.pw--;
      if (cl) die('E_DISPOSED');
      if (done) resW(s, nx ?? final);
      post({ tab, id, entry: nx, final });
      if (!s.pw && !done && !noK) kick();
      return nx ?? final;
    },
    wQ = async <T>(cid: string, fn: (s: Slot) => Promise<T>, ok: (s: Slot) => boolean = uns): Promise<T | typeof AS | { readonly ok: false; readonly reason: 'not_found' }> => {
      let s0 = eSl(cid), g = gen, run = async () => {
        if (stg?.loadOutbox && !stg.degraded) await recOb(g);
        if (!okG(g)) die('E_DISPOSED');
        let s = eSl(cid); if (s?.pw) { await safe(obW); s = eSl(cid); }
        return !s ? { ok: !1 as false, reason: 'not_found' as const } : ok(s) && !s.pw ? fn(s) : AS;
      };
      if (s0 && !ok(s0)) return AS;
      if (phase !== LV) return run();
      let r = await tLk(run);
      return r.acquired ? (kick(), r.value) : AS;
    },
    canAnn = (pv: Slot, ops: readonly CommitOp[]) => SO.canAnn(pv.e, ops, (k) => en.has(k) || !!eAt(k, pv), (id) => sl.some((o) => o.e.dependsOn.some((d) => can(d) === id))),
    sub = async (tx: MutateInput, wait: boolean): Promise<OutboxEntry> => {
      eSl();
      let cid = tx.clientOpId, ow = tx.door === OW, act = tx.action, ck = tx.coalesceKey, id = cid ?? mintUuidV7(now()), ex = fSl(id), dependsOn = [...new Set(tx.dependsOn)];
      if ((!tx.ops.length && !act) || (act && (!isS(act.kind) || !act.kind || !isO(act.payload))) || badB(tx.blobRefs) || (cid != N && !SO.okId(cid))) die('E_INVALID_OP');
      if (ow && raw !== LV) die(raw === AR ? 'E_AUTH_REQUIRED' : 'E_OFFLINE_ONE_WAY');
      if (ex) { if (wait) return isP(ex.e) ? wSl(ex) : ex.e; if (!hy) await ready; if (ex.pw) await obW; return ex.e; }
      if (dRk(dependsOn, id) > 8) die('E_CYCLE_DEP');
      let aP = !tx.preconditions && !ow && !act,
        mkE = (clientOpId: string, ds: readonly string[], pr: ReturnType<typeof prep>, createdAt: number): OutboxEntry => ({
          clientOpId, storeId, door: tx.door, dependsOn: ds, preconditions: pr.pre, ops: pr.ops, baseSnapshot: pr.base, status: QD, attempts: 0, createdAt,
          ...(act && { action: SC(act) }), ...(tx.blobRefs && { blobRefs: [...new Set(tx.blobRefs)] }),
          ...(tx.mergePolicy && { mergePolicy: tx.mergePolicy }), ...(ck && { coalesceKey: ck }),
          ...(tx.quiet !== U && { quiet: tx.quiet }), ...(tx.label !== U && { label: tx.label }),
        }),
        ann = (pv: Slot, i: number) => fin(pv, N, pv.e, i, !0, { ...pv.e, status: 'acked', ackSeq: seq }, id, wait);
      if (!ow && ck) {
        let i = fL((e) => e.coalesceKey === ck), pv = sl[i];
        if (pv && pv.e.door !== OW && uns(pv)) {
          let pe = pv.e, pid = pe.clientOpId, ds = [...new Set([...pe.dependsOn, ...dependsOn])].filter((d) => can(d) !== pid);
          if (dRk(ds, pid) > 8) die('E_CYCLE_DEP');
          let pr = prep(tx.ops, aP, tx.preconditions, pv);
          return !act && canAnn(pv, pr.ops) ? ann(pv, i) : fin(pv, mkE(pid, ds, pr, pe.createdAt), pe, i, !1, pe, id, wait);
        }
      }
      if (sl.length >= 1e4) die('E_OUTBOX_FULL');
      let pr = prep(tx.ops, aP, tx.preconditions);
      if (aP && !ck && !dependsOn.length && pr.ops.length === 1) {
        let k = oOf(pr.ops[0]!)[2], i = k ? fL((e) => e.ops.some((o) => oOf(o)[2] === k)) : -1, pv = sl[i], pe = pv?.e;
        if (pv && pe && pe.door !== OW && uns(pv) && !pe.action && !pe.coalesceKey && pe.ops.length === 1 && !pe.dependsOn.length) {
          if (canAnn(pv, pr.ops)) return ann(pv, i);
          let fd = SO.fold(pe, pr.ops[0]!, pr.base);
          if (fd) return fin(pv, fd, pe, i, !1, pe, id, wait);
        }
      }
      let s = mkS(mkE(id, dependsOn, pr, now()), !0);
      sl.push(s);
      return fin(s, s.e, N, sl.length - 1, !1, s.e, U, wait);
    };

  pub();
  url?.subscribe ? on(lSig, 'abort', url.subscribe(onUrl)) : on(url ? G : U, 'popstate', onUrl);
  if (ch) ch.onmessage = ({ data }: { readonly data: unknown }) => {
    let m = data as TabMsg;
    if (cl || !m || m.tab === tab) return;
    if (m.purge) return void api.purgeAll();
    if (m.key != N) return setL(m.key, m.val);
    let s = fSl(m.id) ?? fSl(m.entry?.clientOpId),
      nx = ret(m.entry || (m.final && !RK[m.final.status] ? m.final : N));
    if (s ? s !== inf : m.entry && nx) {
      let t = s ?? (sl[sl.length] = mkS(nx!)), fn = m.entry ?? m.final;
      if (m.na !== U) t.na = m.na; else if (nx && !nx.attempts) t.na = 0;
      pSl(t, nx, !m.entry || !isP(m.entry), fn, m.to, !1, fn && !RK[fn.status] ? buB(fn) : U);
    } else if (m.to && m.id && m.to !== m.id) al.set(m.id, m.to);
    m.entry?.status === IF ? (live() && armR(100)) : kick(!m.id && !m.entry && !!stg?.loadOutbox);
  };
  for (let [ev, fn] of [['online', onUp], ['offline', () => { if (!cl) setP(OF); }], ['pagehide', flushCheckpoint], ['pageshow', onUp]] as const) on(G, ev, fn);
  on(G.document, 'visibilitychange', () => G.document?.hidden ? flushCheckpoint() : onUp());

  let ready = safe(stg?.load(cfg.viewId)).then(async (d) => {
      let meta = d?.meta, stale = !!(meta && cfg.schemaVersion != N && meta.schemaVersion !== schemaVersion);
      if (stale && okG(0)) await safe(stg?.clearRemoteCache());
      if (!okG(0)) return;
      let early = sl.splice(0), eIds = new Set(early.map((s) => can(s.e.clientOpId))), dOb = early.length > 0;
      batch(() => {
        if (d) {
          for (let k of K(d.localPersisted)) if (!H(ldb, k)) setL(k, d.localPersisted[k]);
          if (!stale && (!meta || meta.storeId === storeId)) {
            if (meta) { storeUid = meta.storeUid ?? N; schemaVersion = meta.schemaVersion; seq = meta.lastSeq; lastSyncedAt = meta.lastSyncedAt ?? meta.updatedAt; ing.reset(meta.lastTxSeq); }
            for (let r of [...d.nodes, ...d.rows]) pEnt(r);
            for (let e of d.edges) pE(ed, e);
            p2 = !!d.fromBootSnapshot;
          }
          for (let e of d.outbox) if (e.storeId === storeId && !eIds.has(can(e.clientOpId)) && !fSl(e.clientOpId)) {
            let unk = e.door === OW && e.status === IF;
            if (unk) dOb = !0;
            sl.push(mkS(unk ? { ...e, status: UK } : e));
          }
        }
        for (let k of K(ldb)) if (ldb[k] === U) delete ldb[k];
        sl.push(...early); hy = !0; evict();
        if (retire()) dOb = !0;
        pub(!0); flV();
      });
      if (dOb) await safe(sOb());
      if (p2) qu.schedule('P2', async () => {
        let u = storeUid, f = await safe(stg!.load());
        if (!okG(0) || !p2) return;
        p2 = !1;
        if (f && storeUid === u) batch(() => {
          for (let r of [...f.nodes, ...f.rows]) { let k = kOf(r as OpBag)!; en.has(k) || dSq.has(k) || pEnt(r); }
          for (let e of f.edges) ed.has(SO.ek(e)) || pE(ed, e);
          evict(); flV();
        });
        cpD && armCp();
      });
      okG(0) && conn();
    }),
    api: StateController = {
      ready, sync, outbox,
      node: (id) => selE(`node:${id}`),
      nodeField: (id, f) => selE(`node:${id}`, f),
      row: (table, pk) => selE(kOf({ table, pk })!),
      rowField: (table, pk, f) => selE(kOf({ table, pk })!, f),
      edges: (id, dir = 'out', kind) => lC(`e:${id}\0${dir}\0${kind == N ? '*' : '=' + kind}`, 'e:' + id, () => SO.edges(id, dir, kind, ed, ovl)),
      query: lQ,
      queryTable: lQ,
      mutate: (tx) => sub(tx, !0),
      enqueue: (tx) => sub(tx, !1),
      editQueued: (cid, pt) => wQ(cid, async (s) => {
        let e = s.e, action = pt.payload !== U ? (e.action && isO(pt.payload) ? { kind: e.action.kind, payload: SC(pt.payload) } : die('E_INVALID_OP')) : e.action,
          rOps = pt.ops ? SO.keepIds(pt.ops, e.ops) : e.ops,
          deps = pt.dependsOn ? [...new Set(pt.dependsOn)] : e.dependsOn;
        if ((!rOps.length && !action) || badB(pt.blobRefs)) die('E_INVALID_OP');
        if (pt.dependsOn && dRk(deps, e.clientOpId) > 8) die('E_CYCLE_DEP');
        let pr = pt.ops ? prep(rOps, !1, pt.preconditions ?? e.preconditions, s) : { ops: e.ops, base: e.baseSnapshot, pre: pt.preconditions ? SC([...pt.preconditions]) : e.preconditions },
          nx: OutboxEntry = { ...e, ops: pr.ops, baseSnapshot: pr.base, preconditions: pr.pre, dependsOn: deps, ...(action && { action }), ...(pt.blobRefs && { blobRefs: [...new Set(pt.blobRefs)] }), ...(pt.label !== U && { label: pt.label }) };
        return { ok: !0 as true, entry: await fin(s, nx, e, 0, !1, e, U, !1, !0) };
      }),
      cancelQueued: (cid, opts) => {
        let ok = (o: Slot) => opts?.force ? o !== inf && o.e.status === QD : uns(o);
        return wQ(cid, async (s) => {
        let { drop, deps, busy } = SO.planDrop(sl, s.e.clientOpId, can, (o) => ok(o) && !o.pw);
        if (deps.length && !opts?.cascade) return { ok: !1 as false, reason: 'has_dependents' as const, dependents: deps };
        if (busy) return AS;
        let pv = [...sl], rm = sl.filter((o) => drop.has(o.e.clientOpId)),
          set = (ns: Slot[]) => { obV++; wD(() => { sl = ns; pub(!0); for (let o of rm) mOps(o.e.ops); mDep(); }); };
        set(sl.filter((o) => !drop.has(o.e.clientOpId)));
        try { await wOb(); } catch (err) { if (!cl) sDeg = !0; set([...pv, ...sl.filter((o) => !pv.includes(o))]); throw err; }
        if (cl) die('E_DISPOSED');
        for (let o of rm) { resW(o, o.e); post({ tab, id: o.e.clientOpId, entry: N, final: o.e }); }
        return { ok: !0 as true, cancelled: rm.map((o) => o.e) };
      }, ok);
      },
      registerActionExecutor(kind, fn, sig) {
        if (cl || sig?.aborted) return () => {};
        execs.set(kind, fn); kick();
        let rm = () => { if (execs.get(kind) === fn) execs.delete(kind); };
        on(sig, 'abort', rm, !0); return rm;
      },
      setActionsSettled(v = !0) { actDone = v; if (v) kick(); },
      retryNow() { if (!cl) { rstNa(); kick(!!stg?.loadOutbox); } },
      async resolveConflict(cid, choice) {
        let s = eSl(cid);
        if (!s || s.e.status !== 'conflict') return;
        if (choice === 'take-server') return rmSl(s);
        let cf = s.e.conflict, del = !!cf?.serverFields.__deleted, mg = choice === 'keep-mine' ? U : choice, src = mg ? mg.merged : s.e.ops.map((op) => {
          let [, p, k, pt] = oOf(op), sp = k ? sn.get(k) : U;
          return k && pt && (!en.has(k) || del) ? mkPut(p, mp((fOf(sp) ?? s.e.baseSnapshot[k]) ?? {}, pt, !p.patch), (sp as NodeRecord)?.tags) : op;
        });
        if (!src.length && !s.e.action) die('E_INVALID_OP');
        let { ops, base, pre } = prep(src, !s.e.action, U, !0),
          ap = mg && s.e.action && isO(mg.payload) ? { action: { kind: s.e.action.kind, payload: SC(mg.payload) } } : U;
        if (cf && pre.length === 1 && s.e.ops.length === 1) { let [, p, k] = oOf(pre[0]!); if (k === oOf(s.e.ops[0]!)[2]) pre = [SO.vPre(p, del ? 0 : mx(p.expected!, cf.serverVersion))]; }
        s.rb = 0;
        await qSl(s, { ops, baseSnapshot: base, preconditions: pre, ...ap }, !0);
      },
      dismissOp(cid) { let s = fSl(cid); if (!cl && s && RK[s.e.status] > 2 && RK[s.e.status] < 5) rmSl(s); },
      checkUnknown: async (cid) => { await probe(fSl(cid)); return fSl(cid)?.e; },
      async retryUnknown(cid) { let s = eSl(cid); return s?.e.status === UK ? ((s.own = !0), qSl(s, { createdAt: now() }, !0)) : s?.e; },
      resumeAuth() { if (!cl && raw === AR) { rstNa(); setP(RC); conn(); } },
      local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fb: T): Signal<T> {
        let c = scope[0]!, h = lc.get(c + key);
        if (!h) { let def = SC(fb); lc.set(c + key, h = [signal(c === 'p' && ldb[key] !== U ? ldb[key]! : c === 'u' ? rUrl(key, def) : def, { equals: eq }), def]); }
        let [sig, def] = h;
        return {
          get value() { return sig.value as T; },
          set value(val: T) {
            let cp = SC(val), sv = eq(cp, def) ? U : cp;
            sig.value = cp;
            if (c === 'p') { setL(key, sv, !hy); if (!cl) { safe(stg?.saveLocal(key, sv)).then(() => { if (!cl && stg?.degraded) pub(); }); post({ tab, key, val: sv }); } }
            else if (c === 'u' && !cl) url?.write(key, sv === U ? N : isS(def) && isS(sv) ? sv : JSON.stringify(sv));
          },
          peek: () => sig.peek() as T,
        };
      },
      flushCheckpoint,
      async purgeAll() {
        batch(() => { wipe(!0); setP(OF); });
        try { G.sessionStorage?.clear(); } catch {}
        await safe(stg?.purge()); await safe(cfg.onPurge?.());
      },
      dispose() {
        if (cl > 1) return;
        cl = 2; life.abort(); qs.clear(); cs.clear(); wipe(); ing.dispose(); stg?.close();
        if (!cfg.queue) qu.dispose();
      },
    };
  return api;
}
