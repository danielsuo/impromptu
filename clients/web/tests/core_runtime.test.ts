// Deterministic unit, fault-injection, R1 regression, 100k GC-churn, and live headless Chrome
// verification for ui/core/{reactive,queue,state}.ts (clients/web/SPEC.md).

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { getEventListeners } from 'node:events';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  ReactiveCycleError,
  batch,
  computed,
  createScope,
  effect,
  reconcileKeyed,
  setEffectScheduler,
  signal,
  untrack,
} from '../core/dist/reactive.js';
import type { BoundaryOwner } from '../core/reactive.ts';
import { createQueue } from '../core/dist/queue.js';
import type { IdleDeadlineLike, QueueHost } from '../core/queue.ts';
import {
  StateError,
  applyMergePatch,
  createState,
  mintUuidV7,
  normalizeTags,
  sqlLike,
} from '../core/dist/state.js';
import type {
  CommitOp,
  DeltaOp,
  EdgeRecord,
  InboundSyncEvent,
  JsonObject,
  LockProvider,
  NodeRecord,
  OpProbeResult,
  PersistedCacheDump,
  Precondition,
  SqlScalar,
  StateStorage,
  SyncCursor,
  SyncTransport,
  TabChannel,
  TableRowRecord,
  TransportCommitResult,
  TransportReadQuery,
  UrlAdapter,
} from '../core/state.ts';

const flushAsync = async (n = 6): Promise<void> => {
  for (let i = 0; i < n; i++) await new Promise<void>((r) => setImmediate(r));
};

function makeClock(start = 1_000) {
  let time = start, hidden = false, inputPending = false, nextId = 1;
  const frames = new Map<number, (ts: number) => void>();
  const idles = new Map<number, { cb: (d: IdleDeadlineLike) => void; timeout: number }>();
  const timers = new Map<number, { at: number; cb: () => void }>();
  const vis = new Set<() => void>();
  const host: QueueHost = {
    now: () => time,
    requestAnimationFrame: (cb) => { const id = nextId++; frames.set(id, cb); return id; },
    cancelAnimationFrame: (id) => { frames.delete(id); },
    requestIdleCallback: (cb, o) => { const id = nextId++; idles.set(id, { cb, timeout: o?.timeout ?? 1_000 }); return id; },
    cancelIdleCallback: (id) => { idles.delete(id); },
    setTimeout: (cb, ms) => { const id = nextId++; timers.set(id, { at: time + Math.max(0, ms), cb }); return id; },
    clearTimeout: (id) => { timers.delete(id); },
    isHidden: () => hidden,
    onVisibilityChange: (cb) => { vis.add(cb); return () => vis.delete(cb); },
    isInputPending: () => inputPending,
  };
  return {
    host,
    advance: (ms: number) => { time += ms; },
    setHidden: (h: boolean) => { hidden = h; for (const cb of [...vis]) cb(); },
    setInputPending: (p: boolean) => { inputPending = p; },
    frameCount: () => frames.size,
    timerCount: () => timers.size,
    runFrame() {
      const list = [...frames.values()];
      frames.clear();
      for (const cb of list) cb(time);
    },
    runIdle(remaining = 10, didTimeout = false) {
      const list = [...idles.values()];
      idles.clear();
      for (const it of list) it.cb({ didTimeout, timeRemaining: () => remaining });
    },
    runTimers(ms: number) {
      const end = time + ms;
      while (true) {
        let best: [number, { at: number; cb: () => void }] | null = null;
        for (const e of timers) if (e[1].at <= end && (!best || e[1].at < best[1].at)) best = e;
        if (!best) break;
        timers.delete(best[0]);
        time = best[1].at;
        best[1].cb();
      }
      time = end;
    },
  };
}

class FakeElement {
  readonly tagName: string;
  id = '';
  textContent = '';
  parentNode: FakeElement | null = null;
  readonly children: FakeElement[] = [];
  readonly ownerDocument: FakeDoc;
  moves = 0;
  constructor(tag: string, doc: FakeDoc) { this.tagName = tag; this.ownerDocument = doc; }
  get firstChild(): FakeElement | null { return this.children[0] ?? null; }
  get nextSibling(): FakeElement | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.children.indexOf(this);
    return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
  }
  insertBefore(node: FakeElement, ref: FakeElement | null): FakeElement {
    if (node.parentNode) { node.moves++; node.remove(); }
    node.parentNode = this;
    const i = ref ? this.children.indexOf(ref) : -1;
    if (i < 0) this.children.push(node); else this.children.splice(i, 0, node);
    return node;
  }
  removeChild(node: FakeElement): FakeElement {
    const i = this.children.indexOf(node);
    if (i >= 0) { this.children.splice(i, 1); node.parentNode = null; }
    return node;
  }
  remove(): void { this.parentNode?.removeChild(this); }
  contains(other: FakeElement | null): boolean {
    for (let c = other; c; c = c.parentNode) if (c === this) return true;
    return false;
  }
  focus(): void { this.ownerDocument.activeElement = this; }
}
class FakeDoc {
  activeElement: FakeElement | null = null;
  createElement(tag: string): FakeElement { return new FakeElement(tag, this); }
}

function makeStorage(seed?: Partial<PersistedCacheDump>): StateStorage & {
  dump: PersistedCacheDump;
  writes: { outbox: number; local: number; cp: number; clear: number; purge: number; closed: boolean };
} {
  const dump: PersistedCacheDump = {
    meta: seed?.meta ?? null,
    nodes: structuredClone(seed?.nodes ? [...seed.nodes] : []),
    rows: structuredClone(seed?.rows ? [...seed.rows] : []),
    edges: structuredClone(seed?.edges ? [...seed.edges] : []),
    outbox: structuredClone(seed?.outbox ? [...seed.outbox] : []),
    localPersisted: structuredClone(seed?.localPersisted ?? {}),
  };
  const writes = { outbox: 0, local: 0, cp: 0, clear: 0, purge: 0, closed: false };
  return {
    dump,
    writes,
    load: async () => structuredClone(dump),
    saveOutbox: async (entries) => { writes.outbox++; dump.outbox = structuredClone([...entries]); },
    saveLocal: async (k, v) => {
      writes.local++;
      const next = { ...dump.localPersisted };
      if (v === undefined) delete next[k]; else next[k] = structuredClone(v);
      dump.localPersisted = next;
    },
    saveCheckpoint: async (cp) => {
      writes.cp++;
      dump.meta = structuredClone(cp.meta);
      dump.nodes = structuredClone([...cp.nodes]);
      dump.rows = structuredClone([...cp.rows]);
      dump.edges = structuredClone([...cp.edges]);
    },
    clearRemoteCache: async () => { writes.clear++; dump.meta = null; dump.nodes = []; dump.rows = []; dump.edges = []; },
    purge: async () => {
      writes.purge++;
      dump.meta = null; dump.nodes = []; dump.rows = []; dump.edges = []; dump.outbox = []; dump.localPersisted = {};
    },
    close: () => { writes.closed = true; },
  };
}

function makeBus(opts?: { async?: boolean }) {
  const rooms = new Map<string, Set<TabChannel>>();
  return (name: string): TabChannel => {
    const set = rooms.get(name) ?? rooms.set(name, new Set()).get(name)!;
    const ch: TabChannel = {
      onmessage: null,
      postMessage(msg) {
        const copy = structuredClone(msg);
        const send = () => { for (const peer of [...set]) if (peer !== ch) peer.onmessage?.({ data: structuredClone(copy) }); };
        if (opts?.async) setImmediate(send); else send();
      },
      close() { set.delete(ch); ch.onmessage = null; },
    };
    set.add(ch);
    return ch;
  };
}

function makeLocks(): LockProvider {
  const held = new Set<string>();
  const waiters = new Map<string, Array<() => void>>();
  const toErr = () => Object.assign(new Error('Leader lock timeout'), { name: 'TimeoutError' });
  return {
    withLock(name, timeoutMs, fn) {
      return new Promise<Awaited<ReturnType<typeof fn>>>((resolve, reject) => {
        const grant = () => {
          held.add(name);
          Promise.resolve().then(fn).then(resolve, reject).finally(() => {
            held.delete(name);
            waiters.get(name)?.shift()?.();
          });
        };
        if (!held.has(name)) { grant(); return; }
        if (timeoutMs <= 0) { reject(toErr()); return; }
        const q = waiters.get(name) ?? waiters.set(name, []).get(name)!;
        const entry = () => { clearTimeout(t); grant(); };
        const t = setTimeout(() => {
          const i = q.indexOf(entry);
          if (i >= 0) q.splice(i, 1);
          reject(toErr());
        }, timeoutMs);
        q.push(entry);
      });
    },
  };
}

function makeUrl(initial: Record<string, string> = {}): UrlAdapter & { params: Map<string, string>; pop(): void } {
  const params = new Map(Object.entries(initial));
  const subs = new Set<() => void>();
  return {
    params,
    read: (k) => params.get(k) ?? null,
    write: (k, v) => { if (v === null) params.delete(k); else params.set(k, v); },
    subscribe: (cb) => { subs.add(cb); return () => subs.delete(cb); },
    pop: () => { for (const cb of [...subs]) cb(); },
  };
}

type CommitReq = {
  readonly storeId: string;
  readonly clientOpId: string;
  readonly preconditions: readonly Precondition[];
  readonly ops: readonly CommitOp[];
};

interface FakeServer extends SyncTransport {
  storeUid: string;
  schemaVersion: number;
  eventsFloorSeq: number;
  uiVersion: string | undefined;
  seq: number;
  txSeq: number;
  autoHello: boolean;
  holdSse: boolean;
  failReads: boolean;
  commits: CommitReq[];
  reads: TransportReadQuery[];
  probes: string[];
  cursors: SyncCursor[];
  nodes: Map<string, NodeRecord>;
  rows: Map<string, TableRowRecord>;
  edges: Map<string, EdgeRecord>;
  dedupe: Map<string, { req: string; status: 'pending' | 'committed' | 'rejected' | 'unknown'; seq?: number; error?: string }>;
  beforeCommit?: ((req: CommitReq) => TransportCommitResult | Promise<TransportCommitResult | undefined> | undefined) | undefined;
  serverCommit(ops: readonly CommitOp[], opts?: { clientOpId?: string; suppressSse?: boolean }): { headSeq: number; delta: Extract<InboundSyncEvent, { kind: 'delta' }> };
  emit(ev: InboundSyncEvent): void;
  flushHeld(): void;
  resetDb(newUid: string, newSchema?: number): void;
}

function makeServer(init?: { enableProbe?: boolean; storeUid?: string; schemaVersion?: number; now?: () => number }): FakeServer {
  const now = init?.now ?? (() => 1_000);
  const subs = new Set<(ev: InboundSyncEvent) => void>();
  const held: InboundSyncEvent[] = [];
  const rKey = (t: string, pk: SqlScalar) => `${t}:${JSON.stringify(pk)}`;
  const eKey = (s: string, k: string, d: string) => `${s}\0${k}\0${d}`;
  const cmpS = (a: SqlScalar, b: SqlScalar): number => {
    const rk = (v: SqlScalar) => (v === null ? 0 : typeof v === 'boolean' ? 1 : typeof v === 'number' ? 2 : 3);
    return rk(a) - rk(b) || (a === b ? 0 : (a as number) < (b as number) ? -1 : 1);
  };

  const srv: FakeServer = {
    storeUid: init?.storeUid ?? 'uid-1',
    schemaVersion: init?.schemaVersion ?? 1,
    eventsFloorSeq: 0,
    uiVersion: undefined,
    seq: 0,
    txSeq: 0,
    autoHello: true,
    holdSse: false,
    failReads: false,
    commits: [],
    reads: [],
    probes: [],
    cursors: [],
    nodes: new Map(),
    rows: new Map(),
    edges: new Map(),
    dedupe: new Map(),
    emit(ev) { for (const fn of [...subs]) fn(structuredClone(ev)); },
    flushHeld() { for (const ev of held.splice(0)) srv.emit(ev); },
    resetDb(newUid, newSchema = srv.schemaVersion) {
      srv.storeUid = newUid; srv.schemaVersion = newSchema; srv.eventsFloorSeq = 0;
      srv.seq = 0; srv.txSeq = 0; srv.nodes.clear(); srv.rows.clear(); srv.edges.clear(); srv.dedupe.clear();
    },
    serverCommit(ops, o) {
      const dops: DeltaOp[] = [];
      const ts = now();
      for (const op of ops) {
        if ('PutNode' in op) {
          const id = op.PutNode.id ?? mintUuidV7(ts);
          const prev = srv.nodes.get(id);
          const node: NodeRecord = {
            id,
            tags: normalizeTags(op.PutNode.tags ?? prev?.tags ?? []),
            owner: prev?.owner ?? 'user',
            body: structuredClone(op.PutNode.body),
            version: (prev?.version ?? 0) + 1,
            updated_at: ts,
          };
          srv.nodes.set(id, node); srv.seq++;
          dops.push({ kind: 'put_node', node: structuredClone(node) });
        } else if ('PatchNode' in op) {
          const prev = srv.nodes.get(op.PatchNode.id); if (!prev) continue;
          const node: NodeRecord = { ...prev, body: applyMergePatch(prev.body, op.PatchNode.patch) as JsonObject, version: prev.version + 1, updated_at: ts };
          srv.nodes.set(node.id, node); srv.seq++;
          dops.push({ kind: 'patch_node', id: node.id, patch: structuredClone(op.PatchNode.patch), version: node.version, updated_at: ts });
        } else if ('DeleteNode' in op) {
          const id = op.DeleteNode.id;
          srv.nodes.delete(id);
          for (const [k, e] of [...srv.edges]) if (e.src === id || e.dst === `node:${id}`) srv.edges.delete(k);
          srv.seq++; dops.push({ kind: 'delete_node', id });
        } else if ('AddTags' in op || 'RemoveTags' in op) {
          const add = 'AddTags' in op, p = add ? op.AddTags : op.RemoveTags;
          const prev = srv.nodes.get(p.id); if (!prev) continue;
          const norm = normalizeTags(p.tags);
          const tags = add ? normalizeTags([...prev.tags, ...norm]) : prev.tags.filter((t) => !norm.includes(t));
          const node: NodeRecord = { ...prev, tags, version: prev.version + 1, updated_at: ts };
          srv.nodes.set(node.id, node); srv.seq++;
          dops.push({ kind: 'set_tags', id: node.id, tags, version: node.version, updated_at: ts });
        } else if ('PutEdge' in op) {
          const edge: EdgeRecord = { src: op.PutEdge.src, dst: op.PutEdge.dst, kind: op.PutEdge.kind ?? '', created_at: ts };
          srv.edges.set(eKey(edge.src, edge.kind, edge.dst), edge); srv.seq++;
          dops.push({ kind: 'put_edge', edge });
        } else if ('DeleteEdge' in op) {
          const { src, dst, kind } = op.DeleteEdge;
          for (const [k, e] of [...srv.edges]) if (e.src === src && e.dst === dst && (kind == null || e.kind === kind)) srv.edges.delete(k);
          srv.seq++; dops.push({ kind: 'delete_edge', src, dst, ...(kind != null ? { edgeKind: kind } : {}) });
        } else if ('TablePut' in op) {
          const k = rKey(op.TablePut.table, op.TablePut.pk), prev = srv.rows.get(k);
          const row: TableRowRecord = { table: op.TablePut.table, pk: op.TablePut.pk, fields: { ...op.TablePut.values }, version: (prev?.version ?? 0) + 1 };
          srv.rows.set(k, row); srv.seq++;
          dops.push({ kind: 'table_put', row: structuredClone(row) });
        } else if ('TablePatch' in op) {
          const k = rKey(op.TablePatch.table, op.TablePatch.pk), prev = srv.rows.get(k); if (!prev) continue;
          const row: TableRowRecord = { ...prev, fields: { ...prev.fields, ...op.TablePatch.fields }, version: (prev.version ?? 0) + 1 };
          srv.rows.set(k, row); srv.seq++;
          dops.push({ kind: 'table_patch', table: row.table, pk: row.pk, fields: { ...op.TablePatch.fields }, version: row.version! });
        } else if ('TableDelete' in op) {
          srv.rows.delete(rKey(op.TableDelete.table, op.TableDelete.pk)); srv.seq++;
          dops.push({ kind: 'table_delete', table: op.TableDelete.table, pk: op.TableDelete.pk });
        } else if ('EmitEvent' in op) {
          srv.seq++;
        }
      }
      const delta: Extract<InboundSyncEvent, { kind: 'delta' }> = {
        kind: 'delta', txSeq: srv.txSeq, lastSeq: srv.seq, echoedOpIds: o?.clientOpId ? [o.clientOpId] : [], ops: dops,
      };
      if (!o?.suppressSse) {
        srv.txSeq++;
        const d: Extract<InboundSyncEvent, { kind: 'delta' }> = { ...delta, txSeq: srv.txSeq };
        if (srv.holdSse) held.push(d); else srv.emit(d);
        return { headSeq: srv.seq, delta: d };
      }
      return { headSeq: srv.seq, delta: { ...delta, txSeq: srv.txSeq + 1 } };
    },
    connect(cursor, onEvent, sig) {
      srv.cursors.push(cursor);
      if (sig.aborted) return;
      subs.add(onEvent);
      sig.addEventListener('abort', () => subs.delete(onEvent), { once: true });
      if (!srv.autoHello) return;
      queueMicrotask(() => {
        if (sig.aborted) return;
        onEvent({
          kind: 'hello', storeId: cursor.storeId, storeUid: srv.storeUid, schemaVersion: srv.schemaVersion,
          headSeq: srv.seq, lastTxSeq: srv.txSeq, eventsFloorSeq: srv.eventsFloorSeq,
          ...(srv.uiVersion ? { uiVersion: srv.uiVersion } : {}),
        });
      });
    },
    async read(_storeId, q) {
      srv.reads.push(q);
      if (srv.failReads) throw new Error('read failed');
      const asOfSeq = srv.seq;
      if (q.kind === 'node') { const n = srv.nodes.get(q.id); return { kind: 'node', asOfSeq, node: n ? structuredClone(n) : null }; }
      if (q.kind === 'edges') {
        const edges = [...srv.edges.values()].filter((e) => (q.dir === 'out' ? e.src === q.nodeId : e.dst === `node:${q.nodeId}`));
        return { kind: 'edges', asOfSeq, edges: structuredClone(edges) };
      }
      if (q.kind === 'tag_counts') return { kind: 'tag_counts', asOfSeq, counts: {} };
      if (q.kind === 'nodes') {
        const f = q.orderBy?.field ?? 'updated_at';
        const dir = (q.orderBy?.dir ?? (f === 'id' ? 'asc' : 'desc')) === 'asc' ? 1 : -1;
        const keyOf = (n: NodeRecord): SqlScalar => {
          const v = f.startsWith('body.') ? n.body[f.slice(5)] : n[f as 'id' | 'updated_at'];
          return v === null || typeof v !== 'object' ? ((v as SqlScalar) ?? null) : null;
        };
        const all = [...srv.nodes.values()]
          .filter((n) => (q.owner == null || n.owner === q.owner)
            && (q.tags ?? []).every((t) => n.tags.includes(t))
            && (!q.anyTags?.length || q.anyTags.some((t) => n.tags.includes(t)))
            && (q.excludeTags ?? []).every((t) => !n.tags.includes(t)))
          .sort((a, b) => (cmpS(keyOf(a), keyOf(b)) || cmpS(a.id, b.id)) * dir);
        const start = q.cursor ? Number(q.cursor) : 0, lim = q.limit ?? all.length;
        const items = structuredClone(all.slice(start, start + lim)), hasMore = start + items.length < all.length;
        return { kind: 'nodes', asOfSeq, items, totalExact: all.length, hasMore, nextCursor: hasMore ? String(start + items.length) : null };
      }
      const all = [...srv.rows.values()]
        .filter((r) => r.table === q.table && (q.filters ?? []).every((fl) => {
          const v = r.fields[fl.col] ?? null;
          if (fl.op === 'in') return v !== null && fl.vals.includes(v);
          if (!('val' in fl)) return (v === null) === (fl.op === 'is_null');
          if (fl.op === 'like') return typeof v === 'string' && typeof fl.val === 'string' && sqlLike(v, fl.val);
          if (v === null || fl.val === null) return fl.op === 'ne' && v !== fl.val;
          const c = cmpS(v, fl.val);
          return fl.op === 'eq' ? c === 0 : fl.op === 'ne' ? c !== 0 : fl.op === 'lt' ? c < 0 : fl.op === 'le' ? c <= 0 : fl.op === 'gt' ? c > 0 : c >= 0;
        }))
        .sort((a, b) => {
          for (const o of q.orderBy ?? []) { const c = cmpS(a.fields[o.col] ?? null, b.fields[o.col] ?? null); if (c) return o.dir === 'asc' ? c : -c; }
          return cmpS(a.pk, b.pk);
        });
      const start = q.cursor ? Number(q.cursor) : 0, lim = q.limit ?? all.length;
      const items = structuredClone(all.slice(start, start + lim)), hasMore = start + items.length < all.length;
      return { kind: 'table', asOfSeq, items, totalExact: all.length, hasMore, nextCursor: hasMore ? String(start + items.length) : null };
    },
    async commit(req) {
      srv.commits.push(structuredClone(req));
      if (srv.beforeCommit) { const custom = await srv.beforeCommit(req); if (custom) return custom; }
      const sig = JSON.stringify([req.preconditions, req.ops]);
      const hit = srv.dedupe.get(req.clientOpId);
      if (hit) {
        if (hit.req !== sig) return { ok: false, kind: 'idempotency_conflict', message: 'E_IDEMPOTENCY_MISMATCH' };
        if (hit.status === 'committed') return { ok: true, headSeq: hit.seq!, clientOpId: req.clientOpId, deduped: true };
        if (hit.status === 'unknown') return { ok: false, kind: 'unknown', message: 'E_OP_UNKNOWN', sent: true };
        return { ok: false, kind: 'backend', message: hit.error ?? 'rejected', sent: true };
      }
      for (const p of req.preconditions) {
        if ('NodeVersion' in p) {
          const cur = srv.nodes.get(p.NodeVersion.id);
          if ((cur?.version ?? 0) !== p.NodeVersion.expected) {
            return { ok: false, kind: 'precondition', message: 'version mismatch', serverVersion: cur?.version ?? 0, serverNode: cur ? structuredClone(cur) : null };
          }
        } else if ('TableVersion' in p) {
          const cur = srv.rows.get(rKey(p.TableVersion.table, p.TableVersion.pk));
          if ((cur?.version ?? 0) !== p.TableVersion.expected) {
            return { ok: false, kind: 'precondition', message: 'row version mismatch', serverVersion: cur?.version ?? 0, serverRow: cur ? structuredClone(cur) : null };
          }
        } else if ('EdgeExists' in p) {
          const { src, dst, kind, exists } = p.EdgeExists;
          if ([...srv.edges.values()].some((e) => e.src === src && e.dst === dst && (kind == null || e.kind === kind)) !== exists) {
            return { ok: false, kind: 'precondition', message: 'edge mismatch' };
          }
        }
      }
      const { headSeq } = srv.serverCommit(req.ops, { clientOpId: req.clientOpId });
      srv.dedupe.set(req.clientOpId, { req: sig, status: 'committed', seq: headSeq });
      return { ok: true, headSeq, clientOpId: req.clientOpId };
    },
  };
  if (init?.enableProbe !== false) {
    srv.probeOp = async (_sid, id): Promise<OpProbeResult> => {
      srv.probes.push(id);
      const hit = srv.dedupe.get(id);
      if (!hit) return { status: 'not_found' };
      return { status: hit.status, ...(hit.seq != null ? { seq: hit.seq } : {}), ...(hit.error ? { error: hit.error } : {}) };
    };
  }
  return srv;
}

function findChrome(): string | null {
  for (const p of [process.env['CHROME_BIN'], '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser']) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

describe('clients/web/core/reactive.ts', () => {
  it('guarantees glitch-free diamonds, deep asymmetric DAGs, early cutoff, and lazy computed', () => {
    const a = signal(1);
    const b = computed(() => a.value * 2);
    const c = computed(() => a.value * 3);
    let dRuns = 0;
    const d = computed(() => { dRuns++; return `${b.value}:${c.value}`; });
    assert.equal(dRuns, 0);

    const seen: string[] = [];
    const stop = effect(() => { seen.push(d.value); });
    assert.deepEqual(seen, ['2:3']);
    assert.equal(dRuns, 1);
    a.value = 2;
    assert.deepEqual(seen, ['2:3', '4:6']);
    assert.equal(dRuns, 2);

    const s = signal(10);
    const m1 = computed(() => s.value + 1), m2 = computed(() => m1.value + 1), m3 = computed(() => m2.value + 1);
    const joinSeen: number[] = [];
    const stop2 = effect(() => { joinSeen.push(m3.value - s.value); });
    s.value = 20; s.value = 99;
    assert.deepEqual(joinSeen, [3, 3, 3]);

    const parity = computed(() => a.value % 2);
    let pRuns = 0;
    const stop3 = effect(() => { void parity.value; pRuns++; });
    a.value = 4; a.value = 6;
    assert.equal(pRuns, 1);
    a.value = 7;
    assert.equal(pRuns, 2);
    stop(); stop2(); stop3();
  });

  it('supports nested batch(), untrack(), cleanup ordering, createScope(), and forbids writes in computed', () => {
    const x = signal(1), y = signal(2);
    const log: string[] = [];
    const stop = effect(() => {
      const v = x.value + untrack(() => y.value);
      log.push(`run:${v}`);
      return () => log.push(`clean:${v}`);
    });
    y.value = 10;
    assert.deepEqual(log, ['run:3']);
    batch(() => {
      x.value = 5;
      batch(() => { x.value = 6; y.value = 20; });
      assert.deepEqual(log, ['run:3']);
    });
    assert.deepEqual(log, ['run:3', 'clean:3', 'run:26']);
    stop();
    assert.deepEqual(log, ['run:3', 'clean:3', 'run:26', 'clean:26']);

    const ac = new AbortController();
    let scopedRuns = 0, scopedCleaned = 0;
    createScope({ signal: ac.signal }).run(() => {
      effect(() => { void x.value; scopedRuns++; return () => { scopedCleaned++; }; });
    });
    assert.equal(scopedRuns, 1);
    ac.abort();
    x.value = 99;
    assert.equal(scopedRuns, 1);
    assert.equal(scopedCleaned, 1);
    assert.equal(getEventListeners(ac.signal, 'abort').length, 0);

    assert.throws(() => computed(() => { x.value = 123; return 1; }).value, (e: unknown) => (e as { code?: string }).code === 'E_SIGNAL_WRITE');
    assert.throws(() => computed(() => batch(() => 1)).value, (e: unknown) => (e as { code?: string }).code === 'E_SIGNAL_WRITE');
  });

  it('prunes stale branches, deduplicates A->B->A links (R1 #18), and drains siblings on ownerless throw (R1 #18)', () => {
    const flag = signal(true);
    let bWatched = 0;
    const a = signal('A'), b = signal('B', { onWatched: () => { bWatched++; }, onUnwatched: () => { bWatched--; } });
    let runs = 0;
    const stop = effect(() => { runs++; void (flag.value ? b.value : a.value); });
    assert.equal(bWatched, 1);
    flag.value = false;
    assert.equal(bWatched, 0);
    const before = runs;
    b.value = 'B2';
    assert.equal(runs, before);
    stop();

    let wCount = 0;
    const src = signal(1, { onWatched: () => { wCount++; }, onUnwatched: () => { wCount--; } });
    const mid = computed(() => src.value * 10);
    let dupRuns = 0;
    const stopDup = effect(() => { dupRuns++; void (src.value + mid.value + src.value); });
    assert.equal(wCount, 1);
    src.value = 2;
    assert.equal(dupRuns, 2);
    stopDup();
    assert.equal(wCount, 0);

    const trig = signal(0);
    const sibSeen: number[] = [];
    const s1 = effect(() => { if (trig.value > 0) throw new Error('boom'); });
    const s2 = effect(() => { sibSeen.push(trig.value); });
    assert.throws(() => { trig.value = 1; }, /boom/);
    assert.deepEqual(sibSeen, [0, 1]);
    assert.throws(() => { trig.value = 2; }, /boom/);
    assert.deepEqual(sibSeen, [0, 1, 2]);
    s1(); s2();
  });

  it('quarantines runaway 64-cycle and uncaught throws per BoundaryOwner + throws E_SIGNAL_CYCLE on computed cycle', () => {
    const errors: Array<[string, unknown]> = [];
    const badOwner: BoundaryOwner = { id: 'bad', onError: (e) => errors.push(['bad', e]) };
    const goodOwner: BoundaryOwner = { id: 'good', onError: (e) => errors.push(['good', e]) };
    const shared = signal(0), loop = signal(0);
    const goodSeen: number[] = [];
    const ac1 = new AbortController(), ac2 = new AbortController();
    createScope({ signal: ac1.signal, owner: badOwner }).run(() => {
      effect(() => { void loop.value; if (shared.value > 0) loop.value = loop.peek() + 1; });
    });
    createScope({ signal: ac2.signal, owner: goodOwner }).run(() => {
      effect(() => { goodSeen.push(shared.value); });
    });

    batch(() => { shared.value = 1; });
    assert.equal(errors.length, 1);
    assert.equal(errors[0]![0], 'bad');
    assert.ok(errors[0]![1] instanceof ReactiveCycleError && (errors[0]![1] as ReactiveCycleError).code === 'E_SIGNAL_CYCLE');
    shared.value = 2;
    assert.deepEqual(goodSeen, [0, 1, 2]);

    const throwOwner: BoundaryOwner = { id: 'thrower', onError: (e) => errors.push(['throw', e]) };
    let cleaned = 0;
    effect(() => { if (shared.value === 3) throw new Error('crash'); return () => { cleaned++; }; }, { owner: throwOwner });
    shared.value = 3;
    assert.equal(errors.length, 2);
    assert.ok(cleaned >= 1);
    assert.deepEqual(goodSeen, [0, 1, 2, 3]);

    const cyc: { value: number } = computed((): number => cyc.value + 1);
    assert.throws(() => cyc.value, (e: unknown) => e instanceof ReactiveCycleError && e.code === 'E_SIGNAL_CYCLE');
    ac1.abort(); ac2.abort();
  });

  it('keeps computed() over lazy state cells fresh and shares concurrent unwatched handles (R1 #5 & #6)', async () => {
    const srv = makeServer();
    const st = createState({ transport: srv });
    await st.ready;
    await flushAsync();

    const vf = st.nodeField<number>('n1', 'v');
    const doubled = computed(() => (vf.value ?? 0) * 2);
    assert.equal(doubled.value, 0);
    srv.serverCommit([{ PutNode: { id: 'n1', tags: ['item'], body: { v: 1 } } }]);
    assert.equal(doubled.value, 2);
    srv.serverCommit([{ PatchNode: { id: 'n1', patch: { v: 5 } } }]);
    assert.equal(doubled.value, 10);

    const seen: number[] = [];
    const stop1 = effect(() => { seen.push(doubled.value); });
    srv.serverCommit([{ PatchNode: { id: 'n1', patch: { v: 6 } } }]);
    assert.deepEqual(seen, [10, 12]);
    stop1();

    srv.serverCommit([{ PatchNode: { id: 'n1', patch: { v: 9 } } }]);
    const seen2: number[] = [];
    const stop2 = effect(() => { seen2.push(doubled.value); });
    assert.deepEqual(seen2, [18]);
    stop2();

    const hA = st.nodeField<number>('n1', 'v'), hB = st.nodeField<number>('n1', 'v');
    const sa: number[] = [], sb: number[] = [];
    const unA = effect(() => { sa.push(hA.value!); });
    const unB = effect(() => { sb.push(hB.value!); });
    srv.serverCommit([{ PatchNode: { id: 'n1', patch: { v: 10 } } }]);
    unA();
    srv.serverCommit([{ PatchNode: { id: 'n1', patch: { v: 11 } } }]);
    assert.deepEqual(sa, [9, 10]);
    assert.deepEqual(sb, [9, 10, 11]);
    unB();
    st.dispose();
  });

  it('survives 100,000 effect + nodeField + computed churn and self-abort with 0 leaks', async () => {
    const srv = makeServer();
    const st = createState({ transport: srv });
    await st.ready;
    srv.serverCommit([{ PutNode: { id: 'n1', tags: ['item'], body: { v: 1 } } }]);

    const sharedAbort = new AbortController();
    globalThis.gc?.();
    const baseHeap = process.memoryUsage().heapUsed;
    const src = signal(0);
    for (let i = 0; i < 100_000; i++) {
      const ac = new AbortController();
      const c = computed(() => src.value + (st.nodeField<number>('n1', `f${i & 63}`).value ?? 0));
      effect(() => { void c.value; }, { signal: ac.signal });
      ac.abort();
      assert.equal(getEventListeners(ac.signal, 'abort').length, 0);
      effect(() => { void src.value; }, { signal: sharedAbort.signal })();
    }
    const selfAc = new AbortController();
    effect(() => { void src.value; selfAc.abort(); }, { signal: selfAc.signal });
    assert.equal(getEventListeners(selfAc.signal, 'abort').length, 0);
    assert.equal(getEventListeners(sharedAbort.signal, 'abort').length, 0);
    globalThis.gc?.();
    const retained = process.memoryUsage().heapUsed - baseHeap;
    assert.ok(retained < 12 * 1024 * 1024, `retained ${retained}B >= 12MiB`);
    st.dispose();
  });

  it('reconciles keyed lists with LIS minimal moves, duplicate-key safety, and focus preservation', () => {
    const doc = new FakeDoc();
    const parent = doc.createElement('ul');
    const mk = (id: string) => { const el = doc.createElement('li'); el.id = id; el.textContent = id; return el; };

    reconcileKeyed(parent as unknown as Element, ['a', 'b', 'c', 'd', 'e'], (x) => x, (x) => mk(x) as unknown as Element);
    const byId = new Map(parent.children.map((c) => [c.id, c]));
    byId.get('c')!.focus();
    reconcileKeyed(parent as unknown as Element, ['e', 'a', 'b', 'c', 'd'], (x) => x, (x) => mk(x) as unknown as Element);
    assert.deepEqual(parent.children.map((c) => c.id), ['e', 'a', 'b', 'c', 'd']);
    assert.equal(parent.children.reduce((s, c) => s + c.moves, 0), 1);
    assert.equal(doc.activeElement, byId.get('c'));

    reconcileKeyed(parent as unknown as Element, ['a', 'a', 'c'], (x) => x, (x) => mk(x) as unknown as Element);
    assert.deepEqual(parent.children.map((c) => c.id), ['a', 'a', 'c']);
    assert.equal(doc.activeElement, byId.get('c'));

    reconcileKeyed(parent as unknown as Element, [], (x: string) => x, (x) => mk(x) as unknown as Element);
    assert.equal(parent.children.length, 0);
  });
});

describe('clients/web/core/queue.ts', () => {
  it('ingests 1,000-event burst with contiguous txSeq atomicity, coalesces P1 to 1 rAF, and prevents P0 stale reads', () => {
    const clk = makeClock();
    const q = createQueue({ host: clk.host });
    const sched = q.createEffectScheduler({ install: true });
    try {
      const count = signal(0);
      let renders = 0, lastRendered = -1;
      const stop = effect(() => { renders++; lastRendered = count.value; }, { lane: 'P1' });
      const ing = q.createIngestor<number>({
        onApply: (tx) => { count.value = tx.payload; },
        onGap: () => assert.fail('unexpected gap'),
      });
      for (let i = 1; i <= 1_000; i++) ing.push({ txSeq: i, payload: i });

      let p0Read = -1;
      q.schedule('P0', () => { p0Read = count.value; });
      q.flushP0();
      assert.equal(p0Read, 1_000);
      assert.equal(renders, 1);
      assert.equal(clk.frameCount(), 1);
      clk.runFrame();
      assert.equal(renders, 2);
      assert.equal(lastRendered, 1_000);
      stop();
    } finally {
      sched.detach();
      setEffectScheduler(null);
      q.dispose();
    }
  });

  it('reorders short txSeq gaps, drops duplicates, triggers onGap, and re-arms gapTimer on partial fill (R1 #13b)', () => {
    const clk = makeClock();
    const q = createQueue({ host: clk.host });
    const applied: number[] = [], gaps: Array<[number, number]> = [];
    const ing = q.createIngestor<number>({
      maxHoldMs: 500, maxBuffer: 4,
      onApply: (tx) => applied.push(tx.txSeq),
      onGap: (exp, hi) => gaps.push([exp, hi]),
    });

    ing.push({ txSeq: 2, payload: 2 });
    ing.push({ txSeq: 2, payload: 2 });
    assert.deepEqual(applied, []);
    clk.runTimers(500);
    assert.deepEqual(gaps, [[1, 2]]);

    ing.push({ txSeq: 4, payload: 4 });
    ing.push({ txSeq: 1, payload: 1 });
    ing.push({ txSeq: 1, payload: 1 });
    assert.deepEqual(applied, [1, 2]);
    assert.equal(ing.bufferedCount, 1);
    assert.ok(clk.timerCount() > 0);
    clk.runTimers(500);
    assert.deepEqual(gaps, [[1, 2], [3, 4]]);

    ing.reset(10);
    for (let s = 12; s <= 16; s++) ing.push({ txSeq: s, payload: s });
    assert.deepEqual(gaps.at(-1), [11, 16]);
    q.dispose();
  });

  it('enforces P1 6ms budget, pane RR + aging, hidden-tab & Safari P2 fallback, and safe re-entrant flushSync (R1 #13a)', () => {
    const clk = makeClock();
    const q = createQueue({ host: clk.host, frameBudgetMs: 6, starvationFrames: 3, hiddenFlushIntervalMs: 250 });
    const order: string[] = [];

    q.schedule('P1', () => { order.push('a1'); clk.advance(4); }, { paneId: 'a' });
    q.schedule('P1', () => { order.push('a2'); }, { paneId: 'a' });
    q.schedule('P1', () => { order.push('b1'); clk.advance(4); }, { paneId: 'b' });
    q.schedule('P1', () => { order.push('c1'); }, { paneId: 'c' });
    clk.runFrame();
    assert.deepEqual(order, ['a1', 'b1']);
    clk.runFrame();
    assert.deepEqual(order, ['a1', 'b1', 'c1', 'a2']);

    const qs = createQueue({ host: clk.host, frameBudgetMs: 6, starvationFrames: 3 });
    const sOrder: string[] = [];
    for (const pid of ['a', 'b', 'c']) for (let i = 0; i < 4; i++) qs.schedule('P1', () => { sOrder.push(pid); clk.advance(7); }, { paneId: pid });
    qs.schedule('P1', () => { sOrder.push('starved'); }, { paneId: 'd' });
    for (let f = 0; f < 4; f++) clk.runFrame();
    assert.deepEqual(sOrder, ['a', 'b', 'c', 'starved', 'a']);
    assert.equal(qs.stats().starvationPromotions, 1);
    qs.dispose();

    q.schedule('P1', () => order.push('dead'), { paneId: 'gone' });
    q.cancelPane('gone');
    q.schedule('P2', () => order.push('keep1'), { maxDepth: 1 });
    q.schedule('P2', () => order.push('drop2'), { maxDepth: 1, droppable: true });
    assert.equal(q.stats().dropped, 1);
    clk.runIdle(10);
    assert.ok(order.includes('keep1') && !order.includes('drop2') && !order.includes('dead'));

    clk.setHidden(true);
    let hidRan = 0;
    q.schedule('P1', () => { hidRan++; }, { key: 'k' });
    q.schedule('P1', () => { hidRan += 10; }, { key: 'k' });
    assert.equal(clk.frameCount(), 0);
    clk.runTimers(250);
    assert.equal(hidRan, 10);
    q.schedule('P1', () => { hidRan += 5; });
    clk.setHidden(false);
    assert.equal(hidRan, 15);

    const re: string[] = [];
    q.schedule('P1', () => { re.push('p1a'); q.flushSync(); });
    q.schedule('P1', () => { re.push('p1b'); });
    q.schedule('P2', () => { re.push('p2a'); q.flushSync(); });
    q.schedule('P2', () => { re.push('p2b'); });
    q.flushSync();
    assert.deepEqual(re, ['p1a', 'p2a', 'p2b', 'p1b']);

    const { requestIdleCallback: _, cancelIdleCallback: _c, ...noIdle } = clk.host;
    const q2 = createQueue({ host: noIdle, idleFallbackMs: 32 });
    let p2Ok = false;
    q2.schedule('P2', () => { p2Ok = true; });
    clk.runTimers(32);
    assert.equal(p2Ok, true);
    q.dispose(); q2.dispose();
  });
});

describe('clients/web/core/state.ts', () => {
  it('validates monotonic RFC 9562 UUIDv7, Store-exact normalizeTags (R1 #15), O(n*m) sqlLike (R1 #14), and RFC 7396 merge-patch', () => {
    const ids: string[] = [];
    for (let i = 0; i < 5_000; i++) ids.push(mintUuidV7(1_700_000_000_000));
    ids.push(mintUuidV7(1_600_000_000_000));
    for (let i = 0; i < ids.length; i++) {
      assert.match(ids[i]!, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
      if (i > 0) assert.ok(ids[i]! > ids[i - 1]!);
    }
    // Non-secure cleartext LAN HTTP origins (e.g. http://192.168.1.10:7700) omit
    // crypto.randomUUID while keeping crypto.getRandomValues.
    const prevCrypto = Object.getOwnPropertyDescriptor(globalThis, 'crypto');
    const realCrypto = globalThis.crypto;
    Object.defineProperty(globalThis, 'crypto', {
      configurable: true,
      value: { getRandomValues: <T extends ArrayBufferView>(buf: T): T => realCrypto.getRandomValues(buf) },
    });
    try {
      const a = mintUuidV7(Date.now());
      const b = mintUuidV7(Date.now());
      assert.match(a, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
      assert.match(b, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
      assert.ok(b > a);
      const lanState = createState({ transport: makeServer() });
      lanState.dispose();
    } finally {
      if (prevCrypto) Object.defineProperty(globalThis, 'crypto', prevCrypto);
    }
    assert.deepEqual(
      normalizeTags(['  Foo Bar ', '_internal', '.meta', 'scope:agent-1', 'channel:imp::demo', 'a:::b', 'x:', ':y', 'http://bad', '', 'x'.repeat(129), 'foo-bar']),
      ['.meta', '_internal', 'channel:imp::demo', 'foo-bar', 'scope:agent-1'],
    );
    const t0 = performance.now();
    assert.equal(sqlLike('a'.repeat(80), `${'%a'.repeat(30)}%b`), false);
    assert.ok(performance.now() - t0 < 50);
    assert.equal(sqlLike('100%_done', '100\\%\\_d%'), true);
    assert.equal(sqlLike('100X_done', '100\\%\\_d%'), false);
    assert.deepEqual(applyMergePatch({ a: 1, b: { c: 2, d: 3 } }, { b: { c: null, e: 4 }, f: [1, 2] }), { a: 1, b: { d: 3, e: 4 }, f: [1, 2] });
  });

  it('applies 0ms two-way overlay, holds acked until lastSeq >= ackSeq (0 flicker), updates outbox before cells (R1 #7), and isolates leaf fields', async () => {
    const srv = makeServer();
    const ac = new AbortController();
    srv.serverCommit([
      { PutNode: { id: 't1', tags: ['task'], body: { title: 'Init', status: 'todo', nested: { a: 1, b: 2 } } } },
      { TablePut: { table: 'metrics', pk: 'r1', values: { count: 1, label: 'ok' } } },
    ]);
    const st = createState({ transport: srv, storage: makeStorage() });
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    st.queryTable({ kind: 'table', table: 'metrics' }, { signal: ac.signal });
    await flushAsync();

    const titles: Array<string | undefined> = [], obLens: number[] = [];
    let statusFires = 0;
    effect(() => { titles.push(st.nodeField<string>('t1', 'title').value); obLens.push(st.outbox.peek().length); }, { signal: ac.signal });
    effect(() => { void st.nodeField<string>('t1', 'status').value; statusFires++; }, { signal: ac.signal });

    srv.holdSse = true;
    const p = st.mutate({ clientOpId: 'op-1', door: 'two-way', ops: [{ PatchNode: { id: 't1', patch: { title: 'Edited', nested: { a: null, c: 3 } } } }] });
    assert.equal(st.nodeField('t1', 'title').value, 'Edited');
    assert.deepEqual(st.nodeField('t1', 'nested').value, { b: 2, c: 3 });
    assert.equal(obLens.at(-1), 1);
    assert.equal(statusFires, 1);

    assert.equal((await p).status, 'acked');
    assert.equal(st.outbox.value[0]?.status, 'acked');
    assert.equal(st.nodeField('t1', 'title').value, 'Edited');
    srv.holdSse = false;
    srv.flushHeld();
    assert.equal(st.outbox.value.length, 0);
    assert.deepEqual(titles, ['Init', 'Edited']);
    assert.equal(statusFires, 1);

    await st.mutate({
      clientOpId: 'op-2', door: 'two-way',
      ops: [
        { TablePatch: { table: 'metrics', pk: 'r1', fields: { count: 42 } } },
        { AddTags: { id: 't1', tags: ['Urgent'] } },
        { PutEdge: { src: 't1', dst: 'node:t2', kind: 'blocks' } },
      ],
    });
    assert.equal(st.rowField('metrics', 'r1', 'count').value, 42);
    assert.deepEqual(st.node('t1').value?.tags, ['task', 'urgent']);
    assert.equal(st.edges('t1', 'out', 'blocks').value.length, 1);
    ac.abort(); st.dispose();
  });

  it('folds queued patches, annihilates create->patch->delete, freezes retries, and prevents R1 #9 baseSnapshot/null/tag bugs', async () => {
    const srv = makeServer();
    srv.serverCommit([{ PutNode: { id: 'doc', tags: ['keep'], body: { a: 1, x: { k1: 1, k2: 99 } } } }]);
    const st = createState({ transport: srv, storage: makeStorage(), retryBaseMs: 10 });
    const ac = new AbortController();
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    await flushAsync();

    srv.emit({ kind: 'status', state: 'offline' });
    const pC = st.mutate({ clientOpId: 'c1', door: 'two-way', ops: [{ PutNode: { id: 'tmp', tags: ['t'], body: { n: 1 } } }] });
    const pP = st.mutate({ clientOpId: 'c2', door: 'two-way', ops: [{ PatchNode: { id: 'tmp', patch: { n: 2 } } }] });
    assert.equal(st.nodeField('tmp', 'n').value, 2);
    const rD = await st.mutate({ clientOpId: 'c3', door: 'two-way', ops: [{ DeleteNode: { id: 'tmp' } }] });
    assert.equal(rD.status, 'acked');
    assert.equal((await pC).status, 'acked');
    assert.equal((await pP).status, 'acked');
    assert.equal(st.node('tmp').value, undefined);
    assert.equal(st.outbox.value.length, 0);

    const f1 = st.mutate({ clientOpId: 'f1', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { b: 'first' } } }] });
    const f2 = st.mutate({ clientOpId: 'f2', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { b: 'second' } } }] });
    assert.equal(st.outbox.value.length, 1);
    srv.serverCommit([{ PatchNode: { id: 'doc', patch: { b: 'first' } } }], { suppressSse: true });
    srv.emit({ kind: 'status', state: 'live' });
    assert.equal((await f1).status, 'conflict');
    assert.equal((await f2).status, 'conflict');
    assert.equal(srv.nodes.get('doc')!.body['b'], 'first');
    await st.resolveConflict('f1', 'take-server');

    srv.emit({ kind: 'status', state: 'offline' });
    const n1 = st.mutate({ clientOpId: 'n1', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { x: null } } }] });
    const n2 = st.mutate({ clientOpId: 'n2', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { x: { k1: 2 } } } }] });
    assert.equal(st.outbox.value.length, 2);
    srv.emit({ kind: 'status', state: 'live' });
    await Promise.all([n1, n2]);
    assert.deepEqual(srv.nodes.get('doc')!.body['x'], { k1: 2 });

    await st.mutate({ clientOpId: 'put-notags', door: 'two-way', ops: [{ PutNode: { id: 'doc', body: { a: 7 } } }] });
    assert.deepEqual(st.node('doc').value?.tags, ['keep']);

    let n = 0;
    srv.beforeCommit = (req) => (req.clientOpId === 'frz' && ++n === 1 ? { ok: false, kind: 'backend', message: '503', retryAfterMs: 5 } : undefined);
    assert.equal((await st.mutate({ clientOpId: 'frz', door: 'two-way', ops: [{ PatchNode: { id: 'doc', patch: { a: 8 } } }] })).status, 'acked');
    const sent = srv.commits.filter((c) => c.clientOpId === 'frz');
    assert.equal(sent.length, 2);
    assert.deepEqual(sent[0], sent[1]);
    ac.abort(); st.dispose();
  });

  it('auto-rebases disjoint 409s (nodes, tags, SQL-null rows R1 #11c) and resolves conflicts cleanly (R1 #12, #19d, #19e)', async () => {
    const srv = makeServer();
    srv.serverCommit([
      { PutNode: { id: 'c1', tags: ['card'], body: { title: 'V1', owner: 'alice', prio: 1 } } },
      { TablePut: { table: 't', pk: 'k1', values: { a: 'x', b: 1 } } },
    ]);
    const st = createState({ transport: srv, storage: makeStorage() });
    const ac = new AbortController();
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    st.queryTable({ kind: 'table', table: 't' }, { signal: ac.signal });
    await flushAsync();

    const draft = st.local('transient', 'draft', 'unsaved');
    srv.serverCommit([
      { PatchNode: { id: 'c1', patch: { owner: 'bob' } } },
      { TablePatch: { table: 't', pk: 'k1', fields: { b: 2 } } },
    ], { suppressSse: true });
    assert.equal((await st.mutate({ clientOpId: 'reb-1', door: 'two-way', ops: [{ PatchNode: { id: 'c1', patch: { title: 'V2' } } }] })).status, 'acked');
    assert.deepEqual(srv.nodes.get('c1')!.body, { title: 'V2', owner: 'bob', prio: 1 });
    assert.equal((await st.mutate({ clientOpId: 'reb-row', door: 'two-way', ops: [{ TablePatch: { table: 't', pk: 'k1', fields: { a: null } } }] })).status, 'acked');
    assert.equal(srv.rows.get('t:"k1"')!.fields['a'], null);

    srv.serverCommit([{ AddTags: { id: 'c1', tags: ['done'] } }], { suppressSse: true });
    assert.equal((await st.mutate({ clientOpId: 'conv-tag', door: 'two-way', ops: [{ AddTags: { id: 'c1', tags: ['done'] } }] })).status, 'acked');

    srv.serverCommit([{ PatchNode: { id: 'c1', patch: { title: 'Srv' } } }], { suppressSse: true });
    const conf = await st.mutate({ clientOpId: 'conf-1', door: 'two-way', ops: [{ PatchNode: { id: 'c1', patch: { title: 'Cli' } } }] });
    assert.equal(conf.status, 'conflict');
    assert.equal(st.nodeField('c1', 'title').value, 'Srv');
    assert.equal(draft.value, 'unsaved');
    await st.resolveConflict('conf-1', { merged: [{ PatchNode: { id: 'c1', patch: { title: 'Merged' } } }] });
    assert.equal(st.nodeField('c1', 'title').value, 'Merged');

    srv.serverCommit([{ DeleteNode: { id: 'c1' } }], { suppressSse: true });
    assert.equal((await st.mutate({ clientOpId: 'del-c', door: 'two-way', ops: [{ PatchNode: { id: 'c1', patch: { prio: 9 } } }] })).status, 'conflict');
    await st.resolveConflict('del-c', 'keep-mine');
    assert.deepEqual(srv.nodes.get('c1')!.body, { title: 'Merged', owner: 'bob', prio: 9 });
    assert.deepEqual(srv.nodes.get('c1')!.tags, ['card', 'done']);

    srv.serverCommit([{ PatchNode: { id: 'c1', patch: { title: 'S5' } } }], { suppressSse: true });
    assert.equal((await st.mutate({ clientOpId: 'off-c', door: 'two-way', ops: [{ PatchNode: { id: 'c1', patch: { title: 'C5' } } }] })).status, 'conflict');
    srv.emit({ kind: 'status', state: 'offline' });
    let unhandled = 0;
    const onRej = () => { unhandled++; };
    process.on('unhandledRejection', onRej);
    await st.resolveConflict('off-c', 'keep-mine');
    assert.equal(st.outbox.value[0]?.status, 'queued');
    ac.abort(); st.dispose();
    await flushAsync();
    process.off('unhandledRejection', onRej);
    assert.equal(unhandled, 0);
  });

  it('blocks causal dependents without HOL stall, rejects cycles, and rolls back dependent TablePut/PutEdge overlays (R1 #10)', async () => {
    const srv = makeServer();
    srv.serverCommit([{ PutNode: { id: 'b', tags: ['item'], body: { v: 1 } } }]);
    const st = createState({ transport: srv, storage: makeStorage() });
    const ac = new AbortController();
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    await flushAsync();

    srv.emit({ kind: 'status', state: 'offline' });
    srv.beforeCommit = (req) => (req.clientOpId === 'parent' ? { ok: false, kind: 'validation', message: 'bad' } : undefined);
    const pParent = st.mutate({ clientOpId: 'parent', door: 'two-way', ops: [{ PutNode: { id: 'a', body: { v: 1 } } }] });
    void st.mutate({
      clientOpId: 'child', door: 'two-way', dependsOn: ['parent'],
      ops: [{ TablePut: { table: 'rows', pk: 'new-1', values: { v: 42 } } }, { PutEdge: { src: 'b', dst: 'node:a', kind: 'rel' } }],
    }).catch(() => {});
    const pFree = st.mutate({ clientOpId: 'free', door: 'two-way', ops: [{ PatchNode: { id: 'b', patch: { v: 2 } } }] });

    const rowSeen: Array<number | undefined> = [], edgeSeen: number[] = [];
    effect(() => { rowSeen.push(st.rowField<number>('rows', 'new-1', 'v').value); }, { signal: ac.signal });
    effect(() => { edgeSeen.push(st.edges('b', 'out', 'rel').value.length); }, { signal: ac.signal });
    assert.deepEqual(rowSeen, [42]);
    assert.deepEqual(edgeSeen, [1]);

    await assert.rejects(
      st.mutate({ clientOpId: 'cyc', door: 'two-way', dependsOn: ['cyc'], ops: [{ PatchNode: { id: 'b', patch: { v: 3 } } }] }),
      (e: unknown) => e instanceof StateError && e.code === 'E_CYCLE_DEP',
    );
    srv.emit({ kind: 'status', state: 'live' });
    assert.equal((await pParent).status, 'failed');
    assert.equal((await pFree).status, 'acked');
    assert.equal(rowSeen.at(-1), undefined);
    assert.equal(edgeSeen.at(-1), 0);
    assert.ok(!srv.commits.some((c) => c.clientOpId === 'child'));
    ac.abort(); st.dispose();
  });

  it('enforces at-most-once one-way (E_OFFLINE_ONE_WAY, intent-only, unknown halt, probeOp, retryUnknown, 15m stale, >24h CAS)', async () => {
    let clock = 10_000;
    const srv = makeServer({ now: () => clock });
    srv.serverCommit([{ PutNode: { id: 'job', tags: ['job'], body: { state: 'idle' } } }]);
    const st = createState({ transport: srv, storage: makeStorage(), now: () => clock });
    const ac = new AbortController();
    await st.ready;
    st.query({ kind: 'nodes' }, { signal: ac.signal });
    await flushAsync();

    srv.emit({ kind: 'status', state: 'offline' });
    await assert.rejects(
      st.mutate({ clientOpId: 'ow-off', door: 'one-way', ops: [{ PatchNode: { id: 'job', patch: { state: 'run' } } }] }),
      (e: unknown) => e instanceof StateError && e.code === 'E_OFFLINE_ONE_WAY',
    );
    srv.emit({ kind: 'status', state: 'live' });

    let calls = 0;
    srv.beforeCommit = (req) => {
      if (req.clientOpId === 'ow-1') {
        calls++;
        srv.dedupe.set('ow-1', { req: 'x', status: 'committed', seq: srv.seq });
        return { ok: false, kind: 'network', message: 'dropped', sent: true };
      }
      if (req.clientOpId === 'ow-pre') return { ok: false, kind: 'network', message: 'unsent', sent: false };
      return undefined;
    };
    const p1 = st.mutate({ clientOpId: 'ow-1', door: 'one-way', ops: [{ PatchNode: { id: 'job', patch: { state: 'fired' } } }] });
    assert.equal(st.nodeField('job', 'state').value, 'idle');
    assert.equal((await p1).status, 'unknown');
    assert.equal(st.sync.value.unknownCount, 1);
    srv.emit({ kind: 'status', state: 'live' });
    await flushAsync();
    assert.equal(st.sync.value.unknownCount, 0);
    assert.equal(calls, 1);

    assert.equal((await st.mutate({ clientOpId: 'ow-pre', door: 'one-way', ops: [{ EmitEvent: { kind: 'p', target: 'job' } }] })).status, 'failed');
    st.dismissOp('ow-pre');
    assert.equal(st.outbox.value.length, 0);

    const srv2 = makeServer({ enableProbe: false, now: () => clock });
    srv2.serverCommit([{ PutNode: { id: 'old-n', body: { a: 1 } } }]);
    let once = true;
    srv2.beforeCommit = () => (once ? ((once = false), { ok: false, kind: 'unknown', message: 'prior boot', sent: true }) : undefined);
    const st2 = createState({ transport: srv2, storage: makeStorage(), now: () => clock });
    await st2.ready;
    await flushAsync();
    assert.equal((await st2.mutate({ clientOpId: 'ow-r', door: 'one-way', ops: [{ EmitEvent: { kind: 'g', target: 'x' } }] })).status, 'unknown');
    const retried = await st2.retryUnknown('ow-r');
    assert.equal(retried?.status, 'acked');
    assert.notEqual(retried?.clientOpId, 'ow-r');

    const oldStore = makeStorage({
      nodes: [structuredClone(srv2.nodes.get('old-n')!)],
      meta: { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: srv2.seq, lastTxSeq: srv2.txSeq, updatedAt: clock },
      outbox: [{
        clientOpId: 'tw-25h', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
        ops: [{ PatchNode: { id: 'old-n', patch: { a: 2 } } }], baseSnapshot: { 'node:old-n': { a: 1 } }, status: 'queued', attempts: 0, createdAt: clock,
      }],
    });
    clock += 25 * 3_600_000;
    const st3 = createState({ transport: srv2, storage: oldStore, now: () => clock });
    await st3.ready;
    await flushAsync();
    assert.ok((srv2.commits.find((c) => c.clientOpId === 'tw-25h')?.preconditions.length ?? 0) > 0);
    ac.abort(); st.dispose(); st2.dispose(); st3.dispose();
  });

  it('prevents cross-tab one-way double-fire (R1 #1), concurrent offline BC clobber/fake-ack & pre-hydrate wipe (R1 #2)', async () => {
    const srv = makeServer({ enableProbe: false });
    const bus = makeBus({ async: true });
    const locks = makeLocks();

    let release!: () => void;
    let posts = 0;
    srv.beforeCommit = async (req) => {
      if (req.clientOpId === 'ow-tab') {
        posts++;
        await new Promise<void>((r) => { release = r; });
        return { ok: false, kind: 'network', message: 'crash', sent: true };
      }
      return undefined;
    };
    const tabA = createState({ transport: srv, channelFactory: bus, locks });
    const tabB = createState({ transport: srv, channelFactory: bus, locks });
    await Promise.all([tabA.ready, tabB.ready]);
    await flushAsync();
    void tabA.mutate({ clientOpId: 'ow-tab', door: 'one-way', ops: [{ EmitEvent: { kind: 'deploy', target: 'p' } }] }).catch(() => {});
    await flushAsync();
    assert.equal(posts, 1);
    assert.equal(tabB.outbox.value[0]?.status, 'inflight');
    tabA.dispose();
    release();
    await flushAsync();
    srv.emit({ kind: 'status', state: 'live' });
    await flushAsync();
    assert.equal(posts, 1);
    assert.equal(tabB.outbox.value[0]?.status, 'unknown');
    tabB.dismissOp('ow-tab');
    srv.beforeCommit = undefined;

    const t1 = createState({ transport: srv, channelFactory: bus, locks });
    const t2 = createState({ transport: srv, channelFactory: bus, locks });
    await Promise.all([t1.ready, t2.ready]);
    await flushAsync();
    srv.emit({ kind: 'status', state: 'offline' });
    const p1 = t1.mutate({ clientOpId: 'off-1', door: 'two-way', ops: [{ PutNode: { id: 'x1', body: { v: 1 } } }] });
    const p2 = t2.mutate({ clientOpId: 'off-2', door: 'two-way', ops: [{ PutNode: { id: 'x2', body: { v: 2 } } }] });
    await flushAsync();
    assert.deepEqual(t1.outbox.value.map((e) => e.clientOpId).sort(), ['off-1', 'off-2']);
    assert.deepEqual(t2.outbox.value.map((e) => e.clientOpId).sort(), ['off-1', 'off-2']);
    srv.emit({ kind: 'status', state: 'live' });
    assert.equal((await p1).status, 'acked');
    assert.equal((await p2).status, 'acked');
    assert.ok(srv.nodes.has('x1') && srv.nodes.has('x2'));

    const durable = makeStorage({
      outbox: [{
        clientOpId: 'saved-1', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [],
        ops: [{ PutNode: { id: 'saved', body: { ok: true } } }], baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: 1_000,
      }],
    });
    const t3 = createState({ transport: srv, storage: durable, channelFactory: null });
    const earlyP = t3.mutate({ clientOpId: 'early-1', door: 'two-way', ops: [{ PutNode: { id: 'early', body: { ok: true } } }] });
    await Promise.all([t3.ready, earlyP]);
    await flushAsync();
    assert.ok(srv.nodes.has('saved') && srv.nodes.has('early'));
    t1.dispose(); t2.dispose(); t3.dispose();
  });

  it('handles atomic resync across onGap, compacted floor, failed read, store_changed & schema_changed (R1 #8a-#8e)', async () => {
    const srv = makeServer();
    srv.serverCommit([
      { PutNode: { id: 'n1', tags: ['item'], body: { name: 'One' } } },
      { PutEdge: { src: 'n1', dst: 'node:n2', kind: 'link' } },
      { TablePut: { table: 'kv', pk: 'k1', values: { v: 'a' } } },
    ]);
    const st = createState({ transport: srv, storage: makeStorage(), gapHoldMs: 10 });
    const ac = new AbortController();
    await st.ready;
    const q = st.query({ kind: 'nodes' }, { signal: ac.signal });
    const edgeLens: number[] = [], rowVals: Array<string | undefined> = [];
    effect(() => { edgeLens.push(st.edges('n1', 'out').value.length); }, { signal: ac.signal });
    effect(() => { rowVals.push(st.rowField<string>('kv', 'k1', 'v').value); }, { signal: ac.signal });
    await flushAsync();

    srv.serverCommit([{ PutNode: { id: 'n2', tags: ['item'], body: { name: 'Two' } } }], { suppressSse: true });
    const { delta: d3 } = srv.serverCommit([{ PutNode: { id: 'n3', tags: ['item'], body: { name: 'Three' } } }], { suppressSse: true });
    srv.emit({ ...d3, txSeq: srv.txSeq + 2 });
    await new Promise((r) => setTimeout(r, 30));
    await flushAsync();
    assert.deepEqual(q.value.items.map((n) => n.id).sort(), ['n1', 'n2', 'n3']);
    srv.serverCommit([{ PutNode: { id: 'n4', tags: ['item'], body: { name: 'Four' } } }]);
    assert.equal(q.value.items.length, 4);
    assert.equal(edgeLens.at(-1), 1);
    assert.equal(rowVals.at(-1), 'a');

    const prevSeq = st.sync.value.lastSeq;
    srv.failReads = true;
    srv.emit({ kind: 'resync', reason: 'gap_exceeded', headSeq: prevSeq + 5 });
    await flushAsync();
    assert.equal(st.sync.value.lastSeq, prevSeq);
    assert.equal(q.value.items.length, 4);
    assert.equal(q.value.completeness, 'partial-cache');
    srv.failReads = false;

    const draft = st.local('persisted', 'note', 'keep');
    srv.emit({ kind: 'status', state: 'offline' });
    const oldOp = st.mutate({ clientOpId: 'old-ep', door: 'two-way', ops: [{ PutNode: { id: 'ghost', body: { x: 1 } } }] });
    const commitsBefore = srv.commits.length;
    srv.resetDb('uid-2');
    srv.serverCommit([{ PutNode: { id: 'fresh', tags: ['item'], body: { name: 'Fresh' } } }], { suppressSse: true });
    srv.emit({ kind: 'hello', storeId: 'default', storeUid: 'uid-2', schemaVersion: 1, headSeq: srv.seq, lastTxSeq: srv.txSeq });
    assert.equal((await oldOp).status, 'conflict');
    await flushAsync();
    assert.equal(srv.commits.length, commitsBefore);
    assert.deepEqual(q.value.items.map((n) => n.id), ['fresh']);
    assert.equal(draft.value, 'keep');

    srv.eventsFloorSeq = srv.seq;
    const stCold = createState({ transport: srv });
    const qCold = stCold.query({ kind: 'nodes' }, { signal: ac.signal });
    await stCold.ready;
    await flushAsync();
    srv.serverCommit([{ PutNode: { id: 'post-compact', tags: ['item'], body: { name: 'PC' } } }]);
    assert.equal(qCold.value.items.length, 2);
    ac.abort(); st.dispose(); stCold.dispose();
  });

  it('maintains partial-cache honesty (R1 #19c), keyset loadMore, watched-field selectivity, pinned LRU & listener cleanup (R1 #17b)', async () => {
    const srv = makeServer();
    for (let i = 1; i <= 5; i++) srv.serverCommit([{ PutNode: { id: `i${i}`, tags: ['task'], body: { rank: i, note: `n${i}` } } }]);
    const seeded = makeStorage({
      meta: { storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, lastSeq: srv.seq, lastTxSeq: srv.txSeq, updatedAt: 100 },
      nodes: [structuredClone(srv.nodes.get('i1')!)],
    });
    srv.autoHello = false;
    const st = createState({ transport: srv, storage: seeded, maxRecords: 4, checkpointDebounceMs: 5 });
    const ac = new AbortController();
    const q = st.query({ kind: 'nodes', tags: ['task'], orderBy: { field: 'body.rank', dir: 'asc' }, limit: 2 }, { signal: ac.signal });
    assert.equal(q.value.completeness, 'loading');
    await st.ready;
    assert.equal(q.value.completeness, 'partial-cache');
    assert.equal(q.value.totalExact, null);

    srv.emit({ kind: 'hello', storeId: 'default', storeUid: 'uid-1', schemaVersion: 1, headSeq: srv.seq, lastTxSeq: srv.txSeq });
    await flushAsync();
    assert.equal(q.value.completeness, 'complete');
    assert.equal(q.value.totalExact, 5);
    assert.deepEqual(q.value.items.map((n) => n.id), ['i1', 'i2']);
    await q.value.loadMore();
    assert.deepEqual(q.value.items.map((n) => n.id), ['i1', 'i2', 'i3', 'i4']);

    srv.emit({ kind: 'status', state: 'offline' });
    assert.equal(q.value.completeness, 'stale-offline');
    assert.equal(q.value.totalExact, null);
    srv.emit({ kind: 'status', state: 'live' });

    const tq = st.queryTable({ kind: 'table', table: 'jobs', filters: [{ col: 'name', op: 'like', val: 'job%' }], orderBy: [{ col: 'prio', dir: 'asc' }] }, { signal: ac.signal });
    srv.serverCommit([{ TablePut: { table: 'jobs', pk: 1, values: { name: 'job-a', prio: 2, memo: 'm1' } } }]);
    await flushAsync();
    let emits = 0;
    const stopEmits = effect(() => { void tq.value; emits++; });
    srv.serverCommit([{ TablePatch: { table: 'jobs', pk: 1, fields: { memo: 'm2' } } }]);
    assert.equal(emits, 1);
    srv.serverCommit([{ TablePatch: { table: 'jobs', pk: 1, fields: { prio: 1 } } }]);
    assert.equal(emits, 2);

    const watchAc = new AbortController();
    effect(() => { void st.node('i1').value; }, { signal: watchAc.signal });
    srv.emit({ kind: 'status', state: 'offline' });
    void st.mutate({ clientOpId: 'pin-ob', door: 'two-way', ops: [{ PatchNode: { id: 'i2', patch: { note: 'pin' } } }] }).catch(() => {});
    for (let i = 10; i < 20; i++) srv.serverCommit([{ PutNode: { id: `extra-${i}`, tags: ['other'], body: { i } } }]);
    await st.flushCheckpoint();
    assert.ok(seeded.dump.nodes.some((n) => n.id === 'i1') && seeded.dump.nodes.some((n) => n.id === 'i2'));

    stopEmits();
    watchAc.abort();
    st.dispose();
    assert.equal(getEventListeners(ac.signal, 'abort').length, 0);
  });

  it('covers local {transient,persisted,url}, <2s reconnect mask (R1 #16), auth_required, uiUpdateAvailable & leak-free purgeAll() (R1 #3)', async () => {
    const srv = makeServer();
    srv.uiVersion = 'v2-hash';
    const bus = makeBus(), url = makeUrl({ tab: 'inbox' }), store = makeStorage();
    let purged = 0;
    const st = createState({
      transport: srv, storage: store, channelFactory: bus, url,
      currentUiVersion: 'v1-hash', reconnectMaskMs: 40, onPurge: () => { purged++; },
    });
    const peer = createState({ transport: srv, storage: makeStorage(), channelFactory: bus });
    await Promise.all([st.ready, peer.ready]);
    await flushAsync();
    assert.equal(st.sync.value.uiUpdateAvailable, 'v2-hash');

    const tr = st.local('transient', 'secret', 'none');
    const ps = st.local('persisted', 'theme', 'light');
    const peerPs = peer.local('persisted', 'theme', 'light');
    const u = st.local('url', 'tab', 'home');
    assert.equal(u.value, 'inbox');
    tr.value = 'token';
    ps.value = 'dark';
    assert.equal(peerPs.value, 'dark');
    assert.throws(() => computed(() => { ps.value = 'corrupt'; return 0; }).value);
    assert.equal(store.dump.localPersisted['theme'], 'dark');
    ps.value = 'light';
    assert.equal(peerPs.value, 'light');
    assert.equal('theme' in store.dump.localPersisted, false);
    ps.value = 'solar';
    u.value = 'settings';
    assert.equal(url.params.get('tab'), 'settings');
    url.write('tab', 'search'); url.pop();
    assert.equal(u.value, 'search');

    srv.emit({ kind: 'status', state: 'reconnecting', silent: true });
    assert.equal(st.sync.value.phase, 'live');
    await new Promise((r) => setTimeout(r, 25));
    srv.emit({ kind: 'status', state: 'reconnecting', silent: true });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(st.sync.value.phase, 'reconnecting');
    srv.emit({ kind: 'status', state: 'offline' });
    srv.emit({ kind: 'status', state: 'reconnecting', silent: true });
    assert.equal(st.sync.value.phase, 'reconnecting');

    srv.emit({ kind: 'status', state: 'auth_required' });
    assert.equal(st.sync.value.authRequired, true);
    await assert.rejects(
      st.mutate({ clientOpId: 'ow-auth', door: 'one-way', ops: [{ EmitEvent: { kind: 'x', target: 'y' } }] }),
      (e: unknown) => e instanceof StateError && e.code === 'E_AUTH_REQUIRED',
    );
    st.resumeAuth();
    await flushAsync();
    assert.equal(st.sync.value.phase, 'live');

    srv.emit({ kind: 'status', state: 'offline' });
    void st.mutate({
      clientOpId: 'opt-secret', door: 'two-way',
      ops: [{ PutNode: { id: 'only-opt', body: { pw: 's3cr3t' } } }, { TablePut: { table: 'sec', pk: 'k', values: { pw: 'r0w' } } }],
    }).catch(() => {});
    const pwSeen: Array<string | undefined> = [], rpwSeen: Array<string | undefined> = [];
    const ac = new AbortController();
    effect(() => { pwSeen.push(st.nodeField<string>('only-opt', 'pw').value); }, { signal: ac.signal });
    effect(() => { rpwSeen.push(st.rowField<string>('sec', 'k', 'pw').value); }, { signal: ac.signal });
    assert.equal(pwSeen.at(-1), 's3cr3t');
    assert.equal(rpwSeen.at(-1), 'r0w');

    await st.purgeAll();
    assert.equal(pwSeen.at(-1), undefined);
    assert.equal(rpwSeen.at(-1), undefined);
    assert.equal(tr.value, 'none');
    assert.equal(ps.value, 'light');
    assert.equal(u.value, 'home');
    assert.equal(url.params.has('tab'), false);
    assert.equal(store.writes.purge, 1);
    assert.equal(purged, 1);
    assert.equal(peerPs.value, 'light');
    ac.abort(); st.dispose(); peer.dispose();
  });

  it('verifies real DOM reconcileKeyed, rAF/idle queue, Web Locks, BroadcastChannel, URL & IndexedDB in headless Chrome', async (t) => {
    const chrome = findChrome();
    if (!chrome) {
      if (process.env['IMP_REQUIRE_CDP'] === '1') assert.fail('IMP_REQUIRE_CDP=1 but no Chrome binary found');
      t.skip('Chrome binary not available');
      return;
    }
    const distDir = resolve(dirname(fileURLToPath(import.meta.url)), '../core/dist');
    const html = `<!doctype html><meta charset="utf-8"><body><ul id="list"></ul><script type="module">
import { signal, computed, effect, batch, reconcileKeyed } from '/reactive.js';
import { createQueue } from '/queue.js';
import { createState, mintUuidV7 } from '/state.js';

function idbStorage(name) {
  const open = () => new Promise((ok, no) => {
    const r = indexedDB.open(name, 1);
    r.onupgradeneeded = () => r.result.createObjectStore('kv');
    r.onsuccess = () => ok(r.result);
    r.onerror = () => no(r.error);
  });
  const run = async (mode, fn) => {
    const db = await open();
    return new Promise((ok, no) => {
      const tx = db.transaction('kv', mode);
      const res = fn(tx.objectStore('kv'));
      tx.oncomplete = () => { db.close(); ok(res?.result); };
      tx.onerror = () => { db.close(); no(tx.error); };
    });
  };
  return {
    async load() {
      const d = (await run('readonly', (s) => s.get('dump'))) ?? {};
      return { meta: d.meta ?? null, nodes: d.nodes ?? [], rows: d.rows ?? [], edges: d.edges ?? [], outbox: d.outbox ?? [], localPersisted: d.local ?? {} };
    },
    saveOutbox: (outbox) => run('readwrite', (s) => { const g = s.get('dump'); g.onsuccess = () => s.put({ ...(g.result ?? {}), outbox }, 'dump'); }),
    saveLocal: (k, v) => run('readwrite', (s) => { const g = s.get('dump'); g.onsuccess = () => { const d = g.result ?? {}, l = { ...(d.local ?? {}) }; if (v === undefined) delete l[k]; else l[k] = v; s.put({ ...d, local: l }, 'dump'); }; }),
    saveCheckpoint: (cp) => run('readwrite', (s) => { const g = s.get('dump'); g.onsuccess = () => s.put({ ...(g.result ?? {}), ...cp }, 'dump'); }),
    clearRemoteCache: () => run('readwrite', (s) => { const g = s.get('dump'); g.onsuccess = () => s.put({ ...(g.result ?? {}), meta: null, nodes: [], rows: [], edges: [] }, 'dump'); }),
    purge: () => new Promise((ok) => { const r = indexedDB.deleteDatabase(name); r.onsuccess = r.onerror = r.onblocked = () => ok(); }),
    close() {},
  };
}

try {
  const ul = document.getElementById('list');
  const mk = (k) => { const li = document.createElement('li'); li.dataset.k = k; const inp = document.createElement('input'); inp.id = 'i-' + k; li.append(inp); return li; };
  reconcileKeyed(ul, ['a', 'b', 'c'], (x) => x, mk);
  const focusEl = document.getElementById('i-b');
  focusEl.focus();
  reconcileKeyed(ul, ['c', 'a', 'b'], (x) => x, mk);
  if (document.activeElement !== focusEl) throw new Error('lost focus');

  const q = createQueue();
  const s = signal(1), d = computed(() => s.value * 2);
  let effVal = 0;
  const stop = effect(() => { effVal = d.value; });
  batch(() => { s.value = 2; s.value = 5; });
  await new Promise((r) => q.schedule('P1', r));
  await new Promise((r) => q.schedule('P2', r));
  stop();
  if (effVal !== 10) throw new Error('bad effVal ' + effVal);

  let seq = 1;
  const nodes = new Map([['n1', { id: 'n1', tags: ['note'], owner: 'u', body: { text: 'hi' }, version: 1, updated_at: 1 }]]);
  const subs = new Set();
  const tr = {
    connect(c, cb, sig) {
      subs.add(cb); sig.addEventListener('abort', () => subs.delete(cb), { once: true });
      queueMicrotask(() => !sig.aborted && cb({ kind: 'hello', storeId: c.storeId, storeUid: 'u1', schemaVersion: 1, headSeq: seq, lastTxSeq: 1 }));
    },
    async read(_sid, rq) {
      if (rq.kind === 'node') return { kind: 'node', asOfSeq: seq, node: nodes.get(rq.id) ?? null };
      return { kind: 'nodes', asOfSeq: seq, items: [...nodes.values()], totalExact: nodes.size, hasMore: false, nextCursor: null };
    },
    async commit(req) {
      const p = req.ops[0].PatchNode, cur = nodes.get(p.id);
      const next = { ...cur, body: { ...cur.body, ...p.patch }, version: cur.version + 1, updated_at: 2 };
      nodes.set(p.id, next); seq++;
      for (const cb of subs) cb({ kind: 'delta', txSeq: seq, lastSeq: seq, echoedOpIds: [req.clientOpId], ops: [{ kind: 'patch_node', id: p.id, patch: p.patch, version: next.version, updated_at: 2 }] });
      return { ok: true, headSeq: seq };
    },
  };
  const dbName = 'imp-test-' + mintUuidV7();
  const st1 = createState({ transport: tr, storage: idbStorage(dbName), queue: q });
  const st2 = createState({ transport: tr, storage: idbStorage(dbName + '-2') });
  await Promise.all([st1.ready, st2.ready]);
  const ac = new AbortController();
  st1.query({ kind: 'nodes' }, { signal: ac.signal });
  await new Promise((r) => setTimeout(r, 20));
  const res = await st1.mutate({ clientOpId: mintUuidV7(), door: 'two-way', ops: [{ PatchNode: { id: 'n1', patch: { text: 'bye' } } }] });
  if (res.status !== 'acked' || st1.nodeField('n1', 'text').value !== 'bye') throw new Error('bad mutate');
  st1.local('persisted', 'k', 'init').value = 'saved';
  st1.local('url', 'view', 'list').value = 'grid';
  if (!location.search.includes('view=grid')) throw new Error('bad url');
  await new Promise((r) => setTimeout(r, 20));
  if (st2.local('persisted', 'k', 'init').value !== 'saved') throw new Error('bad BC');
  await st1.flushCheckpoint();
  ac.abort(); st1.dispose();

  const st3 = createState({ transport: { ...tr, connect() {} }, storage: idbStorage(dbName) });
  await st3.ready;
  const u3 = st3.local('url', 'view', 'list');
  if (st3.nodeField('n1', 'text').value !== 'bye' || st3.local('persisted', 'k', 'init').value !== 'saved' || u3.value !== 'grid') throw new Error('bad reload');
  await st3.purgeAll();
  if (location.search.includes('view=grid') || u3.value !== 'list') throw new Error('url not purged');
  st2.dispose(); st3.dispose(); q.dispose();
  await fetch('/__done?ok=1');
} catch (err) {
  await fetch('/__done?ok=0&err=' + encodeURIComponent(String(err?.stack ?? err)));
}
</script></body>`;

    let result: { ok: boolean; err?: string } | null = null;
    let resolveDone!: () => void;
    const doneP = new Promise<void>((r) => { resolveDone = r; });
    const server = createServer((req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (url.pathname === '/__done') {
        result = { ok: url.searchParams.get('ok') === '1', ...(url.searchParams.get('err') ? { err: url.searchParams.get('err')! } : {}) };
        res.writeHead(200, { connection: 'close' }).end('ok');
        resolveDone();
        return;
      }
      if (url.pathname === '/') { res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }).end(html); return; }
      const f = ['reactive.js', 'queue.js', 'idb.js', 'state_ops.js', 'state.js'].find((n) => url.pathname === `/${n}`);
      if (f) { res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' }).end(readFileSync(join(distDir, f))); return; }
      res.writeHead(404).end();
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    const port = (server.address() as { port: number }).port;
    const profile = mkdtempSync(join(process.env['SWARM_TMP_ROOT'] || tmpdir(), 'imp-core-chrome-'));
    const proc = spawn(chrome, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      `--user-data-dir=${profile}`, `http://127.0.0.1:${port}/`,
    ], { stdio: 'ignore' });
    const closed = new Promise<void>((r) => proc.once('close', () => r()));
    let toId: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        doneP,
        new Promise<never>((_, rej) => { toId = setTimeout(() => rej(new Error('Chrome timeout')), 15_000); }),
      ]);
      assert.deepEqual(result, { ok: true });
    } finally {
      clearTimeout(toId);
      proc.kill('SIGKILL');
      await closed;
      server.close();
      rmSync(profile, { recursive: true, force: true });
    }
  });

  it('covers R2 P1 #1-#4: P0/P1 epoch flushes, self-write re-runs & cycle cap, >maxLaneDepth effect coalescing, starvation cancel & ingestor cap', () => {
    const ac = new AbortController();

    // R2 #1: signal writes inside P0 tasks and P1-scheduled effects flush downstream effects & detect cycles.
    const clk = makeClock();
    const q1 = createQueue({ host: clk.host });
    const s = signal(0), log: number[] = [];
    effect(() => { log.push(s.value); }, { signal: ac.signal });
    q1.schedule('P0', () => { s.value = 1; });
    q1.flushP0();
    assert.deepEqual(log, [0, 1]);

    const q2 = createQueue({ host: clk.host });
    const sch = q2.createEffectScheduler({ install: true });
    const a = signal(0), b = signal(0), blog: number[] = [];
    effect(() => { b.value = a.value * 10; }, { signal: ac.signal });
    effect(() => { blog.push(b.value); }, { signal: ac.signal });
    q2.flushSync();
    assert.deepEqual(blog, [0]);
    a.value = 2;
    q2.flushSync();
    assert.deepEqual(blog, [0, 20]);

    const cycleErrs: unknown[] = [];
    const owner = { id: 'cyc', onError: (e: unknown) => cycleErrs.push(e) };
    const loop = signal(0);
    effect(() => { loop.value = loop.value + 1; }, { signal: ac.signal, owner });
    q2.flushSync();
    assert.equal(cycleErrs.length, 1);
    assert.ok(cycleErrs[0] instanceof ReactiveCycleError);
    sch.detach();
    q1.dispose();
    q2.dispose();

    // R2 #2: initial self-write, batched self-write, and infinite initial self-write cycle detection.
    const sInit = signal(0), initLog: number[] = [];
    effect(() => { const v = sInit.value; initLog.push(v); if (v === 0) sInit.value = 1; }, { signal: ac.signal });
    assert.deepEqual(initLog, [0, 1]);

    const sBatch = signal(0), batchLog: number[] = [];
    effect(() => {
      const v = sBatch.value;
      batchLog.push(v);
      if (v === 1) batch(() => { sBatch.value = 2; });
    }, { signal: ac.signal });
    sBatch.value = 1;
    assert.deepEqual(batchLog, [0, 1, 2]);

    const inf = signal(0);
    assert.throws(() => effect(() => { inf.value = inf.value + 1; }, { signal: ac.signal }), ReactiveCycleError);

    // R2 P2: onWatched init() sets l.v = s.v so a CHECK pass does NOT spuriously recompute c.
    let cRuns = 0;
    const gate = signal(0), zero = computed(() => gate.value * 0);
    const lazy = signal(0, { onWatched: (init) => init(7) });
    const c = computed(() => { cRuns++; return lazy.value + zero.value; });
    const cSeen: number[] = [];
    effect(() => { cSeen.push(c.value); }, { signal: ac.signal });
    assert.deepEqual(cSeen, [7]);
    const afterInit = cRuns;
    gate.value = 1;
    assert.equal(cRuns, afterInit);
    assert.deepEqual(cSeen, [7]);

    // R2 #3: > maxLaneDepth unbatched writes coalesce per effect without evicting sibling dirty effects.
    const q3 = createQueue({ host: clk.host, maxLaneDepth: 64 });
    const sch3 = q3.createEffectScheduler({ install: true });
    const s1 = signal(0), s2 = signal(0);
    let e1v = 0, e2v = 0;
    effect(() => { e1v = s1.value; }, { signal: ac.signal });
    effect(() => { e2v = s2.value; }, { signal: ac.signal });
    s2.value = 99;
    for (let i = 1; i <= 500; i++) s1.value = i;
    q3.flushSync();
    assert.deepEqual({ e1v, e2v, dropped: q3.stats().dropped }, { e1v: 500, e2v: 99, dropped: 0 });
    sch3.detach();
    q3.dispose();

    // R2 #4: starved-pane promotion loop survives sibling cancelPane() and task abort mid-drain.
    const q4 = createQueue({ host: clk.host, frameBudgetMs: 6, starvationFrames: 1 });
    const ran: string[] = [];
    q4.schedule('P1', () => { ran.push('C'); clk.advance(10); }, { paneId: 'C' });
    q4.schedule('P1', () => { ran.push('A'); q4.cancelPane('B'); }, { paneId: 'A' });
    q4.schedule('P1', () => { ran.push('B'); }, { paneId: 'B' });
    clk.runFrame();
    clk.runFrame();
    assert.deepEqual(ran, ['C', 'A']);

    // R2 P2: createIngestor buffer strictly capped at maxBuffer under sustained gap flood.
    let gapCalls = 0;
    const ing = q4.createIngestor<number>({ maxBuffer: 4, onApply: () => {}, onGap: () => { gapCalls++; } });
    for (let i = 2; i <= 200; i++) ing.push({ txSeq: i, payload: i });
    assert.equal(ing.bufferedCount, 4);
    assert.equal(gapCalls, 1);
    q4.dispose();
    ac.abort();
  });

  it('covers R2 P1 #5-#9 & P2s: cross-tab BC requeue/dismiss, schema_changed no-txSeq, network/auth unstall, post-purge & >24h freeze, selectors & local null', async () => {
    const ac = new AbortController();
    const tick = (ms = 5) => new Promise<void>((r) => setTimeout(r, ms));

    // R2 #5a & #5b: cross-tab BC requeue replaces slot (0 duplicates) and take-server/dismiss clears sibling tab + IDB.
    {
      const srv = makeServer();
      srv.serverCommit([{ PutNode: { id: 'doc', tags: ['t'], body: { title: 'v1' } } }]);
      const bus = makeBus(), storeA = makeStorage(), storeB = makeStorage();
      const tabA = createState({ transport: srv, storage: storeA, channelFactory: bus, url: null });
      const tabB = createState({ transport: srv, storage: storeB, channelFactory: bus, url: null });
      await Promise.all([tabA.ready, tabB.ready]);
      // Load 'doc' v1 into tabA, then bump server silently to v2 so PatchNode(expected:1) hits CAS conflict.
      const qA = tabA.query({ kind: 'nodes' }, { signal: ac.signal });
      await tick(10);
      assert.equal(qA.value.items.length, 1);
      srv.serverCommit([{ PutNode: { id: 'doc', tags: ['t'], body: { title: 'server-v2' } } }], { suppressSse: true });
      const c1 = await tabA.mutate({ clientOpId: 'op1', door: 'two-way', dependsOn: [], ops: [{ PatchNode: { id: 'doc', patch: { title: 'mine' } } }] });
      assert.equal(c1.status, 'conflict');
      await tick();
      assert.deepEqual(tabB.outbox.value.map((e) => [e.clientOpId, e.status]), [['op1', 'conflict']]);
      srv.beforeCommit = () => ({ ok: false, kind: 'network', message: 'offline', retryAfterMs: 25 });
      const kmP = tabA.resolveConflict('op1', 'keep-mine');
      await tick();
      assert.equal(tabA.outbox.value.length, 1);
      assert.equal(tabB.outbox.value.length, 1);
      assert.equal(tabB.outbox.value[0]!.clientOpId, tabA.outbox.value[0]!.clientOpId);
      assert.equal(tabB.outbox.value[0]!.status, 'queued');
      const dumpedB = await storeB.load();
      assert.equal(dumpedB.outbox.length, 1);

      // Re-enable commits -> auto-retry clears Tab A & Tab B; then conflict again & resolveConflict('take-server') clears Tab B & IDB.
      srv.beforeCommit = undefined;
      await kmP;
      await tick(40);
      assert.equal(tabA.outbox.value.length, 0);
      assert.equal(tabB.outbox.value.length, 0);
      srv.serverCommit([{ PutNode: { id: 'doc', tags: ['t'], body: { title: 'server-v4' } } }], { suppressSse: true });
      const c2 = await tabA.mutate({ clientOpId: 'op2', door: 'two-way', dependsOn: [], ops: [{ PatchNode: { id: 'doc', patch: { title: 'mine2' } } }] });
      assert.equal(c2.status, 'conflict');
      await tick();
      await tabA.resolveConflict('op2', 'take-server');
      await tick();
      assert.equal(tabA.outbox.value.length, 0);
      assert.equal(tabB.outbox.value.length, 0);
      assert.equal((await storeB.load()).outbox.length, 0);

      // dismissOp on failed op clears Tab B & IDB.
      srv.beforeCommit = () => ({ ok: false, kind: 'permission', message: 'denied' });
      const f1 = await tabA.mutate({ clientOpId: 'op3', door: 'two-way', dependsOn: [], ops: [{ PatchNode: { id: 'doc', patch: { title: 'x' } } }] });
      srv.beforeCommit = undefined;
      assert.equal(f1.status, 'failed');
      await tick();
      assert.equal(tabB.outbox.value.length, 1);
      tabA.dismissOp('op3');
      await tick();
      assert.equal(tabB.outbox.value.length, 0);
      assert.equal((await storeB.load()).outbox.length, 0);
      tabA.dispose();
      tabB.dispose();
    }

    // R2 #6: schema_changed resync AND hello without lastTxSeq adopt schemaVersion without reconnect loop.
    {
      let connects = 0, serverSchema = 1, clears = 0;
      const seenSchemas: Array<number | null | undefined> = [];
      let emit!: (ev: InboundSyncEvent) => void;
      const storage = makeStorage();
      const origClear = storage.clearRemoteCache.bind(storage);
      storage.clearRemoteCache = async () => { clears++; return origClear(); };
      const tr: SyncTransport = {
        connect(cursor, onEvent) {
          seenSchemas.push(cursor.schemaVersion);
          if (++connects > 10) return;
          emit = onEvent;
          if ((cursor.schemaVersion ?? 1) !== serverSchema) {
            onEvent({ kind: 'resync', reason: 'schema_changed', schemaVersion: serverSchema, headSeq: 5 });
          } else {
            onEvent({ kind: 'hello', storeUid: 'u1', schemaVersion: serverSchema, headSeq: serverSchema === 1 ? 1 : 5 });
          }
        },
        read: async () => ({
          kind: 'nodes', asOfSeq: serverSchema === 1 ? 1 : 5, hasMore: false, nextCursor: null, totalExact: 1,
          items: [{ id: 's1', tags: ['t'], owner: 'u', body: { v: serverSchema }, version: serverSchema, updated_at: serverSchema }],
        }),
        commit: async () => ({ ok: true, headSeq: 6, deduped: false }),
      };
      const st = createState({ transport: tr, storage, schemaVersion: 1, channelFactory: null, url: null });
      await st.ready;
      const q = st.query({ kind: 'nodes' }, { signal: ac.signal });
      await tick(10);
      assert.equal(connects, 1);
      // Server bumps schema to 2 and emits resync without lastTxSeq -> single reconnect with schemaVersion=2.
      serverSchema = 2;
      emit({ kind: 'resync', reason: 'schema_changed', schemaVersion: 2, headSeq: 5 });
      await tick(20);
      assert.equal(connects, 2);
      assert.deepEqual(seenSchemas, [1, 2]);
      assert.equal(clears, 1);
      assert.equal(q.value.items[0]?.body['v'], 2);
      assert.equal(st.sync.value.phase, 'live');
      // Server bumps schema to 3 via hello without lastTxSeq -> adopts schemaVersion=3 in 0 extra reconnects.
      serverSchema = 3;
      emit({ kind: 'hello', storeUid: 'u1', schemaVersion: 3, headSeq: 9 });
      await tick(20);
      assert.equal(connects, 2);
      assert.equal(clears, 2);
      await st.flushCheckpoint();
      assert.equal((await storage.load()).meta?.schemaVersion, 3);
      // Resync without schemaVersion field also terminates in 0 extra reconnects.
      emit({ kind: 'resync', reason: 'schema_changed', headSeq: 9 });
      await tick(20);
      assert.equal(connects, 2);
      st.dispose();
    }

    // R2 #7a (transient network commit retry while SSE stays live) & #7b (one-way auth_required sent:false resumes cleanly).
    {
      let commitCalls = 0, connects = 0;
      let emit!: (ev: InboundSyncEvent) => void;
      const tr: SyncTransport = {
        connect(_c, onEvent) { connects++; emit = onEvent; onEvent({ kind: 'hello', storeUid: 'u1', headSeq: 1 }); },
        read: async () => ({ kind: 'nodes', asOfSeq: 1, hasMore: false, nextCursor: null, totalExact: 0, items: [] }),
        async commit() {
          const n = ++commitCalls;
          if (n === 1) return { ok: false, kind: 'network', message: 'blip', retryAfterMs: 5 };
          if (n === 2) return { ok: true, headSeq: 2, deduped: false };
          if (n === 3) return { ok: false, kind: 'auth_required', message: '401', sent: false };
          return { ok: true, headSeq: 3, deduped: false };
        },
      };
      const st = createState({ transport: tr, channelFactory: null, url: null });
      await st.ready;
      const r1 = await st.mutate({ door: 'two-way', dependsOn: [], ops: [{ PutNode: { id: 'n1', body: { x: 1 } } }] });
      assert.equal(r1.status, 'acked');
      assert.equal(commitCalls, 2);
      assert.equal(connects, 1);
      emit({ kind: 'delta', txSeq: 1, lastSeq: 2, ops: [] });

      const owP = st.mutate({ clientOpId: 'ow-auth', door: 'one-way', dependsOn: [], ops: [{ PutNode: { id: 'act', body: { go: true } } }] });
      await tick(10);
      assert.equal(st.sync.value.authRequired, true);
      assert.deepEqual(st.outbox.value.map((e) => [e.status, e.attempts]), [['queued', 0]]);
      st.resumeAuth();
      const owRes = await owP;
      assert.equal(owRes.status, 'acked');
      assert.equal(commitCalls, 4);
      assert.ok(emit);
      st.dispose();
    }

    // R2 #8a (resync before purgeAll cannot resurrect state/connect) & #8b (>24h auto-CAS preserves frozen retry identity on attempts >= 1).
    {
      let connects = 0, clock = 1_000;
      let emit!: (ev: InboundSyncEvent) => void;
      const seenCommits: Array<{ id: string; pre: readonly unknown[]; ops: readonly unknown[] }> = [];
      const tr: SyncTransport = {
        connect(_c, onEvent) { connects++; emit = onEvent; onEvent({ kind: 'hello', storeUid: 'u1', headSeq: 1 }); },
        read: async () => ({
          kind: 'nodes', asOfSeq: 5, hasMore: false, nextCursor: null, totalExact: 1,
          items: [{ id: 'n1', tags: [], owner: 'u', body: { a: 1 }, version: 1, updated_at: 1 }],
        }),
        async commit(req) {
          seenCommits.push({ id: req.clientOpId, pre: req.preconditions, ops: req.ops });
          if (seenCommits.length === 1) { clock += 86_400_005; return { ok: false, kind: 'backend', message: 'busy', retryAfterMs: 0 }; }
          return { ok: true, headSeq: 2, deduped: false };
        },
      };
      const st = createState({ transport: tr, now: () => clock, channelFactory: null, url: null });
      await st.ready;
      emit({ kind: 'delta', txSeq: 1, lastSeq: 1, ops: [{ kind: 'put_node', node: { id: 'n1', tags: [], owner: 'u', body: { a: 1 }, version: 1, updated_at: 1 } }] });
      const mutableBody: Record<string, JsonValue> = { a: 2 };
      const mutP = st.mutate({ clientOpId: 'op-24h', door: 'two-way', dependsOn: [], preconditions: [], ops: [{ PatchNode: { id: 'n1', patch: mutableBody } }] });
      mutableBody['a'] = 999; // R2 P2: caller post-mutate mutation cannot tamper frozen ops
      const done = await mutP;
      assert.equal(done.status, 'acked');
      assert.deepEqual(seenCommits, [
        { id: 'op-24h', pre: [], ops: [{ PatchNode: { id: 'n1', patch: { a: 2 } } }] },
        { id: 'op-24h', pre: [], ops: [{ PatchNode: { id: 'n1', patch: { a: 2 } } }] },
      ]);

      emit({ kind: 'resync', reason: 'cursor_ahead', headSeq: 5 });
      await st.purgeAll();
      await tick(20);
      assert.equal(connects, 1);
      assert.equal(st.sync.value.lastSeq, 0);
      assert.equal(st.sync.value.phase, 'offline');
      st.dispose();
    }

    // R2 #9 (persisted null, edges '' vs all, DeleteNode edge invalidation, updated_at re-sort).
    {
      const srv = makeServer();
      srv.nodes.set('a', { id: 'a', tags: ['t'], owner: 'u', body: { title: 'A' }, version: 1, updated_at: 10 });
      srv.nodes.set('b', { id: 'b', tags: ['t'], owner: 'u', body: { title: 'B' }, version: 1, updated_at: 20 });
      const storage = makeStorage();
      const st = createState({ transport: srv, storage, channelFactory: null, url: null });
      await st.ready;

      // Persisted null is preserved (including across restart), not reverted to fallback.
      const pref = st.local<string | null>('persisted', 'nullable', 'default');
      assert.equal(pref.value, 'default');
      pref.value = null;
      assert.equal(pref.value, null);
      await tick();
      const stReload = createState({ transport: srv, storage, channelFactory: null, url: null });
      await stReload.ready;
      assert.equal(stReload.local<string | null>('persisted', 'nullable', 'default').value, null);
      stReload.dispose();

      // URL-scoped null fallback round-trips string (incl. numeric '123' & 'null') <-> null bijectively.
      const urlAd = makeUrl();
      const stUrl = createState({ transport: srv, channelFactory: null, url: urlAd });
      await stUrl.ready;
      const uSel = stUrl.local<string | null>('url', 'sel', null);
      assert.equal(uSel.value, null);
      uSel.value = '123';
      const stUrl2 = createState({ transport: srv, channelFactory: null, url: urlAd });
      assert.strictEqual(stUrl2.local<string | null>('url', 'sel', null).value, '123');
      stUrl2.dispose();
      uSel.value = null;
      assert.equal(urlAd.read('sel'), null);
      urlAd.write('sel', 'xyz');
      urlAd.pop();
      assert.equal(uSel.value, 'xyz');
      urlAd.write('sel', null);
      urlAd.pop();
      assert.equal(uSel.value, null);
      stUrl.dispose();

      // edges(id, 'out') vs edges(id, 'out', '') do not collide.
      srv.emit({ kind: 'delta', txSeq: 1, lastSeq: 1, ops: [
        { kind: 'put_edge', edge: { src: 'a', dst: 'node:b', kind: '', created_at: 1 } },
        { kind: 'put_edge', edge: { src: 'a', dst: 'node:b', kind: 'rel', created_at: 2 } },
      ] });
      let allCnt = -1, emptyCnt = -1, inCnt = -1;
      effect(() => { allCnt = st.edges('a', 'out').value.length; }, { signal: ac.signal });
      effect(() => { emptyCnt = st.edges('a', 'out', '').value.length; }, { signal: ac.signal });
      effect(() => { inCnt = st.edges('b', 'in').value.length; }, { signal: ac.signal });
      assert.deepEqual({ allCnt, emptyCnt, inCnt }, { allCnt: 2, emptyCnt: 1, inCnt: 2 });

      // Default query({ kind: 'nodes' }) re-sorts when updated_at bumps without body/tag change.
      const q = st.query({ kind: 'nodes' }, { signal: ac.signal });
      await tick(10);
      assert.deepEqual(q.value.items.map((n) => n.id), ['b', 'a']);
      srv.emit({ kind: 'delta', txSeq: 2, lastSeq: 2, ops: [
        { kind: 'put_node', node: { id: 'a', tags: ['t'], owner: 'u', body: { title: 'A' }, version: 2, updated_at: 30 } },
      ] });
      assert.deepEqual(q.value.items.map((n) => n.id), ['a', 'b']);

      // Optimistic DeleteNode immediately invalidates watched outgoing & incoming edges() cells.
      srv.beforeCommit = () => ({ ok: false, kind: 'network', message: 'hold', retryAfterMs: 500 });
      void st.mutate({ door: 'two-way', dependsOn: [], ops: [{ DeleteNode: { id: 'a' } }] }).catch(() => {});
      await tick();
      assert.deepEqual({ allCnt, emptyCnt, inCnt }, { allCnt: 0, emptyCnt: 0, inCnt: 0 });
      st.dispose();
    }

    // R2 P2 bundle: channelFactory:null isolation, hasMore on page-1 delete, query during resync, filtered queryTable + row resync,
    // pre-hydrate local('persisted') precedence, Object.prototype key safety, cross-node serverNode:null & stale omitted serverRow.
    {
      const srv = makeServer();
      for (let i = 1; i <= 4; i++) {
        srv.serverCommit([{ TablePut: { table: 'jobs', pk: i, values: { kind: i <= 3 ? 'a' : 'b', name: `j${i}` } } }], { suppressSse: true });
      }
      const s1 = createState({ transport: srv, channelFactory: null, url: null });
      const s2 = createState({ transport: srv, channelFactory: null, url: null });
      await Promise.all([s1.ready, s2.ready]);
      s1.local('persisted', 'iso', 0).value = 42;
      await tick(10);
      assert.equal(s2.local('persisted', 'iso', 0).value, 0);

      // Page-1 delete keeps hasMore=true; filtered queryTable + standalone row(jobs, 4) both survive resync.
      const qt = s1.queryTable({ kind: 'table', table: 'jobs', filters: [{ col: 'kind', op: 'eq', val: 'a' }], limit: 1 }, { signal: ac.signal });
      let row4: string | undefined;
      effect(() => { row4 = s1.rowField<string>('jobs', 4, 'name').value; }, { signal: ac.signal });
      await tick(15);
      assert.equal(qt.value.hasMore, true);
      srv.serverCommit([{ TableDelete: { table: 'jobs', pk: 1 } }]);
      assert.equal(qt.value.hasMore, true);
      srv.emit({ kind: 'resync', reason: 'cursor_ahead', headSeq: srv.seq, lastTxSeq: srv.txSeq });
      const qMid = s1.query({ kind: 'nodes' }, { signal: ac.signal }); // created while resync in flight
      await tick(20);
      assert.equal(row4, 'j4');
      assert.equal(qMid.value.completeness, 'complete');

      // Object.prototype key safety (toString) + empty-string field selector.
      const protoPatch = JSON.parse('{"toString":"ok","":"empty-key","safe":1}') as JsonObject;
      await s1.mutate({ door: 'two-way', dependsOn: [], ops: [{ PutNode: { id: 'p', tags: [], body: { safe: 1 } } }] });
      await s1.mutate({ door: 'two-way', dependsOn: [], ops: [{ PatchNode: { id: 'p', patch: protoPatch } }] });
      assert.equal(s1.nodeField<string>('p', '').peek(), 'empty-key');
      assert.equal(s1.nodeField<string>('p', 'toString').peek(), 'ok');

      // Cross-node EdgeExists precondition returning serverNode:null must not delete existing node 'p'.
      srv.beforeCommit = () => ({ ok: false, kind: 'precondition', message: 'edge missing', serverNode: null });
      const cEdge = await s1.mutate({
        door: 'two-way', dependsOn: [],
        preconditions: [{ EdgeExists: { src: 'x', dst: 'node:y', kind: 'k', expected: true } }],
        ops: [{ PatchNode: { id: 'p', patch: { safe: 2 } } }],
      });
      assert.equal(cEdge.status, 'conflict');
      assert.equal(s1.node('p').peek()?.body['safe'], 1);

      // Stale omitted serverRow with higher serverVersion conflicts instead of silently acking as converged.
      srv.beforeCommit = () => ({ ok: false, kind: 'precondition', message: 'row cas', serverVersion: 9 });
      const cRow = await s1.mutate({
        door: 'two-way', dependsOn: [],
        ops: [{ TablePatch: { table: 'jobs', pk: 4, fields: { name: 'j4' } } }],
      });
      assert.equal(cRow.status, 'conflict');
      assert.equal(cRow.conflict?.serverVersion, 9);
      srv.beforeCommit = undefined;

      // Pre-hydrate local('persisted') write is not clobbered by stale IDB load.
      const stStore = makeStorage();
      await stStore.saveLocal('theme', 'stale-idb');
      const s3 = createState({ transport: srv, storage: stStore, channelFactory: null, url: null });
      const th = s3.local('persisted', 'theme', 'light');
      th.value = 'dark';
      await s3.ready;
      assert.equal(th.value, 'dark');

      s1.dispose();
      s2.dispose();
      s3.dispose();
    }

    ac.abort();
  });

  it('propagates cross-session same-ms edits, table_put, handle edges, int-PK deletes, uncached set_tags, seq=0 replay, resync buffering & pageshow (task-8)', async () => {
    const ac = new AbortController();
    const winTarget = new EventTarget();
    const g = globalThis as unknown as Record<string, unknown>;
    const prevAdd = Object.getOwnPropertyDescriptor(g, 'addEventListener');
    const prevRem = Object.getOwnPropertyDescriptor(g, 'removeEventListener');
    Object.defineProperty(g, 'addEventListener', { value: winTarget.addEventListener.bind(winTarget), configurable: true });
    Object.defineProperty(g, 'removeEventListener', { value: winTarget.removeEventListener.bind(winTarget), configurable: true });

    try {
      // 1. Empty-store boot (seq=0) -> disconnect -> remote write -> reconnect replays seq 1 without dropping.
      const srv = makeServer();
      const origRead = srv.read.bind(srv);
      srv.read = async (sid, q, sig) => {
        if (q.kind === 'edges' && q.dir === 'in' && /^(?:human|agent|role|node):/.test(q.nodeId)) {
          return { kind: 'edges', asOfSeq: srv.seq, edges: structuredClone([...srv.edges.values()].filter((e) => e.dst === q.nodeId)) };
        }
        return origRead(sid, q, sig);
      };
      const st = createState({ transport: srv, storage: makeStorage(), channelFactory: null, url: null });
      await st.ready;
      const tasks = st.query({ kind: 'nodes', tags: ['task'] }, { signal: ac.signal });
      const rx = st.queryTable({ kind: 'table', table: 'reactions', orderBy: [{ col: 'created_at', dir: 'asc' }] }, { signal: ac.signal });
      const agentIn: number[] = [];
      const humanIn: number[] = [];
      effect(() => { agentIn.push(st.edges('agent:w1', 'in').value.length); }, { signal: ac.signal });
      effect(() => { humanIn.push(st.edges('human:alice', 'in', 'mentions').value.length); }, { signal: ac.signal });
      await flushAsync();
      assert.equal(tasks.value.completeness, 'complete');
      assert.equal(st.sync.value.lastSeq, 0);

      // Go offline, emit seq=1 on server, resume via `pageshow`, then replay seq=1 after hello(headSeq=1, lastTxSeq=1).
      srv.emit({ kind: 'status', state: 'offline' });
      const missed = srv.serverCommit([{ PutNode: { id: 't1', tags: ['task'], body: { title: 'from-mobile' } } }], { suppressSse: true });
      srv.txSeq = missed.delta.txSeq;
      const connectsBefore = srv.cursors.length;
      winTarget.dispatchEvent(new Event('pageshow'));
      await flushAsync();
      assert.equal(srv.cursors.length, connectsBefore + 1, 'pageshow must reconnect non-live state');
      srv.emit(missed.delta);
      await flushAsync();
      assert.equal(tasks.value.items.length, 1, 'seq=0 reconnect must not drop replayed delta 1');
      assert.equal(tasks.value.items[0]!.body['title'], 'from-mobile');

      // 2. Same-ms node.put body edit & stale-version protection.
      const ts = tasks.value.items[0]!.updated_at;
      const titles: unknown[] = [];
      effect(() => { titles.push(tasks.value.items.find((n) => n.id === 't1')?.body['title']); }, { signal: ac.signal });
      let tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'put_node', node: { id: 't1', tags: ['task'], owner: 'human:a', body: { title: 'same-ms-v2' }, version: 2, updated_at: ts } }] });
      assert.deepEqual(titles, ['from-mobile', 'same-ms-v2']);
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'put_node', node: { id: 't1', tags: ['task'], owner: 'human:a', body: { title: 'stale-v1' }, version: 1, updated_at: ts } }] });
      assert.equal(tasks.value.items[0]!.body['title'], 'same-ms-v2', 'stale version must not overwrite newer node');

      // 3. table_put preserving orderBy col & unfiltered table_patch publish; stringified int-PK table_delete removes numeric-PK row.
      const rxLabels: unknown[] = [];
      effect(() => { rxLabels.push(rx.value.items.map((r) => r.fields['label']).join(',')); }, { signal: ac.signal });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'table_put', row: { table: 'reactions', pk: 42, fields: { label: 'up', created_at: 100 }, version: 1 } }] });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'table_put', row: { table: 'reactions', pk: 42, fields: { label: 'heart', created_at: 100 }, version: 2 } }] });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'table_patch', table: 'reactions', pk: '42', fields: { label: 'fire' }, version: 3 }] });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'table_delete', table: 'reactions', pk: '42' }] });
      assert.deepEqual(rxLabels, ['', 'up', 'heart', 'fire', '']);

      // 4. Incoming edges for agent:* and human:* handles, plus untyped edgeKind:'' delete preserves typed edge.
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [
        { kind: 'put_edge', edge: { src: 't1', dst: 'agent:w1', kind: 'assigned_to', created_at: 1 } },
        { kind: 'put_edge', edge: { src: 't1', dst: 'agent:w1', kind: '', created_at: 2 } },
        { kind: 'put_edge', edge: { src: 't1', dst: 'human:alice', kind: 'mentions', created_at: 3 } },
      ] });
      assert.equal(agentIn.at(-1), 2);
      assert.equal(humanIn.at(-1), 1);
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'delete_edge', src: 't1', dst: 'agent:w1', edgeKind: '' }] });
      assert.equal(agentIn.at(-1), 1, 'untyped edge delete must keep typed assigned_to edge');
      assert.equal(st.edges('agent:w1', 'in').value[0]?.kind, 'assigned_to');

      // 5. Uncached set_tags matching an active query hydrates the node via transport.read; stale read after delete does not resurrect.
      srv.nodes.set('t-uncached', { id: 't-uncached', tags: ['task'], owner: 'human:a', body: { title: 'hydrated' }, version: 3, updated_at: 500 });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'set_tags', id: 't-uncached', tags: ['task'], version: 3, updated_at: 500 }] });
      await flushAsync();
      assert.equal(tasks.value.items.some((n) => n.id === 't-uncached' && n.body['title'] === 'hydrated'), true);

      let releaseStale!: () => void;
      const staleGate = new Promise<void>((r) => { releaseStale = r; });
      const prevRead = srv.read;
      const staleSeq = srv.seq + 1;
      srv.read = async (sid, q, sig) => {
        if (q.kind === 'node' && q.id === 't-ghost') {
          await staleGate;
          return { kind: 'node', asOfSeq: staleSeq, node: { id: 't-ghost', tags: ['task'], owner: 'human:a', body: { title: 'ghost' }, version: 1, updated_at: 1 } };
        }
        return prevRead(sid, q, sig);
      };
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'set_tags', id: 't-ghost', tags: ['task'], version: 1, updated_at: 1 }] });
      tx = ++srv.txSeq; srv.seq++;
      srv.emit({ kind: 'delta', txSeq: tx, lastSeq: srv.seq, ops: [{ kind: 'delete_node', id: 't-ghost', version: 1 }] });
      releaseStale();
      await flushAsync();
      assert.equal(st.node('t-ghost').peek(), undefined, 'stale hydrate read must not resurrect deleted node');
      srv.read = prevRead;

      // 6. Deltas arriving while resync reads are in flight are buffered and replayed above min(asOfSeq).
      let releaseResync!: () => void;
      const resyncGate = new Promise<void>((r) => { releaseResync = r; });
      const baseSeq = 100;
      srv.read = async (sid, q, sig) => {
        if (q.kind === 'nodes') {
          await resyncGate;
          return { kind: 'nodes', asOfSeq: baseSeq, items: [{ id: 't-base', tags: ['task'], owner: 'human:a', body: { title: 'base' }, version: 1, updated_at: 1 }], totalExact: 1, hasMore: false, nextCursor: null };
        }
        if (q.kind === 'table') {
          return { kind: 'table', asOfSeq: baseSeq + 2, items: [], totalExact: 0, hasMore: false, nextCursor: null };
        }
        const r = await prevRead(sid, q, sig);
        return { ...r, asOfSeq: baseSeq + 2 };
      };
      srv.emit({ kind: 'resync', reason: 'gap_exceeded', headSeq: baseSeq, lastTxSeq: baseSeq });
      await flushAsync();
      srv.emit({ kind: 'delta', txSeq: baseSeq + 1, lastSeq: baseSeq + 1, ops: [{ kind: 'put_node', node: { id: 't-during', tags: ['task'], owner: 'human:a', body: { title: 'during-resync' }, version: 1, updated_at: 2 } }] });
      releaseResync();
      await flushAsync();
      assert.equal(tasks.value.items.some((n) => n.id === 't-base'), true);
      assert.equal(tasks.value.items.some((n) => n.id === 't-during'), true, 'delta during resync must be buffered and replayed');
      assert.equal(st.sync.value.lastSeq, baseSeq + 1);

      st.dispose();
    } finally {
      ac.abort();
      if (prevAdd) Object.defineProperty(g, 'addEventListener', prevAdd); else delete g['addEventListener'];
      if (prevRem) Object.defineProperty(g, 'removeEventListener', prevRem); else delete g['removeEventListener'];
    }
  });
});
