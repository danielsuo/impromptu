// Three-state CLEAN | CHECK | DIRTY push-pull signals, BoundaryOwner quarantine & reconcileKeyed (clients/web/SPEC.md).

export interface ReadonlySignal<T> { readonly value: T; peek(): T; }
export interface Signal<T> extends ReadonlySignal<T> { value: T; }
export interface ComputedOptions<T> { readonly equals?: (a: T, b: T) => boolean; }
export interface SignalOptions<T> extends ComputedOptions<T> {
  readonly onWatched?: (init: (value: T) => void) => void;
  readonly onUnwatched?: (clear: (value: T) => void) => void;
}
/** Priority lane used by the installed effect scheduler (`P0` sync, `P1` rAF, `P2` idle). */
export type EffectLane = 'P0' | 'P1' | 'P2';
export interface BoundaryOwner { readonly id: string; onError(err: unknown): void; }
/** Options controlling effect lifetime, priority lane, owning boundary, and coalescing key. */
export interface EffectOptions { readonly signal?: AbortSignal; readonly lane?: EffectLane; readonly owner?: BoundaryOwner; readonly key?: string; }
export interface EffectScope { run<T>(fn: () => T): T; dispose(): void; }
/** Scheduled effect handle passed to `EffectScheduler.schedule`. */
export interface RunnableEffect { readonly lane: EffectLane; readonly paneId: string | undefined; readonly key?: string | undefined; readonly disposed: boolean; run(): void; }
export interface EffectScheduler { schedule(effect: RunnableEffect): void; }
export interface KeyedOptions { readonly update?: (el: Element, index: number) => void; }

export class ReactiveCycleError extends Error {
  readonly code = 'E_SIGNAL_CYCLE' as const;
  constructor(msg = 'Signal cycle') { super(msg); this.name = 'ReactiveCycleError'; }
}

const CLEAN = 0, CHECK = 1, DIRTY = 2;
interface Link { s: Src; u: Sub; v: number; t: number; ps: Link | null; ns: Link | null; pd: Link | null; nd: Link | null; }
interface Src { k: 0 | 1; v: number; n: number; sh: Link | null; st: Link | null; l: Link | null; w?: boolean; ref?(): void; slp?(): void; hk?(on: boolean): void; }
interface Sub { k: 1 | 2; s: 0 | 1 | 2; r: boolean; t: number; dh: Link | null; dt: Link | null; dc: Link | null; sh?: Link | null; q?: boolean; disposed?: boolean; run?(): void; }
interface Sc extends EffectScope { o: BoundaryOwner | undefined; d: Set<() => void>; x: boolean; }

const owns = new WeakMap<BoundaryOwner, { x: boolean; d: Set<() => void> }>(), pending: Sub[] = [];
let cur: Sub | null = null, sc: Sc | null = null, sched: EffectScheduler | null = null;
let cDep = 0, bDep = 0, tClk = 0, wClk = 0, ep = 0, inEp = false, inFl = false, lVol = false;

const own = (o: BoundaryOwner) => owns.get(o) ?? (owns.set(o, { x: false, d: new Set() }), owns.get(o)!);
const trip = (o: BoundaryOwner, e: unknown): void => { const r = own(o); r.x = true; for (const f of [...r.d]) f(); r.d.clear(); o.onError(e); };
const noW = (): never => { throw Object.assign(new Error('Write in computed'), { code: 'E_SIGNAL_WRITE' }); };

function cut(u: Sub, f: Link | null): void {
  if (!f) return;
  if (f.pd) f.pd.nd = null; else u.dh = null;
  u.dt = f.pd;
  for (let l: Link | null = f, nx: Link | null; l; l = nx) {
    nx = l.nd; const s = l.s;
    if (l.ps) l.ps.ns = l.ns; else s.sh = l.ns;
    if (l.ns) l.ns.ps = l.ps; else s.st = l.ps;
    l.ps = l.ns = l.pd = l.nd = null;
    if (s.l === l) s.l = null;
    if (!--s.n) { s.slp?.(); s.hk?.(false); }
  }
}

function trk(s: Src): Link | null {
  const c = cur;
  if (!c) { if (s.w && !s.n) lVol = true; return null; }
  if (s.l?.u === c && s.l.t === c.t) return s.l;
  const dc = c.dc;
  if (dc?.s === s) { dc.v = s.v; dc.t = c.t; c.dc = dc.nd; return (s.l = dc); }
  for (let p = c.dh; p && p !== dc; p = p.nd) if (p.s === s && p.t === c.t) return (s.l = p);
  const pd = dc ? dc.pd : c.dt, l: Link = { s, u: c, v: s.v, t: c.t, ps: s.st, ns: null, pd, nd: dc };
  if (pd) pd.nd = l; else c.dh = l;
  if (dc) dc.pd = l; else c.dt = l;
  if (s.st) s.st.ns = l; else s.sh = l;
  s.st = l;
  if (++s.n === 1) { s.hk?.(true); l.v = s.v; }
  return (s.l = l);
}

const isDirty = (l: Link | null): boolean => {
  for (; l; l = l.nd) { if (l.s.k) { try { l.s.ref!(); } catch { /* v bumped */ } } if (l.s.v !== l.v) return true; }
  return false;
};

function flush(): void {
  if (sched) {
    while (pending.length && sched) for (const e of pending.splice(0)) { e.q = false; if (!e.disposed) (sched ? sched.schedule(e as unknown as RunnableEffect) : ((e.q = true), pending.push(e))); }
    if (!pending.length) return;
  }
  if (inFl || !pending.length) return;
  inFl = true;
  let err: unknown, bad = false;
  try { runInFlushEpoch(() => { while (pending.length && !sched) { const e = pending.shift()!; e.q = false; if (!e.disposed && e.s) try { e.run!(); } catch (x) { if (!bad) { bad = true; err = x; } } } }); }
  finally { inFl = false; if (sched && pending.length) flush(); }
  if (bad) throw err;
}

export const isTracking = (): boolean => cur !== null || ((lVol = true), false);
export const setEffectScheduler = (nx: EffectScheduler | null): EffectScheduler | null => { const p = sched; sched = nx; return p; };
export function runInFlushEpoch<T>(fn: () => T): T {
  if (inEp) return fn();
  inEp = true; ep++;
  try { return fn(); } finally { inEp = false; }
}

export function signal<T>(val: T, o?: SignalOptions<T>): Signal<T> {
  const eq = o?.equals ?? Object.is;
  const s: Src & Signal<T> = {
    k: 0, v: 0, n: 0, sh: null, st: null, l: null, w: Boolean(o?.onWatched),
    hk(on) { if (on) o?.onWatched?.((x) => { if (!eq(val, x)) { val = x; s.v++; wClk++; } }); else o?.onUnwatched?.((x) => { val = x; }); },
    get value() { trk(s); return val; },
    set value(x: T) {
      if (cDep) noW();
      if (eq(val, x)) return;
      val = x; s.v++; wClk++;
      for (const k: Array<[Link | null, 1 | 2]> = s.sh ? [[s.sh, DIRTY]] : []; k.length;) {
        const a = k[k.length - 1]!, l = a[0];
        if (!l) { k.pop(); continue; }
        a[0] = l.ns; const u = l.u, p = u.s;
        if (u.r && u.k === 1) continue;
        if (a[1] > p) u.s = a[1];
        if (u.k === 1) { if (!p && u.sh) k.push([u.sh, CHECK]); }
        else if (!u.disposed && !u.r && !u.q) { u.q = true; pending.push(u); }
      }
      if (!bDep) flush();
    },
    peek: () => val,
  };
  return s;
}

export function computed<T>(fn: () => T, o?: ComputedOptions<T>): ReadonlySignal<T> {
  const eq = o?.equals ?? Object.is;
  let val!: T, ok = false, bad = false, err: unknown, wc = -1, vol = false;
  const c: Src & Sub & ReadonlySignal<T> = {
    k: 1, v: 0, n: 0, s: DIRTY, r: false, t: 0, sh: null, st: null, l: null, dh: null, dt: null, dc: null,
    slp() { cut(c, c.dh); c.s = DIRTY; wc = -1; },
    ref() {
      if (c.r) throw new ReactiveCycleError();
      const w = c.n > 0;
      if (w ? (!c.s || (c.s === CHECK && !isDirty(c.dh))) : (ok && !vol && wc === wClk)) {
        if (w) c.s = CLEAN;
        if (bad) throw err;
        return;
      }
      const pC = cur, pV = lVol; cur = w ? c : null; lVol = false;
      if (w) { c.t = ++tClk; c.dc = c.dh; }
      c.r = true; cDep++;
      let nx!: T, th = false, ex: unknown;
      try { nx = fn(); } catch (e) { th = true; ex = e; } finally {
        cDep--; c.r = false; vol = !w && lVol; lVol = pV || vol; cur = pC;
        if (w) { cut(c, c.dc); c.dc = null; c.s = CLEAN; } else wc = wClk;
      }
      if (th) { if (!bad || !Object.is(err, ex)) { ok = bad = true; err = ex; c.v++; } throw ex; }
      if (bad || !ok || !eq(val, nx)) { val = nx; ok = true; bad = false; err = undefined; c.v++; }
    },
    get value() {
      const l = !c.r && cur ? trk(c) : null;
      try { c.ref!(); } finally { if (l) l.v = c.v; }
      return val;
    },
    peek: () => untrack(() => c.value),
  };
  return c;
}

export function batch<T>(fn: () => T): T { if (cDep) noW(); bDep++; try { return fn(); } finally { if (!--bDep) flush(); } }
export function untrack<T>(fn: () => T): T { const p = cur, v = lVol; cur = null; try { return fn(); } finally { cur = p; lVol = v; } }

const reg = (p: Sc | null, ow: BoundaryOwner | undefined, sig: AbortSignal | undefined, fn: () => void): (() => void) => {
  p?.d.add(fn); if (ow) own(ow).d.add(fn); sig?.addEventListener('abort', fn, { once: true });
  return () => { sig?.removeEventListener('abort', fn); p?.d.delete(fn); if (ow) owns.get(ow)?.d.delete(fn); };
};

export function effect(fn: () => void | (() => void), o?: EffectOptions): () => void {
  if (cDep) noW();
  const par = sc, ow = o?.owner ?? par?.o, sig = o?.signal;
  if (sig?.aborted || par?.x || (ow && own(ow).x)) return () => {};
  let cb: typeof fn | null = fn, cln: (() => void) | null = null, rEp = -1, runs = 0;
  const fail = (x: unknown): void => { if (ow) trip(ow, x); else throw x; };
  const clr = (): void => { const f = cln; if (f) { cln = null; untrack(f); } };
  const disp = (): void => {
    if (e.disposed) return;
    e.disposed = true; e.s = CLEAN; cb = null; un(); cut(e, e.dh);
    try { clr(); } catch (x) { fail(x); }
  };
  const e: Sub & RunnableEffect = {
    k: 2, s: DIRTY, r: false, t: 0, dh: null, dt: null, dc: null, q: false, disposed: false,
    lane: o?.lane ?? 'P1', paneId: ow?.id, key: o?.key,
    run() {
      if (e.disposed || e.r) return;
      if (ow && own(ow).x) { disp(); return; }
      if (!e.s || (e.s === CHECK && !isDirty(e.dh))) { e.s = CLEAN; return; }
      if (inEp && (runs = rEp === ep ? runs + 1 : ((rEp = ep), 1)) > 64) {
        const x = new ReactiveCycleError();
        if (ow) { trip(ow, x); return; }
        disp(); throw x;
      }
      try { clr(); } catch (x) { fail(x); return; }
      if (e.disposed || !cb) return;
      const p = cur; cur = e; e.s = CLEAN; e.r = true; e.t = ++tClk; e.dc = e.dh;
      let ret: void | (() => void) = undefined, th = false, ex: unknown;
      try { ret = cb(); } catch (x) { th = true; ex = x; } finally { e.r = false; cut(e, e.disposed ? e.dh : e.dc); e.dc = null; cur = p; }
      if (th) fail(ex);
      else if (typeof ret === 'function') { if (e.disposed) { try { untrack(ret); } catch (x) { fail(x); } } else cln = ret; }
      if (!e.disposed && e.s && !e.q) { e.q = true; pending.push(e); if (!bDep) flush(); }
    },
  };
  const un = reg(par, ow, sig, disp);
  runInFlushEpoch(e.run);
  return disp;
}

export function createScope(o: { readonly signal: AbortSignal; readonly owner?: BoundaryOwner }): EffectScope {
  const par = sc, sig = o.signal, ow = o.owner ?? par?.o;
  const dispose = (): void => {
    if (me.x) return;
    me.x = true; un?.();
    let err: unknown, bad = false;
    for (const f of [...me.d].reverse()) try { f(); } catch (x) { if (!bad) { bad = true; err = x; } }
    me.d.clear(); if (bad) throw err;
  };
  const me: Sc = {
    o: ow, d: new Set(), x: Boolean(sig.aborted || par?.x || (ow && own(ow).x)), dispose,
    run<T>(fn: () => T): T { if (me.x) throw new Error('Disposed scope'); const p = sc; sc = me; try { return fn(); } finally { sc = p; } },
  };
  const un = me.x ? null : reg(par, ow, sig, dispose);
  return me;
}

const km = new WeakMap<Element, string>();
const has = (r: Element, n: Node | null): boolean => { for (; n; n = n.parentNode) if (n === r) return true; return false; };

export function reconcileKeyed<T, E extends Element = Element>(
  box: Element, items: readonly T[], keyOf: (item: T, index: number) => string | number,
  render: (item: T, index: number) => E, opts?: KeyedOptions,
): readonly E[] {
  const n = items.length;
  if (!n) { while (box.firstChild) box.removeChild(box.firstChild); return []; }
  const seen = new Map<string, number>(), ks = items.map((it, i) => {
    const r = keyOf(it, i), b = `${typeof r === 'number' ? 'n' : 's'}:${r}`, c = seen.get(b) ?? 0;
    seen.set(b, c + 1); return c ? `d:${c}:${b}` : b;
  });
  type Inp = Element & { focus?(o?: { preventScroll?: boolean }): void; selectionStart?: number | null; selectionEnd?: number | null; selectionDirection?: string | null; setSelectionRange?(a: number, b: number, d?: string): void };
  const doc = box.ownerDocument as { activeElement?: Element | null } | null, ae = doc?.activeElement ?? null;
  const f = ae && ae !== box && has(box, ae) ? (ae as Inp) : null;
  let sel: [number, number, string | undefined] | null = null;
  try { if (f && f.selectionStart != null && f.selectionEnd != null) sel = [f.selectionStart, f.selectionEnd, f.selectionDirection ?? undefined]; } catch { /* ignore */ }

  const oE0 = Array.from(box.children), oM = new Map<string, number>(), out = new Array<E>(n), up = opts?.update;
  oE0.forEach((el, i) => { const k = km.get(el); if (k) oM.set(k, i); });
  const pos = new Int32Array(n).fill(-1), kp = new Uint8Array(n), pr = new Int32Array(n).fill(-1), t: number[] = [];
  for (let i = 0; i < n; i++) {
    const k = ks[i]!, oi = oM.get(k);
    if (oi !== undefined) {
      oM.delete(k); pos[i] = oi; const el = (out[i] = oE0[oi]! as E); up?.(el, i);
      let lo = 0, hi = t.length;
      while (lo < hi) { const md = (lo + hi) >> 1; if (pos[t[md]!]! < oi) lo = md + 1; else hi = md; }
      if (lo) pr[i] = t[lo - 1]!;
      t[lo] = i;
    } else km.set((out[i] = render(items[i]!, i)), k);
  }
  for (const el of oE0) if (!km.has(el) || oM.has(km.get(el)!)) box.removeChild(el);
  for (let k = t.length ? t[t.length - 1]! : -1; k >= 0; k = pr[k]!) kp[k] = 1;
  const mb = (box as Element & { moveBefore?(a: Node, b: Node | null): void }).moveBefore;
  let ref: Node | null = null;
  for (let i = n - 1; i >= 0; i--) {
    const el = out[i]!;
    if (pos[i]! < 0 || !kp[i]) { try { if (pos[i]! >= 0 && mb) mb.call(box, el, ref); else box.insertBefore(el, ref); } catch { box.insertBefore(el, ref); } }
    ref = el;
  }
  if (f && doc?.activeElement !== f && has(box, f)) { f.focus?.({ preventScroll: true }); try { if (sel) f.setSelectionRange?.(...sel); } catch { /* ignore */ } }
  return out;
}
