/**
 * Key-indexed 1D Fenwick (Binary Indexed Tree) fixed & variable-size virtualizer (`clients/web/SPEC.md` §1.1, §5.1, §7.2.3).
 * Sustains 100k+ items with O(n) build, O(log n) point resize, O(log n) prefix offset, single-pass
 * O(log n) binary-lifting offset search, anchor-stable dynamic measurement, and pinned focused/editing rows.
 */

export type VirtualKey = string | number;
export type ScrollAlign = 'start' | 'center' | 'end' | 'nearest';

export interface VirtualItem {
  readonly index: number;
  readonly key: VirtualKey;
  /** Offset in px from scroll start. */
  readonly start: number;
  /** Current item size in px (measured or estimated). */
  readonly size: number;
  /** `start + size`. */
  readonly end: number;
  /** `true` when this item matches `pinnedKey` (retained mounted even outside the overscan window). */
  readonly pinned: boolean;
}

export interface VirtualRange {
  /** Inclusive start index of the contiguous `[startIndex, endIndex)` overscan window. */
  readonly startIndex: number;
  /** Exclusive end index of the contiguous `[startIndex, endIndex)` overscan window. */
  readonly endIndex: number;
  /** Exact total extent (px) across all items. */
  readonly totalSize: number;
  /** Leading spacer size (px) before `startIndex`. */
  readonly offsetBefore: number;
  /** Trailing spacer size (px) after `endIndex`. */
  readonly offsetAfter: number;
  /** Ordered items to mount (`[startIndex, endIndex)` plus off-screen `pinnedKey` if active). */
  readonly items: readonly VirtualItem[];
}

export interface VirtualizerOptions {
  readonly count: number;
  /** Default item extent in px (`> 0`). */
  readonly estimateSize: number;
  /** Stable key resolver; defaults to identity index `(i) => i`. */
  readonly keyFor?: (index: number) => VirtualKey;
  /** Extra items mounted before and after the visible window; default `4`. */
  readonly overscan?: number;
  /** Active/focused/editing key retained in `range().items` even when scrolled out of view. */
  readonly pinnedKey?: VirtualKey | null;
  readonly signal?: AbortSignal;
}

export interface VirtualAttachOptions {
  readonly axis?: 'y' | 'x';
  readonly onChange: (range: VirtualRange) => void;
  readonly signal: AbortSignal;
}

export interface Virtualizer {
  readonly count: number;
  readonly totalSize: number;
  readonly scrollOffset: number;
  readonly viewportSize: number;
  readonly pinnedKey: VirtualKey | null;
  range(): VirtualRange;
  setViewport(scrollOffset: number, viewportSize: number): void;
  /** Updates item size at `index` in O(log n); returns scroll adjustment (px) keeping visible anchor stationary. */
  measureIndex(index: number, size: number): number;
  /** Updates item size for `key` in O(log n); returns scroll adjustment (px) keeping visible anchor stationary. */
  measureKey(key: VirtualKey, size: number): number;
  setPinnedKey(key: VirtualKey | null): void;
  setItems(next: { readonly count: number; readonly keyFor?: (index: number) => VirtualKey; readonly estimateSize?: number }): void;
  indexOfKey(key: VirtualKey): number;
  offsetOf(index: number): number;
  sizeOf(index: number): number;
  indexAtOffset(offset: number): number;
  scrollToIndex(index: number, opts?: { readonly align?: ScrollAlign }): number;
  scrollToKey(key: VirtualKey, opts?: { readonly align?: ScrollAlign }): number | null;
  attach(scroller: HTMLElement, opts: VirtualAttachOptions): () => void;
}

const F = Number.isFinite, mx = Math.max, mn = Math.min, fl = Math.floor,
  Z0 = new Float64Array(0), Z1 = new Float64Array(1),
  EMPTY: VirtualRange = Object.freeze({ startIndex: 0, endIndex: 0, totalSize: 0, offsetBefore: 0, offsetAfter: 0, items: Object.freeze([]) }),
  hp2 = (n: number): number => n > 0 ? 1 << (31 - Math.clz32(n)) : 0,
  sCnt = (n: number): number => F(n) && n > 0 ? fl(n) : 0,
  sEst = (s: number): number => F(s) && s > 0 ? s : 1;

export function createVirtualizer(o: VirtualizerOptions): Virtualizer {
  let n = sCnt(o.count), est = sEst(o.estimateSize), kf = o.keyFor ?? null,
    ov = mx(0, fl(o.overscan ?? 4)), pk: VirtualKey | null = o.pinnedKey ?? null,
    so = 0, vp = 0, tot = 0, hb = 0, sz = Z0, bit = Z1, uni = !0,
    ms = new Map<VirtualKey, number>(), kc: Map<VirtualKey, number> | null = null,
    bs: { notify(): void; set(v: number): void } | null = null, det: (() => void) | null = null,
    kAt = (i: number): VirtualKey => kf ? kf(i) : i,
    setUni = (): void => { sz = Z0; bit = Z1; tot = n * est; uni = !0; },
    addB = (b: Float64Array, i: number, v: number): void => { let a = b[i] = b[i]! + v, p = i + (i & -i); if (p <= n) b[p] = b[p]! + a; },
    build = (keep: boolean): void => {
      kc = null; hb = hp2(n);
      if (!n) { setUni(); if (!keep) ms.clear(); return; }
      if (!keep || !ms.size) return setUni();
      let ns = new Float64Array(n), nb = new Float64Array(n + 1), rt = new Map<VirtualKey, number>(), sum = 0, hc = !1;
      for (let i = 0; i < n; i++) {
        let k = kAt(i), m = ms.get(k), s = est;
        if (m !== undefined) { rt.set(k, s = m); if (s !== est) hc = !0; }
        ns[i] = s; sum += s; addB(nb, i + 1, s);
      }
      ms = rt;
      if (!hc) return setUni();
      sz = ns; bit = nb; tot = sum; uni = !1;
    },
    offsetOf = (idx: number): number => {
      if (!n || Number.isNaN(idx) || idx <= 0) return 0;
      let c = idx >= n ? n : fl(idx);
      if (c === n) return tot;
      if (uni) return c * est;
      let s = 0;
      for (let i = c; i > 0; i -= i & -i) s += bit[i]!;
      return s;
    },
    sizeOf = (idx: number): number => !F(idx) || idx < 0 || idx >= n ? 0 : uni ? est : sz[fl(idx)]!,
    indexAtOffset = (off: number): number => {
      if (!n) return -1;
      if (!F(off) || off <= 0) return 0;
      if (off >= tot) return n - 1;
      if (uni) return mn(n - 1, fl(off / est));
      let p = 0, a = 0;
      for (let st = hb; st > 0; st >>= 1) { let nx = p + st; if (nx <= n && a + bit[nx]! <= off) { p = nx; a += bit[nx]!; } }
      return p >= n ? n - 1 : p;
    },
    indexOfKey = (k: VirtualKey): number => {
      if (!n) return -1;
      if (!kf) return typeof k === 'number' && Number.isInteger(k) && k >= 0 && k < n ? k : -1;
      if (!kc) { kc = new Map(); for (let i = 0; i < n; i++) { let v = kf(i); if (!kc.has(v)) kc.set(v, i); } }
      return kc.get(k) ?? -1;
    },
    measureIndex = (idx: number, raw: number): number => {
      if (!F(idx) || idx < 0 || idx >= n || !F(raw)) return 0;
      let i = fl(idx), ns = mx(0, raw), d = ns - (uni ? est : sz[i]!);
      ms.set(kAt(i), ns);
      if (!d) return 0;
      let adj = so > 0 && i < indexAtOffset(so);
      if (uni) {
        sz = new Float64Array(n).fill(est); bit = new Float64Array(n + 1);
        for (let j = 1; j <= n; j++) addB(bit, j, est);
        hb = hp2(n); uni = !1;
      }
      sz[i] = ns; tot = mx(0, tot + d);
      for (let b = i + 1; b <= n; b += b & -b) bit[b] = bit[b]! + d;
      if (!adj) return 0;
      let ps = so, ad = (so = mx(0, so + d)) - ps;
      if (ad && bs) ad > 0 ? (bs.notify(), bs.set(so)) : (bs.set(so), bs.notify());
      return ad === 0 ? 0 : ad;
    },
    setViewport = (no: number, nv: number): void => { if (F(no)) so = mx(0, no); if (F(nv)) vp = mx(0, nv); },
    mk = (index: number, start: number, size: number, pinned: boolean): VirtualItem => ({ index, key: kAt(index), start, size, end: start + size, pinned }),
    range = (): VirtualRange => {
      if (!n) return EMPTY;
      let cs = mx(0, mn(so, mx(0, tot - vp))), fv = indexAtOffset(cs), ee = cs + vp,
        pe = ee - mx(1e-7, ee * Number.EPSILON * 2),
        lv = vp > 0 ? (pe <= 0 ? 0 : indexAtOffset(pe)) : fv,
        startIndex = mx(0, fv - ov), endIndex = mn(n, mx(fv, lv) + 1 + ov),
        pi = pk !== null ? indexOfKey(pk) : -1, pb = pi >= 0 && pi < startIndex, pa = pi >= 0 && pi >= endIndex,
        offsetBefore = offsetOf(startIndex), items = new Array<VirtualItem>(endIndex - startIndex + +(pb || pa)),
        w = 0, cur = offsetBefore;
      if (pb) items[w++] = mk(pi, offsetOf(pi), sizeOf(pi), !0);
      for (let i = startIndex; i < endIndex; i++) { let s = uni ? est : sz[i]!; items[w++] = mk(i, cur, s, i === pi); cur += s; }
      if (pa) items[w++] = mk(pi, offsetOf(pi), sizeOf(pi), !0);
      return { startIndex, endIndex, totalSize: tot, offsetBefore, offsetAfter: mx(0, tot - cur), items };
    },
    scrollToIndex = (idx: number, ao?: { readonly align?: ScrollAlign }): number => {
      if (!n || !F(idx)) return so;
      let c = mx(0, mn(n - 1, fl(idx))), al = ao?.align ?? 'nearest', st = offsetOf(c), s = sizeOf(c), en = st + s,
        tg = al === 'start' ? st : al === 'end' ? en - vp : al === 'center' ? st - (vp - s) * 0.5 : st < so ? st : en > so + vp ? (s >= vp ? st : en - vp) : so;
      so = mx(0, mn(mx(0, tot - vp), tg));
      if (bs) { bs.set(so); bs.notify(); }
      return so;
    };

  build(!1);
  if (o.signal && !o.signal.aborted) o.signal.addEventListener('abort', () => { det?.(); ms.clear(); kc = null; }, { once: !0 });

  return {
    get count() { return n; }, get totalSize() { return tot; }, get scrollOffset() { return so; }, get viewportSize() { return vp; }, get pinnedKey() { return pk; },
    range, setViewport, measureIndex,
    measureKey: (k, s) => { let i = indexOfKey(k); return i < 0 ? 0 : measureIndex(i, s); },
    setPinnedKey: (k) => { if (pk !== k) { pk = k; bs?.notify(); } },
    setItems: (nx) => {
      n = sCnt(nx.count);
      if (nx.keyFor !== undefined) kf = nx.keyFor;
      if (nx.estimateSize !== undefined) est = sEst(nx.estimateSize);
      build(!0);
      let m = mx(0, tot - vp);
      if (so > m) { so = m; bs?.set(so); }
      bs?.notify();
    },
    indexOfKey, offsetOf, sizeOf, indexAtOffset, scrollToIndex,
    scrollToKey: (k, ao) => { let i = indexOfKey(k); return i < 0 ? null : scrollToIndex(i, ao); },
    attach: (el, ao) => {
      det?.();
      if (ao.signal.aborted || o.signal?.aborted) return () => {};
      let isX = ao.axis === 'x', c = new AbortController(), sig = c.signal, exp: number | null = null,
        cur = () => isX ? Math.abs(el.scrollLeft) : el.scrollTop,
        rd = () => setViewport(cur(), isX ? el.clientWidth : el.clientHeight),
        notify = () => { if (!sig.aborted) ao.onChange(range()); },
        set = (v: number) => { exp = v; if (isX) el.scrollLeft = el.ownerDocument.defaultView?.getComputedStyle(el).direction === 'rtl' ? -v : v; else el.scrollTop = v; },
        ro = typeof ResizeObserver === 'function' ? new ResizeObserver(() => { if (!sig.aborted) { rd(); notify(); } }) : null,
        bd = bs = { notify, set },
        off = det = () => { if (sig.aborted) return; c.abort(); ro?.disconnect(); ro = null; if (bs === bd) bs = null; if (det === off) det = null; };
      ro?.observe(el);
      el.addEventListener('scroll', () => {
        if (sig.aborted) return;
        if (exp !== null) { let t = exp; exp = null; if (Math.abs(cur() - t) < 1) return; }
        rd(); notify();
      }, { passive: !0, signal: sig });
      ao.signal.addEventListener('abort', off, { once: !0, signal: sig });
      rd(); notify();
      return off;
    },
  };
}
