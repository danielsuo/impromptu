// Pure domain-free record, query, merge-patch, and causal-outbox helpers for state.ts (ui/SPEC.md §4.3-§4.4).

import type {
  CommitOp, EdgeRecord, EntityKey, Handle, JsonObject, JsonValue,
  NodeRecord, OutboxEntry, PendingStatus, Precondition, SqlScalar, TableRowRecord,
} from './idb.js';

type Entity = NodeRecord | TableRowRecord;
export type OpBag = {
  id?: string; tags?: readonly string[]; body?: JsonObject; patch?: JsonObject;
  src?: string; dst?: Handle; kind?: string; edgeKind?: string; table?: string; pk?: SqlScalar;
  values?: Readonly<Record<string, SqlScalar>>; fields?: Readonly<Record<string, SqlScalar>>; expected?: number;
};
type QFilter = { readonly op: string; readonly col: string; readonly val?: SqlScalar; readonly vals?: readonly SqlScalar[] };
type QSpec = {
  readonly kind: 'nodes' | 'table'; readonly owner?: string; readonly tags?: readonly string[];
  readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[];
  readonly table?: string; readonly filters?: readonly QFilter[]; readonly orderBy?: unknown; readonly limit?: number;
};

let lMs = 0, lSq = 0;
const U = undefined, N = null, O = Object, K = O.keys, H = O.hasOwn, A = Array.isArray, SC = structuredClone, mx = Math.max,
  RK: Record<PendingStatus, number> = { acked: 0, queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 },
  CM: Record<string, number> = { lt: 1, eq: 2, lte: 3, gt: 4, ne: 5, gte: 6 },
  BU = 'blob.upload',
  isS = (v: unknown): v is string => typeof v === 'string',
  isO = (v: unknown): v is Record<string, JsonValue> => !!v && typeof v === 'object' && !A(v),
  fOf = (v?: Entity) => ((v as NodeRecord)?.body ?? (v as TableRowRecord)?.fields) as JsonObject | undefined,
  kOf = (p: OpBag): EntityKey | undefined => p.table != N ? `row:${p.table}:${JSON.stringify(p.pk)}` : p.id ? `node:${p.id}` : U,
  sOf = (k?: string) => k?.[0] === 'n' ? '*' : k?.[0] === 'r' ? k.slice(4, k.indexOf(':', 4)) : '',
  oOf = (op: object): [string, OpBag, EntityKey | undefined, JsonObject | undefined] => {
    let t = K(op)[0]!, p = (op as Record<string, OpBag>)[t]!;
    return [t, p, kOf(p), (p.patch ?? p.fields) as JsonObject | undefined];
  },
  eq = (a: unknown, b: unknown): boolean => {
    if (O.is(a, b)) return !0;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || A(a) !== A(b)) return !1;
    let ka = K(a);
    return ka.length === K(b).length && ka.every((k) => H(b, k) && eq((a as JsonObject)[k], (b as JsonObject)[k]));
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
  normalizeTags = (tags: readonly string[]): string[] => {
    let out = new Set<string>();
    for (let r of tags) {
      let s = r.toLowerCase().replace(/-?\s+-?/g, '-').replace(/^-+|-+$/g, '');
      if (s.length <= 128 && !s.includes('://') && /^[\w./-]+(::?[\w./-]+)*$/.test(s)) out.add(s);
    }
    return [...out].sort();
  },
  step = (cur: Entity | undefined, tg: string, p: OpBag, updated_at: number, version = cur?.version ?? 0): Entity | undefined => {
    if (/delete/i.test(tg)) return;
    let tags = p.tags && normalizeTags(p.tags), n = cur as NodeRecord | undefined, row = p.values ?? p.fields;
    return p.body ? { id: p.id!, tags: tags ?? n?.tags ?? [], owner: n?.owner ?? '', body: p.body, version, updated_at }
      : row ? (p.values || cur) && { table: p.table!, pk: p.pk as string | number, fields: { ...(p.fields && fOf(cur)), ...row } as Record<string, SqlScalar>, version }
      : p.patch ? n && { ...n, body: mp(n.body, p.patch) as JsonObject, version, updated_at }
      : n && tags ? { ...n, tags: tg === 'set_tags' ? tags : tg === 'AddTags' ? normalizeTags([...n.tags, ...tags]) : n.tags.filter((t) => !tags.includes(t)), version, updated_at } : U;
  },
  stepAt = (c: Entity | undefined, tg: string, p: OpBag, at: number) => step(c, tg, p, mx((c as NodeRecord)?.updated_at ?? 0, at)),
  pad = (n: number, w: number) => n.toString(16).padStart(w, '0'),
  mintUuidV7 = (ms = Date.now()): string => {
    let t = mx(0, Math.trunc(ms)), r = crypto.randomUUID();
    if (t > lMs) { lMs = t; lSq = parseInt(r.slice(15, 18), 16); }
    else if (!(lSq = (lSq + 1) & 0xfff)) lMs++;
    let h = pad(lMs, 12);
    return `${h.slice(0, 8)}-${h.slice(8)}-7${pad(lSq, 3)}${r.slice(18)}`;
  },
  sqlLike = (t: string, p: string): boolean => {
    let i = 0, j = 0, s = -1, m = 0;
    while (i < t.length) {
      if (p[j] === '%') { s = j++; m = i; }
      else if (p[j] === '\\' ? t[i] === p[++j] : p[j] === '_' || t[i] === p[j]) { i++; j++; }
      else if (s < 0) return !1;
      else { j = s + 1; i = ++m; }
    }
    while (p[j] === '%') j++;
    return j === p.length;
  },
  tOk = (s: QSpec, ts: readonly string[]) =>
    (!s.tags || s.tags.every((t) => ts.includes(t))) && (!s.anyTags?.length || s.anyTags.some((t) => ts.includes(t))) && !s.excludeTags?.some((t) => ts.includes(t)),
  ek = (e: EdgeRecord) => `${e.src}\0${e.kind}\0${e.dst}`,
  rmE = (m: Map<string, EdgeRecord>, s: string, d?: Handle, kd?: string, onRm?: (s: string, d: Handle) => void) => {
    for (let [k, e] of m) if (d ? e.src === s && e.dst === d && (kd == N || e.kind === kd) : e.src === s || e.dst === 'node:' + s) {
      m.delete(k); onRm?.(e.src, e.dst);
    }
  };

export const stateOps = {
  RK, BU, isO, isS, eq, ek, rmE, fOf, kOf, sOf, oOf, mkPut, vPre, mp, step, stepAt, tOk, mintUuidV7, normalizeTags, sqlLike,
  okId: (id: string) => /^(?!\.\.?$)[\w.:-]{1,128}$/.test(id),
  badB: (bs?: readonly string[]) => bs?.some((b) => !isS(b) || !b),
  buB: (e?: OutboxEntry | null) => e?.action?.kind === BU ? e.blobRefs : U,
  mkUrl: () => globalThis.location ? {
    read: (k: string) => new URL(location.href).searchParams.get(k),
    write(k: string, v: string | null) { let u = new URL(location.href); v == N ? u.searchParams.delete(k) : u.searchParams.set(k, v); history.replaceState(history.state, '', u); },
  } : N,
  counts(sl: readonly { e: OutboxEntry }[]) {
    let pendingCount = 0, visiblePendingCount = 0, failedCount = 0, conflictCount = 0, unknownCount = 0;
    for (let { e } of sl) {
      let r = RK[e.status];
      r > 4 ? conflictCount++ : r > 3 ? unknownCount++ : r > 2 ? failedCount++ : r && (pendingCount++, e.quiet || visiblePendingCount++);
    }
    return { pendingCount, visiblePendingCount, failedCount, conflictCount, unknownCount };
  },
  evict(
    cap: number, sl: readonly { e: OutboxEntry }[], en: Map<EntityKey, Entity>,
    sn: Map<EntityKey, Entity>, dSq: Map<EntityKey, number>,
    cs: Iterable<{ g: string }>, qs: Iterable<{ it: Entity[] }>,
  ) {
    let pin = new Set<string | undefined>();
    for (let s of sl) for (let op of s.e.ops) pin.add(oOf(op)[2]);
    for (let k of sn.keys()) if (!pin.has(k)) sn.delete(k);
    for (let k of dSq.keys()) if (dSq.size > cap) dSq.delete(k); else break;
    if (en.size <= cap) return;
    for (let c of cs) pin.add(c.g);
    for (let q of qs) for (let i of q.it) pin.add(kOf(i as OpBag));
    for (let k of en.keys()) if (en.size > cap && !pin.has(k)) en.delete(k);
  },
  rsyReqs<R>(qL: readonly { sp: QSpec; sc: string }[], cs: Iterable<{ g: string }>): R[] {
    let seen = new Set<string>(), reqs: unknown[] = [];
    for (let { sp, sc } of qL) {
      if (sp.limit == N && (sp.kind === 'nodes' ? !sp.tags?.length && !sp.anyTags?.length && !sp.excludeTags?.length && sp.owner == N : !sp.filters?.length)) seen.add(sc);
      reqs.push(sp);
    }
    for (let { g: gr } of cs) {
      if (gr[0] === 'n' && seen.has('*')) continue;
      let k = gr[0] === 'r' ? sOf(gr) : gr;
      if (!seen.has(k) && seen.add(k)) {
        if (gr[0] === 'e') for (let dir of ['out', 'in'] as const) reqs.push({ kind: 'edges', nodeId: k.slice(2), dir });
        else reqs.push(gr[0] === 'n' ? { kind: 'node', id: k.slice(5) } : { kind: 'table', table: k });
      }
    }
    return reqs as R[];
  },
  edges(
    id: string, dir: 'out' | 'in', kind: string | undefined, ed: Map<string, EdgeRecord>,
    ovl: (fn: (at: number, tg: string, p: OpBag) => void) => void,
  ): EdgeRecord[] {
    let dst = /^(human|agent|role|node):/.test(id) ? id : 'node:' + id,
      m = new Map<string, EdgeRecord>(),
      add = (e: EdgeRecord) => (dir === 'in' ? e.dst === dst : e.src === id) && (kind == N || e.kind === kind) && m.set(ek(e), e);
    ed.forEach(add);
    ovl((at, tg, p) => tg === 'PutEdge' ? add({ src: p.src!, dst: p.dst!, kind: p.kind ?? '', created_at: at })
      : tg === 'DeleteEdge' ? rmE(m, p.src!, p.dst, p.kind) : tg === 'DeleteNode' && rmE(m, p.id!));
    return [...m.keys()].sort().map((k) => m.get(k)!);
  },
  mkQ(sp: QSpec) {
    let isN = sp.kind === 'nodes', no = sp.orderBy as { field: string; dir: string } | undefined,
      nf = (isN && no?.field) || 'updated_at', nd = ((isN && no?.dir) || (nf === 'id' && 'asc')) === 'asc' ? 1 : -1,
      flt = isN ? [] : sp.filters ?? [], tO = isN ? [] : (sp.orderBy as readonly { col: string; dir: string }[] | undefined) ?? [],
      ord: Array<[string, number]> = isN ? [[nf, nd], ['id', nd]] : [...tO.map((o): [string, number] => [o.col, o.dir === 'asc' ? 1 : -1]), ['', 1]],
      sK = (v: Entity, f: string): SqlScalar => {
        let r = !f ? (v as TableRowRecord).pk : isN && !f.startsWith('body.') ? (v as OpBag)[f as 'id'] : fOf(v)![isN ? f.slice(5) : f];
        return typeof r === 'object' ? N : (r as SqlScalar) ?? N;
      };
    return {
      sc: isN ? '*' : sp.table!,
      wt: flt.length ? new Set([...flt, ...tO].map((x) => x.col)) : U,
      run<T extends Entity>(vs: Iterable<Entity>): T[] {
        let all: T[] = [];
        for (let v of vs) {
          let row = fOf(v)!;
          if (isN ? (sp.owner == N || (v as NodeRecord).owner === sp.owner) && tOk(sp, (v as NodeRecord).tags)
            : flt.every((f) => {
              let fv = (row[f.col] as SqlScalar) ?? N, op = f.op;
              return 'vals' in f ? fv !== N && f.vals!.includes(fv) : !('val' in f) ? (fv === N) === (op === 'is_null')
                : op === 'like' ? isS(fv) && isS(f.val) && sqlLike(fv, f.val)
                : fv === N || f.val === N ? op === 'ne' && fv !== f.val : !!(CM[op]! & (1 << (cmp(fv, f.val!) + 1)));
            })) all.push(v as T);
        }
        return all.sort((a, b) => { for (let [f, d] of ord) { let c = cmp(sK(a, f), sK(b, f)); if (c) return c * d; } return 0; });
      },
    };
  },
  prep(src: readonly CommitOp[], aPre: boolean, exp: readonly Precondition[] | undefined, en: Map<EntityKey, Entity>, sn: Map<EntityKey, Entity>, getC: (k: EntityKey) => Entity | undefined, now: () => number) {
    let ops: CommitOp[] = [], base: Record<EntityKey, JsonObject> = {}, pre = exp ? SC([...exp]) : [], seen = new Set<EntityKey>();
    for (let ro of src) {
      let op = SC(ro), [tg, p, k, pt] = oOf(op);
      if (tg === 'PutNode' && !p.id) { p.id = mintUuidV7(now()); op = mkPut(p, p.body, p.tags); k = `node:${p.id}`; }
      ops.push(op); if (!k) continue;
      let cur = getC(k);
      if (pt) { if (cur) sn.set(k, cur); base[k] = pick(fOf(cur), pt, { ...base[k] }); }
      else if (p.tags && !p.body) base[k] = { ...base[k], __tags: (cur as NodeRecord)?.tags ?? [] };
      if (aPre && !seen.has(k) && seen.add(k)) pre.push(vPre(p, en.get(k)?.version ?? 0));
    }
    return { ops, base, pre };
  },
  keepIds: (ops: readonly CommitOp[], old: readonly CommitOp[]) => ops.map((o, i) => {
    let eo = old[i];
    return 'PutNode' in o && !o.PutNode.id && eo && 'PutNode' in eo && eo.PutNode.id ? mkPut(eo.PutNode, o.PutNode.body, o.PutNode.tags) : o;
  }),
  fold(pe: OutboxEntry, op: CommitOp, base: Record<EntityKey, JsonObject>): OutboxEntry | undefined {
    let [tg, , k, pt] = oOf(op), [ptg, pp, , pp2] = oOf(pe.ops[0]!), iP = pp.body || pp.values, pb = pe.baseSnapshot[k!],
      fd = pt && (iP || ptg === tg) && mp((pp.body ?? pp.values ?? pp2)!, pt, !pp.body);
    if (!isO(fd)) return;
    let kb = iP ? pb : { ...base[k!], ...pb };
    if (!iP && pp2) for (let f of K(pp2)) if (!pb || !H(pb, f)) delete (kb as Record<string, JsonValue>)[f];
    return { ...pe, baseSnapshot: { ...pe.baseSnapshot, ...(kb && { [k!]: kb }) }, ops: [iP ? mkPut(pp, fd, pp.tags) : ({ [ptg]: { ...pp, [pp.patch ? 'patch' : 'fields']: fd } } as unknown as CommitOp)] };
  },
  canAnn(pe: OutboxEntry, ops: readonly CommitOp[], has: (k: EntityKey) => boolean, hasDep: (id: string) => boolean) {
    if (pe.action || pe.ops.length !== 1 || ops.length !== 1) return !1;
    let [tg, , k] = oOf(ops[0]!), [, pp, pk] = oOf(pe.ops[0]!);
    return !!(k && k === pk && (pp.body || pp.values) && tg.includes('Delete') && !has(k) && pe.preconditions.every((c) => !oOf(c)[1].expected) && !hasDep(pe.clientOpId));
  },
  planDrop<S extends { e: OutboxEntry }>(sl: S[], root: string, can: (id: string) => string, ok: (s: S) => boolean) {
    let drop = new Set([root]), deps: string[] = [], dOn = (o: S, id: string) => o.e.dependsOn.some((d) => can(d) === id);
    for (let c = !0; c;) { c = !1; for (let o of sl) if (!drop.has(o.e.clientOpId) && o.e.dependsOn.some((d) => drop.has(can(d)))) { drop.add(o.e.clientOpId); deps.push(o.e.clientOpId); c = !0; } }
    let busy = sl.some((o) => drop.has(o.e.clientOpId) && !ok(o));
    for (let o of sl) { let id = o.e.clientOpId; if (!drop.has(id) && ok(o) && o.e.action?.kind === BU && sl.some((x) => drop.has(x.e.clientOpId) && dOn(x, id)) && !sl.some((x) => !drop.has(x.e.clientOpId) && dOn(x, id))) drop.add(id); }
    return { drop, deps, busy };
  },
  rej(r: { status: string; code?: string; error?: string; outcome?: JsonValue }): [string, OutboxEntry['conflict'] | undefined] {
    let oc = isO(r.outcome) ? r.outcome : U, m = r.error ?? r.status, cas = (r.code ?? oc?.code) === 'E_CAS_CONFLICT' || m.includes('E_CAS_CONFLICT');
    return [m, cas ? { serverVersion: typeof oc?.server_version === 'number' ? oc.server_version : 0, serverFields: isO(oc?.server_record) ? oc.server_record : {}, reason: m } : U];
  },
  async cas(
    e: OutboxEntry, pre: readonly Precondition[], rb: number,
    res: { message: string; serverVersion?: number; serverNode?: NodeRecord | null; serverRow?: TableRowRecord | null },
    en: Map<EntityKey, Entity>, put: (r: Entity) => void, delE: (k: EntityKey) => void,
    fetchN: (id: string) => Promise<{ node: NodeRecord | null } | undefined>, alive: () => boolean,
  ): Promise<{ ack?: 1; pre?: Precondition[]; cf?: NonNullable<OutboxEntry['conflict']> } | undefined> {
    let { serverNode: sN, serverRow: sR } = res, nPre: Precondition[] = [], canR = e.door !== 'one-way' && !e.action,
      conv = canR && !!e.ops.length, sv = res.serverVersion ?? 0, sf: JsonObject | null = N, reason = res.message || 'conflict', reb = !1;
    if (sN) put(sN); if (sR) put(sR);
    for (let op of e.ops) {
      let [tg, p, k, pt] = oOf(op), tL = !pt && !p.body && p.tags, p0 = pre.length === 1 ? oOf(pre[0]!) : U,
        del = !!k && e.ops.length === 1 && (k[0] === 'n' ? sN : sR) === N && (res.serverVersion === 0 || (p0?.[0].endsWith('Version') && p0[2] === k));
      if (k?.[0] === 'n' && !del && sN?.id !== p.id) {
        let r = await fetchN(p.id!); if (!alive()) return;
        if (r) r.node && !r.node.deleted ? put(r.node) : (del = !0);
      }
      if (del) delE(k!);
      let rec = k && !del ? en.get(k) : U, sb = fOf(rec), bs = k ? e.baseSnapshot[k] : U, st = (rec as NodeRecord)?.tags,
        stR = k?.[0] === 'r' && sR === U && (res.serverVersion ?? 0) > (rec?.version ?? 0);
      sv = stR ? res.serverVersion! : (rec?.version ?? (del ? 0 : sv));
      let ok = canR && !stR && !!sb && (pt
        ? K(pt).every((f) => eq(sb[f], p.patch && pt[f] === N ? U : mp(sb[f]!, pt[f]!)) || ((conv = !1), eq(bs?.[f], sb[f])))
        : tL ? normalizeTags(tL).every((z) => (tg === 'AddTags') === st.includes(z) || ((conv = !1), !!(bs?.__tags as string[])?.includes(z) === st.includes(z)))
        : e.mergePolicy === 'additive' && !!p.body && eq(sb, p.body));
      if (!ok) { sf = !sb ? (p.body || p.values ? {} : ((reason = 'deleted'), { __deleted: !0 })) : pt ? pick(sb, pt) : tL ? { tags: st } : sb; break; }
    }
    if (!alive()) return;
    if (!sf && conv) return { ack: 1 };
    if (!sf && canR && rb < 2) for (let c of pre) {
      let [ct, cb, ck] = oOf(c), v = ck && ct.endsWith('Version') ? en.get(ck)?.version ?? cb.expected! : -1;
      if (v < 0) { reb = !1; break; }
      if (v !== cb.expected) reb = !0;
      nPre.push(vPre(cb, v));
    }
    return reb ? { pre: nPre } : { cf: { serverVersion: sv, serverFields: sf ?? fOf(sN ?? sR ?? U) ?? {}, reason } };
  },
};
