// Impromptu Store SyncTransport: SharedWorker/EventSource SSE + POST /api/{read,commit} + GET /api/ops/{id} (clients/web/SPEC.md).

import type { ImpClient } from './client.js';
import type { CommitErrorKind, CommitOp, EntityKey, Handle, JsonObject, JsonValue, NodeRecord, Precondition, SqlScalar, TableRowRecord } from '../idb.js';
import { type EventSourceLike, type MuxPort, type SseClientMsg, type SseWorkerMsg, type WireChromeSummary, type WireDomainRevDelta, type WireStoreCursor, type WireStoreEvent, type WireWatchFilter, abErr as aE, createSseMuxHub, isS, nSc, normBase, offAb, onAb, openSw, probeAuthStatus, try0 as sf } from './sse_worker.js';
import type { ConnectionState, InboundSyncEvent, NodeQuerySpec, OpProbeResult, OpProbeStatus, ReadResultFor, ReadSyncHeaders, ResyncReason, SyncCursor, SyncDeltaOp, SyncHydrateHint, SyncTransport, TableFilter, TableQuerySpec, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult, WireStoreMeta } from '../transports/types.js';

export { normalizeTraceScope, parseLastEventId } from './sse_worker.js';
export type { ConnectionState, InboundSyncEvent, NodeQuerySpec, OpProbeResult, OpProbeStatus, ReadResultFor, ReadSyncHeaders, ResyncReason, SyncCursor, SyncDeltaOp, SyncHydrateHint, SyncTransport, TableFilter, TableQuerySpec, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult, WireChromeSummary, WireDomainRevDelta, WireStoreMeta, WireWatchFilter };
export interface SharedWorkerLike { onerror?: ((ev: Event) => void) | null; readonly port: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseClientMsg): void; start?(): void; close?(): void }; }
export interface StoreTransportOptions {
  readonly client?: ImpClient; readonly baseUrl?: string; readonly instanceId?: string; readonly workerUrl?: string | null; readonly useSharedWorker?: boolean; readonly tabId?: string; readonly fetch?: typeof fetch;
  readonly createSharedWorker?: (url: string, opts?: { readonly name: string }) => SharedWorkerLike; readonly createEventSource?: (url: string, opts?: { readonly lastEventId?: string }) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>;
  readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly attemptTimeoutMs?: number; readonly random?: () => number; readonly signal?: AbortSignal;
  readonly onAuthRequired?: () => void; readonly onUiVersion?: (uiVersion: string) => void; readonly onDriveRequest?: (payload: JsonObject) => void;
  readonly onTrace?: (payload: JsonObject | null) => void; readonly onChromeSummary?: (summary: WireChromeSummary) => void;
  readonly onDomainRev?: (delta: WireDomainRevDelta) => void; readonly onConnectionState?: (state: ConnectionState) => void;
  readonly watchFilter?: WireWatchFilter; readonly chromeSummary?: boolean;
}
export interface StoreTransport extends SyncTransport { readonly tabId: string; readonly mode: 'shared-worker' | 'direct'; readonly uiVersion: string | null; connectMany(cursors: readonly SyncCursor[], onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void; subscribeTraces(scopes: readonly string[], signal?: AbortSignal): () => void; pause(): void; pauseAuth(): void; reopen(): void; resumeAuth(): void; close(): void; }

export const isValidClientOpId = (e: unknown): e is string => isS(e) && !/^\.\.?$/.test(e) && /^[\w.:-]{1,128}$/.test(e),
  sqlLike = (e: string, p: string) => new RegExp('^' + p.replace(/\\[^]|[-/\\^$*+?.()|[\]{}%_]/g, (m) => m === '%' ? '[^]*' : m === '_' ? '[^]' : '\\' + m.slice(-1)) + '$').test(e);
const G = globalThis, O = Object, mx = Math.max, isA = Array.isArray, isI = Number.isSafeInteger, N = null, U = undefined, J = JSON.stringify,
  isO = (e: unknown): e is Record<string, unknown> => !!e && typeof e === 'object' && !isA(e), isN = (e: unknown): e is number => typeof e === 'number',
  isQ = (e: unknown): e is number => isI(e) && (e as number) >= 0, isP = (e: unknown): e is string | number => isS(e) || isN(e),
  st = (e: unknown) => isS(e) ? e : '', ar = (e: unknown) => isA(e) ? e : [], sA = (e: unknown) => ar(e).filter(isS),
  iA = (s: number, m = '') => s === 401 || (s === 403 && !/permission denied|veto/i.test(m)),
  nS = (e?: string | null) => e && /^\d+$/.test(e) ? +e : -1, mE = (m = '', x?: object) => O.assign(new Error(m), x),
  rJ = (r: Response): Promise<unknown> => r.json().catch(() => N), vO = (e: unknown) => isQ(e) && { version: e },
  sH = (d: Record<string, unknown>, h?: ReadSyncHeaders) => ({ ...h, ...(isS(d.store_uid) && d.store_uid && { storeUid: d.store_uid }), ...(isQ(d.schema_version) && { schemaVersion: d.schema_version }), ...(isQ(d.events_floor_seq) && { eventsFloorSeq: d.events_floor_seq }) }) as Required<ReadSyncHeaders>,
  eM = (e: WireStoreEvent) => { let p = isO(e.payload) ? e.payload : {}, t = isS(p.id) ? p.id : e.target; return [p, t, isQ(p.version) ? p.version : -1, e.storeId + '\0' + t] as const; },
  tS = (e: SqlScalar): unknown => e === N ? 'Null' : { [isS(e) ? 'Text' : isN(e) ? isI(e) ? 'Int' : 'Real' : 'Bool']: e },
  mV = <A, B>(o: Readonly<Record<string, A>>, f: (e: A) => B) => O.fromEntries(O.entries(o).map(([k, e]) => [k, f(e)])),
  uS = (e: unknown): SqlScalar => e === 'Null' ? N : isO(e) ? ('Json' in e ? J(e.Json) : e.Text ?? e.Int ?? e.Real ?? e.Bool ?? N) as SqlScalar : isP(e) || typeof e === 'boolean' ? e : N,
  aN = (e: unknown): NodeRecord | null => isO(e) && isS(e.id) && isO(e.body) && isQ(e.version)
    ? { id: e.id, tags: sA(e.tags), owner: st(e.owner), body: e.body as JsonObject, version: e.version, updated_at: isN(e.updated_at) ? e.updated_at : 0 } : N,
  aR = (t: string, e: unknown, r?: string | number, c?: string): TableRowRecord | null => {
    let n = isO(e) && (e.columns ?? e.fields); if (!isO(n)) return N;
    let s = mV(n, uS), k = r ?? s[c && c in s ? c : 'id' in s ? 'id' : O.keys(s)[0]!];
    return { table: t, pk: isP(k) ? k : '' + (k ?? ''), fields: s, ...vO((e as Record<string, unknown>).version) };
  },
  eR = (e: TransportReadQuery): unknown => {
    const k = e.kind, L = (f: boolean, x = e as { cursor?: string; limit?: number }) => f && !x.cursor && isQ(x.limit) && { limit: x.limit + 1 };
    if (k === 'node') return { Node: { id: e.id } };
    if (k === 'table_get') return { TableGet: { table: e.table, pk: tS(e.pk) } };
    if (k === 'edges') { let r = /^(human|agent|role|node):/, t = e.nodeId.trim(), n = e.dir === 'out'; if (!t.replace(r, '').trim()) throw mE('nodeId', { status: 400 }); return { Edges: { src: n ? t : N, dst: n ? N : r.test(t) ? t : 'node:' + t, kind: e.edgeKind || U } }; }
    if (k === 'tag_counts') return { TagCounts: { prefix: e.prefix || U } };
    if (k === 'sync_meta') return 'SyncMeta'; if (k === 'snapshot') return { Snapshot: { reads: e.reads.map(eR) } };
    if (k === 'nodes') { let t = (r?: readonly string[]) => r?.length ? [...new Set(r)].sort() : U, n = e.orderBy, s = n?.field[0] !== 'b'; return { Nodes: { owner: e.owner || U, tags: t(e.tags), any_tags: t(e.anyTags), exclude_tags: t(e.excludeTags), omit_body: t(e.omitBody), ...L(s), order_by: s && n ? `${n.field}_${n.dir}` : U } }; }
    let r: unknown[] = [], n = !1;
    for (let t of e.filters ?? []) { let u = t.op.replace(/(^|_)(.)/g, (_, __, c) => c.toUpperCase()); t.op === 'like' ? n = !0 : r.push({ column: t.col, op: t.op === 'in' ? { In: t.vals.map(tS) } : 'val' in t ? { [u]: tS(t.val) } : u }); }
    return { TableQuery: { table: e.table, query: { filters: r, order_by: (e.orderBy ?? []).map((e) => ({ column: e.col, desc: e.dir[0] === 'd' })), ...L(!n) } } };
  },
  pg = <T>(e: T[], c?: string, l?: number) => {
    let o = mx(0, nS(c)), s = e.slice(o), m = isQ(l) && s.length > l;
    return { items: m ? s.slice(0, l) : s, hasMore: m, nextCursor: m ? '' + (o + l!) : N, totalExact: m ? N : e.length };
  },
  dR = (e: TransportReadQuery, d: unknown, q: number, h: ReadSyncHeaders): TransportReadResult => {
    if (!isO(d)) throw mE();
    const k = e.kind, b = { asOfSeq: q, ...h }, z = (r: Record<string, unknown>) => sH(r, { storeUid: '', schemaVersion: 0, eventsFloorSeq: 0, ...h });
    if (k === 'node') return { kind: k, node: aN(d.Node), ...b };
    if (k === 'table_get') { let r = aR(e.table, d.TableRow, e.pk); return { kind: 'table', ...pg(r ? [r] : []), ...b }; }
    if (k === 'edges') return { kind: k, edges: ar(d.Edges).flatMap((e) => isO(e) && isS(e.src) && isS(e.dst) ? [{ src: e.src, dst: e.dst as Handle, kind: st(e.kind), created_at: isN(e.created_at) ? e.created_at : 0 }] : []), ...b };
    if (k === 'tag_counts') return { kind: k, counts: O.fromEntries(ar(d.TagCounts).flatMap((e) => isO(e) && isS(e.tag) && isN(e.count) ? [[e.tag, e.count]] : [])), ...b };
    if (k === 'sync_meta') { let r = isO(d.SyncMeta) ? d.SyncMeta : {}; return { kind: k, ...z(r), asOfSeq: isQ(r.head_seq) ? r.head_seq : q }; }
    if (k === 'snapshot') {
      let s = d.Snapshot; if (!isO(s)) throw mE();
      let n = isQ(s.seq) ? s.seq : q, t = z(s);
      return { kind: k, ...t, asOfSeq: n, results: e.reads.map((e, i) => dR(e, ar(s.results)[i], n, t)) };
    }
    if (k === 'nodes') {
      let r = ar(d.Nodes), n = r.flatMap((e) => aN(e) ?? []), o = e.orderBy, l = e.limit;
      if (o) { let f = o.field, m = o.dir[0] === 'd' ? -1 : 1, g = (e: NodeRecord) => (f[0] === 'b' ? e.body[f.slice(5)] : e[f as 'id']) ?? ''; n.sort((a, b) => g(a) < g(b) ? -m : +(g(a) > g(b)) * m); }
      return { kind: k, ...pg(n, e.cursor, l), ...(r.length >= (o?.field[0] !== 'b' && !e.cursor && isQ(l) ? l < 500 ? 1 / 0 : 500 : 100) && { hasMore: !0, totalExact: N }), ...b };
    }
    let r = ar(d.TableRows).flatMap((r) => aR(e.table, r, U, e.pkCol) ?? []);
    for (let t of e.filters ?? []) if (t.op === 'like') r = r.filter((e) => isS(e.fields[t.col]) && isS(t.val) && sqlLike(e.fields[t.col] as string, t.val));
    return { kind: k, ...pg(r, e.cursor, e.limit), ...b };
  },
  eO = (o: CommitOp | Precondition): unknown => {
    let [k, e] = O.entries(o)[0]!;
    return k[0] === 'T' ? { [k]: { ...e, pk: tS(e.pk), values: e.values && mV(e.values, tS), fields: e.fields && mV(e.fields, tS) } } : o;
  };

export function createStoreTransport(o: StoreTransportOptions = {}): StoreTransport {
  type Raw = { d: unknown; n: number; h: ReadSyncHeaders };
  type Slot = { k: string; s: string; b: string; w: Set<(e?: Raw, r?: unknown) => void>; z?: () => void };
  let cl = o.client, B = normBase(cl?.baseUrl ?? o.baseUrl), I = (cl?.instanceId ?? o.instanceId ?? '').trim(), K = cl?.authKind === 'bearer',
    X = /^\w+:/.test(B) && new URL(B).origin !== G.location?.origin, ec = encodeURIComponent, hd = (r: Response, k: string) => r.headers.get(k)?.trim(),
    T = o.tabId ?? G.crypto?.randomUUID?.() ?? '' + Math.random(), fx = o.fetch ?? G.fetch?.bind(G)!,
    V = () => G.document?.visibilityState !== 'hidden', nw = Date.now,
    rt = <T>(g: AbortSignal, fn: (s: AbortSignal) => Promise<T>, ms = o.attemptTimeoutMs ?? 1e4): Promise<T> =>
      !(ms > 0 && Number.isFinite(ms)) ? fn(g) : new Promise((ok, no) => {
        let a = new AbortController(), end = () => (clearTimeout(tm), offAb(g, ab)),
          ab = () => { let e = g.reason ?? aE(); clearTimeout(tm); a.abort(e); no(e); },
          tm = setTimeout(() => { let e = mE('Request timed out', { name: 'TimeoutError' }); end(); a.abort(e); no(e); }, ms);
        if (g.aborted) return ab();
        onAb(g, ab);
        try { Promise.resolve(fn(a.signal)).then((v) => (end(), ok(v)), (e) => (end(), no(e))); } catch (e) { end(); no(e); }
      }),
    ca = (p: string, s: string, g: AbortSignal, b?: string) => {
      let u = s && s !== 'default' ? p + '?store_id=' + ec(s) : p,
        i: RequestInit = { cache: 'no-store', signal: g, ...(b != N && { method: 'POST', headers: { 'content-type': 'application/json' }, body: b }) };
      return cl ? cl.fetch(u, i) : fx(B + u, { credentials: 'same-origin', ...i });
    },
    sw = !K && o.chromeSummary !== !1 && o.useSharedWorker !== !1 && o.workerUrl !== N && !!(o.createSharedWorker || !o.createEventSource && !X && G.SharedWorker),
    md: 'shared-worker' | 'direct' = sw ? 'shared-worker' : 'direct', uv: string | null = N, au = !1, Z = !1, lv = !1, pb = !1, ha = V() ? 0 : nw(),
    br: { s(e: SseClientMsg): void; c(): void } | null = N,
    ss = new Set<{ m: Map<string, WireStoreCursor>; e(e: InboundSyncEvent): void; r(): void; p(e: WireStoreEvent): void }>(),
    nf = new Map<string, Slot>(), qd = new Map<string, Slot[]>(), rg = new Map<string, number>(), hq = new Map<string, number>(),
    bp = (s: string, q?: number) => (isQ(q) && hq.set(s, q), rg.set(s, (rg.get(s) ?? 0) + 1)), bc = (e: InboundSyncEvent) => ss.forEach((s) => s.e(e)),
    pa = () => sf(() => br?.s({ type: 'pause_auth' })),
    oA = (m = '') => (lv = !1, au || (au = !0, ss.forEach((s) => s.r()), pa(), bc({ kind: 'status', state: 'auth_required' }), sf(o.onAuthRequired)), mE(m, { name: 'AuthRequiredError' })),
    oV = (e?: string) => e && e !== uv && (uv = e, sf(() => o.onUiVersion?.(e))),
    oM = (m: SseWorkerMsg): void => {
      if (Z) return; const t = m.type;
      if (t === 'ping') return br?.s({ type: 'pong', tabId: T });
      if (t === 'ui_version') return void oV(m.uiVersion);
      if (t === 'ui_drive_req') return void (m.tabId === T && isO(m.payload) && sf(() => o.onDriveRequest?.(m.payload as JsonObject)));
      if (t === 'status') return lv = !au && m.state === 'live', sf(() => o.onConnectionState?.(au ? 'auth_required' : m.state)), void (m.state[0] === 'a' ? oA() : au || bc({ kind: t, state: m.state, ...(m.silent != N && { silent: m.silent }) }));
      if (t === 'event') { let e = m.event, k = e.storeId; bp(k, e.seq); au || (lv = !0, ss.forEach((s) => s.m.has(k) && s.p(e))); }
      else if (au) return; else if (t === 'trace') sf(() => o.onTrace?.(isO(m.payload) ? m.payload as JsonObject : N));
      else if (t === 'chrome_summary') sf(() => o.onChromeSummary?.(m.summary));
      else if (t === 'domain_rev') sf(() => o.onDomainRev?.(m.delta));
      else if (t === 'hello') {
        let h = m.hello, hb = { ...h } as { -readonly [K in keyof typeof h]: (typeof h)[K] }; delete hb.revEpoch; lv = !0; sf(() => o.onConnectionState?.('live')); oV(h.uiVersion);
        ss.forEach((s) => {
          let r = h.stores?.filter((e) => s.m.has(e.storeId));
          for (let e of r?.length ? r : s.m.has(h.storeId) ? [h] : []) {
            let k = e.storeId, c = s.m.get(k)!, n = hq.get(k), q = e.headSeq, u = e.storeUid;
            n !== U && (n !== q || (u && c.storeUid && u !== c.storeUid)) && bp(k);
            hq.set(k, q); s.m.set(k, { ...c, storeUid: c.storeUid ?? u, schemaVersion: c.schemaVersion ?? e.schemaVersion }); s.e({ kind: t, ...hb, ...e });
          }
        });
      } else if (t === 'resync') {
        let r = m.resync, k = r.storeId, q = r.headSeq;
        (r.reason[0] === 's' || !isQ(q) || q !== hq.get(k)) && bp(k, q);
        ss.forEach((s) => { let c = s.m.get(k); c && (s.m.set(k, { ...c, storeUid: r.storeUid ?? c.storeUid ?? N, sinceSeq: q ?? c.sinceSeq, ...(r.schemaVersion != N && { schemaVersion: r.schemaVersion }) }), s.r(), s.e({ kind: t, ...r })); });
        r.reason[0] === 'c' && md[0] === 's' && D();
      }
    },
    ok = () => !Z && !au && ss.size > 0, tr = new Map<string, number>(),
    mC = () => { let m = new Map<string, WireStoreCursor>(); ss.forEach((s) => s.m.forEach((c, k) => (m.get(k)?.sinceSeq ?? 1 / 0) > c.sinceSeq && m.set(k, c))); return m; },
    R = (e?: WireStoreCursor[]) => { if (e || ok()) { let n = !br, b = op(); b.s({ type: 'subscribe', tabId: T, visible: V(), cursors: e ?? [...mC().values()] }); n && tr.size && b.s({ type: 'trace_subscribe', tabId: T, scopes: [...tr.keys()] }); } },
    sT = (l: readonly string[], g?: AbortSignal): (() => void) => {
      let sc = Z || g?.aborted ? [] : [...nSc(l)], e = (d: number) => { let r: string[] = []; for (let k of sc) { let n = (tr.get(k) ?? 0) + d; n > 0 ? (tr.set(k, n), d > 0 && n < 2 && r.push(k)) : tr.delete(k) && r.push(k); } r.length && br?.s({ type: `trace_${d > 0 ? '' : 'un'}subscribe`, tabId: T, scopes: r }); },
        u = () => { sc.length && (offAb(g, u), Z || e(-1), sc = []); };
      return sc.length && (e(1), onAb(g, u)), u;
    },
    hi = () => { lv = !1; hq.clear(); let c = br; br = N; c?.c(); },
    op = () => {
      if (br) return br;
      let s = o.chromeSummary ?? (o.onChromeSummary && !0), f = o.watchFilter, d = s != N && { chromeSummary: s };
      if (sw) try {
        let r = I || B, k = openSw(o.workerUrl ?? B + '/core/host/sse_worker.js', 'imp-sse-v2' + (r && ':' + r), T, o.createSharedWorker, oM, (e) => e ? sw && !Z && (sw = !1, hi(), R()) : br === c && ok() && (hi(), R()), !!(r || f || d) && { type: 'init', ...(B && { baseUrl: B }), ...(I && { instanceId: I }), ...(f && { watchFilter: f }), ...d }),
          c = { s: k.send, c: () => k.close(!0) };
        return md = 'shared-worker', br = c;
      } catch { sw = !1; }
      md = 'direct';
      let r = cl && !o.createEventSource, t = cl && !o.probeAuth, p: MuxPort = { onmessage: N, postMessage: oM },
        h = createSseMuxHub({ ...o, ...d, eventsUrl: (r ? '' : B) + '/api/events', authProbeUrl: (t ? '' : B) + '/api/auth/status', heartbeatMs: 0, ...(r && { createEventSource: (u, e) => cl!.openSse(u, K || X ? e : U) }), probeAuth: o.probeAuth ?? (t ? (u) => probeAuthStatus(u, (e, i) => cl!.fetch('' + e, i), 2500, N) : (u) => probeAuthStatus(u, fx)) });
      h.attachPort(p); return br = { s: (e) => p.onmessage?.({ data: e } as MessageEvent), c: () => h.dispose() };
    },
    re = () => { ok() && (!br ? R() : (md[0] === 's' && !G.navigator?.locks && (hi(), R()), br?.s({ type: 'retry', force: !0 }))); },
    F = () => !lv && G.navigator?.onLine === !1,
    D = () => {
      ok() && !pb && !F() && (pb = !0, Promise.all([...mC()].map(([k]) => rd(k, { kind: 'sync_meta' }, AbortSignal.timeout(4e3)).then(({ storeUid: u, asOfSeq: q, schemaVersion: v }) => {
        let c = mC().get(k), s = c?.storeUid, n = c?.schemaVersion;
        return c && (u || q) && (q !== c.sinceSeq || (s && u && u !== s) || (n != N && v && v !== n));
      }))).then((e) => e.some(Boolean) && re(), () => {}).finally(() => pb = !1));
    },
    vs = () => { let e = V(); br?.s({ type: 'visibility', tabId: T, visible: e }); if (!e) { ha ||= nw(); return; } let t = ha && nw() - ha >= 1e4; ha = 0; ok() && (!br ? R() : t ? re() : (br.s({ type: 'retry' }), D())); },
    ev = [['online', re], ['offline', () => { lv = !1; au || bc({ kind: 'status', state: 'offline' }); }], ['pagehide', hi], ['pageshow', (e: Event) => { let p = (e as PageTransitionEvent).persisted; br ? p && re() : (R(), p && md[0] === 's' && D()); }]] as const,
    dp = (s: Slot) => nf.get(s.k) === s && nf.delete(s.k), ed = (s: Slot, e?: Raw, r?: unknown) => { dp(s); s.w.forEach((f) => f(e, r)); s.w.clear(); },
    sd = (e: Slot[]) => {
      let a = new AbortController(), n = e.length, o = n < 2, f = e[0]!;
      e.forEach((s) => s.z = () => --n || a.abort());
      (async () => {
        let r = await ca('/api/read', f.s, a.signal, o ? f.b : `{"Snapshot":{"reads":[${e.map((s) => s.b)}]}}`), d = r.status === 401 ? N : await rJ(r);
        if (!r.ok) { let m = isO(d) && st(d.error) || '' + r.status; throw iA(r.status, m) ? oA(m) : mE(m, { status: r.status }); }
        let m = (k: string) => hd(r, 'x-imp-store-' + k), h = sH({ store_uid: m('uid'), schema_version: nS(m('schema-version')), events_floor_seq: nS(m('floor-seq')) }), t = mx(0, nS(m('seq'))), s = isO(d) && isO(d.Snapshot) && d.Snapshot, c = s && ar(s.results);
        if (o) return ed(f, { d, n: t, h });
        if (!s || !c || c.length !== e.length) throw mE();
        h = sH(s, h); e.forEach((p, i) => ed(p, { d: c[i], n: isQ(s.seq) ? s.seq : t, h }));
      })().catch((r: unknown) => e.forEach((s) => !o && !Z && !a.signal.aborted && isO(r) && (r.status === 400 || r.status === 403) ? s.w.size && sd([s]) : ed(s, U, r)));
    },
    rd = async <Q extends TransportReadQuery>(s: string, q: Q, g: AbortSignal): Promise<ReadResultFor<Q>> => {
      if (Z || g.aborted) throw aE();
      let b = J(eR(q)), r = `${rg.get(s) ?? 0}\0${s}`, k = `${r}\0${b}`, t = nf.get(k);
      t || (nf.set(k, t = { k, s, b, w: new Set() }), q.kind === 'snapshot' ? sd([t]) : (qd.size || queueMicrotask(() => { let l = [...qd.values()]; qd.clear(); for (let e of l) for (e = e.filter((e) => e.w.size); e.length;) sd(e.splice(0, 64)); }), qd.set(r, [...qd.get(r) ?? [], t])));
      return new Promise((c, d) => {
        let f = (e?: Raw, r?: unknown) => { offAb(g, a); try { e ? c(dR(q, e.d, e.n, e.h) as ReadResultFor<Q>) : d(r); } catch (e) { d(e); } },
          a = () => (t.w.delete(f) && !t.w.size && (dp(t), t.z?.()), d(aE()));
        t.w.add(f); onAb(g, a);
      });
    },
    tO = async (e: WireStoreEvent, g: AbortSignal, m: Map<string, [number, number, number, number]>, y?: SyncCursor['shouldHydrate']): Promise<SyncDeltaOp | null> => {
      let [p, t, v, c] = eM(e), k = e.kind, d = vO(v), f = m.get(c) ?? [0, 0, 0, 0], s = e.storeId, u = isA(p.tags) && { tags: sA(p.tags) }, w = isS(p.owner) && { owner: p.owner };
      if (k === 'node.put') {
        if (v >= 0) { if (v < f[1]) return N; f[1] = v; }
        let a = p.body_omitted ? N : aN({ ...p, updated_at: p.updated_at ?? e.createdAt });
        if (a) return { kind: 'put_node', node: a };
        if (f[0] > e.seq) return N;
        if (y && !y({ storeId: s, id: t, ...u, ...w })) return { kind: 'set_tags', id: t, tags: [], ...u, version: mx(0, v), updated_at: e.createdAt, ...w, bodyOmitted: !0 };
        let r = await rd(s, { kind: 'node', id: t }, g), n = r.asOfSeq; a = r.node;
        return f[0] > e.seq || (a ? a.version < f[1] || (f[2] && n && n <= f[2]) : f[1] && n && n < e.seq) ? N : a ? (f[1] = a.version, { kind: 'put_node', node: a }) : { kind: 'delete_node', id: t, ...d };
      }
      if (k === 'node.deleted') return f[1] = mx(f[1], v) + 1, { kind: 'delete_node', id: t, ...u, ...d };
      if (k.startsWith('node.tags_')) return isS(p.id) && u && v >= 0 ? { kind: 'set_tags', id: t, ...u, ...(isA(p.delta) && { delta: sA(p.delta) }), version: v, updated_at: e.createdAt } : N;
      if (k.startsWith('edge.') && isS(p.src) && isS(p.dst)) return k[5] === 'p' ? { kind: 'put_edge', edge: { src: p.src, dst: p.dst as Handle, kind: st(p.kind), created_at: e.createdAt } } : { kind: 'delete_edge', src: p.src, dst: p.dst as Handle, edgeKind: st(p.kind) };
      if (/^table\.(put|patch|deleted)$/.test(k) && isS(p.table) && isP(p.pk)) {
        let { table: r, pk: n } = p; if (k[6] === 'd') return { kind: 'table_delete', table: r, pk: n };
        if (k[7] === 'a' && isO(p.fields)) return { kind: 'table_patch', table: r, pk: n, fields: mV(p.fields, uS), ...d };
        let a = aR(r, isO(p.row) ? p.row : p, n); if (a) return { kind: 'table_put', row: a };
        if (y && !y({ storeId: s, table: r, pk: n, seq: e.seq })) return { kind: 'emit_event', eventKind: k, target: e.target, payload: p as JsonObject };
        let w = () => rd(s, { kind: 'table_get', table: r, pk: n }, g);
        a = (await w().catch((e: unknown) => { if ('' + +n === n && isI(+n) && isO(e) && e.status === 400) return n = +n, w(); throw e; })).items[0] ?? N;
        return !a ? { kind: 'table_delete', table: r, pk: n } : k[7] === 'a' && isA(p.fields) ? { kind: 'table_patch', table: r, pk: a.pk, fields: O.fromEntries(p.fields.flatMap((e) => isS(e) && e in a!.fields ? [[e, a!.fields[e]!]] : [])), ...vO(a.version) } : { kind: 'table_put', row: a };
      }
      return { kind: 'emit_event', eventKind: k, target: e.target, ...(isO(e.payload) && { payload: p as JsonObject }) };
    },
    cM = (l: readonly SyncCursor[], c: (e: InboundSyncEvent) => void, g: AbortSignal): void => {
      if (Z || g.aborted || !l.length) return;
      let a = new AbortController(), u = !1, q: WireStoreEvent[] = [], f = new Map<string, [number, number, number, number]>(), w = new Map<string, number>(),
        y = new Map(l.map((e) => [e.storeId, e.shouldHydrate])),
        n: WireStoreCursor[] = l.map(({ storeId: k, storeUid: u, storeEpoch: p, sinceSeq: q, schemaVersion: v }) => ({ storeId: k, storeUid: u ?? p ?? N, sinceSeq: q, ...(v != N && { schemaVersion: v }) })),
        s = {
          m: new Map(n.map((e) => [e.storeId, e])), e: c,
          r() { u = !1; q = []; f.clear(); w.clear(); a.abort(); a = new AbortController(); },
          p(e: WireStoreEvent) {
            let k = e.storeId, x = e.seq, d = e.kind === 'node.deleted';
            if (x <= (w.get(k) ?? s.m.get(k)?.sinceSeq ?? -1)) return;
            w.set(k, x);
            if (d || e.kind === 'node.put') {
              let [, , v, t] = eM(e), r = f.get(t) ?? [0, 0, 0, 0];
              (d || v < 0 || v >= r[3]) && (r[0] = x); r[3] = mx(r[3], v) + +(d && !!(r[2] = x));
              f.delete(t); f.set(t, r); f.size > 4096 && f.delete(f.keys().next().value!);
            }
            q.push(e); if (u) return; u = !0; let g = a.signal;
            queueMicrotask(async () => {
              for (; q.length && !g.aborted;) {
                let b = q.splice(0), r = await Promise.allSettled(b.map((e) => tO(e, g, f, y.get(e.storeId))));
                for (let i = 0, e: WireStoreEvent, t: typeof r[0]; !g.aborted && (e = b[i]!, t = r[i++]!);) {
                  let k = e.storeId, x = e.seq;
                  if (t.status !== 'fulfilled') return s.r(), void ((t.reason as Error)?.name !== 'AuthRequiredError' && c({ kind: 'resync', storeId: k, reason: 'gap_exceeded' }));
                  s.m.set(k, { ...s.m.get(k)!, sinceSeq: x });
                  c({ kind: 'delta', storeId: k, txSeq: x, lastSeq: x, ops: t.value ? [t.value] : [], ...(e.clientOpId && { echoedOpIds: [e.clientOpId] }) });
                }
              }
              u &&= g.aborted;
            });
          },
        };
      ss.add(s); au ? c({ kind: 'status', state: 'auth_required' }) : R(n);
      g.addEventListener('abort', () => {
        if (!ss.delete(s)) return; s.r();
        let r = [...s.m.keys()].filter((k) => !mC().has(k));
        r.length && br?.s({ type: 'unsubscribe', tabId: T, storeIds: r }); ss.size || hi();
      }, { once: !0 });
    },
    bd = (k: 'addEventListener' | 'removeEventListener') => { for (let [e, f] of ev) G[k]?.(e, f); G.document?.[k]?.('visibilitychange', vs); },
    cx = () => { Z || (Z = !0, offAb(o.signal, cx), tr.clear(), ss.forEach((s) => s.r()), ss.clear(), qd.clear(), nf.forEach((s) => (s.z?.(), ed(s, U, aE()))), hi(), bd('removeEventListener')); };
  bd('addEventListener'); o.signal?.aborted ? cx() : onAb(o.signal, cx);

  return {
    tabId: T, get mode() { return md; }, get uiVersion() { return uv; },
    connect: (c, f, s) => cM([c], f, s), connectMany: cM, subscribeTraces: sT, read: rd, pause: hi, pauseAuth: pa, reopen: re, close: cx,
    resumeAuth() { au = !1; if (br || ss.size) { let e = br; op().s({ type: 'resume_auth' }); e || R(); } },
    async commit(q, g) {
      let f = (k: CommitErrorKind | 'network' | 'auth_required' | 'unknown', m: string = k, x?: object): TransportCommitResult => ({ ok: !1, kind: k, message: m, sent: !0, ...x }), i = q.storeId, r: Response, o = { sent: !1 };
      if (!isValidClientOpId(q.clientOpId)) return f('validation', U, o);
      if (Z || g.aborted || F()) return f('network', U, o);
      let t: unknown;
      try { bp(i); [r, t] = await rt(g, async (s) => { let x = await ca('/api/commit', i, s, J({ client_op_id: q.clientOpId, preconditions: q.preconditions.map(eO), ops: q.ops.map(eO) })); return [x, await rJ(x)] as const; }); }
      catch (e) { return f('network', '' + ((e as Error)?.message || e)); } finally { bp(i); }
      let d = isO(t) ? t : {}, s = r.status, m = st(d.error) || '' + s, c = isS(d.code) ? { code: d.code } : U;
      if (s === 202) return f('unknown', U, { pending: !0 });
      if (r.ok && isQ(d.head_seq)) {
        let a: string[] = [], v: Record<EntityKey, number> = {}, p: Record<string, (string | number)[]> = O.create(N);
        q.ops.forEach((e) => { let [k, x] = O.entries(e)[0]!; k[5] === 'P' && isP(x.pk) && (p[x.table] ??= []).push(x.pk); });
        ar(d.nodes).forEach((e) => { let n = aN(e); if (n) v[`node:${a[a.length] = n.id}`] = n.version; });
        ar(d.table_rows).forEach((e) => { let n = isO(e) && isS(e.table) && aR(e.table, e.row, isP(e.pk) ? e.pk : p[e.table]?.shift()); if (n && n.version != N) v[`row:${n.table}:${J(n.pk)}`] = n.version; });
        return { ok: !0, headSeq: d.head_seq, ...(a.length && { nodeIds: a }), ...(O.keys(v).length && { newVersions: v }), ...(!!d.deduped && { deduplicated: !0 }), ...(!!d.outcome_truncated && { outcomeTruncated: !0 }) };
      }
      if (iA(s, m)) return oA(), f('auth_required', m);
      if (s === 403) return f(/veto/i.test(m) ? 'vetoed' : 'permission', m);
      if (s === 409) {
        let e = (d.server_record ?? N) as JsonValue, n = aN(e), p = q.preconditions.find((e) => 'TableVersion' in e)?.TableVersion, z = c?.code;
        return z === 'E_IDEMPOTENCY_MISMATCH' || z === 'E_OP_UNKNOWN' ? f(z[2] === 'O' ? 'unknown' : 'idempotency', m, c)
          : f('precondition', m, { code: z ?? 'E_CAS_CONFLICT', serverRecord: e, serverNode: n, serverRow: !n && p && isP(p.pk) ? aR(p.table, e, p.pk) : N, ...(isQ(d.seq) && { seq: d.seq }), ...(isS(d.store_uid) && { storeUid: d.store_uid }), ...(isQ(d.server_version) && { serverVersion: d.server_version }) });
      }
      if (s >= 400 && s < 500 && s !== 408 && s !== 429) return f('validation', m, c);
      let a = hd(r, 'retry-after'), n = a ? Math.min(3e5, mx(250, (+a * 1e3 || Date.parse(a) - nw()) | 0)) : 0;
      return f(s === 508 ? 'depth' : 'backend', m, { ...c, ...(n > 0 && { retryAfterMs: n }) });
    },
    async probeOp(s, k, g) {
      if (!isValidClientOpId(k)) throw mE();
      return rt(g, async (q) => {
        let r = await ca('/api/ops/' + ec(k), s, q), n = r.status;
        if (n === 401 || n === 403) throw oA();
        if (n === 404) return { status: 'not_found', committed: !1, notFound: !0 };
        let d = await rJ(r); if (!r.ok || !isO(d)) throw mE(isO(d) && st(d.error) || '' + n);
        let t = st(d.status); t = /^(pending|committed|rejected)$/.test(t) ? t : 'unknown';
        return { status: t as OpProbeStatus, committed: t[0] === 'c', ...(isQ(d.seq) && { headSeq: d.seq }), ...(isS(d.boot_id) && { bootId: d.boot_id }), ...(isS(d.code) && { code: d.code }), ...(isS(d.error) && { error: d.error }), ...(d.outcome !== U && { outcome: d.outcome as JsonObject }) };
      });
    },
  };
}
