// Deterministic fault-injectable in-memory SyncTransport with PatchNode, op_dedupe, and 2-phase boot_id probeOp (ui/SPEC.md §4.3, §4.5).

import type { EdgeRecord, EntityKey, Handle, JsonObject, JsonValue, NodeRecord, Precondition, TableRowRecord } from '../idb.js';
import type {
  InboundSyncEvent, OpProbeResult, OpProbeStatus, ReadResultFor, ResyncReason, SyncCursor, SyncDeltaOp,
  SyncTransport, TableFilter, TransportCommitRequest, TransportCommitResult, TransportReadQuery, TransportReadResult,
} from './types.js';

export interface MemoryFaults {
  latencyMs?: number; offline?: boolean;
  dropBeforeServer?: boolean | number; dropAfterCommit?: boolean | number;
  forceConflict?: boolean | number; forceAuthRequired?: boolean | number; forceProbeUnknown?: boolean | number;
  duplicateDelta?: boolean; outOfOrderDelta?: boolean;
}
export interface MemoryTransportOptions {
  readonly storeId?: string; readonly storeUid?: string; readonly schemaVersion?: number;
  readonly bootId?: string; readonly uiVersion?: string; readonly maxRetainedEvents?: number;
  readonly faults?: MemoryFaults; readonly now?: () => number;
}
export type TwoPhaseCompletion =
  | { readonly status: 'committed'; readonly outcome?: JsonValue }
  | { readonly status: 'rejected'; readonly error: string; readonly outcome?: JsonValue }
  | { readonly status: 'unknown'; readonly error?: string };
export interface MemoryTransport extends SyncTransport {
  setFaults(patch: Partial<MemoryFaults>): void; clearFaults(): void;
  triggerResync(reason: ResyncReason, storeId?: string): void;
  rotateStore(newStoreUid?: string, storeId?: string): string;
  bumpSchema(nextSchemaVersion?: number, storeId?: string): number;
  restartServer(newBootId?: string): string;
  setUiVersion(uiVersion: string): void;
  compactEvents(newFloorSeq: number, storeId?: string): void;
  reserveOp(clientOpId: string, requestHash: string, storeId?: string): { readonly reserved: true } | { readonly reserved: false; readonly code?: string; readonly existing?: OpProbeResult };
  completeOp(clientOpId: string, completion: TwoPhaseCompletion, storeId?: string): void;
  inspect(storeId?: string): { readonly storeUid: string; readonly schemaVersion: number; readonly headSeq: number; readonly eventsFloorSeq: number; readonly bootId: string; readonly nodeCount: number; readonly rowCount: number; readonly edgeCount: number };
}

interface Dedupe { hash: string; status: Exclude<OpProbeStatus, 'not_found'>; bootId: string; seq?: number; res?: Extract<TransportCommitResult, { ok: true }>; outcome?: JsonValue; error?: string; }
interface Bucket {
  storeUid: string; schemaVersion: number; headSeq: number; floorSeq: number;
  nodes: Map<string, NodeRecord>; edges: Map<string, EdgeRecord>; tables: Map<string, Map<string, TableRowRecord>>;
  log: { seq: number; ops: SyncDeltaOp[]; opId: string }[]; dedupe: Map<string, Dedupe>; held: Extract<InboundSyncEvent, { kind: 'delta' }> | null;
}
const BAD = new Set(['__proto__', 'constructor', 'prototype']), cp = <T>(v: T): T => structuredClone(v);
const isValidClientOpId = (id: string): boolean => id !== '.' && id !== '..' && /^[A-Za-z0-9._:-]{1,128}$/.test(id);
const sqlLike = (t: string, p: string): boolean => {
  let i = 0, j = 0, s = -1, m = 0;
  while (i < t.length) {
    if (j < p.length && p[j] === '\\' && j + 1 < p.length && t[i] === p[j + 1]) { i++; j += 2; }
    else if (j < p.length && p[j] !== '\\' && (p[j] === '_' || p[j] === t[i])) { i++; j++; }
    else if (j < p.length && p[j] === '%') { s = j++; m = i; }
    else if (s >= 0) { j = s + 1; i = ++m; } else return false;
  }
  while (p[j] === '%') j++;
  return j === p.length;
};
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const canon = (v: unknown): string => v === null || typeof v !== 'object' ? JSON.stringify(v)
  : Array.isArray(v) ? `[${v.map(canon).join(',')}]` : `{${Object.keys(v).sort().map((k) => `${JSON.stringify(k)}:${canon((v as Record<string, unknown>)[k])}`).join(',')}}`;
const merge = (base: JsonObject, patch: JsonObject): JsonObject => {
  const o: Record<string, JsonValue> = { ...base };
  for (const [k, v] of Object.entries(patch)) if (!BAD.has(k)) { if (v === null) delete o[k]; else o[k] = isO(v) && isO(o[k]) ? merge(o[k] as JsonObject, v as JsonObject) : cp(v); }
  return o;
};
const matchF = (r: TableRowRecord, f: TableFilter): boolean => {
  const v = r.fields[f.col] ?? null;
  if (f.op === 'is_null') return v === null; if (f.op === 'is_not_null') return v !== null;
  if (f.op === 'in') return f.vals.includes(v);
  const w = f.val; if (f.op === 'eq') return v === w; if (f.op === 'ne') return v !== w; if (v === null || w === null) return false;
  if (f.op === 'like') return typeof v === 'string' && typeof w === 'string' && sqlLike(v, w);
  return f.op === 'lt' ? v < w : f.op === 'lte' ? v <= w : f.op === 'gt' ? v > w : v >= w;
};
const hit = (f: MemoryFaults, k: 'dropBeforeServer' | 'dropAfterCommit' | 'forceConflict' | 'forceAuthRequired' | 'forceProbeUnknown'): boolean =>
  f[k] === true || (typeof f[k] === 'number' && f[k] > 0 && !!(f[k]--));
const ek = (s: string, k: string, d: Handle): string => `${s}\0${k}\0${d}`;
const abErr = (): Error => new DOMException('Aborted', 'AbortError');

export function createMemoryTransport(o: MemoryTransportOptions = {}): MemoryTransport {
  const def = o.storeId ?? 'default', cap = Math.max(1, o.maxRetainedEvents ?? 1_024), now = o.now ?? Date.now, f: MemoryFaults = { ...o.faults };
  let bootId = o.bootId ?? 'boot-1', uiVer = o.uiVersion ?? 'mem-v1', seq = 1;
  const stores = new Map<string, Bucket>(), subs = new Set<{ sid: string; fn(e: InboundSyncEvent): void }>();
  const get = (id = def): Bucket => {
    let b = stores.get(id);
    if (!b) stores.set(id, b = { storeUid: id === def && o.storeUid ? o.storeUid : `uid-${id}-${(seq++).toString(16).padStart(8, '0')}`, schemaVersion: o.schemaVersion ?? 1, headSeq: 0, floorSeq: 0, nodes: new Map(), edges: new Map(), tables: new Map(), log: [], dedupe: new Map(), held: null });
    return b;
  };
  get(def);
  const emit = (sid: string | null, ev: InboundSyncEvent): void => { for (const s of [...subs]) if (!sid || s.sid === sid) try { s.fn(cp(ev)); } catch { /* isolate */ } };
  const delay = (sig: AbortSignal): Promise<void> => new Promise((ok, no) => {
    if (sig.aborted) { no(abErr()); return; }
    if ((f.latencyMs ?? 0) <= 0) { ok(); return; }
    const ab = (): void => { clearTimeout(t); no(abErr()); }, t = setTimeout(() => { sig.removeEventListener('abort', ab); ok(); }, f.latencyMs);
    sig.addEventListener('abort', ab, { once: true });
  });
  const checkLease = (r: Dedupe): Dedupe => { if (r.status === 'pending' && r.bootId !== bootId) { r.status = 'unknown'; r.error ??= 'Server restarted'; } return r; };
  const asProbe = (r: Dedupe): OpProbeResult => { checkLease(r); return { status: r.status, committed: r.status === 'committed', bootId, ...(r.seq !== undefined ? { headSeq: r.seq } : {}), ...(r.outcome !== undefined ? { outcome: cp(r.outcome) } : {}), ...(r.error ? { error: r.error } : {}) }; };
  const resync = (sid: string, reason: ResyncReason): void => { const b = get(sid); b.held = null; emit(sid, { kind: 'resync', storeId: sid, reason, storeUid: b.storeUid, schemaVersion: b.schemaVersion, headSeq: b.headSeq, eventsFloorSeq: b.floorSeq }); };
  const cas = (b: Bucket, message: string, sv: number | undefined, sn: NodeRecord | null, sr: TableRowRecord | null): TransportCommitResult =>
    ({ ok: false, kind: 'precondition', code: 'E_CAS_CONFLICT', message, sent: true, seq: b.headSeq, storeUid: b.storeUid, ...(sv !== undefined ? { serverVersion: sv } : {}), serverRecord: cp((sn ?? sr ?? null) as unknown as JsonValue), serverNode: cp(sn), serverRow: cp(sr) });

  const readB = (b: Bucket, q: TransportReadQuery): TransportReadResult => {
    const h = { storeUid: b.storeUid, schemaVersion: b.schemaVersion, eventsFloorSeq: b.floorSeq, asOfSeq: b.headSeq };
    if (q.kind === 'sync_meta') return { kind: 'sync_meta', ...h };
    if (q.kind === 'snapshot') return { kind: 'snapshot', ...h, results: q.reads.map((x) => readB(b, x)) };
    if (q.kind === 'node') return { kind: 'node', node: cp(b.nodes.get(q.id) ?? null), ...h };
    if (q.kind === 'table_get') { const r = b.tables.get(q.table)?.get(JSON.stringify(q.pk)); return { kind: 'table', items: r ? [cp(r)] : [], totalExact: r ? 1 : 0, hasMore: false, nextCursor: null, ...h }; }
    if (q.kind === 'edges') return { kind: 'edges', edges: cp([...b.edges.values()].filter((e) => (q.dir === 'out' ? e.src === q.nodeId : e.dst === q.nodeId) && (!q.edgeKind || e.kind === q.edgeKind))), ...h };
    if (q.kind === 'tag_counts') { const counts: Record<string, number> = {}; for (const n of b.nodes.values()) for (const t of n.tags) if (!q.prefix || t.startsWith(q.prefix)) counts[t] = (counts[t] ?? 0) + 1; return { kind: 'tag_counts', counts, ...h }; }
    const slice = <T>(xs: T[], cur?: string, lim?: number) => { const total = xs.length, off = cur ? Math.max(0, Number(cur) || 0) : 0, s = xs.slice(off), hasMore = lim !== undefined && s.length > lim; return { items: cp(hasMore ? s.slice(0, lim) : s), totalExact: total, hasMore, nextCursor: hasMore ? String(off + lim!) : null, ...h }; };
    if (q.kind === 'nodes') {
      const xs = [...b.nodes.values()].filter((n) => (!q.owner || n.owner === q.owner) && (!q.tags?.length || q.tags.every((t) => n.tags.includes(t))) && (!q.anyTags?.length || q.anyTags.some((t) => n.tags.includes(t))) && (!q.excludeTags?.length || q.excludeTags.every((t) => !n.tags.includes(t))));
      if (q.orderBy) { const { field: k, dir } = q.orderBy, m = dir === 'desc' ? -1 : 1, g = (n: NodeRecord) => k === 'id' ? n.id : k === 'updated_at' ? n.updated_at : n.body[k.slice(5)]; xs.sort((a, c) => { const x = g(a) ?? '', y = g(c) ?? ''; return x === y ? 0 : x < y ? -m : m; }); }
      return { kind: 'nodes', ...slice(xs, q.cursor, q.limit) };
    }
    const xs = [...(b.tables.get(q.table)?.values() ?? [])].filter((r) => (q.filters ?? []).every((fl) => matchF(r, fl)));
    if (q.orderBy?.length) xs.sort((a, c) => { for (const ob of q.orderBy!) { const x = a.fields[ob.col] ?? '', y = c.fields[ob.col] ?? ''; if (x !== y) return (x < y ? -1 : 1) * (ob.dir === 'desc' ? -1 : 1); } return 0; });
    return { kind: 'table', ...slice(xs, q.cursor, q.limit) };
  };

  return {
    setFaults(p) { const w = !!f.offline; Object.assign(f, p); if (w !== !!f.offline) emit(null, { kind: 'status', state: f.offline ? 'offline' : 'live' }); },
    clearFaults() { const w = !!f.offline; for (const k of Object.keys(f) as (keyof MemoryFaults)[]) delete f[k]; if (w) emit(null, { kind: 'status', state: 'live' }); },
    triggerResync: (reason, sid = def) => resync(sid, reason),
    rotateStore(uid, sid = def) { const b = get(sid); b.storeUid = uid ?? `uid-${sid}-${(seq++).toString(16).padStart(8, '0')}`; b.headSeq = b.floorSeq = 0; b.nodes.clear(); b.edges.clear(); b.tables.clear(); b.log = []; b.dedupe.clear(); resync(sid, 'store_changed'); return b.storeUid; },
    bumpSchema(v, sid = def) { const b = get(sid); b.schemaVersion = v ?? b.schemaVersion + 1; resync(sid, 'schema_changed'); return b.schemaVersion; },
    restartServer(id) { return bootId = id ?? `boot-${++seq}`; },
    setUiVersion(v) { uiVer = v; for (const [sid, b] of stores) emit(sid, { kind: 'hello', storeId: sid, storeUid: b.storeUid, schemaVersion: b.schemaVersion, headSeq: b.headSeq, eventsFloorSeq: b.floorSeq, bootId, uiVersion: uiVer }); },
    compactEvents(fl, sid = def) { const b = get(sid); b.floorSeq = Math.min(b.headSeq, Math.max(b.floorSeq, fl)); b.log = b.log.filter((e) => e.seq > b.floorSeq); },
    reserveOp(opId, hash, sid = def) {
      const b = get(sid), ex = b.dedupe.get(opId);
      if (!ex) { b.dedupe.set(opId, { hash, status: 'pending', bootId }); return { reserved: true }; }
      if (ex.hash !== hash) return { reserved: false, code: 'E_IDEMPOTENCY_MISMATCH' };
      const p = asProbe(ex); return { reserved: false, ...(p.status === 'unknown' ? { code: 'E_OP_UNKNOWN' } : {}), existing: p };
    },
    completeOp(opId, c, sid = def) {
      const b = get(sid), r = b.dedupe.get(opId); if (!r) return;
      r.status = c.status; r.bootId = bootId;
      if (c.status === 'committed') { r.seq = ++b.headSeq; if (c.outcome !== undefined) r.outcome = cp(c.outcome); }
      else if (c.status === 'rejected') { r.error = c.error; if (c.outcome !== undefined) r.outcome = cp(c.outcome); }
      else r.error = c.error ?? 'Outcome unknown';
    },
    inspect(sid = def) { const b = get(sid); let rowCount = 0; for (const t of b.tables.values()) rowCount += t.size; return { storeUid: b.storeUid, schemaVersion: b.schemaVersion, headSeq: b.headSeq, eventsFloorSeq: b.floorSeq, bootId, nodeCount: b.nodes.size, rowCount, edgeCount: b.edges.size }; },
    connect(c: SyncCursor, fn, sig) {
      if (sig.aborted) return;
      const b = get(c.storeId), s = { sid: c.storeId, fn }; subs.add(s); sig.addEventListener('abort', () => subs.delete(s), { once: true });
      queueMicrotask(() => {
        if (sig.aborted || !subs.has(s)) return;
        if (f.offline) { fn({ kind: 'status', state: 'offline' }); return; }
        if (hit(f, 'forceAuthRequired')) { fn({ kind: 'status', state: 'auth_required' }); return; }
        fn({ kind: 'status', state: 'live' });
        fn({ kind: 'hello', storeId: c.storeId, storeUid: b.storeUid, schemaVersion: b.schemaVersion, headSeq: b.headSeq, eventsFloorSeq: b.floorSeq, bootId, uiVersion: uiVer });
        const cu = c.storeUid ?? c.storeEpoch, r: ResyncReason | null = cu != null && cu !== b.storeUid ? 'store_changed' : c.schemaVersion != null && c.schemaVersion !== b.schemaVersion ? 'schema_changed' : c.sinceSeq > b.headSeq ? 'cursor_ahead' : c.sinceSeq < b.floorSeq ? 'gap_exceeded' : null;
        if (r) { fn({ kind: 'resync', storeId: c.storeId, reason: r, storeUid: b.storeUid, schemaVersion: b.schemaVersion, headSeq: b.headSeq, eventsFloorSeq: b.floorSeq, requestedSince: c.sinceSeq }); return; }
        for (const e of b.log) if (e.seq > c.sinceSeq) fn(cp({ kind: 'delta', storeId: c.storeId, txSeq: e.seq, lastSeq: e.seq, ops: e.ops, echoedOpIds: [e.opId] }));
      });
    },
    async read<Q extends TransportReadQuery>(sid: string, q: Q, sig: AbortSignal): Promise<ReadResultFor<Q>> {
      await delay(sig); if (f.offline) throw new Error('Offline');
      if (hit(f, 'forceAuthRequired')) { emit(sid, { kind: 'status', state: 'auth_required' }); throw Object.assign(new Error('Unauthorized'), { name: 'AuthRequiredError' }); }
      return readB(get(sid), q) as ReadResultFor<Q>;
    },
    async commit(req: TransportCommitRequest, sig): Promise<TransportCommitResult> {
      if (!isValidClientOpId(req.clientOpId)) return { ok: false, kind: 'validation', message: 'Invalid client_op_id', sent: false };
      try { await delay(sig); } catch { return { ok: false, kind: 'network', message: 'Aborted', sent: false }; }
      if (f.offline || hit(f, 'dropBeforeServer')) return { ok: false, kind: 'network', message: 'Dropped', sent: false };
      if (hit(f, 'forceAuthRequired')) { emit(req.storeId, { kind: 'status', state: 'auth_required' }); return { ok: false, kind: 'auth_required', message: 'Unauthorized', sent: true }; }
      const b = get(req.storeId), hash = canon([req.preconditions, req.ops]), ex = b.dedupe.get(req.clientOpId);
      if (ex) {
        if (ex.hash !== hash) return { ok: false, kind: 'idempotency', code: 'E_IDEMPOTENCY_MISMATCH', message: 'Idempotency mismatch', sent: true };
        checkLease(ex);
        return ex.status === 'committed' && ex.res ? { ...cp(ex.res), deduplicated: true }
          : ex.status === 'pending' ? { ok: false, kind: 'unknown', message: 'pending', sent: true, pending: true }
          : ex.status === 'rejected' ? { ok: false, kind: 'validation', message: ex.error ?? 'rejected', sent: true }
          : { ok: false, kind: 'unknown', code: 'E_OP_UNKNOWN', message: ex.error ?? 'unknown', sent: true };
      }
      if (hit(f, 'forceConflict')) { const id = req.preconditions.find((p): p is Extract<Precondition, { NodeVersion: unknown }> => 'NodeVersion' in p)?.NodeVersion.id; const cur = id ? b.nodes.get(id) ?? null : null; return cas(b, 'CAS conflict', cur?.version ?? 0, cur, null); }
      for (const p of req.preconditions) {
        if ('NodeVersion' in p) { const cur = b.nodes.get(p.NodeVersion.id) ?? null; if ((cur?.version ?? 0) !== p.NodeVersion.expected) return cas(b, 'CAS conflict', cur?.version ?? 0, cur, null); }
        else if ('TableVersion' in p) { const cur = b.tables.get(p.TableVersion.table)?.get(JSON.stringify(p.TableVersion.pk)) ?? null; if ((cur?.version ?? 0) !== p.TableVersion.expected) return cas(b, 'CAS conflict', cur?.version ?? 0, null, cur); }
        else if (b.edges.has(ek(p.EdgeExists.src, p.EdgeExists.kind ?? '', p.EdgeExists.dst)) !== p.EdgeExists.exists) return cas(b, 'Edge conflict', undefined, null, null);
      }
      for (const op of req.ops) {
        if ('PatchNode' in op && !b.nodes.has(op.PatchNode.id) && !req.preconditions.some((p) => 'NodeVersion' in p && p.NodeVersion.id === op.PatchNode.id && p.NodeVersion.expected === 0) && !req.ops.some((x) => 'PutNode' in x && x.PutNode.id === op.PatchNode.id)) return cas(b, 'Missing node', 0, null, null);
        if (('TablePut' in op || 'TablePatch' in op) && typeof ('TablePut' in op ? op.TablePut.pk : op.TablePatch.pk) !== 'string' && typeof ('TablePut' in op ? op.TablePut.pk : op.TablePatch.pk) !== 'number') return { ok: false, kind: 'validation', message: 'Invalid pk', sent: true };
      }
      const ts = now(), ops: SyncDeltaOp[] = [], nodeIds: string[] = [], nv: Record<EntityKey, number> = {};
      for (const op of req.ops) {
        if ('PutNode' in op || 'PatchNode' in op) {
          const id = 'PutNode' in op ? (op.PutNode.id?.trim() || `n-${seq++}`) : op.PatchNode.id, prev = b.nodes.get(id);
          const n: NodeRecord = { id, tags: 'PutNode' in op ? [...new Set(op.PutNode.tags ?? [])] : [...(prev?.tags ?? [])], owner: prev?.owner ?? 'human:local', body: 'PutNode' in op ? cp(op.PutNode.body) : merge(prev?.body ?? {}, op.PatchNode.patch), version: (prev?.version ?? 0) + 1, updated_at: ts };
          b.nodes.set(id, n); nodeIds.push(id); nv[`node:${id}`] = n.version; ops.push({ kind: 'put_node', node: cp(n) });
        } else if ('DeleteNode' in op) { const p = b.nodes.get(op.DeleteNode.id); if (p) { b.nodes.delete(p.id); ops.push({ kind: 'delete_node', id: p.id, version: p.version + 1 }); } }
        else if ('AddTags' in op || 'RemoveTags' in op) {
          const id = 'AddTags' in op ? op.AddTags.id : op.RemoveTags.id, p = b.nodes.get(id);
          if (p) { const tags = 'AddTags' in op ? [...new Set([...p.tags, ...op.AddTags.tags])] : p.tags.filter((t) => !op.RemoveTags.tags.includes(t)), n = { ...p, tags, version: p.version + 1, updated_at: ts }; b.nodes.set(id, n); nodeIds.push(id); nv[`node:${id}`] = n.version; ops.push({ kind: 'set_tags', id, tags, version: n.version, updated_at: ts }); }
        } else if ('PutEdge' in op) { const e: EdgeRecord = { src: op.PutEdge.src, dst: op.PutEdge.dst, kind: op.PutEdge.kind ?? '', created_at: ts }; b.edges.set(ek(e.src, e.kind, e.dst), e); ops.push({ kind: 'put_edge', edge: e }); }
        else if ('DeleteEdge' in op) { const k = op.DeleteEdge.kind ?? ''; if (b.edges.delete(ek(op.DeleteEdge.src, k, op.DeleteEdge.dst))) ops.push({ kind: 'delete_edge', src: op.DeleteEdge.src, dst: op.DeleteEdge.dst, ...(k ? { edgeKind: k } : {}) }); }
        else if ('TablePut' in op || 'TablePatch' in op) {
          const x = 'TablePut' in op ? op.TablePut : op.TablePatch, pk = x.pk as string | number, k = JSON.stringify(pk);
          let t = b.tables.get(x.table); if (!t) b.tables.set(x.table, t = new Map());
          const p = t.get(k), row: TableRowRecord = { table: x.table, pk, fields: 'TablePut' in op ? { ...op.TablePut.values } : { ...p?.fields, ...op.TablePatch.fields }, version: (p?.version ?? 0) + 1 };
          t.set(k, row); nv[`row:${row.table}:${k}`] = row.version!;
          if (!x.silent) ops.push('TablePut' in op ? { kind: 'table_put', row: cp(row) } : { kind: 'table_patch', table: row.table, pk, fields: { ...op.TablePatch.fields }, version: row.version! });
        } else if ('TableDelete' in op && (typeof op.TableDelete.pk === 'string' || typeof op.TableDelete.pk === 'number')) {
          if (b.tables.get(op.TableDelete.table)?.delete(JSON.stringify(op.TableDelete.pk)) && !op.TableDelete.silent) ops.push({ kind: 'table_delete', table: op.TableDelete.table, pk: op.TableDelete.pk });
        } else if ('EmitEvent' in op) ops.push({ kind: 'emit_event', eventKind: op.EmitEvent.kind, target: op.EmitEvent.target, ...(op.EmitEvent.payload ? { payload: cp(op.EmitEvent.payload) } : {}) });
      }
      const hs = ++b.headSeq; b.log.push({ seq: hs, ops, opId: req.clientOpId });
      if (b.log.length > cap) b.floorSeq = Math.max(b.floorSeq, b.log.splice(0, b.log.length - cap).pop()!.seq);
      const res: Extract<TransportCommitResult, { ok: true }> = { ok: true, headSeq: hs, ...(nodeIds.length ? { nodeIds } : {}), ...(Object.keys(nv).length ? { newVersions: nv } : {}) };
      b.dedupe.set(req.clientOpId, { hash, status: 'committed', bootId, seq: hs, res });
      const d: Extract<InboundSyncEvent, { kind: 'delta' }> = { kind: 'delta', storeId: req.storeId, txSeq: hs, lastSeq: hs, ops, echoedOpIds: [req.clientOpId] };
      if (f.outOfOrderDelta && !b.held) b.held = d;
      else { emit(req.storeId, d); if (f.duplicateDelta) emit(req.storeId, d); if (b.held) { const h = b.held; b.held = null; emit(req.storeId, h); } }
      return hit(f, 'dropAfterCommit') ? { ok: false, kind: 'network', message: 'Dropped after commit', sent: true } : cp(res);
    },
    async probeOp(sid, opId, sig) {
      if (!isValidClientOpId(opId)) throw new Error('Invalid client_op_id');
      await delay(sig); if (f.offline) throw new Error('Offline');
      if (hit(f, 'forceAuthRequired')) { emit(sid, { kind: 'status', state: 'auth_required' }); throw Object.assign(new Error('Unauthorized'), { name: 'AuthRequiredError' }); }
      if (hit(f, 'forceProbeUnknown')) return { status: 'unknown', committed: false, bootId, error: 'Outcome unknown' };
      const r = get(sid).dedupe.get(opId); return r ? asProbe(r) : { status: 'not_found', committed: false, notFound: true };
    },
  };
}
