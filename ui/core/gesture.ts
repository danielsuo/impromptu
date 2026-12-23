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
  nz = (v: number): number => v === 0 ? 0 : v,
  OVL = 'dialog,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay]',
  pp = new WeakMap<HTMLElement, Set<() => void>>(),
  on = (t: EventTarget | null, e: string, f: (ev: Event) => void, o: AddEventListenerOptions): void => { t?.addEventListener(e, f, o); },
  po = (signal: AbortSignal): AddEventListenerOptions => ({ passive: !0, signal }),
  once = (s: AbortSignal, f: () => void): void => on(s, 'abort', f, { once: !0 }),
  cap = (el: HTMLElement, id: number): void => { try { el.setPointerCapture?.(id); } catch {} },
  uncap = (el: HTMLElement, id: number): void => { try { if (el.hasPointerCapture?.(id)) el.releasePointerCapture(id); } catch {} },
  nPt = (t: string): PT => t === 'touch' || t === 'pen' ? t : 'mouse',
  badBtn = (e: PointerEvent): boolean => e.pointerType === 'mouse' ? e.button !== 0 : e.button > 0,
  isRtl = (el: HTMLElement): boolean => {
    let d = el.ownerDocument.defaultView?.getComputedStyle?.(el).direction;
    return d === 'rtl' ? !0 : d === 'ltr' ? !1 : el.closest('[dir]')?.getAttribute('dir') === 'rtl';
  },
  vwOf = (el: HTMLElement): number => { let w = el.ownerDocument.defaultView; return w ? w.visualViewport?.width ?? w.innerWidth : 0; },
  red = (el: HTMLElement): boolean => {
    let { documentElement: r, defaultView: w } = el.ownerDocument, dm = (el.closest?.('[data-motion]') ?? r)?.getAttribute('data-motion');
    if (dm === 'reduce' || dm === 'reduced') return !0;
    if (!w) return !1;
    if (dm !== 'full' && w.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return !0;
    for (let s of [el.style, w.getComputedStyle(el), r.style, w.getComputedStyle(r)]) {
      let v = s.getPropertyValue('--imp-motion-scale').trim();
      if (v) return Number(v) <= 0;
    }
    return !1;
  },
  sty = (el: HTMLElement, p: 'touchAction' | 'overscrollBehavior', v: string, s: AbortSignal): void => {
    if (el.style[p] === '') { el.style[p] = v; once(s, () => { if (el.style[p] === v) el.style[p] = ''; }); }
  },
  bWin = (w: Window | null, d: Document, s: AbortSignal, f: () => void): void => {
    let o = po(s); on(w, 'blur', f, o); on(d, 'visibilitychange', () => { if (d.hidden) f(); }, o);
  },
  bPtr = (g: EventTarget, el: HTMLElement, w: Window | null, d: Document, s: AbortSignal, m: (id: number) => boolean, f: () => void): void => {
    let o = po(s), h = (e: Event) => { if (m((e as PointerEvent).pointerId)) f(); };
    on(g, 'pointercancel', h, o); on(el, 'lostpointercapture', h, o); bWin(w, d, s, f);
  },
  endC = (c: AbortController | null): void => { c?.abort(); };

/** Returns `true` when `clientX` falls inside the `0..16px` OS edge-back pass-through zone. */
export function isInOsEdgeGuard(x: number, vw: number): boolean {
  return F(x) && F(vw) && vw > 32 && (x < 16 || x > vw - 16);
}

/** Static CSS `touch-action` policy for a gesture role and axis (`ui/SPEC.md` §3.1.1). */
export function touchActionForRole(r: GestureRole, a: GestureAxis = 'both'): 'none' | 'pan-x' | 'pan-y' | 'manipulation' {
  return r === 'splitter' || r === 'pan-zoom' || r === 'sortable' ? 'none' : (r === 'ptr' || r === 'sheet') && a === 'x' ? 'pan-x' : 'pan-y';
}

/** Rubber-band damping (Apple UIScrollView asymptotic curve, `c = 0.55`): strictly bounded by `dimension`. */
export function rubberBand(o: number, d: number, c = 0.55): number {
  if (!F(o) || !F(d) || !F(c) || !o || d <= 0 || c <= 0) return 0;
  let a = abs(o);
  return (o < 0 ? -1 : 1) * mn((a * d * c) / (d + c * a), d);
}

/** Deceleration projection (`d = 0.998/ms`) selecting the nearest detent/snap point. */
export function projectSnap(p: number, vel: number, ds: readonly number[]): number {
  if (!ds.length) return p;
  let pr = p + ((F(vel) ? vel : 0) * 0.998) / (1 - 0.998), b = ds[0]!, bd = abs(b - pr);
  for (let i = 1; i < ds.length; i++) { let c = ds[i]!, d = abs(c - pr); if (d < bd) { b = c; bd = d; } }
  return b;
}

/** Stateful trackpad/wheel momentum tail classifier (`140ms` inter-event decay window). */
export function createWheelInertiaFilter(): WheelInertiaFilter {
  let lt = -Infinity, ld = 0, pk = 0, st = 0, tl = !1;
  return {
    reset() { lt = -Infinity; ld = pk = st = 0; tl = !1; },
    isInertia(d: number, t: number): boolean {
      if (!F(d) || !F(t) || !d) return tl;
      let g = t - lt, a = abs(d), pa = abs(ld), brk = g > 140 || g < 0 || (ld !== 0 && d * ld < 0) || a > pa * 1.15 + 0.5;
      lt = t; ld = d;
      if (brk) { pk = a; st = 0; return tl = !1; }
      if (a > pk) pk = a;
      if (tl) return !0;
      if (a < pa) st++; else if (a > pa * 1.02) st = 0;
      return st >= 2 && a <= pk * 0.92 ? (tl = !0) : !1;
    },
  };
}

export function attachDrag(el: HTMLElement, o: DragOptions): void {
  let { signal: sig, role, axis } = o;
  if (sig.aborted) return;
  let d = el.ownerDocument, w = d.defaultView, g: EventTarget = w ?? d, isSP = role === 'sheet' || role === 'ptr';
  sty(el, 'touchAction', touchActionForRole(role, axis), sig);
  if (isSP) sty(el, 'overscrollBehavior', 'contain', sig);

  let sc: AbortController | null = null, tc: AbortController | null = null, id = -1, lk = !1, pt: PT = 'mouse',
    rtl = !1, sx = 0, sy = 0, lx = 0, ly = 0, px = 0, py = 0, lt = 0, vx = 0, vy = 0, hv = !1, cs = !1, at0 = !1,
    dis = () => { let c = tc; tc = null; endC(c); },
    emit = (phase: DragFrame['phase'], x: number, y: number, u: number, v: number) => {
      let dx = nz(axis === 'y' ? 0 : x - lx), dy = nz(axis === 'x' ? 0 : y - ly);
      o.onFrame({ phase, dx, dy, inlineDx: nz(rtl ? -dx : dx), vx: nz(axis === 'y' ? 0 : u), vy: nz(axis === 'x' ? 0 : v), pointerType: pt });
    },
    td = (rel: boolean) => { dis(); let i = id, c = sc; id = -1; if (rel && i !== -1 && lk) uncap(el, i); lk = !1; sc = null; endC(c); },
    cxl = () => { if (id === -1) return; let wl = lk, x = px, y = py; td(!0); if (wl) emit('cancel', x, y, 0, 0); },
    ps = pp.get(el) ?? (pp.set(el, new Set()), pp.get(el)!),
    onP = () => { if (id !== -1 && !lk) td(!1); };
  ps.add(onP);

  on(el, 'pointerdown', (r) => {
    let e = r as PointerEvent;
    if (id !== -1) { if (!lk && e.pointerType === 'touch' && e.pointerId !== id) td(!1); return; }
    if (!e.isPrimary || badBtn(e)) return;
    let t = nPt(e.pointerType), vw = vwOf(el), rt = isRtl(el);
    if (role === 'edge-back') { let sd = rt && vw > 0 ? vw - e.clientX : e.clientX; if (sd < 16 || sd > 32) return; }
    else if (t === 'touch' && role !== 'splitter' && isInOsEdgeGuard(e.clientX, vw)) return;
    if (role === 'ptr' && el.closest(OVL)) return;
    let can = role === 'sheet' && el.scrollHeight > el.clientHeight + 1, top = el.scrollTop <= 0;
    if (((can || role === 'ptr') && !top) || (o.canStart && !o.canStart(e))) return;

    id = e.pointerId; lk = hv = !1; pt = t; rtl = rt;
    sx = lx = px = e.clientX; sy = ly = py = e.clientY; lt = e.timeStamp; vx = vy = 0; cs = can; at0 = top;
    let sl = t === 'touch' ? 10 : 4;
    if (t === 'touch' && isSP && top) {
      dis(); let ac = tc = new AbortController(), tp = po(ac.signal);
      on(el, 'touchmove', (tv) => {
        let q = tv as TouchEvent;
        if (q.touches.length !== 1) return dis();
        let h = q.touches[0]!, dx = h.clientX - sx, dy = h.clientY - sy;
        if (!lk) { if (hy(dx, dy) < sl) return; if (!(dy > 0 && abs(dy) > abs(dx))) return dis(); }
        if (q.cancelable) q.preventDefault();
      }, { passive: false, signal: ac.signal });
      on(el, 'touchend', dis, tp); on(el, 'touchcancel', dis, tp);
    }
    let c = sc = new AbortController(), to = po(c.signal);
    on(g, 'pointermove', (mv) => {
      let m = mv as PointerEvent;
      if (m.pointerId !== id) return;
      let x = m.clientX, y = m.clientY, dt = m.timeStamp - lt;
      if (!lk) {
        let dx = x - sx, dy = y - sy, ax = abs(dx), ay = abs(dy);
        if (hy(dx, dy) < sl) return;
        if (role === 'swipe-row' || role === 'edge-back') { if (ax <= 1.5 * ay || (role === 'edge-back' && (rtl ? -dx : dx) <= 0)) return td(!1); }
        else if (cs || role === 'ptr') { if (!at0 || dy <= 0 || ay <= ax) return td(!1); }
        else if (role !== 'splitter' && ((axis === 'x' && ax < ay) || (axis === 'y' && ay < ax))) return td(!1);
        lk = !0; lx = px = x; ly = py = y;
        if (dt > 0 && dt <= 160) { vx = dx / dt; vy = dy / dt; hv = !0; }
        lt = m.timeStamp; cap(el, id); return emit('start', x, y, vx, vy);
      }
      if (dt > 0) {
        let ix = (x - px) / dt, iy = (y - py) / dt;
        if (!hv) { vx = ix; vy = iy; hv = !0; } else { let a = 1 - ex(-dt / 80); vx += a * (ix - vx); vy += a * (iy - vy); }
        lt = m.timeStamp;
      }
      px = x; py = y; emit('move', x, y, vx, vy);
    }, to);
    on(g, 'pointerup', (uv) => {
      let u = uv as PointerEvent;
      if (u.pointerId !== id) return;
      if (!lk) return td(!1);
      let dt = u.timeStamp - lt, evx = vx, evy = vy, x = u.clientX, y = u.clientY;
      if (dt > 80) { let k = ex(-(dt - 80) / 40); evx *= k; evy *= k; if (abs(evx) < 0.01) evx = 0; if (abs(evy) < 0.01) evy = 0; }
      else if (dt > 0 && (x !== px || y !== py)) { let a = 1 - ex(-dt / 80); evx += a * ((x - px) / dt - evx); evy += a * ((y - py) / dt - evy); }
      td(!0); emit('end', x, y, evx, evy);
    }, to);
    bPtr(g, el, w, d, c.signal, (i) => i === id, cxl);
  }, po(sig));
  once(sig, () => { ps.delete(onP); cxl(); });
}

export function attachPinchPan(el: HTMLElement, o: PinchPanOptions): void {
  let sig = o.signal;
  if (sig.aborted) return;
  let lo = o.minScale ?? 0.25, hi = mx(lo, o.maxScale ?? 8), d = el.ownerDocument, w = d.defaultView, g: EventTarget = w ?? d,
    pts = new Map<number, { x: number; y: number }>(), sc: AbortController | null = null,
    tx = 0, ty = 0, s = 1, amx = 0, amy = 0, ad = 0, atx = 0, aty = 0, as = 1,
    emit = (active: boolean) => o.onTransform({ x: nz(tx), y: nz(ty), scale: s, active }),
    anc = () => {
      let [a, b] = pts.values();
      if (!a) return;
      amx = b ? (a.x + b.x) * 0.5 : a.x; amy = b ? (a.y + b.y) * 0.5 : a.y;
      ad = b ? mx(1, hy(b.x - a.x, b.y - a.y)) : 0; atx = tx; aty = ty; as = s;
    },
    stop = (end: boolean) => {
      let wa = pts.size > 0, c = sc;
      for (let i of pts.keys()) uncap(el, i);
      pts.clear(); sc = null; endC(c);
      if (end && wa) emit(!1);
    };
  sty(el, 'touchAction', 'none', sig);
  on(el, 'pointerdown', (r) => {
    let e = r as PointerEvent;
    if ((e.pointerType === 'mouse' && e.button !== 0) || (e.pointerType === 'touch' && !pts.size && isInOsEdgeGuard(e.clientX, vwOf(el))) || pts.size >= 2) return;
    pts.set(e.pointerId, { x: e.clientX, y: e.clientY }); cap(el, e.pointerId);
    if (pts.size === 2) pp.get(el)?.forEach((f) => f());
    anc();
    if (!sc) {
      let c = sc = new AbortController(), to = po(c.signal);
      on(g, 'pointermove', (mv) => {
        let m = mv as PointerEvent, p = pts.get(m.pointerId);
        if (!p) return;
        p.x = m.clientX; p.y = m.clientY;
        let [a, b] = pts.values();
        if (a && !b) { tx = atx + (a.x - amx); ty = aty + (a.y - amy); }
        else if (a && b) {
          let cx = (a.x + b.x) * 0.5, cy = (a.y + b.y) * 0.5, ns = mn(hi, mx(lo, as * (mx(1, hy(b.x - a.x, b.y - a.y)) / ad))),
            rt = ns / as, rc = el.getBoundingClientRect();
          s = ns; tx = cx - rc.left - (amx - rc.left - atx) * rt; ty = cy - rc.top - (amy - rc.top - aty) * rt;
        }
        emit(!0);
      }, to);
      on(g, 'pointerup', (uv) => {
        let i = (uv as PointerEvent).pointerId;
        if (!pts.delete(i)) return;
        uncap(el, i);
        if (!pts.size) { let k = sc; sc = null; endC(k); emit(!1); } else anc();
      }, to);
      bPtr(g, el, w, d, c.signal, (i) => pts.has(i), () => stop(!0));
    }
    emit(!0);
  }, po(sig));
  once(sig, () => stop(!1));
}

export function attachOverscroll(el: HTMLElement, o: OverscrollOptions): void {
  let sig = o.signal;
  if (sig.aborted) return;
  let isX = o.axis === 'x', ptr = o.pullToRefresh, thr = ptr?.threshold ?? 64, d = el.ownerDocument, w = d.defaultView,
    inf = createWheelInertiaFilter(), tc: AbortController | null = null, wt: ReturnType<typeof setTimeout> | null = null,
    wp = 0, ws = 0, ao = 0, stf: string | null = null, swc: string | null = null, ref = !1,
    rtl = () => isX && isRtl(el),
    pos = () => isX ? abs(el.scrollLeft) : el.scrollTop,
    dim = () => mx(1, (isX ? el.clientWidth : el.clientHeight) || 320),
    okP = () => !!ptr && !el.closest(OVL),
    vis = (px: number) => {
      let v = red(el) ? 0 : px, st = el.style;
      if (v === ao) return;
      if (!(ao = v)) { st.transform = stf ?? ''; st.willChange = swc ?? ''; stf = swc = null; el.removeAttribute('data-overscroll'); }
      else {
        if (stf === null) { stf = st.transform; swc = st.willChange; }
        st.willChange = 'transform';
        st.transform = isX ? `translate3d(${rtl() ? -v : v}px, 0, 0)` : `translate3d(0, ${v}px, 0)`;
        el.setAttribute('data-overscroll', v > 0 ? 'start' : 'end');
      }
    },
    run = () => {
      if (!ptr || ref || !okP()) return;
      ref = !0; el.setAttribute('data-refreshing', '');
      void Promise.resolve().then(() => ptr.onRefresh()).finally(() => { ref = !1; if (!sig.aborted) el.removeAttribute('data-refreshing'); });
    },
    dis = () => { let c = tc; tc = null; endC(c); vis(0); },
    rstW = () => { wp = ws = 0; vis(0); };
  sty(el, 'touchAction', isX ? 'pan-x' : 'pan-y', sig);
  sty(el, 'overscrollBehavior', 'contain', sig);

  on(el, 'touchstart', (r) => {
    let e = r as TouchEvent; dis();
    if (e.touches.length !== 1) return;
    let t0 = e.touches[0]!;
    if (isInOsEdgeGuard(t0.clientX, vwOf(el))) return;
    let p = pos(), aS = p <= 0, aE = p >= mx(0, isX ? el.scrollWidth - el.clientWidth : el.scrollHeight - el.clientHeight);
    if (!aS && !aE) return;
    let sx = t0.clientX, sy = t0.clientY, sgn = rtl() ? -1 : 1, pull = !1, rp = 0, c = tc = new AbortController(), tp = po(c.signal);
    on(el, 'touchmove', (mv) => {
      let m = mv as TouchEvent;
      if (m.touches.length !== 1) return dis();
      let t = m.touches[0]!, dx = t.clientX - sx, dy = t.clientY - sy, pr = isX ? dx * sgn : dy, cr = isX ? dy : dx, past = (aS && pr > 0) || (aE && pr < 0);
      if (!pull) { if (hy(pr, cr) < 10) return; if (abs(pr) <= abs(cr) || !past) return dis(); pull = !0; }
      if (past) { if (m.cancelable) m.preventDefault(); rp = pr > 0 ? mx(0, pr - 10) : mn(0, pr + 10); vis(rubberBand(rp, dim())); }
      else { rp = 0; vis(0); }
    }, { passive: false, signal: c.signal });
    on(el, 'touchend', () => { let fp = rp; dis(); if (fp >= thr && okP()) run(); }, tp);
    on(el, 'touchcancel', dis, tp);
    bWin(w, d, c.signal, dis);
  }, po(sig));

  on(el, 'wheel', (r) => {
    let e = r as WheelEvent, raw = isX ? (rtl() ? -e.deltaX : e.deltaX) : e.deltaY;
    if (!raw) return;
    let dl = raw * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? dim() : 1);
    if (inf.isInertia(dl, e.timeStamp)) return;
    if (!e.deltaMode && pos() <= 0 && dl < 0) {
      wp -= dl; ws++; vis(rubberBand(wp, dim()));
      if (ws >= 2 && wp >= thr && okP()) { wp = ws = 0; run(); }
      if (wt !== null) clearTimeout(wt);
      wt = setTimeout(() => { wt = null; rstW(); }, 140);
    } else if (wp > 0) rstW();
  }, po(sig));
  once(sig, () => { if (wt !== null) { clearTimeout(wt); wt = null; } wp = 0; inf.reset(); dis(); el.removeAttribute('data-refreshing'); });
}

/** Long-press recognizer with pointer-type move-slop cancel and zero non-passive touch listeners. */
export function attachLongPress(el: HTMLElement, o: LongPressOptions): void {
  let sig = o.signal;
  if (sig.aborted) return;
  let ms = mx(0, o.delayMs ?? 500), d = el.ownerDocument, w = d.defaultView, g: EventTarget = w ?? d,
    tm: ReturnType<typeof setTimeout> | null = null, tc: AbortController | null = null, id = -1, fd = !1,
    clr = (n: boolean) => {
      let wp = tm !== null && !fd, c = tc;
      if (tm !== null) { clearTimeout(tm); tm = null; }
      id = -1; fd = !1; tc = null; endC(c);
      if (n && wp) o.onCancel?.();
    };
  on(el, 'pointerdown', (r) => {
    let e = r as PointerEvent;
    if (id !== -1 || !e.isPrimary || badBtn(e)) return;
    let pt = nPt(e.pointerType);
    if (pt === 'touch' && isInOsEdgeGuard(e.clientX, vwOf(el))) return;
    let sx = e.clientX, sy = e.clientY, sl = pt === 'touch' ? 10 : 4, c = tc = new AbortController(), to = po(c.signal);
    id = e.pointerId; fd = !1;
    tm = setTimeout(() => { tm = null; fd = !0; o.onLongPress({ target: el, clientX: sx, clientY: sy, pointerType: pt }); clr(!1); }, ms);
    on(g, 'pointermove', (mv) => { let m = mv as PointerEvent; if (m.pointerId === id && hy(m.clientX - sx, m.clientY - sy) > sl) clr(!0); }, to);
    on(g, 'pointerup', (uv) => { if ((uv as PointerEvent).pointerId === id) clr(!0); }, to);
    on(g, 'scroll', (sv) => { let t = sv.target; if (t === d || t === w || (t instanceof Node && t.contains(el))) clr(!0); }, { capture: !0, ...to });
    bPtr(g, el, w, d, c.signal, (i) => i === id, () => clr(!0));
  }, po(sig));
  once(sig, () => clr(!1));
}
