// Three-stratum (remote | pending | local) domain-free local-first state & causal-DAG outbox (ui/SPEC.md §4.3-§4.4).

import { type ReadonlySignal, type Signal, batch, isTracking, signal, untrack } from './reactive.js';
import { type Queue, createQueue } from './queue.js';

export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue };
export type JsonObject = { readonly [k: string]: JsonValue };
export type SqlScalar = string | number | boolean | null;
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`;

export interface NodeRecord {
  readonly id: string; readonly tags: readonly string[]; readonly owner: string;
  readonly body: JsonObject; readonly version: number; readonly updated_at: number; readonly deleted?: boolean;
}
export interface EdgeRecord { readonly src: string; readonly dst: Handle; readonly kind: string; readonly created_at: number; }
export interface TableRowRecord {
  readonly table: string; readonly pk: string | number;
  readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number;
}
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
export type Precondition =
  | { readonly NodeVersion: { readonly id: string; readonly expected: number } }
  | { readonly EdgeExists: { readonly src: string; readonly dst: Handle; readonly kind?: string; readonly exists: boolean } }
  | { readonly TableVersion: { readonly table: string; readonly pk: SqlScalar; readonly expected: number } };
export type CommitOp =
  | { readonly PutNode: { readonly id?: string; readonly tags?: readonly string[]; readonly body: JsonObject } }
  | { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } }
  | { readonly DeleteNode: { readonly id: string } }
  | { readonly AddTags: { readonly id: string; readonly tags: readonly string[] } }
  | { readonly RemoveTags: { readonly id: string; readonly tags: readonly string[] } }
  | { readonly PutEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } }
  | { readonly DeleteEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } }
  | { readonly EmitEvent: { readonly kind: string; readonly target: string; readonly payload?: JsonObject } }
  | { readonly TablePut: { readonly table: string; readonly pk: SqlScalar; readonly values: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } }
  | { readonly TablePatch: { readonly table: string; readonly pk: SqlScalar; readonly fields: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } }
  | { readonly TableDelete: { readonly table: string; readonly pk: SqlScalar; readonly silent?: boolean } };

export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown';
export type CommitErrorKind = 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend';
export type OpStatusKind = 'pending' | 'committed' | 'rejected' | 'unknown';
export interface OutboxEntry {
  readonly clientOpId: string; readonly storeId: string; readonly door: 'two-way' | 'one-way';
  readonly dependsOn: readonly string[]; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[];
  readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>; readonly status: PendingStatus;
  readonly ackSeq?: number; readonly attempts: number; readonly createdAt: number;
  readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string };
  readonly error?: { readonly kind: CommitErrorKind; readonly message: string };
}
export type SyncPhase = 'hydrating' | 'live' | 'reconnecting' | 'offline';
export interface SyncStatus {
  readonly storeId: string; readonly phase: SyncPhase; readonly lastSeq: number;
  readonly pendingCount: number; readonly conflictCount: number; readonly unknownCount: number;
  readonly uiUpdateAvailable: string | null; readonly authRequired?: boolean;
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
  readonly status: OpStatusKind | 'not_found'; readonly committed?: boolean;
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
  readonly lastSeq: number; readonly lastTxSeq: number; readonly updatedAt: number;
}
export interface PersistedCacheDump {
  readonly meta: PersistedMeta | null; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[];
  readonly edges: readonly EdgeRecord[]; readonly outbox: readonly OutboxEntry[]; readonly localPersisted: Readonly<Record<string, JsonValue>>;
}
export interface StateStorage {
  load(): Promise<PersistedCacheDump>;
  saveCheckpoint(cp: { readonly meta: PersistedMeta; readonly nodes: readonly NodeRecord[]; readonly rows: readonly TableRowRecord[]; readonly edges: readonly EdgeRecord[] }): Promise<void>;
  saveOutbox(entries: readonly OutboxEntry[]): Promise<void>;
  saveLocal(key: string, value: JsonValue | undefined): Promise<void>;
  clearRemoteCache(): Promise<void>;
  purge(): Promise<void>;
  close(): void;
}
export interface LockProvider { withLock<T>(name: string, timeoutMs: number, fn: () => Promise<T>): Promise<T>; }
export interface TabChannel { onmessage: ((ev: { readonly data: unknown }) => void) | null; postMessage(msg: unknown): void; close(): void; }
export interface UrlAdapter { read(key: string): string | null; write(key: string, value: string | null): void; subscribe?(cb: () => void): () => void; }
export type ConflictChoice = 'keep-mine' | 'take-server' | { readonly merged: readonly CommitOp[] };
export interface MutateInput {
  readonly clientOpId?: string; readonly door: 'two-way' | 'one-way';
  readonly dependsOn?: readonly string[]; readonly preconditions?: readonly Precondition[]; readonly ops: readonly CommitOp[];
}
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
  resolveConflict(clientOpId: string, choice: ConflictChoice): Promise<void>;
  dismissOp(clientOpId: string): void;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T>;
}
export interface StateController extends UiState {
  readonly ready: Promise<void>;
  checkUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  resumeAuth(): void;
  flushCheckpoint(): Promise<void>;
  purgeAll(): Promise<void>;
  dispose(): void;
}
export interface StateOptions {
  readonly transport: SyncTransport; readonly storeId?: string; readonly schemaVersion?: number;
  readonly currentUiVersion?: string; readonly queue?: Queue; readonly storage?: StateStorage | null;
  readonly locks?: LockProvider; readonly channelFactory?: ((name: string) => TabChannel | null) | null;
  readonly url?: UrlAdapter | null; readonly maxRecords?: number; readonly retryBaseMs?: number;
  readonly reconnectMaskMs?: number; readonly gapHoldMs?: number; readonly checkpointDebounceMs?: number;
  readonly onPurge?: () => void | Promise<void>; readonly now?: () => number; readonly random?: () => number;
}
export type StateErrorCode = 'E_OFFLINE_ONE_WAY' | 'E_INVALID_OP' | 'E_CYCLE_DEP' | 'E_OUTBOX_FULL' | 'E_AUTH_REQUIRED' | 'E_DISPOSED';
export class StateError extends Error {
  readonly code!: StateErrorCode;
  constructor(code: StateErrorCode) { super(code); this.code = code; }
}

type Entity = NodeRecord | TableRowRecord;
type OpBag = {
  id?: string; tags?: readonly string[]; body?: JsonObject; patch?: JsonObject;
  src?: string; dst?: Handle; kind?: string; edgeKind?: string; table?: string; pk?: SqlScalar;
  values?: Readonly<Record<string, SqlScalar>>; fields?: Readonly<Record<string, SqlScalar>>; expected?: number;
};
type Slot = {
  e: OutboxEntry; rb: number; na: number; own?: boolean | undefined;
  ws: Array<[(entry: OutboxEntry) => void, (err: unknown) => void]>;
};
type TabMsg = {
  tab: string; id?: string; entry?: OutboxEntry | null; final?: OutboxEntry;
  to?: string | undefined; key?: string; val?: JsonValue | undefined; purge?: true;
};
type LiveQuery = {
  sc: string; sp: QuerySpec; wt?: Set<string> | undefined; it: Entity[];
  ld?: boolean; hm?: boolean; cur: string | null; tot: number | null;
  pb(): void; load(cursor?: string): Promise<void>;
};
type DeltaEv = Extract<InboundSyncEvent, { kind: 'delta' }>;
type Timer = ReturnType<typeof setTimeout>;

const U = undefined, N = null, G = globalThis, O = Object, K = O.keys, H = O.hasOwn, SC = structuredClone, isA = Array.isArray, mx = Math.max, mn = Math.min,
  OW = 'one-way' as const, AR = 'auth_required' as const, GE = 'gap_exceeded' as const, SH = 'schema_changed' as const, TC = 'store_changed' as const,
  PC = 'precondition' as const, RC = 'reconnecting' as const, UK = 'unknown' as const, OF = 'offline' as const, IF = 'inflight' as const, QD = 'queued' as const, LV = 'live' as const,
  RK: Record<PendingStatus, number> = { acked: 0, queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 },
  CM: Record<string, number> = { lt: 1, eq: 2, lte: 3, gt: 4, ne: 5, gte: 6 },
  safe = <T>(p?: Promise<T> | void) => Promise.resolve(p).catch(() => U),
  clr = (t?: Timer) => (clearTimeout(t), U),
  die = (c: StateErrorCode): never => { throw new StateError(c); },
  isS = (v: unknown): v is string => typeof v === 'string',
  isO = (v: unknown): v is Record<string, JsonValue> => !!v && typeof v === 'object' && !isA(v),
  fOf = (v?: Entity) => ((v as NodeRecord)?.body ?? (v as TableRowRecord)?.fields) as JsonObject | undefined,
  kOf = (p: OpBag): EntityKey | undefined => p.table != N ? `row:${p.table}:${JSON.stringify(p.pk)}` : p.id ? `node:${p.id}` : U,
  sOf = (k?: string) => k?.[0] === 'n' ? '*' : k?.[0] === 'r' ? k.slice(4, k.indexOf(':', 4)) : '',
  eq = (a: unknown, b: unknown): boolean => {
    if (O.is(a, b)) return !0;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || isA(a) !== isA(b)) return !1;
    let ka = K(a);
    return ka.length === K(b).length && ka.every((k) => H(b, k) && eq((a as JsonObject)[k], (b as JsonObject)[k]));
  },
  oOf = (op: object): [string, OpBag, EntityKey | undefined, JsonObject | undefined] => {
    let t = K(op)[0]!, p = (op as Record<string, OpBag>)[t]!;
    return [t, p, kOf(p), (p.patch ?? p.fields) as JsonObject | undefined];
  },
  mkPut = (p: OpBag, d: unknown, tags?: readonly string[]): CommitOp => p.table != N
    ? { TablePut: { table: p.table, pk: p.pk!, values: d as Record<string, SqlScalar> } }
    : { PutNode: { id: p.id!, ...(tags?.length && { tags }), body: d as JsonObject } },
  vPre = (p: OpBag, expected: number): Precondition => p.table != N
    ? { TableVersion: { table: p.table, pk: p.pk!, expected } }
    : { NodeVersion: { id: p.id!, expected } },
  pick = (s: JsonObject | undefined, m: JsonObject, out: Record<string, JsonValue> = {}): Record<string, JsonValue> => {
    if (s) for (let k of K(m)) if (H(s, k)) out[k] = s[k]!;
    return out;
  },
  // RFC 7396 JSON Merge Patch; `cp` retains null tombstones and refuses scalar->object folds.
  mp = (t: JsonValue, p: JsonValue, cp?: boolean): JsonValue | undefined => {
    if (!isO(p)) return p;
    let out: Record<string, JsonValue> = isO(t) ? { ...t } : {};
    for (let k of K(p)) {
      let v = p[k]!;
      if (!cp && v === N) delete out[k];
      else if (!isO(v)) out[k] = v;
      else if (cp && !isO(out[k])) { if (H(out, k)) return; out[k] = v; }
      else { let m = mp(out[k]!, v, cp); if (!m) return; out[k] = m; }
    }
    return out;
  },
  tOrd = (v: SqlScalar) => v === N ? 0 : ' bns'.indexOf((typeof v)[0]!),
  cmp = (a: SqlScalar, b: SqlScalar) => tOrd(a) - tOrd(b) || +(a! > b!) - +(a! < b!),
  step = (cur: Entity | undefined, tg: string, p: OpBag, updated_at: number, version = cur?.version ?? 0): Entity | undefined => {
    if (/delete/i.test(tg)) return;
    let tags = p.tags && normalizeTags(p.tags), n = cur as NodeRecord | undefined, row = p.values ?? p.fields;
    if (p.body) return { id: p.id!, tags: tags ?? n?.tags ?? [], owner: n?.owner ?? '', body: p.body, version, updated_at };
    if (row) return (p.values || cur) && { table: p.table!, pk: p.pk as string | number, fields: { ...(p.fields && fOf(cur)), ...row } as Record<string, SqlScalar>, version };
    if (p.patch) return n && { ...n, body: mp(n.body, p.patch) as JsonObject, version, updated_at };
    return n && tags ? { ...n, tags: tg === 'set_tags' ? tags : tg === 'AddTags' ? normalizeTags([...n.tags, ...tags]) : n.tags.filter((t) => !tags.includes(t)), version, updated_at } : U;
  },
  stepAt = (c: Entity | undefined, tg: string, p: OpBag, at: number) => step(c, tg, p, mx((c as NodeRecord)?.updated_at ?? 0, at)),
  mkS = (e: OutboxEntry, own?: boolean): Slot => ({ e, rb: 0, na: 0, own, ws: [] }),
  pad = (n: number, w: number) => n.toString(16).padStart(w, '0');
let lMs = 0, lSq = 0;

export function mintUuidV7(ms = Date.now()): string {
  let t = mx(0, Math.trunc(ms)), r = crypto.randomUUID();
  if (t > lMs) { lMs = t; lSq = parseInt(r.slice(15, 18), 16); }
  else if (!(lSq = (lSq + 1) & 0xfff)) lMs++;
  let h = pad(lMs, 12);
  return `${h.slice(0, 8)}-${h.slice(8)}-7${pad(lSq, 3)}${r.slice(18)}`;
}

export function normalizeTags(tags: readonly string[]): string[] {
  let out = new Set<string>();
  for (let r of tags) {
    let s = r.toLowerCase().replace(/-?\s+-?/g, '-').replace(/^-+|-+$/g, '');
    if (s.length <= 128 && !s.includes('://') && /^[\w./-]+(::?[\w./-]+)*$/.test(s)) out.add(s);
  }
  return [...out].sort();
}

export const applyMergePatch = (t: JsonValue, p: JsonValue): JsonValue => mp(t, p)!;

export function sqlLike(t: string, p: string): boolean {
  let i = 0, j = 0, s = -1, m = 0;
  while (i < t.length) {
    if (p[j] === '%') { s = j++; m = i; }
    else if (p[j] === '\\' ? t[i] === p[++j] : p[j] === '_' || t[i] === p[j]) { i++; j++; }
    else if (s < 0) return !1;
    else { j = s + 1; i = ++m; }
  }
  while (p[j] === '%') j++;
  return j === p.length;
}

export function createState(cfg: StateOptions): StateController {
  let { transport: tr, storeId = 'default', storage: stg, now = Date.now, random: rnd = Math.random } = cfg,
    url: UrlAdapter | null = cfg.url !== U ? cfg.url : G.location ? {
      read: (k) => new URL(location.href).searchParams.get(k),
      write(k, v) { let u = new URL(location.href); v == N ? u.searchParams.delete(k) : u.searchParams.set(k, v); history.replaceState(history.state, '', u); },
    } : N,
    qu = cfg.queue ?? createQueue(), tab = mintUuidV7(now()), life = new AbortController(), lSig = life.signal,
    sl: Slot[] = [], qs = new Set<LiveQuery>(),
    en = new Map<EntityKey, Entity>(), sn = new Map<EntityKey, Entity>(), ed = new Map<string, EdgeRecord>(), dSq = new Map<EntityKey, number>(),
    al = new Map<string, string>(), lc = new Map<string, [Signal<JsonValue>, JsonValue]>(),
    cs = new Map<string, { g: string; s: Signal<unknown>; r(): unknown }>(),
    rBuf: DeltaEv[] = [], hyd = new Map<string, number>(),
    outbox = signal<readonly OutboxEntry[]>([]), sync = signal<SyncStatus>(N!, { equals: eq }),
    cn = `imp-state:${storeId}`,
    ch = cfg.channelFactory === U ? (G.BroadcastChannel ? new BroadcastChannel(cn) : N) : cfg.channelFactory?.(cn) ?? N,
    ldb: Record<string, JsonValue> = O.create(N), storeUid: string | null = N, uiUp: string | null = N,
    schemaVersion = cfg.schemaVersion ?? 1, gen = 0, seq = 0, cl = 0,
    cpD = !1, hy = !1, drn = !1, drn2 = !1, rem = !1, rFail = !1,
    raw: SyncPhase | 'auth_required' = 'hydrating', phase: SyncPhase = raw,
    mT: Timer | undefined, rT: Timer | undefined, cT: Timer | undefined, rsy: Promise<void> | undefined,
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
    wSl = (s: Slot, run?: boolean) => new Promise<OutboxEntry>((res, rej) => { s.ws.push([res, rej]); if (run) kick(); }),
    rUrl = (k: string, fb: JsonValue): JsonValue => {
      let v = url?.read(k);
      try { return v == N || isS(fb) ? (v ?? fb) : (JSON.parse(v) as JsonValue); } catch { return fb ?? v!; }
    },
    pub = (ob?: boolean) => {
      if (ob) outbox.value = sl.map((s) => s.e);
      let pendingCount = 0, conflictCount = 0, unknownCount = 0;
      for (let { e } of sl) {
        let r = RK[e.status];
        r > 4 ? conflictCount++ : r > 3 ? unknownCount++ : r && pendingCount++;
      }
      sync.value = { storeId, phase, lastSeq: seq, pendingCount, conflictCount, unknownCount, uiUpdateAvailable: uiUp, authRequired: raw === AR };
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
    ovl = (fn: (at: number, tg: string, p: OpBag, k?: EntityKey) => void) => {
      for (let { e } of sl) if (e.door !== OW && RK[e.status] < 3 && (RK[e.status] > 0 || seq < e.ackSeq!) && dRk(e.dependsOn, e.clientOpId) < 3) {
        for (let op of e.ops) { let [tg, p, k] = oOf(op); fn(e.createdAt, tg, p, k); }
      }
    },
    eAt = (key: EntityKey): Entity | undefined => {
      let c = en.get(key);
      ovl((at, tg, p, k) => { if (k === key) c = stepAt(c, tg, p, at); });
      return c;
    },
    mE = (s: string, d: Handle) => { dt?.add('e:' + s).add('e:' + d).add('e:' + d.replace(/^node:/, '')); },
    pE = (m: Map<string, EdgeRecord>, e: EdgeRecord) => { m.set(`${e.src}\0${e.kind}\0${e.dst}`, e); if (m === ed) mE(e.src, e.dst); },
    rmE = (m: Map<string, EdgeRecord>, s: string, d?: Handle, kd?: string) => {
      for (let [k, e] of m) if (d ? e.src === s && e.dst === d && (kd == N || e.kind === kd) : e.src === s || e.dst === 'node:' + s) {
        m.delete(k); if (m === ed) mE(e.src, e.dst);
      }
    },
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
            let ref = 'node:' + p.id;
            for (let e of ed.values()) if (e.src === p.id || e.dst === ref) mE(e.src, e.dst);
            for (let o of sl) for (let x of o.e.ops) { let ep = oOf(x)[1]; if (ep.src === p.id || ep.dst === ref) mE(ep.src!, ep.dst!); }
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
    sOb = () => hy && !cl && safe(stg?.saveOutbox(sl.map((s) => s.e))),
    pSl = async (s: Slot, nx: OutboxEntry | null, done?: boolean, final = s.e, to?: string, bc = !0) => {
      let { ops, clientOpId: id } = s.e;
      wD(() => {
        if (nx) s.e = nx; else { let i = sl.indexOf(s); if (i >= 0) sl.splice(i, 1); s.e = final; }
        if (to && to !== id) al.set(id, to);
        pub(!0); mOps(ops); if (nx) mOps(nx.ops);
        for (let o of sl) if (o.e.dependsOn.length) mOps(o.e.ops);
      });
      if (done) for (let [res] of s.ws.splice(0)) res(nx ?? final);
      if (bc) post({ tab, id, entry: nx, final, to });
      await sOb();
    },
    uSl = (s: Slot, pt: Partial<OutboxEntry>, done?: boolean) => { let f: OutboxEntry = { ...s.e, ...pt }; return pSl(s, done ? ret(f) : f, done, f); },
    aSl = (s: Slot, ackSeq = s.e.ackSeq ?? seq) => uSl(s, { status: 'acked', ackSeq }, !0),
    xSl = (s: Slot, kind: CommitErrorKind, message: string = kind, conflict?: OutboxEntry['conflict']) =>
      uSl(s, { status: conflict ? 'conflict' : 'failed', ...(conflict && { conflict }), error: { kind, message } }, !0),
    qSl = async (s: Slot, pt: Partial<OutboxEntry>, wait?: boolean) => {
      let { ackSeq: _a, conflict: _c, error: _e, ...rest } = s.e, id = mintUuidV7(now());
      s.na = 0;
      await pSl(s, { ...rest, status: QD, attempts: 0, ...pt, clientOpId: id }, !1, s.e, id);
      return wait && live() && !dRk(s.e.dependsOn, s.e.clientOpId) ? wSl(s, !0) : s.e;
    },
    pEnt = (rec: Entity, sel?: boolean, asOf?: number) => {
      let k = kOf(rec as OpBag)!, pv = en.get(k);
      if ((asOf && asOf < dSq.get(k)!) || pv?.version! > rec.version!) return;
      if ((rec as NodeRecord).deleted) return dE(k);
      let isN = 'body' in rec, val = SC(rec);
      if (isN) (val as unknown as { tags: string[] }).tags = normalizeTags((rec as NodeRecord).tags);
      let a = fOf(pv), b = fOf(val)!, pn = pv as NodeRecord, vn = val as NodeRecord;
      en.delete(k); en.set(k, val);
      mK(k, a && (!isN || (pn.owner === vn.owner && eq(pn.tags, vn.tags)))
        ? (sel ? K(b).filter((f) => !eq(a[f], b[f])) : eq(pv, val) ? [] : ['']) : U, sel);
    },
    evict = () => {
      let cap = cfg.maxRecords ?? 1e4, pin = new Set<string | undefined>();
      for (let s of sl) for (let op of s.e.ops) pin.add(oOf(op)[2]);
      for (let k of sn.keys()) if (!pin.has(k)) sn.delete(k);
      for (let k of dSq.keys()) if (dSq.size > cap) dSq.delete(k); else break;
      if (en.size <= cap) return;
      for (let c of cs.values()) pin.add(c.g);
      for (let q of qs) for (let i of q.it) pin.add(kOf(i as OpBag));
      for (let k of en.keys()) if (en.size > cap && !pin.has(k)) en.delete(k);
    },
    flushCheckpoint = async () => {
      cT = clr(cT);
      if (!cpD || !stg || !hy || cl) return;
      cpD = !1;
      let nodes: NodeRecord[] = [], rows: TableRowRecord[] = [];
      for (let v of en.values()) (('body' in v ? nodes : rows) as Entity[]).push(v);
      await safe(stg.saveCheckpoint({ meta: { storeId, storeUid, schemaVersion, lastSeq: seq, lastTxSeq: ing.lastTxSeq, updatedAt: now() }, nodes, rows, edges: [...ed.values()] }));
    },
    armCp = () => {
      if (stg && hy && !cl) { cpD = !0; cT ??= setTimeout(() => { cT = U; qu.schedule('P2', flushCheckpoint, { key: 'cp:' + storeId }); }, cfg.checkpointDebounceMs ?? 1e3); }
    },
    retire = (echo?: readonly string[]) => {
      let any = !1;
      for (let s of [...sl]) {
        let r = RK[s.e.status];
        if ((!r && seq >= s.e.ackSeq!) || (echo?.includes(s.e.clientOpId) && (!r || r === 4 || (r === 2 && s !== inf)))) { any = !0; void aSl(s); }
      }
      return any;
    },
    tOk = (s: NodeQuerySpec, ts: readonly string[]) =>
      (!s.tags || s.tags.every((t) => ts.includes(t))) && (!s.anyTags?.length || s.anyTags.some((t) => ts.includes(t))) && !s.excludeTags?.some((t) => ts.includes(t)),
    aRd = (r: TransportReadResult, q?: LiveQuery, pg?: boolean) => {
      if ('items' in r) {
        for (let i of r.items) pEnt(i, !1, r.asOfSeq);
        if (q) { q.ld = !0; q.hm = r.hasMore; q.cur = r.nextCursor; if (!pg || r.totalExact != N) q.tot = r.totalExact; }
      } else if ('node' in r) { if (r.node) pEnt(r.node, !1, r.asOfSeq); }
      else if ('edges' in r) for (let e of r.edges) pE(ed, e);
    },
    runH = (hk: string, g: number, fn: () => Promise<unknown>) => {
      let n = hyd.get(hk); hyd.set(hk, n ? 2 : 1);
      if (!n) void fn().finally(() => { let m = hyd.get(hk)! > 1; hyd.delete(hk); if (m && okG(g)) runH(hk, g, fn); });
    },
    fill = (q: TransportReadQuery, g: number) => safe(rd(q)).then((r) => { if (r && okG(g)) wD(() => aRd(r), !0); }),
    pushD = (d: DeltaEv) => ing.push({ txSeq: d.txSeq, lastSeq: d.lastSeq, payload: d }),
    ldAll = () => { for (let q of qs) if (!q.ld) void q.load(); },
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
        seq = mx(seq, ev.lastSeq);
        retire(ev.echoedOpIds) ? kick() : pub();
        qu.schedule('P2', evict, { key: 'ev:' + storeId }); armCp();
      }, !0),
    }),
    probe = async (s?: Slot, g = gen) => {
      const id = s?.e.clientOpId, r = id && atSl(g, s, id, 4) && await safe(tr.probeOp?.(storeId, id, lSig));
      if (r && atSl(g, s, id, 4) && r.status !== 'pending' && r.status !== UK) {
        await (r.committed || r.status === 'committed' ? aSl(s, r.seq ?? r.headSeq) : xSl(s, 'backend', r.error ?? r.status));
      }
    },
    resume = (g = gen) => { for (let s of sl) void probe(s, g); kick(); },
    resync = (reason: ResyncReason, nUid?: string, head = 0, tx?: number, fH?: boolean, nSc?: number | null) => {
      let g = gen;
      if (reason !== GE) rBuf.length = 0;
      let run: Promise<void> = (rsy ?? safe()).then(async () => {
        if (!okG(g)) return;
        let chg = reason === TC, seen = new Set<string>(), qL = [...qs], reqs: TransportReadQuery[] = [], sAdv = nSc != N && nSc !== schemaVersion;
        if (chg) for (let s of [...sl]) if (RK[s.e.status] < 3) await xSl(s, PC, reason, { serverVersion: 0, serverFields: {}, reason });
        if (!okG(g)) return;
        for (let { sp, sc } of qL) {
          if (sp.limit == N && (sp.kind === 'nodes' ? !sp.tags?.length && !sp.anyTags?.length && !sp.excludeTags?.length && sp.owner == N : !sp.filters?.length)) seen.add(sc);
          reqs.push(sp);
        }
        for (let { g: gr } of cs.values()) {
          if (gr[0] === 'n' && seen.has('*')) continue;
          let k = gr[0] === 'r' ? sOf(gr) : gr;
          if (!seen.has(k) && seen.add(k)) {
            if (gr[0] === 'e') for (let dir of ['out', 'in'] as const) reqs.push({ kind: 'edges', nodeId: k.slice(2), dir });
            else reqs.push(gr[0] === 'n' ? { kind: 'node', id: k.slice(5) } : { kind: 'table', table: k });
          }
        }
        let got = await safe(Promise.all(reqs.map((r) => rd(r))));
        if ((chg || reason === SH) && (got || chg) && okG(g)) await safe(stg?.clearRemoteCache());
        if (!okG(g)) return;
        if (rFail = !got) { for (let q of qs) { q.ld = !1; q.tot = N; } if (!chg) return flV(N); }
        let pSeq = seq, pUid = storeUid;
        batch(() => {
          if (nUid) storeUid = nUid;
          if (got && sAdv) schemaVersion = nSc!;
          en.clear(); ed.clear(); dSq.clear();
          let rs = got ? got.map((r, i) => (aRd(r, qL[i]), r.asOfSeq)) : [];
          seq = got ? mx(reason === GE ? seq : 0, head, rs.length ? mn(...rs) : 0) : head;
          if (fH && raw !== OF && raw !== AR) { mT = clr(mT); raw = phase = LV; }
          retire(); pub(); flV();
        });
        let bt = tx ?? seq, same = seq === pSeq && storeUid === pUid,
          rec = reason === SH ? !fH && got && sAdv : (!fH || !same) && !(reason === 'cursor_ahead' && same && seq > head);
        ing.reset(bt);
        if (rsy === run) for (let d of rBuf.splice(0)) if (d.txSeq > bt && (tx != N || d.txSeq === d.lastSeq)) pushD(d);
        if (tx == N && rec) conn();
        evict(); armCp();
        if (fH && (tx != N || !rec)) resume(g);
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
        batch(() => { setP(LV); for (let q of qs) q.ld ? q.pb() : void q.load(); });
        armCp(); resume(g);
      }, ac.signal);
    },
    prep = (src: readonly CommitOp[], aPre: boolean, exp?: readonly Precondition[], rOnly?: boolean) => {
      let ops: CommitOp[] = [], base: Record<EntityKey, JsonObject> = {}, pre = exp ? SC([...exp]) : [], seen = new Set<EntityKey>();
      for (let ro of src) {
        let op = SC(ro), [tg, p, k, pt] = oOf(op);
        if (tg === 'PutNode' && !p.id) { p = { ...p, id: mintUuidV7(now()) }; op = mkPut(p, p.body, p.tags); k = `node:${p.id}`; }
        ops.push(op);
        if (!k) continue;
        let rm = en.get(k), cur = rOnly ? rm : eAt(k);
        if (pt) { if (cur) sn.set(k, cur); base[k] = pick(fOf(cur), pt, { ...base[k] }); }
        else if (p.tags && !p.body) base[k] = { ...base[k], __tags: (cur as NodeRecord)?.tags ?? [] };
        if (aPre && !seen.has(k) && seen.add(k)) pre.push(vPre(p, rm?.version ?? 0));
      }
      return { ops, base, pre };
    },
    drain = async (g: number) => {
      while (live() && g === gen) {
        let t = now(), na = Infinity, s: Slot | undefined;
        for (let r of sl) {
          let e = r.e, st = RK[e.status], ow = e.door === OW;
          if ((st === 1 || st === 2) && ((ow && st === 2) || ((!ow || (r.own && !e.attempts)) && !dRk(e.dependsOn, e.clientOpId)))) {
            if (r.na <= t) { s = r; break; }
            na = mn(na, r.na);
          }
        }
        rT = clr(rT);
        if (!s) { if (na < Infinity) rT = setTimeout(kick, na - t); return; }
        let e = s.e, id = e.clientOpId, ow = e.door === OW, age = t - e.createdAt,
          hUnk = async (dp = !0) => { await uSl(s, { status: UK }, !0); if (dp) await probe(s, g); };
        if (ow && e.status === IF) { await hUnk(); continue; }
        if (ow && age > 9e5) { await xSl(s, 'validation', 'stale'); continue; }
        let pre = !ow && !e.attempts && !e.preconditions.length && age > 864e5 ? prep(e.ops, !0, U, !0).pre : e.preconditions;
        inf = s;
        await uSl(s, { preconditions: pre, status: IF, attempts: e.attempts + 1 });
        let res = atSl(g, s, id) && await tr.commit({ storeId, clientOpId: id, preconditions: pre, ops: e.ops }, lSig)
          .catch((err): TransportCommitResult => ({ ok: !1, kind: 'network', message: String(err), sent: !0 }));
        inf = U;
        if (!res || !atSl(g, s, id)) continue;
        if (res.ok) { await aSl(s, res.headSeq); continue; }
        if (res.kind === PC) {
          let { serverNode: sN, serverRow: sR } = res, nPre: Precondition[] = [],
            conv = !ow, sv = res.serverVersion ?? 0, sf: JsonObject | null = N, reason = res.message || 'conflict', reb = !1;
          wD(() => { if (sN) pEnt(sN); if (sR) pEnt(sR); });
          for (let op of e.ops) {
            let [tg, p, k, pt] = oOf(op), tL = !pt && !p.body && p.tags, p0 = pre.length === 1 ? oOf(pre[0]!) : U,
              del = !!k && e.ops.length === 1 && (k[0] === 'n' ? sN : sR) === N && (res.serverVersion === 0 || (p0?.[0].endsWith('Version') && p0[2] === k));
            if (k?.[0] === 'n' && !del && sN?.id !== p.id) {
              let r = await safe(rd({ kind: 'node', id: p.id! }));
              if (!atSl(g, s, id)) return;
              if (r && 'node' in r) r.node && !r.node.deleted ? wD(() => pEnt(r.node!)) : (del = !0);
            }
            if (del) wD(() => dE(k!));
            let rec = k && !del ? en.get(k) : U, sb = fOf(rec), bs = k ? e.baseSnapshot[k] : U, st = (rec as NodeRecord)?.tags,
              stR = k?.[0] === 'r' && sR === U && (res.serverVersion ?? 0) > (rec?.version ?? 0);
            sv = stR ? res.serverVersion! : (rec?.version ?? (del ? 0 : sv));
            let ok = !ow && !stR && !!sb && (pt
              ? K(pt).every((f) => eq(sb[f], p.patch && pt[f] === N ? U : mp(sb[f]!, pt[f]!)) || ((conv = !1), eq(bs?.[f], sb[f])))
              : !!tL && normalizeTags(tL).every((z) => (tg === 'AddTags') === st.includes(z) || ((conv = !1), !!(bs?.__tags as string[])?.includes(z) === st.includes(z))));
            if (!ok) { sf = !sb ? (p.body || p.values ? {} : ((reason = 'deleted'), { __deleted: !0 })) : pt ? pick(sb, pt) : tL ? { tags: st } : sb; break; }
          }
          if (!atSl(g, s, id)) return;
          if (!sf && conv) { await aSl(s); continue; }
          if (!sf && s.rb < 2) for (let c of pre) {
            let [ct, cb, ck] = oOf(c), v = ck && ct.endsWith('Version') ? en.get(ck)?.version ?? cb.expected! : -1;
            if (v < 0) { reb = !1; break; }
            if (v !== cb.expected) reb = !0;
            nPre.push(vPre(cb, v));
          }
          await (reb ? (s.rb++, qSl(s, { preconditions: nPre })) : xSl(s, PC, reason, { serverVersion: sv, serverFields: sf ?? {}, reason }));
          continue;
        }
        let k = res.kind, retry = k === 'backend' || k === 'network' || k === UK, unk = ow && (k === UK || res.sent !== !1);
        if (k === AR) {
          await uSl(s, unk ? { status: UK } : { status: QD, ...(res.sent === !1 && { attempts: e.attempts }) }, unk);
          return setP(k);
        }
        if (!retry || (ow && !unk)) { await xSl(s, (retry ? 'backend' : k) as CommitErrorKind, res.message); continue; }
        if (ow) { await hUnk(k !== 'network'); continue; }
        s.na = now() + (res.retryAfterMs ?? Math.trunc(rnd() * mn(3e4, (cfg.retryBaseMs ?? 250) * 2 ** mn(10, e.attempts))));
        await uSl(s, { status: QD, error: { kind: 'backend', message: res.message } });
      }
    },
    kick = () => {
      if (!live()) return;
      if (drn) { drn2 = !0; return; }
      drn = !0; drn2 = !1;
      let g = gen, nm = 'imp-ob:' + storeId, run = () => drain(g);
      void safe(cfg.locks?.withLock(nm, 5e3, run)
        ?? G.navigator?.locks?.request(nm, { signal: AbortSignal.timeout(5e3) }, run).catch((e) => e?.name === 'TimeoutError' ? run() : U)
        ?? run()).finally(() => { drn = !1; if (drn2) kick(); });
    },
    setL = (k: string, v?: JsonValue, keep?: boolean) => {
      v === U && !keep ? delete ldb[k] : (ldb[k] = v!);
      let h = lc.get('p' + k);
      if (h) h[0].value = v === U ? h[1] : v;
    },
    wipe = (purge?: boolean) => {
      if (purge && !cl) cl = 1;
      if (ch) { ch.onmessage = N; if (purge) post({ tab, purge }); ch.close(); ch = N; }
      gen++; cAc?.abort(); cAc = mT = clr(mT); rT = clr(rT); cT = clr(cT);
      cpD = rFail = !1; seq = rBuf.length = 0; storeUid = N; ldb = O.create(N);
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
      for (let s of sl) s.na = 0;
      kick();
    },
    lQ = <T extends Entity>(sp: QuerySpec, { signal: sig }: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<T>> => {
      const isN = sp.kind === 'nodes';
      let sc = isN ? '*' : sp.table,
        nf = (isN && sp.orderBy?.field) || 'updated_at',
        nd = ((isN && sp.orderBy?.dir) || (nf === 'id' ? 'asc' : 'desc')) === 'asc' ? 1 : -1,
        flt = isN ? [] : sp.filters ?? [], tO = isN ? [] : sp.orderBy ?? [],
        ord: Array<[string, number]> = isN ? [[nf, nd], ['id', nd]] : [...tO.map((o): [string, number] => [o.col, o.dir === 'asc' ? 1 : -1]), ['', 1]],
        wt = flt.length ? new Set([...flt, ...tO].map((x) => x.col)) : U,
        sK = (v: Entity, f: string): SqlScalar => {
          let r = !f ? (v as TableRowRecord).pk : isN && !f.startsWith('body.') ? (v as OpBag)[f as 'id'] : fOf(v)![isN ? f.slice(5) : f];
          return typeof r === 'object' ? N : ((r as SqlScalar) ?? N);
        },
        lim = sp.limit,
        load = async (cursor?: string) => {
          let g = gen, r = qs.has(q) && await safe(rd(cursor ? { ...sp, cursor } : sp, sig));
          if (r && okG(g) && qs.has(q)) wD(() => {
            if (cursor && lim != N && 'items' in r) lim += r.items.length;
            aRd(r, q, !!cursor); q.pb();
          });
        },
        comp = (): QueryResult<T> => {
          let map = new Map<EntityKey, Entity>(), all: T[] = [], pend = !1;
          for (let [k, v] of en) if (sOf(k) === sc) map.set(k, v);
          ovl((at, tg, p, k) => {
            if (k && sOf(k) === sc) { let nx = stepAt(map.get(k), tg, p, at); pend = !0; nx ? map.set(k, nx) : map.delete(k); }
          });
          for (let v of map.values()) {
            let row = fOf(v)!, ok = isN
              ? (sp.owner == N || (v as NodeRecord).owner === sp.owner) && tOk(sp, (v as NodeRecord).tags)
              : flt.every((f) => {
                let fv = (row[f.col] as SqlScalar) ?? N, op = f.op;
                return 'vals' in f ? fv !== N && f.vals.includes(fv)
                  : !('val' in f) ? (fv === N) === (op === 'is_null')
                  : op === 'like' ? isS(fv) && isS(f.val) && sqlLike(fv, f.val)
                  : fv === N || f.val === N ? op === 'ne' && fv !== f.val
                  : !!(CM[op]! & (1 << (cmp(fv, f.val) + 1)));
              });
            if (ok) all.push(v as T);
          }
          all.sort((a, b) => { for (let [f, d] of ord) { let c = cmp(sK(a, f), sK(b, f)); if (c) return c * d; } return 0; });
          let items = (q.it = lim == N ? all : all.slice(0, mx(0, lim | 0))) as T[], n = items.length,
            hasMore = all.length > n || !!q.hm, done = !!(q.ld && (raw === LV || mT)), has = !!(q.ld || en.size || sl.length);
          return {
            items, totalKnown: n, hasMore, asOfSeq: seq, nextCursor: hasMore ? q.cur : N,
            completeness: done ? 'complete' : has && raw === OF ? 'stale-offline' : !has && raw === 'hydrating' ? 'loading' : 'partial-cache',
            totalExact: done ? (!pend && q.tot != N ? q.tot : hasMore ? N : n) : N,
            loadMore: () => q.hm && q.cur ? load(q.cur) : safe(),
          };
        },
        q: LiveQuery = { sc, sp, wt, it: [], cur: N, tot: N, pb: () => { if (qs.has(q)) out.value = comp(); }, load },
        out = signal(untrack(comp), { equals: (a, b) => eq({ ...a, asOfSeq: 0, loadMore: 0 }, { ...b, asOfSeq: 0, loadMore: 0 }) });
      if (!cl && !sig.aborted) { qs.add(q); on(sig, 'abort', () => qs.delete(q), !0); if (raw === LV && !rsy) void load(); }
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
    rmSl = (s: Slot) => pSl(s, N, !0).then(kick);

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
      void pSl(s ?? (sl[sl.length] = mkS(nx!)), nx, !m.entry || !RK[m.entry.status] || RK[m.entry.status] > 2, m.entry ?? m.final, m.to, !1);
    } else if (m.to && m.id && m.to !== m.id) al.set(m.id, m.to);
    kick();
  };
  for (let [ev, fn] of [['online', onUp], ['offline', () => { if (!cl) setP(OF); }], ['pagehide', () => { void flushCheckpoint(); }], ['pageshow', onUp]] as const) on(G, ev, fn);
  on(G.document, 'visibilitychange', () => { if (G.document?.visibilityState === 'visible') onUp(); });

  let ready = safe(stg?.load()).then(async (d) => {
      let meta = d?.meta, stale = !!(meta && meta.schemaVersion !== schemaVersion);
      if (stale && okG(0)) await safe(stg?.clearRemoteCache());
      if (!okG(0)) return;
      let early = sl.splice(0), eIds = new Set(early.map((s) => can(s.e.clientOpId))), dOb = early.length > 0;
      batch(() => {
        if (d) {
          for (let k of K(d.localPersisted)) if (!H(ldb, k)) setL(k, d.localPersisted[k]);
          if (!stale && (!meta || meta.storeId === storeId)) {
            if (meta) { storeUid = meta.storeUid ?? N; seq = meta.lastSeq; ing.reset(meta.lastTxSeq); }
            for (let r of [...d.nodes, ...d.rows]) pEnt(r);
            for (let e of d.edges) pE(ed, e);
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
      if (dOb) await sOb();
      if (okG(0)) conn();
    }),
    api: StateController = {
      ready, sync, outbox,
      node: (id) => selE(`node:${id}`),
      nodeField: (id, f) => selE(`node:${id}`, f),
      row: (table, pk) => selE(kOf({ table, pk })!),
      rowField: (table, pk, f) => selE(kOf({ table, pk })!, f),
      edges: (id, dir = 'out', kind) => lC(`e:${id}\0${dir}\0${kind == N ? '*' : '=' + kind}`, 'e:' + id, () => {
        let map = new Map(ed), dst = /^(human|agent|role|node):/.test(id) ? id : 'node:' + id;
        ovl((at, tg, p) => {
          if (tg === 'PutEdge') pE(map, { src: p.src!, dst: p.dst!, kind: p.kind ?? '', created_at: at });
          else if (tg === 'DeleteEdge') rmE(map, p.src!, p.dst, p.kind);
          else if (tg === 'DeleteNode') rmE(map, p.id!);
        });
        return [...map.keys()].sort().map((k) => map.get(k)!).filter((e) => (dir === 'in' ? e.dst === dst : e.src === id) && (kind == N || e.kind === kind));
      }),
      query: lQ,
      queryTable: lQ,
      async mutate(tx) {
        eSl();
        let cid = tx.clientOpId, ow = tx.door === OW, id = cid ?? mintUuidV7(now()), ex = fSl(id), dependsOn = [...new Set(tx.dependsOn)];
        if (!tx.ops.length || (cid != N && !/^(?!\.\.?$)[\w.:-]{1,128}$/.test(cid))) die('E_INVALID_OP');
        if (ow && raw !== LV) die(raw === AR ? 'E_AUTH_REQUIRED' : 'E_OFFLINE_ONE_WAY');
        if (ex) return RK[ex.e.status] > 0 && RK[ex.e.status] < 3 ? wSl(ex) : ex.e;
        if (dRk(dependsOn, id) > 8) die('E_CYCLE_DEP');
        if (sl.length >= 1e4) die('E_OUTBOX_FULL');
        let { ops, base, pre } = prep(tx.ops, !tx.preconditions && !ow, tx.preconditions);
        if (!ow && !tx.preconditions && !dependsOn.length && ops.length === 1) {
          let [tg, , k, pt] = oOf(ops[0]!), pv: Slot | undefined;
          if (k) for (let i = sl.length - 1; i >= 0 && !pv; i--) if (sl[i]!.e.ops.some((o) => oOf(o)[2] === k)) pv = sl[i];
          let pe = pv?.e;
          if (pv && pe && pe.door !== OW && pe.status === QD && !pe.attempts && pe.ops.length === 1 && !pe.dependsOn.length) {
            let [ptg, pp, , pp2] = oOf(pe.ops[0]!), iP = pp.body || pp.values, pb = pe.baseSnapshot[k!], pid = pe.clientOpId;
            if (iP && tg.includes('Delete') && !en.has(k!) && pe.preconditions.every((c) => !oOf(c)[1].expected)
              && !sl.some((o) => o.e.dependsOn.some((d) => can(d) === pid))) {
              al.set(id, pid); void aSl(pv); return pv.e;
            }
            let fd = pt && (iP || ptg === tg) && mp((pp.body ?? pp.values ?? pp2)!, pt, !pp.body);
            if (isO(fd)) {
              let kb = iP ? pb : { ...base[k!], ...pb };
              if (!iP && pp2) for (let f of K(pp2)) if (!pb || !H(pb, f)) delete (kb as Record<string, JsonValue>)[f];
              al.set(id, pid);
              let no = iP ? mkPut(pp, fd, pp.tags) : ({ [ptg]: { ...pp, [pp.patch ? 'patch' : 'fields']: fd } } as unknown as CommitOp);
              void uSl(pv, { baseSnapshot: { ...pe.baseSnapshot, ...(kb && { [k!]: kb }) }, ops: [no] });
              return wSl(pv, !0);
            }
          }
        }
        let s = mkS({ clientOpId: id, storeId, door: tx.door, dependsOn, preconditions: pre, ops, baseSnapshot: base, status: QD, attempts: 0, createdAt: now() }, !0);
        sl.push(s); void pSl(s, s.e);
        return wSl(s, !0);
      },
      async resolveConflict(cid, choice) {
        let s = eSl(cid);
        if (!s || s.e.status !== 'conflict') return;
        if (choice === 'take-server') return rmSl(s);
        let src = choice === 'keep-mine' ? s.e.ops.map((op) => {
          let [, p, k, pt] = oOf(op), sp = k ? sn.get(k) : U;
          return k && pt && !en.has(k) ? mkPut(p, mp((fOf(sp) ?? s.e.baseSnapshot[k]) ?? {}, pt, !p.patch), (sp as NodeRecord)?.tags) : op;
        }) : choice.merged;
        if (!src.length) die('E_INVALID_OP');
        let { ops, base, pre } = prep(src, !0, U, !0);
        s.rb = 0;
        await qSl(s, { ops, baseSnapshot: base, preconditions: pre }, !0);
      },
      dismissOp(cid) { let s = fSl(cid); if (!cl && s && RK[s.e.status] > 2 && RK[s.e.status] < 5) void rmSl(s); },
      checkUnknown: async (cid) => { await probe(fSl(cid)); return fSl(cid)?.e; },
      async retryUnknown(cid) { let s = eSl(cid); return s?.e.status === UK ? ((s.own = !0), qSl(s, { createdAt: now() }, !0)) : s?.e; },
      resumeAuth() { if (!cl && raw === AR) { setP(RC); conn(); } },
      local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fb: T): Signal<T> {
        let c = scope[0]!, h = lc.get(c + key);
        if (!h) { let def = SC(fb); lc.set(c + key, h = [signal(c === 'p' && ldb[key] !== U ? ldb[key]! : c === 'u' ? rUrl(key, def) : def, { equals: eq }), def]); }
        let [sig, def] = h;
        return {
          get value() { return sig.value as T; },
          set value(val: T) {
            let cp = SC(val), sv = eq(cp, def) ? U : cp;
            sig.value = cp;
            if (c === 'p') { setL(key, sv, !hy); if (!cl) { void safe(stg?.saveLocal(key, sv)); post({ tab, key, val: sv }); } }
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
