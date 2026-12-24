// Impromptu Store SyncTransport: SharedWorker/EventSource SSE + POST /api/{read,commit} + GET /api/ops/{id} (ui/SPEC.md §4.3-§4.4).

import type { ImpClient } from './client.js';
import type { CommitErrorKind, CommitOp, EdgeRecord, EntityKey, Handle, JsonObject, JsonValue, NodeRecord, Precondition, SqlScalar, TableRowRecord } from '../idb.js';
import { type EventSourceLike, type MuxPort, type SseClientMsg, type SseWorkerMsg, type WireStoreCursor, type WireStoreEvent, createSseMuxHub, probeAuthStatus } from './sse_worker.js';
import type { ConnectionState, InboundSyncEvent, NodeQuerySpec, OpProbeResult, OpProbeStatus, ReadResultFor, ReadSyncHeaders, ResyncReason, SyncCursor, SyncDeltaOp, SyncTransport, TableFilter, TableQuerySpec, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult, WireStoreMeta } from '../transports/types.js';

export { parseLastEventId } from './sse_worker.js';
export type { ConnectionState, InboundSyncEvent, NodeQuerySpec, OpProbeResult, OpProbeStatus, ReadResultFor, ReadSyncHeaders, ResyncReason, SyncCursor, SyncDeltaOp, SyncTransport, TableFilter, TableQuerySpec, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult, WireStoreMeta };
export interface SharedWorkerLike { onerror?: ((ev: Event) => void) | null; readonly port: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseClientMsg): void; start?(): void; close?(): void }; }
export interface StoreTransportOptions {
  readonly client?: ImpClient; readonly baseUrl?: string; readonly instanceId?: string; readonly workerUrl?: string | null; readonly useSharedWorker?: boolean; readonly tabId?: string; readonly fetch?: typeof fetch;
  readonly createSharedWorker?: (url: string, opts?: { readonly name: string }) => SharedWorkerLike; readonly createEventSource?: (url: string, opts?: { readonly lastEventId?: string }) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>;
  readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly random?: () => number; readonly signal?: AbortSignal;
  readonly onAuthRequired?: () => void; readonly onUiVersion?: (uiVersion: string) => void; readonly onDriveRequest?: (payload: JsonObject) => void;
  readonly onTrace?: (payload: JsonObject | null) => void;
}
export interface StoreTransport extends SyncTransport { readonly tabId: string; readonly mode: 'shared-worker' | 'direct'; readonly uiVersion: string | null; connectMany(cursors: readonly SyncCursor[], onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; pause(): void; reopen(): void; resumeAuth(): void; close(): void; }

export const sqlLike = (t: string, p: string): boolean => {
  let i = 0, j = 0, s = -1, m = 0;
  while (i < t.length) {
    if (p[j] === '%') { s = j++; m = i; }
    else if (p[j] === '\\' ? t[i] === p[++j] : p[j] === '_' || t[i] === p[j]) { i++; j++; }
    else if (s < 0) return !1; else { j = s + 1; i = ++m; }
  }
  while (p[j] === '%') j++; return j === p.length;
};
export const isValidClientOpId = (id: string): boolean => /^(?!\.\.?$)[\w.:-]{1,128}$/.test(id);
const G = globalThis, isA = Array.isArray,
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isA(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0,
  str = (v: unknown): string => isS(v) ? v : '', qv = (v: unknown): number => isQ(v) ? v : 0,
  setIf = (o: Record<string, unknown>, k: string, v: unknown, ok: (x: unknown) => boolean = (x) => x !== undefined): void => { if (ok(v)) o[k] = v; },
  arr = (v: unknown): unknown[] => isA(v) ? v : [], isN = (v: unknown): v is number => typeof v === 'number', isPk = (v: unknown): v is string | number => isS(v) || isN(v),
  isVis = () => G.document?.visibilityState !== 'hidden', isAuth = (s: number, m: string) => s === 401 || (s === 403 && !/permission denied|veto/i.test(m)),
  numS = (v?: string | null) => v && /^\d+$/.test(v) ? +v : -1, hdr = (r: Response, k: string) => r.headers.get(k)?.trim(),
  mkErr = <T extends object>(m: string, x: T) => Object.assign(new Error(m), x), abErr = () => new DOMException('Aborted', 'AbortError'),
  rJson = (r: Response): Promise<unknown> => r.json().catch(() => null), eMsg = (d: unknown, fb: string) => isO(d) && isS(d.error) ? d.error : fb,
  verO = (v: unknown) => isQ(v) ? { version: v } : {}, safe = (fn?: () => void) => { try { fn?.(); } catch {} },
  syncH = (h: Record<string, unknown>, u: unknown, s: unknown, f: unknown) => (setIf(h, 'storeUid', u, isS), setIf(h, 'schemaVersion', s, isQ), setIf(h, 'eventsFloorSeq', f, isQ), h as ReadSyncHeaders),
  metaH = (d: Record<string, unknown>, h: ReadSyncHeaders) => syncH({ storeUid: '', schemaVersion: 0, eventsFloorSeq: 0, ...h }, d.store_uid, d.schema_version, d.events_floor_seq) as Required<ReadSyncHeaders>,
  evMeta = (ev: WireStoreEvent) => { let p = isO(ev.payload) ? ev.payload : {}, id = isS(p.id) ? p.id : ev.target; return [p, id, isQ(p.version) ? p.version : -1, `${ev.storeId}\0${id}`] as const; },
  toSql = (v: SqlScalar): unknown => v === null ? 'Null' : { [isS(v) ? 'Text' : typeof v === 'boolean' ? 'Bool' : Number.isSafeInteger(v) ? 'Int' : 'Real']: v },
  mapV = <A, B>(o: Readonly<Record<string, A>>, fn: (v: A) => B): Record<string, B> => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, fn(v)])),
  unSql = (v: unknown): SqlScalar => v === 'Null' ? null : isPk(v) || typeof v === 'boolean' ? v : isO(v) ? ('Json' in v ? JSON.stringify(v.Json) : (v.Text ?? v.Int ?? v.Real ?? v.Bool ?? null) as SqlScalar) : null,
  asNode = (v: unknown): NodeRecord | null => isO(v) && isS(v.id) && isO(v.body) && isQ(v.version)
    ? { id: v.id, tags: arr(v.tags).filter(isS), owner: str(v.owner), body: v.body as JsonObject, version: v.version, updated_at: isN(v.updated_at) ? v.updated_at : 0 } : null,
  asRow = (table: string, v: unknown, pk?: string | number, col?: string): TableRowRecord | null => {
    let c = isO(v) && [v.columns, v.fields].find(isO); if (!c) return null;
    let fields = mapV(c, unSql), r = pk ?? fields[col && col in fields ? col : 'id' in fields ? 'id' : Object.keys(fields)[0] ?? ''];
    return { table, pk: isPk(r) ? r : String(r ?? ''), fields, ...verO((v as Record<string, unknown>).version) };
  },
  encRead = (q: TransportReadQuery): unknown => {
    const k = q.kind;
    if (k === 'node') return { Node: { id: q.id } };
    if (k === 'table_get') return { TableGet: { table: q.table, pk: toSql(q.pk) } };
    if (k === 'edges') { let id = q.nodeId, out = q.dir === 'out'; return { Edges: { src: out ? id : null, dst: out ? null : /^(human|agent|role|node):/.test(id) ? id : 'node:' + id, ...(q.edgeKind && { kind: q.edgeKind }) } }; }
    if (k === 'tag_counts') return { TagCounts: q.prefix ? { prefix: q.prefix } : {} };
    if (k === 'sync_meta') return 'SyncMeta'; if (k === 'snapshot') return { Snapshot: { reads: q.reads.map(encRead) } };
    if (k === 'nodes') return { Nodes: { ...(q.owner && { owner: q.owner }), ...(q.tags?.length && { tags: q.tags }), ...(q.anyTags?.length && { any_tags: q.anyTags }), ...(q.excludeTags?.length && { exclude_tags: q.excludeTags }), ...(!q.orderBy && !q.cursor && isQ(q.limit) && { limit: q.limit + 1 }) } };
    let filters: unknown[] = [], like = false;
    for (let f of q.filters ?? []) f.op === 'like' ? (like = true) : filters.push({ column: f.col, op: f.op === 'is_null' ? 'IsNull' : f.op === 'is_not_null' ? 'IsNotNull' : f.op === 'in' ? { In: f.vals.map(toSql) } : { [f.op[0]!.toUpperCase() + f.op.slice(1)]: toSql(f.val) } });
    return { TableQuery: { table: q.table, query: { filters, order_by: (q.orderBy ?? []).map((x) => ({ column: x.col, desc: x.dir === 'desc' })), ...(!like && !q.cursor && isQ(q.limit) && { limit: q.limit + 1 }) } } };
  },
  page = <T>(xs: T[], c?: string, l?: number) => {
    let o = Math.max(0, numS(c)), s = xs.slice(o), hasMore = isQ(l) && s.length > l;
    return { items: hasMore ? s.slice(0, l) : s, hasMore, nextCursor: hasMore ? String(o + l!) : null, totalExact: hasMore ? null : xs.length };
  },
  decRead = (q: TransportReadQuery, d: unknown, asOfSeq: number, h: ReadSyncHeaders): TransportReadResult => {
    if (!isO(d)) throw new Error('Invalid read');
    const k = q.kind, b = { asOfSeq, ...h };
    if (k === 'node') return { kind: k, node: asNode(d.Node), ...b };
    if (k === 'table_get') { let r = asRow(q.table, d.TableRow, q.pk); return { kind: 'table', ...page(r ? [r] : []), ...b }; }
    if (k === 'edges') return { kind: k, edges: arr(d.Edges).flatMap((e): EdgeRecord[] => isO(e) && isS(e.src) && isS(e.dst) ? [{ src: e.src, dst: e.dst as Handle, kind: str(e.kind), created_at: isN(e.created_at) ? e.created_at : 0 }] : []), ...b };
    if (k === 'tag_counts') return { kind: k, counts: Object.fromEntries(arr(d.TagCounts).flatMap((x) => isO(x) && isS(x.tag) && isN(x.count) ? [[x.tag, x.count]] : [])), ...b };
    if (k === 'sync_meta') { let m = isO(d.SyncMeta) ? d.SyncMeta : {}; return { kind: k, ...metaH(m, h), asOfSeq: isQ(m.head_seq) ? m.head_seq : asOfSeq }; }
    if (k === 'snapshot') {
      let s = d.Snapshot; if (!isO(s)) throw new Error('Invalid snapshot');
      let sq = isQ(s.seq) ? s.seq : asOfSeq, rs = arr(s.results), sh = metaH(s, h);
      return { kind: k, ...sh, asOfSeq: sq, results: q.reads.map((r, i) => decRead(r, rs[i], sq, sh)) };
    }
    if (k === 'nodes') {
      let raw = arr(d.Nodes), xs = raw.flatMap((x) => asNode(x) ?? []);
      if (q.orderBy) { let f = q.orderBy.field, m = q.orderBy.dir === 'desc' ? -1 : 1, g = (n: NodeRecord) => (f === 'id' || f === 'updated_at' ? n[f] : n.body[f.slice(5)]) ?? ''; xs.sort((a, z) => { let x = g(a), y = g(z); return (x < y ? -m : +(x > y) * m); }); }
      let p = page(xs, q.cursor, q.limit);
      // StoreRead::Nodes enforces limit.unwrap_or(100).clamp(1, 500) without a cursor; surface truncation truthfully.
      if (raw.length >= (!q.orderBy && !q.cursor && isQ(q.limit) ? (q.limit < 500 ? 1 / 0 : 500) : 100)) { p.hasMore = true; p.totalExact = null; }
      return { kind: k, ...p, ...b };
    }
    let xs = arr(d.TableRows).flatMap((x) => asRow(q.table, x, undefined, q.pkCol) ?? []);
    for (let f of q.filters ?? []) if (f.op === 'like') xs = xs.filter((r) => isS(r.fields[f.col]) && isS(f.val) && sqlLike(r.fields[f.col] as string, f.val));
    return { kind: k, ...page(xs, q.cursor, q.limit), ...b };
  },
  encOp = (o: CommitOp | Precondition): unknown => {
    let k = Object.keys(o)[0]!, v = (o as Record<string, Record<string, unknown>>)[k]!;
    return k.startsWith('Table') ? { [k]: { ...v, pk: toSql(v.pk as SqlScalar), ...(isO(v.values) && { values: mapV(v.values as Record<string, SqlScalar>, toSql) }), ...(isO(v.fields) && { fields: mapV(v.fields as Record<string, SqlScalar>, toSql) }) } } : o;
  };

export function createStoreTransport(o: StoreTransportOptions = {}): StoreTransport {
  type Raw = { d: unknown; sq: number; h: ReadSyncHeaders };
  type Slot = { k: string; storeId: string; body: string; w: Set<(w?: Raw, e?: unknown) => void>; z?: () => void };
  let cl = o.client, base = str(cl?.baseUrl ?? o.baseUrl).trim().replace(/\/+$/, ''), iid = str(cl?.instanceId ?? o.instanceId).trim(), isB = cl?.authKind === 'bearer',
    isX = /^[a-z][a-z0-9+.-]*:\/\//i.test(base) && (!G.location?.origin || new URL(base).origin !== G.location.origin),
    tabId = o.tabId ?? G.crypto?.randomUUID?.() ?? Date.now().toString(36) + Math.random().toString(36).slice(2), fx = o.fetch ?? G.fetch?.bind(G)!,
    call = (p: string, sid: string, signal: AbortSignal, body?: string) => {
      let u = !sid || sid === 'default' ? p : `${p}?store_id=${encodeURIComponent(sid)}`,
        i: RequestInit = { cache: 'no-store', signal, ...(body !== undefined && { method: 'POST', headers: { 'content-type': 'application/json' }, body }) };
      return cl ? cl.fetch(u, i) : fx(base + u, { credentials: 'same-origin', ...i });
    },
    wantSw = !isB && o.useSharedWorker !== false && o.workerUrl !== null && (!!o.createSharedWorker || (!o.createEventSource && !isX && typeof SharedWorker === 'function')),
    mode: 'shared-worker' | 'direct' = wantSw ? 'shared-worker' : 'direct', uiVer: string | null = null, auth = false, closed = false, live = false, probing = false, hidAt = isVis() ? 0 : Date.now(),
    br: { send(m: SseClientMsg): void; close(): void } | null = null,
    subs = new Set<{ stores: Map<string, WireStoreCursor>; emit(e: InboundSyncEvent): void; reset(): void; push(e: WireStoreEvent): void }>(),
    inf = new Map<string, Slot>(), qd = new Map<string, Slot[]>(), rgen = new Map<string, number>(),
    bump = (s: string) => rgen.set(s, (rgen.get(s) ?? 0) + 1), bcast = (e: InboundSyncEvent) => { for (let s of [...subs]) s.emit(e); },
    onAuth = (m = 'Unauthorized') => { live = false; if (!auth) { auth = true; for (let s of subs) s.reset(); br?.send({ type: 'pause_auth' }); bcast({ kind: 'status', state: 'auth_required' }); safe(o.onAuthRequired); } return mkErr(m, { name: 'AuthRequiredError' }); },
    onVer = (v?: string) => { if (v && v !== uiVer) { uiVer = v; safe(() => o.onUiVersion?.(v)); } },
    onMsg = (m: SseWorkerMsg): void => {
      if (closed) return; const t = m.type;
      if (t === 'ping') br?.send({ type: 'pong', tabId }); else if (t === 'ui_version') onVer(m.uiVersion);
      else if (t === 'ui_drive_req') { if (m.tabId === tabId && isO(m.payload)) safe(() => o.onDriveRequest?.(m.payload as JsonObject)); }
      else if (t === 'status') { live = !auth && m.state === 'live'; m.state === 'auth_required' ? onAuth() : !auth && bcast({ kind: 'status', state: m.state, ...(m.silent !== undefined && { silent: m.silent }) }); }
      else if (t === 'event') { bump(m.event.storeId); if (!auth) { live = true; for (let s of [...subs]) if (s.stores.has(m.event.storeId)) s.push(m.event); } }
      else if (auth) return; else if (t === 'trace') safe(() => o.onTrace?.(isO(m.payload) ? m.payload as JsonObject : null));
      else if (t === 'hello') {
        let h = m.hello; live = true; onVer(h.uiVersion);
        for (let s of [...subs]) {
          let hs = [...s.stores.keys()].flatMap((k) => h.stores?.find((x) => x.storeId === k) ?? []);
          for (let x of hs.length ? hs : s.stores.has(h.storeId) ? [h] : []) {
            let c = s.stores.get(x.storeId)!; s.stores.set(x.storeId, { ...c, storeUid: c.storeUid ?? x.storeUid, schemaVersion: c.schemaVersion ?? x.schemaVersion });
            s.emit({ kind: t, ...h, ...x });
          }
        }
      } else if (t === 'resync') {
        let r = m.resync; bump(r.storeId);
        for (let s of [...subs]) { let c = s.stores.get(r.storeId); if (c) { s.stores.set(r.storeId, { ...c, storeUid: r.storeUid ?? c.storeUid ?? null, sinceSeq: r.headSeq ?? c.sinceSeq, ...(r.schemaVersion !== undefined && { schemaVersion: r.schemaVersion }) }); s.reset(); s.emit({ kind: t, ...r }); } }
        if (r.reason === 'cursor_ahead' && mode === 'shared-worker') drift();
      }
    },
    ok = () => !closed && !auth && subs.size > 0,
    minC = () => { let m = new Map<string, WireStoreCursor>(); for (let s of subs) for (let [k, c] of s.stores) if ((m.get(k)?.sinceSeq ?? 1 / 0) > c.sinceSeq) m.set(k, c); return m; },
    resub = (cursors?: WireStoreCursor[]) => { if (cursors || ok()) open().send({ type: 'subscribe', tabId, visible: isVis(), cursors: cursors ?? [...minC().values()] }); },
    hide = () => { live = false; let c = br; br = null; c?.close(); },
    open = () => {
      if (br) return br;
      if (wantSw) try {
        let u = o.workerUrl ?? base + '/core/host/sse_worker.js', tag = iid || base, name = 'imp-sse-v2' + (tag && ':' + tag),
          w = o.createSharedWorker ? o.createSharedWorker(u, { name }) : new SharedWorker(u, { type: 'module', name }),
          ac = new AbortController(), p = w.port, c = { send: (m: SseClientMsg) => p.postMessage(m), close: () => { ac.abort(); w.onerror = p.onmessage = null; safe(() => { p.postMessage({ type: 'close', tabId }); p.close?.(); }); } };
        w.onerror = () => { if (wantSw && !closed) { wantSw = false; hide(); resub(); } };
        p.onmessage = (e) => { let d = e.data; if (isO(d)) d.type === 'locked' && isS(d.tabId) ? G.navigator?.locks?.request(d.tabId, { signal: ac.signal }, () => { if (br === c && ok()) { hide(); resub(); } }).catch(() => {}) : onMsg(d as unknown as SseWorkerMsg); };
        p.start?.(); if (tag) c.send({ type: 'init', ...(base && { baseUrl: base }), ...(iid && { instanceId: iid }) }); mode = 'shared-worker'; return br = c;
      } catch { wantSw = false; }
      mode = 'direct';
      let cE = cl && !o.createEventSource, cP = cl && !o.probeAuth,
        hub = createSseMuxHub({ ...o, eventsUrl: (cE ? '' : base) + '/api/events', authProbeUrl: (cP ? '' : base) + '/api/auth/status', heartbeatMs: 0, ...(cE && { createEventSource: (u, eo) => cl!.openSse(u, isB || isX ? eo : undefined) }), probeAuth: o.probeAuth ?? ((u) => cP ? probeAuthStatus(u, (p, i) => cl!.fetch(String(p), i), 2500, null) : probeAuthStatus(u, fx)) }),
        port: MuxPort = { onmessage: null, postMessage: onMsg };
      hub.attachPort(port); return br = { send: (m) => port.onmessage?.({ data: m } as MessageEvent), close: () => hub.dispose() };
    },
    reopen = () => { if (ok()) !br ? resub() : (mode === 'shared-worker' && !G.navigator?.locks && (hide(), resub()), br?.send({ type: 'retry', force: true })); },
    isOff = () => !live && G.navigator?.onLine === false,
    drift = () => {
      if (!ok() || probing || isOff()) return;
      probing = true; let sig = AbortSignal.timeout(4e3);
      Promise.all([...minC().keys()].map(async (id) => {
        let m = await read(id, { kind: 'sync_meta' }, sig), c = minC().get(id);
        return c && (m.storeUid || m.asOfSeq) && (m.asOfSeq !== c.sinceSeq || (c.storeUid && m.storeUid && m.storeUid !== c.storeUid) || (c.schemaVersion != null && m.schemaVersion && m.schemaVersion !== c.schemaVersion));
      })).then((a) => a.some(Boolean) && reopen(), () => {}).finally(() => { probing = false; });
    },
    vis = () => { let v = isVis(); br?.send({ type: 'visibility', tabId, visible: v }); if (!v) { hidAt ||= Date.now(); return; } let f = hidAt && Date.now() - hidAt >= 1e4; hidAt = 0; if (ok()) !br ? resub() : f ? reopen() : (br.send({ type: 'retry' }), drift()); },
    evs = [['online', reopen], ['offline', () => { live = false; if (!auth) bcast({ kind: 'status', state: 'offline' }); }], ['pagehide', hide], ['pageshow', (e: Event) => { let p = (e as PageTransitionEvent).persisted; !br ? (resub(), p && mode === 'shared-worker' && drift()) : p && reopen(); }]] as const,
    drop = (s: Slot) => { if (inf.get(s.k) === s) inf.delete(s.k); }, end = (s: Slot, w?: Raw, e?: unknown) => { drop(s); for (let f of s.w) f(w, e); s.w.clear(); },
    sendRead = (cs: Slot[]) => {
      let ac = new AbortController(), n = cs.length, one = n < 2, s0 = cs[0]!;
      for (let s of cs) s.z = () => --n < 1 && ac.abort();
      (async () => {
        let r = await call('/api/read', s0.storeId, ac.signal, one ? s0.body : `{"Snapshot":{"reads":[${cs.map((s) => s.body)}]}}`),
          d = r.status === 401 ? null : await rJson(r);
        if (!r.ok) { let m = eMsg(d, 'read ' + r.status); if (isAuth(r.status, m)) throw onAuth(m); throw mkErr(m, { status: r.status }); }
        let h = syncH({}, hdr(r, 'x-imp-store-uid') || undefined, numS(hdr(r, 'x-imp-store-schema-version')), numS(hdr(r, 'x-imp-store-floor-seq'))), sq = qv(numS(hdr(r, 'x-imp-store-seq')));
        if (one) return end(s0, { d, sq, h });
        let sn = isO(d) && isO(d.Snapshot) && d.Snapshot, rs = sn ? arr(sn.results) : [];
        if (!sn || rs.length !== cs.length) throw new Error('Invalid snapshot');
        syncH(h as Record<string, unknown>, sn.store_uid || undefined, sn.schema_version, sn.events_floor_seq); sq = isQ(sn.seq) ? sn.seq : sq;
        cs.forEach((s, i) => end(s, { d: rs[i], sq, h }));
      })().catch((e: unknown) => !one && !closed && !ac.signal.aborted && isO(e) && (e.status === 400 || e.status === 403)
        ? cs.forEach((s) => s.w.size && sendRead([s])) : cs.forEach((s) => end(s, undefined, e)));
    },
    read = <Q extends TransportReadQuery>(storeId: string, q: Q, signal: AbortSignal): Promise<ReadResultFor<Q>> => {
      if (closed || signal.aborted) return Promise.reject(abErr());
      let body = JSON.stringify(encRead(q)), bk = `${rgen.get(storeId) ?? 0}\0${storeId}`, k = `${bk}\0${body}`, s = inf.get(k);
      if (!s) {
        inf.set(k, s = { k, storeId, body, w: new Set() });
        if (q.kind === 'snapshot') sendRead([s]);
        else {
          if (!qd.size) queueMicrotask(() => { let bs = [...qd.values()]; qd.clear(); for (let b of bs) for (let v = b.filter((x) => x.w.size), i = 0; i < v.length; i += 64) sendRead(v.slice(i, i + 64)); });
          qd.get(bk)?.push(s) ?? qd.set(bk, [s]);
        }
      }
      return new Promise((res, rej) => {
        let fn = (w?: Raw, e?: unknown) => { signal.removeEventListener('abort', ab); try { w ? res(decRead(q, w.d, w.sq, w.h) as ReadResultFor<Q>) : rej(e); } catch (x) { rej(x); } },
          ab = () => { if (s.w.delete(fn) && !s.w.size) { drop(s); s.z?.(); } rej(abErr()); };
        s.w.add(fn); signal.addEventListener('abort', ab, { once: true });
      });
    },
    toOp = async (ev: WireStoreEvent, sig: AbortSignal, nf: Map<string, [number, number, number, number]>): Promise<SyncDeltaOp | null> => {
      let [p, id, pv, fk] = evMeta(ev), k = ev.kind, ver = verO(pv), f = nf.get(fk) ?? [0, 0, 0, 0];
      if (k === 'node.put') {
        if (pv >= 0) { if (pv < f[1]) return null; f[1] = pv; }
        let node = p.body_omitted === true ? null : asNode({ ...p, updated_at: p.updated_at ?? ev.createdAt });
        if (node) return { kind: 'put_node', node }; if (f[0] > ev.seq) return null;
        let r = await read(ev.storeId, { kind: 'node', id }, sig), sq = r.asOfSeq; node = r.node;
        return f[0] > ev.seq || (node ? node.version < f[1] || (f[2] && sq && sq <= f[2]) : f[1] && sq && sq < ev.seq) ? null : node ? (f[1] = node.version, { kind: 'put_node', node }) : { kind: 'delete_node', id, ...ver };
      }
      if (k === 'node.deleted') { f[1] = Math.max(f[1], pv) + 1; return { kind: 'delete_node', id, ...ver }; }
      if (k === 'node.tags_added' || k === 'node.tags_removed') return isS(p.id) && isA(p.tags) && pv >= 0 ? { kind: 'set_tags', id, tags: p.tags.filter(isS), version: pv, updated_at: ev.createdAt } : null;
      if ((k === 'edge.put' || k === 'edge.deleted') && isS(p.src) && isS(p.dst)) { let edgeKind = str(p.kind), dst = p.dst as Handle; return k === 'edge.put' ? { kind: 'put_edge', edge: { src: p.src, dst, kind: edgeKind, created_at: ev.createdAt } } : { kind: 'delete_edge', src: p.src, dst, edgeKind }; }
      if ((k === 'table.put' || k === 'table.patch' || k === 'table.deleted') && isS(p.table) && isPk(p.pk)) {
        let { table, pk } = p; if (k === 'table.deleted') return { kind: 'table_delete', table, pk };
        if (k === 'table.patch' && isO(p.fields)) return { kind: 'table_patch', table, pk, fields: mapV(p.fields, unSql), ...ver };
        let row = asRow(table, isO(p.row) ? p.row : p, pk); if (row) return { kind: 'table_put', row };
        row = (await read(ev.storeId, { kind: 'table_get', table, pk }, sig).catch((e: unknown) => {
          if ('' + +pk === pk && Number.isSafeInteger(+pk) && isO(e) && e.status === 400) return read(ev.storeId, { kind: 'table_get', table, pk: pk = +pk }, sig);
          throw e;
        })).items[0] ?? null;
        if (!row) return { kind: 'table_delete', table, pk };
        if (k === 'table.patch' && isA(p.fields)) return { kind: 'table_patch', table, pk: row.pk, fields: Object.fromEntries(p.fields.flatMap((c) => isS(c) && c in row!.fields ? [[c, row!.fields[c]!]] : [])), ...verO(row.version) };
        return { kind: 'table_put', row };
      }
      return { kind: 'emit_event', eventKind: k, target: ev.target, ...(isO(ev.payload) && { payload: p as JsonObject }) };
    },
    connectMany = (cursors: readonly SyncCursor[], emit: (e: InboundSyncEvent) => void, signal: AbortSignal): void => {
      if (closed || signal.aborted || !cursors.length) return;
      // nf tracks [latestValidSeq, appliedMinVer, lastDeleteSeq, queuedMaxVer] per (storeId, nodeId).
      let ac = new AbortController(), run = false, buf: WireStoreEvent[] = [], nf = new Map<string, [number, number, number, number]>(), seen = new Map<string, number>(),
        norm: WireStoreCursor[] = cursors.map((c) => ({ storeId: c.storeId, storeUid: c.storeUid ?? c.storeEpoch ?? null, sinceSeq: c.sinceSeq, ...(c.schemaVersion != null && { schemaVersion: c.schemaVersion }) })),
        sub = {
          stores: new Map(norm.map((c) => [c.storeId, c])), emit,
          reset() { run = false; buf = []; nf.clear(); seen.clear(); ac.abort(); ac = new AbortController(); },
          push(ev: WireStoreEvent) {
            if (ev.seq <= (seen.get(ev.storeId) ?? sub.stores.get(ev.storeId)?.sinceSeq ?? -1)) return;
            seen.set(ev.storeId, ev.seq);
            let del = ev.kind === 'node.deleted';
            if (del || ev.kind === 'node.put') {
              let [, , pv, fk] = evMeta(ev), f = nf.get(fk) ?? [0, 0, 0, 0];
              if (del || pv < 0 || pv >= f[3]) f[0] = ev.seq;
              f[3] = Math.max(f[3], pv) + (del ? (f[2] = ev.seq, 1) : 0);
              nf.delete(fk); nf.set(fk, f); if (nf.size > 4096) nf.delete(nf.keys().next().value!);
            }
            buf.push(ev); if (run) return; run = true;
            let sig = ac.signal;
            queueMicrotask(async () => {
              while (buf.length && !sig.aborted) {
                let b = buf.splice(0), rs = await Promise.allSettled(b.map((e) => toOp(e, sig, nf)));
                for (let i = 0; i < b.length && !sig.aborted; i++) {
                  let e = b[i]!, r = rs[i]!;
                  if (r.status === 'fulfilled') {
                    sub.stores.set(e.storeId, { ...sub.stores.get(e.storeId)!, sinceSeq: e.seq });
                    emit({ kind: 'delta', storeId: e.storeId, txSeq: e.seq, lastSeq: e.seq, ops: r.value ? [r.value] : [], ...(e.clientOpId && { echoedOpIds: [e.clientOpId] }) });
                  } else {
                    sub.reset(); if ((r.reason as Error)?.name !== 'AuthRequiredError') emit({ kind: 'resync', storeId: e.storeId, reason: 'gap_exceeded' }); return;
                  }
                }
              }
              if (!sig.aborted) run = false;
            });
          },
        };
      subs.add(sub); auth ? emit({ kind: 'status', state: 'auth_required' }) : resub(norm);
      signal.addEventListener('abort', () => {
        if (!subs.delete(sub)) return; sub.reset();
        let storeIds = [...sub.stores.keys()].filter((k) => !minC().has(k));
        if (storeIds.length) br?.send({ type: 'unsubscribe', tabId, storeIds }); if (!subs.size) hide();
      }, { once: true });
    },
    bind = (k: 'addEventListener' | 'removeEventListener') => { for (let [e, f] of evs) G[k]?.(e, f); G.document?.[k]?.('visibilitychange', vis); },
    close = () => {
      if (closed) return; closed = true; o.signal?.removeEventListener('abort', close);
      for (let s of subs) s.reset(); subs.clear(); qd.clear(); for (let s of inf.values()) { s.z?.(); end(s, undefined, abErr()); } hide(); bind('removeEventListener');
    };
  bind('addEventListener'); o.signal?.aborted ? close() : o.signal?.addEventListener('abort', close, { once: true });

  return {
    tabId, get mode() { return mode; }, get uiVersion() { return uiVer; },
    connect: (c, fn, s) => connectMany([c], fn, s), connectMany, read, pause: hide, reopen, close,
    resumeAuth() { auth = false; if (br || subs.size) { let had = br; open().send({ type: 'resume_auth' }); if (!had) resub(); } },
    async commit(req, signal) {
      let fail = (kind: CommitErrorKind | 'network' | 'auth_required' | 'unknown', message: string, x?: object): TransportCommitResult => ({ ok: false, kind, message, sent: true, ...x });
      if (!isValidClientOpId(req.clientOpId)) return fail('validation', 'Invalid client_op_id', { sent: false });
      if (closed || signal.aborted || isOff()) return fail('network', 'Unavailable', { sent: false });
      bump(req.storeId); let r: Response;
      try { r = await call('/api/commit', req.storeId, signal, JSON.stringify({ client_op_id: req.clientOpId, preconditions: req.preconditions.map(encOp), ops: req.ops.map(encOp) })); }
      catch (e) { return fail('network', e instanceof Error ? e.message : 'Network error'); } finally { bump(req.storeId); }
      let raw = await rJson(r), d = isO(raw) ? raw : {}, s = r.status;
      if (s === 202) return fail('unknown', 'pending', { pending: true });
      if (r.ok && isQ(d.head_seq)) {
        let nodeIds: string[] = [], newVersions: Record<EntityKey, number> = {}, pks = new Map<string, (string | number)[]>();
        for (let op of req.ops) if ('TablePut' in op || 'TablePatch' in op) { let x = 'TablePut' in op ? op.TablePut : op.TablePatch; if (isPk(x.pk)) pks.get(x.table)?.push(x.pk) ?? pks.set(x.table, [x.pk]); }
        for (let x of arr(d.nodes)) { let n = asNode(x); if (n) { nodeIds.push(n.id); newVersions[`node:${n.id}`] = n.version; } }
        for (let x of arr(d.table_rows)) if (isO(x) && isS(x.table)) { let row = asRow(x.table, x.row, isPk(x.pk) ? x.pk : pks.get(x.table)?.shift()); if (row?.version !== undefined) newVersions[`row:${row.table}:${JSON.stringify(row.pk)}`] = row.version; }
        return { ok: true, headSeq: d.head_seq, ...(nodeIds.length && { nodeIds }), ...(Object.keys(newVersions).length && { newVersions }), ...(d.deduped === true && { deduplicated: true }), ...(d.outcome_truncated === true && { outcomeTruncated: true }) };
      }
      let msg = eMsg(d, 'commit ' + s), code = isS(d.code) ? d.code : undefined;
      if (isAuth(s, msg)) { onAuth(); return fail('auth_required', msg); }
      if (s === 403) return fail(/veto/i.test(msg) ? 'vetoed' : 'permission', msg);
      if (s >= 400 && s < 500 && s !== 408 && s !== 409 && s !== 429) return { ...fail('validation', msg), ...(code && { code }) };
      if (s === 409) {
        if (code === 'E_IDEMPOTENCY_MISMATCH' || code === 'E_OP_UNKNOWN') return fail(code === 'E_OP_UNKNOWN' ? 'unknown' : 'idempotency', msg, { code });
        let serverRecord = (d.server_record ?? null) as JsonValue, serverNode = asNode(serverRecord),
          tv = req.preconditions.find((p): p is Extract<Precondition, { TableVersion: unknown }> => 'TableVersion' in p)?.TableVersion,
          out: Record<string, unknown> = { code: code ?? 'E_CAS_CONFLICT', serverRecord, serverNode, serverRow: !serverNode && tv && isPk(tv.pk) ? asRow(tv.table, serverRecord, tv.pk) : null };
        setIf(out, 'seq', d.seq, isQ); setIf(out, 'storeUid', d.store_uid, isS); setIf(out, 'serverVersion', d.server_version, isQ);
        return fail('precondition', msg, out);
      }
      let ra = hdr(r, 'retry-after'), rn = ra ? Math.min(3e5, Math.max(250, isFinite(+ra) ? Math.round(+ra * 1e3) : Date.parse(ra) - Date.now())) : NaN;
      return fail(s === 400 || s === 422 ? 'validation' : s === 508 ? 'depth' : 'backend', msg, { ...(code && { code }), ...(isFinite(rn) && { retryAfterMs: rn }) });
    },
    async probeOp(storeId, clientOpId, signal) {
      if (!isValidClientOpId(clientOpId)) throw new Error('Invalid client_op_id');
      let r = await call(`/api/ops/${encodeURIComponent(clientOpId)}`, storeId, signal), s = r.status;
      if (s === 401 || s === 403) throw onAuth();
      if (s === 404) return { status: 'not_found', committed: false, notFound: true };
      let d = await rJson(r); if (!r.ok || !isO(d)) throw new Error(eMsg(d, 'probe ' + s));
      let status = isS(d.status) && /^(pending|committed|rejected)$/.test(d.status) ? d.status : 'unknown',
        out: Record<string, unknown> = { status, committed: status === 'committed' };
      setIf(out, 'headSeq', d.seq, isQ); setIf(out, 'bootId', d.boot_id, isS); setIf(out, 'code', d.code, isS); setIf(out, 'error', d.error, isS); setIf(out, 'outcome', d.outcome);
      return out as unknown as OpProbeResult;
    },
  };
}
