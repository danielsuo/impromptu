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
  readonly pullToRefresh?: {
    readonly threshold?: number;
    readonly onRefresh: () => Promise<void>;
  };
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

const FINE_SLOP_PX = 4;
const TOUCH_SLOP_PX = 10;
const SWIPE_RATIO = 1.5;
const VELOCITY_TAU_MS = 80;
const STALE_VELOCITY_MS = 80;
const INERTIA_GAP_MS = 140;
const DEFAULT_PTR_THRESHOLD_PX = 64;
const DEFAULT_LONG_PRESS_MS = 500;
const DECEL_RATE_PER_MS = 0.998;
const OVERLAY_PTR_BLOCK_SELECTOR = 'dialog, [role="dialog"], [role="alertdialog"], [aria-modal="true"], [data-overlay]';

const pinchPreemptListeners = new WeakMap<HTMLElement, Set<() => void>>();

function capturePointer(el: HTMLElement, id: number): void {
  try { el.setPointerCapture?.(id); } catch { /* synthetic id */ }
}

function dropCapture(el: HTMLElement, id: number): void {
  try { if (el.hasPointerCapture?.(id)) el.releasePointerCapture(id); } catch { /* synthetic id */ }
}

function bindWindowCancel(win: Window | null, doc: Document, signal: AbortSignal, onCancel: () => void): void {
  const opts: AddEventListenerOptions = { passive: true, signal };
  win?.addEventListener('blur', onCancel, opts);
  doc.addEventListener('visibilitychange', () => { if (doc.hidden) onCancel(); }, opts);
}

function bindPointerCancel(
  globalTarget: EventTarget,
  el: HTMLElement,
  win: Window | null,
  doc: Document,
  signal: AbortSignal,
  matchId: (id: number) => boolean,
  onCancel: () => void,
): void {
  const opts: AddEventListenerOptions = { passive: true, signal };
  globalTarget.addEventListener('pointercancel', (e: Event) => {
    if (matchId((e as PointerEvent).pointerId)) onCancel();
  }, opts);
  el.addEventListener('lostpointercapture', (e: PointerEvent) => {
    if (matchId(e.pointerId)) onCancel();
  }, opts);
  bindWindowCancel(win, doc, signal, onCancel);
}

function normalizePointer(pointerType: string): 'mouse' | 'touch' | 'pen' {
  if (pointerType === 'touch' || pointerType === 'pen') return pointerType;
  return 'mouse';
}

function isRtlElement(el: HTMLElement): boolean {
  const win = el.ownerDocument.defaultView;
  if (win && typeof win.getComputedStyle === 'function') {
    const dir = win.getComputedStyle(el).direction;
    if (dir === 'rtl') return true;
    if (dir === 'ltr') return false;
  }
  return el.closest('[dir]')?.getAttribute('dir') === 'rtl';
}

function viewportWidthOf(el: HTMLElement): number {
  const win = el.ownerDocument.defaultView;
  if (!win) return 0;
  return win.visualViewport?.width ?? win.innerWidth;
}

function prefersReduced(el: HTMLElement): boolean {
  const { documentElement: r, defaultView: w } = el.ownerDocument;
  const dm = (el.closest?.('[data-motion]') ?? r)?.getAttribute('data-motion');
  if (dm === 'reduce' || dm === 'reduced') return true;
  if (!w) return false;
  if (dm !== 'full' && w.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return true;
  for (const s of [el.style, w.getComputedStyle(el), r.style, w.getComputedStyle(r)]) {
    const v = s.getPropertyValue('--imp-motion-scale').trim();
    if (v) return Number(v) <= 0;
  }
  return false;
}

function applyStaticStyle(
  el: HTMLElement,
  prop: 'touchAction' | 'overscrollBehavior',
  value: string,
  signal: AbortSignal,
): void {
  if (el.style[prop] !== '') return;
  el.style[prop] = value;
  signal.addEventListener(
    'abort',
    () => {
      if (el.style[prop] === value) {
        el.style[prop] = '';
      }
    },
    { once: true },
  );
}

function notifyPinchPreempt(el: HTMLElement): void {
  const subs = pinchPreemptListeners.get(el);
  if (!subs) return;
  for (const fn of subs) fn();
}

/** Returns `true` when `clientX` falls inside the `0..16px` OS edge-back pass-through zone. */
export function isInOsEdgeGuard(clientX: number, viewportWidth: number): boolean {
  if (!Number.isFinite(clientX) || !Number.isFinite(viewportWidth) || viewportWidth <= OS_EDGE_GUARD_PX * 2) {
    return false;
  }
  return clientX < OS_EDGE_GUARD_PX || clientX > viewportWidth - OS_EDGE_GUARD_PX;
}

/** Static CSS `touch-action` policy for a gesture role and axis (`ui/SPEC.md` §3.1.1). */
export function touchActionForRole(role: GestureRole, axis: GestureAxis = 'both'): 'none' | 'pan-x' | 'pan-y' | 'manipulation' {
  switch (role) {
    case 'splitter':
    case 'pan-zoom':
    case 'sortable':
      return 'none';
    case 'swipe-row':
    case 'edge-back':
      return 'pan-y';
    case 'ptr':
    case 'sheet':
      return axis === 'x' ? 'pan-x' : 'pan-y';
  }
}

/** Rubber-band damping (Apple UIScrollView asymptotic curve, `c = 0.55`): strictly bounded by `dimension`. */
export function rubberBand(offset: number, dimension: number, c = 0.55): number {
  if (!Number.isFinite(offset) || !Number.isFinite(dimension) || !Number.isFinite(c)) return 0;
  if (offset === 0 || dimension <= 0 || c <= 0) return 0;
  const sign = offset < 0 ? -1 : 1;
  const abs = Math.abs(offset);
  const damped = (abs * dimension * c) / (dimension + c * abs);
  return sign * Math.min(damped, dimension);
}

/** Deceleration projection (`d = 0.998/ms`) selecting the nearest detent/snap point. */
export function projectSnap(pos: number, velocityPxPerMs: number, detents: readonly number[]): number {
  if (detents.length === 0) return pos;
  const v = Number.isFinite(velocityPxPerMs) ? velocityPxPerMs : 0;
  const projected = pos + (v * DECEL_RATE_PER_MS) / (1 - DECEL_RATE_PER_MS);
  let best = detents[0]!;
  let bestDist = Math.abs(best - projected);
  for (let i = 1; i < detents.length; i++) {
    const candidate = detents[i]!;
    const dist = Math.abs(candidate - projected);
    if (dist < bestDist) {
      best = candidate;
      bestDist = dist;
    }
  }
  return best;
}

/** Stateful trackpad/wheel momentum tail classifier (`140ms` inter-event decay window). */
export function createWheelInertiaFilter(): WheelInertiaFilter {
  let lastTime = -Infinity;
  let lastDelta = 0;
  let peakAbs = 0;
  let decaySteps = 0;
  let inTail = false;

  const reset = (): void => {
    lastTime = -Infinity;
    lastDelta = 0;
    peakAbs = 0;
    decaySteps = 0;
    inTail = false;
  };

  return {
    reset,
    isInertia(delta: number, timestampMs: number): boolean {
      if (!Number.isFinite(delta) || !Number.isFinite(timestampMs) || delta === 0) {
        return inTail;
      }
      const gap = timestampMs - lastTime;
      const abs = Math.abs(delta);
      const prevAbs = Math.abs(lastDelta);

      if (gap > INERTIA_GAP_MS || gap < 0 || (lastDelta !== 0 && delta * lastDelta < 0)) {
        lastTime = timestampMs;
        lastDelta = delta;
        peakAbs = abs;
        decaySteps = 0;
        inTail = false;
        return false;
      }

      lastTime = timestampMs;
      lastDelta = delta;

      // Active re-acceleration breaks out of a decaying momentum tail immediately.
      if (abs > prevAbs * 1.15 + 0.5) {
        peakAbs = abs;
        decaySteps = 0;
        inTail = false;
        return false;
      }

      if (abs > peakAbs) {
        peakAbs = abs;
      }

      if (inTail) {
        return true;
      }

      if (abs < prevAbs) {
        decaySteps += 1;
      } else if (abs > prevAbs * 1.02) {
        decaySteps = 0;
      }

      if (decaySteps >= 2 && abs <= peakAbs * 0.92) {
        inTail = true;
        return true;
      }
      return false;
    },
  };
}

export function attachDrag(el: HTMLElement, opts: DragOptions): void {
  const { signal, role, axis } = opts;
  if (signal.aborted) return;

  const doc = el.ownerDocument;
  const win = doc.defaultView;
  const globalTarget: EventTarget = win ?? doc;

  // Apply compositor-first static touch-action and scroll containment defaults if unset.
  applyStaticStyle(el, 'touchAction', touchActionForRole(role, axis), signal);
  if (role === 'sheet' || role === 'ptr') {
    applyStaticStyle(el, 'overscrollBehavior', 'contain', signal);
  }

  let sessionCtrl: AbortController | null = null;
  let activeId = -1;
  let locked = false;
  let pType: 'mouse' | 'touch' | 'pen' = 'mouse';
  let rtl = false;
  let startX = 0;
  let startY = 0;
  let lockX = 0;
  let lockY = 0;
  let lastX = 0;
  let lastY = 0;
  let lastTime = 0;
  let vx = 0;
  let vy = 0;
  let hasVelocitySample = false;
  let sheetCanScroll = false;
  let sheetStartedAtTop = false;
  let armedTouchCtrl: AbortController | null = null;

  const disarmTouchMove = (): void => {
    if (armedTouchCtrl !== null) {
      const c = armedTouchCtrl;
      armedTouchCtrl = null;
      c.abort();
    }
  };

  const emit = (phase: DragFrame['phase'], curX: number, curY: number, curVx: number, curVy: number): void => {
    const rawDx = axis === 'y' ? 0 : curX - lockX;
    const rawDy = axis === 'x' ? 0 : curY - lockY;
    const dx = rawDx === 0 ? 0 : rawDx;
    const dy = rawDy === 0 ? 0 : rawDy;
    const inlineRaw = rtl ? -dx : dx;
    opts.onFrame({
      phase,
      dx,
      dy,
      inlineDx: inlineRaw === 0 ? 0 : inlineRaw,
      vx: axis === 'y' || curVx === 0 ? 0 : curVx,
      vy: axis === 'x' || curVy === 0 ? 0 : curVy,
      pointerType: pType,
    });
  };

  const teardownSession = (release: boolean): void => {
    disarmTouchMove();
    const id = activeId;
    activeId = -1;
    if (release && id !== -1 && locked) dropCapture(el, id);
    locked = false;
    if (sessionCtrl !== null) {
      const c = sessionCtrl;
      sessionCtrl = null;
      c.abort();
    }
  };

  const cancelSession = (): void => {
    if (activeId === -1) return;
    const wasLocked = locked;
    const cx = lastX;
    const cy = lastY;
    teardownSession(true);
    if (wasLocked) {
      emit('cancel', cx, cy, 0, 0);
    }
  };

  let preemptSet = pinchPreemptListeners.get(el);
  if (!preemptSet) {
    preemptSet = new Set();
    pinchPreemptListeners.set(el, preemptSet);
  }
  const onPinchPreempt = (): void => {
    if (activeId !== -1 && !locked) {
      teardownSession(false);
    }
  };
  preemptSet.add(onPinchPreempt);

  // Boundary-armed non-passive touchmove ONLY when sheet/ptr starts at scrollTop <= 0 or horizontal swipe locks.
  const armBoundaryTouchMove = (shouldPrevent: (tx: number, ty: number) => boolean | 'disarm'): void => {
    disarmTouchMove();
    const ctrl = new AbortController();
    armedTouchCtrl = ctrl;
    el.addEventListener(
      'touchmove',
      (tev: TouchEvent) => {
        if (tev.touches.length !== 1) {
          disarmTouchMove();
          return;
        }
        const touch = tev.touches[0]!;
        const decision = shouldPrevent(touch.clientX, touch.clientY);
        if (decision === 'disarm') {
          disarmTouchMove();
        } else if (decision && tev.cancelable) {
          tev.preventDefault();
        }
      },
      { passive: false, signal: ctrl.signal },
    );
    const stop = (): void => disarmTouchMove();
    el.addEventListener('touchend', stop, { passive: true, signal: ctrl.signal });
    el.addEventListener('touchcancel', stop, { passive: true, signal: ctrl.signal });
  };

  el.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      // Second touch finger immediately preempts an uncommitted single-finger drag.
      if (activeId !== -1) {
        if (!locked && ev.pointerType === 'touch' && ev.pointerId !== activeId) {
          teardownSession(false);
        }
        return;
      }
      if (!ev.isPrimary) return;
      if (ev.pointerType === 'mouse' ? ev.button !== 0 : ev.button > 0) return;

      const pt = normalizePointer(ev.pointerType);
      const vw = viewportWidthOf(el);
      const isRtl = isRtlElement(el);

      // Conflict matrix: 0..16px passes straight through to OS edge-back; edge-back owns 16..32px inline-start.
      if (role === 'edge-back') {
        const inlineStartDist = isRtl && vw > 0 ? vw - ev.clientX : ev.clientX;
        if (inlineStartDist < OS_EDGE_GUARD_PX || inlineStartDist > APP_EDGE_BACK_MAX_PX) {
          return;
        }
      } else if (pt === 'touch' && role !== 'splitter' && isInOsEdgeGuard(ev.clientX, vw)) {
        return;
      }

      // Root PTR disabled inside modal sheets, dialogs, and drawers.
      if (role === 'ptr' && el.closest(OVERLAY_PTR_BLOCK_SELECTOR)) return;

      // No mid-gesture scroll -> sheet handoff: scrollable sheet content only arms at scrollTop <= 0.
      const canScroll = role === 'sheet' && el.scrollHeight > el.clientHeight + 1;
      const atTop = el.scrollTop <= 0;
      if (role === 'sheet' && canScroll && !atTop) return;
      if (role === 'ptr' && !atTop) return;

      if (opts.canStart && !opts.canStart(ev)) return;

      activeId = ev.pointerId;
      locked = false;
      pType = pt;
      rtl = isRtl;
      startX = ev.clientX;
      startY = ev.clientY;
      lockX = ev.clientX;
      lockY = ev.clientY;
      lastX = ev.clientX;
      lastY = ev.clientY;
      lastTime = ev.timeStamp;
      vx = 0;
      vy = 0;
      hasVelocitySample = false;
      sheetCanScroll = canScroll;
      sheetStartedAtTop = atTop;

      const slop = pt === 'touch' ? TOUCH_SLOP_PX : FINE_SLOP_PX;

      // Non-passive touchmove arms strictly at overscroll/PTR/sheet scrollTop <= 0 boundaries (ui/SPEC.md §3.1).
      if (pt === 'touch' && (role === 'sheet' || role === 'ptr') && atTop) {
        armBoundaryTouchMove((tx, ty) => {
          if (locked) return true;
          const dx = tx - startX;
          const dy = ty - startY;
          if (Math.hypot(dx, dy) < slop) return false;
          return dy > 0 && Math.abs(dy) > Math.abs(dx) ? true : 'disarm';
        });
      }

      const ctrl = new AbortController();
      sessionCtrl = ctrl;
      const trackOpts: AddEventListenerOptions = { passive: true, signal: ctrl.signal };

      globalTarget.addEventListener(
        'pointermove',
        (raw: Event) => {
          const move = raw as PointerEvent;
          if (move.pointerId !== activeId) return;

          if (!locked) {
            const rawDx = move.clientX - startX;
            const rawDy = move.clientY - startY;
            const dist = Math.hypot(rawDx, rawDy);
            if (dist < slop) return;

            if (role === 'swipe-row' || role === 'edge-back') {
              const inlineDelta = rtl ? -rawDx : rawDx;
              if (Math.abs(rawDx) <= SWIPE_RATIO * Math.abs(rawDy) || (role === 'edge-back' && inlineDelta <= 0)) {
                teardownSession(false);
                return;
              }
            } else if ((role === 'sheet' && sheetCanScroll) || role === 'ptr') {
              // Pulling upward scrolls content natively; never hands back mid-gesture.
              if (!sheetStartedAtTop || rawDy <= 0 || Math.abs(rawDy) <= Math.abs(rawDx)) {
                teardownSession(false);
                return;
              }
            } else if (axis === 'x' && Math.abs(rawDx) < Math.abs(rawDy) && role !== 'splitter') {
              teardownSession(false);
              return;
            } else if (axis === 'y' && Math.abs(rawDy) < Math.abs(rawDx) && role !== 'splitter') {
              teardownSession(false);
              return;
            }

            locked = true;
            lockX = move.clientX;
            lockY = move.clientY;
            const dt0 = move.timeStamp - lastTime;
            if (dt0 > 0 && dt0 <= VELOCITY_TAU_MS * 2) {
              vx = rawDx / dt0;
              vy = rawDy / dt0;
              hasVelocitySample = true;
            }
            lastX = move.clientX;
            lastY = move.clientY;
            lastTime = move.timeStamp;
            capturePointer(el, activeId);
            emit('start', move.clientX, move.clientY, vx, vy);
            return;
          }

          const dt = move.timeStamp - lastTime;
          if (dt > 0) {
            const instVx = (move.clientX - lastX) / dt;
            const instVy = (move.clientY - lastY) / dt;
            if (!hasVelocitySample) {
              vx = instVx;
              vy = instVy;
              hasVelocitySample = true;
            } else {
              const alpha = 1 - Math.exp(-dt / VELOCITY_TAU_MS);
              vx += alpha * (instVx - vx);
              vy += alpha * (instVy - vy);
            }
            lastTime = move.timeStamp;
          }
          lastX = move.clientX;
          lastY = move.clientY;
          emit('move', move.clientX, move.clientY, vx, vy);
        },
        trackOpts,
      );

      globalTarget.addEventListener(
        'pointerup',
        (raw: Event) => {
          const up = raw as PointerEvent;
          if (up.pointerId !== activeId) return;
          if (!locked) {
            teardownSession(false);
            return;
          }
          const dt = up.timeStamp - lastTime;
          let endVx = vx;
          let endVy = vy;
          if (dt > STALE_VELOCITY_MS) {
            const decay = Math.exp(-(dt - STALE_VELOCITY_MS) / (VELOCITY_TAU_MS * 0.5));
            endVx *= decay;
            endVy *= decay;
            if (Math.abs(endVx) < 0.01) endVx = 0;
            if (Math.abs(endVy) < 0.01) endVy = 0;
          } else if (dt > 0 && (up.clientX !== lastX || up.clientY !== lastY)) {
            const alpha = 1 - Math.exp(-dt / VELOCITY_TAU_MS);
            endVx += alpha * ((up.clientX - lastX) / dt - endVx);
            endVy += alpha * ((up.clientY - lastY) / dt - endVy);
          }
          teardownSession(true);
          emit('end', up.clientX, up.clientY, endVx, endVy);
        },
        trackOpts,
      );

      bindPointerCancel(globalTarget, el, win, doc, ctrl.signal, (id) => id === activeId, cancelSession);
    },
    { passive: true, signal },
  );

  signal.addEventListener(
    'abort',
    () => {
      preemptSet.delete(onPinchPreempt);
      cancelSession();
    },
    { once: true },
  );
}

export function attachPinchPan(el: HTMLElement, opts: PinchPanOptions): void {
  const { signal } = opts;
  if (signal.aborted) return;

  const minScale = opts.minScale ?? 0.25;
  const maxScale = Math.max(minScale, opts.maxScale ?? 8);
  applyStaticStyle(el, 'touchAction', 'none', signal);

  const doc = el.ownerDocument;
  const win = doc.defaultView;
  const globalTarget: EventTarget = win ?? doc;

  const pointers = new Map<number, { x: number; y: number }>();
  let sessionCtrl: AbortController | null = null;
  let tx = 0;
  let ty = 0;
  let scale = 1;
  let anchorMidX = 0;
  let anchorMidY = 0;
  let anchorDist = 0;
  let anchorTx = 0;
  let anchorTy = 0;
  let anchorScale = 1;

  const emitTransform = (active: boolean): void => {
    opts.onTransform({
      x: tx === 0 ? 0 : tx,
      y: ty === 0 ? 0 : ty,
      scale,
      active,
    });
  };

  const reanchor = (): void => {
    const [a, b] = pointers.values();
    if (a && !b) {
      anchorMidX = a.x;
      anchorMidY = a.y;
      anchorDist = 0;
      anchorTx = tx;
      anchorTy = ty;
      anchorScale = scale;
    } else if (a && b) {
      anchorMidX = (a.x + b.x) * 0.5;
      anchorMidY = (a.y + b.y) * 0.5;
      anchorDist = Math.max(1, Math.hypot(b.x - a.x, b.y - a.y));
      anchorTx = tx;
      anchorTy = ty;
      anchorScale = scale;
    }
  };

  const stopAll = (emitEnd: boolean): void => {
    const wasActive = pointers.size > 0;
    for (const id of pointers.keys()) dropCapture(el, id);
    pointers.clear();
    if (sessionCtrl !== null) {
      const c = sessionCtrl;
      sessionCtrl = null;
      c.abort();
    }
    if (emitEnd && wasActive) emitTransform(false);
  };

  const ensureSessionListeners = (): void => {
    if (sessionCtrl !== null) return;
    const ctrl = new AbortController();
    sessionCtrl = ctrl;
    const trackOpts: AddEventListenerOptions = { passive: true, signal: ctrl.signal };

    globalTarget.addEventListener(
      'pointermove',
      (raw: Event) => {
        const move = raw as PointerEvent;
        const pt = pointers.get(move.pointerId);
        if (!pt) return;
        pt.x = move.clientX;
        pt.y = move.clientY;
        const [a, b] = pointers.values();
        if (a && !b) {
          tx = anchorTx + (a.x - anchorMidX);
          ty = anchorTy + (a.y - anchorMidY);
        } else if (a && b) {
          const midX = (a.x + b.x) * 0.5;
          const midY = (a.y + b.y) * 0.5;
          const dist = Math.max(1, Math.hypot(b.x - a.x, b.y - a.y));
          const nextScale = Math.min(maxScale, Math.max(minScale, anchorScale * (dist / anchorDist)));
          const ratio = nextScale / anchorScale;
          const rect = el.getBoundingClientRect();
          scale = nextScale;
          tx = midX - rect.left - (anchorMidX - rect.left - anchorTx) * ratio;
          ty = midY - rect.top - (anchorMidY - rect.top - anchorTy) * ratio;
        }
        emitTransform(true);
      },
      trackOpts,
    );

    globalTarget.addEventListener(
      'pointerup',
      (raw: Event) => {
        const id = (raw as PointerEvent).pointerId;
        if (!pointers.delete(id)) return;
        dropCapture(el, id);
        if (pointers.size === 0) {
          if (sessionCtrl !== null) {
            const c = sessionCtrl;
            sessionCtrl = null;
            c.abort();
          }
          emitTransform(false);
        } else {
          reanchor();
        }
      },
      trackOpts,
    );
    bindPointerCancel(globalTarget, el, win, doc, ctrl.signal, (id) => pointers.has(id), () => stopAll(true));
  };

  el.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse' && ev.button !== 0) return;
      if (ev.pointerType === 'touch' && pointers.size === 0 && isInOsEdgeGuard(ev.clientX, viewportWidthOf(el))) {
        return;
      }
      if (pointers.size >= 2) return;
      pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
      capturePointer(el, ev.pointerId);
      if (pointers.size === 2) notifyPinchPreempt(el);
      reanchor();
      ensureSessionListeners();
      emitTransform(true);
    },
    { passive: true, signal },
  );

  signal.addEventListener('abort', () => stopAll(false), { once: true });
}

export function attachOverscroll(scroller: HTMLElement, opts: OverscrollOptions): void {
  const { signal } = opts;
  if (signal.aborted) return;

  const axis = opts.axis ?? 'y';
  const ptr = opts.pullToRefresh;
  const threshold = ptr?.threshold ?? DEFAULT_PTR_THRESHOLD_PX;
  const doc = scroller.ownerDocument;
  const win = doc.defaultView;

  applyStaticStyle(scroller, 'touchAction', axis === 'x' ? 'pan-x' : 'pan-y', signal);
  applyStaticStyle(scroller, 'overscrollBehavior', 'contain', signal);

  const inertia = createWheelInertiaFilter();
  let touchCtrl: AbortController | null = null;
  let wheelResetTimer: ReturnType<typeof setTimeout> | null = null;
  let wheelPull = 0;
  let wheelPullSteps = 0;
  let activeOffset = 0;
  let savedTransform: string | null = null;
  let savedWillChange: string | null = null;
  let refreshing = false;

  const isInlineRtl = (): boolean => axis === 'x' && isRtlElement(scroller);
  const scrollPos = (): number => (axis === 'x' ? Math.abs(scroller.scrollLeft) : scroller.scrollTop);
  const maxScroll = (): number =>
    axis === 'x'
      ? Math.max(0, scroller.scrollWidth - scroller.clientWidth)
      : Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  const dimension = (): number =>
    Math.max(1, axis === 'x' ? scroller.clientWidth || 320 : scroller.clientHeight || 320);
  const isPtrAllowed = (): boolean => Boolean(ptr) && !scroller.closest(OVERLAY_PTR_BLOCK_SELECTOR);

  const setVisualOffset = (px: number): void => {
    const effective = prefersReduced(scroller) ? 0 : px;
    if (effective === activeOffset) return;
    activeOffset = effective;
    if (effective === 0) {
      scroller.style.transform = savedTransform ?? '';
      scroller.style.willChange = savedWillChange ?? '';
      savedTransform = null;
      savedWillChange = null;
      scroller.removeAttribute('data-overscroll');
    } else {
      if (savedTransform === null) {
        savedTransform = scroller.style.transform;
        savedWillChange = scroller.style.willChange;
      }
      scroller.style.willChange = 'transform';
      const physX = isInlineRtl() ? -effective : effective;
      scroller.style.transform =
        axis === 'x' ? `translate3d(${physX}px, 0, 0)` : `translate3d(0, ${effective}px, 0)`;
      scroller.setAttribute('data-overscroll', effective > 0 ? 'start' : 'end');
    }
  };

  const triggerRefresh = (): void => {
    if (!ptr || refreshing || !isPtrAllowed()) return;
    refreshing = true;
    scroller.setAttribute('data-refreshing', '');
    void Promise.resolve()
      .then(() => ptr.onRefresh())
      .finally(() => {
        refreshing = false;
        if (!signal.aborted) {
          scroller.removeAttribute('data-refreshing');
        }
      });
  };

  const disarmTouch = (): void => {
    if (touchCtrl !== null) {
      const c = touchCtrl;
      touchCtrl = null;
      c.abort();
    }
    setVisualOffset(0);
  };

  // Resting touchstart is passive; non-passive touchmove attaches ONLY while boundary-armed.
  scroller.addEventListener(
    'touchstart',
    (ev: TouchEvent) => {
      disarmTouch();
      if (ev.touches.length !== 1) return;
      const t0 = ev.touches[0]!;
      if (isInOsEdgeGuard(t0.clientX, viewportWidthOf(scroller))) return;

      const pos = scrollPos();
      const max = maxScroll();
      const atStart = pos <= 0;
      const atEnd = pos >= max;
      if (!atStart && !atEnd) return;

      const startX = t0.clientX;
      const startY = t0.clientY;
      const rtlSign = isInlineRtl() ? -1 : 1;
      let pulling = false;
      let rawPull = 0;

      const ctrl = new AbortController();
      touchCtrl = ctrl;

      scroller.addEventListener(
        'touchmove',
        (move: TouchEvent) => {
          if (move.touches.length !== 1) {
            disarmTouch();
            return;
          }
          const t = move.touches[0]!;
          const dx = t.clientX - startX;
          const dy = t.clientY - startY;
          const primary = axis === 'x' ? dx * rtlSign : dy;
          const cross = axis === 'x' ? dy : dx;

          if (!pulling) {
            if (Math.hypot(primary, cross) < TOUCH_SLOP_PX) return;
            const pastStart = atStart && primary > 0;
            const pastEnd = atEnd && primary < 0;
            if (Math.abs(primary) <= Math.abs(cross) || (!pastStart && !pastEnd)) {
              // Moving into normal scroll content or cross-axis: detach non-passive handler immediately.
              disarmTouch();
              return;
            }
            pulling = true;
          }

          if ((atStart && primary > 0) || (atEnd && primary < 0)) {
            if (move.cancelable) move.preventDefault();
            rawPull = primary > 0 ? Math.max(0, primary - TOUCH_SLOP_PX) : Math.min(0, primary + TOUCH_SLOP_PX);
            setVisualOffset(rubberBand(rawPull, dimension()));
          } else {
            rawPull = 0;
            setVisualOffset(0);
          }
        },
        { passive: false, signal: ctrl.signal },
      );

      scroller.addEventListener(
        'touchend',
        () => {
          const finalPull = rawPull;
          disarmTouch();
          if (finalPull >= threshold && isPtrAllowed()) {
            triggerRefresh();
          }
        },
        { passive: true, signal: ctrl.signal },
      );

      scroller.addEventListener('touchcancel', disarmTouch, { passive: true, signal: ctrl.signal });
      bindWindowCancel(win, doc, ctrl.signal, disarmTouch);
    },
    { passive: true, signal },
  );

  // Passive wheel observer ignores OS momentum tails and single discrete mouse-wheel notches.
  scroller.addEventListener(
    'wheel',
    (ev: WheelEvent) => {
      const raw = axis === 'x' ? (isInlineRtl() ? -ev.deltaX : ev.deltaX) : ev.deltaY;
      if (raw === 0) return;
      const scale = ev.deltaMode === 1 ? 16 : ev.deltaMode === 2 ? dimension() : 1;
      const delta = raw * scale;
      if (inertia.isInertia(delta, ev.timeStamp)) return;
      if (ev.deltaMode === 0 && scrollPos() <= 0 && delta < 0) {
        wheelPull += -delta;
        wheelPullSteps += 1;
        setVisualOffset(rubberBand(wheelPull, dimension()));
        if (wheelPullSteps >= 2 && wheelPull >= threshold && isPtrAllowed()) {
          wheelPull = 0;
          wheelPullSteps = 0;
          triggerRefresh();
        }
        if (wheelResetTimer !== null) clearTimeout(wheelResetTimer);
        wheelResetTimer = setTimeout(() => {
          wheelResetTimer = null;
          wheelPull = 0;
          wheelPullSteps = 0;
          setVisualOffset(0);
        }, INERTIA_GAP_MS);
      } else if (wheelPull > 0) {
        wheelPull = 0;
        wheelPullSteps = 0;
        setVisualOffset(0);
      }
    },
    { passive: true, signal },
  );

  signal.addEventListener(
    'abort',
    () => {
      if (wheelResetTimer !== null) {
        clearTimeout(wheelResetTimer);
        wheelResetTimer = null;
      }
      wheelPull = 0;
      inertia.reset();
      disarmTouch();
      scroller.removeAttribute('data-refreshing');
    },
    { once: true },
  );
}

/** Long-press recognizer with pointer-type move-slop cancel and zero non-passive touch listeners. */
export function attachLongPress(el: HTMLElement, opts: LongPressOptions): void {
  const { signal } = opts;
  if (signal.aborted) return;

  const delayMs = Math.max(0, opts.delayMs ?? DEFAULT_LONG_PRESS_MS);
  const doc = el.ownerDocument;
  const win = doc.defaultView;
  const globalTarget: EventTarget = win ?? doc;

  let timer: ReturnType<typeof setTimeout> | null = null;
  let trackCtrl: AbortController | null = null;
  let activeId = -1;
  let fired = false;

  const clear = (notifyCancel: boolean): void => {
    const wasPending = timer !== null && !fired;
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    activeId = -1;
    fired = false;
    if (trackCtrl !== null) {
      const c = trackCtrl;
      trackCtrl = null;
      c.abort();
    }
    if (notifyCancel && wasPending) {
      opts.onCancel?.();
    }
  };

  el.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      if (activeId !== -1 || !ev.isPrimary) return;
      if (ev.pointerType === 'mouse' ? ev.button !== 0 : ev.button > 0) return;
      const pt = normalizePointer(ev.pointerType);
      if (pt === 'touch' && isInOsEdgeGuard(ev.clientX, viewportWidthOf(el))) return;

      const startX = ev.clientX;
      const startY = ev.clientY;
      const slop = pt === 'touch' ? TOUCH_SLOP_PX : FINE_SLOP_PX;
      activeId = ev.pointerId;
      fired = false;

      const ctrl = new AbortController();
      trackCtrl = ctrl;
      const trackOpts: AddEventListenerOptions = { passive: true, signal: ctrl.signal };

      timer = setTimeout(() => {
        timer = null;
        fired = true;
        opts.onLongPress({ target: el, clientX: startX, clientY: startY, pointerType: pt });
        clear(false);
      }, delayMs);

      globalTarget.addEventListener(
        'pointermove',
        (raw: Event) => {
          const move = raw as PointerEvent;
          if (move.pointerId !== activeId) return;
          if (Math.hypot(move.clientX - startX, move.clientY - startY) > slop) {
            clear(true);
          }
        },
        trackOpts,
      );
      globalTarget.addEventListener(
        'pointerup',
        (raw: Event) => {
          if ((raw as PointerEvent).pointerId === activeId) clear(true);
        },
        trackOpts,
      );
      globalTarget.addEventListener(
        'scroll',
        (sev: Event) => {
          const t = sev.target;
          if (t === doc || t === win || (t instanceof Node && t.contains(el))) clear(true);
        },
        { capture: true, passive: true, signal: ctrl.signal },
      );
      bindPointerCancel(globalTarget, el, win, doc, ctrl.signal, (id) => id === activeId, () => clear(true));
    },
    { passive: true, signal },
  );

  signal.addEventListener('abort', () => clear(false), { once: true });
}
