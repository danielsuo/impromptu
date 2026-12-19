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
  instant: 0,
  fast: 110,
  normal: 150,
  exit: 100,
  spatial: 230,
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

interface SpringParams {
  readonly zeta: number;
  readonly omega: number; // rad/ms
  readonly durationMs: number;
}

// 99% critically-damped settle at omega * T = 6.64; underdamped zeta=0.80 yields 1.52% (<=1.6%) overshoot.
const SPRING_PRESETS: Readonly<Record<SpringPreset, SpringParams>> = {
  snappy: { zeta: 1.0, omega: 6.64 / 160, durationMs: 160 },
  spatial: { zeta: 1.0, omega: 6.64 / 230, durationMs: 230 },
  bouncy: { zeta: 0.8, omega: 6.64 / (0.8 * 280), durationMs: 280 },
};

const SPRING_POS_EPS = 0.01;
const SPRING_VEL_EPS = 0.001;
const DEFAULT_MAX_EXIT_MS = 320;

let hydratingDepth = 0;

/** Returns `true` during initial shell hydration / tab restoration (`presence()` suppresses enter circus). */
export function isHydrating(): boolean {
  return hydratingDepth > 0;
}

/** Runs `fn` with boot-hydration enter suppression active; restores even if `fn` throws. */
export function withHydrating<T>(fn: () => T): T {
  hydratingDepth += 1;
  try {
    return fn();
  } finally {
    hydratingDepth -= 1;
  }
}

function readScale(el: Element | null, w: Window): number | null {
  if (!el) return null;
  const s = ((el instanceof HTMLElement && el.style.getPropertyValue('--imp-motion-scale')) ||
    w.getComputedStyle(el).getPropertyValue('--imp-motion-scale')).trim();
  const n = s ? Number(s) : NaN;
  return Number.isFinite(n) ? Math.min(10, Math.max(0, n)) : null;
}

export function getMotionScale(root?: Element | null): number {
  const doc = root?.ownerDocument ?? (typeof document !== 'undefined' ? document : null);
  const de = doc?.documentElement ?? null;
  const dm = (root?.closest?.('[data-motion]') ?? root ?? de)?.getAttribute?.('data-motion') || de?.getAttribute?.('data-motion');
  if (dm === 'reduce' || dm === 'reduced') return 0;
  const w = doc?.defaultView ?? (typeof window !== 'undefined' ? window : null);
  if (!w) return 1;
  if (dm !== 'full' && w.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return 0;
  return (root && root !== de ? readScale(root, w) : null) ?? readScale(de, w) ?? 1;
}

export const isReducedMotion = (root?: Element | null): boolean => getMotionScale(root) === 0;
export const tierDurationMs = (tier: MotionTier, root?: Element | null): number =>
  Math.round(MOTION_DURATION_MS[tier] * getMotionScale(root));

const nowMs = (): number => (typeof performance !== 'undefined' ? performance.now() : Date.now());

function scheduleFrame(cb: (t: number) => void): { cancel(): void } {
  if (typeof requestAnimationFrame === 'function') {
    const id = requestAnimationFrame(cb);
    return { cancel: () => cancelAnimationFrame(id) };
  }
  const id = setTimeout(() => cb(nowMs()), 16);
  return { cancel: () => clearTimeout(id) };
}

function makeCell<T>(v: T): {
  readonly s: ReadonlySignal<T> & { subscribe(fn: (v: T) => void): () => void };
  w(next: T): void;
} {
  const subs = new Set<(v: T) => void>();
  return {
    s: {
      get value(): T { return v; },
      peek: (): T => v,
      subscribe: (fn: (x: T) => void): (() => void) => (subs.add(fn), () => { subs.delete(fn); }),
    },
    w(next: T): void { if (!Object.is(v, next)) { v = next; for (const fn of subs) fn(next); } },
  };
}

function evalSpring(x0: number, v0: number, dt: number, z: number, w: number): [number, number] {
  if (dt <= 0) return [x0, v0];
  const zw = z * w * dt;
  if (zw > 50) return [0, 0];
  if (z >= 1) {
    const e = Math.exp(-w * dt), c = v0 + w * x0;
    return [(x0 + c * dt) * e, (v0 - w * c * dt) * e];
  }
  const r = Math.sqrt(1 - z * z), wd = w * r, e = Math.exp(-zw);
  const co = Math.cos(wd * dt), si = Math.sin(wd * dt);
  return [e * (x0 * co + ((v0 + z * w * x0) / wd) * si), e * (v0 * co - ((z * v0 + w * x0) / r) * si)];
}

const easeCache = new Map<SpringPreset, string>();
function springEase(p: SpringPreset): string {
  let c = easeCache.get(p);
  if (!c) {
    const { zeta, omega, durationMs } = SPRING_PRESETS[p], pts: string[] = [];
    for (let i = 0; i <= 32; i++) {
      const y = i === 32 ? 1 : 1 + evalSpring(-1, 0, (i / 32) * durationMs, zeta, omega)[0];
      pts.push(String(Math.round(y * 1e4) / 1e4));
    }
    easeCache.set(p, (c = `linear(${pts.join(',')})`));
  }
  return c;
}

export function spring(initial: number, opts?: SpringOptions): SpringController {
  const preset = SPRING_PRESETS[opts?.preset ?? 'spatial'];
  const { onUpdate, root: scopeRoot, effects: fxOpt, signal } = opts ?? {};
  const cell = makeCell(initial);
  let cur = initial, applied = initial, vel = 0, target = initial;
  let x0 = 0, v0 = 0, t0 = 0, om = preset.omega, pEps = SPRING_POS_EPS, vEps = SPRING_VEL_EPS;
  let running = false, wDur = 0, wTok = 0;
  let wRuns: readonly [HTMLElement, Animation][] = [];
  let frame: { cancel(): void } | null = null;
  let doneFn: (() => void) | null = null;

  const kill = (): void => {
    frame?.cancel(); frame = null; wTok++; wDur = 0;
    for (const [el, a] of wRuns) { try { a.cancel(); } catch { /* */ } el.style.willChange = ''; }
    wRuns = [];
  };
  const dtAt = (now: number): number => {
    const ct = wDur ? wRuns[0]?.[1].currentTime : null;
    const raw = typeof ct === 'number' && Number.isFinite(ct) ? ct : Math.max(0, now - t0);
    return wDur ? Math.min(wDur, Math.max(0, raw)) : raw;
  };
  const commit = (v: number, nv: number): void => {
    cur = v; vel = nv; cell.w(v); if (!Object.is(applied, v)) { applied = v; onUpdate?.(v); }
  };
  const settle = (v?: number): void => {
    const r = doneFn; doneFn = null; kill(); running = false;
    if (v !== undefined) commit(v, 0); else vel = 0;
    r?.();
  };
  const nowState = (t = nowMs()): [number, number] => evalSpring(x0, v0, dtAt(t), preset.zeta, om);

  const tick = (t: number): void => {
    frame = null;
    if (!running || wDur || signal?.aborted) { if (!wDur) settle(); return; }
    const [sx, sv] = evalSpring(x0, v0, Math.max(0, t - t0), preset.zeta, om);
    if (Math.abs(sx) <= pEps && Math.abs(sv) <= vEps) { settle(target); return; }
    commit(target + sx, sv);
    if (running && !wDur && !frame) frame = scheduleFrame(tick);
  };

  const stop = (): void => settle(running ? target + nowState()[0] : undefined);
  const set = (next: number): void => { if (Number.isFinite(next)) { target = next; x0 = v0 = 0; settle(next); } };

  const retarget = (next: number, rOpts?: { readonly velocity?: number }): Promise<void> => {
    if (signal?.aborted || !Number.isFinite(next)) return Promise.resolve();
    const scale = getMotionScale(scopeRoot);
    if (scale === 0) { set(next); return Promise.resolve(); }

    const t = nowMs();
    if (running) { const [sx, sv2] = nowState(t); cur = target + sx; vel = sv2; cell.w(cur); }
    const sv = rOpts?.velocity !== undefined && Number.isFinite(rOpts.velocity) ? rOpts.velocity : vel;
    const dx = cur - next, w = preset.omega / scale;
    const span = Math.max(Math.abs(dx), Math.abs(sv) / Math.max(1e-4, w));
    const pe = Math.min(SPRING_POS_EPS, Math.max(1e-5, span * 1e-3));
    const ve = Math.min(SPRING_VEL_EPS, pe * 0.1);
    target = next; vel = sv;
    if (Math.abs(dx) <= pe && Math.abs(sv) <= ve) { settle(next); return Promise.resolve(); }
    const prev = doneFn; doneFn = null; kill();
    x0 = dx; v0 = sv; t0 = t; om = w; pEps = pe; vEps = ve; running = true;
    prev?.();

    const fxs = (typeof fxOpt === 'function' ? fxOpt() : fxOpt)?.filter(
      (f) => (f.transform || f.opacity) && f.element?.isConnected && typeof f.element.animate === 'function',
    );
    if (fxs?.length) {
      const vp = Math.max(0.002, Math.min(0.25, span * 0.003)), vv = vp * 0.02;
      const cap = Math.max(24, Math.round(preset.durationMs * 1.5 * scale));
      const dt = Math.max(4, Math.round(8 * Math.min(scale, 2)));
      let dur = Math.min(cap, Math.max(16, dt));
      for (let ms = cap; ms >= dt; ms -= dt) {
        const [sx, sv2] = evalSpring(dx, sv, ms, preset.zeta, w);
        if (Math.abs(sx) > vp || Math.abs(sv2) > vv) { dur = Math.min(cap, Math.max(16, ms + dt)); break; }
      }
      const n = Math.max(12, Math.min(36, Math.ceil(dur / 8)));
      const xs = Array.from({ length: n + 1 }, (_, i) =>
        i === 0 ? next + dx : i === n ? next : next + evalSpring(dx, sv, (i / n) * dur, preset.zeta, w)[0],
      );
      const runs: [HTMLElement, Animation][] = fxs.map((f) => {
        f.element.style.willChange = f.transform && f.opacity ? 'transform, opacity' : f.transform ? 'transform' : 'opacity';
        const kfs = xs.map((v) => ({
          ...(f.transform ? { transform: f.transform(v) } : {}),
          ...(f.opacity ? { opacity: Math.max(0, Math.min(1, f.opacity(v))) } : {}),
        }));
        return [f.element, f.element.animate(kfs, { duration: dur, easing: 'linear', fill: 'forwards' })];
      });
      const tok = ++wTok; wDur = dur; wRuns = runs; t0 = nowMs();
      return new Promise<void>((res) => {
        doneFn = res;
        const end = (): void => { if (wTok === tok) settle(target); };
        void runs[0]![1].finished.then(end, end);
      });
    }
    return new Promise<void>((res) => { doneFn = res; if (!frame) frame = scheduleFrame(tick); });
  };

  if (signal) { if (signal.aborted) stop(); else signal.addEventListener('abort', stop, { once: true }); }
  const readVal = (): number => (wDur && running ? target + nowState()[0] : cell.s.peek());
  return {
    value: { get value() { return readVal(); }, peek: readVal },
    velocity: () => (running ? nowState()[1] : vel),
    retarget, set, stop,
  };
}

const isSub = (o: PresenceOpenInput): o is SubscribableSignal<boolean> =>
  typeof o === 'object' && o !== null && typeof (o as Partial<SubscribableSignal<boolean>>).subscribe === 'function';
const readOpen = (o: PresenceOpenInput): boolean => Boolean(typeof o === 'function' ? o() : o.value);
const canRender = (el: HTMLElement): boolean =>
  el.isConnected && (typeof el.getClientRects !== 'function' || el.getClientRects().length > 0);

function finiteAnims(el: HTMLElement): Animation[] {
  return typeof el.getAnimations !== 'function' ? [] : el.getAnimations().filter((a) => {
    if (a.playState === 'finished' || a.playState === 'idle') return false;
    const tm = a.effect?.getComputedTiming();
    return !tm || (Number.isFinite(Number(tm.endTime)) && Number(tm.endTime) > Number(a.currentTime ?? 0));
  });
}

function hasTransition(el: HTMLElement): boolean {
  const cs = el.ownerDocument.defaultView?.getComputedStyle(el);
  if (!cs || cs.transitionProperty === 'none') return false;
  const ms = (r: string): number => {
    const s = r.trim();
    return (Number.parseFloat(s) || 0) * (s.endsWith('ms') ? 1 : s.endsWith('s') ? 1e3 : 0);
  };
  const ds = cs.transitionDuration.split(',').map(ms), ls = cs.transitionDelay.split(',').map(ms);
  return ds.some((d, i) => d > 0 && d + (ls[i % ls.length] ?? 0) > 0);
}

/** Compact 4-state show/hide primitive (`closed -> entering -> open -> exiting -> closed`). */
export function presence(
  el: HTMLElement,
  open: SubscribableSignal<boolean>,
  opts?: PresenceOptions,
): ReadonlySignal<PresenceState>;
export function presence(
  el: HTMLElement,
  open: ReadonlySignal<boolean> | (() => boolean),
  opts: PresenceOptions & { readonly effect: PresenceEffect },
): ReadonlySignal<PresenceState>;
export function presence(el: HTMLElement, open: PresenceOpenInput, opts?: PresenceOptions): ReadonlySignal<PresenceState> {
  const keep = opts?.keepAlive ?? false, cap = Math.max(0, opts?.maxExitMs ?? DEFAULT_MAX_EXIT_MS);
  const state = makeCell<PresenceState>('closed');
  let ep = 0, fr: { cancel(): void } | null = null, tm: ReturnType<typeof setTimeout> | null = null, pe: string | null = null;

  const cancel = (): void => { ep++; fr?.cancel(); fr = null; if (tm !== null) { clearTimeout(tm); tm = null; } };
  const put = (s: PresenceState): void => { el.dataset.state = s; state.w(s); };
  const resetPe = (): void => { if (pe !== null) { el.style.pointerEvents = pe; pe = null; } };
  const close = (notify: boolean): void => {
    put('closed');
    if (keep) { el.hidden = el.inert = true; } else { if (el.isConnected) el.remove(); resetPe(); }
    if (notify) opts?.onExited?.();
  };
  const wait = (as: readonly Animation[], ms: number, fn: () => void): void => {
    const t = ep, done = (): void => { if (t === ep) { cancel(); fn(); } };
    tm = setTimeout(done, ms);
    void Promise.allSettled(as.map((a) => a.finished)).then(done);
  };

  const apply = (on: boolean, init: boolean): void => {
    const prev = state.s.peek();
    cancel();
    if (on) {
      if (!el.isConnected) opts?.mount?.(el);
      el.hidden = el.inert = false; resetPe();
      if (init || isHydrating() || prev === 'exiting' || prev === 'open' || isReducedMotion(el) || !canRender(el)) {
        put('open'); return;
      }
      void el.offsetWidth;
      put('entering');
      const t = ep, as = finiteAnims(el);
      if (as.length) wait(as, Math.round(cap * Math.max(1, getMotionScale(el))), () => put('open'));
      else if (hasTransition(el)) fr = scheduleFrame(() => { fr = null; if (t === ep) put('open'); });
      else put('open');
      return;
    }
    if (init || prev === 'closed') { close(false); return; }
    pe ??= el.style.pointerEvents;
    el.style.pointerEvents = 'none';
    el.inert = true;
    const ae = el.ownerDocument.activeElement;
    if (ae instanceof HTMLElement && (ae === el || el.contains(ae))) ae.blur();
    put('exiting');
    const sc = getMotionScale(el), as = sc > 0 && canRender(el) ? finiteAnims(el) : [];
    if (as.length) wait(as, Math.round(cap * Math.max(1, sc)), () => close(true));
    else close(true);
  };

  if (!opts?.effect && !isSub(open)) throw new TypeError('presence(): open must implement subscribe() or pass opts.effect');
  if (!opts?.signal?.aborted) {
    let off: (() => void) | void, ready = false, last = false;
    const step = (v: boolean): void => {
      if (!ready) { ready = true; apply((last = v), true); }
      else if (v !== last) apply((last = v), false);
    };
    off = opts?.effect
      ? opts.effect(() => step(readOpen(open)), opts.signal ? { signal: opts.signal } : undefined)
      : (step(readOpen(open)), (open as SubscribableSignal<boolean>).subscribe((r) => step(Boolean(r))));
    opts?.signal?.addEventListener('abort', () => { cancel(); if (typeof off === 'function') off(); }, { once: true });
  }
  return state.s;
}

interface GlideRec {
  r: DOMRectReadOnly;
  sx: number;
  sy: number;
  a: Animation | null;
  off: (() => void) | null;
}

const glides = new WeakMap<HTMLElement, GlideRec>();

function fmtGlide(dx: number, dy: number, sx: number, sy: number): string {
  const x = Math.round(dx * 100) / 100, y = Math.round(dy * 100) / 100;
  const u = Math.round(sx * 1e4) / 1e4, v = Math.round(sy * 1e4) / 1e4;
  return x === 0 && y === 0 && u === 1 && v === 1 ? 'none' : `translate3d(${x}px, ${y}px, 0) scale(${u}, ${v})`;
}

/** Shared-element indicator glide (FLIP delta transform; compositor `translate3d` + `scale`). */
export function glide(el: HTMLElement, to: HTMLElement, opts?: GlideOptions): void {
  const sig = opts?.signal;
  if (sig?.aborted || !el.isConnected || !to.isConnected) return;

  const st = el.style, prev = glides.get(el), view = el.ownerDocument.defaultView;
  const sx = view?.scrollX ?? 0, sy = view?.scrollY ?? 0, vis = el.getBoundingClientRect();
  const active = prev?.a?.playState === 'running' || (st.transform !== '' && st.transform !== 'none');
  if (prev?.a) { prev.a.cancel(); prev.a = null; }
  prev?.off?.();

  st.transform = '';
  const base = el.getBoundingClientRect(), dst = to.getBoundingClientRect();
  if (base.width <= 0 || base.height <= 0 || dst.width <= 0 || dst.height <= 0) { st.willChange = ''; return; }

  const atBase =
    Math.abs(base.left - dst.left) < 0.5 && Math.abs(base.top - dst.top) < 0.5 &&
    Math.abs(base.width - dst.width) < 0.5 && Math.abs(base.height - dst.height) < 0.5;
  const moved = prev && !active && atBase ? prev : null;
  const fL = moved ? moved.r.left + moved.sx - sx : vis.left;
  const fT = moved ? moved.r.top + moved.sy - sy : vis.top;
  const fW = moved ? moved.r.width : vis.width, fH = moved ? moved.r.height : vis.height;

  const tDx = atBase ? 0 : dst.left - base.left, tDy = atBase ? 0 : dst.top - base.top;
  const tSx = atBase ? 1 : dst.width / base.width, tSy = atBase ? 1 : dst.height / base.height;
  const fDx = fL - base.left, fDy = fT - base.top, fSx = fW / base.width, fSy = fH / base.height;
  const toTf = fmtGlide(tDx, tDy, tSx, tSy), fromTf = fmtGlide(fDx, fDy, fSx, fSy);

  const rec: GlideRec = { r: dst, sx, sy, a: null, off: null };
  glides.set(el, rec);
  const end = (): void => {
    st.transformOrigin = toTf === 'none' ? '' : '0 0';
    st.transform = toTf === 'none' ? '' : toTf;
    st.willChange = '';
  };

  const sc = getMotionScale(el);
  const tiny =
    Math.abs(fDx - tDx) < 0.5 && Math.abs(fDy - tDy) < 0.5 &&
    Math.abs(fSx - tSx) < 0.005 && Math.abs(fSy - tSy) < 0.005;
  if (sc === 0 || tiny || typeof el.animate !== 'function') { end(); return; }

  const key = opts?.preset ?? 'spatial';
  st.transformOrigin = '0 0';
  st.willChange = 'transform';
  st.transform = toTf === 'none' ? '' : toTf;
  const anim = (rec.a = el.animate([{ transform: fromTf }, { transform: toTf }], {
    duration: Math.round(SPRING_PRESETS[key].durationMs * sc),
    easing: springEase(key),
    fill: 'none',
  }));
  const clear = (): boolean => {
    if (rec.a !== anim) return false;
    rec.a = null; rec.off?.(); rec.off = null; st.willChange = '';
    return true;
  };
  if (sig) {
    const fn = (): void => { if (clear()) anim.cancel(); };
    sig.addEventListener('abort', fn, { once: true });
    rec.off = () => sig.removeEventListener('abort', fn);
  }
  void anim.finished.then(() => { if (clear()) { rec.r = dst; end(); } }, clear);
}

const HAPTICS: Readonly<Record<'selection' | 'threshold' | 'confirm', number | number[]>> = {
  selection: 6, threshold: 10, confirm: [8, 24, 12],
};

/** Opt-in coarse-pointer tactile tick (no-op on desktop, unsupported UAs, or reduced motion). */
export function hapticTick(kind: 'selection' | 'threshold' | 'confirm' = 'selection'): void {
  if (typeof window === 'undefined' || typeof navigator?.vibrate !== 'function') return;
  if (isReducedMotion() || !window.matchMedia?.('(pointer: coarse)').matches) return;
  try { navigator.vibrate(HAPTICS[kind]); } catch { /* pre-gesture */ }
}
