/**
 * Compositor-native pointer, touch, and trackpad gesture arbitration (`ui/SPEC.md` §3.1).
 * Static CSS `touch-action` + `overscroll-behavior: contain` first, zero resting or global
 * non-passive scroll listeners, `0..16px` OS edge-back pass-through, trackpad inertia tail
 * filtering, no mid-gesture sheet↔scroll handoff, and deterministic `AbortSignal` teardown.
 */

export type GestureAxis = 'x' | 'y' | 'both';
export type GestureRole = 'splitter' | 'sheet' | 'swipe-row' | 'edge-back' | 'ptr' | 'pan-zoom' | 'sortable';

export interface DragFrame {
  readonly phase: 'start' | 'move' | 'end' | 'cancel';
  /** Cumulative px from lock origin. */
  readonly dx: number;
  readonly dy: number;
  /** RTL-normalized inline delta (`+` = toward inline-end in both LTR and RTL). */
  readonly inlineDx: number;
  /** Exponentially smoothed velocity in px/ms over the trailing 80ms window. */
  readonly vx: number;
  readonly vy: number;
  readonly pointerType: 'mouse' | 'touch' | 'pen';
}

export interface DragOptions {
  readonly signal: AbortSignal;
  readonly role: GestureRole;
  readonly axis: GestureAxis;
  readonly canStart?: (ev: PointerEvent) => boolean;
  readonly onFrame: (f: DragFrame) => void;
}

export interface PinchPanTransform {
  readonly x: number;
  readonly y: number;
  readonly scale: number;
  readonly active: boolean;
}

export interface PinchPanOptions {
  readonly signal: AbortSignal;
  /** Default `0.25`. */
  readonly minScale?: number;
  /** Default `8`. */
  readonly maxScale?: number;
  readonly onTransform: (t: PinchPanTransform) => void;
}

export interface OverscrollOptions {
  readonly signal: AbortSignal;
  readonly axis?: 'y' | 'x';
  readonly pullToRefresh?: { readonly threshold?: number; readonly onRefresh: () => Promise<void> };
}

export interface LongPressEvent {
  readonly target: HTMLElement;
  readonly clientX: number;
  readonly clientY: number;
  readonly pointerType: 'mouse' | 'touch' | 'pen';
  /** Arms an element-scoped touchmove scroll lock for the active touch gesture until `signal` aborts or touch ends. */
  lockScroll(signal: AbortSignal): void;
}

export interface LongPressOptions {
  readonly signal: AbortSignal;
  /** Default `500` ms. */
  readonly delayMs?: number;
  readonly onLongPress: (ev: LongPressEvent) => void;
  readonly onCancel?: () => void;
}

export interface WheelInertiaFilter {
  /** Returns `true` when `delta` at `timestampMs` belongs to a post-lift OS momentum decay tail. */
  isInertia(delta: number, timestampMs: number): boolean;
  reset(): void;
}

/** Horizontal viewport edge band (`0..16px`) reserved exclusively for OS system back/forward swipe. */
export const OS_EDGE_GUARD_PX = 16;
/** App `edge-back` activation band (`16..32px` from inline-start edge). */
export const APP_EDGE_BACK_MAX_PX = 32;

type PT = 'mouse' | 'touch' | 'pen';
const F = Number.isFinite, abs = Math.abs, mx = Math.max, mn = Math.min, hy = Math.hypot, ex = Math.exp,
  OVL = 'dialog,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay]',
  pp = new WeakMap<HTMLElement, Set<() => void>>(),
  on = (e: EventTarget | null, t: string, n: (ev: Event) => void, r: AddEventListenerOptions): void => { e?.addEventListener(t, n, r); },
  cap = (e: HTMLElement, t: number): void => { try { e.setPointerCapture?.(t); } catch {} },
  uncap = (e: HTMLElement, t: number): void => { try { if (e.hasPointerCapture?.(t)) e.releasePointerCapture(t); } catch {} },
  nPt = (e: string): PT => e === 'touch' || e === 'pen' ? e : 'mouse',
  badBtn = (e: PointerEvent): boolean => e.pointerType === 'mouse' ? e.button !== 0 : e.button > 0,
  isRtl = (e: HTMLElement): boolean => {
    let t = e.ownerDocument.defaultView?.getComputedStyle?.(e).direction;
    return t === 'rtl' ? !0 : t === 'ltr' ? !1 : e.closest('[dir]')?.getAttribute('dir') === 'rtl';
  },
  vwOf = (t: HTMLElement): number => { let e = t.ownerDocument.defaultView; return e ? e.visualViewport?.width ?? e.innerWidth : 0; },
  red = (t: HTMLElement): boolean => {
    let { documentElement: n, defaultView: e } = t.ownerDocument, r = (t.closest?.('[data-motion]') ?? n)?.getAttribute('data-motion');
    if (r === 'reduce' || r === 'reduced') return !0;
    if (!e) return !1;
    if (r !== 'full' && e.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return !0;
    for (let r of [t.style, e.getComputedStyle(t), n.style, e.getComputedStyle(n)]) {
      let e = r.getPropertyValue('--imp-motion-scale').trim();
      if (e) return Number(e) <= 0;
    }
    return !1;
  },
  sty = (e: HTMLElement, t: 'touchAction' | 'overscrollBehavior', n: string, r: AbortSignal): void => {
    if (e.style[t] === '') { e.style[t] = n; on(r, 'abort', () => { if (e.style[t] === n) e.style[t] = ''; }, { once: !0 }); }
  },
  bWin = (r: Window | null, t: Document, s: AbortSignal, n: () => void): void => {
    let e = { passive: !0, signal: s }; on(r, 'blur', n, e); on(t, 'visibilitychange', () => { if (t.hidden) n(); }, e);
  },
  bPtr = (s: EventTarget, a: HTMLElement, o: Window | null, i: Document, n: AbortSignal, c: (id: number) => boolean, r: () => void): void => {
    let e = { passive: !0, signal: n }, t = (e: Event) => { if (c((e as PointerEvent).pointerId)) r(); };
    on(s, 'pointercancel', t, e); on(a, 'lostpointercapture', (e) => { if (e.target === a) t(e); }, e); bWin(o, i, n, r);
  };

/** Returns `true` when `clientX` falls inside the `0..16px` OS edge-back pass-through zone. */
export function isInOsEdgeGuard(x: number, vw: number): boolean {
  return F(x) && F(vw) && vw > 32 && (x < 16 || x > vw - 16);
}

/** Static CSS `touch-action` policy for a gesture role and axis (`ui/SPEC.md` §3.1.1). */
export function touchActionForRole(r: GestureRole, a: GestureAxis = 'both'): 'none' | 'pan-x' | 'pan-y' | 'manipulation' {
  return r === 'splitter' || r === 'pan-zoom' || r === 'sortable' ? 'none' : r === 'ptr' && a === 'x' ? 'pan-x' : 'pan-y';
}

/** Rubber-band damping (Apple UIScrollView asymptotic curve, `c = 0.55`): strictly bounded by `dimension`. */
export function rubberBand(o: number, d: number, c = 0.55): number {
  if (!F(o) || !F(d) || !F(c) || !o || d <= 0 || c <= 0) return 0;
  let e = abs(o);
  return (o < 0 ? -1 : 1) * mn((e * d * c) / (d + c * e), d);
}

/** Deceleration projection (`d = 0.998/ms`) selecting the nearest detent/snap point. */
export function projectSnap(p: number, vel: number, ds: readonly number[]): number {
  if (!ds.length) return p;
  let s = p + ((F(vel) ? vel : 0) * 0.998) / (1 - 0.998), t = ds[0]!, a = abs(t - s);
  for (let e = 1; e < ds.length; e++) { let n = ds[e]!, r = abs(n - s); if (r < a) { t = n; a = r; } }
  return t;
}

/** Stateful trackpad/wheel momentum tail classifier (`140ms` inter-event decay window). */
export function createWheelInertiaFilter(): WheelInertiaFilter {
  let c = -Infinity, n = 0, r = 0, s = 0, a = !1;
  return {
    reset() { c = -Infinity; n = r = s = 0; a = !1; },
    isInertia(t: number, i: number): boolean {
      if (!F(t) || !F(i) || !t) return a;
      let l = i - c, e = abs(t), o = abs(n), d = l > 140 || l < 0 || (n !== 0 && t * n < 0) || e > o * 1.15 + 0.5;
      c = i; n = t;
      if (d) { r = e; s = 0; return a = !1; }
      if (e > r) r = e;
      if (a) return !0;
      if (e < o) s++; else if (e > o * 1.02) s = 0;
      return s >= 2 && e <= r * 0.92 ? (a = !0) : !1;
    },
  };
}

export function attachDrag(el: HTMLElement, o: DragOptions): void {
  let { signal: e, role: t, axis: i } = o;
  if (e.aborted) return;
  let b = el.ownerDocument, er = b.defaultView, f: EventTarget = er ?? b, es = t === 'sheet' || t === 'ptr';
  sty(el, 'touchAction', touchActionForRole(t, i), e);
  if (es) sty(el, 'overscrollBehavior', 'contain', e);

  let g: AbortController | null = null, h: AbortController | null = null, n = -1, r = !1, ea: PT = 'mouse',
    k = !1, w = 0, y = 0, x = 0, z = 0, c = 0, l = 0, m = 0, s = 0, a = 0, v = !1, eo = !1, ei = !1,
    dis = () => { let e = h; h = null; e?.abort(); },
    emit = (phase: DragFrame['phase'], t: number, n: number, r: number, s: number) => {
      let e = (i === 'y' ? 0 : t - x) || 0, dy = (i === 'x' ? 0 : n - z) || 0;
      o.onFrame({ phase, dx: e, dy, inlineDx: (k ? -e : e) || 0, vx: (i === 'y' ? 0 : r) || 0, vy: (i === 'x' ? 0 : s) || 0, pointerType: ea });
    },
    td = (s: boolean) => { dis(); let e = n, t = g; n = -1; if (s && e !== -1 && r) uncap(el, e); r = !1; g = null; t?.abort(); },
    cxl = () => { if (n === -1) return; let e = r, t = c, s = l; td(!0); if (e) emit('cancel', t, s, 0, 0); },
    d = pp.get(el) ?? (pp.set(el, new Set()), pp.get(el)!),
    onP = () => { if (n !== -1 && !r) td(!1); };
  d.add(onP);

  on(el, 'pointerdown', (ec) => {
    let e = ec as PointerEvent;
    if (n !== -1) { if (!r && e.pointerType === 'touch' && e.pointerId !== n) td(!1); return; }
    if (!e.isPrimary || badBtn(e)) return;
    let d = nPt(e.pointerType), u = vwOf(el), q = isRtl(el);
    if (t === 'edge-back') { let t = q && u > 0 ? u - e.clientX : e.clientX; if (t < 16 || t > 32) return; }
    else if (d === 'touch' && t !== 'splitter' && isInOsEdgeGuard(e.clientX, u)) return;
    if (t === 'ptr' && el.closest(OVL)) return;
    let j = t === 'sheet' && el.scrollHeight > el.clientHeight + 1, p = el.scrollTop <= 0;
    if (((j || t === 'ptr') && !p) || (o.canStart && !o.canStart(e))) return;

    n = e.pointerId; r = v = !1; ea = d; k = q;
    w = x = c = e.clientX; y = z = l = e.clientY; m = e.timeStamp; s = a = 0; eo = j; ei = p;
    let ee = d === 'touch' ? 10 : 4;
    if (d === 'touch' && es && i !== 'x' && p) {
      dis(); let e = h = new AbortController(), t = { passive: !0, signal: e.signal };
      on(el, 'touchmove', (a) => {
        let e = a as TouchEvent;
        if (e.touches.length !== 1) return dis();
        let n = e.touches[0]!, s = n.clientX - w, t = n.clientY - y;
        if (!r) { if (hy(s, t) < ee) return; if (!(t > 0 && abs(t) > abs(s))) return dis(); }
        if (e.cancelable) e.preventDefault();
      }, { passive: false, signal: e.signal });
      on(el, 'touchend', dis, t); on(el, 'touchcancel', dis, t);
    }
    let et = g = new AbortController(), en = { passive: !0, signal: et.signal };
    on(f, 'pointermove', (p) => {
      let o = p as PointerEvent;
      if (o.pointerId !== n) return;
      let d = o.clientX, u = o.clientY, e = o.timeStamp - m;
      if (!r) {
        let p = d - w, b = u - y, f = abs(p), g = abs(b);
        if (hy(p, b) < ee) return;
        if (t === 'swipe-row' || t === 'edge-back') { if (f <= 1.5 * g || (t === 'edge-back' && (k ? -p : p) <= 0)) return td(!1); }
        else if (eo || t === 'ptr') { if (!ei || b <= 0 || g <= f) return td(!1); }
        else if (t !== 'splitter' && ((i === 'x' && f < g) || (i === 'y' && g < f))) return td(!1);
        r = !0; x = c = d; z = l = u;
        if (e > 0 && e <= 160) { s = p / e; a = b / e; v = !0; }
        m = o.timeStamp; cap(el, n); return emit('start', d, u, s, a);
      }
      if (e > 0) {
        let n = (d - c) / e, r = (u - l) / e;
        if (!v) { s = n; a = r; v = !0; } else { let t = 1 - ex(-e / 80); s += t * (n - s); a += t * (r - a); }
        m = o.timeStamp;
      }
      c = d; l = u; emit('move', d, u, s, a);
    }, en);
    on(f, 'pointerup', (p) => {
      let i = p as PointerEvent;
      if (i.pointerId !== n) return;
      if (!r) return td(!1);
      let e = i.timeStamp - m, t = s, o = a, d = i.clientX, u = i.clientY;
      if (e > 80) { let n = ex(-(e - 80) / 40); t *= n; o *= n; if (abs(t) < 0.01) t = 0; if (abs(o) < 0.01) o = 0; }
      else if (e > 0 && (d !== c || u !== l)) { let n = 1 - ex(-e / 80); t += n * ((d - c) / e - t); o += n * ((u - l) / e - o); }
      td(!0); emit('end', d, u, t, o);
    }, en);
    bPtr(f, el, er, b, et.signal, (e) => e === n, cxl);
  }, { passive: !0, signal: e });
  on(e, 'abort', () => { d.delete(onP); cxl(); }, { once: !0 });
}

export function attachPinchPan(el: HTMLElement, o: PinchPanOptions): void {
  let t = o.signal;
  if (t.aborted) return;
  let b = o.minScale ?? 0.25, v = mx(b, o.maxScale ?? 8), a = el.ownerDocument, f = a.defaultView, i: EventTarget = f ?? a,
    e = new Map<number, { x: number; y: number }>(), n: AbortController | null = null,
    r = 0, s = 0, c = 1, l = 0, d = 0, g = 0, u = 0, p = 0, m = 1,
    emit = (active: boolean) => o.onTransform({ x: r || 0, y: s || 0, scale: c, active }),
    anc = () => {
      let [t, n] = e.values();
      if (!t) return;
      l = n ? (t.x + n.x) * 0.5 : t.x; d = n ? (t.y + n.y) * 0.5 : t.y;
      g = n ? mx(1, hy(n.x - t.x, n.y - t.y)) : 0; u = r; p = s; m = c;
    },
    stop = (s: boolean) => {
      let t = e.size > 0, r = n;
      for (let t of e.keys()) uncap(el, t);
      e.clear(); n = null; r?.abort();
      if (s && t) emit(!1);
    };
  sty(el, 'touchAction', 'none', t);
  on(el, 'pointerdown', (o) => {
    let t = o as PointerEvent;
    if ((t.pointerType === 'mouse' && t.button !== 0) || (t.pointerType === 'touch' && !e.size && isInOsEdgeGuard(t.clientX, vwOf(el))) || e.size >= 2) return;
    e.set(t.pointerId, { x: t.clientX, y: t.clientY }); cap(el, t.pointerId);
    if (e.size === 2) pp.get(el)?.forEach((e) => e());
    anc();
    if (!n) {
      let t = n = new AbortController(), o = { passive: !0, signal: t.signal };
      on(i, 'pointermove', (i) => {
        let a = i as PointerEvent, o = e.get(a.pointerId);
        if (!o) return;
        o.x = a.clientX; o.y = a.clientY;
        let [t, n] = e.values();
        if (t && !n) { r = u + (t.x - l); s = p + (t.y - d); }
        else if (t && n) {
          let i = (t.x + n.x) * 0.5, f = (t.y + n.y) * 0.5, a = mn(v, mx(b, m * (mx(1, hy(n.x - t.x, n.y - t.y)) / g))),
            o = a / m, e = el.getBoundingClientRect();
          c = a; r = i - e.left - (l - e.left - u) * o; s = f - e.top - (d - e.top - p) * o;
        }
        emit(!0);
      }, o);
      on(i, 'pointerup', (r) => {
        let t = (r as PointerEvent).pointerId;
        if (!e.delete(t)) return;
        uncap(el, t);
        if (!e.size) { let e = n; n = null; e?.abort(); emit(!1); } else anc();
      }, o);
      bPtr(i, el, f, a, t.signal, (t) => e.has(t), () => stop(!0));
    }
    emit(!0);
  }, { passive: !0, signal: t });
  on(t, 'abort', () => stop(!1), { once: !0 });
}

export function attachOverscroll(el: HTMLElement, o: OverscrollOptions): void {
  let t = o.signal;
  if (t.aborted) return;
  let e = o.axis === 'x', s = o.pullToRefresh, p = s?.threshold ?? 64, m = el.ownerDocument, v = m.defaultView,
    u = createWheelInertiaFilter(), c: AbortController | null = null, n: ReturnType<typeof setTimeout> | null = null,
    r = 0, a = 0, b = 0, i: string | null = null, l: string | null = null, d = !1,
    rtl = () => e && isRtl(el),
    pos = () => e ? abs(el.scrollLeft) : el.scrollTop,
    dim = () => mx(1, (e ? el.clientWidth : el.clientHeight) || 320),
    okP = () => !!s && !el.closest(OVL),
    vis = (r: number) => {
      let t = red(el) ? 0 : r, n = el.style;
      if (t === b) return;
      if (!(b = t)) { n.transform = i ?? ''; n.willChange = l ?? ''; i = l = null; el.removeAttribute('data-overscroll'); }
      else {
        if (i === null) { i = n.transform; l = n.willChange; }
        n.willChange = 'transform';
        n.transform = e ? `translate3d(${rtl() ? -t : t}px, 0, 0)` : `translate3d(0, ${t}px, 0)`;
        el.setAttribute('data-overscroll', t > 0 ? 'start' : 'end');
      }
    },
    run = () => {
      if (!s || d || !okP()) return;
      d = !0; el.setAttribute('data-refreshing', '');
      void Promise.resolve().then(() => s.onRefresh()).finally(() => { d = !1; if (!t.aborted) el.removeAttribute('data-refreshing'); });
    },
    dis = () => { let e = c; c = null; e?.abort(); vis(0); },
    rstW = () => { r = a = 0; vis(0); };
  sty(el, 'touchAction', e ? 'pan-x' : 'pan-y', t);
  sty(el, 'overscrollBehavior', 'contain', t);

  on(el, 'touchstart', (i) => {
    let s = i as TouchEvent; dis();
    if (s.touches.length !== 1) return;
    let t = s.touches[0]!;
    if (isInOsEdgeGuard(t.clientX, vwOf(el))) return;
    let a = pos(), l = a <= 0, d = a >= mx(0, e ? el.scrollWidth - el.clientWidth : el.scrollHeight - el.clientHeight);
    if (!l && !d) return;
    let b = t.clientX, f = t.clientY, g = rtl() ? -1 : 1, u = !1, r = 0, n = c = new AbortController(), o = { passive: !0, signal: n.signal };
    on(el, 'touchmove', (p) => {
      let n = p as TouchEvent;
      if (n.touches.length !== 1) return dis();
      let s = n.touches[0]!, a = s.clientX - b, o = s.clientY - f, t = e ? a * g : o, i = e ? o : a, c = (l && t > 0) || (d && t < 0);
      if (!u) { if (hy(t, i) < 10) return; if (abs(t) <= abs(i) || !c) return dis(); u = !0; }
      if (c) { if (n.cancelable) n.preventDefault(); r = t > 0 ? mx(0, t - 10) : mn(0, t + 10); vis(rubberBand(r, dim())); }
      else { r = 0; vis(0); }
    }, { passive: false, signal: n.signal });
    on(el, 'touchend', () => { let e = r; dis(); if (e >= p && okP()) run(); }, o);
    on(el, 'touchcancel', dis, o);
    bWin(v, m, n.signal, dis);
  }, { passive: !0, signal: t });

  on(el, 'wheel', (i) => {
    let t = i as WheelEvent, o = e ? (rtl() ? -t.deltaX : t.deltaX) : t.deltaY;
    if (!o) return;
    let s = o * (t.deltaMode === 1 ? 16 : t.deltaMode === 2 ? dim() : 1);
    if (u.isInertia(s, t.timeStamp)) return;
    if (!t.deltaMode && pos() <= 0 && s < 0) {
      r -= s; a++; vis(rubberBand(r, dim()));
      if (a >= 2 && r >= p && okP()) { r = a = 0; run(); }
      if (n !== null) clearTimeout(n);
      n = setTimeout(() => { n = null; rstW(); }, 140);
    } else if (r > 0) rstW();
  }, { passive: !0, signal: t });
  on(t, 'abort', () => { if (n !== null) { clearTimeout(n); n = null; } r = 0; u.reset(); dis(); el.removeAttribute('data-refreshing'); }, { once: !0 });
}

/** Long-press recognizer with pointer-type move-slop cancel and zero resting non-passive touch listeners. */
export function attachLongPress(el: HTMLElement, o: LongPressOptions): void {
  let e = o.signal;
  if (e.aborted) return;
  let g = mx(0, o.delayMs ?? 500), r = el.ownerDocument, l = r.defaultView, s: EventTarget = l ?? r,
    t: ReturnType<typeof setTimeout> | null = null, d: AbortController | null = null, n = -1, a = !1,
    clr = (s: boolean) => {
      let e = t !== null && !a, r = d;
      if (t !== null) { clearTimeout(t); t = null; }
      n = -1; a = !1; d = null; r?.abort();
      if (s && e) o.onCancel?.();
    };
  on(el, 'pointerdown', (f) => {
    let e = f as PointerEvent;
    if (n !== -1 || !e.isPrimary || badBtn(e)) return;
    let i = nPt(e.pointerType);
    if (i === 'touch' && isInOsEdgeGuard(e.clientX, vwOf(el))) return;
    let u = e.clientX, p = e.clientY, b = i === 'touch' ? 10 : 4, m = d = new AbortController(), c = { passive: !0, signal: m.signal };
    n = e.pointerId; a = !1;
    t = setTimeout(() => {
      t = null; a = !0;
      o.onLongPress({
        target: el, clientX: u, clientY: p, pointerType: i,
        lockScroll(q) {
          let w = o.signal;
          if (i !== 'touch' || q.aborted || w.aborted) return;
          let k = new AbortController(), x = () => k.abort(), s = { passive: !0, signal: k.signal }, z = { once: !0, signal: k.signal };
          on(el, 'touchmove', (v) => { if (v.cancelable) v.preventDefault(); }, { passive: false, signal: k.signal });
          on(el, 'touchend', x, s); on(el, 'touchcancel', x, s); on(q, 'abort', x, z); on(w, 'abort', x, z); bWin(l, r, k.signal, x);
        },
      });
      clr(!1);
    }, g);
    on(s, 'pointermove', (t) => { let e = t as PointerEvent; if (e.pointerId === n && hy(e.clientX - u, e.clientY - p) > b) clr(!0); }, c);
    on(s, 'pointerup', (e) => { if ((e as PointerEvent).pointerId === n) clr(!0); }, c);
    on(s, 'scroll', (t) => { let e = t.target; if (e === r || e === l || (e instanceof Node && e.contains(el))) clr(!0); }, { capture: !0, ...c });
    bPtr(s, el, l, r, m.signal, (e) => e === n, () => clr(!0));
  }, { passive: !0, signal: e });
  on(e, 'abort', () => clr(!1), { once: !0 });
}
