// Direct-to-Store SyncTransport adapter bridging StoreHttpClient + StoreConnectionPool via /config.json discovery (specs/service-topology.md).

import type { CommitErrorKind, CommitOp, EntityKey, Handle, JsonObject, JsonValue, NodeRecord, Precondition, SqlScalar, TableRowRecord } from '../core/idb.js';
import type { ConnectionState, InboundSyncEvent, OpProbeResult, ReadResultFor, ReadSyncHeaders, ResyncReason, SyncCursor, SyncDeltaOp, SyncTransport, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult } from '../core/transports/types.js';
import { type StoreTransport, type StoreTransportOptions, createStoreTransport, isValidClientOpId, sqlLike } from '../core/host/store.js';

interface WireStoreEvent {
  readonly storeId: string;
  readonly seq: number;
  readonly kind: string;
  readonly actor: string;
  readonly target: string;
  readonly payload: unknown;
  readonly createdAt: number;
  readonly clientOpId?: string;
}

const O = Object, mx = Math.max, isA = Array.isArray, isI = Number.isSafeInteger, N = null, U = undefined, J = JSON.stringify,
  isS = (v: unknown): v is string => typeof v === 'string',
  isO = (e: unknown): e is Record<string, unknown> => !!e && typeof e === 'object' && !isA(e),
  isN = (e: unknown): e is number => typeof e === 'number',
  isQ = (e: unknown): e is number => isI(e) && (e as number) >= 0,
  isP = (e: unknown): e is string | number => isS(e) || isN(e),
  str = (e: unknown): string => isS(e) ? e : '',
  qv = (e: unknown): number => isQ(e) ? e : 0,
  ar = (e: unknown): unknown[] => isA(e) ? e : [],
  sA = (e: unknown): string[] => ar(e).filter(isS),
  iA = (s: number, m = ''): boolean => s === 401 || (s === 403 && !/permission denied|veto/i.test(m)),
  nS = (e?: string | null): number => e && /^\d+$/.test(e) ? +e : -1,
  mE = (m = '', x?: object): Error => O.assign(new Error(m), x),
  abErr = (): Error => mE('Aborted', { name: 'AbortError' }),
  onAb = (s: AbortSignal | null | undefined, f: () => void): void => s?.addEventListener('abort', f, { once: true }),
  offAb = (s: AbortSignal | null | undefined, f: () => void): void => s?.removeEventListener('abort', f),
  vO = (e: unknown) => isQ(e) && { version: e },
  sH = (d: Record<string, unknown>, h?: ReadSyncHeaders | null, f?: number): Required<ReadSyncHeaders> =>
    ({
      ...(f && { storeUid: '', schemaVersion: 0, eventsFloorSeq: 0 }),
      ...h,
      ...(isS(d['store_uid']) && d['store_uid'] && { storeUid: d['store_uid'] }),
      ...(isQ(d['schema_version']) && { schemaVersion: d['schema_version'] }),
      ...(isQ(d['events_floor_seq']) && { eventsFloorSeq: d['events_floor_seq'] }),
    }) as Required<ReadSyncHeaders>,
  pH = (hd: (k: string) => string | null | undefined): [number, Required<ReadSyncHeaders>] => {
    const m = (k: string) => hd('x-imp-store-' + k);
    return [mx(0, nS(m('seq'))), sH({ store_uid: m('uid'), schema_version: nS(m('schema-version')), events_floor_seq: nS(m('floor-seq')) })];
  },
  eM = (e: WireStoreEvent) => {
    const p = isO(e.payload) ? e.payload : {};
    const t = isS(p['id']) ? p['id'] : e.target;
    return [p, t, isQ(p['version']) ? p['version'] : -1, e.storeId + '\0' + t] as const;
  },
  tS = (e: SqlScalar): unknown => e === N ? 'Null' : { [isS(e) ? 'Text' : isN(e) ? isI(e) ? 'Int' : 'Real' : 'Bool']: e },
  mV = <A, B>(o: Readonly<Record<string, A>>, f: (e: A) => B): Record<string, B> =>
    O.fromEntries(O.entries(o).map(([k, e]) => [k, f(e)])),
  uS = (e: unknown): SqlScalar =>
    e === 'Null'
      ? N
      : isO(e)
        ? ('Json' in e ? J(e['Json']) : e['Text'] ?? e['Int'] ?? e['Real'] ?? e['Bool'] ?? N) as SqlScalar
        : isP(e) || typeof e === 'boolean'
          ? e
          : N,
  aN = (e: unknown): NodeRecord | null =>
    isO(e) && isS(e['id']) && isO(e['body']) && isQ(e['version'])
      ? {
          id: e['id'],
          tags: sA(e['tags']),
          owner: str(e['owner']),
          body: e['body'] as JsonObject,
          version: e['version'],
          updated_at: isN(e['updated_at']) ? e['updated_at'] : 0,
        }
      : N,
  aR = (t: string, e: unknown, r?: string | number, c?: string): TableRowRecord | null => {
    const n = isO(e) && (e['columns'] ?? e['fields']);
    if (!isO(n)) return N;
    const s = mV(n, uS);
    const firstKey = O.keys(s)[0];
    const k = r ?? (c && c in s ? s[c] : 'id' in s ? s['id'] : firstKey !== U ? s[firstKey] : U);
    return { table: t, pk: isP(k) ? k : '' + (k ?? ''), fields: s, ...vO((e as Record<string, unknown>)['version']) };
  },
  eR = (e: TransportReadQuery): unknown => {
    const k = e.kind;
    const lim = (f: boolean, x = e as { cursor?: string; limit?: number }) => f && !x.cursor && isQ(x.limit) && { limit: x.limit + 1 };
    if (k === 'node') return { Node: { id: e.id } };
    if (k === 'table_get') return { TableGet: { table: e.table, pk: tS(e.pk) } };
    if (k === 'edges') {
      const r = /^(human|agent|role|node):/;
      const t = e.nodeId.trim();
      const n = e.dir === 'out';
      if (!t.replace(r, '').trim()) throw mE('nodeId', { status: 400 });
      return { Edges: { src: n ? t : N, dst: n ? N : r.test(t) ? t : 'node:' + t, kind: e.edgeKind || U } };
    }
    if (k === 'tag_counts') return { TagCounts: { prefix: e.prefix || U } };
    if (k === 'sync_meta') return 'SyncMeta';
    if (k === 'snapshot') return { Snapshot: { reads: e.reads.map(eR) } };
    if (k === 'nodes') {
      const uniq = (r?: readonly string[]) => r?.length ? [...new Set(r)].sort() : U;
      const n = e.orderBy;
      const s = n?.field[0] !== 'b';
      return {
        Nodes: {
          owner: e.owner || U,
          tags: uniq(e.tags),
          any_tags: uniq(e.anyTags),
          exclude_tags: uniq(e.excludeTags),
          omit_body: uniq(e.omitBody),
          ...lim(s),
          order_by: s && n ? `${n.field}_${n.dir}` : U,
        },
      };
    }
    const r: unknown[] = [];
    let hasLike = false;
    for (const t of e.filters ?? []) {
      const u = t.op.replace(/(^|_)(.)/g, (_, __, ch: string) => ch.toUpperCase());
      if (t.op === 'like') hasLike = true;
      else r.push({ column: t.col, op: t.op === 'in' ? { In: t.vals.map(tS) } : 'val' in t ? { [u]: tS(t.val) } : u });
    }
    return {
      TableQuery: {
        table: e.table,
        query: {
          filters: r,
          order_by: (e.orderBy ?? []).map((x) => ({ column: x.col, desc: x.dir[0] === 'd' })),
          ...lim(!hasLike),
        },
      },
    };
  },
  pg = <T>(e: T[], c?: string, l?: number) => {
    const o = mx(0, nS(c));
    const s = e.slice(o);
    const m = isQ(l) && s.length > l;
    return { items: m ? s.slice(0, l) : s, hasMore: m, nextCursor: m ? '' + (o + l!) : N, totalExact: m ? N : e.length };
  },
  dR = (e: TransportReadQuery, d: unknown, q: number, h: ReadSyncHeaders): TransportReadResult => {
    if (!isO(d)) throw mE();
    const k = e.kind;
    const b = { asOfSeq: q, ...h };
    const z = (r: Record<string, unknown>) => sH(r, h, 1);
    if (k === 'node') return { kind: k, node: aN(d['Node']), ...b };
    if (k === 'table_get') {
      const r = aR(e.table, d['TableRow'], e.pk);
      return { kind: 'table', ...pg(r ? [r] : []), ...b };
    }
    if (k === 'edges') {
      return {
        kind: k,
        edges: ar(d['Edges']).flatMap((x) =>
          isO(x) && isS(x['src']) && isS(x['dst'])
            ? [{ src: x['src'], dst: x['dst'] as Handle, kind: str(x['kind']), created_at: isN(x['created_at']) ? x['created_at'] : 0 }]
            : [],
        ),
        ...b,
      };
    }
    if (k === 'tag_counts') {
      return {
        kind: k,
        counts: O.fromEntries(ar(d['TagCounts']).flatMap((x) => isO(x) && isS(x['tag']) && isN(x['count']) ? [[x['tag'], x['count']]] : [])),
        ...b,
      };
    }
    if (k === 'sync_meta') {
      const r = isO(d['SyncMeta']) ? d['SyncMeta'] : {};
      return { kind: k, ...z(r), asOfSeq: isQ(r['head_seq']) ? r['head_seq'] : q };
    }
    if (k === 'snapshot') {
      const s = d['Snapshot'];
      if (!isO(s)) throw mE();
      const n = isQ(s['seq']) ? s['seq'] : q;
      const t = z(s);
      const resList = ar(s['results']);
      return { kind: k, ...t, asOfSeq: n, results: e.reads.map((rd, i) => dR(rd, resList[i], n, t)) };
    }
    if (k === 'nodes') {
      const r = ar(d['Nodes']);
      const n = r.flatMap((x) => aN(x) ?? []);
      const o = e.orderBy;
      const l = e.limit;
      if (o) {
        const f = o.field;
        const m = o.dir[0] === 'd' ? -1 : 1;
        const g = (x: NodeRecord) => (f[0] === 'b' ? x.body[f.slice(5)] : x[f as 'id']) ?? '';
        n.sort((a, bb) => g(a) < g(bb) ? -m : +(g(a) > g(bb)) * m);
      }
      return {
        kind: k,
        ...pg(n, e.cursor, l),
        ...(r.length >= (o?.field[0] !== 'b' && !e.cursor && isQ(l) ? (l < 500 ? Infinity : 500) : 100) && { hasMore: true, totalExact: N }),
        ...b,
      };
    }
    let r = ar(d['TableRows']).flatMap((x) => aR(e.table, x, U, e.pkCol) ?? []);
    for (const t of e.filters ?? []) {
      if (t.op === 'like') r = r.filter((x) => isS(x.fields[t.col]) && isS(t.val) && sqlLike(x.fields[t.col] as string, t.val));
    }
    return { kind: k, ...pg(r, e.cursor, e.limit), ...b };
  },
  eO = (o: CommitOp | Precondition): unknown => {
    const first = O.entries(o)[0];
    if (!first) return o;
    const [k, e] = first;
    return k[0] === 'T' && isO(e)
      ? {
          [k]: {
            ...e,
            pk: tS(e['pk'] as SqlScalar),
            values: isO(e['values']) ? mV(e['values'] as Record<string, SqlScalar>, tS) : e['values'],
            fields: isO(e['fields']) ? mV(e['fields'] as Record<string, SqlScalar>, tS) : e['fields'],
          },
        }
      : o;
  },
  wD = async (
    e: WireStoreEvent,
    rd: <Q extends TransportReadQuery>(s: string, q: Q, g: AbortSignal) => Promise<ReadResultFor<Q>>,
    g: AbortSignal,
    m: Map<string, [number, number, number, number]>,
    y?: SyncCursor['shouldHydrate'],
  ): Promise<SyncDeltaOp | null> => {
    const [p, t, v, c] = eM(e);
    const k = e.kind;
    const d = vO(v);
    const f = m.get(c) ?? [0, 0, 0, 0];
    const s = e.storeId;
    const u = isA(p['tags']) && { tags: sA(p['tags']) };
    const w = isS(p['owner']) && { owner: p['owner'] };
    if (k === 'node.put') {
      if (v >= 0) {
        if (v < f[1]) return N;
        f[1] = v;
      }
      let a = p['body_omitted'] ? N : aN({ ...p, updated_at: p['updated_at'] ?? e.createdAt });
      if (a) return { kind: 'put_node', node: a };
      if (f[0] > e.seq) return N;
      if (y && !y({ storeId: s, id: t, ...u, ...w })) {
        return { kind: 'set_tags', id: t, tags: [], ...u, version: mx(0, v), updated_at: e.createdAt, ...w, bodyOmitted: true };
      }
      const r = await rd(s, { kind: 'node', id: t }, g);
      const n = r.asOfSeq;
      a = r.node;
      return f[0] > e.seq || (a ? a.version < f[1] || (f[2] && n && n <= f[2]) : f[1] && n && n < e.seq)
        ? N
        : a
          ? (f[1] = a.version, { kind: 'put_node', node: a })
          : { kind: 'delete_node', id: t, ...d };
    }
    if (k === 'node.deleted') {
      f[1] = mx(f[1], v) + 1;
      return { kind: 'delete_node', id: t, ...u, ...d };
    }
    if (k.startsWith('node.tags_')) {
      return isS(p['id']) && u && v >= 0
        ? { kind: 'set_tags', id: t, ...u, ...(isA(p['delta']) && { delta: sA(p['delta']) }), version: v, updated_at: e.createdAt }
        : N;
    }
    if (k.startsWith('edge.') && isS(p['src']) && isS(p['dst'])) {
      return k[5] === 'p'
        ? { kind: 'put_edge', edge: { src: p['src'], dst: p['dst'] as Handle, kind: str(p['kind']), created_at: e.createdAt } }
        : { kind: 'delete_edge', src: p['src'], dst: p['dst'] as Handle, edgeKind: str(p['kind']) };
    }
    if (/^table\.(put|patch|deleted)$/.test(k) && isS(p['table']) && isP(p['pk'])) {
      const r = p['table'];
      let n: string | number = p['pk'];
      if (k[6] === 'd') return { kind: 'table_delete', table: r, pk: n };
      if (k[7] === 'a' && isO(p['fields'])) return { kind: 'table_patch', table: r, pk: n, fields: mV(p['fields'], uS), ...d };
      let a = aR(r, isO(p['row']) ? p['row'] : p, n);
      if (a) return { kind: 'table_put', row: a };
      if (y && !y({ storeId: s, table: r, pk: n, seq: e.seq })) {
        return { kind: 'emit_event', eventKind: k, target: e.target, payload: p as JsonObject };
      }
      const getRow = () => rd(s, { kind: 'table_get', table: r, pk: n }, g);
      a = (await getRow().catch((err: unknown) => {
        if ('' + +n === n && isI(+n) && isO(err) && err['status'] === 400) {
          n = +n;
          return getRow();
        }
        throw err;
      })).items[0] ?? N;
      if (!a) return { kind: 'table_delete', table: r, pk: n };
      if (k[7] === 'a' && isA(p['fields'])) {
        const fields = O.fromEntries(p['fields'].flatMap((col) => isS(col) && col in a!.fields ? [[col, a!.fields[col]!]] : []));
        return { kind: 'table_patch', table: r, pk: a.pk, fields, ...vO(a.version) };
      }
      return { kind: 'table_put', row: a };
    }
    return { kind: 'emit_event', eventKind: k, target: e.target, ...(isO(e.payload) && { payload: p as JsonObject }) };
  },
  nD = (e: WireStoreEvent, f: Map<string, [number, number, number, number]>): void => {
    const d = e.kind === 'node.deleted';
    if (d || e.kind === 'node.put') {
      const [, , v, t] = eM(e);
      const r = f.get(t) ?? [0, 0, 0, 0];
      const x = e.seq;
      if (d || v < 0 || v >= r[3]) r[0] = x;
      r[3] = mx(r[3], v) + +(d && !!(r[2] = x));
      f.delete(t);
      f.set(t, r);
      if (f.size > 4096) {
        const oldest = f.keys().next().value;
        if (oldest !== U) f.delete(oldest);
      }
    }
  },
  mD = (
    rd: <Q extends TransportReadQuery>(s: string, q: Q, g: AbortSignal) => Promise<ReadResultFor<Q>>,
    cb: (e: InboundSyncEvent) => void,
    hY: (s: string) => SyncCursor['shouldHydrate'],
    onErr: (s: string, e: unknown) => void,
  ) => {
    const f = new Map<string, [number, number, number, number]>();
    let q: WireStoreEvent[] = [];
    let u = false;
    return {
      r(): void { u = false; q = []; f.clear(); },
      p(e: WireStoreEvent, g: AbortSignal): void {
        nD(e, f);
        q.push(e);
        if (u) return;
        u = true;
        queueMicrotask(async () => {
          for (; q.length && !g.aborted;) {
            const b = q.splice(0);
            const r = await Promise.allSettled(b.map((x) => wD(x, rd, g, f, hY(x.storeId))));
            for (let i = 0; i < b.length && !g.aborted; i++) {
              const x = b[i]!;
              const t = r[i]!;
              if (t.status !== 'fulfilled') {
                onErr(x.storeId, t.reason);
                return;
              }
              cb({
                kind: 'delta',
                storeId: x.storeId,
                txSeq: x.seq,
                lastSeq: x.seq,
                ops: t.value ? [t.value] : [],
                ...(x.clientOpId && { echoedOpIds: [x.clientOpId] }),
              });
            }
          }
          u &&= g.aborted;
        });
      },
    };
  },
  cO = (q: TransportCommitRequest, d: Record<string, unknown>): TransportCommitResult | null => {
    if (!isQ(d['head_seq'])) return N;
    const a: string[] = [];
    const v: Record<EntityKey, number> = {};
    const p: Record<string, (string | number)[]> = O.create(N);
    for (const op of q.ops) {
      const first = O.entries(op)[0];
      if (!first) continue;
      const [k, x] = first;
      if (k[5] === 'P' && isO(x) && isS(x['table']) && isP(x['pk'])) {
        (p[x['table']] ??= []).push(x['pk']);
      }
    }
    for (const raw of ar(d['nodes'])) {
      const n = aN(raw);
      if (n) {
        a.push(n.id);
        v[`node:${n.id}`] = n.version;
      }
    }
    for (const raw of ar(d['table_rows'])) {
      const n = isO(raw) && isS(raw['table'])
        ? aR(raw['table'], raw['row'], isP(raw['pk']) ? raw['pk'] : p[raw['table']]?.shift())
        : N;
      if (n && n.version != N) v[`row:${n.table}:${J(n.pk)}`] = n.version;
    }
    return {
      ok: true,
      headSeq: d['head_seq'],
      ...(a.length && { nodeIds: a }),
      ...(O.keys(v).length && { newVersions: v }),
      ...(!!d['deduped'] && { deduplicated: true }),
      ...(!!d['outcome_truncated'] && { outcomeTruncated: true }),
    };
  },
  cE = (
    q: TransportCommitRequest,
    s: number,
    d: Record<string, unknown>,
    m: string,
    n: number,
    oA?: (m?: string) => void,
  ): TransportCommitResult => {
    const fail = (k: CommitErrorKind | 'network' | 'auth_required' | 'unknown', x?: object): TransportCommitResult =>
      ({ ok: false, kind: k, message: m, sent: true, ...x });
    const c = isS(d['code']) ? { code: d['code'] } : U;
    if (s === 202) return fail('unknown', { pending: true });
    if (iA(s, m)) { oA?.(m); return fail('auth_required'); }
    if (s === 403) return fail(/veto/i.test(m) ? 'vetoed' : 'permission');
    if (s === 409) {
      const e = (d['server_record'] ?? N) as JsonValue;
      const b = aN(e);
      const tv = q.preconditions.find((pre) => 'TableVersion' in pre)?.TableVersion;
      const z = c?.code;
      if (z === 'E_IDEMPOTENCY_MISMATCH' || z === 'E_OP_UNKNOWN') {
        return fail(z[2] === 'O' ? 'unknown' : 'idempotency', c);
      }
      return fail('precondition', {
        code: z ?? 'E_CAS_CONFLICT',
        serverRecord: e,
        serverNode: b,
        serverRow: !b && tv && isP(tv.pk) ? aR(tv.table, e, tv.pk) : N,
        ...(isQ(d['seq']) && { seq: d['seq'] }),
        ...(isS(d['store_uid']) && { storeUid: d['store_uid'] }),
        ...(isQ(d['server_version']) && { serverVersion: d['server_version'] }),
      });
    }
    return s >= 400 && s < 500 && s !== 408 && s !== 426 && s !== 429
      ? fail('validation', c)
      : fail(s === 508 ? 'depth' : 'backend', { ...c, ...(n > 0 && { retryAfterMs: n }) });
  },
  cC = async (
    q: TransportCommitRequest,
    g: AbortSignal,
    z: boolean,
    run: () => Promise<readonly [number, boolean, unknown, number]>,
    oA?: (m?: string) => void,
  ): Promise<TransportCommitResult> => {
    const fail = (k: 'validation' | 'network', m: string = k, s = false): TransportCommitResult =>
      ({ ok: false, kind: k, message: m, sent: s });
    if (!isValidClientOpId(q.clientOpId)) return fail('validation');
    if (z || g.aborted) return fail('network');
    try {
      const [s, ok, r, ra] = await run();
      const d = isO(r) ? r : {};
      return (ok && cO(q, d)) || cE(q, s, d, str(d['error']) || '' + s, ra, oA);
    } catch (e) {
      return isO(e) && isN(e['status'])
        ? cE(
            q,
            e['status'],
            isO(e['body']) ? e['body'] : { ...(isS(e['code']) && { code: e['code'] }) },
            e instanceof Error ? e.message : '' + e['status'],
            isN(e['retryAfterMs']) ? e['retryAfterMs'] : 0,
            oA,
          )
        : fail('network', '' + ((e as Error)?.message || e), true);
    }
  };

export type DirectStoreAuth = { readonly kind: 'bearer'; readonly token: string } | { readonly kind: 'cookie' };
export interface StaticStoreConfigEntry { readonly id: string; readonly url: string; readonly label?: string; readonly proxied?: boolean; }
export interface StaticHostConfig { readonly stores: readonly StaticStoreConfigEntry[]; readonly activeStoreId?: string; readonly basePath?: string; }
export interface DirectStoreStreamHandle { readonly closed: boolean; readonly lastEventId: string; readonly done: Promise<unknown>; close(): void; }

export interface DirectStoreClientLike {
  readonly baseUrl: string;
  readonly hasToken: boolean;
  setAuth(auth?: DirectStoreAuth): void;
  clearCache(): void;
  clear(): void;
  hello(opts?: { readonly signal?: AbortSignal }): Promise<unknown>;
  authStatus?(opts?: { readonly signal?: AbortSignal; readonly path?: '/auth/status' | '/auth/me' }): Promise<Readonly<Record<string, unknown>>>;
  read(req: { readonly op: 'read'; readonly read: unknown }, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: { readonly result: unknown }; readonly headers: Headers }>;
  query(req: unknown, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: unknown; readonly headers: Headers }>;
  tableRevs(tables: readonly string[], opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: { readonly revs: Readonly<Record<string, number>> | null }; readonly headers: Headers }>;
  projection(id: string, params?: Readonly<Record<string, string>>, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly data: unknown; readonly headers: Headers }>;
  commit(req: { readonly preconditions?: readonly unknown[]; readonly ops: readonly unknown[]; readonly client_op_id?: string }, opts?: { readonly signal?: AbortSignal; readonly maxRetries?: number }): Promise<{ readonly data: unknown; readonly client_op_id: string; readonly headers: Headers }>;
  probeOp(clientOpId: string, opts?: { readonly signal?: AbortSignal }): Promise<Omit<OpProbeResult, 'outcome'> & { readonly outcome?: unknown }>;
  putBlob(data: BufferSource | Blob | string, opts?: { readonly signal?: AbortSignal; readonly sha256?: string; readonly contentType?: string }): Promise<unknown>;
  getBlob(sha256: string, opts?: { readonly signal?: AbortSignal }): Promise<{ readonly bytes: Uint8Array; readonly contentType: string; readonly etag: string | null }>;
  lease(action: 'acquire' | 'renew' | 'release', req: { readonly namespace: string; readonly key: string; readonly holder_boot_id: string; readonly ttl_ms?: number; readonly fencing_token?: number; readonly complete?: boolean }, opts?: { readonly signal?: AbortSignal }): Promise<unknown>;
  openEventStream(opts?: {
    readonly lastEventId?: string;
    readonly query?: { readonly since_seq?: number; readonly store_uid?: string; readonly schema_version?: number };
    readonly signal?: AbortSignal;
    readonly onOpen?: () => void;
    readonly onHello?: (payload: never) => void;
    readonly onEvent?: (event: never, lastEventId: string) => void;
    readonly onResync?: (reason: never, payload: never) => void;
    readonly onError?: (error: unknown, fatal: boolean) => void;
  }): DirectStoreStreamHandle;
}

export interface DirectStorePoolLike {
  register(storeId: string, opts?: { readonly baseUrl?: string; readonly auth?: DirectStoreAuth; readonly principal?: string }): DirectStoreClientLike;
  get(storeId: string): DirectStoreClientLike | undefined;
  ids(): string[];
  clearStore(storeId: string): boolean;
  clearAll(): void;
  dispose?(): void;
}

export interface DirectStoreTransportOptions {
  readonly pool: DirectStorePoolLike;
  readonly stores?: readonly StaticStoreConfigEntry[] | undefined;
  readonly activeStoreId?: string | undefined;
  readonly basePath?: string | undefined;
  readonly authForStore?: ((store: StaticStoreConfigEntry) => DirectStoreAuth | undefined) | undefined;
  readonly principal?: string | undefined;
  readonly onAuthRequired?: ((storeId: string) => void) | undefined;
  readonly onStoreSwitch?: ((storeId: string, prevStoreId: string | null) => void) | undefined;
  readonly onConnectionState?: ((state: ConnectionState, storeId: string) => void) | undefined;
  readonly signal?: AbortSignal | undefined;
}

export interface DirectStoreTransport extends SyncTransport {
  readonly mode: 'direct';
  readonly basePath: string;
  readonly pool: DirectStorePoolLike;
  readonly stores: readonly StaticStoreConfigEntry[];
  readonly activeStoreId: string | null;
  readonly activeClient: DirectStoreClientLike | undefined;
  switchStore(storeId: string, auth?: DirectStoreAuth): DirectStoreClientLike;
  connectMany(cursors: readonly SyncCursor[], onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void;
  client(storeId: string): DirectStoreClientLike;
  query(storeId: string, req: unknown, signal: AbortSignal): Promise<{ readonly data: unknown; readonly headers: Headers }>;
  tableRevs(storeId: string, tables: readonly string[], signal: AbortSignal): Promise<{ readonly data: { readonly revs: Readonly<Record<string, number>> | null }; readonly headers: Headers }>;
  projection(storeId: string, id: string, params?: Readonly<Record<string, string>>, signal?: AbortSignal): Promise<{ readonly data: unknown; readonly headers: Headers }>;
  putBlob(storeId: string, data: BufferSource | Blob | string, opts?: { readonly signal?: AbortSignal; readonly sha256?: string; readonly contentType?: string }): Promise<unknown>;
  getBlob(storeId: string, sha256: string, signal: AbortSignal): Promise<{ readonly bytes: Uint8Array; readonly contentType: string; readonly etag: string | null }>;
  lease(storeId: string, action: 'acquire' | 'renew' | 'release', req: { readonly namespace: string; readonly key: string; readonly holder_boot_id: string; readonly ttl_ms?: number; readonly fencing_token?: number; readonly complete?: boolean }, signal: AbortSignal): Promise<unknown>;
  hello(storeId: string, signal: AbortSignal): Promise<unknown>;
  authStatus(storeId: string, signal?: AbortSignal): Promise<Readonly<Record<string, unknown>>>;
  lastEventIdFor(storeId: string): string;
  close(): void;
}

const E = (m: string): never => { throw Error(m); };

export function createDirectStoreTransport(o: DirectStoreTransportOptions): DirectStoreTransport {
  const P = o.pool;
  const ST = o.stores ?? [];
  const L = new Map<string, string>();
  const M = new Map<string, Set<AbortController>>();
  let Z = false;
  for (const s of ST) {
    const a = o.authForStore?.(s);
    P.register(s.id, { baseUrl: s.url, ...(a && { auth: a }), ...(o.principal && { principal: o.principal }) });
  }
  const C = (id: string) => {
    if (Z) throw abErr();
    return P.get(id) ?? E(id);
  };
  let A0: string | null = (o.activeStoreId != N && C(o.activeStoreId), o.activeStoreId ?? ST[0]?.id ?? P.ids()[0] ?? N);

  const sg = (signal: AbortSignal) => ({ signal }),
    X = (id: string) => {
      const t = M.get(id);
      if (t) {
        M.delete(id);
        for (const a of t) a.abort();
      }
    },
    cs = (state: ConnectionState, id: string, cb?: (ev: InboundSyncEvent) => void) => {
      o.onConnectionState?.(state, id);
      cb?.({ kind: 'status', state });
    },
    handleAuth = (id: string, e: unknown, cb?: (ev: InboundSyncEvent) => void) =>
      isO(e) && iA(isQ(e['status']) ? e['status'] : 0, str(e['message']))
        ? (cs('auth_required', id, cb), o.onAuthRequired?.(id), true)
        : false,
    W = <T>(id: string, p: Promise<T>): Promise<T> => p.catch((e) => { handleAuth(id, e); throw e; }),
    hm = (p: Record<string, unknown>) => {
      const re = str(p['rev_epoch']).trim();
      return {
        ...(isQ(p['head_seq']) && { headSeq: p['head_seq'] }),
        ...(isQ(p['max_gap']) && { maxGap: p['max_gap'] }),
        ...(re && { revEpoch: re }),
      };
    },
    R = <Q extends TransportReadQuery>(id: string, q: Q, g: AbortSignal): Promise<ReadResultFor<Q>> =>
      W(id, C(id).read({ op: 'read', read: eR(q) }, sg(g)).then((r) => {
        const [sq, h] = pH((k) => r.headers.get(k));
        return dR(q, r.data.result, sq, h) as ReadResultFor<Q>;
      })),
    cM = (ls: readonly SyncCursor[], cb: (ev: InboundSyncEvent) => void, s0: AbortSignal) => {
      if (Z || s0.aborted || !ls.length) return;
      for (const cu of ls) {
        const id = cu.storeId;
        const c = P.get(id);
        if (!c) {
          cb({ kind: 'resync', storeId: id, reason: 'store_changed' });
          continue;
        }
        const ac = new AbortController();
        const g = AbortSignal.any([s0, ac.signal]);
        let n = cu.sinceSeq;
        const dm = mD(
          R,
          cb,
          () => cu.shouldHydrate,
          (sid, e) => (dm.r(), !g.aborted && !handleAuth(sid, e, cb) && cb({ kind: 'resync', storeId: sid, reason: 'gap_exceeded' })),
        );
        const t = M.get(id) ?? new Set<AbortController>();
        M.set(id, t.add(ac));
        onAb(g, () => (dm.r(), t.delete(ac)));
        void c.openEventStream({
          ...(L.has(id) && { lastEventId: L.get(id)! }),
          query: {
            since_seq: cu.sinceSeq,
            ...(cu.storeUid && { store_uid: cu.storeUid }),
            ...(cu.schemaVersion != null && { schema_version: cu.schemaVersion }),
          },
          signal: g,
          onHello: (h: Record<string, unknown>) =>
            !g.aborted && (
              cs('live', id, cb),
              cb({
                kind: 'hello',
                storeId: id,
                ...sH(h, N, 1),
                headSeq: qv(h['head_seq']),
                ...hm(h),
                ...(isS(h['boot_id']) && { bootId: h['boot_id'] }),
              })
            ),
          onEvent: (v: Record<string, unknown>, lid: string) => {
            const x = !g.aborted && isQ(v['seq']) ? v['seq'] : -1;
            if (x <= n) return;
            n = x;
            if (lid) L.set(id, lid);
            dm.p(
              {
                storeId: id,
                seq: x,
                kind: str(v['kind']),
                actor: str(v['actor']),
                target: str(v['target']),
                payload: v['payload'],
                createdAt: qv(v['created_at']),
                ...(isS(v['client_op_id']) && { clientOpId: v['client_op_id'] }),
              },
              g,
            );
          },
          onResync: (rs: string, p: Record<string, unknown>) =>
            !g.aborted && (
              L.delete(id),
              dm.r(),
              n = isQ(p['head_seq']) ? p['head_seq'] : -1,
              cb({
                kind: 'resync',
                storeId: id,
                reason: (/^(store|schema)_changed$|^cursor_ahead$/.test(rs) ? rs : 'gap_exceeded') as ResyncReason,
                ...sH(p),
                ...hm(p),
                ...(isQ(p['requested_since']) && { requestedSince: p['requested_since'] }),
              })
            ),
          onError: (e: unknown, ft: boolean) =>
            !g.aborted && (!ft || !handleAuth(id, e, cb)) && cs(ft ? 'offline' : 'reconnecting', id, cb),
        }).done;
      }
    },
    cl = () => {
      if (!Z) {
        Z = true;
        offAb(o.signal, cl);
        for (const id of M.keys()) X(id);
        (P.dispose ?? P.clearAll).call(P);
      }
    };
  if (o.signal?.aborted) cl();
  else onAb(o.signal, cl);

  return {
    mode: 'direct',
    basePath: (o.basePath ?? '').trim().replace(/\/+$/, ''),
    pool: P,
    stores: ST,
    get activeStoreId() { return A0; },
    get activeClient() { return A0 != N ? P.get(A0) : undefined; },
    lastEventIdFor: (id) => L.get(id) ?? '',
    client: C,
    switchStore(id, a) {
      const c = C(id);
      const p = A0;
      if (p && p !== id) X(p);
      if (a) c.setAuth(a);
      A0 = id;
      o.onStoreSwitch?.(id, p);
      return c;
    },
    connect: (c, f, s) => cM([c], f, s),
    connectMany: cM,
    read: R,
    commit: (req: TransportCommitRequest, g: AbortSignal): Promise<TransportCommitResult> =>
      cC(
        req,
        g,
        Z,
        () =>
          C(req.storeId)
            .commit({ client_op_id: req.clientOpId, preconditions: req.preconditions.map(eO), ops: req.ops.map(eO) }, sg(g))
            .then((r) => [202, true, r.data, 0] as const),
        () => handleAuth(req.storeId, { status: 401 }),
      ),
    probeOp: (id, op, g) => W(id, isValidClientOpId(op) ? C(id).probeOp(op, sg(g)) as Promise<OpProbeResult> : Promise.reject(Error())),
    query: (id, q, g) => W(id, C(id).query(q, sg(g))),
    tableRevs: (id, t, g) => W(id, C(id).tableRevs(t, sg(g))),
    projection: (id, pid, p, g) => W(id, C(id).projection(pid, p, g && sg(g))),
    putBlob: (id, d, opt) => W(id, C(id).putBlob(d, opt)),
    getBlob: (id, sh, g) => W(id, C(id).getBlob(sh, sg(g))),
    lease: (id, act, q, g) => W(id, C(id).lease(act, q, sg(g))),
    hello: (id, g) => C(id).hello(sg(g)),
    authStatus: (id, g) => {
      const c = C(id);
      if (!c.authStatus) return Promise.reject(Error('authStatus unsupported'));
      return W(id, c.authStatus(g ? sg(g) : undefined));
    },
    close: cl,
  };
}

export async function createAutoStoreTransport(o: {
  readonly pool?: DirectStorePoolLike | undefined;
  readonly config?: StaticHostConfig | null | undefined;
  readonly loadConfig?: (() => Promise<StaticHostConfig | null>) | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly authForStore?: DirectStoreTransportOptions['authForStore'];
  readonly principal?: string | undefined;
  readonly onAuthRequired?: ((storeId: string) => void) | undefined;
  readonly onStoreSwitch?: ((storeId: string, prevStoreId: string | null) => void) | undefined;
  readonly onConnectionState?: ((state: ConnectionState, storeId: string) => void) | undefined;
  readonly legacy?: StoreTransportOptions | undefined;
} = {}): Promise<
  | { readonly mode: 'direct'; readonly config: StaticHostConfig; readonly transport: DirectStoreTransport }
  | { readonly mode: 'legacy'; readonly config: null; readonly transport: StoreTransport }
> {
  const c = o.config !== undefined ? o.config : o.loadConfig ? await o.loadConfig() : N;
  return c?.stores.length && o.pool
    ? { mode: 'direct', config: c, transport: createDirectStoreTransport({ ...o, pool: o.pool, stores: c.stores, activeStoreId: c.activeStoreId, basePath: c.basePath }) }
    : { mode: 'legacy', config: N, transport: createStoreTransport(o.legacy) };
}
