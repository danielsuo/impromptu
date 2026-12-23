/**
 * Top-Layer `popover="manual"` anchor positioning engine (`ui/SPEC.md` §6.4).
 * RTL-logical placements, flip, shift, arrow, reserved-inset + `visualViewport`/keyboard
 * `safeWorkRect` clamping, exact `--imp-transform-origin`, and `AbortSignal` auto-update cleanup.
 */

export type Placement = `${'top' | 'bottom' | 'start' | 'end'}${'' | '-start' | '-end'}`;

export type PhysicalSide = 'top' | 'bottom' | 'left' | 'right';

export interface RectLike {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
}

export interface FloatingOptions {
  /** RTL-logical placement; default `'bottom-start'`. */
  readonly placement?: Placement;
  /** Main-axis offset from anchor in px; default `6`. */
  readonly offset?: number;
  /** Flip to opposite side when overflowing `safeRect`; default `true`. */
  readonly flip?: boolean;
  /** Shift and clamp inside `safeRect` with 8px padding; default `true`. */
  readonly shift?: boolean;
  /** Lock floating inline-size to anchor width (select / combobox popups). */
  readonly matchWidth?: boolean;
  readonly arrow?: HTMLElement;
  /** Defaults to enclosing `[data-safe-work-rect]` host or `visualViewport` minus `--imp-reserve-*`. */
  readonly safeRect?: () => DOMRectReadOnly;
  readonly signal: AbortSignal;
}

export interface ComputeFloatingInput {
  readonly anchorRect: RectLike;
  readonly floatingSize: { readonly width: number; readonly height: number };
  readonly safeRect: RectLike;
  readonly placement?: Placement;
  readonly offset?: number;
  readonly flip?: boolean;
  readonly shift?: boolean;
  readonly padding?: number;
  readonly rtl?: boolean;
  readonly arrowSize?: { readonly width: number; readonly height: number };
}

export interface FloatingPosition {
  readonly x: number;
  readonly y: number;
  readonly placement: Placement;
  readonly side: PhysicalSide;
  readonly maxWidth: number;
  readonly maxHeight: number;
  /** Anchor contact point in floating-local px coordinates for `--imp-transform-origin`. */
  readonly transformOrigin: string;
  readonly arrowX: number | null;
  readonly arrowY: number | null;
}

type LS = 'top' | 'bottom' | 'start' | 'end';
type Al = 'center' | 'start' | 'end';
interface Host extends Element { readonly safeWorkRect?: DOMRectReadOnly | { readonly value: DOMRectReadOnly } }

const OPP: Record<LS, LS> = { top: 'bottom', bottom: 'top', start: 'end', end: 'start' },
  SEL = '[data-safe-work-rect]', TO = '--imp-transform-origin', INF = Infinity,
  mx = Math.max, mn = Math.min, fl = Math.floor, F = Number.isFinite, pf = parseFloat,
  mkR = (x: number, y: number, W: number, H: number): DOMRectReadOnly => {
    let w = mx(0, W), h = mx(0, H);
    if (typeof DOMRectReadOnly === 'function') return new DOMRectReadOnly(x, y, w, h);
    let r = { x, y, width: w, height: h, top: y, right: x + w, bottom: y + h, left: x };
    return { ...r, toJSON: () => ({ ...r }) };
  },
  clp = (v: number, a: number, b: number): number => b <= a ? a : mn(b, mx(a, v)),
  rh = (v: number): number => Math.round(v * 2) / 2 || 0,
  phys = (s: LS, rtl: boolean): PhysicalSide => s === 'start' ? (rtl ? 'right' : 'left') : s === 'end' ? (rtl ? 'left' : 'right') : s,
  isV = (s: PhysicalSide): boolean => s === 'top' || s === 'bottom',
  isR = (v: unknown): v is DOMRectReadOnly => !!v && typeof v === 'object' && ['left', 'top', 'width', 'height'].every((k) => typeof (v as Record<string, unknown>)[k] === 'number'),
  pPx = (r: string): number => { if (!r) return INF; let n = r.endsWith('px') ? pf(r) : -1; return F(n) ? n : -1; },
  ms = (el: HTMLElement): { width: number; height: number } => {
    let width = el.offsetWidth, height = el.offsetHeight;
    if (width > 0 || height > 0) return { width, height };
    let r = el.getBoundingClientRect();
    return { width: r.width, height: r.height };
  },
  on = (t: EventTarget | null | undefined, e: string, fn: (ev: Event) => void, o: AddEventListenerOptions): void => { t?.addEventListener(e, fn, o); };

/**
 * Resolves the active `safeWorkRect` from an enclosing `[data-safe-work-rect]` host or `visualViewport`
 * minus `--imp-reserve-{top,bottom,start,end}`, `--imp-inset-{top,right,bottom,left}`, and `--imp-inset-kb`.
 */
export function resolveSafeWorkRect(ctx?: Element | null): DOMRectReadOnly {
  let d = ctx?.ownerDocument ?? (typeof document !== 'undefined' ? document : null),
    w = d?.defaultView ?? (typeof window !== 'undefined' ? window : null);
  if (!d || !w) return mkR(0, 0, 0, 0);
  let sh = (ctx?.closest?.(SEL) ?? d.querySelector(SEL)) as Host | null, h = sh?.safeWorkRect;
  if (isR(h)) return h;
  if (h && typeof h === 'object' && isR(h.value)) return h.value;
  let vv = w.visualViewport, vL = vv?.offsetLeft ?? 0, vT = vv?.offsetTop ?? 0,
    vR = vL + (vv?.width ?? w.innerWidth), vB = vT + (vv?.height ?? w.innerHeight),
    st = w.getComputedStyle(sh ?? d.documentElement), rtl = st.direction === 'rtl',
    px = (k: string): number => { let n = pf(st.getPropertyValue('--imp-' + k)); return F(n) && n > 0 ? n : 0; },
    rs = px('reserve-start'), re = px('reserve-end'),
    kb = mx(0, px('inset-kb') - mx(0, w.innerHeight - vB)),
    l = vL + mx(rtl ? re : rs, px('inset-left')), t = vT + mx(px('reserve-top'), px('inset-top'));
  return mkR(l, t, vR - mx(rtl ? rs : re, px('inset-right')) - l, vB - mx(px('reserve-bottom'), px('inset-bottom')) - kb - t);
}

/** Pure deterministic Top-Layer placement solver (flip, shift, clamp, arrow, `--imp-transform-origin`). */
export function computeFloatingPosition(i: ComputeFloatingInput): FloatingPosition {
  let { anchorRect: a, safeRect: s, arrowSize: ar, floatingSize: fs } = i,
    off = i.offset ?? 6, sh = i.shift ?? !0, rtl = i.rtl ?? !1, rp = mx(0, i.padding ?? 8),
    px = s.width >= rp * 2 ? rp : 0, py = s.height >= rp * 2 ? rp : 0,
    x0 = s.left + px, x1 = s.right - px, y0 = s.top + py, y1 = s.bottom - py,
    iw = mx(0, x1 - x0), ih = mx(0, y1 - y0),
    [ls, al = 'center'] = (i.placement ?? 'bottom-start').split('-') as [LS, Al?],
    sp: Record<PhysicalSide, number> = { top: a.top - off - y0, bottom: y1 - a.bottom - off, left: a.left - off - x0, right: x1 - a.right - off },
    side = phys(ls, rtl), vt = isV(side), fw = mx(0, fs.width), fh = mx(0, fs.height);
  if ((i.flip ?? !0) && (vt ? fh : fw) > sp[side]) {
    let o = OPP[ls], op = phys(o, rtl);
    if (sp[op] > sp[side]) { ls = o; side = op; }
  }
  let ch = sp[side], mw = !vt && ch > 0 ? mn(iw, ch) : iw, mh = vt && ch > 0 ? mn(ih, ch) : ih,
    ew = mn(fw, mw), eh = mn(fh, mh),
    rx = vt ? (al === 'center' ? a.left + (a.width - ew) * 0.5 : (al === 'start') !== rtl ? a.left : a.right - ew) : side === 'right' ? a.right + off : a.left - off - ew,
    ry = vt ? (side === 'bottom' ? a.bottom + off : a.top - off - eh) : al === 'start' ? a.top : al === 'end' ? a.bottom - eh : a.top + (a.height - eh) * 0.5,
    x = clp(rx, sh ? x0 : s.left, (sh ? x1 : s.right) - ew),
    y = clp(ry, sh ? y0 : s.top, (sh ? y1 : s.bottom) - eh),
    cx = a.left + a.width * 0.5, cy = a.top + a.height * 0.5,
    ox = vt ? clp(cx - x, 0, ew) : side === 'right' ? 0 : ew,
    oy = vt ? (side === 'bottom' ? 0 : eh) : clp(cy - y, 0, eh),
    ap = (c: number, st: number, n: number, r: number): number => { let z = mx(0, r), p = mn(8, mx(0, (n - z) * 0.5)); return rh(clp(c - st - z * 0.5, p, n - z - p)); };
  return {
    x: rh(x), y: rh(y), placement: al === 'center' ? ls : `${ls}-${al}`, side,
    maxWidth: mx(0, fl(mw)), maxHeight: mx(0, fl(mh)),
    transformOrigin: `${rh(ox)}px ${rh(oy)}px`,
    arrowX: ar && vt ? ap(cx, x, ew, ar.width) : null,
    arrowY: ar && !vt ? ap(cy, y, eh, ar.height) : null,
  };
}

/** Positions a Top-Layer `popover="manual"` surface against `anchor` and keeps it live until `signal` aborts. */
export function attachFloating(a: HTMLElement, f: HTMLElement, o: FloatingOptions): { update(): void } {
  let { signal: sig, arrow: ar } = o;
  if (sig.aborted) return { update: () => {} };
  let d = f.ownerDocument, w = d.defaultView, s = f.style, ds = f.dataset, raf: number | null = null,
    set = (k: 'left' | 'top' | 'maxInlineSize' | 'maxBlockSize' | 'inlineSize', v: number): void => { let t = v + 'px'; if (s[k] !== t) s[k] = t; },
    update = (): void => {
      if (sig.aborted || !a.isConnected || !f.isConnected) return;
      let sr = o.safeRect ? o.safeRect() : resolveSafeWorkRect(a),
        rc = a.getBoundingClientRect(), dr = w?.getComputedStyle?.(a).direction,
        rtl = dr === 'rtl' || (dr !== 'ltr' && a.closest('[dir]')?.getAttribute('dir') === 'rtl');
      if (o.matchWidth) set('inlineSize', rh(mn(rc.width, mx(0, sr.width - (sr.width >= 16 ? 16 : 0)))));
      let as = ar ? ms(ar) : undefined,
        slv = (floatingSize: { readonly width: number; readonly height: number }) => computeFloatingPosition({ ...o, anchorRect: rc, floatingSize, safeRect: sr, rtl, ...(as ? { arrowSize: as } : {}) }),
        pw = pPx(s.maxInlineSize), ph = pPx(s.maxBlockSize), sz = ms(f), p = slv(sz),
        sv: [Element, number, number][] = [];
      if (pw < INF || ph < INF) {
        let pb = slv({ width: INF, height: INF }), fp = pb.side !== p.side, vt = isV(p.side),
          nw = pw < INF && (mx(p.maxWidth, pb.maxWidth) > pw || (!vt && fp)),
          nh = ph < INF && sz.height >= ph - 1 && (mx(p.maxHeight, pb.maxHeight) > ph || (vt && fp));
        if (nw || nh) {
          for (let e of [f, ...f.querySelectorAll('*')]) if (e.scrollTop || e.scrollLeft) sv.push([e, e.scrollTop, e.scrollLeft]);
          if (nw) s.maxInlineSize = '';
          if (nh) s.maxBlockSize = '';
          p = slv(ms(f));
        }
      }
      set('left', p.x); set('top', p.y); set('maxInlineSize', p.maxWidth); set('maxBlockSize', p.maxHeight);
      if (s.getPropertyValue(TO) !== p.transformOrigin) s.setProperty(TO, p.transformOrigin);
      if (ds.placement !== p.placement) ds.placement = p.placement;
      if (ds.side !== p.side) ds.side = p.side;
      for (let [e, t, l] of sv) { if (e.scrollTop !== t) e.scrollTop = t; if (e.scrollLeft !== l) e.scrollLeft = l; }
      if (ar) {
        let st = ar.style;
        st.position = 'absolute';
        st.left = p.arrowX !== null ? p.arrowX + 'px' : '';
        st.top = p.arrowY !== null ? p.arrowY + 'px' : '';
        ar.dataset.side = p.side;
      }
    },
    sch = (): void => {
      if (sig.aborted || raf !== null) return;
      if (w?.requestAnimationFrame) raf = w.requestAnimationFrame(() => { raf = null; update(); });
      else update();
    },
    ro = typeof ResizeObserver === 'function' ? new ResizeObserver(sch) : null;
  s.position = 'fixed'; s.inset = 'auto'; s.margin = '0';
  if (ro) { ro.observe(a); ro.observe(f); let sh = a.closest(SEL); if (sh) ro.observe(sh); }
  if (w) {
    let po = { passive: !0, signal: sig }, vv = w.visualViewport;
    on(w, 'scroll', (e) => { let t = e.target, n = t as Node | null; if (t === d || t === w || (n?.nodeType && n !== a && !f.contains(n) && n.contains(a))) sch(); }, { capture: !0, ...po });
    on(w, 'resize', sch, po); on(vv, 'resize', sch, po); on(vv, 'scroll', sch, po);
  }
  on(sig, 'abort', () => { if (raf !== null) w?.cancelAnimationFrame?.(raf); raf = null; ro?.disconnect(); ro = null; }, { once: !0 });
  update();
  return { update };
}
