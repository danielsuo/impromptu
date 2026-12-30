/**
 * Top-Layer `popover="manual"` anchor positioning engine (`clients/web/SPEC.md` §6.4).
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
  mx = Math.max, mn = Math.min,
  mkR = (x: number, y: number, r: number, s: number): DOMRectReadOnly => {
    let e = mx(0, r), t = mx(0, s);
    if (typeof DOMRectReadOnly === 'function') return new DOMRectReadOnly(x, y, e, t);
    let n = { x, y, width: e, height: t, top: y, right: x + e, bottom: y + t, left: x };
    return { ...n, toJSON: () => ({ ...n }) };
  },
  clp = (n: number, e: number, t: number): number => t <= e ? e : mn(t, mx(e, n)),
  rh = (e: number): number => Math.round(e * 2) / 2 || 0,
  phys = (e: LS, t: boolean): PhysicalSide => e === 'start' ? (t ? 'right' : 'left') : e === 'end' ? (t ? 'left' : 'right') : e,
  isR = (e: unknown): e is DOMRectReadOnly => !!e && typeof e === 'object' && ['left', 'top', 'width', 'height'].every((t) => typeof (e as Record<string, unknown>)[t] === 'number'),
  pPx = (e: string): number => { if (!e) return Infinity; let t = e.endsWith('px') ? parseFloat(e) : -1; return Number.isFinite(t) ? t : -1; },
  ms = (e: HTMLElement): { width: number; height: number } => {
    let t = e.offsetWidth, n = e.offsetHeight;
    if (t > 0 || n > 0) return { width: t, height: n };
    let r = e.getBoundingClientRect();
    return { width: r.width, height: r.height };
  };

/**
 * Resolves the active `safeWorkRect` from an enclosing `[data-safe-work-rect]` host or `visualViewport`
 * minus `--imp-reserve-{top,bottom,start,end}`, `--imp-inset-{top,right,bottom,left}`, and `--imp-inset-kb`.
 */
export function resolveSafeWorkRect(ctx?: Element | null): DOMRectReadOnly {
  let n = ctx?.ownerDocument ?? (typeof document !== 'undefined' ? document : null),
    e = n?.defaultView ?? (typeof window !== 'undefined' ? window : null);
  if (!n || !e) return mkR(0, 0, 0, 0);
  let s = (ctx?.closest?.('[data-safe-work-rect]') ?? n.querySelector('[data-safe-work-rect]')) as Host | null, t = s?.safeWorkRect;
  if (isR(t)) return t;
  if (t && typeof t === 'object' && isR(t.value)) return t.value;
  let r = e.visualViewport, a = r?.offsetLeft ?? 0, o = r?.offsetTop ?? 0,
    b = a + (r?.width ?? e.innerWidth), i = o + (r?.height ?? e.innerHeight),
    c = e.getComputedStyle(s ?? n.documentElement), l = c.direction === 'rtl',
    px = (t: string): number => { let e = parseFloat(c.getPropertyValue('--imp-' + t)); return Number.isFinite(e) && e > 0 ? e : 0; },
    d = px('reserve-start'), u = px('reserve-end'),
    f = mx(0, px('inset-kb') - mx(0, e.innerHeight - i)),
    p = a + mx(l ? u : d, px('inset-left')), m = o + mx(px('reserve-top'), px('inset-top'));
  return mkR(p, m, b - mx(l ? d : u, px('inset-right')) - p, i - mx(px('reserve-bottom'), px('inset-bottom')) - f - m);
}

/** Pure deterministic Top-Layer placement solver (flip, shift, clamp, arrow, `--imp-transform-origin`). */
export function computeFloatingPosition(i: ComputeFloatingInput): FloatingPosition {
  let { anchorRect: e, safeRect: n, arrowSize: d, floatingSize: x } = i,
    s = i.offset ?? 6, u = i.shift ?? !0, f = i.rtl ?? !1, p = mx(0, i.padding ?? 8),
    z = n.width >= p * 2 ? p : 0, q = n.height >= p * 2 ? p : 0,
    g = n.left + z, v = n.right - z, h = n.top + q, k = n.bottom - q,
    j = mx(0, v - g), ee = mx(0, k - h),
    [l, c = 'center'] = (i.placement ?? 'bottom-start').split('-') as [LS, Al?],
    m: Record<PhysicalSide, number> = { top: e.top - s - h, bottom: k - e.bottom - s, left: e.left - s - g, right: v - e.right - s },
    t = phys(l, f), r = t === 'top' || t === 'bottom', et = mx(0, x.width), en = mx(0, x.height);
  if ((i.flip ?? !0) && (r ? en : et) > m[t]) {
    let e = OPP[l], n = phys(e, f);
    if (m[n] > m[t]) { l = e; t = n; }
  }
  let b = m[t], er = !r && b > 0 ? mn(j, b) : j, es = r && b > 0 ? mn(ee, b) : ee,
    a = mn(et, er), o = mn(en, es),
    ei = r ? (c === 'center' ? e.left + (e.width - a) * 0.5 : (c === 'start') !== f ? e.left : e.right - a) : t === 'right' ? e.right + s : e.left - s - a,
    ec = r ? (t === 'bottom' ? e.bottom + s : e.top - s - o) : c === 'start' ? e.top : c === 'end' ? e.bottom - o : e.top + (e.height - o) * 0.5,
    w = clp(ei, u ? g : n.left, (u ? v : n.right) - a),
    y = clp(ec, u ? h : n.top, (u ? k : n.bottom) - o),
    ea = e.left + e.width * 0.5, eo = e.top + e.height * 0.5,
    el = r ? clp(ea - w, 0, a) : t === 'right' ? 0 : a,
    ed = r ? (t === 'bottom' ? 0 : o) : clp(eo - y, 0, o),
    ap = (r: number, s: number, n: number, a: number): number => { let e = mx(0, a), t = mn(8, mx(0, (n - e) * 0.5)); return rh(clp(r - s - e * 0.5, t, n - e - t)); };
  return {
    x: rh(w), y: rh(y), placement: c === 'center' ? l : `${l}-${c}`, side: t,
    maxWidth: mx(0, Math.floor(er)), maxHeight: mx(0, Math.floor(es)),
    transformOrigin: `${rh(el)}px ${rh(ed)}px`,
    arrowX: d && r ? ap(ea, w, a, d.width) : null,
    arrowY: d && !r ? ap(eo, y, o, d.height) : null,
  };
}

/** Positions a Top-Layer `popover="manual"` surface against `anchor` and keeps it live until `signal` aborts. */
export function attachFloating(a: HTMLElement, f: HTMLElement, o: FloatingOptions): { update(): void } {
  let { signal: s, arrow: i } = o;
  if (s.aborted) return { update: () => {} };
  let l = f.ownerDocument, n = l.defaultView, t = f.style, c = f.dataset, e: number | null = null,
    set = (n: 'left' | 'top' | 'maxInlineSize' | 'maxBlockSize' | 'inlineSize', r: number): void => { let e = r + 'px'; if (t[n] !== e) t[n] = e; },
    update = (): void => {
      if (s.aborted || !a.isConnected || !f.isConnected) return;
      let l = o.safeRect ? o.safeRect() : resolveSafeWorkRect(a),
        p = a.getBoundingClientRect(), m = n?.getComputedStyle?.(a).direction,
        rtl = m === 'rtl' || (m !== 'ltr' && a.closest('[dir]')?.getAttribute('dir') === 'rtl');
      if (o.matchWidth) set('inlineSize', rh(mn(p.width, mx(0, l.width - (l.width >= 16 ? 16 : 0)))));
      let b = i ? ms(i) : undefined,
        d = (floatingSize: { readonly width: number; readonly height: number }) => computeFloatingPosition({ ...o, anchorRect: p, floatingSize, safeRect: l, rtl, ...(b ? { arrowSize: b } : {}) }),
        u = pPx(t.maxInlineSize), r = pPx(t.maxBlockSize), g = ms(f), e = d(g),
        v: [Element, number, number][] = [];
      if (u < Infinity || r < Infinity) {
        let n = d({ width: Infinity, height: Infinity }), s = n.side !== e.side, a = e.side === 'top' || e.side === 'bottom',
          o = u < Infinity && (mx(e.maxWidth, n.maxWidth) > u || (!a && s)),
          i = r < Infinity && g.height >= r - 1 && (mx(e.maxHeight, n.maxHeight) > r || (a && s));
        if (o || i) {
          for (let e of [f, ...f.querySelectorAll('*')]) if (e.scrollTop || e.scrollLeft) v.push([e, e.scrollTop, e.scrollLeft]);
          if (o) t.maxInlineSize = '';
          if (i) t.maxBlockSize = '';
          e = d(ms(f));
        }
      }
      set('left', e.x); set('top', e.y); set('maxInlineSize', e.maxWidth); set('maxBlockSize', e.maxHeight);
      if (t.getPropertyValue('--imp-transform-origin') !== e.transformOrigin) t.setProperty('--imp-transform-origin', e.transformOrigin);
      if (c.placement !== e.placement) c.placement = e.placement;
      if (c.side !== e.side) c.side = e.side;
      for (let [e, t, n] of v) { if (e.scrollTop !== t) e.scrollTop = t; if (e.scrollLeft !== n) e.scrollLeft = n; }
      if (i) {
        let t = i.style;
        t.position = 'absolute';
        t.left = e.arrowX !== null ? e.arrowX + 'px' : '';
        t.top = e.arrowY !== null ? e.arrowY + 'px' : '';
        i.dataset.side = e.side;
      }
    },
    sch = (): void => {
      if (s.aborted || e !== null) return;
      if (n?.requestAnimationFrame) e = n.requestAnimationFrame(() => { e = null; update(); });
      else update();
    },
    r = typeof ResizeObserver === 'function' ? new ResizeObserver(sch) : null;
  t.position = 'fixed'; t.inset = 'auto'; t.margin = '0';
  if (r) { r.observe(a); r.observe(f); let e = a.closest('[data-safe-work-rect]'); if (e) r.observe(e); }
  if (n) {
    let e = { passive: !0, signal: s }, t = n.visualViewport;
    n.addEventListener('scroll', (r) => { let t = r.target, e = t as Node | null; if (t === l || t === n || (e?.nodeType && e !== a && !f.contains(e) && e.contains(a))) sch(); }, { capture: !0, ...e });
    n.addEventListener('resize', sch, e); t?.addEventListener('resize', sch, e); t?.addEventListener('scroll', sch, e);
  }
  s.addEventListener('abort', () => { if (e !== null) n?.cancelAnimationFrame?.(e); e = null; r?.disconnect(); r = null; }, { once: !0 });
  update();
  return { update };
}
