/**
 * Frequency-tiered motion grammar, C1-continuous interruptible springs, 4-state `presence()`
 * show/hide lifecycle, compositor-only FLIP `glide()`, and coarse-pointer `hapticTick()`
 * (`ui/SPEC.md` §2.5, §3.4). Domain-free, zero dependencies.
 */

/** Structural readonly signal contract (`1:1` with `ui/core/reactive.ts` `ReadonlySignal<T>`). */
export interface ReadonlySignal<T> {
  readonly value: T;
  peek(): T;
}

/** Directly subscribable boolean signal (works without passing `opts.effect`). */
export interface SubscribableSignal<T> extends ReadonlySignal<T> {
  subscribe(listener: (value: T) => void): (() => void) | void;
}

/** Reactive effect runner (`1:1` with `ui/core/reactive.ts` `effect(fn, { signal })`). */
export type PresenceEffect = (
  fn: () => void,
  opts?: { readonly signal?: AbortSignal },
) => (() => void) | void;

/** Input accepted by `presence()`: subscribable signal, or `ReadonlySignal<boolean>` / getter paired with `opts.effect`. */
export type PresenceOpenInput = SubscribableSignal<boolean> | ReadonlySignal<boolean> | (() => boolean);

/** Frequency-tiered durations (`ui/SPEC.md` §2.1, §2.5): instant | control | exit | spatial. */
export type MotionTier = 'instant' | 'fast' | 'normal' | 'exit' | 'spatial';

export const MOTION_DURATION_MS: Readonly<Record<MotionTier, number>> = Object.freeze({
  instant: 0, fast: 110, normal: 150, exit: 100, spatial: 230,
});

export const MOTION_EASING = Object.freeze({
  standard: 'cubic-bezier(0.2, 0, 0, 1)',
  exit: 'cubic-bezier(0.3, 0, 0.8, 0.15)',
});

/** Delayed spinner/skeleton threshold (120ms) and warm tooltip handoff window (300ms) (`§2.5`). */
export const LOADING_DELAY_MS = 120;
export const WARM_HANDOFF_MS = 300;

/** `'snappy'` (ζ=1.0, 160ms) | `'spatial'` (ζ=1.0, 230ms) | `'bouncy'` (ζ=0.80, 280ms, <=1.6% overshoot). */
export type SpringPreset = 'snappy' | 'spatial' | 'bouncy';

/** GPU-compositor keyframe binding for `spring()` (runs on the compositor thread at native 60/90/120Hz with 0 main-thread rAF wakeups). */
export interface SpringCompositorEffect {
  readonly element: HTMLElement;
  readonly transform?: (value: number) => string;
  readonly opacity?: (value: number) => number;
}

export interface SpringOptions {
  readonly preset?: SpringPreset;
  readonly onUpdate?: (value: number) => void;
  /** Optional element scope for local `--imp-motion-scale` / `[data-motion]` resolution. */
  readonly root?: Element | null;
  /** Optional compositor-thread WAAPI bindings (`transform` / `opacity`) sampled from the exact closed-form curve. */
  readonly effects?: readonly SpringCompositorEffect[] | (() => readonly SpringCompositorEffect[]);
  readonly signal?: AbortSignal;
}

export interface SpringController {
  readonly value: ReadonlySignal<number>;
  /** Current velocity in units/ms (e.g. px/ms). */
  readonly velocity: () => number;
  /** C1-continuous mid-flight retarget preserving instantaneous position and velocity (0 snap). */
  retarget(next: number, opts?: { readonly velocity?: number }): Promise<void>;
  set(immediate: number): void;
  stop(): void;
}

/** Single 4-state show/hide primitive: `'closed' -> 'entering' -> 'open' -> 'exiting' -> 'closed'`. */
export type PresenceState = 'closed' | 'entering' | 'open' | 'exiting';

export interface PresenceOptions {
  /** `true`: keep element in place with `hidden` + `inert`; `false` (default): `el.remove()` on exit. */
  readonly keepAlive?: boolean;
  /** Inserts `el` before `'entering'` when `keepAlive` is `false`. */
  readonly mount?: (el: HTMLElement) => void;
  /** Safety ceiling (ms) if animations stall; default `320`. */
  readonly maxExitMs?: number;
  readonly onExited?: () => void;
  /** Reactive effect runner for `signal`/`computed`/getter sources (respects `batch()` atomicity). */
  readonly effect?: PresenceEffect;
  readonly signal?: AbortSignal;
}

export interface GlideOptions {
  readonly preset?: SpringPreset;
  readonly signal?: AbortSignal;
}

interface GR { r: DOMRectReadOnly; sx: number; sy: number; a: Animation | null; off: (() => void) | null }

// 99% critically-damped settle at omega * T = 6.64; underdamped zeta=0.80 yields 1.52% (<=1.6%) overshoot.
const M = Math, mx = M.max, mn = M.min, abs = M.abs, rd = M.round, ex = M.exp, F = Number.isFinite,
  N = null, MS = '--imp-motion-scale', DM = 'data-motion', NO = 'none',
  isF = (v: unknown): v is (...a: never[]) => unknown => typeof v === 'function',
  onAb = (s: AbortSignal | undefined, f: () => void): void => { s?.addEventListener('abort', f, { once: !0 }); },
  SP: Record<SpringPreset, readonly [number, number, number]> = {
    snappy: [1, 6.64 / 160, 160], spatial: [1, 6.64 / 230, 230], bouncy: [0.8, 6.64 / (0.8 * 280), 280],
  },
  HAP: Record<'selection' | 'threshold' | 'confirm', number | number[]> = { selection: 6, threshold: 10, confirm: [8, 24, 12] },
  now = (): number => typeof performance !== 'undefined' ? performance.now() : Date.now(),
  rSc = (el: Element | null, w: Window): number | null => {
    if (!el) return N;
    let s = ((el instanceof HTMLElement && el.style.getPropertyValue(MS)) || w.getComputedStyle(el).getPropertyValue(MS)).trim(),
      n = s ? Number(s) : NaN;
    return F(n) ? mn(10, mx(0, n)) : N;
  },
  raf = (cb: (t: number) => void): (() => void) => {
    if (typeof requestAnimationFrame === 'function') { let i = requestAnimationFrame(cb); return () => cancelAnimationFrame(i); }
    let i = setTimeout(() => cb(now()), 16); return () => clearTimeout(i);
  },
  cell = <T>(v: T) => {
    let ss = new Set<(v: T) => void>();
    return {
      s: { get value() { return v; }, peek: () => v, subscribe: (f: (x: T) => void) => (ss.add(f), () => { ss.delete(f); }) },
      w(n: T) { if (!Object.is(v, n)) { v = n; for (let f of ss) f(n); } },
    };
  },
  evS = (x0: number, v0: number, dt: number, z: number, w: number): [number, number] => {
    if (dt <= 0) return [x0, v0];
    let zw = z * w * dt;
    if (zw > 50) return [0, 0];
    if (z >= 1) { let e = ex(-w * dt), c = v0 + w * x0; return [(x0 + c * dt) * e, (v0 - w * c * dt) * e]; }
    let r = M.sqrt(1 - z * z), wd = w * r, e = ex(-zw), co = M.cos(wd * dt), si = M.sin(wd * dt);
    return [e * (x0 * co + ((v0 + z * w * x0) / wd) * si), e * (v0 * co - ((z * v0 + w * x0) / r) * si)];
  },
  ec = new Map<SpringPreset, string>(),
  ease = (p: SpringPreset): string => {
    let c = ec.get(p);
    if (!c) {
      let [z, w, d] = SP[p], pts: number[] = [];
      for (let i = 0; i <= 32; i++) pts.push(rd((i === 32 ? 1 : 1 + evS(-1, 0, (i / 32) * d, z, w)[0]) * 1e4) / 1e4);
      ec.set(p, c = `linear(${pts.join(',')})`);
    }
    return c;
  },
  canR = (el: HTMLElement): boolean => el.isConnected && (!isF(el.getClientRects) || el.getClientRects().length > 0),
  fAn = (el: HTMLElement): Animation[] => isF(el.getAnimations) ? el.getAnimations().filter((a) => {
    if (a.playState === 'finished' || a.playState === 'idle') return !1;
    let t = a.effect?.getComputedTiming(), e = t ? Number(t.endTime) : 0;
    return !t || (F(e) && e > Number(a.currentTime ?? 0));
  }) : [],
  hasTr = (el: HTMLElement): boolean => {
    let cs = el.ownerDocument.defaultView?.getComputedStyle(el);
    if (!cs || cs.transitionProperty === NO) return !1;
    let ms = (r: string) => { let s = r.trim(); return (parseFloat(s) || 0) * (s.endsWith('ms') ? 1 : s.endsWith('s') ? 1e3 : 0); },
      ds = cs.transitionDuration.split(',').map(ms), ls = cs.transitionDelay.split(',').map(ms);
    return ds.some((d, i) => d > 0 && d + (ls[i % ls.length] ?? 0) > 0);
  },
  gl = new WeakMap<HTMLElement, GR>(),
  fmtG = (dx: number, dy: number, sx: number, sy: number): string => {
    let x = rd(dx * 100) / 100, y = rd(dy * 100) / 100, u = rd(sx * 1e4) / 1e4, v = rd(sy * 1e4) / 1e4;
    return !x && !y && u === 1 && v === 1 ? NO : `translate3d(${x}px, ${y}px, 0) scale(${u}, ${v})`;
  };

let hd = 0;

/** Returns `true` during initial shell hydration / tab restoration (`presence()` suppresses enter circus). */
export const isHydrating = (): boolean => hd > 0;

/** Runs `fn` with boot-hydration enter suppression active; restores even if `fn` throws. */
export function withHydrating<T>(fn: () => T): T {
  hd++; try { return fn(); } finally { hd--; }
}

export function getMotionScale(r?: Element | null): number {
  let d = r?.ownerDocument ?? (typeof document !== 'undefined' ? document : N),
    de = d?.documentElement ?? N,
    dm = (r?.closest?.(`[${DM}]`) ?? r ?? de)?.getAttribute?.(DM) || de?.getAttribute?.(DM);
  if (dm === 'reduce' || dm === 'reduced') return 0;
  let w = d?.defaultView ?? (typeof window !== 'undefined' ? window : N);
  if (!w) return 1;
  if (dm !== 'full' && w.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return 0;
  return (r && r !== de ? rSc(r, w) : N) ?? rSc(de, w) ?? 1;
}

export const isReducedMotion = (r?: Element | null): boolean => getMotionScale(r) === 0;
export const tierDurationMs = (t: MotionTier, r?: Element | null): number => rd(MOTION_DURATION_MS[t] * getMotionScale(r));

export function spring(init: number, o?: SpringOptions): SpringController {
  let [z, w0, pd] = SP[o?.preset ?? 'spatial'], { onUpdate: up, root: rt, effects: fxO, signal: sig } = o ?? {},
    c = cell(init), cur = init, ap = init, vel = 0, tg = init,
    x0 = 0, v0 = 0, t0 = 0, om = w0, pE = 0.01, vE = 0.001,
    run = !1, wD = 0, wT = 0, wR: readonly [HTMLElement, Animation][] = [],
    fr: (() => void) | null = N, dn: (() => void) | null = N,
    kill = () => {
      fr?.(); fr = N; wT++; wD = 0;
      for (let [e, a] of wR) { try { a.cancel(); } catch {} e.style.willChange = ''; }
      wR = [];
    },
    stAt = (t = now()) => {
      let ct = wD ? wR[0]?.[1].currentTime : N,
        raw = typeof ct === 'number' && F(ct) ? ct : mx(0, t - t0);
      return evS(x0, v0, wD ? mn(wD, mx(0, raw)) : raw, z, om);
    },
    put = (v: number, nv: number) => { cur = v; vel = nv; c.w(v); if (!Object.is(ap, v)) { ap = v; up?.(v); } },
    stl = (v?: number) => { let r = dn; dn = N; kill(); run = !1; v !== undefined ? put(v, 0) : (vel = 0); r?.(); },
    tick = (t: number) => {
      fr = N;
      if (!run || wD || sig?.aborted) { if (!wD) stl(); return; }
      let [sx, sv] = evS(x0, v0, mx(0, t - t0), z, om);
      if (abs(sx) <= pE && abs(sv) <= vE) return stl(tg);
      put(tg + sx, sv);
      if (run && !wD && !fr) fr = raf(tick);
    },
    stop = () => stl(run ? tg + stAt()[0] : undefined),
    set = (n: number) => { if (F(n)) { tg = n; x0 = v0 = 0; stl(n); } },
    rv = () => wD && run ? tg + stAt()[0] : c.s.peek();

  if (sig) sig.aborted ? stop() : onAb(sig, stop);
  return {
    value: { get value() { return rv(); }, peek: rv },
    velocity: () => run ? stAt()[1] : vel,
    set, stop,
    retarget(n, ro) {
      if (sig?.aborted || !F(n)) return Promise.resolve();
      let sc = getMotionScale(rt);
      if (!sc) { set(n); return Promise.resolve(); }
      let t = now();
      if (run) { let [sx, sv2] = stAt(t); cur = tg + sx; vel = sv2; c.w(cur); }
      let sv = ro?.velocity !== undefined && F(ro.velocity) ? ro.velocity : vel,
        dx = cur - n, w = w0 / sc, sp = mx(abs(dx), abs(sv) / mx(1e-4, w)),
        pe = mn(0.01, mx(1e-5, sp * 1e-3)), ve = mn(0.001, pe * 0.1);
      tg = n; vel = sv;
      if (abs(dx) <= pe && abs(sv) <= ve) { stl(n); return Promise.resolve(); }
      let pr = dn; dn = N; kill();
      x0 = dx; v0 = sv; t0 = t; om = w; pE = pe; vE = ve; run = !0; pr?.();
      let fxs = (isF(fxO) ? fxO() : fxO)?.filter((f) => (f.transform || f.opacity) && f.element?.isConnected && isF(f.element.animate));
      if (fxs?.length) {
        let vp = mx(0.002, mn(0.25, sp * 0.003)), vv = vp * 0.02,
          cap = mx(24, rd(pd * 1.5 * sc)), dt = mx(4, rd(8 * mn(sc, 2))), dur = mn(cap, mx(16, dt));
        for (let ms = cap; ms >= dt; ms -= dt) {
          let [sx, sv2] = evS(dx, sv, ms, z, w);
          if (abs(sx) > vp || abs(sv2) > vv) { dur = mn(cap, mx(16, ms + dt)); break; }
        }
        let k = mx(12, mn(36, M.ceil(dur / 8))),
          xs = Array.from({ length: k + 1 }, (_, i) => !i ? n + dx : i === k ? n : n + evS(dx, sv, (i / k) * dur, z, w)[0]),
          rs: [HTMLElement, Animation][] = fxs.map((f) => {
            let e = f.element, tf = f.transform, op = f.opacity;
            e.style.willChange = tf && op ? 'transform, opacity' : tf ? 'transform' : 'opacity';
            return [e, e.animate(xs.map((v) => ({ ...(tf && { transform: tf(v) }), ...(op && { opacity: mx(0, mn(1, op(v))) }) })), { duration: dur, easing: 'linear', fill: 'forwards' })];
          }),
          tk = ++wT;
        wD = dur; wR = rs; t0 = now();
        return new Promise<void>((res) => { dn = res; let end = () => { if (wT === tk) stl(tg); }; void rs[0]![1].finished.then(end, end); });
      }
      return new Promise<void>((res) => { dn = res; fr ??= raf(tick); });
    },
  };
}

/** Compact 4-state show/hide primitive (`closed -> entering -> open -> exiting -> closed`). */
export function presence(el: HTMLElement, open: SubscribableSignal<boolean>, opts?: PresenceOptions): ReadonlySignal<PresenceState>;
export function presence(el: HTMLElement, open: ReadonlySignal<boolean> | (() => boolean), opts: PresenceOptions & { readonly effect: PresenceEffect }): ReadonlySignal<PresenceState>;
export function presence(el: HTMLElement, open: PresenceOpenInput, o?: PresenceOptions): ReadonlySignal<PresenceState> {
  let keep = o?.keepAlive ?? !1, cap = mx(0, o?.maxExitMs ?? 320), sig = o?.signal, st = cell<PresenceState>('closed'),
    ep = 0, fr: (() => void) | null = N, tm: ReturnType<typeof setTimeout> | null = N, pe: string | null = N,
    cxl = () => { ep++; fr?.(); fr = N; if (tm !== N) { clearTimeout(tm); tm = N; } },
    put = (s: PresenceState) => { el.dataset.state = s; st.w(s); },
    rPe = () => { if (pe !== N) { el.style.pointerEvents = pe; pe = N; } },
    cls = (n: boolean) => { put('closed'); if (keep) el.hidden = el.inert = !0; else { if (el.isConnected) el.remove(); rPe(); } if (n) o?.onExited?.(); },
    wait = (as: readonly Animation[], sc: number, fn: () => void) => {
      let t = ep, dn = () => { if (t === ep) { cxl(); fn(); } };
      tm = setTimeout(dn, rd(cap * mx(1, sc)));
      void Promise.allSettled(as.map((a) => a.finished)).then(dn);
    },
    ap = (on: boolean, init: boolean) => {
      let pr = st.s.peek(); cxl();
      if (on) {
        if (!el.isConnected) o?.mount?.(el);
        el.hidden = el.inert = !1; rPe();
        if (init || hd > 0 || pr === 'exiting' || pr === 'open' || isReducedMotion(el) || !canR(el)) return put('open');
        void el.offsetWidth; put('entering');
        let t = ep, as = fAn(el);
        if (as.length) wait(as, getMotionScale(el), () => put('open'));
        else if (hasTr(el)) fr = raf(() => { fr = N; if (t === ep) put('open'); });
        else put('open');
        return;
      }
      if (init || pr === 'closed') return cls(!1);
      pe ??= el.style.pointerEvents; el.style.pointerEvents = NO; el.inert = !0;
      let ae = el.ownerDocument.activeElement;
      if (ae instanceof HTMLElement && (ae === el || el.contains(ae))) ae.blur();
      put('exiting');
      let sc = getMotionScale(el), as = sc > 0 && canR(el) ? fAn(el) : [];
      as.length ? wait(as, sc, () => cls(!0)) : cls(!0);
    },
    rdO = () => !!(isF(open) ? open() : open.value);

  if (!o?.effect && !(open && typeof open === 'object' && isF((open as Partial<SubscribableSignal<boolean>>).subscribe))) {
    throw new TypeError('presence(): open must implement subscribe() or pass opts.effect');
  }
  if (!sig?.aborted) {
    let rdy = !1, lst = !1,
      step = (v: boolean) => { if (!rdy) { rdy = !0; ap(lst = v, !0); } else if (v !== lst) ap(lst = v, !1); },
      off = o?.effect
        ? o.effect(() => step(rdO()), sig ? { signal: sig } : undefined)
        : (step(rdO()), (open as SubscribableSignal<boolean>).subscribe((r) => step(!!r)));
    onAb(sig, () => { cxl(); if (isF(off)) off(); });
  }
  return st.s;
}

/** Shared-element indicator glide (FLIP delta transform; compositor `translate3d` + `scale`). */
export function glide(el: HTMLElement, to: HTMLElement, o?: GlideOptions): void {
  let sig = o?.signal;
  if (sig?.aborted || !el.isConnected || !to.isConnected) return;
  let st = el.style, pr = gl.get(el), vw = el.ownerDocument.defaultView,
    sx = vw?.scrollX ?? 0, sy = vw?.scrollY ?? 0, vis = el.getBoundingClientRect(),
    act = pr?.a?.playState === 'running' || (st.transform !== '' && st.transform !== NO);
  if (pr?.a) { pr.a.cancel(); pr.a = N; }
  pr?.off?.(); st.transform = '';
  let b = el.getBoundingClientRect(), d = to.getBoundingClientRect();
  if (b.width <= 0 || b.height <= 0 || d.width <= 0 || d.height <= 0) { st.willChange = ''; return; }
  let atB = abs(b.left - d.left) < 0.5 && abs(b.top - d.top) < 0.5 && abs(b.width - d.width) < 0.5 && abs(b.height - d.height) < 0.5,
    mv = pr && !act && atB ? pr : N,
    fL = mv ? mv.r.left + mv.sx - sx : vis.left, fT = mv ? mv.r.top + mv.sy - sy : vis.top,
    fW = mv ? mv.r.width : vis.width, fH = mv ? mv.r.height : vis.height,
    tx = atB ? 0 : d.left - b.left, ty = atB ? 0 : d.top - b.top,
    tu = atB ? 1 : d.width / b.width, tv = atB ? 1 : d.height / b.height,
    fx = fL - b.left, fy = fT - b.top, fu = fW / b.width, fv = fH / b.height,
    tTf = fmtG(tx, ty, tu, tv), fTf = fmtG(fx, fy, fu, fv), tfV = tTf === NO ? '' : tTf,
    rec: GR = { r: d, sx, sy, a: N, off: N },
    end = () => { st.transformOrigin = tfV ? '0 0' : ''; st.transform = tfV; st.willChange = ''; },
    sc = getMotionScale(el);
  gl.set(el, rec);
  if (!sc || (abs(fx - tx) < 0.5 && abs(fy - ty) < 0.5 && abs(fu - tu) < 0.005 && abs(fv - tv) < 0.005) || !isF(el.animate)) return end();
  let k = o?.preset ?? 'spatial';
  st.transformOrigin = '0 0'; st.willChange = 'transform'; st.transform = tfV;
  let an = rec.a = el.animate([{ transform: fTf }, { transform: tTf }], { duration: rd(SP[k][2] * sc), easing: ease(k), fill: NO }),
    clr = () => rec.a === an && (rec.a = N, rec.off?.(), rec.off = N, st.willChange = '', !0);
  if (sig) { let fn = () => { if (clr()) an.cancel(); }; onAb(sig, fn); rec.off = () => sig.removeEventListener('abort', fn); }
  void an.finished.then(() => { if (clr()) { rec.r = d; end(); } }, clr);
}

/** Opt-in coarse-pointer tactile tick (no-op on desktop, unsupported UAs, or reduced motion). */
export function hapticTick(k: 'selection' | 'threshold' | 'confirm' = 'selection'): void {
  if (typeof window === 'undefined' || !isF(navigator?.vibrate) || isReducedMotion() || !window.matchMedia?.('(pointer: coarse)').matches) return;
  try { navigator.vibrate(HAP[k]); } catch {}
}
