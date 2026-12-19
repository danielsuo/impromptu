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
  entry: OutboxEntry; rebases: number; nextAt: number; owned?: boolean;
  waiters: Array<[(entry: OutboxEntry) => void, (err: unknown) => void]>;
};
type TabMsg = {
  tab: string; id?: string; entry?: OutboxEntry | null; final?: OutboxEntry;
  to?: string | undefined; key?: string; val?: JsonValue | undefined; purge?: true;
};
type LiveQuery = {
  scope: string; spec: QuerySpec; watched: Set<string>; items: Entity[];
  loaded?: boolean; hasMore?: boolean; cursor: string | null; total: number | null;
  publish(): void; load(cursor?: string): Promise<void>;
};

const RANK: Record<PendingStatus, number> = { acked: 0, queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 };
const CMP_MASK: Record<string, number> = { lt: 1, eq: 2, lte: 3, gt: 4, ne: 5, gte: 6 };
const safe = <T>(p?: Promise<T> | void) => Promise.resolve(p).catch(() => undefined);
const throwErr = (code: StateErrorCode): never => { throw new StateError(code); };
const isRecord = (v: unknown): v is Record<string, JsonValue> => !!v && typeof v === 'object' && !Array.isArray(v);
const fieldsOf = (v?: Entity) => ((v as NodeRecord)?.body ?? (v as TableRowRecord)?.fields) as JsonObject | undefined;
const keyOf = (p: OpBag): EntityKey | undefined =>
  p.table != null ? `row:${p.table}:${JSON.stringify(p.pk)}` : p.id ? `node:${p.id}` : undefined;
const scopeOf = (k?: string) => (k?.[0] === 'n' ? '*' : k?.[0] === 'r' ? k.slice(4, k.indexOf(':', 4)) : '');

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  return ka.length === Object.keys(b).length && ka.every((k) => Object.hasOwn(b, k) && deepEqual((a as JsonObject)[k], (b as JsonObject)[k]));
}

function opInfo(op: object): [string, OpBag, EntityKey | undefined, JsonObject | undefined] {
  const tag = Object.keys(op)[0]!, p = (op as Record<string, OpBag>)[tag]!;
  return [tag, p, keyOf(p), (p.patch ?? p.fields) as JsonObject | undefined];
}

const makePut = (p: OpBag, data: unknown, tags?: readonly string[]): CommitOp => p.table != null
  ? { TablePut: { table: p.table, pk: p.pk!, values: data as Record<string, SqlScalar> } }
  : { PutNode: { id: p.id!, ...(tags?.length && { tags }), body: data as JsonObject } };

const versionPre = (p: OpBag, expected: number): Precondition => p.table != null
  ? { TableVersion: { table: p.table, pk: p.pk!, expected } }
  : { NodeVersion: { id: p.id!, expected } };

function pickFields(src: JsonObject | undefined, mask: JsonObject, out: Record<string, JsonValue> = {}): Record<string, JsonValue> {
  if (src) for (const k of Object.keys(mask)) if (Object.hasOwn(src, k)) out[k] = src[k]!;
  return out;
}

// RFC 7396 JSON Merge Patch; `compose` retains null tombstones and refuses scalar->object folds.
function mergePatch(target: JsonValue, patch: JsonValue, compose?: boolean): JsonValue | undefined {
  if (!isRecord(patch)) return patch;
  const out: Record<string, JsonValue> = isRecord(target) ? { ...target } : {};
  for (const k of Object.keys(patch)) {
    const v = patch[k]!;
    if (!compose && v === null) delete out[k];
    else if (!isRecord(v)) out[k] = v;
    else if (compose && !isRecord(out[k])) { if (Object.hasOwn(out, k)) return; out[k] = v; }
    else { const m = mergePatch(out[k]!, v, compose); if (!m) return; out[k] = m; }
  }
  return out;
}

const typeOrder = (v: SqlScalar) => (v === null ? 0 : typeof v === 'boolean' ? 1 : typeof v === 'number' ? 2 : 3);
const compareScalar = (a: SqlScalar, b: SqlScalar) => typeOrder(a) - typeOrder(b) || (a! > b! ? 1 : a! < b! ? -1 : 0);

function applyStep(cur: Entity | undefined, tag: string, p: OpBag, updated_at: number, version = cur?.version ?? 0): Entity | undefined {
  if (/delete/i.test(tag)) return;
  const tags = p.tags && normalizeTags(p.tags), n = cur as NodeRecord | undefined, row = p.values ?? p.fields;
  if (p.body) return { id: p.id!, tags: tags ?? n?.tags ?? [], owner: n?.owner ?? '', body: p.body, version, updated_at };
  if (row) return (p.values || cur) && { table: p.table!, pk: p.pk as string | number, fields: { ...(p.fields && fieldsOf(cur)), ...row } as Record<string, SqlScalar>, version };
  if (p.patch) return n && { ...n, body: mergePatch(n.body, p.patch) as JsonObject, version, updated_at };
  if (n && tags) return { ...n, tags: tag === 'set_tags' ? tags : tag === 'AddTags' ? normalizeTags([...n.tags, ...tags]) : n.tags.filter((t) => !tags.includes(t)), version, updated_at };
  return;
}

let lastMs = 0, lastSeq12 = 0;
export function mintUuidV7(ms = Date.now()): string {
  const t = Math.max(0, Math.trunc(ms)), rnd = crypto.randomUUID();
  if (t > lastMs) { lastMs = t; lastSeq12 = parseInt(rnd.slice(15, 18), 16); }
  else if (!(lastSeq12 = (lastSeq12 + 1) & 0xfff)) lastMs++;
  const hex = lastMs.toString(16).padStart(12, '0');
  return `${hex.slice(0, 8)}-${hex.slice(8)}-7${lastSeq12.toString(16).padStart(3, '0')}${rnd.slice(18)}`;
}

export function normalizeTags(tags: readonly string[]): string[] {
  const out = new Set<string>();
  for (const raw of tags) {
    const s = raw.toLowerCase().replace(/-?\s+-?/g, '-').replace(/^-+|-+$/g, '');
    if (s.length <= 128 && !s.includes('://') && /^[\w./-]+(:[\w./-]+)*$/.test(s)) out.add(s);
  }
  return [...out].sort();
}

export const applyMergePatch = (t: JsonValue, p: JsonValue): JsonValue => mergePatch(t, p)!;

export function sqlLike(text: string, pattern: string): boolean {
  let i = 0, j = 0, star = -1, match = 0;
  while (i < text.length) {
    if (pattern[j] === '%') { star = j++; match = i; }
    else if (pattern[j] === '\\' ? text[i] === pattern[++j] : pattern[j] === '_' || text[i] === pattern[j]) { i++; j++; }
    else if (star < 0) return false;
    else { j = star + 1; i = ++match; }
  }
  while (pattern[j] === '%') j++;
  return j === pattern.length;
}

export function createState(opts: StateOptions): StateController {
  const { transport, storeId = 'default', storage, now = Date.now, random = Math.random } = opts;
  const url: UrlAdapter | null = opts.url !== undefined ? opts.url : (globalThis.location ? {
    read: (k) => new URL(location.href).searchParams.get(k),
    write(k, v) { const u = new URL(location.href); v == null ? u.searchParams.delete(k) : u.searchParams.set(k, v); history.replaceState(history.state, '', u); },
  } : null);
  const queue = opts.queue ?? createQueue(), tab = mintUuidV7(now()), life = new AbortController(), lifeSig = life.signal;
  const slots: Slot[] = [], queries = new Set<LiveQuery>();
  const entities = new Map<EntityKey, Entity>(), snaps = new Map<EntityKey, Entity>(), edges = new Map<string, EdgeRecord>();
  const aliases = new Map<string, string>(), locals = new Map<string, [Signal<JsonValue>, JsonValue]>();
  const cells = new Map<string, { group: string; sig: Signal<unknown>; read(): unknown }>();
  const outbox = signal<readonly OutboxEntry[]>([]), sync = signal<SyncStatus>(null!, { equals: deepEqual });

  let channel = opts.channelFactory === undefined ? (globalThis.BroadcastChannel ? new BroadcastChannel(`imp-state:${storeId}`) : null) : opts.channelFactory?.(`imp-state:${storeId}`) ?? null;
  let localDb: Record<string, JsonValue> = Object.create(null), storeUid: string | null = null, uiUpdate: string | null = storeUid;
  let schemaVersion = opts.schemaVersion ?? 1, gen = 0, seq = 0, closed = 0;
  let cpDirty = false, hydrated = false, draining = false, drainAgain = false, isRemote = false;
  let raw: SyncPhase | 'auth_required' = 'hydrating', phase: SyncPhase = raw;
  let maskTimer: ReturnType<typeof setTimeout> | undefined, retryTimer = maskTimer, cpTimer = maskTimer, resyncing: Promise<void> | undefined;
  let connAc: AbortController | undefined, inflight: Slot | undefined, dirty: Set<string> | undefined;

  const listen = (t: EventTarget | undefined, ev: string, fn: () => void, once = false) => t?.addEventListener?.(ev, fn, { once, signal: lifeSig });
  const postTab = (msg: TabMsg) => { try { channel?.postMessage(msg); } catch {} };
  const isLive = () => !closed && hydrated && !resyncing && raw === 'live';
  const canonical = (id = ''): string => {
    for (let n = 0; n <= aliases.size && aliases.has(id); n++) id = aliases.get(id)!;
    return id;
  };
  const findSlot = (id?: string) => (id ? slots.find((s) => s.entry.clientOpId === canonical(id)) : undefined);
  const ensureSlot = (id?: string) => (closed ? throwErr('E_DISPOSED') : findSlot(id));
  const stillAt = (g: number, s: Slot, id: string, rank = 2) =>
    !closed && g === gen && s.entry.clientOpId === id && RANK[s.entry.status] === rank && slots.includes(s);
  const awaitSlot = (s: Slot, run?: boolean) => new Promise<OutboxEntry>((res, rej) => { s.waiters.push([res, rej]); if (run) kick(); });
  const readUrl = (key: string, fb: JsonValue): JsonValue => {
    const v = url?.read(key);
    try { return v == null || typeof fb === 'string' ? (v ?? fb) : (JSON.parse(v) as JsonValue); } catch { return fb ?? v!; }
  };

  const publishSync = (withOutbox?: boolean) => {
    if (withOutbox) outbox.value = slots.map((s) => s.entry);
    let pendingCount = 0, conflictCount = 0, unknownCount = 0;
    for (const { entry } of slots) {
      const r = RANK[entry.status];
      if (r > 4) conflictCount++; else if (r > 3) unknownCount++; else if (r) pendingCount++;
    }
    sync.value = { storeId, phase, lastSeq: seq, pendingCount, conflictCount, unknownCount, uiUpdateAvailable: uiUpdate, authRequired: raw === 'auth_required' };
  };

  const flushViews = (filter?: Set<string> | null) => {
    if (filter !== null) for (const c of cells.values()) if (!filter || filter.has(c.group)) c.sig.value = c.read();
    for (const q of queries) if (!filter || filter.has(`?${q.scope}`)) q.publish();
  };

  const setPhase = (next: SyncPhase | 'auth_required', silent?: boolean) => {
    const mask = next === 'reconnecting' && silent, delay = mask && raw === 'live' ? (opts.reconnectMaskMs ?? 2000) : 0;
    raw = next;
    if (delay > 0) maskTimer = setTimeout(() => { maskTimer = undefined; if (raw === next && !closed) setPhase(next); }, delay);
    else if (!mask || !maskTimer) { clearTimeout(maskTimer); maskTimer = undefined; phase = next === 'auth_required' ? 'offline' : next; }
    publishSync(); flushViews(null);
  };

  const depRank = (ids: readonly string[], self: string, seen = new Set([self])): number => {
    let hi = 0;
    for (let id of ids) {
      if (seen.has((id = canonical(id)))) return 9;
      const p = findSlot(id);
      if (p) { seen.add(id); hi = Math.max(hi, RANK[p.entry.status], depRank(p.entry.dependsOn, self, seen)); seen.delete(id); }
    }
    return hi;
  };
  const forOverlay = (fn: (at: number, tag: string, p: OpBag, k?: EntityKey) => void) => {
    for (const { entry: e } of slots) {
      if (e.door !== 'one-way' && RANK[e.status] < 3 && (RANK[e.status] > 0 || seq < e.ackSeq!) && depRank(e.dependsOn, e.clientOpId) < 3) {
        for (const op of e.ops) { const [tag, p, k] = opInfo(op); fn(e.createdAt, tag, p, k); }
      }
    }
  };
  const entityAt = (key: EntityKey): Entity | undefined => {
    let cur = entities.get(key);
    forOverlay((at, tag, p, k) => { if (k === key) cur = applyStep(cur, tag, p, Math.max((cur as NodeRecord)?.updated_at ?? 0, at)); });
    return cur;
  };

  const markEdge = (src: string, dst: Handle) => { dirty?.add(`e:${src}`); if (dst.startsWith('node:')) dirty?.add(`e:${dst.slice(5)}`); };
  const putEdge = (map: Map<string, EdgeRecord>, e: EdgeRecord) => { map.set(`${e.src}\0${e.kind}\0${e.dst}`, e); if (map === edges) markEdge(e.src, e.dst); };
  const removeEdges = (map: Map<string, EdgeRecord>, src: string, dst?: Handle, kind?: string) => {
    for (const [k, e] of map) if (dst ? e.src === src && e.dst === dst && (kind == null || e.kind === kind) : e.src === src || e.dst === `node:${src}`) {
      map.delete(k); if (map === edges) markEdge(e.src, e.dst);
    }
  };
  const markKey = (k: string, changed?: string[]) => {
    if (!dirty) return;
    dirty.add(k);
    for (const q of queries) if (q.scope === scopeOf(k)) {
      if (!changed && isRemote) q.total = null;
      if (!changed || changed.some((f) => q.watched.has(f))) dirty.add(`?${q.scope}`);
    }
  };
  const deleteEntity = (k: EntityKey) => { const prev = entities.get(k); if (prev) { snaps.set(k, prev); entities.delete(k); markKey(k); } };
  const markOps = (ops: readonly CommitOp[]) => {
    for (const op of ops) {
      const [tag, p, k, patch] = opInfo(op);
      if (patch) markKey(k!, Object.keys(patch));
      else if (p.src != null) markEdge(p.src, p.dst!);
      else if (k) {
        markKey(k);
        if (tag === 'DeleteNode' && p.id) {
          dirty?.add(`e:${p.id}`);
          const ref = `node:${p.id}`;
          for (const e of edges.values()) if (e.src === p.id || e.dst === ref) markEdge(e.src, e.dst);
          for (const o of slots) for (const x of o.entry.ops) { const ep = opInfo(x)[1]; if (ep.src === p.id || ep.dst === ref) markEdge(ep.src!, ep.dst!); }
        }
      }
    }
  };
  const withDirty = (fn: () => void, remote = false) => {
    if (dirty) return fn();
    const set = (dirty = new Set()); isRemote = remote;
    try { batch(() => { fn(); flushViews(set); }); } finally { dirty = undefined; isRemote = false; }
  };

  const retain = (e?: OutboxEntry | null) => (e && !RANK[e.status] && ((e.door === 'one-way') || seq >= e.ackSeq!) ? null : (e ?? null));
  const saveOutbox = () => hydrated && !closed && safe(storage?.saveOutbox(slots.map((s) => s.entry)));
  const putSlot = async (s: Slot, next: OutboxEntry | null, done?: boolean, final = s.entry, to?: string, bc = true) => {
    const { ops, clientOpId: id } = s.entry;
    withDirty(() => {
      if (next) s.entry = next; else { const i = slots.indexOf(s); if (i >= 0) slots.splice(i, 1); s.entry = final; }
      if (to && to !== id) aliases.set(id, to);
      publishSync(true); markOps(ops); if (next) markOps(next.ops);
      for (const o of slots) if (o.entry.dependsOn.length) markOps(o.entry.ops);
    });
    if (done) for (const [res] of s.waiters.splice(0)) res(next ?? final);
    if (bc) postTab({ tab, id, entry: next, final, to });
    await saveOutbox();
  };
  const updateSlot = (s: Slot, patch: Partial<OutboxEntry>, done?: boolean) => {
    const f: OutboxEntry = { ...s.entry, ...patch };
    return putSlot(s, done ? retain(f) : f, done, f);
  };
  const ackSlot = (s: Slot, ackSeq = s.entry.ackSeq ?? seq) => updateSlot(s, { status: 'acked', ackSeq }, true);
  const failSlot = (s: Slot, kind: CommitErrorKind, message: string = kind, conflict?: OutboxEntry['conflict']) =>
    updateSlot(s, { status: conflict ? 'conflict' : 'failed', ...(conflict && { conflict }), error: { kind, message } }, true);
  const requeueSlot = async (s: Slot, patch: Partial<OutboxEntry>, wait?: boolean) => {
    const { ackSeq: _a, conflict: _c, error: _e, ...rest } = s.entry, id = mintUuidV7(now());
    s.nextAt = 0;
    await putSlot(s, { ...rest, status: 'queued', attempts: 0, ...patch, clientOpId: id }, false, s.entry, id);
    return wait && isLive() && !depRank(s.entry.dependsOn, s.entry.clientOpId) ? awaitSlot(s, true) : s.entry;
  };

  const putEntity = (rec: Entity, fromRead?: boolean) => {
    const k = keyOf(rec as OpBag)!, prev = entities.get(k);
    if (fromRead && (prev?.version ?? 0) > (rec.version ?? 0)) return;
    if ((rec as NodeRecord).deleted) return deleteEntity(k);
    const isNode = 'body' in rec, val = isNode ? { ...structuredClone(rec), tags: normalizeTags(rec.tags) } : structuredClone(rec);
    const a = fieldsOf(prev), b = fieldsOf(val)!, pn = prev as NodeRecord, vn = val as NodeRecord;
    entities.delete(k); entities.set(k, val);
    const changed = a && (!isNode || (pn.owner === vn.owner && deepEqual(pn.tags, vn.tags)))
      ? [...Object.keys({ ...a, ...b }).filter((f) => !deepEqual(a[f], b[f])), ...(isNode && pn.updated_at !== vn.updated_at ? ['\0u'] : [])] : undefined;
    markKey(k, changed);
  };

  const evict = () => {
    const cap = opts.maxRecords ?? 10000, pinned = new Set<string | undefined>();
    for (const s of slots) for (const op of s.entry.ops) pinned.add(opInfo(op)[2]);
    for (const k of snaps.keys()) if (!pinned.has(k)) snaps.delete(k);
    if (entities.size <= cap) return;
    for (const c of cells.values()) pinned.add(c.group);
    for (const q of queries) for (const item of q.items) pinned.add(keyOf(item as OpBag));
    for (const k of entities.keys()) if (entities.size > cap && !pinned.has(k)) entities.delete(k);
  };

  const flushCheckpoint = async () => {
    clearTimeout(cpTimer); cpTimer = undefined;
    if (!cpDirty || !storage || !hydrated || closed) return;
    cpDirty = false;
    const nodes: NodeRecord[] = [], rows: TableRowRecord[] = [];
    for (const v of entities.values()) (('body' in v ? nodes : rows) as Entity[]).push(v);
    await safe(storage.saveCheckpoint({ meta: { storeId, storeUid, schemaVersion, lastSeq: seq, lastTxSeq: ingestor.lastTxSeq, updatedAt: now() }, nodes, rows, edges: [...edges.values()] }));
  };
  const armCheckpoint = () => {
    if (storage && hydrated && !closed) {
      cpDirty = true;
      cpTimer ??= setTimeout(() => { cpTimer = undefined; queue.schedule('P2', flushCheckpoint, { key: `cp:${storeId}` }); }, opts.checkpointDebounceMs ?? 1000);
    }
  };

  const retire = (echoed?: readonly string[]) => {
    let any = false;
    for (const s of [...slots]) {
      const r = RANK[s.entry.status];
      if ((!r && seq >= s.entry.ackSeq!) || (echoed?.includes(s.entry.clientOpId) && (!r || r === 4 || (r === 2 && s !== inflight)))) { any = true; void ackSlot(s); }
    }
    return any;
  };

  const applyRead = (r: TransportReadResult, q?: LiveQuery, paged?: boolean) => {
    if ('items' in r) {
      for (const item of r.items) putEntity(item, true);
      if (q) { q.loaded = true; q.hasMore = r.hasMore; q.cursor = r.nextCursor; if (!paged || r.totalExact != null) q.total = r.totalExact; }
    } else if ('node' in r) { if (r.node) putEntity(r.node, true); }
    else if ('edges' in r) for (const e of r.edges) putEdge(edges, e);
  };

  const ingestor = queue.createIngestor<Extract<InboundSyncEvent, { kind: 'delta' }>>({
    maxHoldMs: opts.gapHoldMs ?? 500,
    onGap: () => { void resync('gap_exceeded'); },
    onApply: ({ payload: ev }) => !closed && withDirty(() => {
      for (const op of ev.ops) {
        const b = op as OpBag & { node?: NodeRecord; row?: TableRowRecord; edge?: EdgeRecord; updated_at?: number; version?: number };
        const k = keyOf(b), next = b.node ?? b.row ?? (k && applyStep(entities.get(k), op.kind, b, b.updated_at ?? 0, b.version));
        if (next) putEntity(next);
        else if (b.edge) putEdge(edges, b.edge);
        else if (op.kind === 'delete_edge') removeEdges(edges, b.src!, b.dst, b.edgeKind);
        else if (k && op.kind.includes('delete')) { deleteEntity(k); if (b.id) removeEdges(edges, b.id); }
      }
      seq = Math.max(seq, ev.lastSeq);
      retire(ev.echoedOpIds) ? kick() : publishSync();
      queue.schedule('P2', evict, { key: `ev:${storeId}` }); armCheckpoint();
    }, true),
  });

  const probe = async (s?: Slot, g = gen) => {
    const id = s?.entry.clientOpId, r = id && stillAt(g, s, id, 4) && await safe(transport.probeOp?.(storeId, id, lifeSig));
    if (r && stillAt(g, s, id, 4) && r.status !== 'pending' && r.status !== 'unknown') {
      await (r.committed || r.status === 'committed' ? ackSlot(s, r.seq ?? r.headSeq) : failSlot(s, 'backend', r.error ?? r.status));
    }
  };
  const resume = (g = gen) => { for (const s of slots) void probe(s, g); kick(); };

  const resync = (reason: ResyncReason, nextUid?: string, head = 0, tx?: number, fromHello?: boolean, nextSchema?: number | null) => {
    const g = gen;
    const run: Promise<void> = (resyncing ?? safe()).then(async () => {
      if (closed || g !== gen) return;
      const changed = reason === 'store_changed', seen = new Set<string>(), qList = [...queries], reqs: TransportReadQuery[] = [];
      const schemaAdv = nextSchema != null && nextSchema !== schemaVersion;
      if (changed) for (const s of [...slots]) if (RANK[s.entry.status] < 3) {
        await failSlot(s, 'precondition', reason, { serverVersion: 0, serverFields: {}, reason });
      }
      if (closed || g !== gen) return;
      for (const q of qList) {
        const sp = q.spec;
        if (sp.limit == null && (sp.kind === 'nodes' ? !sp.tags?.length && !sp.anyTags?.length && !sp.excludeTags?.length && sp.owner == null : !sp.filters?.length)) seen.add(q.scope);
        reqs.push(sp);
      }
      for (const { group } of cells.values()) {
        if (group[0] === 'n' && seen.has('*')) continue;
        const k = group[0] === 'r' ? scopeOf(group) : group;
        if (!seen.has(k) && seen.add(k)) group[0] === 'e'
          ? reqs.push({ kind: 'edges', nodeId: k.slice(2), dir: 'out' }, { kind: 'edges', nodeId: k.slice(2), dir: 'in' })
          : reqs.push(group[0] === 'n' ? { kind: 'node', id: k.slice(5) } : { kind: 'table', table: k });
      }
      const got = await safe(Promise.all(reqs.map((r) => transport.read(storeId, r, lifeSig))));
      if ((changed || reason === 'schema_changed') && (got || changed) && !closed && g === gen) await safe(storage?.clearRemoteCache());
      if (closed || g !== gen) return;
      if (!got) { for (const q of queries) { q.loaded = false; q.total = null; } if (!changed) return flushViews(null); }
      const prevSeq = seq, prevUid = storeUid;
      batch(() => {
        if (nextUid) storeUid = nextUid;
        if (got && schemaAdv) schemaVersion = nextSchema;
        entities.clear(); edges.clear();
        seq = got ? Math.max(reason === 'gap_exceeded' ? seq : 0, head, ...got.map((r, i) => (applyRead(r, qList[i]), r.asOfSeq))) : head;
        if (fromHello && raw !== 'offline' && raw !== 'auth_required') { clearTimeout(maskTimer); maskTimer = undefined; raw = phase = 'live'; }
        retire(); publishSync(); flushViews();
      });
      ingestor.reset(tx ?? seq);
      const canReconnect = reason === 'schema_changed' ? !fromHello && got && schemaAdv : !fromHello || seq !== prevSeq || storeUid !== prevUid;
      if (tx == null && canReconnect) connect();
      evict(); armCheckpoint();
      if (fromHello && (tx != null || !canReconnect)) resume(g);
    }).finally(() => {
      if (resyncing === run) {
        resyncing = undefined;
        if (isLive()) { for (const q of queries) if (!q.loaded) void q.load(); kick(); }
      }
    });
    return (resyncing = run);
  };

  const connect = () => {
    connAc?.abort();
    if (closed || raw === 'auth_required') return;
    const ac = (connAc = new AbortController()), g = gen;
    transport.connect({ storeId, storeUid, sinceSeq: seq, schemaVersion }, (ev): void => {
      if (closed || g !== gen || ac.signal.aborted) return;
      if (ev.kind === 'status') { setPhase(ev.state, ev.silent !== false); if (ev.state === 'live') resume(g); return; }
      if (ev.storeId && ev.storeId !== storeId) return;
      if (ev.kind === 'delta') return void ingestor.push({ txSeq: ev.txSeq, lastSeq: ev.lastSeq, payload: ev });
      const isHello = ev.kind === 'hello', head = ev.headSeq ?? 0;
      if (isHello && opts.currentUiVersion && ev.uiVersion && ev.uiVersion !== opts.currentUiVersion) uiUpdate = ev.uiVersion;
      const reason = !isHello ? ev.reason : storeUid && ev.storeUid && ev.storeUid !== storeUid ? 'store_changed'
        : (ev.schemaVersion ?? schemaVersion) !== schemaVersion ? 'schema_changed'
        : seq > head ? 'cursor_ahead' : seq < (ev.eventsFloorSeq ?? 0) ? 'gap_exceeded' : null;
      if (reason) return void resync(reason, ev.storeUid, head, ev.lastTxSeq, isHello, ev.schemaVersion);
      if (ev.storeUid) storeUid = ev.storeUid;
      if (ev.lastTxSeq != null && (!seq || seq === head)) ingestor.reset(ev.lastTxSeq);
      batch(() => { setPhase('live'); for (const q of queries) q.loaded ? q.publish() : void q.load(); });
      armCheckpoint(); resume(g);
    }, ac.signal);
  };

  const prepare = (src: readonly CommitOp[], autoPre: boolean, explicit?: readonly Precondition[], remoteOnly?: boolean) => {
    const ops: CommitOp[] = [], base: Record<EntityKey, JsonObject> = {}, pre = explicit ? structuredClone([...explicit]) : [], seen = new Set<EntityKey>();
    for (const rawOp of src) {
      let op = structuredClone(rawOp);
      let [tag, p, k, patch] = opInfo(op);
      if (tag === 'PutNode' && !p.id) { p = { ...p, id: mintUuidV7(now()) }; op = makePut(p, p.body, p.tags); k = `node:${p.id}`; }
      ops.push(op);
      if (!k) continue;
      const remote = entities.get(k), cur = remoteOnly ? remote : entityAt(k);
      if (patch) { if (cur) snaps.set(k, cur); base[k] = pickFields(fieldsOf(cur), patch, { ...base[k] }); }
      else if (p.tags && !p.body) base[k] = { ...base[k], __tags: (cur as NodeRecord)?.tags ?? [] };
      if (autoPre && !seen.has(k) && seen.add(k)) pre.push(versionPre(p, remote?.version ?? 0));
    }
    return { ops, base, pre };
  };

  const drain = async (g: number) => {
    while (isLive() && g === gen) {
      const t = now();
      let nextAt = Infinity, s: Slot | undefined;
      for (const r of slots) {
        const e = r.entry, st = RANK[e.status], ow = (e.door === 'one-way');
        if ((st === 1 || st === 2) && ((ow && st === 2) || ((!ow || (r.owned && !e.attempts)) && !depRank(e.dependsOn, e.clientOpId)))) {
          if (r.nextAt <= t) { s = r; break; }
          nextAt = Math.min(nextAt, r.nextAt);
        }
      }
      clearTimeout(retryTimer);
      retryTimer = !s && nextAt < Infinity ? setTimeout(kick, nextAt - t) : undefined;
      if (!s) return;
      const e = s.entry, id = e.clientOpId, oneWay = (e.door === 'one-way'), age = t - e.createdAt;
      const haltUnknown = async (doProbe = true) => { await updateSlot(s, { status: 'unknown' }, true); if (doProbe) await probe(s, g); };
      if (oneWay && e.status === 'inflight') { await haltUnknown(); continue; }
      if (oneWay && age > 900_000) { await failSlot(s, 'validation', 'stale'); continue; }
      const pre = !oneWay && !e.attempts && !e.preconditions.length && age > 86_400_000 ? prepare(e.ops, true, undefined, true).pre : e.preconditions;
      inflight = s;
      await updateSlot(s, { preconditions: pre, status: 'inflight', attempts: e.attempts + 1 });
      const res = stillAt(g, s, id) && await transport.commit({ storeId, clientOpId: id, preconditions: pre, ops: e.ops }, lifeSig)
        .catch((err): TransportCommitResult => ({ ok: false, kind: 'network', message: String(err), sent: true }));
      inflight = undefined;
      if (!res || !stillAt(g, s, id)) continue;
      if (res.ok) { await ackSlot(s, res.headSeq); continue; }
      if (res.kind === 'precondition') {
        const { serverNode: sn, serverRow: sr } = res, nextPre: Precondition[] = [];
        withDirty(() => { if (sn) putEntity(sn, true); if (sr) putEntity(sr, true); });
        let converged = !oneWay, sv = res.serverVersion ?? 0, sf: JsonObject | null = null, reason = res.message || 'conflict', rebased = false;
        for (const op of e.ops) {
          const [tag, p, k, patch] = opInfo(op), tagList = !patch && !p.body && p.tags, p0 = pre.length === 1 ? opInfo(pre[0]!) : undefined;
          let deleted = !!k && e.ops.length === 1 && (k[0] === 'n' ? sn : sr) === null && (res.serverVersion === 0 || (p0?.[0].endsWith('Version') && p0[2] === k));
          if (k?.[0] === 'n' && !deleted && sn?.id !== p.id) {
            const r = await safe(transport.read(storeId, { kind: 'node', id: p.id! }, lifeSig));
            if (!stillAt(g, s, id)) return;
            if (r && 'node' in r) r.node && !r.node.deleted ? withDirty(() => putEntity(r.node!, true)) : (deleted = true);
          }
          if (deleted) withDirty(() => deleteEntity(k!));
          const rec = k && !deleted ? entities.get(k) : undefined, sb = fieldsOf(rec), bs = k ? e.baseSnapshot[k] : undefined, st = (rec as NodeRecord)?.tags;
          const staleRow = k?.[0] === 'r' && sr === undefined && (res.serverVersion ?? 0) > (rec?.version ?? 0);
          sv = staleRow ? res.serverVersion! : (rec?.version ?? (deleted ? 0 : sv));
          const clean = !oneWay && !staleRow && !!sb && (patch
            ? Object.keys(patch).every((f) => deepEqual(sb[f], p.patch && patch[f] === null ? undefined : mergePatch(sb[f]!, patch[f]!)) || ((converged = false), deepEqual(bs?.[f], sb[f])))
            : !!tagList && normalizeTags(tagList).every((z) => (tag === 'AddTags') === st.includes(z) || ((converged = false), !!(bs?.['__tags'] as string[])?.includes(z) === st.includes(z))));
          if (!clean) { sf = !sb ? (p.body || p.values ? {} : ((reason = 'deleted'), { __deleted: true })) : patch ? pickFields(sb, patch) : tagList ? { tags: st } : sb; break; }
        }
        if (!stillAt(g, s, id)) return;
        if (!sf && converged) { await ackSlot(s); continue; }
        if (!sf && s.rebases < 2) for (const c of pre) {
          const [ct, cb, ck] = opInfo(c), v = ck && ct.endsWith('Version') ? entities.get(ck)?.version ?? cb.expected! : -1;
          if (v < 0) { rebased = false; break; }
          if (v !== cb.expected) rebased = true;
          nextPre.push(versionPre(cb, v));
        }
        await (rebased ? (s.rebases++, requeueSlot(s, { preconditions: nextPre })) : failSlot(s, 'precondition', reason, { serverVersion: sv, serverFields: sf ?? {}, reason }));
        continue;
      }
      const k = res.kind, retry = k === 'backend' || k === 'network' || k === 'unknown', unk = oneWay && (k === 'unknown' || res.sent !== false);
      if (k === 'auth_required') {
        await updateSlot(s, unk ? { status: 'unknown' } : { status: 'queued', ...(res.sent === false && { attempts: e.attempts }) }, unk);
        return setPhase(k);
      }
      if (!retry || (oneWay && !unk)) { await failSlot(s, (retry ? 'backend' : k) as CommitErrorKind, res.message); continue; }
      if (oneWay) { await haltUnknown(k !== 'network'); continue; }
      s.nextAt = now() + (res.retryAfterMs ?? Math.trunc(random() * Math.min(30_000, (opts.retryBaseMs ?? 250) * 2 ** Math.min(10, e.attempts))));
      await updateSlot(s, { status: 'queued', error: { kind: 'backend', message: res.message } });
    }
  };

  const kick = () => {
    if (!isLive()) return;
    if (draining) { drainAgain = true; return; }
    draining = true; drainAgain = false;
    const g = gen, name = `imp-ob:${storeId}`, run = () => drain(g);
    void safe(opts.locks?.withLock(name, 5000, run)
      ?? globalThis.navigator?.locks?.request(name, { signal: AbortSignal.timeout(5000) }, run).catch((e) => (e?.name === 'TimeoutError' ? run() : undefined))
      ?? run()).finally(() => { draining = false; if (drainAgain) kick(); });
  };

  const setPersisted = (key: string, val?: JsonValue, keep?: boolean) => {
    val === undefined && !keep ? delete localDb[key] : (localDb[key] = val!);
    const h = locals.get(`p${key}`);
    if (h) h[0].value = val === undefined ? h[1] : val;
  };

  const wipe = (purge?: boolean) => {
    if (purge && !closed) closed = 1;
    if (channel) { channel.onmessage = null; if (purge) postTab({ tab, purge }); channel.close(); channel = null; }
    gen++; connAc?.abort(); clearTimeout(maskTimer); clearTimeout(retryTimer); clearTimeout(cpTimer);
    connAc = maskTimer = retryTimer = cpTimer = undefined; cpDirty = false; seq = 0; storeUid = null; localDb = Object.create(null);
    ingestor.reset(0); entities.clear(); snaps.clear(); edges.clear(); aliases.clear();
    for (const q of queries) { q.loaded = q.hasMore = false; q.cursor = q.total = null; }
    const err = new StateError('E_DISPOSED');
    for (const s of slots.splice(0)) for (const w of s.waiters) w[1](err);
    for (const [k, [sig, fb]] of locals) { if (purge && k[0] === 'u') url?.write(k.slice(1), null); if (purge || k[0] !== 'u') sig.value = fb; }
    publishSync(true); flushViews();
  };

  const onOnline = () => {
    if (closed || !hydrated || raw === 'auth_required') return;
    if (raw !== 'live') { setPhase('reconnecting', true); connect(); }
    for (const s of slots) s.nextAt = 0;
    kick();
  };

  const liveQuery = <T extends Entity>(spec: QuerySpec, { signal: sig }: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<T>> => {
    const isNodes = spec.kind === 'nodes', scope = isNodes ? '*' : spec.table;
    const nf = (isNodes && spec.orderBy?.field) || 'updated_at';
    const nd = ((isNodes && spec.orderBy?.dir) || (nf === 'id' ? 'asc' : 'desc')) === 'asc' ? 1 : -1;
    const filters = isNodes ? [] : spec.filters ?? [], tOrder = isNodes ? [] : spec.orderBy ?? [];
    const order: Array<[string, number]> = isNodes ? [[nf, nd], ['id', nd]] : [...tOrder.map((o): [string, number] => [o.col, o.dir === 'asc' ? 1 : -1]), ['', 1]];
    const watched = new Set(isNodes ? (nf.startsWith('body.') ? [nf.slice(5)] : nf === 'updated_at' ? ['\0u'] : []) : [...filters, ...tOrder].map((x) => x.col));
    const sortKey = (v: Entity, f: string): SqlScalar => {
      const r = !f ? (v as TableRowRecord).pk : isNodes && !f.startsWith('body.') ? (v as OpBag)[f as 'id'] : fieldsOf(v)![isNodes ? f.slice(5) : f];
      return typeof r === 'object' ? null : ((r as SqlScalar) ?? null);
    };
    let limit = spec.limit;
    const load = async (cursor?: string) => {
      const g = gen, r = queries.has(q) && await safe(transport.read(storeId, cursor ? { ...spec, cursor } : spec, sig));
      if (r && !closed && g === gen && queries.has(q)) withDirty(() => {
        if (cursor && limit != null && 'items' in r) limit += r.items.length;
        applyRead(r, q, !!cursor); q.publish();
      });
    };
    const compute = (): QueryResult<T> => {
      const map = new Map<EntityKey, Entity>(), all: T[] = [];
      let pending = false;
      for (const [k, v] of entities) if (scopeOf(k) === scope) map.set(k, v);
      forOverlay((at, tag, p, k) => {
        if (k && scopeOf(k) === scope) { const c = map.get(k), next = applyStep(c, tag, p, Math.max((c as NodeRecord)?.updated_at ?? 0, at)); pending = true; next ? map.set(k, next) : map.delete(k); }
      });
      for (const v of map.values()) {
        const tags = (v as NodeRecord).tags, row = fieldsOf(v)!;
        const ok = isNodes
          ? (spec.owner == null || (v as NodeRecord).owner === spec.owner) && (!spec.tags || spec.tags.every((t) => tags.includes(t)))
            && (!spec.anyTags?.length || spec.anyTags.some((t) => tags.includes(t))) && !spec.excludeTags?.some((t) => tags.includes(t))
          : filters.every((f) => {
            const fv = (row[f.col] as SqlScalar) ?? null, op = f.op;
            return 'vals' in f ? fv !== null && f.vals.includes(fv)
              : !('val' in f) ? (fv === null) === (op === 'is_null')
              : op === 'like' ? typeof fv === 'string' && typeof f.val === 'string' && sqlLike(fv, f.val)
              : fv === null || f.val === null ? op === 'ne' && fv !== f.val
              : !!(CMP_MASK[op]! & (1 << (compareScalar(fv, f.val) + 1)));
          });
        if (ok) all.push(v as T);
      }
      all.sort((a, b) => { for (const [f, d] of order) { const c = compareScalar(sortKey(a, f), sortKey(b, f)); if (c) return c * d; } return 0; });
      const items = (q.items = limit == null ? all : all.slice(0, Math.max(0, limit | 0))) as T[], n = items.length;
      const hasMore = all.length > n || !!q.hasMore, complete = !!(q.loaded && (raw === 'live' || maskTimer));
      const hasAny = !!(q.loaded || entities.size || slots.length);
      return {
        items, totalKnown: n, hasMore, asOfSeq: seq, nextCursor: hasMore ? q.cursor : null,
        completeness: complete ? 'complete' : hasAny && raw === 'offline' ? 'stale-offline' : !hasAny && raw === 'hydrating' ? 'loading' : 'partial-cache',
        totalExact: complete ? (!pending && q.total != null ? q.total : hasMore ? null : n) : null,
        loadMore: () => (q.hasMore && q.cursor ? load(q.cursor) : Promise.resolve()),
      };
    };
    const q: LiveQuery = { scope, spec, watched, items: [], cursor: null, total: null, publish: () => { if (queries.has(q)) out.value = compute(); }, load };
    const out = signal(untrack(compute), { equals: (a, b) => deepEqual({ ...a, asOfSeq: 0, loadMore: 0 }, { ...b, asOfSeq: 0, loadMore: 0 }) });
    if (!closed && !sig.aborted) { queries.add(q); listen(sig, 'abort', () => queries.delete(q), true); if (raw === 'live' && !resyncing) void load(); }
    return out;
  };

  const lazyCell = <T>(id: string, group: string, read: () => T): ReadonlySignal<T> => ({
    get value() {
      if (!isTracking()) return read();
      const c = cells.get(id) ?? { group, read, sig: signal<unknown>(0, {
        equals: deepEqual,
        onWatched(init) { cells.set(id, c); init(read()); },
        onUnwatched() { if (cells.get(id) === c) cells.delete(id); },
      }) };
      const v = c.sig.value;
      return cells.get(id) === c ? (v as T) : read();
    },
    peek: read,
  });
  const selectEntity = <T>(k: EntityKey, field?: string): ReadonlySignal<T | undefined> =>
    lazyCell(field !== undefined ? `${k}\0${field}` : k, k, () => (field !== undefined ? fieldsOf(entityAt(k))?.[field] : entityAt(k)) as T | undefined);

  publishSync();
  const onUrl = () => batch(() => { for (const [k, [sig, fb]] of locals) if (k[0] === 'u') sig.value = readUrl(k.slice(1), fb); });
  url?.subscribe ? listen(lifeSig, 'abort', url.subscribe(onUrl)) : listen(url ? globalThis : undefined, 'popstate', onUrl);
  if (channel) channel.onmessage = ({ data }: { readonly data: unknown }) => {
    const m = data as TabMsg;
    if (closed || !m || m.tab === tab) return;
    if (m.purge) return void api.purgeAll();
    if (m.key != null) return setPersisted(m.key, m.val);
    const s = findSlot(m.id) ?? findSlot(m.entry?.clientOpId), src = m.entry ?? m.final;
    const next = m.entry ? retain(m.entry) : m.final && !RANK[m.final.status] ? retain(m.final) : null;
    if (s ? s !== inflight : m.entry && next) {
      void putSlot(s ?? (slots[slots.length] = { entry: next!, rebases: 0, nextAt: 0, waiters: [] }), next, !m.entry || !RANK[m.entry.status] || RANK[m.entry.status] > 2, src, m.to, false);
    } else if (m.to && m.id && m.to !== m.id) aliases.set(m.id, m.to);
    kick();
  };
  listen(globalThis, 'online', onOnline);
  listen(globalThis, 'offline', () => { if (!closed) setPhase('offline'); });
  listen(globalThis, 'pagehide', () => { void flushCheckpoint(); });
  listen(globalThis.document, 'visibilitychange', () => { if (globalThis.document?.visibilityState === 'visible') onOnline(); });

  const ready = safe(storage?.load()).then(async (dump) => {
    const meta = dump?.meta, stale = !!(meta && meta.schemaVersion !== schemaVersion);
    if (stale && !closed && !gen) await safe(storage?.clearRemoteCache());
    if (closed || gen) return;
    const early = slots.splice(0), earlyIds = new Set(early.map((s) => canonical(s.entry.clientOpId)));
    let dirtyOb = early.length > 0;
    batch(() => {
      if (dump) {
        for (const k of Object.keys(dump.localPersisted)) if (!Object.hasOwn(localDb, k)) setPersisted(k, dump.localPersisted[k]);
        if (!stale && (!meta || meta.storeId === storeId)) {
          if (meta) { storeUid = meta.storeUid ?? null; seq = meta.lastSeq; ingestor.reset(meta.lastTxSeq); }
          for (const rec of [...dump.nodes, ...dump.rows]) putEntity(rec);
          for (const e of dump.edges) putEdge(edges, e);
        }
        for (const e of dump.outbox) if (e.storeId === storeId && !earlyIds.has(canonical(e.clientOpId)) && !findSlot(e.clientOpId)) {
          const unk = (e.door === 'one-way') && e.status === 'inflight';
          if (unk) dirtyOb = true;
          slots.push({ entry: unk ? { ...e, status: 'unknown' } : e, rebases: 0, nextAt: 0, waiters: [] });
        }
      }
      for (const k of Object.keys(localDb)) if (localDb[k] === undefined) delete localDb[k];
      slots.push(...early); hydrated = true; evict();
      if (retire()) dirtyOb = true;
      publishSync(true); flushViews();
    });
    if (dirtyOb) await saveOutbox();
    if (!closed && !gen) connect();
  });

  const dropSlot = (s: Slot) => putSlot(s, null, true).then(kick);
  const api: StateController = {
    ready, sync, outbox,
    node: (id) => selectEntity(`node:${id}`),
    nodeField: (id, field) => selectEntity(`node:${id}`, field),
    row: (table, pk) => selectEntity(keyOf({ table, pk })!),
    rowField: (table, pk, col) => selectEntity(keyOf({ table, pk })!, col),
    edges: (id, dir = 'out', kind) => lazyCell(`e:${id}\0${dir}\0${kind == null ? '*' : `=${kind}`}`, `e:${id}`, () => {
      const map = new Map(edges);
      forOverlay((at, tag, p) => {
        if (tag === 'PutEdge') putEdge(map, { src: p.src!, dst: p.dst!, kind: p.kind ?? '', created_at: at });
        else if (tag === 'DeleteEdge') removeEdges(map, p.src!, p.dst, p.kind);
        else if (tag === 'DeleteNode') removeEdges(map, p.id!);
      });
      return [...map.keys()].sort().map((k) => map.get(k)!).filter((e) => (dir === 'in' ? e.dst === `node:${id}` : e.src === id) && (kind == null || e.kind === kind));
    }),
    query: liveQuery,
    queryTable: liveQuery,
    async mutate(tx) {
      ensureSlot();
      const cid = tx.clientOpId, oneWay = (tx.door === 'one-way'), id = cid ?? mintUuidV7(now()), existing = findSlot(id), dependsOn = [...new Set(tx.dependsOn)];
      if (!tx.ops.length || (cid != null && !/^(?!\.\.?$)[\w.:-]{1,128}$/.test(cid))) throwErr('E_INVALID_OP');
      if (oneWay && raw !== 'live') throwErr(raw === 'auth_required' ? 'E_AUTH_REQUIRED' : 'E_OFFLINE_ONE_WAY');
      if (existing) return RANK[existing.entry.status] > 0 && RANK[existing.entry.status] < 3 ? awaitSlot(existing) : existing.entry;
      if (depRank(dependsOn, id) > 8) throwErr('E_CYCLE_DEP');
      if (slots.length >= 10000) throwErr('E_OUTBOX_FULL');
      const { ops, base, pre } = prepare(tx.ops, !tx.preconditions && !oneWay, tx.preconditions);
      if (!oneWay && !tx.preconditions && !dependsOn.length && ops.length === 1) {
        const [tag, , k, patch] = opInfo(ops[0]!);
        let prev: Slot | undefined;
        if (k) for (let i = slots.length - 1; i >= 0 && !prev; i--) if (slots[i]!.entry.ops.some((o) => opInfo(o)[2] === k)) prev = slots[i];
        const pe = prev?.entry;
        if (prev && pe && pe.door !== 'one-way' && pe.status === 'queued' && !pe.attempts && pe.ops.length === 1 && !pe.dependsOn.length) {
          const [pt, pp, , pPatch] = opInfo(pe.ops[0]!), isPut = pp.body || pp.values, pb = pe.baseSnapshot[k!], pid = pe.clientOpId;
          if (isPut && tag.includes('Delete') && !entities.has(k!) && pe.preconditions.every((c) => !opInfo(c)[1].expected)
            && !slots.some((o) => o.entry.dependsOn.some((d) => canonical(d) === pid))) {
            aliases.set(id, pid); void ackSlot(prev); return prev.entry;
          }
          const folded = patch && (isPut || pt === tag) && mergePatch((pp.body ?? pp.values ?? pPatch)!, patch, !pp.body);
          if (isRecord(folded)) {
            const kb = isPut ? pb : { ...base[k!], ...pb };
            if (!isPut && pPatch) for (const f of Object.keys(pPatch)) if (!pb || !Object.hasOwn(pb, f)) delete (kb as Record<string, JsonValue>)[f];
            aliases.set(id, pid);
            const nextOp = isPut ? makePut(pp, folded, pp.tags) : ({ [pt]: { ...pp, [pp.patch ? 'patch' : 'fields']: folded } } as unknown as CommitOp);
            void updateSlot(prev, { baseSnapshot: { ...pe.baseSnapshot, ...(kb && { [k!]: kb }) }, ops: [nextOp] });
            return awaitSlot(prev, true);
          }
        }
      }
      const slot: Slot = { entry: { clientOpId: id, storeId, door: tx.door, dependsOn, preconditions: pre, ops, baseSnapshot: base, status: 'queued', attempts: 0, createdAt: now() }, rebases: 0, nextAt: 0, owned: true, waiters: [] };
      slots.push(slot); void putSlot(slot, slot.entry);
      return awaitSlot(slot, true);
    },
    async resolveConflict(cid, choice) {
      const s = ensureSlot(cid);
      if (!s || s.entry.status !== 'conflict') return;
      if (choice === 'take-server') return dropSlot(s);
      const src = choice === 'keep-mine' ? s.entry.ops.map((op) => {
        const [, p, k, patch] = opInfo(op), snap = k ? snaps.get(k) : undefined;
        return k && patch && !entities.has(k) ? makePut(p, mergePatch((fieldsOf(snap) ?? s.entry.baseSnapshot[k]) ?? {}, patch, !p.patch), (snap as NodeRecord)?.tags) : op;
      }) : choice.merged;
      if (!src.length) throwErr('E_INVALID_OP');
      const { ops, base, pre } = prepare(src, true, undefined, true);
      s.rebases = 0;
      await requeueSlot(s, { ops, baseSnapshot: base, preconditions: pre }, true);
    },
    dismissOp(cid) { const s = findSlot(cid); if (!closed && s && RANK[s.entry.status] > 2 && RANK[s.entry.status] < 5) void dropSlot(s); },
    checkUnknown: async (cid) => { await probe(findSlot(cid)); return findSlot(cid)?.entry; },
    async retryUnknown(cid) { const s = ensureSlot(cid); return s?.entry.status === 'unknown' ? ((s.owned = true), requeueSlot(s, { createdAt: now() }, true)) : s?.entry; },
    resumeAuth() { if (!closed && raw === 'auth_required') { setPhase('reconnecting'); connect(); } },
    local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T> {
      const c = scope[0]!;
      let h = locals.get(c + key);
      if (!h) { const def = structuredClone(fallback); locals.set(c + key, (h = [signal(c === 'p' && localDb[key] !== undefined ? localDb[key]! : c === 'u' ? readUrl(key, def) : def, { equals: deepEqual }), def])); }
      const [sig, def] = h;
      return {
        get value() { return sig.value as T; },
        set value(val: T) {
          const copy = structuredClone(val), stored = deepEqual(copy, def) ? undefined : copy;
          sig.value = copy;
          if (c === 'p') {
            setPersisted(key, stored, !hydrated);
            if (!closed) { void safe(storage?.saveLocal(key, stored)); postTab({ tab, key, val: stored }); }
          } else if (c === 'u' && !closed) url?.write(key, stored === undefined ? null : typeof def === 'string' && typeof stored === 'string' ? stored : JSON.stringify(stored));
        },
        peek: () => sig.peek() as T,
      };
    },
    flushCheckpoint,
    async purgeAll() {
      batch(() => { wipe(true); setPhase('offline'); });
      try { globalThis.sessionStorage?.clear(); } catch {}
      await safe(storage?.purge()); await safe(opts.onPurge?.());
    },
    dispose() {
      if (closed > 1) return;
      closed = 2; life.abort(); queries.clear(); cells.clear(); wipe(); ingestor.dispose(); storage?.close();
      if (!opts.queue) queue.dispose();
    },
  };
  return api;
}
