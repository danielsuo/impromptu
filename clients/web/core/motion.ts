/**
 * Frequency-tiered motion grammar, C1-continuous interruptible springs, 4-state `presence()`
 * show/hide lifecycle, compositor-only FLIP `glide()`, and coarse-pointer `hapticTick()`
 * (`clients/web/SPEC.md` §2.5, §3.4). Domain-free, zero dependencies.
 */

/** Structural readonly signal contract (`1:1` with `clients/web/core/reactive.ts` `ReadonlySignal<T>`). */
export interface ReadonlySignal<T> {
  readonly value: T;
  peek(): T;
}

/** Directly subscribable boolean signal (works without passing `opts.effect`). */
export interface SubscribableSignal<T> extends ReadonlySignal<T> {
  subscribe(listener: (value: T) => void): (() => void) | void;
}

/** Reactive effect runner (`1:1` with `clients/web/core/reactive.ts` `effect(fn, { signal })`). */
export type PresenceEffect = (
  fn: () => void,
  opts?: { readonly signal?: AbortSignal },
) => (() => void) | void;

/** Input accepted by `presence()`: subscribable signal, or `ReadonlySignal<boolean>` / getter paired with `opts.effect`. */
export type PresenceOpenInput = SubscribableSignal<boolean> | ReadonlySignal<boolean> | (() => boolean);

/** Frequency-tiered durations (`clients/web/SPEC.md` §2.1, §2.5): instant | control | exit | spatial. */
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
  retarget(next: number, opts?: { readonly velocity?: number; readonly durationMs?: number }): Promise<void>;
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
const M = Math, mx = M.max, mn = M.min, abs = M.abs, rd = M.round, F = Number.isFinite,
  N = null, MS = '--imp-motion-scale', DM = 'data-motion', NO = 'none',
  cl = (v: number, a: number, b: number): number => mn(b, mx(a, v)),
  rq = (v: number, k = 1e4): number => rd(v * k) / k,
  nr = (a: number, b: number, e = .5): boolean => abs(a - b) < e,
  roSig = <T>(peek: () => T): ReadonlySignal<T> => ({ get value() { return peek(); }, peek }),
  isF = (v: unknown): v is (...a: never[]) => unknown => typeof v === 'function',
  onAb = (s: AbortSignal | undefined, f: () => void): void => { s?.addEventListener('abort', f, { once: !0 }); },
  SP: Record<SpringPreset, readonly [number, number]> = {
    snappy: [1, 160], spatial: [1, 230], bouncy: [0.8, 280],
  },
  HAP: Record<'selection' | 'threshold' | 'confirm', number | number[]> = { selection: 6, threshold: 10, confirm: [8, 24, 12] },
  now = (): number => globalThis.performance?.now() ?? Date.now(),
  isRed = (v: string | null | undefined): boolean => v === 'reduce' || v === 'reduced' || v === NO,
  pSc = (v: string | null | undefined): number | null => {
    let s = v?.trim() ?? '';
    return s && F(+s) ? cl(+s, 0, 10) : N;
  },
  rInl = (el: { style?: CSSStyleDeclaration | null } | Element | null | undefined): number | null => {
    let st = (el as { style?: CSSStyleDeclaration | null } | null)?.style;
    return st && isF(st.getPropertyValue) ? pSc(st.getPropertyValue(MS)) : N;
  },
  rSh = (d: Document | null | undefined): number | null => {
    let shs = d?.adoptedStyleSheets;
    if (!shs?.length) return N;
    for (let i = shs.length - 1; i >= 0; i--) {
      let sh = shs[i];
      if (!sh || sh.disabled) continue;
      let rs: CSSRuleList | undefined;
      try { rs = sh.cssRules; } catch { continue; }
      if (!rs?.length) continue;
      for (let j = rs.length - 1; j >= 0; j--) {
        let ru = rs[j] as { selectorText?: string; style?: CSSStyleDeclaration } | undefined;
        if (!ru?.selectorText || !/(?:^|,)\s*(?::root|html)\s*(?:,|$)/.test(ru.selectorText)) continue;
        let v = rInl(ru);
        if (v !== N) return v;
      }
    }
    return N;
  },
  rSc = (r: Element | null | undefined, de: Element | null, d: Document | null | undefined): number | null => {
    for (let cur: Element | null = r ?? N; cur && cur !== de;) {
      let v = rInl(cur);
      if (v !== N) return v;
      let next: Element | null = cur.parentElement ?? N;
      if (!next && isF(cur.getRootNode)) {
        let rn = cur.getRootNode() as { host?: Element | null } | null;
        if (rn && rn !== d && rn.host && rn.host !== cur) next = rn.host;
      }
      cur = next;
    }
    if (isRed(de?.getAttribute?.(DM))) return 0;
    return rInl(de) ?? rSh(d);
  },
  raf = (cb: (t: number) => void): (() => void) => {
    if (isF(globalThis.requestAnimationFrame)) { let i = requestAnimationFrame(cb); return () => cancelAnimationFrame(i); }
    let i = setTimeout(() => cb(now()), 16); return () => clearTimeout(i);
  },
  evS = (x0: number, v0: number, dt: number, z: number, w: number): [number, number] => {
    if (dt <= 0) return [x0, v0];
    let zw = z * w * dt;
    if (zw > 50) return [0, 0];
    if (z >= 1) { let e = M.exp(-w * dt), c = v0 + w * x0; return [(x0 + c * dt) * e, (v0 - w * c * dt) * e]; }
    let r = M.sqrt(1 - z * z), wd = w * r, e = M.exp(-zw), co = M.cos(wd * dt), si = M.sin(wd * dt);
    return [e * (x0 * co + ((v0 + z * w * x0) / wd) * si), e * (v0 * co - ((z * v0 + w * x0) / r) * si)];
  },
  ec: Partial<Record<SpringPreset, string>> = {},
  ease = (p: SpringPreset): string => {
    let c = ec[p];
    if (!c) {
      let [z, d] = SP[p], w = 6.64 / (z * d);
      ec[p] = c = `linear(${Array.from({ length: 33 }, (_, i) => i === 32 ? 1 : rq(1 + evS(-1, 0, i / 32 * d, z, w)[0]))})`;
    }
    return c;
  },
  canR = (el: HTMLElement): boolean => el.isConnected && (!isF(el.getClientRects) || el.getClientRects().length > 0),
  fAn = (el: HTMLElement): Animation[] => isF(el.getAnimations) ? el.getAnimations().filter((a) => {
    if (a.playState === 'finished' || a.playState === 'idle') return !1;
    let t = a.effect?.getComputedTiming(), e = Number(t?.endTime);
    return !t || (F(e) && e > Number(a.currentTime ?? 0));
  }) : [],
  hasTr = (el: HTMLElement): boolean => {
    let cs = el.ownerDocument.defaultView?.getComputedStyle(el);
    if (!cs || cs.transitionProperty === NO) return !1;
    let ms = (s: string) => (parseFloat(s = s.trim()) || 0) * (s.endsWith('ms') ? 1 : s.endsWith('s') ? 1e3 : 0),
      ds = cs.transitionDuration.split(',').map(ms), ls = cs.transitionDelay.split(',').map(ms);
    return ds.some((d, i) => d > 0 && d + (ls[i % ls.length] ?? 0) > 0);
  },
  gl = new WeakMap<HTMLElement, GR>(),
  fmtG = (dx: number, dy: number, sx: number, sy: number): string => {
    let x = rq(dx, 100), y = rq(dy, 100), u = rq(sx), v = rq(sy);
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
  let d = r?.ownerDocument ?? globalThis.document,
    de = d?.documentElement ?? N,
    dm = (r?.closest?.(`[${DM}]`) ?? r ?? de)?.getAttribute?.(DM) || de?.getAttribute?.(DM);
  if (isRed(dm)) return 0;
  let w = d?.defaultView ?? globalThis.window;
  if (!w) return 1;
  if (dm !== 'full' && w.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return 0;
  return rSc(r, de, d) ?? 1;
}

export const isReducedMotion = (r?: Element | null): boolean => !getMotionScale(r);
export const tierDurationMs = (t: MotionTier, r?: Element | null): number => rd(MOTION_DURATION_MS[t] * getMotionScale(r));

export function spring(init: number, o?: SpringOptions): SpringController {
  let [z, pd] = SP[o?.preset ?? 'spatial'], { onUpdate: up, root: rt, effects: fxO, signal: sig } = o ?? {},
    cur = init, ap = init, vel = 0, tg = init,
    x0 = 0, v0 = 0, t0 = 0, om = 0, pE = 0, vE = 0,
    run = !1, wD = 0, wT = 0, wR: readonly [HTMLElement, Animation][] = [], wX: number[] = [],
    fr: (() => void) | null = N, dn: (() => void) | null = N,
    kill = () => {
      fr?.(); fr = N; wT++; wD = 0; wX = [];
      for (let [e, a] of wR) { try { a.cancel(); } catch {} e.style.willChange = ''; }
      wR = [];
    },
    stAt = (t = now()): [number, number] => {
      let ct = wD ? wR[0]?.[1].currentTime : N,
        u = F(ct) ? ct as number : mx(0, t - t0),
        r = evS(x0, v0, u = wD ? cl(u, 0, wD) : u, z, om), m = wX.length - 1;
      if (m > 0) { let p = u / wD * m, i = mn(m - 1, p | 0); r[0] = wX[i]! + (wX[i + 1]! - wX[i]!) * (p - i) - tg; }
      return r;
    },
    put = (v: number, nv = 0) => { cur = v; vel = nv; if (!Object.is(ap, v)) up?.(ap = v); },
    stl = (v?: number) => { let r = dn; dn = N; kill(); run = !1; v !== undefined ? put(v) : (vel = 0); r?.(); },
    tick = (t: number) => {
      fr = N;
      if (!run || wD || sig?.aborted) { if (!wD) stl(); return; }
      let [sx, sv] = evS(x0, v0, mx(0, t - t0), z, om);
      if (abs(sx) <= pE && abs(sv) <= vE) return stl(tg);
      put(tg + sx, sv);
      if (run && !wD && !fr) fr = raf(tick);
    },
    stop = () => stl(run ? tg + stAt()[0] : undefined),
    set = (n: number) => { if (F(n)) { tg = n; x0 = v0 = 0; stl(n); } };

  if (sig) sig.aborted ? stop() : onAb(sig, stop);
  return {
    value: roSig(() => wD && run ? tg + stAt()[0] : cur),
    velocity: () => run ? stAt()[1] : vel,
    set, stop,
    retarget(n, ro) {
      if (sig?.aborted || !F(n)) return Promise.resolve();
      let sc = getMotionScale(rt);
      if (!sc) { set(n); return Promise.resolve(); }
      let t = now();
      if (run) { let s = stAt(t); cur = tg + s[0]; vel = s[1]; }
      let dm = ro?.durationMs, bd = F(dm) && dm! > 0 ? dm! : 0,
        sv = F(ro?.velocity) ? ro!.velocity! : vel,
        dx = cur - n, w = 6.64 / (z * (bd || pd) * sc), sp = mx(abs(dx), abs(sv) / mx(1e-4, w)),
        pe = cl(sp * 1e-3, 1e-5, .01), ve = pe * .1;
      tg = n; vel = sv;
      if (abs(dx) <= pe && abs(sv) <= ve) { stl(n); return Promise.resolve(); }
      let pr = dn; dn = N; kill();
      x0 = dx; v0 = sv; t0 = t; om = w; pE = pe; vE = ve; run = !0; pr?.();
      let fxs = (isF(fxO) ? fxO() : fxO)?.filter((f) => (f.transform || f.opacity) && f.element?.isConnected && isF(f.element.animate));
      if (fxs?.length) {
        let dur = bd ? mx(1, rd(bd * sc)) : 0;
        if (!dur) {
          let vp = cl(sp * .003, .002, .25), cap = mx(24, rd(pd * 1.5 * sc)), dt = mx(4, rd(8 * mn(sc, 2)));
          dur = 16;
          for (let ms = cap; ms >= dt; ms -= dt) {
            let [sx, sv2] = evS(dx, sv, ms, z, w);
            if (abs(sx) > vp || abs(sv2) > vp * .02) { dur = cl(ms + dt, 16, cap); break; }
          }
        }
        let k = cl(M.ceil(dur / 8), 12, 36),
          xs = Array.from({ length: k + 1 }, (_, i) => !i ? cur : i === k ? n : n + evS(dx, sv, i / k * dur, z, w)[0]),
          rs: [HTMLElement, Animation][] = fxs.map(({ element: e, transform: tf, opacity: op }) => {
            e.style.willChange = tf && op ? 'transform, opacity' : tf ? 'transform' : 'opacity';
            return [e, e.animate(xs.map((v) => ({ ...(tf && { transform: tf(v) }), ...(op && { opacity: cl(op(v), 0, 1) }) })), { duration: dur, easing: 'linear', fill: 'forwards' })];
          });
        wT++; wD = dur; wR = rs; wX = xs; t0 = now();
      }
      return new Promise<void>((res) => {
        dn = res;
        if (wD) { let tk = wT, end = () => { if (wT === tk) stl(tg); }; void wR[0]![1].finished.then(end, end); }
        else fr ??= raf(tick);
      });
    },
  };
}

/** Compact 4-state show/hide primitive (`closed -> entering -> open -> exiting -> closed`). */
export function presence(el: HTMLElement, open: SubscribableSignal<boolean>, opts?: PresenceOptions): ReadonlySignal<PresenceState>;
export function presence(el: HTMLElement, open: ReadonlySignal<boolean> | (() => boolean), opts: PresenceOptions & { readonly effect: PresenceEffect }): ReadonlySignal<PresenceState>;
export function presence(el: HTMLElement, open: PresenceOpenInput, o?: PresenceOptions): ReadonlySignal<PresenceState> {
  let keep = o?.keepAlive, cap = mx(0, o?.maxExitMs ?? 320), sig = o?.signal, st: PresenceState = 'closed',
    ep = 0, fr: (() => void) | null = N, tm: ReturnType<typeof setTimeout> | null = N, pe: string | null = N,
    cxl = () => { ep++; fr?.(); fr = N; if (tm !== N) { clearTimeout(tm); tm = N; } },
    put = (s: PresenceState) => { el.dataset.state = st = s; }, op = () => put('open'),
    rPe = () => { if (pe !== N) { el.style.pointerEvents = pe; pe = N; } },
    cls = (n: boolean) => { put('closed'); if (keep) el.hidden = el.inert = !0; else { if (el.isConnected) el.remove(); rPe(); } if (n) o?.onExited?.(); },
    wait = (as: readonly Animation[], sc: number, fn: () => void) => {
      let t = ep, dn = () => { if (t === ep) { cxl(); fn(); } };
      tm = setTimeout(dn, rd(cap * mx(1, sc)));
      void Promise.allSettled(as.map((a) => a.finished)).then(dn);
    },
    ap = (on: boolean, init: boolean) => {
      let pr = st; cxl();
      if (on) {
        if (!el.isConnected) o?.mount?.(el);
        el.hidden = el.inert = !1; rPe();
        let sc = init || hd || pr === 'exiting' || pr === 'open' || !canR(el) ? 0 : getMotionScale(el);
        if (!sc) return op();
        void el.offsetWidth; put('entering');
        let t = ep, as = fAn(el);
        if (as.length) wait(as, sc, op);
        else if (hasTr(el)) fr = raf(() => { fr = N; if (t === ep) op(); });
        else op();
        return;
      }
      if (init || pr === 'closed') return cls(!1);
      pe ??= el.style.pointerEvents; el.style.pointerEvents = NO; el.inert = !0;
      let ae = el.ownerDocument.activeElement;
      if (ae instanceof HTMLElement && (ae === el || el.contains(ae))) ae.blur();
      put('exiting');
      let sc = getMotionScale(el), as = sc && canR(el) ? fAn(el) : [];
      as.length ? wait(as, sc, () => cls(!0)) : cls(!0);
    },
    rdO = () => !!(isF(open) ? open() : open.value);

  if (!o?.effect && (isF(open) || !isF((open as Partial<SubscribableSignal<boolean>> | null)?.subscribe))) {
    throw new TypeError('presence(): open must implement subscribe() or pass opts.effect');
  }
  if (!sig?.aborted) {
    let rdy = !1, lst = !1,
      step = (v: boolean) => { if (!rdy || v !== lst) { let i = !rdy; rdy = !0; ap(lst = v, i); } },
      off = o?.effect
        ? o.effect(() => step(rdO()), sig ? { signal: sig } : undefined)
        : (step(rdO()), (open as SubscribableSignal<boolean>).subscribe((r) => step(!!r)));
    onAb(sig, () => { cxl(); if (isF(off)) off(); });
  }
  return roSig(() => st);
}

/** Shared-element indicator glide (FLIP delta transform; compositor `translate3d` + `scale`). */
export function glide(el: HTMLElement, to: HTMLElement, o?: GlideOptions): void {
  let sig = o?.signal;
  if (sig?.aborted || !el.isConnected || !to.isConnected) return;
  let st = el.style, pr = gl.get(el), vw = el.ownerDocument.defaultView,
    sx = vw?.scrollX ?? 0, sy = vw?.scrollY ?? 0, vis = el.getBoundingClientRect(),
    act = pr?.a?.playState === 'running' || (!!st.transform && st.transform !== NO);
  if (pr?.a) { pr.a.cancel(); pr.a = N; }
  pr?.off?.(); st.transform = '';
  let b = el.getBoundingClientRect(), d = to.getBoundingClientRect();
  if (b.width <= 0 || b.height <= 0 || d.width <= 0 || d.height <= 0) { st.willChange = ''; return; }
  let atB = nr(b.left, d.left) && nr(b.top, d.top) && nr(b.width, d.width) && nr(b.height, d.height),
    mv = pr && !act && atB ? pr : N, fr = mv ? mv.r : vis,
    tx = atB ? 0 : d.left - b.left, ty = atB ? 0 : d.top - b.top,
    tu = atB ? 1 : d.width / b.width, tv = atB ? 1 : d.height / b.height,
    fx = fr.left + (mv ? mv.sx - sx : 0) - b.left, fy = fr.top + (mv ? mv.sy - sy : 0) - b.top,
    fu = fr.width / b.width, fv = fr.height / b.height,
    tTf = fmtG(tx, ty, tu, tv), fTf = fmtG(fx, fy, fu, fv), tfV = tTf === NO ? '' : tTf,
    rec: GR = { r: d, sx, sy, a: N, off: N },
    end = (wc = '') => { st.transformOrigin = wc || tfV ? '0 0' : ''; st.transform = tfV; st.willChange = wc; },
    sc = getMotionScale(el);
  gl.set(el, rec);
  if (!sc || (nr(fx, tx) && nr(fy, ty) && nr(fu, tu, .005) && nr(fv, tv, .005)) || !isF(el.animate)) return end();
  let k = o?.preset ?? 'spatial';
  end('transform');
  let an = rec.a = el.animate([{ transform: fTf }, { transform: tTf }], { duration: rd(SP[k][1] * sc), easing: ease(k), fill: NO }),
    clr = () => rec.a === an && (rec.a = N, rec.off?.(), rec.off = N, st.willChange = '', !0);
  if (sig) { let fn = () => { if (clr()) an.cancel(); }; onAb(sig, fn); rec.off = () => sig.removeEventListener('abort', fn); }
  void an.finished.then(() => { if (clr()) end(); }, clr);
}

/** Opt-in coarse-pointer tactile tick (no-op on desktop, unsupported UAs, or reduced motion). */
export function hapticTick(k: 'selection' | 'threshold' | 'confirm' = 'selection'): void {
  if (globalThis.window?.matchMedia?.('(pointer: coarse)').matches && isF(globalThis.navigator?.vibrate) && !isReducedMotion()) {
    try { navigator.vibrate(HAP[k]); } catch {}
  }
}
