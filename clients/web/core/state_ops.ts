// Pure domain-free record, query, merge-patch, and causal-outbox helpers for state.ts (clients/web/SPEC.md).

import {
  type CommitOp, type EdgeRecord, type EntityKey, type Handle, type JsonObject, type JsonValue,
  type NodeRecord, type OutboxEntry, type PendingStatus, type Precondition, type SqlScalar, type TableRowRecord,
  utf8ByteLength as u8,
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
  readonly anyTags?: readonly string[]; readonly excludeTags?: readonly string[]; readonly omitBody?: readonly string[];
  readonly table?: string; readonly filters?: readonly QFilter[]; readonly orderBy?: unknown; readonly limit?: number;
};
export const MAX_L1_CACHE_BYTES = 16777216;
export const DEFAULT_ATTEMPT_TIMEOUT_MS = 10000;
export type CommitBadgeState = 'pending' | 'queued' | 'review';
export type CommitBadgeTone = 'neutral' | 'warn' | 'danger';
export interface CommitBadgeContext {
  readonly offline?: boolean | undefined; readonly attempts?: number | undefined; readonly needsProbe?: boolean | undefined;
}
export interface CommitBadge {
  readonly state: CommitBadgeState;
  readonly label: 'Pending' | 'Queued' | 'Needs review';
  readonly tone: CommitBadgeTone;
}
/** Maps an outbox status + live/retry context to its immediate (0 ms) Pending / Queued / Needs review badge. */
export const resolveCommitBadge = (s: PendingStatus | null | undefined, c?: CommitBadgeContext): CommitBadge | null =>
  !s || s === 'acked' ? null
    : s === 'failed' ? { state: 'review', label: 'Needs review', tone: 'danger' }
    : s === 'conflict' || s === 'unknown' ? { state: 'review', label: 'Needs review', tone: 'warn' }
    : s === 'queued' && (c?.offline || (c?.attempts ?? 0) > 0 || c?.needsProbe) ? { state: 'queued', label: 'Queued', tone: 'neutral' }
    : { state: 'pending', label: 'Pending', tone: 'neutral' };
/** Collects attention or retry-parked outbox op IDs and their transitive `queued` dependents. */
export const collectParkedOpIds = (l: readonly OutboxEntry[]): ReadonlySet<string> => {
  let p = new Set<string>();
  for (let t of l) {
    let k = RK[t.status];
    if (k > 2 || (k === 1 && (t.attempts || t.needsProbe))) p.add(t.clientOpId);
  }
  if (p.size) for (let g = 1; g;) {
    g = 0;
    for (let t of l) if (RK[t.status] === 1 && !p.has(t.clientOpId) && t.dependsOn?.some((d) => p.has(d))) p.add(t.clientOpId), g = 1;
  }
  return p;
};
/** Runs `fn` synchronously with a bounded per-attempt `AbortSignal` and `setTimeout` race (sim-clock safe). */
export const runTimed = <T>(g: AbortSignal, ms: number, fn: (s: AbortSignal) => Promise<T>): Promise<T> =>
  !(ms > 0 && Number.isFinite(ms)) ? fn(g) : new Promise<T>((ok, no) => {
    let a = new AbortController(),
      end = () => { clearTimeout(tm); g.removeEventListener?.('abort', ab); },
      ab = () => { let e = g.reason ?? Object.assign(new Error('Aborted'), { name: 'AbortError' }); clearTimeout(tm); a.abort(e); no(e); },
      tm = setTimeout(() => { let e = Object.assign(new Error('Request timed out'), { name: 'TimeoutError' }); end(); a.abort(e); no(e); }, ms);
    if (g.aborted) return ab();
    g.addEventListener?.('abort', ab, { once: !0 });
    try { Promise.resolve(fn(a.signal)).then((v) => (end(), ok(v)), (e) => (end(), no(e))); }
    catch (e) { end(); no(e); }
  });
export interface StateIndex {
  readonly map: Map<EntityKey, Entity>;
  readonly byTag: Map<string, Set<NodeRecord>>;
  readonly byTable: Map<string, Set<TableRowRecord>>;
  readonly bytes: number;
  put(k: EntityKey, v?: Entity): void;
  touch(k: EntityKey): void;
  clear(): void;
}

let lMs = 0, lSq = 0;
const U = undefined, N = null, K = Object.keys, H = Object.hasOwn, A = Array.isArray,
  RK: Record<PendingStatus, number> = { acked: 0, queued: 1, inflight: 2, failed: 3, unknown: 4, conflict: 5 },
  CM: Record<string, number> = { lt: 1, eq: 2, lte: 3, gt: 4, ne: 5, gte: 6 },
  TC = new Map<string, string>(),
  isS = (e: unknown): e is string => typeof e === 'string',
  isO = (e: unknown): e is Record<string, JsonValue> => !!e && typeof e === 'object' && !A(e),
  clV = (e: JsonValue): JsonValue => e && typeof e === 'object' ? A(e) ? e.map(clV) : clO(e as JsonObject) : e,
  clO = (r: JsonObject): JsonObject => { let e: Record<string, JsonValue> = { ...r }; for (let n in e) { let t = e[n]!; if (t && typeof t === 'object') { if (n === '__proto__') return structuredClone(r); e[n] = clV(t); } } return e; },
  fOf = (e?: Entity) => ((e as NodeRecord)?.body ?? (e as TableRowRecord)?.fields) as JsonObject | undefined,
  kOf = (e: OpBag): EntityKey | undefined => e.table != N ? `row:${e.table}:${JSON.stringify(e.pk)}` : e.id ? `node:${e.id}` : U,
  sOf = (e?: string) => e?.[0] === 'n' ? '*' : e?.[0] === 'r' ? e.slice(4, e.indexOf(':', 4)) : '',
  oOf = (n: object): [string, OpBag, EntityKey | undefined, JsonObject | undefined] => {
    let t = K(n)[0]!, e = (n as Record<string, OpBag>)[t]!;
    return [t, e, kOf(e), (e.patch ?? e.fields) as JsonObject | undefined];
  },
  eq = (t: unknown, e: unknown): boolean => {
    if (Object.is(t, e)) return !0;
    if (!t || !e || typeof t !== 'object' || typeof e !== 'object') return !1;
    if (A(t) || A(e)) return A(t) && A(e) && t.length === e.length && t.every((t, n) => eq(t, e[n]));
    let n = K(t);
    return n.length === K(e).length && n.every((n) => H(e, n) && eq((t as JsonObject)[n], (e as JsonObject)[n]));
  },
  mkPut = (e: OpBag, t: unknown, n?: readonly string[]): CommitOp => e.table != N
    ? { TablePut: { table: e.table, pk: e.pk!, values: t as Record<string, SqlScalar> } }
    : { PutNode: { id: e.id!, ...(n?.length && { tags: n }), body: t as JsonObject } },
  vPre = (e: OpBag, expected: number): Precondition => e.table != N
    ? { TableVersion: { table: e.table, pk: e.pk!, expected } }
    : { NodeVersion: { id: e.id!, expected } },
  pick = (t: JsonObject | undefined, r: JsonObject, n: Record<string, JsonValue> = {}): Record<string, JsonValue> => {
    if (t) for (let e of K(r)) if (H(t, e)) n[e] = t[e]!;
    return n;
  },
  // RFC 7396 JSON Merge Patch; `cp` retains null tombstones and refuses scalar->object folds.
  mp = (e: JsonValue, r: JsonValue, s?: boolean): JsonValue | undefined => {
    if (!isO(r)) return r;
    let t: Record<string, JsonValue> = isO(e) ? { ...e } : {};
    for (let e of K(r)) {
      let n = r[e]!;
      if (!s && n === N) delete t[e];
      else if (!isO(n)) t[e] = n;
      else if (s && !isO(t[e])) { if (H(t, e)) return; t[e] = n; }
      else { let r = mp(t[e]!, n, s); if (!r) return; t[e] = r; }
    }
    return t;
  },
  tOrd = (e: SqlScalar) => e === N ? 0 : ' bns'.indexOf((typeof e)[0]!),
  cmp = (e: SqlScalar, t: SqlScalar) => tOrd(e) - tOrd(t) || +(e! > t!) - +(e! < t!),
  normalizeTags = (e: readonly string[]): string[] => {
    let t: string[] = [], r = '', s = 0;
    for (let n of e) {
      let e = TC.get(n);
      if (e === U) {
        let t = n.toLowerCase().replace(/-?\s+-?/g, '-').replace(/^-+|-+$/g, '');
        e = t.length <= 128 && !t.includes('://') && /^[\w./-]+(::?[\w./-]+)*$/.test(t) ? t : '';
        if (TC.size < 4096) TC.set(n, e);
      }
      if (e) { if (e <= r) s = 1; t.push(r = e); }
    }
    return s ? [...new Set(t)].sort() : t;
  },
  step = (r: Entity | undefined, s: string, e: OpBag, updated_at: number, version = r?.version ?? 0): Entity | undefined => {
    if (/delete/i.test(s)) return;
    let n = e.tags && normalizeTags(e.tags), t = r as NodeRecord | undefined, a = e.values ?? e.fields;
    return e.body ? { id: e.id!, tags: n ?? t?.tags ?? [], owner: t?.owner ?? '', body: e.body, version, updated_at }
      : a ? (e.values || r) && { table: e.table!, pk: e.pk as string | number, fields: { ...(e.fields && fOf(r)), ...a } as Record<string, SqlScalar>, version }
      : e.patch ? t && { ...t, body: mp(t.body, e.patch) as JsonObject, version, updated_at }
      : t && n ? { ...t, tags: s === 'set_tags' ? n : s === 'AddTags' ? normalizeTags([...t.tags, ...n]) : t.tags.filter((e) => !n.includes(e)), version, updated_at } : U;
  },
  stepAt = (e: Entity | undefined, t: string, n: OpBag, r: number) => step(e, t, n, Math.max((e as NodeRecord)?.updated_at ?? 0, r)),
  mintUuidV7 = (r = Date.now()): string => {
    const e = Math.max(0, Math.trunc(r));
    const b = crypto.getRandomValues(new Uint16Array(5));
    const p = (x: number, k = 4) => x.toString(16).padStart(k, '0');
    if (e > lMs) { lMs = e; lSq = b[0]! & 0xfff; }
    else if (!(lSq = (lSq + 1) & 0xfff)) lMs++;
    const n = p(lMs, 12);
    return `${n.slice(0, 8)}-${n.slice(8)}-7${p(lSq, 3)}-${p((b[1]! & 0x3fff) | 0x8000)}-${p(b[2]!)}${p(b[3]!)}${p(b[4]!)}`;
  },
  sqlLike = (s: string, t: string): boolean => {
    let n = 0, e = 0, r = -1, a = 0;
    while (n < s.length) {
      if (t[e] === '%') { r = e++; a = n; }
      else if (t[e] === '\\' ? s[n] === t[++e] : t[e] === '_' || s[n] === t[e]) { n++; e++; }
      else if (r < 0) return !1;
      else { e = r + 1; n = ++a; }
    }
    while (t[e] === '%') e++;
    return e === t.length;
  },
  tOk = (e: QSpec, t: readonly string[]) =>
    (!e.tags || e.tags.every((e) => t.includes(e))) && (!e.anyTags?.length || e.anyTags.some((e) => t.includes(e))) && !e.excludeTags?.some((e) => t.includes(e)),
  ek = (e: EdgeRecord) => `${e.src}\0${e.kind}\0${e.dst}`,
  rmE = (n: Map<string, EdgeRecord>, t: string, r?: Handle, s?: string, o?: (s: string, d: Handle) => void) => {
    for (let [a, e] of n) if (r ? e.src === t && e.dst === r && (s == N || e.kind === s) : e.src === t || e.dst === 'node:' + t) {
      n.delete(a); o?.(e.src, e.dst);
    }
  };

export const stateOps = {
  RK, isO, isS, eq, ek, rmE, fOf, kOf, sOf, oOf, mkPut, vPre, mp, step, stepAt, tOk, mintUuidV7, normalizeTags, sqlLike,
  clE: (e: Entity): Entity => 'body' in e ? { ...e, tags: normalizeTags(e.tags), body: clO(e.body) } : { ...e, fields: { ...e.fields } },
  keepOmit(p: Entity | undefined, n: Entity, ps: readonly string[]): Entity {
    if (!p || !('body' in p) || !('body' in n) || p.version !== n.version) return n;
    let b: Record<string, JsonValue> | undefined;
    for (let x of ps) {
      let ks = x.split('.'), l = ks.length - 1, s: unknown = p.body, d: unknown = b ?? n.body, i = 0;
      if (ks.some((k) => !k || k === '__proto__')) continue;
      for (; i < l && isO(s) && H(s, ks[i]!) && isO(d) && H(d, ks[i]!); i++) { s = s[ks[i]!]; d = d[ks[i]!]; }
      let k = ks[l]!;
      if (i < l || !isO(s) || !H(s, k) || !isO(d) || H(d, k)) continue;
      if (!b) { b = clO(n.body) as Record<string, JsonValue>; d = b; for (i = 0; i < l; i++) d = (d as Record<string, JsonValue>)[ks[i]!]; }
      (d as Record<string, JsonValue>)[k] = clV(s[k]!);
    }
    return b ? { ...n, body: b } : n;
  },
  mkIdx(): StateIndex {
    let e = new Map<EntityKey, Entity>(), t = new Map<string, Set<NodeRecord>>(), n = new Map<string, Set<TableRowRecord>>(),
      o = new Map<EntityKey, number>(), l = 0,
      jB = (v: unknown): number => {
        if (isS(v)) return u8(v) + 2;
        if (typeof v !== 'object' || !v) return 8;
        if (A(v)) { let n = 2; for (let i = 0; i < v.length; i++) n += 1 + jB(v[i]); return n; }
        let n = 2;
        for (let k in v) { let x = (v as JsonObject)[k]; if (x !== U) n += u8(k) + 4 + jB(x); }
        return n;
      },
      eB = (e: Entity): number => {
        if ('body' in e) { let n = 64 + u8(e.id) + jB(e.body); for (let g of e.tags) n += u8(g) + 3; return n; }
        return 48 + u8(e.table) + jB(e.pk) + jB(e.fields);
      },
      s = <T>(t: Map<string, Set<T>>, n: string, r: T, s?: boolean) => { let e = t.get(n); s ? e?.delete(r) && !e.size && t.delete(n) : e ? e.add(r) : t.set(n, new Set([r])); },
      a = (e: Entity, r?: boolean) => { if ('body' in e) for (let n of e.tags) s(t, n, e, r); else s(n, e.table, e, r); };
    return {
      map: e, byTag: t, byTable: n,
      get bytes() { return l; },
      clear() { e.clear(); t.clear(); n.clear(); o.clear(); l = 0; },
      touch(k) { let r = e.get(k); if (r) e.delete(k), e.set(k, r); },
      put(t, n) {
        let r = e.get(t);
        if (r) { e.delete(t); a(r, !0); l -= o.get(t) ?? 0; if (!n) o.delete(t); }
        if (n) { let c = u8(t) + eB(n); e.set(t, n); a(n); o.set(t, c); l += c; }
      },
    };
  },
  okId: (e: string) => /^(?!\.\.?$)[\w.:-]{1,128}$/.test(e),
  badB: (e?: readonly string[]) => e?.some((e) => !isS(e) || !e),
  buB: (e?: OutboxEntry | null) => e?.action?.kind === 'blob.upload' ? e.blobRefs : U,
  mkUrl: () => globalThis.location ? {
    read: (e: string) => new URL(location.href).searchParams.get(e),
    write(t: string, n: string | null) { let e = new URL(location.href); n == N ? e.searchParams.delete(t) : e.searchParams.set(t, n); history.replaceState(history.state, '', e); },
  } : N,
  counts(l: readonly { e: OutboxEntry }[]) {
    let n = 0, r = 0, q = 0, s = 0, a = 0, o = 0, h = 0;
    for (let { e: t } of l) {
      let k = RK[t.status];
      if (k > 2 || (k === 1 && (t.attempts || t.needsProbe))) h = 1;
      k > 4 ? a++ : k > 3 ? o++ : k > 2 ? s++ : k && (n++, t.quiet || r++);
    }
    if (h && r) {
      let p = collectParkedOpIds(l.map((x) => x.e));
      for (let { e: t } of l) if (RK[t.status] === 1 && !t.quiet && p.has(t.clientOpId)) q++;
    }
    return { pendingCount: n, visiblePendingCount: r, ...(q && { visibleQueuedCount: q }), failedCount: s, conflictCount: a, unknownCount: o };
  },
  evict(
    n: number, i: readonly { e: OutboxEntry }[], a: StateIndex,
    o: Map<EntityKey, Entity>, r: Map<EntityKey, number>,
    c: Iterable<{ g: string }>, l: Iterable<{ it: Entity[] }>, m = MAX_L1_CACHE_BYTES,
  ) {
    let t = a.map, e = new Set<string | undefined>(), s = 0;
    for (let n of i) for (let t of n.e.ops) e.add(oOf(t)[2]);
    for (let t of o.keys()) if (!e.has(t)) o.delete(t);
    for (let e of r.keys()) if (r.size > n) r.delete(e); else break;
    if (t.size <= n && a.bytes <= m) return 0;
    for (let t of c) e.add(t.g);
    for (let n of l) for (let t of n.it) e.add(kOf(t as OpBag));
    for (let r of t.keys()) if ((t.size > n || a.bytes > m) && !e.has(r)) { a.put(r); s = 1; }
    return s;
  },
  rsyReqs<R>(t: readonly { sp: QSpec; sc: string; qk: string }[], s: Iterable<{ g: string }>): R[] {
    let n = new Set<string>(), r: unknown[] = [];
    for (let { sp, sc: e, qk } of t) {
      if (qk === e) n.add(e);
      r.push(sp);
    }
    for (let { g: e } of s) {
      if (e[0] === 'n' && n.has('*')) continue;
      let t = e[0] === 'r' ? sOf(e) : e;
      if (!n.has(t) && n.add(t)) {
        if (e[0] === 'e') for (let dir of ['out', 'in'] as const) r.push({ kind: 'edges', nodeId: t.slice(2), dir });
        else r.push(e[0] === 'n' ? { kind: 'node', id: t.slice(5) } : { kind: 'table', table: t });
      }
    }
    return r as R[];
  },
  edges(
    n: string, o: 'out' | 'in', s: string | undefined, e: Map<string, EdgeRecord>,
    i: (fn: (at: number, tg: string, p: OpBag) => void) => void,
  ): EdgeRecord[] {
    let a = /^(human|agent|role|node):/.test(n) ? n : 'node:' + n,
      t = new Map<string, EdgeRecord>(),
      r = (e: EdgeRecord) => (o === 'in' ? e.dst === a : e.src === n) && (s == N || e.kind === s) && t.set(ek(e), e);
    e.forEach(r);
    i((s, n, e) => n === 'PutEdge' ? r({ src: e.src!, dst: e.dst!, kind: e.kind ?? '', created_at: s })
      : n === 'DeleteEdge' ? rmE(t, e.src!, e.dst, e.kind) : n === 'DeleteNode' && rmE(t, e.id!));
    return [...t.keys()].sort().map((e) => t.get(e)!);
  },
  mkQ(e: QSpec) {
    let t = e.kind === 'nodes', s = e.orderBy as { field: string; dir: string } | undefined,
      a = t && e.tags?.length ? e.tags : U, r = t && e.anyTags?.length ? e.anyTags : U, i = t && e.excludeTags?.length ? e.excludeTags : U,
      c = (t && s?.field) || 'updated_at', l = ((t && s?.dir) || (c === 'id' && 'asc')) === 'asc' ? 1 : -1,
      n = t ? [] : e.filters ?? [], d = t ? [] : (e.orderBy as readonly { col: string; dir: string }[] | undefined) ?? [],
      u = t ? '*' : e.table!, om = t && e.omitBody?.length ? [...new Set(e.omitBody)].sort() : U,
      p = (e.limit != N || (t ? e.owner != N || a || r || i || om : n.length)) && (t ? [e.owner, a, r, i, e.limit, ...(om ? [om] : [])] : [n, e.limit]),
      b: Array<[string, number]> = t ? [[c, l], ['id', l]] : [...d.map((e): [string, number] => [e.col, e.dir === 'asc' ? 1 : -1]), ['', 1]],
      m = (n: Entity, e: string): SqlScalar => {
        let r = !e ? (n as TableRowRecord).pk : t && !e.startsWith('body.') ? (n as OpBag)[e as 'id'] : fOf(n)![t ? e.slice(5) : e];
        return typeof r === 'object' ? N : (r as SqlScalar) ?? N;
      },
      o = (r: Entity) => {
        if (t) return (e.owner == N || (r as NodeRecord).owner === e.owner) && tOk(e, (r as NodeRecord).tags);
        let s = fOf(r)!;
        return n.every((e) => {
          let t = (s[e.col] as SqlScalar) ?? N, n = e.op;
          return 'vals' in e ? t !== N && e.vals!.includes(t) : !('val' in e) ? (t === N) === (n === 'is_null')
            : n === 'like' ? isS(t) && isS(e.val) && sqlLike(t, e.val)
            : t === N || e.val === N ? n === 'ne' && t !== e.val : !!(CM[n]! & (1 << (cmp(t, e.val!) + 1)));
        });
      };
    return {
      sc: u, qk: u + (p ? ':' + JSON.stringify(p) : ''), ok: o,
      wt: n.length ? new Set([...n, ...d].map((e) => e.col)) : U,
      run<T extends Entity>({ map, byTag: d, byTable }: StateIndex, n?: Map<EntityKey, Entity | undefined>): T[] {
        let s: T[] = [], i = (e: Entity) => { if ((!n || !n.has(kOf(e as OpBag)!)) && o(e)) s.push(e as T); };
        if (!t) byTable.get(e.table!)?.forEach(i);
        else if (a) {
          let e: Set<NodeRecord> | undefined;
          for (let n of a) { let t = d.get(n); if (!t) { e = U; break; } if (!e || t.size < e.size) e = t; }
          e?.forEach(i);
        } else if (r) {
          let t = r.length > 1 ? new Set<NodeRecord>() : U;
          for (let n of r) for (let e of d.get(n) ?? []) if (!t || (!t.has(e) && t.add(e))) i(e);
        } else for (let [e, t] of map) if (e[0] === 'n' && !n?.has(e) && o(t)) s.push(t as T);
        if (n) for (let e of n.values()) if (e && o(e)) s.push(e as T);
        return s.sort(t && c === 'updated_at'
          ? (e, t) => ((e as NodeRecord).updated_at - (t as NodeRecord).updated_at || +((e as NodeRecord).id > (t as NodeRecord).id) - +((e as NodeRecord).id < (t as NodeRecord).id)) * l
          : (r, s) => { for (let [t, n] of b) { let e = cmp(m(r, t), m(s, t)); if (e) return e * n; } return 0; });
      },
    };
  },
  prep(t: readonly CommitOp[], u: boolean, e: readonly Precondition[] | undefined, p: Map<EntityKey, Entity>, m: Map<EntityKey, Entity>, b: (k: EntityKey) => Entity | undefined, f: () => number) {
    let o: CommitOp[] = [], n: Record<EntityKey, JsonObject> = {}, i = e ? structuredClone([...e]) : [], c = new Set<EntityKey>();
    for (let d of t) {
      let s = structuredClone(d), [l, t, e, a] = oOf(s);
      if (l === 'PutNode' && !t.id) { t.id = mintUuidV7(f()); s = mkPut(t, t.body, t.tags); e = `node:${t.id}`; }
      o.push(s); if (!e) continue;
      let r = b(e);
      if (a) { if (r) m.set(e, r); n[e] = pick(fOf(r), a, { ...n[e] }); }
      else if (t.tags && !t.body) n[e] = { ...n[e], __tags: (r as NodeRecord)?.tags ?? [] };
      if (u && !c.has(e) && c.add(e)) i.push(vPre(t, p.get(e)?.version ?? 0));
    }
    return { ops: o, base: n, pre: i };
  },
  keepIds: (e: readonly CommitOp[], r: readonly CommitOp[]) => e.map((e, n) => {
    let t = r[n];
    return 'PutNode' in e && !e.PutNode.id && t && 'PutNode' in t && t.PutNode.id ? mkPut(t.PutNode, e.PutNode.body, e.PutNode.tags) : e;
  }),
  fold(r: OutboxEntry, u: CommitOp, p: Record<EntityKey, JsonObject>): OutboxEntry | undefined {
    let [d, , s, c] = oOf(u), [l, e, , a] = oOf(r.ops[0]!), t = e.body || e.values, n = r.baseSnapshot[s!],
      o = c && (t || l === d) && mp((e.body ?? e.values ?? a)!, c, !e.body);
    if (!isO(o)) return;
    let i = t ? n : { ...p[s!], ...n };
    if (!t && a) for (let e of K(a)) if (!n || !H(n, e)) delete (i as Record<string, JsonValue>)[e];
    return { ...r, baseSnapshot: { ...r.baseSnapshot, ...(i && { [s!]: i }) }, ops: [t ? mkPut(e, o, e.tags) : ({ [l]: { ...e, [e.patch ? 'patch' : 'fields']: o } } as unknown as CommitOp)] };
  },
  canAnn(e: OutboxEntry, r: readonly CommitOp[], o: (k: EntityKey) => boolean, i: (id: string) => boolean) {
    if (e.action || e.ops.length !== 1 || r.length !== 1) return !1;
    let [s, , t] = oOf(r[0]!), [, n, a] = oOf(e.ops[0]!);
    return !!(t && t === a && (n.body || n.values) && s.includes('Delete') && !o(t) && e.preconditions.every((e) => !oOf(e)[1].expected) && !i(e.clientOpId));
  },
  planDrop<S extends { e: OutboxEntry }>(t: S[], n: string, o: (id: string) => string, i: (s: S) => boolean) {
    let e = new Set([n]), s: string[] = [], a = (e: S, t: string) => e.e.dependsOn.some((e) => o(e) === t);
    for (let r = !0; r;) { r = !1; for (let n of t) if (!e.has(n.e.clientOpId) && n.e.dependsOn.some((t) => e.has(o(t)))) { e.add(n.e.clientOpId); s.push(n.e.clientOpId); r = !0; } }
    let busy = t.some((t) => e.has(t.e.clientOpId) && !i(t));
    for (let r of t) { let n = r.e.clientOpId; if (!e.has(n) && i(r) && r.e.action?.kind === 'blob.upload' && t.some((t) => e.has(t.e.clientOpId) && a(t, n)) && !t.some((t) => !e.has(t.e.clientOpId) && a(t, n))) e.add(n); }
    return { drop: e, deps: s, busy };
  },
  rej(t: { status: string; code?: string; error?: string; outcome?: JsonValue }): [string, OutboxEntry['conflict'] | undefined] {
    let e = isO(t.outcome) ? t.outcome : U, n = t.error ?? t.status, r = (t.code ?? e?.code) === 'E_CAS_CONFLICT' || n.includes('E_CAS_CONFLICT');
    return [n, r ? { serverVersion: typeof e?.server_version === 'number' ? e.server_version : 0, serverFields: isO(e?.server_record) ? e.server_record : {}, reason: n } : U];
  },
  async cas(
    s: OutboxEntry, g: readonly Precondition[], e: number,
    a: { message: string; serverVersion?: number; serverNode?: NodeRecord | null; serverRow?: TableRowRecord | null },
    x: Map<EntityKey, Entity>, v: (r: Entity) => void, et: (k: EntityKey) => void,
    en: (id: string) => Promise<{ node: NodeRecord | null } | undefined>, z: () => boolean,
  ): Promise<{ ack?: 1; pre?: Precondition[]; cf?: NonNullable<OutboxEntry['conflict']> } | undefined> {
    let { serverNode: i, serverRow: c } = a, o: Precondition[] = [], m = s.door !== 'one-way' && !s.action,
      b = m && !!s.ops.length, f = a.serverVersion ?? 0, d: JsonObject | null = N, y = a.message || 'conflict', n = !1;
    if (i) v(i); if (c) v(c);
    for (let ee of s.ops) {
      let [q, t, e, r] = oOf(ee), u = !r && !t.body && t.tags, h = g.length === 1 ? oOf(g[0]!) : U,
        o = !!e && s.ops.length === 1 && (e[0] === 'n' ? i : c) === N && (a.serverVersion === 0 || (h?.[0].endsWith('Version') && h[2] === e));
      if (e?.[0] === 'n' && !o && i?.id !== t.id) {
        let e = await en(t.id!); if (!z()) return;
        if (e) e.node && !e.node.deleted ? v(e.node) : (o = !0);
      }
      if (o) et(e!);
      let l = e && !o ? x.get(e) : U, n = fOf(l), k = e ? s.baseSnapshot[e] : U, p = (l as NodeRecord)?.tags,
        w = e?.[0] === 'r' && c === U && (a.serverVersion ?? 0) > (l?.version ?? 0);
      f = w ? a.serverVersion! : (l?.version ?? (o ? 0 : f));
      let j = m && !w && !!n && (r
        ? K(r).every((e) => eq(n[e], t.patch && r[e] === N ? U : mp(n[e]!, r[e]!)) || ((b = !1), eq(k?.[e], n[e])))
        : u ? normalizeTags(u).every((e) => (q === 'AddTags') === p.includes(e) || ((b = !1), !!(k?.__tags as string[])?.includes(e) === p.includes(e)))
        : s.mergePolicy === 'additive' && !!t.body && eq(n, t.body));
      if (!j) { d = !n ? (t.body || t.values ? {} : ((y = 'deleted'), { __deleted: !0 })) : r ? pick(n, r) : u ? { tags: p } : n; break; }
    }
    if (!z()) return;
    if (!d && b) return { ack: 1 };
    if (!d && m && e < 2) for (let a of g) {
      let [s, e, r] = oOf(a), t = r && s.endsWith('Version') ? x.get(r)?.version ?? e.expected! : -1;
      if (t < 0) { n = !1; break; }
      if (t !== e.expected) n = !0;
      o.push(vPre(e, t));
    }
    return n ? { pre: o } : { cf: { serverVersion: f, serverFields: d ?? fOf(i ?? c ?? U) ?? {}, reason: y } };
  },
};
