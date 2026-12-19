// Decoupled Stage 1 contiguous txSeq ingestor + Stage 2 P0/P1/P2 frame/idle scheduler (ui/SPEC.md §4.1).

import { type EffectScheduler, type RunnableEffect, batch, runInFlushEpoch, setEffectScheduler } from './reactive.js';

export type QueueLane = 'P0' | 'P1' | 'P2';
export interface IdleDeadlineLike { readonly didTimeout: boolean; timeRemaining(): number; }
export interface QueueHost {
  now(): number;
  requestAnimationFrame(cb: (ts: number) => void): number;
  cancelAnimationFrame(id: number): void;
  requestIdleCallback?: ((cb: (d: IdleDeadlineLike) => void, opts?: { readonly timeout: number }) => number) | undefined;
  cancelIdleCallback?: ((id: number) => void) | undefined;
  setTimeout(cb: () => void, ms: number): number;
  clearTimeout(id: number): void;
  isHidden(): boolean;
  onVisibilityChange(cb: () => void): () => void;
  isInputPending(): boolean;
}
export interface TxEnvelope<T = unknown> { readonly txSeq: number; readonly lastSeq?: number; readonly payload: T; }
export interface IngestorOptions<T = unknown> {
  readonly initialTxSeq?: number; readonly maxHoldMs?: number; readonly maxBuffer?: number;
  readonly host?: Pick<QueueHost, 'setTimeout' | 'clearTimeout'>;
  readonly onApply: (tx: TxEnvelope<T>) => void;
  readonly onGap: (expectedTxSeq: number, highestSeenTxSeq: number) => void;
}
export interface Ingestor<T = unknown> {
  readonly lastTxSeq: number; readonly bufferedCount: number; readonly highWaterTxSeq: number;
  push(tx: TxEnvelope<T>): number; reset(txSeq: number): void; dispose(): void;
}
export interface ScheduleOptions {
  readonly paneId?: string; readonly key?: string; readonly signal?: AbortSignal;
  readonly maxDepth?: number; readonly droppable?: boolean;
}
export interface QueueOptions {
  readonly host?: Partial<QueueHost>; readonly frameBudgetMs?: number; readonly starvationFrames?: number;
  readonly idleFallbackMs?: number; readonly idleSliceMs?: number; readonly idleTimeoutMs?: number;
  readonly maxLaneDepth?: number; readonly hiddenFlushIntervalMs?: number;
  readonly onError?: (err: unknown, lane: QueueLane, paneId?: string) => void;
}
export interface QueueStats {
  readonly hidden: boolean; readonly p0Pending: number; readonly p1Pending: number; readonly p2Pending: number;
  readonly dropped: number; readonly frameCount: number; readonly starvationPromotions: number; readonly idleYields: number;
}
export interface Queue {
  schedule(lane: QueueLane, fn: () => void, opts?: ScheduleOptions): () => void;
  cancelPane(paneId: string): void;
  flushP0(): void;
  flushSync(): void;
  createEffectScheduler(opts?: { readonly install?: boolean }): EffectScheduler & { detach(): void };
  createIngestor<T>(opts: IngestorOptions<T>): Ingestor<T>;
  stats(): QueueStats;
  dispose(): void;
}

const DEF = '__default__';
type G = typeof globalThis & {
  requestIdleCallback?: (cb: (d: IdleDeadlineLike) => void, o?: { readonly timeout: number }) => number;
  cancelIdleCallback?: (id: number) => void;
  navigator?: { scheduling?: { isInputPending?: () => boolean } };
};

function mkHost(o?: Partial<QueueHost>): QueueHost {
  const g = globalThis as G, doc = typeof document !== 'undefined' && typeof document.addEventListener === 'function' ? document : null;
  const now = o?.now ?? (() => (typeof performance !== 'undefined' ? performance.now() : Date.now()));
  const sT = o?.setTimeout ?? ((cb, ms) => setTimeout(cb, ms) as unknown as number);
  const cT = o?.clearTimeout ?? ((id) => clearTimeout(id));
  return {
    now, setTimeout: sT, clearTimeout: cT,
    requestAnimationFrame: o?.requestAnimationFrame ?? (g.requestAnimationFrame ? (cb) => g.requestAnimationFrame(cb) : (cb) => sT(() => cb(now()), 16)),
    cancelAnimationFrame: o?.cancelAnimationFrame ?? (g.cancelAnimationFrame ? (id) => g.cancelAnimationFrame(id) : cT),
    requestIdleCallback: o && 'requestIdleCallback' in o ? o.requestIdleCallback : g.requestIdleCallback?.bind(g),
    cancelIdleCallback: o && 'cancelIdleCallback' in o ? o.cancelIdleCallback : g.cancelIdleCallback?.bind(g),
    isHidden: o?.isHidden ?? (() => doc?.visibilityState === 'hidden'),
    onVisibilityChange: o?.onVisibilityChange ?? ((cb) => (doc ? (doc.addEventListener('visibilitychange', cb), () => doc.removeEventListener('visibilitychange', cb)) : () => {})),
    isInputPending: o?.isInputPending ?? (() => { try { return Boolean(g.navigator?.scheduling?.isInputPending?.()); } catch { return false; } }),
  };
}

export function createIngestor<T>(o: IngestorOptions<T>): Ingestor<T> {
  const sT = o.host?.setTimeout ?? ((cb, ms) => setTimeout(cb, ms) as unknown as number);
  const cT = o.host?.clearTimeout ?? ((id) => clearTimeout(id));
  const hold = Math.max(0, o.maxHoldMs ?? 500), cap = Math.max(1, o.maxBuffer ?? 256), buf = new Map<number, TxEnvelope<T>>();
  let last = o.initialTxSeq ?? 0, hi = last, tId: number | null = null, fired = false, x = false;
  const stop = (): void => { if (tId !== null) { cT(tId); tId = null; } };
  const fire = (): void => { stop(); if (!x && !fired && buf.size) { fired = true; o.onGap(last + 1, hi); } };
  const arm = (): void => { if (!x && !fired && buf.size && tId === null) tId = sT(fire, hold); };
  return {
    get lastTxSeq() { return last; },
    get bufferedCount() { return buf.size; },
    get highWaterTxSeq() { return hi; },
    push(tx) {
      if (x || !Number.isSafeInteger(tx.txSeq) || tx.txSeq <= last) return 0;
      if (tx.txSeq > hi) hi = tx.txSeq;
      if (tx.txSeq > last + 1) { if (!buf.has(tx.txSeq)) { if (buf.size >= cap) { fire(); return 0; } buf.set(tx.txSeq, tx); } arm(); return 0; }
      let n = 0;
      batch(() => {
        for (let c: TxEnvelope<T> | undefined = tx; c && !x; c = buf.get(last + 1), c && buf.delete(last + 1)) {
          last = c.txSeq; if (last > hi) hi = last; n++; o.onApply(c);
        }
      });
      if (n) fired = false;
      if (!buf.size) { stop(); hi = last; } else arm();
      return n;
    },
    reset(s) { if (!x) { stop(); buf.clear(); fired = false; last = hi = Math.max(0, Math.trunc(s)); } },
    dispose() { x = true; stop(); buf.clear(); },
  };
}

interface Task { id: number; p: string; k: string | undefined; d: boolean; fn: (() => void) | null; s: AbortSignal | undefined; rm: (() => void) | null; }
interface Bucket { m: Map<number, Task>; km: Map<string, Task>; sk: number; }

export function createQueue(opts?: QueueOptions): Queue {
  const h = mkHost(opts?.host), bud = Math.max(0, opts?.frameBudgetMs ?? 6), stv = Math.max(1, opts?.starvationFrames ?? 3);
  const fb = Math.max(0, opts?.idleFallbackMs ?? 250), slc = Math.max(1, opts?.idleSliceMs ?? 12);
  const ito = Math.max(fb, opts?.idleTimeoutMs ?? 1000), cap = Math.max(1, opts?.maxLaneDepth ?? 4096), hidMs = Math.max(0, opts?.hiddenFlushIntervalMs ?? 0);
  const mkB = (): Bucket => ({ m: new Map(), km: new Map(), sk: 0 });
  const p0 = mkB(), p2 = mkB(), ps = new Map<string, Bucket>(), ord: string[] = [], dets = new Set<() => void>();
  let id = 0, rr = 0, p1n = 0, drop = 0, frm = 0, pro = 0, yld = 0;
  let x = false, mt = false, b0 = false, b1 = false, b2 = false;
  let fId: number | null = null, iId: number | null = null, iRic = false, hId: number | null = null;

  const fail = (e: unknown, l: QueueLane, p?: string): void => {
    if (opts?.onError) { try { opts.onError(e, l, p === DEF ? undefined : p); } catch { /* ignore */ } }
    else queueMicrotask(() => { throw e; });
  };
  const del = (t: Task, b: Bucket, p1: boolean): boolean => {
    if (!b.m.delete(t.id)) return false;
    if (p1) p1n--;
    if (t.k !== undefined && b.km.get(t.k) === t) b.km.delete(t.k);
    if (t.s && t.rm) t.s.removeEventListener('abort', t.rm);
    t.fn = t.rm = null; t.s = undefined;
    return true;
  };
  const run = (b: Bucket, l: QueueLane, p1: boolean): void => {
    const t = b.m.values().next().value;
    if (!t) return;
    const f = t.fn;
    if (del(t, b, p1) && f) { try { f(); } catch (e) { fail(e, l, t.p); } }
  };
  const stop = (): void => {
    if (fId !== null) { h.cancelAnimationFrame(fId); fId = null; }
    if (hId !== null) { h.clearTimeout(hId); hId = null; }
    if (iId !== null) { (iRic && h.cancelIdleCallback ? h.cancelIdleCallback : h.clearTimeout)(iId); iId = null; }
  };

  const d0 = (): void => {
    if (x || b0 || !p0.m.size) return;
    b0 = true; try { runInFlushEpoch(() => { while (!x && p0.m.size) run(p0, 'P0', false); }); } finally { b0 = false; }
  };
  const d1 = (all: boolean): void => {
    if (x || b1 || !p1n) return;
    b1 = true; frm++;
    const t0 = h.now(), ran = new Set<Bucket>(); let did = false;
    try {
      runInFlushEpoch(() => {
        if (!all) for (const b of ord.map((k) => ps.get(k)!).filter((p) => p.m.size && p.sk >= stv).sort((a, c) => c.sk - a.sk)) {
          if (x || (did && h.now() - t0 >= bud)) break;
          if (!b.m.size) continue;
          b.sk = 0; pro++; ran.add(b); did = true; run(b, 'P1', true);
        }
        while (!x && p1n && (all || !did || h.now() - t0 < bud)) {
          for (let i = 0; i < ord.length; i++) {
            const j = (rr + i) % ord.length, b = ps.get(ord[j]!)!;
            if (b.m.size) { rr = (j + 1) % ord.length; b.sk = 0; ran.add(b); did = true; run(b, 'P1', true); break; }
          }
        }
        if (!all) for (const b of ps.values()) if (b.m.size && !ran.has(b)) b.sk++;
      });
    } finally { b1 = false; }
  };
  const d2 = (dl: IdleDeadlineLike | null): void => {
    if (x || b2 || !p2.m.size) return;
    b2 = true;
    try {
      while (!x && p2.m.size) {
        if (dl && (h.isInputPending() || (!dl.didTimeout && dl.timeRemaining() <= 1))) { yld++; break; }
        run(p2, 'P2', false);
        if (dl?.didTimeout && dl.timeRemaining() <= 0) { yld++; break; }
      }
    } finally { b2 = false; }
  };

  const a0 = (): void => { if (!x && !mt && !b0 && p0.m.size) { mt = true; queueMicrotask(() => { mt = false; d0(); a0(); }); } };
  const a1 = (): void => {
    if (x || b1 || !p1n) return;
    if (h.isHidden()) { if (hidMs > 0 && hId === null) hId = h.setTimeout(() => { hId = null; d0(); d1(false); a1(); }, hidMs); }
    else if (fId === null) fId = h.requestAnimationFrame(() => { fId = null; if (!x && !h.isHidden()) { d0(); d1(false); a1(); a2(); } });
  };
  const a2 = (): void => {
    if (x || b2 || iId !== null || !p2.m.size || h.isHidden()) return;
    iRic = Boolean(h.requestIdleCallback);
    iId = h.requestIdleCallback
      ? h.requestIdleCallback((dl) => { iId = null; if (!x && !h.isHidden()) { d2(dl); a2(); } }, { timeout: ito })
      : h.setTimeout(() => { iId = null; if (!x && !h.isHidden()) { const t0 = h.now(); d2({ didTimeout: false, timeRemaining: () => Math.max(0, slc - (h.now() - t0)) }); a2(); } }, fb);
  };
  const unVis = h.onVisibilityChange(() => { if (!x) { stop(); if (!h.isHidden()) { d0(); d1(false); a1(); a2(); } else a1(); } });

  const add = (b: Bucket, p: string, fn: () => void, o: ScheduleOptions | undefined, p1: boolean, arm: () => void): (() => void) => {
    const s = o?.signal; if (x || s?.aborted) return () => {};
    const k = o?.key !== undefined ? `${p}\0${o.key}` : undefined, d = Boolean(o?.droppable);
    const ex = k !== undefined ? b.km.get(k) : undefined;
    if (ex) {
      ex.fn = fn; ex.d = d;
      if (ex.s && ex.rm) ex.s.removeEventListener('abort', ex.rm);
      ex.s = s; if (s && ex.rm) s.addEventListener('abort', ex.rm, { once: true });
      arm(); return () => ex.rm?.();
    }
    const lim = o?.maxDepth !== undefined ? Math.max(1, Math.min(cap, Math.trunc(o.maxDepth))) : cap;
    while (b.m.size >= lim) {
      let v: Task | undefined; for (const t of b.m.values()) if (t.d) { v = t; break; }
      if (!v && d) { drop++; return () => {}; }
      del(v ?? b.m.values().next().value!, b, p1); drop++;
    }
    const t: Task = { id: ++id, p, k, d, fn, s, rm: null };
    t.rm = () => { del(t, b, p1); };
    if (s) s.addEventListener('abort', t.rm, { once: true });
    b.m.set(t.id, t); if (p1) p1n++; if (k !== undefined) b.km.set(k, t);
    arm(); return t.rm;
  };

  const q: Queue = {
    schedule(lane, fn, o) {
      const p = o?.paneId ?? DEF;
      if (lane === 'P0') return add(p0, p, fn, o, false, a0);
      if (lane === 'P2') return add(p2, p, fn, o, false, a2);
      let b = ps.get(p); if (!b) { ps.set(p, (b = mkB())); ord.push(p); }
      return add(b, p, fn, o, true, a1);
    },
    cancelPane(p) {
      for (const b of [p0, p2]) for (const t of [...b.m.values()]) if (t.p === p) del(t, b, false);
      const b = ps.get(p); if (b) { for (const t of [...b.m.values()]) del(t, b, true); b.sk = 0; }
    },
    flushP0: d0,
    flushSync() {
      if (x) return;
      stop();
      runInFlushEpoch(() => {
        for (let g = 0; g < 70 && !x; g++) {
          const c0 = !b0 && p0.m.size > 0, c1 = !b1 && p1n > 0, c2 = !b2 && p2.m.size > 0;
          if (!c0 && !c1 && !c2) break;
          if (c0) d0(); if (c1) d1(true); if (c2) d2(null);
        }
      });
      if (!x) { a0(); a1(); a2(); }
    },
    createEffectScheduler(o) {
      let prev: EffectScheduler | null = null, ek = 0;
      const keys = new WeakMap<RunnableEffect, string>();
      const s: EffectScheduler & { detach(): void } = {
        schedule(e: RunnableEffect) {
          if (x || e.disposed) return;
          let key = keys.get(e);
          if (!key) keys.set(e, (key = `\0e${++ek}`));
          const w = new WeakRef(e);
          q.schedule(e.lane, () => { const c = w.deref(); if (c && !c.disposed) c.run(); }, e.paneId !== undefined ? { paneId: e.paneId, key } : { key });
        },
        detach() { if (dets.delete(s.detach)) { const c = setEffectScheduler(prev); if (c !== s) setEffectScheduler(c); } },
      };
      if (o?.install !== false) { prev = setEffectScheduler(s); dets.add(s.detach); }
      return s;
    },
    createIngestor: (o) => createIngestor({ host: h, ...o }),
    stats: () => ({ hidden: h.isHidden(), p0Pending: p0.m.size, p1Pending: p1n, p2Pending: p2.m.size, dropped: drop, frameCount: frm, starvationPromotions: pro, idleYields: yld }),
    dispose() {
      if (x) return;
      x = true; stop(); unVis();
      for (const d of [...dets]) d();
      for (const b of [p0, p2]) for (const t of [...b.m.values()]) del(t, b, false);
      for (const b of ps.values()) for (const t of [...b.m.values()]) del(t, b, true);
      ps.clear(); ord.length = 0;
    },
  };
  return q;
}
