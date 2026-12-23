// Impromptu Store SyncTransport: SharedWorker/EventSource SSE + POST /api/{read,commit} + GET /api/ops/{id} (ui/SPEC.md §4.3-§4.4).

import type { ImpClient } from '../client.js';
import type { CommitErrorKind, CommitOp, EdgeRecord, EntityKey, Handle, JsonObject, JsonValue, NodeRecord, Precondition, SqlScalar, TableRowRecord } from '../idb.js';
import { type ConnectionState, type EventSourceLike, type MuxPort, type ResyncReason, type SseClientMsg, type SseWorkerMsg, type WireStoreCursor, type WireStoreEvent, type WireStoreMeta, createSseMuxHub, probeAuthStatus } from './sse_worker.js';

export type { ConnectionState, ResyncReason, WireStoreMeta };
export interface NodeQuerySpec { readonly kind: 'nodes'; readonly owner?: string; readonly tags?: readonly string[]; readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly orderBy?: { readonly field: 'updated_at' | 'id' | `body.${string}`; readonly dir: 'asc' | 'desc' }; readonly limit?: number; readonly cursor?: string; }
export type TableFilter = { readonly op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte' | 'like'; readonly col: string; readonly val: SqlScalar } | { readonly op: 'in'; readonly col: string; readonly vals: readonly SqlScalar[] } | { readonly op: 'is_null'; readonly col: string } | { readonly op: 'is_not_null'; readonly col: string };
export interface TableQuerySpec { readonly kind: 'table'; readonly table: string; readonly pkCol?: string; readonly filters?: readonly TableFilter[]; readonly orderBy?: readonly { readonly col: string; readonly dir: 'asc' | 'desc' }[]; readonly limit?: number; readonly cursor?: string; }
export type TransportReadQuery = NodeQuerySpec | TableQuerySpec | { readonly kind: 'node'; readonly id: string } | { readonly kind: 'table_get'; readonly table: string; readonly pk: string | number } | { readonly kind: 'edges'; readonly nodeId: string; readonly dir: 'out' | 'in'; readonly edgeKind?: string } | { readonly kind: 'tag_counts'; readonly prefix?: string } | { readonly kind: 'sync_meta' } | { readonly kind: 'snapshot'; readonly reads: readonly TransportReadQuery[] };
export interface ReadSyncHeaders { readonly storeUid?: string; readonly schemaVersion?: number; readonly eventsFloorSeq?: number; }
export type TransportReadResult =
  | ({ readonly kind: 'nodes'; readonly items: readonly NodeRecord[]; readonly totalExact: number | null; readonly hasMore: boolean; readonly nextCursor: string | null; readonly asOfSeq: number } & ReadSyncHeaders)
  | ({ readonly kind: 'table'; readonly items: readonly TableRowRecord[]; readonly totalExact: number | null; readonly hasMore: boolean; readonly nextCursor: string | null; readonly asOfSeq: number } & ReadSyncHeaders)
  | ({ readonly kind: 'node'; readonly node: NodeRecord | null; readonly asOfSeq: number } & ReadSyncHeaders) | ({ readonly kind: 'edges'; readonly edges: readonly EdgeRecord[]; readonly asOfSeq: number } & ReadSyncHeaders) | ({ readonly kind: 'tag_counts'; readonly counts: Readonly<Record<string, number>>; readonly asOfSeq: number } & ReadSyncHeaders)
  | { readonly kind: 'sync_meta'; readonly storeUid: string; readonly schemaVersion: number; readonly asOfSeq: number; readonly eventsFloorSeq: number } | { readonly kind: 'snapshot'; readonly storeUid: string; readonly schemaVersion: number; readonly asOfSeq: number; readonly eventsFloorSeq: number; readonly results: readonly TransportReadResult[] };
export type SyncDeltaOp =
  | { readonly kind: 'put_node'; readonly node: NodeRecord } | { readonly kind: 'patch_node'; readonly id: string; readonly patch: JsonObject; readonly version: number; readonly updated_at: number } | { readonly kind: 'delete_node'; readonly id: string; readonly version?: number } | { readonly kind: 'set_tags'; readonly id: string; readonly tags: readonly string[]; readonly version: number; readonly updated_at: number }
  | { readonly kind: 'put_edge'; readonly edge: EdgeRecord } | { readonly kind: 'delete_edge'; readonly src: string; readonly dst: Handle; readonly edgeKind?: string }
  | { readonly kind: 'table_put'; readonly row: TableRowRecord } | { readonly kind: 'table_patch'; readonly table: string; readonly pk: string | number; readonly fields: Readonly<Record<string, SqlScalar>>; readonly version?: number } | { readonly kind: 'table_delete'; readonly table: string; readonly pk: string | number }
  | { readonly kind: 'emit_event'; readonly eventKind: string; readonly target: string; readonly payload?: JsonObject };
export type InboundSyncEvent =
  | { readonly kind: 'hello'; readonly storeId: string; readonly storeUid: string; readonly schemaVersion: number; readonly headSeq: number; readonly eventsFloorSeq: number; readonly maxGap?: number; readonly bootId?: string; readonly uiVersion?: string; readonly stores?: readonly WireStoreMeta[] }
  | { readonly kind: 'delta'; readonly storeId: string; readonly txSeq: number; readonly lastSeq: number; readonly ops: readonly SyncDeltaOp[]; readonly echoedOpIds?: readonly string[] }
  | { readonly kind: 'resync'; readonly storeId: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly schemaVersion?: number; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly requestedSince?: number; readonly maxGap?: number }
  | { readonly kind: 'status'; readonly state: ConnectionState; readonly silent?: boolean };
export interface TransportCommitRequest { readonly storeId: string; readonly clientOpId: string; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[]; }
export type TransportCommitResult =
  | { readonly ok: true; readonly headSeq: number; readonly nodeIds?: readonly string[]; readonly newVersions?: Readonly<Record<EntityKey, number>>; readonly deduplicated?: boolean; readonly outcomeTruncated?: boolean }
  | { readonly ok: false; readonly kind: CommitErrorKind | 'network' | 'auth_required' | 'unknown'; readonly code?: string; readonly message: string; readonly sent?: boolean; readonly pending?: boolean; readonly retryAfterMs?: number; readonly seq?: number; readonly storeUid?: string; readonly serverVersion?: number; readonly serverRecord?: JsonValue; readonly serverNode?: NodeRecord | null; readonly serverRow?: TableRowRecord | null };
export type OpProbeStatus = 'pending' | 'committed' | 'rejected' | 'unknown' | 'not_found';
export interface OpProbeResult { readonly status: OpProbeStatus; readonly committed: boolean; readonly code?: string; readonly headSeq?: number; readonly bootId?: string; readonly outcome?: JsonValue; readonly error?: string; readonly notFound?: boolean; }
export type SyncCursor = { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number | null };
export type ReadResultFor<Q extends TransportReadQuery> = Extract<TransportReadResult, { readonly kind: Q['kind'] extends 'table_get' ? 'table' : Q['kind'] }>;
export interface SyncTransport { connect(cursor: SyncCursor, onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; read<Q extends TransportReadQuery>(storeId: string, query: Q, signal: AbortSignal): Promise<ReadResultFor<Q>>; commit(req: TransportCommitRequest, signal: AbortSignal): Promise<TransportCommitResult>; probeOp?(storeId: string, clientOpId: string, signal: AbortSignal): Promise<OpProbeResult>; }
export interface SharedWorkerLike { onerror?: ((ev: Event) => void) | null; readonly port: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseClientMsg): void; start?(): void; close?(): void }; }
export interface StoreTransportOptions {
  readonly client?: ImpClient; readonly baseUrl?: string; readonly instanceId?: string; readonly workerUrl?: string | null; readonly useSharedWorker?: boolean; readonly tabId?: string; readonly fetch?: typeof fetch;
  readonly createSharedWorker?: (url: string, opts?: { readonly name: string }) => SharedWorkerLike; readonly createEventSource?: (url: string, opts?: { readonly lastEventId?: string }) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>;
  readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly random?: () => number; readonly signal?: AbortSignal;
  readonly onAuthRequired?: () => void; readonly onUiVersion?: (uiVersion: string) => void; readonly onDriveRequest?: (payload: JsonObject) => void;
  readonly onTrace?: (payload: JsonObject | null) => void;
}
export interface StoreTransport extends SyncTransport { readonly tabId: string; readonly mode: 'shared-worker' | 'direct'; readonly uiVersion: string | null; connectMany(cursors: readonly SyncCursor[], onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; pause(): void; reopen(): void; resumeAuth(): void; close(): void; }

const E400 = Symbol();
let G = globalThis, isA = Array.isArray, arr = (v: unknown): unknown[] => isA(v) ? v : [],
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isA(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0,
  setIf = (o: Record<string, unknown>, k: string, v: unknown, ok: (x: unknown) => boolean = (x) => x !== undefined): void => { if (ok(v)) o[k] = v; },
  isN = (v: unknown): v is number => typeof v === 'number', isPk = (v: unknown): v is string | number => isS(v) || isN(v),
  isVis = (): boolean => G.document?.visibilityState !== 'hidden', isAuth = (s: number, m: string): boolean => s === 401 || (s === 403 && !/permission denied|veto/i.test(m)),
  hdrQ = (r: Response, k: string): number | undefined => { let v = r.headers.get(k)?.trim(), n = v && /^\d+$/.test(v) ? +v : -1; return isQ(n) ? n : undefined; },
  rid = (): string => G.crypto?.randomUUID?.() ?? `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`,
  mkErr = <T extends object>(m: string, x: T): Error & T => Object.assign(new Error(m), x),
  rJson = (r: Response): Promise<unknown> => r.json().catch(() => null),
  toSql = (v: SqlScalar): unknown => v === null ? 'Null' : isS(v) ? { Text: v } : typeof v === 'boolean' ? { Bool: v } : Number.isSafeInteger(v) ? { Int: v } : { Real: v },
  mapV = <A, B>(o: Readonly<Record<string, A>>, fn: (v: A) => B): Record<string, B> => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, fn(v)])),
  unSql = (v: unknown): SqlScalar => v === null || v === 'Null' ? null : isPk(v) || typeof v === 'boolean' ? v
    : isO(v) ? ('Json' in v ? JSON.stringify(v.Json) : (v.Text ?? v.Int ?? v.Real ?? v.Bool ?? null) as SqlScalar) : null,
  asNode = (v: unknown): NodeRecord | null => isO(v) && isS(v.id) && isO(v.body) && isQ(v.version)
    ? { id: v.id, tags: arr(v.tags).filter(isS), owner: isS(v.owner) ? v.owner : '', body: v.body as JsonObject, version: v.version, updated_at: isN(v.updated_at) ? v.updated_at : 0 } : null,
  asRow = (table: string, v: unknown, pkHint?: string | number, pkCol?: string): TableRowRecord | null => {
    let c = isO(v) && (isO(v.columns) ? v.columns : isO(v.fields) && v.fields);
    if (!c) return null;
    let fields = mapV(c, unSql), r = pkHint ?? (pkCol && pkCol in fields ? fields[pkCol] : 'id' in fields ? fields.id : fields[Object.keys(fields)[0] ?? '']), ver = (v as Record<string, unknown>).version;
    return { table, pk: isPk(r) ? r : String(r ?? ''), fields, ...(isQ(ver) && { version: ver }) };
  },
  encRead = (q: TransportReadQuery): unknown => {
    if (q.kind === 'node') return { Node: { id: q.id } };
    if (q.kind === 'table_get') return { TableGet: { table: q.table, pk: toSql(q.pk) } };
    if (q.kind === 'edges') return { Edges: { src: q.dir === 'out' ? q.nodeId : null, dst: q.dir === 'in' ? (/^(human|agent|role|node):/.test(q.nodeId) ? q.nodeId : `node:${q.nodeId}`) : null, ...(q.edgeKind && { kind: q.edgeKind }) } };
    if (q.kind === 'tag_counts') return { TagCounts: q.prefix ? { prefix: q.prefix } : {} };
    if (q.kind === 'sync_meta') return 'SyncMeta';
    if (q.kind === 'snapshot') return { Snapshot: { reads: q.reads.map(encRead) } };
    if (q.kind === 'nodes') {
      let o: Record<string, unknown> = {};
      if (q.owner) o.owner = q.owner; if (q.tags?.length) o.tags = q.tags; if (q.anyTags?.length) o.any_tags = q.anyTags; if (q.excludeTags?.length) o.exclude_tags = q.excludeTags;
      if (!q.orderBy && !q.cursor && isQ(q.limit)) o.limit = q.limit + 1;
      return { Nodes: o };
    }
    let filters: { column: string; op: unknown }[] = [], like = false;
    for (let f of q.filters ?? []) {
      if (f.op === 'like') like = true;
      else filters.push({ column: f.col, op: f.op === 'is_null' ? 'IsNull' : f.op === 'is_not_null' ? 'IsNotNull' : f.op === 'in' ? { In: f.vals.map(toSql) } : { [f.op[0]!.toUpperCase() + f.op.slice(1)]: toSql(f.val) } });
    }
    return { TableQuery: { table: q.table, query: { filters, order_by: (q.orderBy ?? []).map((o) => ({ column: o.col, desc: o.dir === 'desc' })), ...(!like && !q.cursor && isQ(q.limit) && { limit: q.limit + 1 }) } } };
  },
  page = <T>(xs: T[], cur: string | undefined, lim: number | undefined) => {
    let off = cur && /^\d+$/.test(cur) ? +cur : 0, s = off ? xs.slice(off) : xs, more = isQ(lim) && s.length > lim;
    return { items: more ? s.slice(0, lim) : s, hasMore: more, nextCursor: more ? String(off + lim!) : null, totalExact: more ? null : xs.length };
  },
  decRead = (q: TransportReadQuery, d: unknown, asOfSeq: number, h: ReadSyncHeaders): TransportReadResult => {
    if (!isO(d)) throw new Error('Invalid read response');
    if (q.kind === 'node') return { kind: 'node', node: asNode(d.Node), asOfSeq, ...h };
    if (q.kind === 'table_get') { let r = asRow(q.table, d.TableRow, q.pk); return { kind: 'table', items: r ? [r] : [], totalExact: r ? 1 : 0, hasMore: false, nextCursor: null, asOfSeq, ...h }; }
    if (q.kind === 'edges') return { kind: 'edges', edges: arr(d.Edges).flatMap((e): EdgeRecord[] => isO(e) && isS(e.src) && isS(e.dst) ? [{ src: e.src, dst: e.dst as Handle, kind: isS(e.kind) ? e.kind : '', created_at: isN(e.created_at) ? e.created_at : 0 }] : []), asOfSeq, ...h };
    if (q.kind === 'tag_counts') { let counts: Record<string, number> = {}; for (let x of arr(d.TagCounts)) if (isO(x) && isS(x.tag) && isN(x.count)) counts[x.tag] = x.count; return { kind: 'tag_counts', counts, asOfSeq, ...h }; }
    let mh = (m: Record<string, unknown>) => ({ storeUid: isS(m.store_uid) ? m.store_uid : h.storeUid ?? '', schemaVersion: isQ(m.schema_version) ? m.schema_version : h.schemaVersion ?? 0, eventsFloorSeq: isQ(m.events_floor_seq) ? m.events_floor_seq : h.eventsFloorSeq ?? 0 });
    if (q.kind === 'sync_meta') { let m = isO(d.SyncMeta) ? d.SyncMeta : {}; return { kind: 'sync_meta', ...mh(m), asOfSeq: isQ(m.head_seq) ? m.head_seq : asOfSeq }; }
    if (q.kind === 'snapshot') {
      if (!isO(d.Snapshot)) throw new Error('Invalid snapshot');
      let s = d.Snapshot, sq = isQ(s.seq) ? s.seq : asOfSeq, rs = arr(s.results), sh = mh(s);
      return { kind: 'snapshot', ...sh, asOfSeq: sq, results: q.reads.map((rq, i) => decRead(rq, rs[i], sq, sh)) };
    }
    if (q.kind === 'nodes') {
      let raw = arr(d.Nodes), xs = raw.flatMap((x) => asNode(x) ?? []);
      if (q.orderBy) { let { field: f, dir } = q.orderBy, m = dir === 'desc' ? -1 : 1, g = (n: NodeRecord) => f === 'id' ? n.id : f === 'updated_at' ? n.updated_at : n.body[f.slice(5)]; xs.sort((a, b) => { let x = g(a) ?? '', y = g(b) ?? ''; return x === y ? 0 : x < y ? -m : m; }); }
      // StoreRead::Nodes enforces limit.unwrap_or(100).clamp(1, 500) without a cursor; surface truncation truthfully.
      let pg = page(xs, q.cursor, q.limit);
      if (raw.length >= (!q.orderBy && !q.cursor && isQ(q.limit) ? (q.limit! < 500 ? Infinity : 500) : 100)) { pg.hasMore = true; pg.totalExact = null; }
      return { kind: 'nodes', ...pg, asOfSeq, ...h };
    }
    let xs = arr(d.TableRows).flatMap((x) => asRow(q.table, x, undefined, q.pkCol) ?? []);
    for (let f of q.filters ?? []) if (f.op === 'like') xs = xs.filter((r) => isS(r.fields[f.col]) && isS(f.val) && sqlLike(r.fields[f.col] as string, f.val));
    return { kind: 'table', ...page(xs, q.cursor, q.limit), asOfSeq, ...h };
  },
  encOp = (o: CommitOp): unknown => 'TablePut' in o ? { TablePut: { ...o.TablePut, pk: toSql(o.TablePut.pk), values: mapV(o.TablePut.values, toSql) } }
    : 'TablePatch' in o ? { TablePatch: { ...o.TablePatch, pk: toSql(o.TablePatch.pk), fields: mapV(o.TablePatch.fields, toSql) } }
    : 'TableDelete' in o ? { TableDelete: { ...o.TableDelete, pk: toSql(o.TableDelete.pk) } } : o;

export const isValidClientOpId = (id: string): boolean => /^(?!\.\.?$)[\w.:-]{1,128}$/.test(id);

export function sqlLike(t: string, p: string): boolean {
  let i = 0, j = 0, s = -1, m = 0;
  while (i < t.length) {
    if (p[j] === '%') { s = j++; m = i; }
    else if (p[j] === '\\' ? t[i] === p[++j] : p[j] === '_' || t[i] === p[j]) { i++; j++; }
    else if (s < 0) return false;
    else { j = s + 1; i = ++m; }
  }
  while (p[j] === '%') j++;
  return j === p.length;
}

export function createStoreTransport(o: StoreTransportOptions = {}): StoreTransport {
  type RawRead = { d: unknown; sq: number; h: ReadSyncHeaders };
  let cl = o.client, base = (cl?.baseUrl ?? o.baseUrl ?? '').trim().replace(/\/+$/, ''), iid = (cl?.instanceId ?? o.instanceId ?? '').trim(), isBearer = cl?.authKind === 'bearer',
    isCross = /^[a-z][a-z0-9+.-]*:\/\//i.test(base) && (!G.location?.origin || new URL(base).origin !== G.location.origin),
    tabId = o.tabId ?? rid(), fx = o.fetch ?? (typeof G.fetch === 'function' ? G.fetch.bind(G) : undefined as unknown as typeof fetch),
    rel = (p: string, sid: string): string => !sid || sid === 'default' ? p : `${p}?store_id=${encodeURIComponent(sid)}`,
    call = (p: string, sid: string, signal: AbortSignal, body?: string) => { let init: RequestInit = { cache: 'no-store', signal, ...(body !== undefined && { method: 'POST', headers: { 'content-type': 'application/json' }, body }) }; return cl ? cl.fetch(rel(p, sid), init) : fx(base + rel(p, sid), { credentials: 'same-origin', ...init }); },
    wantSw = !isBearer && o.useSharedWorker !== false && o.workerUrl !== null && (!!o.createSharedWorker || (!o.createEventSource && !isCross && typeof SharedWorker === 'function')),
    mode: 'shared-worker' | 'direct' = wantSw ? 'shared-worker' : 'direct', swFail = false, uiVer: string | null = null, auth = false, closed = false, sseLive = false,
    isOff = (): boolean => !sseLive && G.navigator?.onLine === false,
    probing = false, hidAt = isVis() ? 0 : Date.now(),
    br: { send(m: SseClientMsg): void; close(): void } | null = null,
    subs = new Set<{ stores: Map<string, WireStoreCursor>; emit(e: InboundSyncEvent): void; reset(): void; push(e: WireStoreEvent): void }>(),
    inflight = new Map<string, { ac: AbortController; n: number; p: Promise<RawRead> }>(), rgen = new Map<string, number>(),
    bumpGen = (sid: string): void => { rgen.set(sid, (rgen.get(sid) ?? 0) + 1); },
    bcast = (e: InboundSyncEvent): void => { for (let s of [...subs]) s.emit(e); },
    onAuth = (): void => { sseLive = false; if (auth) return; auth = true; br?.send({ type: 'pause_auth' }); bcast({ kind: 'status', state: 'auth_required' }); try { o.onAuthRequired?.(); } catch {} },
    onVer = (v: string): void => { if (v && v !== uiVer) { uiVer = v; try { o.onUiVersion?.(v); } catch {} } },
    onMsg = (m: SseWorkerMsg): void => {
      if (closed) return;
      if (m.type === 'ping') br?.send({ type: 'pong', tabId });
      else if (m.type === 'ui_version') onVer(m.uiVersion);
      else if (m.type === 'ui_drive_req') { if (m.tabId === tabId && isO(m.payload)) try { o.onDriveRequest?.(m.payload as JsonObject); } catch {} }
      else if (m.type === 'trace') { if (!auth) try { o.onTrace?.(isO(m.payload) ? m.payload as JsonObject : null); } catch {} }
      else if (m.type === 'status') {
        sseLive = !auth && m.state === 'live';
        if (m.state === 'auth_required') onAuth();
        else if (!auth) bcast({ kind: 'status', state: m.state, ...(m.silent !== undefined && { silent: m.silent }) });
      } else if (m.type === 'hello') {
        if (auth) return;
        sseLive = true;
        if (m.hello.uiVersion) onVer(m.hello.uiVersion);
        let byId = new Map((m.hello.stores ?? []).map((x) => [x.storeId, x]));
        for (let s of [...subs]) {
          let hits = [...s.stores.keys()].flatMap((k) => byId.get(k) ?? []);
          if (!hits.length && s.stores.has(m.hello.storeId)) hits = [m.hello];
          for (let x of hits) {
            let c = s.stores.get(x.storeId);
            if (c) s.stores.set(x.storeId, { storeId: x.storeId, storeUid: c.storeUid ?? x.storeUid, sinceSeq: c.sinceSeq, schemaVersion: c.schemaVersion ?? x.schemaVersion });
            s.emit({ kind: 'hello', ...m.hello, ...x });
          }
        }
      } else if (m.type === 'resync') {
        if (auth) return;
        let r = m.resync; bumpGen(r.storeId);
        for (let s of [...subs]) { let c = s.stores.get(r.storeId); if (c) { s.stores.set(r.storeId, { ...c, storeUid: r.storeUid ?? c.storeUid ?? null, sinceSeq: r.headSeq ?? c.sinceSeq, ...(r.schemaVersion !== undefined && { schemaVersion: r.schemaVersion }) }); s.reset(); s.emit({ kind: 'resync', ...r }); } }
        if (r.reason === 'cursor_ahead' && mode === 'shared-worker') drift();
      } else if (m.type === 'event') { if (!auth) sseLive = true; bumpGen(m.event.storeId); for (let s of [...subs]) if (s.stores.has(m.event.storeId)) s.push(m.event); }
    },
    ok = (): boolean => !closed && !auth && subs.size > 0,
    minC = (): Map<string, WireStoreCursor> => { let m = new Map<string, WireStoreCursor>(); for (let s of subs) for (let [k, c] of s.stores) if ((m.get(k)?.sinceSeq ?? Infinity) > c.sinceSeq) m.set(k, c); return m; },
    sendSub = (cursors: WireStoreCursor[]) => openBr().send({ type: 'subscribe', tabId, visible: isVis(), cursors }),
    resub = (): void => { if (ok()) { let all = [...minC().values()]; if (all.length) sendSub(all); } },
    hide = (): void => { sseLive = false; let c = br; br = null; c?.close(); },
    openBr = () => {
      if (br) return br;
      if (wantSw && !swFail) try {
        let u = o.workerUrl ?? `${base}/core/transports/sse_worker.js`, name = iid ? `imp-sse-v2:${iid}` : base ? `imp-sse-v2:${base}` : 'imp-sse-v2',
          w = o.createSharedWorker ? o.createSharedWorker(u, { name }) : new SharedWorker(u, { type: 'module', name }),
          ac = new AbortController(), c = { send: (m: SseClientMsg) => w.port.postMessage(m), close: () => { ac.abort(); w.onerror = w.port.onmessage = null; try { w.port.postMessage({ type: 'close', tabId }); w.port.close?.(); } catch {} } };
        w.onerror = () => { if (!closed && !swFail) { swFail = true; hide(); resub(); } };
        w.port.onmessage = (e) => { let d = e.data; if (isO(d)) d.type === 'locked' && isS(d.tabId) ? void G.navigator?.locks?.request(d.tabId, { signal: ac.signal }, () => { if (!closed && !auth && br === c) { hide(); resub(); } }).catch(() => {}) : onMsg(d as unknown as SseWorkerMsg); };
        w.port.start?.(); if (base || iid) w.port.postMessage({ type: 'init', ...(base && { baseUrl: base }), ...(iid && { instanceId: iid }) }); mode = 'shared-worker'; return br = c;
      } catch { swFail = true; }
      mode = 'direct';
      let useClEs = !!cl && !o.createEventSource, useClPr = !!cl && !o.probeAuth,
        hub = createSseMuxHub({ ...o, eventsUrl: (useClEs ? '' : base) + '/api/events', authProbeUrl: (useClPr ? '' : base) + '/api/auth/status', heartbeatMs: 0, ...(useClEs && { createEventSource: (u, eo) => cl!.openSse(u, isBearer || isCross ? eo : undefined) }), probeAuth: o.probeAuth ?? ((u) => useClPr ? probeAuthStatus(u, (p, i) => cl!.fetch(String(p), i), 2500, null) : probeAuthStatus(u, fx)) }),
        port: MuxPort = { onmessage: null, postMessage: onMsg };
      hub.attachPort(port);
      return br = { send: (m) => port.onmessage?.({ data: m } as MessageEvent), close: () => hub.dispose() };
    },
    reopen = (): void => { if (!ok()) return; if (!br) return resub(); if (mode === 'shared-worker' && !G.navigator?.locks) { hide(); resub(); } br?.send({ type: 'retry', force: true }); },
    drift = (): void => {
      if (!ok() || probing || isOff()) return;
      probing = true; let sig = AbortSignal.timeout(4e3);
      void Promise.all([...minC().keys()].map(async (id) => {
        let m = await read(id, { kind: 'sync_meta' }, sig), c = minC().get(id);
        return !!c && !!(m.storeUid || m.asOfSeq) && (m.asOfSeq !== c.sinceSeq || !!(c.storeUid && m.storeUid && m.storeUid !== c.storeUid) || !!(c.schemaVersion != null && m.schemaVersion && m.schemaVersion !== c.schemaVersion));
      })).then((ds) => { if (ds.some(Boolean)) reopen(); }, () => {}).finally(() => { probing = false; });
    },
    vis = (): void => { let v = isVis(); br?.send({ type: 'visibility', tabId, visible: v }); if (!v) { hidAt ||= Date.now(); return; } let f = hidAt > 0 && Date.now() - hidAt >= 1e4; hidAt = 0; if (ok()) !br ? resub() : f ? reopen() : (br.send({ type: 'retry' }), drift()); },
    show = (e: Event): void => { let p = !!(e as { persisted?: boolean }).persisted; if (!br) { resub(); if (p && mode === 'shared-worker') drift(); } else if (p) reopen(); },
    evs = [['online', reopen], ['offline', () => { sseLive = false; if (!auth) bcast({ kind: 'status', state: 'offline' }); }], ['pagehide', hide], ['pageshow', show]] as const,
    authErr = (m = 'Unauthorized'): Error => mkErr(m, { name: 'AuthRequiredError' }),
    readOnce = async (storeId: string, body: string, signal: AbortSignal): Promise<RawRead> => {
      let r = await call('/api/read', storeId, signal, body);
      if (r.status === 401) { onAuth(); throw authErr(); }
      let d = await rJson(r);
      if (!r.ok) { let m = isO(d) && isS(d.error) ? d.error : `read ${r.status}`; if (isAuth(r.status, m)) { onAuth(); throw authErr(m); } throw mkErr(m, { status: r.status }); }
      let h: Record<string, unknown> = {}, hp = 'x-imp-store-';
      setIf(h, 'storeUid', r.headers.get(hp + 'uid')?.trim() || undefined); setIf(h, 'schemaVersion', hdrQ(r, hp + 'schema-version')); setIf(h, 'eventsFloorSeq', hdrQ(r, hp + 'floor-seq'));
      return { d, sq: hdrQ(r, hp + 'seq') ?? 0, h: h as ReadSyncHeaders };
    },
    read = <Q extends TransportReadQuery>(storeId: string, query: Q, signal: AbortSignal): Promise<ReadResultFor<Q>> => {
      let ab = () => mkErr('Aborted', { name: 'AbortError' });
      if (signal.aborted) return Promise.reject(ab());
      let body = JSON.stringify(encRead(query)), key = `${rgen.get(storeId) ?? 0}\0${storeId}\0${body}`, slot = inflight.get(key);
      if (!slot) {
        let ac = new AbortController(), entry = { ac, n: 0, p: null as unknown as Promise<RawRead> };
        entry.p = readOnce(storeId, body, ac.signal).finally(() => { if (inflight.get(key) === entry) inflight.delete(key); });
        inflight.set(key, slot = entry);
      }
      let cur = slot; cur.n++;
      return new Promise<ReadResultFor<Q>>((res, rej) => {
        let done = false,
          onAbort = (): void => { if (done) return; done = true; if (--cur.n <= 0) { if (inflight.get(key) === cur) inflight.delete(key); cur.ac.abort(); } rej(ab()); },
          fin = (fn: () => void) => { if (!done) { done = true; signal.removeEventListener('abort', onAbort); fn(); } };
        signal.addEventListener('abort', onAbort, { once: true });
        cur.p.then((w) => fin(() => { try { res(decRead(query, w.d, w.sq, w.h) as ReadResultFor<Q>); } catch (e) { rej(e); } }), (e) => fin(() => rej(e)));
      });
    },
    toOp = async (ev: WireStoreEvent, sig: AbortSignal): Promise<SyncDeltaOp | null> => {
      let p = isO(ev.payload) ? ev.payload : {}, k = ev.kind, ver = isQ(p.version) ? { version: p.version } : {}, id = isS(p.id) ? p.id : ev.target;
      if (k === 'node.put') {
        let n = asNode({ ...p, updated_at: p.updated_at ?? ev.createdAt }); if (n) return { kind: 'put_node', node: n };
        let r = await read(ev.storeId, { kind: 'node', id }, sig);
        return r.node ? { kind: 'put_node', node: r.node } : { kind: 'delete_node', id, ...ver };
      }
      if (k === 'node.deleted') return { kind: 'delete_node', id, ...ver };
      if (k === 'node.tags_added' || k === 'node.tags_removed') return isS(p.id) && isA(p.tags) && isQ(p.version) ? { kind: 'set_tags', id: p.id, tags: p.tags.filter(isS), version: p.version, updated_at: ev.createdAt } : null;
      if ((k === 'edge.put' || k === 'edge.deleted') && isS(p.src) && isS(p.dst)) { let ek = isS(p.kind) ? p.kind : '', dst = p.dst as Handle; return k === 'edge.put' ? { kind: 'put_edge', edge: { src: p.src, dst, kind: ek, created_at: ev.createdAt } } : { kind: 'delete_edge', src: p.src, dst, edgeKind: ek }; }
      if ((k === 'table.put' || k === 'table.patch' || k === 'table.deleted') && isS(p.table) && isPk(p.pk)) {
        let { table, pk } = p;
        if (k === 'table.deleted') return { kind: 'table_delete', table, pk };
        if (k === 'table.patch' && isO(p.fields)) return { kind: 'table_patch', table, pk, fields: mapV(p.fields, unSql), ...ver };
        let inl = asRow(table, isO(p.row) ? p.row : p, pk); if (inl) return { kind: 'table_put', row: inl };
        let intPk = '' + +pk === pk && Number.isSafeInteger(+pk) ? +pk : null,
          getR = (key: string | number, a4: boolean): Promise<TableRowRecord | null | typeof E400> => read(ev.storeId, { kind: 'table_get', table, pk: key }, sig)
            .then((r) => r.items[0] ?? null, (e: unknown) => { if (a4 && isO(e) && e.status === 400) return E400; throw e; }),
          first = await getR(pk, intPk !== null), row = first === E400 ? (await getR(intPk!, false)) as TableRowRecord | null : first;
        if (!row) return { kind: 'table_delete', table, pk: first === E400 ? intPk! : pk };
        if (k === 'table.patch' && isA(p.fields)) { let fields: Record<string, SqlScalar> = {}; for (let c of p.fields) if (isS(c) && c in row.fields) fields[c] = row.fields[c]!; return { kind: 'table_patch', table, pk: row.pk, fields, ...(row.version !== undefined && { version: row.version }) }; }
        return { kind: 'table_put', row };
      }
      return { kind: 'emit_event', eventKind: k, target: ev.target, ...(isO(ev.payload) && { payload: ev.payload as JsonObject }) };
    },
    connectMany = (cursors: readonly SyncCursor[], emit: (e: InboundSyncEvent) => void, signal: AbortSignal): void => {
      if (closed || signal.aborted || !cursors.length) return;
      let ac = new AbortController(), q = Promise.resolve(), g = 0,
        norm: WireStoreCursor[] = cursors.map((c) => ({ storeId: c.storeId, storeUid: c.storeUid ?? c.storeEpoch ?? null, sinceSeq: c.sinceSeq, ...(c.schemaVersion != null && { schemaVersion: c.schemaVersion }) })),
        sub = {
          stores: new Map(norm.map((c) => [c.storeId, c])), emit,
          reset() { g++; ac.abort(); ac = new AbortController(); q = Promise.resolve(); },
          push(ev: WireStoreEvent) {
            let my = g, sig = ac.signal, alive = () => my === g && !sig.aborted && !signal.aborted;
            q = q.then(async () => {
              if (!alive() || auth) return;
              try {
                let op = await toOp(ev, sig);
                if (!alive() || auth) return;
                let c = sub.stores.get(ev.storeId); if (c && ev.seq > c.sinceSeq) sub.stores.set(ev.storeId, { ...c, sinceSeq: ev.seq });
                emit({ kind: 'delta', storeId: ev.storeId, txSeq: ev.seq, lastSeq: ev.seq, ops: op ? [op] : [], ...(ev.clientOpId && { echoedOpIds: [ev.clientOpId] }) });
              } catch (e) {
                if (alive() && !(e instanceof Error && e.name === 'AuthRequiredError')) { sub.reset(); emit({ kind: 'resync', storeId: ev.storeId, reason: 'gap_exceeded' }); }
              }
            });
          },
        };
      subs.add(sub);
      auth ? emit({ kind: 'status', state: 'auth_required' }) : sendSub(norm);
      signal.addEventListener('abort', () => {
        if (!subs.delete(sub)) return; sub.reset();
        let rm = [...sub.stores.keys()].filter((k) => ![...subs].some((x) => x.stores.has(k)));
        if (rm.length) br?.send({ type: 'unsubscribe', tabId, storeIds: rm });
        if (!subs.size) hide();
      }, { once: true });
    },
    bind = (k: 'addEventListener' | 'removeEventListener'): void => { for (let [ev, fn] of evs) G[k]?.(ev, fn); G.document?.[k]?.('visibilitychange', vis); },
    close = (): void => {
      if (closed) return; closed = true; o.signal?.removeEventListener('abort', close);
      for (let s of subs) s.reset(); subs.clear(); for (let c of inflight.values()) c.ac.abort(); inflight.clear(); hide(); bind('removeEventListener');
    };
  bind('addEventListener');
  o.signal?.aborted ? close() : o.signal?.addEventListener('abort', close, { once: true });

  return {
    tabId, get mode() { return mode; }, get uiVersion() { return uiVer; },
    connect: (c, fn, s) => connectMany([c], fn, s), connectMany, read, pause: hide, reopen, close,
    resumeAuth() { auth = false; if (br) br.send({ type: 'resume_auth' }); else if (subs.size) { openBr().send({ type: 'resume_auth' }); resub(); } },
    async commit(req, signal) {
      let fail = (kind: CommitErrorKind | 'network' | 'auth_required' | 'unknown', message: string, sent = true, x?: object): TransportCommitResult => ({ ok: false, kind, message, sent, ...x });
      if (!isValidClientOpId(req.clientOpId)) return fail('validation', 'Invalid client_op_id', false);
      if (closed || signal.aborted || isOff()) return fail('network', 'Unavailable', false);
      bumpGen(req.storeId);
      let r: Response;
      try {
        let preconditions = req.preconditions.map((p) => 'TableVersion' in p ? { TableVersion: { ...p.TableVersion, pk: toSql(p.TableVersion.pk) } } : p);
        r = await call('/api/commit', req.storeId, signal, JSON.stringify({ client_op_id: req.clientOpId, preconditions, ops: req.ops.map(encOp) }));
      } catch (e) { return fail('network', e instanceof Error ? e.message : 'Network error'); }
      finally { bumpGen(req.storeId); }
      let raw = await rJson(r), d = isO(raw) ? raw : {}, s = r.status;
      if (s === 202) return fail('unknown', 'pending', true, { pending: true });
      if (r.ok && isQ(d.head_seq)) {
        let nodeIds: string[] = [], nv: Record<EntityKey, number> = {}, opPks = new Map<string, (string | number)[]>();
        for (let op of req.ops) if ('TablePut' in op || 'TablePatch' in op) { let x = 'TablePut' in op ? op.TablePut : op.TablePatch; if (isPk(x.pk)) { let a = opPks.get(x.table) ?? []; a.push(x.pk); opPks.set(x.table, a); } }
        for (let x of arr(d.nodes)) { let n = asNode(x); if (n) { nodeIds.push(n.id); nv[`node:${n.id}`] = n.version; } }
        for (let x of arr(d.table_rows)) if (isO(x) && isS(x.table)) {
          let row = asRow(x.table, x.row, isPk(x.pk) ? x.pk : opPks.get(x.table)?.shift()); if (row?.version !== undefined) nv[`row:${row.table}:${JSON.stringify(row.pk)}`] = row.version;
        }
        let out: Record<string, unknown> = { ok: true, headSeq: d.head_seq };
        if (nodeIds.length) out.nodeIds = nodeIds; if (Object.keys(nv).length) out.newVersions = nv;
        if (d.deduped === true) out.deduplicated = true; if (d.outcome_truncated === true) out.outcomeTruncated = true;
        return out as TransportCommitResult;
      }
      let msg = isS(d.error) ? d.error : `commit ${s}`, code = isS(d.code) ? d.code : undefined;
      if (isAuth(s, msg)) { onAuth(); return fail('auth_required', msg); }
      if (s === 403) return fail(/veto/i.test(msg) ? 'vetoed' : 'permission', msg);
      if (s === 409) {
        if (code === 'E_IDEMPOTENCY_MISMATCH' || code === 'E_OP_UNKNOWN') return fail(code === 'E_OP_UNKNOWN' ? 'unknown' : 'idempotency', msg, true, { code });
        let sr = (d.server_record ?? null) as JsonValue, sn = asNode(sr),
          tv = req.preconditions.find((p): p is Extract<Precondition, { TableVersion: unknown }> => 'TableVersion' in p)?.TableVersion,
          out: Record<string, unknown> = { code: code ?? 'E_CAS_CONFLICT', serverRecord: sr, serverNode: sn, serverRow: !sn && tv && isPk(tv.pk) ? asRow(tv.table, sr, tv.pk) : null };
        setIf(out, 'seq', d.seq, isQ); setIf(out, 'storeUid', d.store_uid, isS); setIf(out, 'serverVersion', d.server_version, isQ);
        return fail('precondition', msg, true, out);
      }
      let ra = r.headers.get('retry-after')?.trim(), rn = ra ? Math.min(3e5, Math.max(250, Number.isFinite(+ra) ? Math.round(+ra * 1e3) : Date.parse(ra) - Date.now())) : NaN;
      return fail(s === 400 || s === 422 ? 'validation' : s === 508 ? 'depth' : 'backend', msg, true, { ...(code && { code }), ...(Number.isFinite(rn) && { retryAfterMs: rn }) });
    },
    async probeOp(storeId, clientOpId, signal) {
      if (!isValidClientOpId(clientOpId)) throw new Error('Invalid client_op_id');
      let r = await call(`/api/ops/${encodeURIComponent(clientOpId)}`, storeId, signal);
      if (r.status === 401 || r.status === 403) { onAuth(); throw authErr(); }
      if (r.status === 404) return { status: 'not_found', committed: false, notFound: true };
      let d = await rJson(r);
      if (!r.ok || !isO(d)) throw new Error(isO(d) && isS(d.error) ? d.error : `probe ${r.status}`);
      let status: OpProbeStatus = (['pending', 'committed', 'rejected'] as unknown[]).includes(d.status) ? d.status as OpProbeStatus : 'unknown',
        out: Record<string, unknown> = { status, committed: status === 'committed' };
      setIf(out, 'headSeq', d.seq, isQ); setIf(out, 'bootId', d.boot_id, isS); setIf(out, 'code', d.code, isS); setIf(out, 'error', d.error, isS);
      if ('outcome' in d) out.outcome = d.outcome;
      return out as unknown as OpProbeResult;
    },
  };
}
