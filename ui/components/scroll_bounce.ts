// Shared 120 Hz GPU-compositor spring rubber-band overscroll helper for <imp-scroll> & <imp-feed>.
import { createWheelInertiaFilter, isInOsEdgeGuard, rubberBand } from '../core/gesture';
import { getMotionScale, spring } from '../core/motion';

export const BOUNDARY_EPS_PX = 1;
const BOUNCE_MAX_PX = 72, BOUNCE_C = 0.52, TOUCH_SLOP_PX = 10, WHEEL_SETTLE_MS = 90, MOMENTUM_MIN_VEL = 0.35, USER_MOMENTUM_WINDOW_MS = 800;
const PTR_BLOCK_SEL = 'dialog,imp-dialog,imp-sheet,imp-drawer,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay],[data-ptr-block]';

export interface ScrollBounceHandle {
  cancel(): void;
}

export interface ScrollBounceOptions {
  readonly signal: AbortSignal;
  readonly axis: 'x' | 'y';
  readonly bounce: boolean;
  readonly isAuto: () => boolean;
  readonly canPtr: () => boolean;
  readonly onRefresh?: () => Promise<void>;
}

/** Attaches passive-default, boundary-armed touch + symmetric wheel + momentum-arrival spring bounce. */
export function attachSpringOverscroll(sc: HTMLElement, surface: HTMLElement, opts: ScrollBounceOptions): ScrollBounceHandle {
  const { signal, axis, bounce, isAuto, canPtr, onRefresh } = opts;
  if (signal.aborted) return { cancel: () => {} };
  const doc = sc.ownerDocument, win = doc.defaultView, threshold = 64;
  const inertia = createWheelInertiaFilter();
  const clock = (): number => (typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : Date.now());
  let touchCtrl: AbortController | null = null, touchPulling = false, wheelTimer: ReturnType<typeof setTimeout> | null = null;
  let wheelPull = 0, wheelSteps = 0, offset = 0, savedTf: string | null = null, savedWc: string | null = null;
  let springOn = false, setting = false, waapi = false, tok = 0, refreshing = false;
  let lastPos = -1, lastMax = -1, lastTs = -Infinity, lastUserTs = -Infinity, vel = 0;

  const isRtl = (): boolean => axis === 'x' && (win?.getComputedStyle(sc).direction === 'rtl' || sc.closest('[dir]')?.getAttribute('dir') === 'rtl');
  const pos = (): number => (axis === 'x' ? Math.abs(sc.scrollLeft) : sc.scrollTop);
  const maxS = (): number => Math.max(0, axis === 'x' ? sc.scrollWidth - sc.clientWidth : sc.scrollHeight - sc.clientHeight);
  const dim = (): number => Math.max(1, (axis === 'x' ? sc.clientWidth : sc.clientHeight) || 320);
  const maxP = (): number => Math.min(BOUNCE_MAX_PX, Math.max(40, dim() * 0.14));
  const reduced = (): boolean => getMotionScale(sc) === 0;
  const fmt = (px: number): string => {
    const r = Math.round(px * 100) / 100;
    return axis === 'x' ? `translate3d(${isRtl() ? -r : r}px, 0, 0)` : `translate3d(0, ${r}px, 0)`;
  };
  const save = (): void => { if (savedTf === null) { savedTf = surface.style.transform; savedWc = surface.style.willChange; } };
  const restore = (): void => {
    surface.style.transform = savedTf ?? ''; surface.style.willChange = savedWc ?? '';
    savedTf = null; savedWc = null; sc.removeAttribute('data-overscroll');
  };

  const sp = spring(0, {
    preset: 'spatial', root: sc, signal,
    effects: () => [{ element: surface, transform: fmt }],
    onUpdate: (v) => {
      if (setting || !springOn || waapi || (Math.abs(v) < 0.25 && Math.abs(sp.velocity()) < 0.01)) return;
      surface.style.willChange = 'transform'; surface.style.transform = fmt(v);
      sc.setAttribute('data-overscroll', v > 0 ? 'start' : 'end');
    },
  });

  const cancelSp = (): number => {
    if (!springOn) return offset;
    const cur = sp.value.peek(); tok++; springOn = false; waapi = false;
    setting = true; try { sp.stop(); } finally { setting = false; }
    offset = Number.isFinite(cur) ? cur : 0; return offset;
  };
  const clear = (): void => {
    tok++;
    if (springOn) { springOn = false; waapi = false; setting = true; try { sp.set(0); } finally { setting = false; } }
    if (offset !== 0 || savedTf !== null) { offset = 0; restore(); } else sc.removeAttribute('data-overscroll');
  };
  const setOff = (px: number): void => {
    if (!bounce || reduced()) { clear(); return; }
    if (springOn) cancelSp();
    const eff = Math.max(-BOUNCE_MAX_PX, Math.min(BOUNCE_MAX_PX, px));
    if (Math.abs(eff) < 0.05) { clear(); return; }
    if (eff === offset) return;
    offset = eff; save(); surface.style.willChange = 'transform'; surface.style.transform = fmt(eff);
    sc.setAttribute('data-overscroll', eff > 0 ? 'start' : 'end');
  };
  const runSp = (from: number, v0: number): void => {
    if (!bounce || reduced() || (Math.abs(from) < 0.25 && Math.abs(v0) < 0.05)) { clear(); return; }
    save(); const my = ++tok; springOn = true; waapi = surface.isConnected && typeof surface.animate === 'function';
    sc.setAttribute('data-overscroll', (from !== 0 ? from : v0) > 0 ? 'start' : 'end');
    setting = true; try { sp.set(from); } finally { setting = false; }
    offset = 0;
    if (waapi) surface.style.transform = '';
    else { surface.style.willChange = 'transform'; surface.style.transform = fmt(from); }
    void sp.retarget(0, { velocity: v0 }).then(() => { if (my === tok) { springOn = false; waapi = false; restore(); } });
  };
  const settle = (): void => { runSp(springOn ? sp.value.peek() : offset, springOn ? sp.velocity() : 0); };
  const stopWT = (): void => { if (wheelTimer !== null) { clearTimeout(wheelTimer); wheelTimer = null; } };
  const firePtr = (): void => {
    if (!onRefresh || refreshing || sc.closest(PTR_BLOCK_SEL)) return;
    refreshing = true; sc.setAttribute('data-refreshing', '');
    void Promise.resolve().then(onRefresh).finally(() => { refreshing = false; if (!signal.aborted) sc.removeAttribute('data-refreshing'); });
  };
  const disarm = (anim: boolean): void => {
    touchPulling = false;
    if (touchCtrl) { const c = touchCtrl; touchCtrl = null; c.abort(); }
    if (anim) settle(); else clear();
  };

  sc.addEventListener('touchstart', (ev: TouchEvent) => {
    const resume = springOn ? cancelSp() : offset;
    disarm(false);
    if (resume !== 0) setOff(resume);
    const t0 = ev.touches[0], vw = win ? (win.visualViewport?.width ?? win.innerWidth) : 0;
    if (ev.touches.length !== 1 || !t0 || isInOsEdgeGuard(t0.clientX, vw)) { if (resume !== 0) settle(); return; }
    const p = pos(), m = maxS(), atS = p <= BOUNDARY_EPS_PX, atE = p >= m - BOUNDARY_EPS_PX;
    if (!atS && !atE) { if (resume !== 0) settle(); return; }
    const sx = t0.clientX, sy = t0.clientY, rSign = isRtl() ? -1 : 1;
    let pulling = false, raw = 0;
    const ctrl = (touchCtrl = new AbortController());
    const onCancel = (): void => disarm(true);
    sc.addEventListener('touchmove', (mv: TouchEvent) => {
      const t = mv.touches[0]; if (mv.touches.length !== 1 || !t) { disarm(true); return; }
      const dx = t.clientX - sx, dy = t.clientY - sy, prim = axis === 'x' ? dx * rSign : dy, cross = axis === 'x' ? dy : dx;
      if (!pulling) {
        if (Math.hypot(prim, cross) < TOUCH_SLOP_PX) return;
        if (Math.abs(prim) <= Math.abs(cross) || !((atS && prim > 0) || (atE && prim < 0))) { disarm(true); return; }
        pulling = true; touchPulling = true;
      }
      if ((atS && prim > 0) || (atE && prim < 0)) {
        if (mv.cancelable) mv.preventDefault();
        raw = prim > 0 ? Math.max(0, prim - TOUCH_SLOP_PX) : Math.min(0, prim + TOUCH_SLOP_PX);
        setOff(rubberBand(raw, maxP(), BOUNCE_C));
      } else { raw = 0; setOff(0); }
    }, { passive: false, signal: ctrl.signal });
    sc.addEventListener('touchend', () => { lastUserTs = clock(); const f = raw; disarm(true); if (f >= threshold && canPtr()) firePtr(); }, { passive: true, signal: ctrl.signal });
    sc.addEventListener('touchcancel', () => { lastUserTs = clock(); onCancel(); }, { passive: true, signal: ctrl.signal });
    win?.addEventListener('blur', onCancel, { passive: true, signal: ctrl.signal });
    doc.addEventListener('visibilitychange', () => { if (doc.hidden) onCancel(); }, { passive: true, signal: ctrl.signal });
  }, { passive: true, signal });
  sc.addEventListener('touchend', () => { lastUserTs = clock(); }, { passive: true, signal });
  sc.addEventListener('touchcancel', () => { lastUserTs = clock(); }, { passive: true, signal });

  sc.addEventListener('scroll', () => {
    const p = pos(), m = maxS(), ts = clock();
    const prev = lastPos, prevMax = lastMax, dt = ts - lastTs;
    lastPos = p; lastMax = m; lastTs = ts;
    if (isAuto() || prev < 0 || (prevMax >= 0 && m !== prevMax) || dt <= 0 || dt > 120) { vel = 0; return; }
    const dp = p - prev;
    if (Math.abs(dp) > dim() * 1.5) { vel = 0; if (springOn || offset !== 0) clear(); return; }
    if (dt >= 4) { const inst = dp / dt; vel = vel === 0 ? inst : vel * 0.4 + inst * 0.6; }
    if (!bounce || touchPulling || wheelPull !== 0 || m <= BOUNDARY_EPS_PX || ts - lastUserTs > USER_MOMENTUM_WINDOW_MS) return;
    if (p <= BOUNDARY_EPS_PX && prev > BOUNDARY_EPS_PX && vel < -MOMENTUM_MIN_VEL) { runSp(0, Math.min(1.4, -vel * 0.45)); vel = 0; }
    else if (p >= m - BOUNDARY_EPS_PX && prev < m - BOUNDARY_EPS_PX && vel > MOMENTUM_MIN_VEL) { runSp(0, -Math.min(1.4, vel * 0.45)); vel = 0; }
  }, { passive: true, signal });

  sc.addEventListener('wheel', (ev: WheelEvent) => {
    lastUserTs = clock();
    const raw = axis === 'x' ? (isRtl() ? -ev.deltaX : ev.deltaX) : ev.deltaY;
    if (raw === 0) return;
    const d = raw * (ev.deltaMode === 1 ? 16 : ev.deltaMode === 2 ? dim() : 1);
    const tail = inertia.isInertia(d, ev.timeStamp), p = pos(), m = maxS();
    const dir = p <= BOUNDARY_EPS_PX && d < 0 ? 1 : p >= m - BOUNDARY_EPS_PX && d > 0 ? -1 : 0;
    if (dir !== 0 && (ev.deltaMode === 0 || ev.deltaMode === 1)) {
      if (wheelPull !== 0 && wheelPull * dir < 0) { wheelPull = 0; wheelSteps = 0; }
      wheelPull += dir * Math.abs(d) * (tail ? 0.45 : 1);
      if (!tail && dir === 1 && ev.deltaMode === 0) wheelSteps += 1;
      setOff(rubberBand(wheelPull, maxP(), BOUNCE_C));
      if (!tail && ev.deltaMode === 0 && dir === 1 && wheelSteps >= 2 && wheelPull >= threshold && canPtr()) {
        wheelPull = 0; wheelSteps = 0; firePtr();
      }
      stopWT(); wheelTimer = setTimeout(() => { wheelTimer = null; wheelPull = 0; wheelSteps = 0; settle(); }, WHEEL_SETTLE_MS);
    } else if (wheelPull !== 0 || springOn || offset !== 0) {
      stopWT(); wheelPull = 0; wheelSteps = 0; settle();
    }
  }, { passive: true, signal });

  const cancel = (): void => {
    lastUserTs = -Infinity; vel = 0; lastPos = pos(); lastMax = maxS(); lastTs = clock();
    stopWT(); wheelPull = 0; wheelSteps = 0; clear();
  };
  signal.addEventListener('abort', () => {
    stopWT(); wheelPull = 0; wheelSteps = 0; inertia.reset(); disarm(false); sc.removeAttribute('data-refreshing');
  }, { once: true });
  return { cancel };
}
