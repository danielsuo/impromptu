// Impromptu Store SyncTransport: SharedWorker/EventSource SSE + POST /api/{read,commit} + GET /api/ops/{id} (ui/SPEC.md §4.3-§4.4).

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
export interface OpProbeResult { readonly status: OpProbeStatus; readonly committed: boolean; readonly headSeq?: number; readonly bootId?: string; readonly outcome?: JsonValue; readonly error?: string; readonly notFound?: boolean; }
export type SyncCursor = { readonly storeId: string; readonly storeUid?: string | null; readonly storeEpoch?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number | null };
export type ReadResultFor<Q extends TransportReadQuery> = Extract<TransportReadResult, { readonly kind: Q['kind'] extends 'table_get' ? 'table' : Q['kind'] }>;
export interface SyncTransport { connect(cursor: SyncCursor, onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; read<Q extends TransportReadQuery>(storeId: string, query: Q, signal: AbortSignal): Promise<ReadResultFor<Q>>; commit(req: TransportCommitRequest, signal: AbortSignal): Promise<TransportCommitResult>; probeOp?(storeId: string, clientOpId: string, signal: AbortSignal): Promise<OpProbeResult>; }
export interface SharedWorkerLike { onerror?: ((ev: Event) => void) | null; readonly port: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseClientMsg): void; start?(): void; close?(): void }; }
export interface StoreTransportOptions {
  readonly baseUrl?: string; readonly workerUrl?: string | null; readonly useSharedWorker?: boolean; readonly tabId?: string; readonly fetch?: typeof fetch;
  readonly createSharedWorker?: (url: string) => SharedWorkerLike; readonly createEventSource?: (url: string) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>;
  readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly random?: () => number; readonly signal?: AbortSignal;
  readonly onAuthRequired?: () => void; readonly onUiVersion?: (uiVersion: string) => void; readonly onDriveRequest?: (payload: JsonObject) => void;
}
export interface StoreTransport extends SyncTransport { readonly tabId: string; readonly mode: 'shared-worker' | 'direct'; readonly uiVersion: string | null; connectMany(cursors: readonly SyncCursor[], onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; resumeAuth(): void; close(): void; }

const FOP: Record<string, string> = { eq: 'Eq', ne: 'Ne', gt: 'Gt', gte: 'Gte', lt: 'Lt', lte: 'Lte' };
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const hdrQ = (r: Response, k: string): number | undefined => { const v = r.headers.get(k)?.trim(); if (!v || !/^\d+$/.test(v)) return undefined; const n = Number(v); return isQ(n) ? n : undefined; };
const E400 = Symbol();
const rid = (): string => globalThis.crypto?.randomUUID?.() ?? `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`;
const httpErr = (m: string, status: number): Error & { status: number } => Object.assign(new Error(m), { status });
export const isValidClientOpId = (id: string): boolean => id !== '.' && id !== '..' && /^[A-Za-z0-9._:-]{1,128}$/.test(id);

export function sqlLike(t: string, p: string): boolean {
  let i = 0, j = 0, s = -1, m = 0;
  while (i < t.length) {
    if (j < p.length && p[j] === '\\' && j + 1 < p.length && t[i] === p[j + 1]) { i++; j += 2; }
    else if (j < p.length && p[j] !== '\\' && (p[j] === '_' || p[j] === t[i])) { i++; j++; }
    else if (j < p.length && p[j] === '%') { s = j++; m = i; }
    else if (s >= 0) { j = s + 1; i = ++m; } else return false;
  }
  while (p[j] === '%') j++;
  return j === p.length;
}

const toSql = (v: SqlScalar): unknown => v === null ? 'Null' : isS(v) ? { Text: v } : typeof v === 'boolean' ? { Bool: v } : Number.isSafeInteger(v) ? { Int: v } : { Real: v };
const mapSql = (m: Readonly<Record<string, SqlScalar>>): Record<string, unknown> => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, toSql(v)]));
const unSql = (v: unknown): SqlScalar => v === null || v === 'Null' ? null : isS(v) || typeof v === 'number' || typeof v === 'boolean' ? v
  : isO(v) ? ('Json' in v ? JSON.stringify(v['Json']) : (['Text', 'Int', 'Real', 'Bool'].map((k) => v[k]).find((x) => x !== undefined) as SqlScalar ?? null)) : null;
const asNode = (v: unknown): NodeRecord | null => isO(v) && isS(v['id']) && isO(v['body']) && isQ(v['version'])
  ? { id: v['id'], tags: Array.isArray(v['tags']) ? v['tags'].filter(isS) : [], owner: isS(v['owner']) ? v['owner'] : '', body: v['body'] as JsonObject, version: v['version'], updated_at: typeof v['updated_at'] === 'number' ? v['updated_at'] : 0 } : null;
const asRow = (table: string, v: unknown, pkHint?: string | number, pkCol?: string): TableRowRecord | null => {
  const cols = isO(v) ? (isO(v['columns']) ? v['columns'] : isO(v['fields']) ? v['fields'] : null) : null;
  if (!cols) return null;
  const fields: Record<string, SqlScalar> = {}; for (const [k, x] of Object.entries(cols)) fields[k] = unSql(x);
  const raw = pkHint ?? (pkCol && pkCol in fields ? fields[pkCol] : 'id' in fields ? fields['id'] : fields[Object.keys(fields)[0] ?? '']);
  const pk = isS(raw) || typeof raw === 'number' ? raw : String(raw ?? '');
  return isO(v) && isQ(v['version']) ? { table, pk, fields, version: v['version'] } : { table, pk, fields };
};
const encRead = (q: TransportReadQuery): unknown => {
  if (q.kind === 'node') return { Node: { id: q.id } };
  if (q.kind === 'table_get') return { TableGet: { table: q.table, pk: toSql(q.pk) } };
  if (q.kind === 'edges') return { Edges: { src: q.dir === 'out' ? q.nodeId : null, dst: q.dir === 'in' ? (/^(?:human|agent|role|node):/.test(q.nodeId) ? q.nodeId : `node:${q.nodeId}`) : null, ...(q.edgeKind ? { kind: q.edgeKind } : {}) } };
  if (q.kind === 'tag_counts') return { TagCounts: q.prefix ? { prefix: q.prefix } : {} };
  if (q.kind === 'sync_meta') return 'SyncMeta';
  if (q.kind === 'snapshot') return { Snapshot: { reads: q.reads.map(encRead) } };
  if (q.kind === 'nodes') {
    const o: Record<string, unknown> = {};
    if (q.owner) o['owner'] = q.owner; if (q.tags?.length) o['tags'] = q.tags; if (q.anyTags?.length) o['any_tags'] = q.anyTags; if (q.excludeTags?.length) o['exclude_tags'] = q.excludeTags;
    if (!q.orderBy && !q.cursor && isQ(q.limit)) o['limit'] = q.limit + 1;
    return { Nodes: o };
  }
  const filters: { column: string; op: unknown }[] = []; let like = false;
  for (const f of q.filters ?? []) {
    if (f.op === 'like') like = true;
    else if (f.op === 'is_null') filters.push({ column: f.col, op: 'IsNull' });
    else if (f.op === 'is_not_null') filters.push({ column: f.col, op: 'IsNotNull' });
    else filters.push({ column: f.col, op: f.op === 'in' ? { In: f.vals.map(toSql) } : { [FOP[f.op]!]: toSql(f.val) } });
  }
  return { TableQuery: { table: q.table, query: { filters, order_by: (q.orderBy ?? []).map((o) => ({ column: o.col, desc: o.dir === 'desc' })), ...(!like && !q.cursor && isQ(q.limit) ? { limit: q.limit + 1 } : {}) } } };
};
const page = <T>(xs: T[], cur: string | undefined, lim: number | undefined) => {
  const off = cur && /^\d+$/.test(cur) ? Number(cur) : 0, s = off ? xs.slice(off) : xs, more = isQ(lim) && s.length > lim;
  return { items: more ? s.slice(0, lim) : s, hasMore: more, nextCursor: more ? String(off + lim!) : null, totalExact: more ? null : xs.length };
};
const decRead = (q: TransportReadQuery, d: unknown, asOfSeq: number, h: ReadSyncHeaders): TransportReadResult => {
  if (!isO(d)) throw new Error('Invalid read response');
  if (q.kind === 'node') return { kind: 'node', node: asNode(d['Node']), asOfSeq, ...h };
  if (q.kind === 'table_get') { const r = asRow(q.table, d['TableRow'], q.pk); return { kind: 'table', items: r ? [r] : [], totalExact: r ? 1 : 0, hasMore: false, nextCursor: null, asOfSeq, ...h }; }
  if (q.kind === 'edges') return { kind: 'edges', edges: (Array.isArray(d['Edges']) ? d['Edges'] : []).flatMap((e): EdgeRecord[] => isO(e) && isS(e['src']) && isS(e['dst']) ? [{ src: e['src'], dst: e['dst'] as Handle, kind: isS(e['kind']) ? e['kind'] : '', created_at: typeof e['created_at'] === 'number' ? e['created_at'] : 0 }] : []), asOfSeq, ...h };
  if (q.kind === 'tag_counts') { const counts: Record<string, number> = {}; for (const x of Array.isArray(d['TagCounts']) ? d['TagCounts'] : []) if (isO(x) && isS(x['tag']) && typeof x['count'] === 'number') counts[x['tag']] = x['count']; return { kind: 'tag_counts', counts, asOfSeq, ...h }; }
  if (q.kind === 'sync_meta') { const m = isO(d['SyncMeta']) ? d['SyncMeta'] : {}; return { kind: 'sync_meta', storeUid: isS(m['store_uid']) ? m['store_uid'] : h.storeUid ?? '', schemaVersion: isQ(m['schema_version']) ? m['schema_version'] : h.schemaVersion ?? 0, asOfSeq: isQ(m['head_seq']) ? m['head_seq'] : asOfSeq, eventsFloorSeq: isQ(m['events_floor_seq']) ? m['events_floor_seq'] : h.eventsFloorSeq ?? 0 }; }
  if (q.kind === 'snapshot') {
    if (!isO(d['Snapshot'])) throw new Error('Invalid snapshot');
    const s = d['Snapshot'], sq = isQ(s['seq']) ? s['seq'] : asOfSeq, rs = Array.isArray(s['results']) ? s['results'] : [];
    const sh = { storeUid: isS(s['store_uid']) ? s['store_uid'] : h.storeUid ?? '', schemaVersion: isQ(s['schema_version']) ? s['schema_version'] : h.schemaVersion ?? 0, eventsFloorSeq: isQ(s['events_floor_seq']) ? s['events_floor_seq'] : h.eventsFloorSeq ?? 0 };
    return { kind: 'snapshot', ...sh, asOfSeq: sq, results: q.reads.map((rq, i) => decRead(rq, rs[i], sq, sh)) };
  }
  if (q.kind === 'nodes') {
    const xs = (Array.isArray(d['Nodes']) ? d['Nodes'] : []).map(asNode).filter((n): n is NodeRecord => !!n);
    if (q.orderBy) { const { field: f, dir } = q.orderBy, m = dir === 'desc' ? -1 : 1, g = (n: NodeRecord) => f === 'id' ? n.id : f === 'updated_at' ? n.updated_at : n.body[f.slice(5)]; xs.sort((a, b) => { const x = g(a) ?? '', y = g(b) ?? ''; return x === y ? 0 : x < y ? -m : m; }); }
    return { kind: 'nodes', ...page(xs, q.cursor, q.limit), asOfSeq, ...h };
  }
  let xs = (Array.isArray(d['TableRows']) ? d['TableRows'] : []).map((x) => asRow(q.table, x, undefined, q.pkCol)).filter((r): r is TableRowRecord => !!r);
  for (const f of q.filters ?? []) if (f.op === 'like') xs = xs.filter((r) => isS(r.fields[f.col]) && isS(f.val) && sqlLike(r.fields[f.col] as string, f.val));
  return { kind: 'table', ...page(xs, q.cursor, q.limit), asOfSeq, ...h };
};
const encOp = (o: CommitOp): unknown => 'TablePut' in o ? { TablePut: { ...o.TablePut, pk: toSql(o.TablePut.pk), values: mapSql(o.TablePut.values) } }
  : 'TablePatch' in o ? { TablePatch: { ...o.TablePatch, pk: toSql(o.TablePatch.pk), fields: mapSql(o.TablePatch.fields) } }
  : 'TableDelete' in o ? { TableDelete: { ...o.TableDelete, pk: toSql(o.TableDelete.pk) } } : o;

export function createStoreTransport(o: StoreTransportOptions = {}): StoreTransport {
  const base = (o.baseUrl ?? '').replace(/\/+$/, ''), tabId = o.tabId ?? rid(), fx = o.fetch ?? globalThis.fetch.bind(globalThis);
  const url = (p: string, sid: string): string => !sid || sid === 'default' ? `${base}${p}` : `${base}${p}?store_id=${encodeURIComponent(sid)}`;
  const wantSw = o.useSharedWorker !== false && o.workerUrl !== null && (!!o.createSharedWorker || (!o.createEventSource && typeof SharedWorker === 'function'));
  let mode: 'shared-worker' | 'direct' = wantSw ? 'shared-worker' : 'direct', swFail = false, uiVer: string | null = null, auth = false, closed = false;
  let br: { send(m: SseClientMsg): void; close(): void } | null = null;
  const subs = new Set<{ stores: Map<string, WireStoreCursor>; emit(e: InboundSyncEvent): void; reset(): void; push(e: WireStoreEvent): void }>();

  const onAuth = (): void => { if (auth) return; auth = true; br?.send({ type: 'pause_auth' }); for (const s of [...subs]) s.emit({ kind: 'status', state: 'auth_required' }); try { o.onAuthRequired?.(); } catch { /* isolate */ } };
  const onVer = (v: string): void => { if (v && v !== uiVer) { uiVer = v; try { o.onUiVersion?.(v); } catch { /* isolate */ } } };
  const onMsg = (m: SseWorkerMsg): void => {
    if (closed) return;
    if (m.type === 'ping') br?.send({ type: 'pong', tabId });
    else if (m.type === 'ui_version') onVer(m.uiVersion);
    else if (m.type === 'ui_drive_req') { if (m.tabId === tabId && isO(m.payload)) try { o.onDriveRequest?.(m.payload as JsonObject); } catch { /* isolate */ } }
    else if (m.type === 'status') {
      if (m.state === 'auth_required') { onAuth(); return; }
      if (auth) return;
      for (const s of [...subs]) s.emit(m.silent === undefined ? { kind: 'status', state: m.state } : { kind: 'status', state: m.state, silent: m.silent });
    } else if (m.type === 'hello') {
      if (auth) return;
      if (m.hello.uiVersion) onVer(m.hello.uiVersion);
      const byId = new Map((m.hello.stores ?? []).map((x) => [x.storeId, x]));
      const upd = (s: { stores: Map<string, WireStoreCursor> }, x: WireStoreMeta): void => { const c = s.stores.get(x.storeId); if (c) s.stores.set(x.storeId, { storeId: x.storeId, storeUid: c.storeUid ?? x.storeUid, sinceSeq: c.sinceSeq, schemaVersion: c.schemaVersion ?? x.schemaVersion }); };
      for (const s of [...subs]) {
        const hits = [...s.stores.keys()].flatMap((k) => { const x = byId.get(k); return x ? [x] : []; });
        if (hits.length) for (const x of hits) { upd(s, x); s.emit({ kind: 'hello', ...m.hello, ...x }); }
        else if (s.stores.has(m.hello.storeId)) { upd(s, m.hello); s.emit({ kind: 'hello', ...m.hello }); }
      }
    } else if (m.type === 'resync') {
      if (auth) return;
      const r = m.resync; bumpGen(r.storeId);
      for (const s of [...subs]) { const c = s.stores.get(r.storeId); if (c) { s.stores.set(r.storeId, { ...c, storeUid: r.storeUid ?? c.storeUid ?? null, sinceSeq: r.headSeq ?? c.sinceSeq, ...(r.schemaVersion !== undefined ? { schemaVersion: r.schemaVersion } : {}) }); s.reset(); s.emit({ kind: 'resync', ...r }); } }
    } else if (m.type === 'event') { bumpGen(m.event.storeId); for (const s of [...subs]) if (s.stores.has(m.event.storeId)) s.push(m.event); }
  };
  const resub = (): void => {
    if (closed || auth || !subs.size) return;
    const b = openBr(), visible = globalThis.document?.visibilityState !== 'hidden', all = new Map<string, WireStoreCursor>();
    for (const s of subs) for (const [k, c] of s.stores) { const x = all.get(k); if (!x || c.sinceSeq < x.sinceSeq) all.set(k, c); }
    if (all.size) b.send({ type: 'subscribe', tabId, visible, cursors: [...all.values()] });
  };
  const openBr = () => {
    if (br) return br;
    if (wantSw && !swFail) try {
      const u = o.workerUrl ?? `${base}/core/transports/sse_worker.js`, w = o.createSharedWorker ? o.createSharedWorker(u) : new SharedWorker(u, { type: 'module', name: 'imp-sse-v1' });
      const ac = new AbortController(), c = { send: (m: SseClientMsg) => w.port.postMessage(m), close: () => { ac.abort(); w.onerror = w.port.onmessage = null; try { w.port.postMessage({ type: 'close', tabId }); w.port.close?.(); } catch { /* ignore */ } } };
      w.onerror = () => { if (!closed && !swFail) { swFail = true; hide(); resub(); } };
      w.port.onmessage = (e) => { const d = e.data; if (isO(d)) d['type'] === 'locked' && isS(d['tabId']) ? void navigator?.locks?.request(d['tabId'], { signal: ac.signal }, () => { if (!closed && !auth && br === c) { hide(); resub(); } }).catch(() => {}) : onMsg(d as unknown as SseWorkerMsg); };
      w.port.start?.(); mode = 'shared-worker'; return br = c;
    } catch { swFail = true; }
    mode = 'direct';
    const hub = createSseMuxHub({
      eventsUrl: `${base}/api/events`, authProbeUrl: `${base}/api/auth/status`, heartbeatMs: 0, createEventSource: o.createEventSource,
      probeAuth: o.probeAuth ?? ((u) => probeAuthStatus(u, fx)),
      silentWindowMs: o.silentWindowMs, baseDelayMs: o.baseDelayMs, maxDelayMs: o.maxDelayMs, random: o.random,
    } as Parameters<typeof createSseMuxHub>[0]);
    const port: MuxPort = { onmessage: null, postMessage: onMsg }; hub.attachPort(port);
    return br = { send: (m) => port.onmessage?.({ data: m } as MessageEvent), close: () => hub.dispose() };
  };

  const retry = (): void => { if (!auth) br?.send({ type: 'retry' }); };
  const offline = (): void => { if (!auth) for (const s of [...subs]) s.emit({ kind: 'status', state: 'offline' }); };
  const vis = (): void => { const v = globalThis.document?.visibilityState !== 'hidden'; br?.send({ type: 'visibility', tabId, visible: v }); if (v) retry(); };
  const hide = (): void => { const c = br; br = null; c?.close(); };
  const show = (e: Event): void => { if ((e as { persisted?: boolean }).persisted && !br && !auth) resub(); };
  for (const [ev, fn] of [['online', retry], ['offline', offline], ['pagehide', hide], ['pageshow', show]] as const) globalThis.addEventListener?.(ev, fn);
  globalThis.document?.addEventListener?.('visibilitychange', vis);

  type RawRead = { d: unknown; sq: number; h: ReadSyncHeaders };
  const authErr = (m = 'Unauthorized'): Error => Object.assign(new Error(m), { name: 'AuthRequiredError' });
  const abortErr = (): Error => Object.assign(new Error('Aborted'), { name: 'AbortError' });
  const inflight = new Map<string, { ac: AbortController; n: number; p: Promise<RawRead> }>();
  const rgen = new Map<string, number>();
  const bumpGen = (sid: string): void => { rgen.set(sid, (rgen.get(sid) ?? 0) + 1); };
  const readOnce = async (storeId: string, body: string, signal: AbortSignal): Promise<RawRead> => {
    const r = await fx(url('/api/read', storeId), { method: 'POST', credentials: 'same-origin', cache: 'no-store', signal, headers: { 'content-type': 'application/json' }, body });
    if (r.status === 401) { onAuth(); throw authErr(); }
    const d: unknown = await r.json().catch(() => null);
    if (!r.ok) { const m = isO(d) && isS(d['error']) ? d['error'] : `read ${r.status}`; if (r.status === 403 && !/permission denied|veto/i.test(m)) { onAuth(); throw authErr(m); } throw httpErr(m, r.status); }
    const sq = hdrQ(r, 'x-imp-store-seq') ?? 0, sv = hdrQ(r, 'x-imp-store-schema-version'), fl = hdrQ(r, 'x-imp-store-floor-seq'), su = r.headers.get('x-imp-store-uid')?.trim();
    const h: Record<string, unknown> = {}; if (su) h['storeUid'] = su; if (sv !== undefined) h['schemaVersion'] = sv; if (fl !== undefined) h['eventsFloorSeq'] = fl;
    return { d, sq, h: h as ReadSyncHeaders };
  };
  const read = <Q extends TransportReadQuery>(storeId: string, query: Q, signal: AbortSignal): Promise<ReadResultFor<Q>> => {
    if (signal.aborted) return Promise.reject(abortErr());
    const body = JSON.stringify(encRead(query)), key = `${rgen.get(storeId) ?? 0}\0${storeId}\0${body}`;
    let slot = inflight.get(key);
    if (!slot) {
      const ac = new AbortController();
      const entry = { ac, n: 0, p: null as unknown as Promise<RawRead> };
      entry.p = readOnce(storeId, body, ac.signal).finally(() => { if (inflight.get(key) === entry) inflight.delete(key); });
      inflight.set(key, slot = entry);
    }
    const cur = slot; cur.n++;
    return new Promise<ReadResultFor<Q>>((res, rej) => {
      let done = false;
      const onAbort = (): void => { if (done) return; done = true; if (--cur.n <= 0) { if (inflight.get(key) === cur) inflight.delete(key); cur.ac.abort(); } rej(abortErr()); };
      signal.addEventListener('abort', onAbort, { once: true });
      cur.p.then((w) => {
        if (done) return; done = true; signal.removeEventListener('abort', onAbort);
        try { res(decRead(query, w.d, w.sq, w.h) as ReadResultFor<Q>); } catch (e) { rej(e); }
      }, (e) => { if (!done) { done = true; signal.removeEventListener('abort', onAbort); rej(e); } });
    });
  };
  const toOp = async (ev: WireStoreEvent, sig: AbortSignal): Promise<SyncDeltaOp | null> => {
    const p = isO(ev.payload) ? ev.payload : {}, k = ev.kind;
    if (k === 'node.put') {
      const n = asNode({ ...p, updated_at: p['updated_at'] ?? ev.createdAt }); if (n) return { kind: 'put_node', node: n };
      const id = isS(p['id']) ? p['id'] : ev.target, r = await read(ev.storeId, { kind: 'node', id }, sig);
      return r.kind === 'node' && r.node ? { kind: 'put_node', node: r.node } : { kind: 'delete_node', id, ...(isQ(p['version']) ? { version: p['version'] } : {}) };
    }
    if (k === 'node.deleted') return { kind: 'delete_node', id: isS(p['id']) ? p['id'] : ev.target, ...(isQ(p['version']) ? { version: p['version'] } : {}) };
    if (k === 'node.tags_added' || k === 'node.tags_removed') return isS(p['id']) && Array.isArray(p['tags']) && isQ(p['version']) ? { kind: 'set_tags', id: p['id'], tags: p['tags'].filter(isS), version: p['version'], updated_at: ev.createdAt } : null;
    if (k === 'edge.put' && isS(p['src']) && isS(p['dst'])) return { kind: 'put_edge', edge: { src: p['src'], dst: p['dst'] as Handle, kind: isS(p['kind']) ? p['kind'] : '', created_at: ev.createdAt } };
    if (k === 'edge.deleted' && isS(p['src']) && isS(p['dst'])) return { kind: 'delete_edge', src: p['src'], dst: p['dst'] as Handle, ...(isS(p['kind']) ? { edgeKind: p['kind'] } : {}) };
    if ((k === 'table.put' || k === 'table.patch' || k === 'table.deleted') && isS(p['table']) && (isS(p['pk']) || typeof p['pk'] === 'number')) {
      const table = p['table'], pk = p['pk'];
      if (k === 'table.deleted') return { kind: 'table_delete', table, pk };
      if (k === 'table.patch' && isO(p['fields'])) { const fields: Record<string, SqlScalar> = {}; for (const [c, v] of Object.entries(p['fields'])) fields[c] = unSql(v); return { kind: 'table_patch', table, pk, fields, ...(isQ(p['version']) ? { version: p['version'] } : {}) }; }
      const inl = asRow(table, isO(p['row']) ? p['row'] : p, pk); if (inl) return { kind: 'table_put', row: inl };
      const intPk = isS(pk) && /^-?\d+$/.test(pk) && Number.isSafeInteger(Number(pk)) ? Number(pk) : null;
      const getR = (key: string | number, allow400: boolean): Promise<TableRowRecord | null | typeof E400> => read(ev.storeId, { kind: 'table_get', table, pk: key }, sig)
        .then((r) => r.items[0] ?? null, (e: unknown) => { if (allow400 && isO(e) && e['status'] === 400) return E400; throw e; });
      const first = await getR(pk, intPk !== null), row = first === E400 ? (await getR(intPk!, false)) as TableRowRecord | null : first;
      if (!row) return { kind: 'table_delete', table, pk: first === E400 ? intPk! : pk };
      if (k === 'table.patch' && Array.isArray(p['fields'])) { const fields: Record<string, SqlScalar> = {}; for (const c of p['fields']) if (isS(c) && c in row.fields) fields[c] = row.fields[c]!; return { kind: 'table_patch', table, pk: row.pk, fields, ...(row.version !== undefined ? { version: row.version } : {}) }; }
      return { kind: 'table_put', row };
    }
    return isO(ev.payload) ? { kind: 'emit_event', eventKind: k, target: ev.target, payload: ev.payload as JsonObject } : { kind: 'emit_event', eventKind: k, target: ev.target };
  };

  const connectMany = (cursors: readonly SyncCursor[], emit: (e: InboundSyncEvent) => void, signal: AbortSignal): void => {
    if (closed || signal.aborted || !cursors.length) return;
    let ac = new AbortController(), q = Promise.resolve(), g = 0;
    const norm: WireStoreCursor[] = cursors.map((c) => ({ storeId: c.storeId, storeUid: c.storeUid ?? c.storeEpoch ?? null, sinceSeq: c.sinceSeq, ...(c.schemaVersion != null ? { schemaVersion: c.schemaVersion } : {}) }));
    const sub = {
      stores: new Map(norm.map((c) => [c.storeId, c])), emit,
      reset() { g++; ac.abort(); ac = new AbortController(); q = Promise.resolve(); },
      push(ev: WireStoreEvent) {
        const my = g, sig = ac.signal;
        q = q.then(async () => {
          if (my !== g || sig.aborted || signal.aborted || auth) return;
          try {
            const op = await toOp(ev, sig);
            if (my !== g || sig.aborted || signal.aborted || auth) return;
            const c = sub.stores.get(ev.storeId); if (c && ev.seq > c.sinceSeq) sub.stores.set(ev.storeId, { ...c, sinceSeq: ev.seq });
            emit({ kind: 'delta', storeId: ev.storeId, txSeq: ev.seq, lastSeq: ev.seq, ops: op ? [op] : [], ...(ev.clientOpId ? { echoedOpIds: [ev.clientOpId] } : {}) });
          } catch (e) {
            if (my === g && !sig.aborted && !signal.aborted && !(e instanceof Error && e.name === 'AuthRequiredError')) { sub.reset(); emit({ kind: 'resync', storeId: ev.storeId, reason: 'gap_exceeded' }); }
          }
        });
      },
    };
    subs.add(sub);
    if (auth) emit({ kind: 'status', state: 'auth_required' });
    else openBr().send({ type: 'subscribe', tabId, visible: globalThis.document?.visibilityState !== 'hidden', cursors: norm });
    signal.addEventListener('abort', () => {
      if (!subs.delete(sub)) return; sub.reset();
      const rm = [...sub.stores.keys()].filter((k) => ![...subs].some((x) => x.stores.has(k)));
      if (rm.length) br?.send({ type: 'unsubscribe', tabId, storeIds: rm });
      if (!subs.size) hide();
    }, { once: true });
  };
  const close = (): void => {
    if (closed) return; closed = true; o.signal?.removeEventListener('abort', close);
    for (const s of subs) s.reset(); subs.clear(); for (const c of inflight.values()) c.ac.abort(); inflight.clear(); hide();
    for (const [ev, fn] of [['online', retry], ['offline', offline], ['pagehide', hide], ['pageshow', show]] as const) globalThis.removeEventListener?.(ev, fn);
    globalThis.document?.removeEventListener?.('visibilitychange', vis);
  };
  if (o.signal?.aborted) close(); else o.signal?.addEventListener('abort', close, { once: true });

  return {
    tabId, get mode() { return mode; }, get uiVersion() { return uiVer; },
    connect: (c, fn, s) => connectMany([c], fn, s), connectMany, read, close,
    resumeAuth() { auth = false; if (br) br.send({ type: 'resume_auth' }); else if (subs.size) { openBr().send({ type: 'resume_auth' }); resub(); } },
    async commit(req, signal) {
      if (!isValidClientOpId(req.clientOpId)) return { ok: false, kind: 'validation', message: 'Invalid client_op_id', sent: false };
      if (closed || signal.aborted || globalThis.navigator?.onLine === false) return { ok: false, kind: 'network', message: 'Unavailable', sent: false };
      bumpGen(req.storeId);
      let r: Response;
      try {
        const preconditions = req.preconditions.map((p) => 'TableVersion' in p ? { TableVersion: { ...p.TableVersion, pk: toSql(p.TableVersion.pk) } } : p);
        r = await fx(url('/api/commit', req.storeId), { method: 'POST', credentials: 'same-origin', cache: 'no-store', signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ client_op_id: req.clientOpId, preconditions, ops: req.ops.map(encOp) }) });
      } catch (e) { return { ok: false, kind: 'network', message: e instanceof Error ? e.message : 'Network error', sent: true }; }
      finally { bumpGen(req.storeId); }
      const raw: unknown = await r.json().catch(() => null), d = isO(raw) ? raw : {};
      if (r.status === 202) return { ok: false, kind: 'unknown', message: 'pending', sent: true, pending: true };
      if (r.ok && isQ(d['head_seq'])) {
        const nodeIds: string[] = [], nv: Record<EntityKey, number> = {}, opPks = new Map<string, (string | number)[]>();
        for (const op of req.ops) if ('TablePut' in op || 'TablePatch' in op) { const x = 'TablePut' in op ? op.TablePut : op.TablePatch; if (isS(x.pk) || typeof x.pk === 'number') { const a = opPks.get(x.table) ?? []; a.push(x.pk); opPks.set(x.table, a); } }
        for (const x of Array.isArray(d['nodes']) ? d['nodes'] : []) { const n = asNode(x); if (n) { nodeIds.push(n.id); nv[`node:${n.id}`] = n.version; } }
        for (const x of Array.isArray(d['table_rows']) ? d['table_rows'] : []) if (isO(x) && isS(x['table'])) {
          const hint = isS(x['pk']) || typeof x['pk'] === 'number' ? x['pk'] : opPks.get(x['table'])?.shift();
          const row = asRow(x['table'], x['row'], hint); if (row?.version !== undefined) nv[`row:${row.table}:${JSON.stringify(row.pk)}`] = row.version;
        }
        const out: Record<string, unknown> = { ok: true, headSeq: d['head_seq'] };
        if (nodeIds.length) out['nodeIds'] = nodeIds; if (Object.keys(nv).length) out['newVersions'] = nv;
        if (d['deduped'] === true) out['deduplicated'] = true; if (d['outcome_truncated'] === true) out['outcomeTruncated'] = true;
        return out as TransportCommitResult;
      }
      const message = isS(d['error']) ? d['error'] : `commit ${r.status}`, code = isS(d['code']) ? d['code'] : undefined, s = r.status;
      if (s === 401 || (s === 403 && !/permission denied|veto/i.test(message))) { onAuth(); return { ok: false, kind: 'auth_required', message, sent: true }; }
      if (s === 403) return { ok: false, kind: /veto/i.test(message) ? 'vetoed' : 'permission', message, sent: true };
      if (s === 409) {
        if (code === 'E_IDEMPOTENCY_MISMATCH' || code === 'E_OP_UNKNOWN') return { ok: false, kind: code === 'E_OP_UNKNOWN' ? 'unknown' : 'idempotency', code, message, sent: true };
        const rec = (d['server_record'] ?? null) as JsonValue, serverNode = asNode(rec);
        const tv = req.preconditions.find((p): p is Extract<Precondition, { TableVersion: unknown }> => 'TableVersion' in p)?.TableVersion;
        const serverRow = !serverNode && tv && (isS(tv.pk) || typeof tv.pk === 'number') ? asRow(tv.table, rec, tv.pk) : null;
        const out: Record<string, unknown> = { ok: false, kind: 'precondition', code: code ?? 'E_CAS_CONFLICT', message, sent: true, serverRecord: rec, serverNode, serverRow };
        if (isQ(d['seq'])) out['seq'] = d['seq']; if (isS(d['store_uid'])) out['storeUid'] = d['store_uid']; if (isQ(d['server_version'])) out['serverVersion'] = d['server_version'];
        return out as TransportCommitResult;
      }
      const ra = r.headers.get('retry-after')?.trim(), rn = ra ? (Number.isFinite(Number(ra)) ? Math.max(0, Math.round(Number(ra) * 1_000)) : Math.max(0, Date.parse(ra) - Date.now())) : NaN;
      const kind: CommitErrorKind = s === 400 || s === 422 ? 'validation' : s === 508 ? 'depth' : 'backend';
      return { ok: false, kind, message, sent: true, ...(code ? { code } : {}), ...(Number.isFinite(rn) ? { retryAfterMs: rn } : {}) };
    },
    async probeOp(storeId, clientOpId, signal) {
      if (!isValidClientOpId(clientOpId)) throw new Error('Invalid client_op_id');
      const r = await fx(url(`/api/ops/${encodeURIComponent(clientOpId)}`, storeId), { credentials: 'same-origin', cache: 'no-store', signal });
      if (r.status === 401 || r.status === 403) { onAuth(); throw authErr(); }
      if (r.status === 404) return { status: 'not_found', committed: false, notFound: true };
      const d: unknown = await r.json().catch(() => null);
      if (!r.ok || !isO(d)) throw new Error(isO(d) && isS(d['error']) ? d['error'] : `probe ${r.status}`);
      const st = d['status'], status: OpProbeStatus = st === 'pending' || st === 'committed' || st === 'rejected' || st === 'unknown' ? st : 'unknown';
      const out: Record<string, unknown> = { status, committed: status === 'committed' };
      if (isQ(d['seq'])) out['headSeq'] = d['seq']; if (isS(d['boot_id'])) out['bootId'] = d['boot_id'];
      if ('outcome' in d) out['outcome'] = d['outcome']; if (isS(d['error'])) out['error'] = d['error'];
      return out as unknown as OpProbeResult;
    },
  };
}
