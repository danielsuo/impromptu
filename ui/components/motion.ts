/** Motion enter preset identifiers for Linear-style WAAPI transitions. */
export type MotionEnterPreset =
  | 'fade'
  | 'pop'
  | 'modal'
  | 'drawer'
  | 'sheet'
  | 'scrim'
  | 'toast'
  | 'slide-forward'
  | 'slide-back'
  | 'item';

/** Motion dismiss preset identifiers for exit-before-hide/remove animations. */
export type MotionDismissPreset =
  | 'fade'
  | 'pop'
  | 'modal'
  | 'drawer'
  | 'sheet'
  | 'scrim'
  | 'toast'
  | 'slide-forward'
  | 'slide-back';

/** Result returned by motion helpers once completed or interrupted. */
export interface MotionResult {
  finished: boolean;
  cancelled: boolean;
}

/** Optional overrides for enter/dismiss animations. */
export interface MotionAnimateOpts {
  durationMs?: number;
  delayMs?: number;
  easing?: string;
  direction?: 'up' | 'down' | 'left' | 'right';
  distancePx?: number;
  unhide?: boolean;
  keyframes?: Keyframe[];
}

/** Options for smooth, interruptible container scrolling. */
export interface MotionScrollOpts {
  top?: number;
  left?: number;
  durationMs?: number;
  onCancel?: () => void;
  onFinish?: () => void;
}

/** Options for smooth accordion / inline-form height transitions. */
export interface MotionHeightOpts {
  durationMs?: number;
  easing?: string;
  hiddenClass?: string;
  onComplete?: () => void;
}

/** Supported icon micro-animation presets for header/toolbar triggers. */
export type MotionIconKind =
  | 'gear-spin'
  | 'bug-scurry'
  | 'refresh-spin'
  | 'icon-swap'
  | 'nudge';

/** Configuration options for `animateIconAction`. */
export interface MotionIconOpts {
  mode?: 'once' | 'busy';
  minDurationMs?: number;
  direction?: 'left' | 'right' | 'up' | 'down';
}

/** Active icon animation handle returned by `animateIconAction`. */
export interface MotionIconHandle {
  stop: () => void;
  cancel: () => void;
  readonly active: boolean;
}

/** Configuration options for `attachSlidingIndicator`. */
export interface SlidingIndicatorOpts {
  container: HTMLElement;
  host?: HTMLElement;
  activeSelector: string;
  mode?: 'underline' | 'pill';
  indicatorClass?: string;
}

/** Handle returned by `attachSlidingIndicator` for tab & pill strips. */
export interface SlidingIndicatorHandle {
  readonly element: HTMLSpanElement;
  sync: (instant?: boolean) => void;
  scheduleSync?: (instant?: boolean) => void;
  setProgress: (
    fromEl: HTMLElement | null,
    toEl: HTMLElement | null,
    t: number,
  ) => void;
  destroy: () => void;
}

/** Configuration options for `attachSwipePager`. */
export interface SwipePagerOpts {
  surface: HTMLElement;
  getTrack: () => HTMLElement | null;
  canSwipe: (dir: -1 | 1) => boolean;
  isEnabled?: () => boolean;
  onProgress?: (fraction: number, dir: -1 | 1, offsetPx: number) => void;
  onCommit: (dir: -1 | 1, remainingPx: number) => void;
  onCancel?: () => void;
  commitRatio?: number;
  minCommitPx?: number;
  velocityCommitPxPerMs?: number;
  axisSlopPx?: number;
  maxRubberBandPx?: number;
  edgeGuardPx?: number;
}

/** Cleanup & cancellation handle returned by `attachSwipePager`. */
export interface SwipePagerHandle {
  destroy: () => void;
  cancel: () => void;
}

/** Configuration options for `attachSheetDrag` bottom-sheet drag-to-dismiss. */
export interface SheetDragOpts {
  surface: HTMLElement;
  getSheet: () => HTMLElement | null;
  getScrim?: () => HTMLElement | null;
  isEnabled?: () => boolean;
  onProgress?: (fraction: number, offsetPx: number) => void;
  onDismiss: (offsetPx: number) => void;
  onCancel?: () => void;
  commitRatio?: number;
  minCommitPx?: number;
  velocityCommitPxPerMs?: number;
  axisSlopPx?: number;
  maxUpwardPx?: number;
}

/** Cleanup & cancellation handle returned by `attachSheetDrag`. */
export interface SheetDragHandle {
  destroy: () => void;
  cancel: () => void;
}

/** Configuration options for compositor-only `animateFlip`. */
export interface MotionFlipOpts {
  durationMs?: number;
  easing?: string;
  scale?: boolean;
}

/** Public motion library contract exposed on `IMP_COMPONENTS.motion`. */
export interface ImpMotionApi {
  readonly easing: typeof MOTION_EASING;
  readonly duration: typeof MOTION_DURATION;
  prefersReducedMotion: () => boolean;
  cancelMotion: (el: HTMLElement | null | undefined) => void;
  animateEnter: (
    el: HTMLElement | null | undefined,
    preset?: MotionEnterPreset,
    opts?: MotionAnimateOpts,
  ) => Promise<MotionResult>;
  animateDismiss: (
    el: HTMLElement | null | undefined,
    preset?: MotionDismissPreset,
    onComplete?: () => void,
    opts?: MotionAnimateOpts,
  ) => Promise<MotionResult>;
  animateHeight: (
    el: HTMLElement | null | undefined,
    expand: boolean,
    opts?: MotionHeightOpts,
  ) => Promise<MotionResult>;
  animateScroll: (
    scroller: HTMLElement | null | undefined,
    opts: MotionScrollOpts,
  ) => Promise<MotionResult>;
  cancelScroll: (scroller: HTMLElement | null | undefined) => void;
  animateIconAction: (
    el: Element | null | undefined,
    kind: MotionIconKind,
    opts?: MotionIconOpts,
  ) => MotionIconHandle;
  attachSlidingIndicator: (opts: SlidingIndicatorOpts) => SlidingIndicatorHandle;
  attachSwipePager: (opts: SwipePagerOpts) => SwipePagerHandle;
  attachSheetDrag: (opts: SheetDragOpts) => SheetDragHandle;
  animateFlip: (
    elements: HTMLElement | readonly HTMLElement[],
    mutate: () => void,
    opts?: MotionFlipOpts,
  ) => Promise<MotionResult>;
}

/** Canonical Linear-calibrated easing curves and CSS `linear()` springs. */
export const MOTION_EASING = {
  springLinear:
    'linear(0, 0.008, 0.031, 0.068, 0.118, 0.178, 0.246, 0.319, 0.395, 0.471, 0.546, 0.618, 0.685, 0.747, 0.802, 0.851, 0.893, 0.928, 0.956, 0.979, 0.996, 1.007, 1.014, 1.017, 1.016, 1.014, 1.01, 1.006, 1.003, 1.001, 1)',
  springSettled:
    'linear(0, 0.01, 0.039, 0.084, 0.141, 0.207, 0.278, 0.351, 0.425, 0.498, 0.568, 0.635, 0.697, 0.753, 0.804, 0.849, 0.888, 0.921, 0.948, 0.969, 0.985, 0.995, 1.001, 1.003, 1.003, 1.002, 1.001, 1)',
  easeOut: 'cubic-bezier(0.16, 1, 0.3, 1)',
  easeDrawer: 'cubic-bezier(0.22, 1, 0.36, 1)',
  easeIn: 'cubic-bezier(0.4, 0, 1, 1)',
} as const;

/** Canonical durations in milliseconds. */
export const MOTION_DURATION = {
  instant: 80,
  fast: 140,
  enter: 190,
  exit: 130,
  panel: 210,
  toast: 210,
  spring: 220,
} as const;

interface ActiveMotionRecord {
  anim: Animation;
  cancel: () => void;
}

interface ScrollAnimRecord {
  rafId: number;
  cleanup: () => void;
}

interface RunWaapiOpts {
  duration: number;
  delay?: number;
  easing: string;
  fill?: FillMode;
  leaving?: boolean;
  cancelForwardsOnSettle?: boolean;
  onCleanup?: () => void;
  onComplete?: () => void;
}

const motionGenMap = new WeakMap<HTMLElement, number>();
const motionActiveMap = new WeakMap<HTMLElement, ActiveMotionRecord>();
const scrollAnimMap = new WeakMap<HTMLElement, ScrollAnimRecord>();

/**
 * Increment and return the per-element motion generation counter.
 * @param {!HTMLElement} el Target element.
 * @return {number} Updated generation ID.
 */
function nextMotionGen(el: HTMLElement): number {
  const next = (motionGenMap.get(el) ?? 0) + 1;
  motionGenMap.set(el, next);
  return next;
}

/**
 * Return true when an element opts out of motion or reduced motion is active.
 * @param {!HTMLElement} el Target element.
 * @return {boolean} Whether motion should complete instantaneously.
 */
function isMotionInstant(el: HTMLElement): boolean {
  return el.dataset.motionGate === 'instant' || prefersReducedMotion();
}

/**
 * Clear in-flight leaving markers from an element.
 * @param {!HTMLElement} el Target element.
 */
function clearLeavingFlags(el: HTMLElement): void {
  delete el.dataset.motionLeaving;
  el.classList.remove('is-leaving');
}

/**
 * Return true when user or document requests reduced motion.
 * @return {boolean} True when reduced motion is preferred.
 */
export function prefersReducedMotion(): boolean {
  if (typeof document !== 'undefined' && document.documentElement?.dataset.motionReduced === '1') {
    return true;
  }
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    try {
      return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    } catch {
      return false;
    }
  }
  return false;
}

/** Cancel any in-flight WAAPI motion on an element without firing stale dismiss callbacks. */
export function cancelMotion(el: HTMLElement | null | undefined): void {
  if (!el) return;
  nextMotionGen(el);
  const active = motionActiveMap.get(el);
  if (active) {
    motionActiveMap.delete(el);
    try {
      active.anim.cancel();
    } catch {
      // Ignore cancel errors on detached elements.
    }
    active.cancel();
  }
  clearLeavingFlags(el);
}

/**
 * Execute a WAAPI animation with generation-guarded cancellation and cleanup.
 * @param {!HTMLElement} el Target element.
 * @param {!Array<!Keyframe>} keyframes WAAPI keyframes.
 * @param {!Object} opts Animation execution options.
 * @return {!Promise<!MotionResult>} Promise resolving on settle or cancel.
 */
function runWaapiAnimation(
  el: HTMLElement,
  keyframes: Keyframe[],
  opts: RunWaapiOpts,
): Promise<MotionResult> {
  cancelMotion(el);
  if (opts.leaving) {
    el.dataset.motionLeaving = '1';
    el.classList.add('is-leaving');
  }
  if (isMotionInstant(el) || typeof el.animate !== 'function') {
    clearLeavingFlags(el);
    opts.onCleanup?.();
    opts.onComplete?.();
    return Promise.resolve({ finished: true, cancelled: false });
  }

  const gen = nextMotionGen(el);
  const delay = opts.delay ?? 0;
  let anim: Animation;
  try {
    anim = el.animate(keyframes, {
      duration: opts.duration,
      delay,
      easing: opts.easing,
      fill: opts.fill ?? 'none',
    });
  } catch {
    clearLeavingFlags(el);
    opts.onCleanup?.();
    opts.onComplete?.();
    return Promise.resolve({ finished: true, cancelled: false });
  }

  return new Promise<MotionResult>((resolve) => {
    let settled = false;
    let fallbackTimer = 0;
    const finish = (cancelled: boolean): void => {
      if (settled) return;
      settled = true;
      if (fallbackTimer) window.clearTimeout(fallbackTimer);
      if (motionActiveMap.get(el)?.anim === anim) {
        motionActiveMap.delete(el);
      }
      if (opts.cancelForwardsOnSettle) {
        try {
          anim.cancel();
        } catch {
          // Ignore cancel errors.
        }
      }
      clearLeavingFlags(el);
      opts.onCleanup?.();
      if (!cancelled && motionGenMap.get(el) === gen) {
        opts.onComplete?.();
        resolve({ finished: true, cancelled: false });
      } else {
        resolve({ finished: false, cancelled: true });
      }
    };
    motionActiveMap.set(el, { anim, cancel: () => finish(true) });
    fallbackTimer = window.setTimeout(
      () => finish(motionGenMap.get(el) !== gen),
      opts.duration + delay + 90,
    );
    anim.finished.then(
      () => finish(motionGenMap.get(el) !== gen),
      () => finish(true),
    );
  });
}

/**
 * Resolve keyframes, duration, and easing for an entrance preset.
 * @param {string} preset Entrance preset identifier.
 * @param {!Object=} opts Optional overrides.
 * @return {!Object} Resolved WAAPI timing and keyframes.
 */
function resolveEnterSpec(
  preset: MotionEnterPreset,
  opts?: MotionAnimateOpts,
): { keyframes: Keyframe[]; duration: number; easing: string } {
  const dir = opts?.direction;
  const dist = opts?.distancePx;
  let keyframes: Keyframe[];
  let duration: number = MOTION_DURATION.enter;
  let easing: string = MOTION_EASING.springSettled;

  switch (preset) {
    case 'fade':
      keyframes = [{ opacity: 0 }, { opacity: 1 }];
      duration = MOTION_DURATION.fast;
      easing = MOTION_EASING.easeOut;
      break;
    case 'scrim':
      keyframes = [{ opacity: 0 }, { opacity: 1 }];
      duration = 170;
      easing = MOTION_EASING.easeOut;
      break;
    case 'pop': {
      const d = dist ?? 4;
      const ty = dir === 'up' ? d : dir === 'left' || dir === 'right' ? 0 : -d;
      const tx = dir === 'left' ? d : dir === 'right' ? -d : 0;
      keyframes = [
        { opacity: 0.65, transform: `translate3d(${tx}px, ${ty}px, 0) scale(0.97)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
      ];
      duration = 75;
      easing = MOTION_EASING.easeOut;
      break;
    }
    case 'modal': {
      const d = dist ?? 6;
      keyframes = [
        { opacity: 0, transform: `translate3d(0, ${d}px, 0) scale(0.97)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
      ];
      duration = 200;
      easing = MOTION_EASING.springSettled;
      break;
    }
    case 'drawer': {
      const fromX =
        dist !== undefined
          ? `${dir === 'left' ? -dist : dist}px`
          : dir === 'left'
            ? '-100%'
            : '100%';
      keyframes = [
        { opacity: 1, transform: `translate3d(${fromX}, 0, 0)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
      ];
      duration = MOTION_DURATION.panel;
      easing = MOTION_EASING.easeDrawer;
      break;
    }
    case 'sheet': {
      const fromY = dist !== undefined ? `${dist}px` : '36px';
      keyframes = [
        { opacity: 0, transform: `translate3d(0, ${fromY}, 0)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
      ];
      duration = MOTION_DURATION.spring;
      easing = MOTION_EASING.easeDrawer;
      break;
    }
    case 'toast': {
      const d = dist ?? 10;
      keyframes = [
        { opacity: 0, transform: `translate3d(0, ${d}px, 0) scale(0.97)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
      ];
      duration = MOTION_DURATION.toast;
      easing = MOTION_EASING.springLinear;
      break;
    }
    case 'slide-forward': {
      const d = dist ?? 14;
      keyframes = [
        { opacity: 0, transform: `translate3d(${d}px, 0, 0)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
      ];
      duration = MOTION_DURATION.panel;
      easing = MOTION_EASING.springSettled;
      break;
    }
    case 'slide-back': {
      const d = dist ?? 14;
      keyframes = [
        { opacity: 0, transform: `translate3d(-${d}px, 0, 0)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
      ];
      duration = MOTION_DURATION.panel;
      easing = MOTION_EASING.springSettled;
      break;
    }
    case 'item': {
      const d = dist ?? 5;
      keyframes = [
        { opacity: 0, transform: `translate3d(0, ${d}px, 0)` },
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
      ];
      duration = 180;
      easing = MOTION_EASING.easeOut;
      break;
    }
    default: {
      const exhaustive: never = preset;
      return exhaustive;
    }
  }

  return {
    keyframes: opts?.keyframes || keyframes,
    duration: opts?.durationMs ?? duration,
    easing: opts?.easing ?? easing,
  };
}

/**
 * Resolve keyframes, duration, and easing for a dismiss preset.
 * @param {string} preset Dismiss preset identifier.
 * @param {!Object=} opts Optional overrides.
 * @return {!Object} Resolved WAAPI timing and keyframes.
 */
function resolveDismissSpec(
  preset: MotionDismissPreset,
  opts?: MotionAnimateOpts,
): { keyframes: Keyframe[]; duration: number; easing: string } {
  const dir = opts?.direction;
  const dist = opts?.distancePx;
  let keyframes: Keyframe[];
  let duration: number = MOTION_DURATION.exit;
  const easing: string = MOTION_EASING.easeIn;

  switch (preset) {
    case 'fade':
      keyframes = [{ opacity: 1 }, { opacity: 0 }];
      duration = 120;
      break;
    case 'scrim':
      keyframes = [{ opacity: 1 }, { opacity: 0 }];
      duration = MOTION_DURATION.exit;
      break;
    case 'pop': {
      const d = dist ?? 3;
      const ty = dir === 'up' ? d : dir === 'left' || dir === 'right' ? 0 : -d;
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
        { opacity: 0, transform: `translate3d(0, ${ty}px, 0) scale(0.97)` },
      ];
      duration = 65;
      break;
    }
    case 'modal': {
      const d = dist ?? 5;
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
        { opacity: 0, transform: `translate3d(0, ${d}px, 0) scale(0.97)` },
      ];
      duration = MOTION_DURATION.exit;
      break;
    }
    case 'drawer': {
      const toX =
        dist !== undefined
          ? `${dir === 'left' ? -dist : dist}px`
          : dir === 'left'
            ? '-100%'
            : '100%';
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
        { opacity: 1, transform: `translate3d(${toX}, 0, 0)` },
      ];
      duration = MOTION_DURATION.fast;
      break;
    }
    case 'sheet': {
      const toY = dist !== undefined ? `${dist}px` : '44px';
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
        { opacity: 0, transform: `translate3d(0, ${toY}, 0)` },
      ];
      duration = MOTION_DURATION.fast;
      break;
    }
    case 'toast': {
      const d = dist ?? 10;
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0) scale(1)' },
        { opacity: 0, transform: `translate3d(0, ${d}px, 0) scale(0.96)` },
      ];
      duration = MOTION_DURATION.exit;
      break;
    }
    case 'slide-forward': {
      const d = dist ?? 10;
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
        { opacity: 0, transform: `translate3d(-${d}px, 0, 0)` },
      ];
      duration = 140;
      break;
    }
    case 'slide-back': {
      const d = dist ?? 10;
      keyframes = [
        { opacity: 1, transform: 'translate3d(0, 0, 0)' },
        { opacity: 0, transform: `translate3d(${d}px, 0, 0)` },
      ];
      duration = 140;
      break;
    }
    default: {
      const exhaustive: never = preset;
      return exhaustive;
    }
  }

  return {
    keyframes: opts?.keyframes || keyframes,
    duration: opts?.durationMs ?? duration,
    easing: opts?.easing ?? easing,
  };
}

/**
 * Play a Linear-style entrance animation on an element, cancelling any active motion first.
 * @param {?HTMLElement|undefined} el Target element.
 * @param {string=} preset Entrance preset identifier.
 * @param {!Object=} opts Optional motion overrides.
 * @return {!Promise<!MotionResult>} Promise resolving on settle or cancel.
 */
export function animateEnter(
  el: HTMLElement | null | undefined,
  preset: MotionEnterPreset = 'pop',
  opts?: MotionAnimateOpts,
): Promise<MotionResult> {
  if (!el) return Promise.resolve({ finished: false, cancelled: false });
  cancelMotion(el);
  if (opts?.unhide !== false && el.hidden) {
    el.hidden = false;
  }
  const spec = resolveEnterSpec(preset, opts);
  return runWaapiAnimation(el, spec.keyframes, {
    duration: spec.duration,
    delay: opts?.delayMs,
    easing: spec.easing,
    fill: 'none',
  });
}

/**
 * Play a Linear-style exit animation before hiding or removing an element.
 * Aborts `onComplete` cleanly if `animateEnter` or `cancelMotion` interrupts mid-flight.
 * @param {?HTMLElement|undefined} el Target element.
 * @param {string=} preset Dismiss preset identifier.
 * @param {function(): void=} onComplete Completion callback when not cancelled.
 * @param {!Object=} opts Optional motion overrides.
 * @return {!Promise<!MotionResult>} Promise resolving on settle or cancel.
 */
export function animateDismiss(
  el: HTMLElement | null | undefined,
  preset: MotionDismissPreset = 'pop',
  onComplete?: () => void,
  opts?: MotionAnimateOpts,
): Promise<MotionResult> {
  if (!el) {
    onComplete?.();
    return Promise.resolve({ finished: false, cancelled: false });
  }
  const spec = resolveDismissSpec(preset, opts);
  return runWaapiAnimation(el, spec.keyframes, {
    duration: spec.duration,
    delay: opts?.delayMs,
    easing: spec.easing,
    fill: 'forwards',
    leaving: true,
    cancelForwardsOnSettle: true,
    onComplete,
  });
}

/**
 * Apply either a CSS hidden class or the native `[hidden]` attribute.
 * @param {!HTMLElement} el Target element.
 * @param {boolean} hidden Whether the element should be hidden.
 * @param {string=} hiddenClass Optional CSS class name for hidden state.
 */
function applyHeightHidden(el: HTMLElement, hidden: boolean, hiddenClass?: string): void {
  if (hiddenClass) {
    el.classList.toggle(hiddenClass, hidden);
    el.hidden = false;
  } else {
    el.hidden = hidden;
  }
}

/**
 * Smoothly expand or collapse an element's height + opacity.
 * @param {?HTMLElement|undefined} el Target element.
 * @param {boolean} expand True to expand, false to collapse.
 * @param {!Object=} opts Optional height transition options.
 * @return {!Promise<!MotionResult>} Promise resolving on settle or cancel.
 */
export function animateHeight(
  el: HTMLElement | null | undefined,
  expand: boolean,
  opts?: MotionHeightOpts,
): Promise<MotionResult> {
  if (!el) {
    opts?.onComplete?.();
    return Promise.resolve({ finished: false, cancelled: false });
  }
  const hc = opts?.hiddenClass;
  const isCurrentlyHidden = hc ? el.classList.contains(hc) : el.hidden;
  const measuredBeforeCancel = isCurrentlyHidden ? 0 : el.getBoundingClientRect().height;
  cancelMotion(el);
  el.style.height = '';
  el.style.overflow = '';

  if (isMotionInstant(el) || typeof el.animate !== 'function') {
    applyHeightHidden(el, !expand, hc);
    opts?.onComplete?.();
    return Promise.resolve({ finished: true, cancelled: false });
  }

  let startH = 0;
  let endH = 0;
  let startOp = 0;
  let endOp = 1;

  if (expand) {
    applyHeightHidden(el, false, hc);
    startH = measuredBeforeCancel > 0 ? measuredBeforeCancel : 0;
    endH = el.scrollHeight;
    startOp = startH > 0 ? 0.6 : 0;
    endOp = 1;
  } else {
    if (isCurrentlyHidden) {
      opts?.onComplete?.();
      return Promise.resolve({ finished: true, cancelled: false });
    }
    startH = measuredBeforeCancel > 0 ? measuredBeforeCancel : el.scrollHeight;
    endH = 0;
    startOp = 1;
    endOp = 0;
  }

  if (Math.abs(endH - startH) < 1) {
    applyHeightHidden(el, !expand, hc);
    opts?.onComplete?.();
    return Promise.resolve({ finished: true, cancelled: false });
  }

  el.style.overflow = 'hidden';
  return runWaapiAnimation(
    el,
    [
      { height: `${startH}px`, opacity: startOp },
      { height: `${endH}px`, opacity: endOp },
    ],
    {
      duration: opts?.durationMs ?? 190,
      easing: opts?.easing ?? MOTION_EASING.springSettled,
      fill: 'forwards',
      leaving: !expand,
      cancelForwardsOnSettle: true,
      onCleanup: () => {
        el.style.height = '';
        el.style.overflow = '';
      },
      onComplete: () => {
        if (!expand) applyHeightHidden(el, true, hc);
        opts?.onComplete?.();
      },
    },
  );
}

/** Cancel any active smooth scroll animation on `scroller`. */
export function cancelScroll(scroller: HTMLElement | null | undefined): void {
  if (!scroller) return;
  const active = scrollAnimMap.get(scroller);
  if (active) {
    scrollAnimMap.delete(scroller);
    if (typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(active.rafId);
    }
    active.cleanup();
  }
}

/**
 * Smoothly scroll `scroller` toward `top` and/or `left` with immediate cancellation
 * when the user interacts via wheel, touch, pointer, or scroll keys.
 * @param {?HTMLElement|undefined} scroller Scroll container element.
 * @param {!Object} opts Target scroll offsets and callbacks.
 * @return {!Promise<!MotionResult>} Promise resolving on settle or cancel.
 */
export function animateScroll(
  scroller: HTMLElement | null | undefined,
  opts: MotionScrollOpts,
): Promise<MotionResult> {
  if (!scroller) return Promise.resolve({ finished: false, cancelled: false });
  cancelScroll(scroller);

  const startTop = scroller.scrollTop;
  const startLeft = scroller.scrollLeft;
  const targetTop = typeof opts.top === 'number' ? opts.top : startTop;
  const targetLeft = typeof opts.left === 'number' ? opts.left : startLeft;
  const dy = targetTop - startTop;
  const dx = targetLeft - startLeft;
  const dist = Math.hypot(dx, dy);

  if (dist < 1 || prefersReducedMotion() || typeof requestAnimationFrame !== 'function') {
    if (typeof opts.top === 'number') scroller.scrollTop = targetTop;
    if (typeof opts.left === 'number') scroller.scrollLeft = targetLeft;
    opts.onFinish?.();
    return Promise.resolve({ finished: true, cancelled: false });
  }

  const duration =
    opts.durationMs ?? Math.max(150, Math.min(300, Math.round(130 + dist * 0.12)));
  const startTime = performance.now();

  return new Promise<MotionResult>((resolve) => {
    let settled = false;
    const onUserInput = (): void => {
      cancelScroll(scroller);
    };
    const onKeyDown = (e: KeyboardEvent): void => {
      if (
        e.key === 'ArrowUp' ||
        e.key === 'ArrowDown' ||
        e.key === 'PageUp' ||
        e.key === 'PageDown' ||
        e.key === 'Home' ||
        e.key === 'End' ||
        e.key === ' '
      ) {
        cancelScroll(scroller);
      }
    };
    const detach = (): void => {
      scroller.removeEventListener('wheel', onUserInput);
      scroller.removeEventListener('touchstart', onUserInput);
      scroller.removeEventListener('pointerdown', onUserInput);
      scroller.removeEventListener('keydown', onKeyDown);
    };
    scroller.addEventListener('wheel', onUserInput, { passive: true });
    scroller.addEventListener('touchstart', onUserInput, { passive: true });
    scroller.addEventListener('pointerdown', onUserInput, { passive: true });
    scroller.addEventListener('keydown', onKeyDown, { passive: true });

    const finish = (cancelled: boolean): void => {
      if (settled) return;
      settled = true;
      detach();
      if (scrollAnimMap.get(scroller)?.cleanup === cancelCb) {
        scrollAnimMap.delete(scroller);
      }
      if (cancelled) {
        opts.onCancel?.();
        resolve({ finished: false, cancelled: true });
      } else {
        opts.onFinish?.();
        resolve({ finished: true, cancelled: false });
      }
    };
    const cancelCb = (): void => finish(true);

    const step = (now: number): void => {
      if (settled) return;
      const elapsed = now - startTime;
      const raw = Math.min(1, Math.max(0, elapsed / duration));
      const eased = 1 - Math.pow(1 - raw, 4);
      if (typeof opts.top === 'number') scroller.scrollTop = startTop + dy * eased;
      if (typeof opts.left === 'number') scroller.scrollLeft = startLeft + dx * eased;
      if (raw >= 1) {
        finish(false);
        return;
      }
      const nextRaf = requestAnimationFrame(step);
      const rec = scrollAnimMap.get(scroller);
      if (rec) rec.rafId = nextRaf;
    };

    const rafId = requestAnimationFrame(step);
    scrollAnimMap.set(scroller, { rafId, cleanup: cancelCb });
  });
}

const iconAnimMap = new WeakMap<Element, MotionIconHandle>();

/**
 * Trigger a reusable, reduced-motion-safe icon micro-animation on a button or SVG.
 * Supports `gear-spin` (Settings), `bug-scurry` (Feedback), `refresh-spin` (Refresh),
 * `icon-swap` (Theme toggle / chevron flip), and `nudge` (Back / Search pointer clicks).
 * @param {?Element=} el Host button or SVG element.
 * @param {string} kind Icon animation preset.
 * @param {!Object=} opts Optional mode (`'once' | 'busy'`), `minDurationMs`, and `direction`.
 * @return {!MotionIconHandle} Handle with `stop()`, `cancel()`, and `active`.
 */
export function animateIconAction(
  el: Element | null | undefined,
  kind: MotionIconKind,
  opts: MotionIconOpts = {},
): MotionIconHandle {
  const noop: MotionIconHandle = {
    stop: () => {},
    cancel: () => {},
    get active() {
      return false;
    },
  };
  if (!el) return noop;

  const prev = iconAnimMap.get(el);
  if (prev && prev.active) {
    prev.cancel();
  }

  const mode = opts.mode || 'once';
  const defaultMinMs =
    mode === 'busy'
      ? kind === 'bug-scurry'
        ? 420
        : kind === 'gear-spin'
          ? 340
          : 280
      : kind === 'bug-scurry'
        ? 420
        : 0;
  const minDurationMs = typeof opts.minDurationMs === 'number' ? Math.max(0, opts.minDurationMs) : defaultMinMs;
  const startedAt = typeof performance !== 'undefined' ? performance.now() : Date.now();
  const reduced = prefersReducedMotion();
  const host = el as HTMLElement;
  const svgTarget =
    el.tagName.toLowerCase() === 'svg'
      ? (el as SVGElement)
      : el.querySelector<SVGElement>('svg') || host;

  let isActive = true;
  let stopTimer: number | null = null;
  let activeAnim: Animation | null = null;

  const clearTimersAndAttrs = (): void => {
    if (stopTimer !== null) {
      window.clearTimeout(stopTimer);
      stopTimer = null;
    }
    if (activeAnim) {
      try {
        activeAnim.cancel();
      } catch {
        // Ignore already-cancelled WAAPI handles.
      }
      activeAnim = null;
    }
    if (host.dataset.impIconAnim === kind) {
      delete host.dataset.impIconAnim;
    }
    host.classList.remove('is-icon-animating');
    if (kind === 'refresh-spin') {
      host.classList.remove('is-spinning');
    }
    if (mode === 'busy') {
      host.removeAttribute('aria-busy');
    }
  };

  const finishNow = (withGearCoast: boolean): void => {
    if (!isActive) return;
    isActive = false;
    clearTimersAndAttrs();
    if (iconAnimMap.get(el) === handle) {
      iconAnimMap.delete(el);
    }
    if (
      withGearCoast &&
      !reduced &&
      kind === 'gear-spin' &&
      typeof (svgTarget as Element).animate === 'function' &&
      svgTarget.isConnected
    ) {
      try {
        const coast = (svgTarget as Element).animate(
          [{ transform: 'rotate(0deg)' }, { transform: 'rotate(45deg)' }],
          { duration: 200, easing: MOTION_EASING.springSettled, fill: 'none' },
        );
        coast.onfinish = () => {
          try {
            coast.cancel();
          } catch {
            // Ignore cleanup errors.
          }
        };
      } catch {
        // Ignore unsupported WAAPI SVG animations.
      }
    }
  };

  const handle: MotionIconHandle = {
    stop: () => {
      if (!isActive) return;
      const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
      const remain = reduced ? 0 : Math.max(0, minDurationMs - (now - startedAt));
      if (remain > 8) {
        if (stopTimer !== null) window.clearTimeout(stopTimer);
        stopTimer = window.setTimeout(() => finishNow(mode === 'busy'), remain);
      } else {
        finishNow(mode === 'busy');
      }
    },
    cancel: () => {
      finishNow(false);
    },
    get active() {
      return isActive;
    },
  };

  iconAnimMap.set(el, handle);

  if (mode === 'busy') {
    host.setAttribute('aria-busy', 'true');
  }

  if (reduced) {
    if (mode === 'once') {
      isActive = false;
      iconAnimMap.delete(el);
    }
    return handle;
  }

  const canWaapi = typeof (svgTarget as Element).animate === 'function';

  if (kind === 'bug-scurry') {
    host.dataset.impIconAnim = 'bug-scurry';
    host.classList.add('is-icon-animating');
    if (mode === 'once') {
      stopTimer = window.setTimeout(() => finishNow(false), Math.max(220, minDurationMs));
    }
  } else if (kind === 'gear-spin') {
    host.dataset.impIconAnim = 'gear-spin';
    host.classList.add('is-icon-animating');
    if (mode === 'once') {
      if (canWaapi) {
        try {
          activeAnim = (svgTarget as Element).animate(
            [{ transform: 'rotate(0deg)' }, { transform: 'rotate(90deg)' }],
            { duration: 240, easing: MOTION_EASING.springLinear, fill: 'none' },
          );
          activeAnim.onfinish = () => finishNow(false);
          activeAnim.oncancel = () => finishNow(false);
        } catch {
          stopTimer = window.setTimeout(() => finishNow(false), 240);
        }
      } else {
        stopTimer = window.setTimeout(() => finishNow(false), 240);
      }
    }
  } else if (kind === 'refresh-spin') {
    host.dataset.impIconAnim = 'refresh-spin';
    host.classList.add('is-icon-animating', 'is-spinning');
    if (mode === 'once') {
      if (canWaapi) {
        try {
          activeAnim = (svgTarget as Element).animate(
            [{ transform: 'rotate(0deg)' }, { transform: 'rotate(360deg)' }],
            { duration: 360, easing: MOTION_EASING.easeOut, fill: 'none' },
          );
          activeAnim.onfinish = () => finishNow(false);
          activeAnim.oncancel = () => finishNow(false);
        } catch {
          stopTimer = window.setTimeout(() => finishNow(false), 360);
        }
      } else {
        stopTimer = window.setTimeout(() => finishNow(false), 360);
      }
    }
  } else if (kind === 'icon-swap') {
    host.dataset.impIconAnim = 'icon-swap';
    host.classList.add('is-icon-animating');
    if (canWaapi) {
      try {
        activeAnim = (svgTarget as Element).animate(
          [
            {
              opacity: 0,
              transform: 'scale(0.65) rotate(-28deg)',
              filter: 'blur(2px)',
            },
            {
              opacity: 1,
              transform: 'scale(1) rotate(0deg)',
              filter: 'blur(0px)',
            },
          ],
          { duration: 200, easing: MOTION_EASING.springSettled, fill: 'none' },
        );
        activeAnim.onfinish = () => finishNow(false);
        activeAnim.oncancel = () => finishNow(false);
      } catch {
        finishNow(false);
      }
    } else {
      finishNow(false);
    }
  } else if (kind === 'nudge') {
    host.dataset.impIconAnim = 'nudge';
    host.classList.add('is-icon-animating');
    const dir = opts.direction;
    const midTx =
      dir === 'left'
        ? 'translate3d(-3px, 0, 0)'
        : dir === 'right'
          ? 'translate3d(3px, 0, 0)'
          : dir === 'up'
            ? 'translate3d(0, -2.5px, 0)'
            : dir === 'down'
              ? 'translate3d(0, 2.5px, 0)'
              : 'scale(1.1) rotate(-8deg)';
    if (canWaapi) {
      try {
        activeAnim = (svgTarget as Element).animate(
          [
            { transform: 'translate3d(0, 0, 0) scale(1) rotate(0deg)' },
            { transform: midTx, offset: 0.45 },
            { transform: 'translate3d(0, 0, 0) scale(1) rotate(0deg)' },
          ],
          { duration: 165, easing: MOTION_EASING.springLinear, fill: 'none' },
        );
        activeAnim.onfinish = () => finishNow(false);
        activeAnim.oncancel = () => finishNow(false);
      } catch {
        finishNow(false);
      }
    } else {
      finishNow(false);
    }
  }

  return handle;
}

interface BatchedSlidingSync {
  prepare: () => (() => void) | null;
}

const PENDING_SLIDING_SYNCS = new Map<object, BatchedSlidingSync>();
let slidingSyncBatchRaf = 0;

/** Flushes queued sliding-indicator geometry reads before writes in a single rAF. */
function flushBatchedSlidingSyncs(): void {
  slidingSyncBatchRaf = 0;
  if (PENDING_SLIDING_SYNCS.size === 0) return;
  const entries = Array.from(PENDING_SLIDING_SYNCS.values());
  PENDING_SLIDING_SYNCS.clear();
  const writes: Array<() => void> = [];
  for (const entry of entries) {
    const w = entry.prepare();
    if (w) writes.push(w);
  }
  for (const w of writes) w();
}

/** Queues a sliding-indicator read/write sync for the next animation frame. */
function enqueueBatchedSlidingSync(key: object, prepare: () => (() => void) | null): void {
  PENDING_SLIDING_SYNCS.set(key, { prepare });
  if (typeof requestAnimationFrame !== 'function') {
    flushBatchedSlidingSyncs();
    return;
  }
  if (!slidingSyncBatchRaf) {
    slidingSyncBatchRaf = requestAnimationFrame(flushBatchedSlidingSyncs);
  }
}

/**
 * Attach a shared GPU sliding underline or pill indicator to any tablist container.
 * Supports smooth click glides via `sync()` and 1:1 finger-tracking interpolation via `setProgress()`.
 * @param {!SlidingIndicatorOpts} opts Indicator configuration.
 * @return {!SlidingIndicatorHandle} Indicator handle with `sync`, `setProgress`, and `destroy`.
 */
export function attachSlidingIndicator(opts: SlidingIndicatorOpts): SlidingIndicatorHandle {
  const { container, activeSelector } = opts;
  const host = opts.host || container;
  const externalHost = host !== container;
  const mode = opts.mode === 'pill' ? 'pill' : 'underline';
  const extraCls = (opts.indicatorClass || '').trim();

  let checkedHostPos =
    Boolean(host.style.position && host.style.position !== 'static') ||
    host.classList.contains('w-win-tabs') ||
    host.classList.contains('imp-tablist') ||
    host.classList.contains('pane-switcher-tabs');

  let ind = host.querySelector<HTMLSpanElement>(':scope > .imp-sliding-indicator');
  if (!ind && extraCls) {
    ind = host.querySelector<HTMLSpanElement>(`:scope > .${extraCls.split(/\s+/)[0]}`);
  }
  if (!ind) {
    ind = document.createElement('span');
    ind.setAttribute('aria-hidden', 'true');
    host.appendChild(ind);
  }
  ind.classList.add('imp-sliding-indicator');
  if (extraCls) {
    for (const token of extraCls.split(/\s+/)) {
      if (token) ind.classList.add(token);
    }
  }
  ind.dataset.indicatorMode = mode;

  let positioned = false;
  let lastLeft = 0;
  let lastTop = 0;
  let lastWidth = 0;
  let lastHeight = 0;
  let lastActEl: HTMLElement | null = null;
  let lastLayoutSig = '';
  let cachedRectSig = '';
  let cachedRects = new WeakMap<HTMLElement, { left: number; top: number; width: number; height: number }>();
  let destroyed = false;
  const batchToken = {};

  const ensureHostPositionedRead = (): boolean => {
    if (checkedHostPos) return false;
    checkedHostPos = true;
    if (typeof window !== 'undefined' && typeof window.getComputedStyle === 'function') {
      const pos = window.getComputedStyle(host).position;
      return !pos || pos === 'static';
    }
    return !host.style.position;
  };

  const ensureAttached = (): void => {
    if (destroyed) return;
    if (ind && ind.parentElement !== host) {
      host.appendChild(ind);
    }
  };

  const measureItem = (
    item: HTMLElement,
    skipCache = false,
    useHostRect = false,
  ): { left: number; top: number; width: number; height: number } => {
    if (!externalHost && !useHostRect) {
      const sig = currentLayoutSig();
      if (skipCache || sig !== cachedRectSig) {
        cachedRectSig = sig;
        cachedRects = new WeakMap();
      } else {
        const hit = cachedRects.get(item);
        if (hit && hit.width > 0) return hit;
      }
      const rect = {
        left: item.offsetLeft,
        top: item.offsetTop,
        width: item.offsetWidth,
        height: item.offsetHeight,
      };
      if (!skipCache && rect.width > 0) cachedRects.set(item, rect);
      return rect;
    }
    if (!externalHost) {
      const hr = host.getBoundingClientRect();
      const ir = item.getBoundingClientRect();
      return {
        left: ir.left - hr.left - host.clientLeft + host.scrollLeft,
        top: ir.top - hr.top - host.clientTop + host.scrollTop,
        width: ir.width,
        height: ir.height,
      };
    }
    const hr = host.getBoundingClientRect();
    const ir = item.getBoundingClientRect();
    const cr = container.getBoundingClientRect();
    const visLeft = Math.max(ir.left, cr.left);
    const visRight = Math.min(ir.right, cr.right);
    return {
      left: visLeft - hr.left,
      top: ir.top - hr.top,
      width: Math.max(0, visRight - visLeft),
      height: ir.height,
    };
  };

  const applyGeometry = (
    left: number,
    top: number,
    width: number,
    height: number,
    instant: boolean,
  ): void => {
    if (!ind || destroyed) return;
    ensureAttached();
    const skipAnim = instant || !positioned || prefersReducedMotion();
    if (skipAnim) {
      ind.style.transition = 'none';
    } else {
      ind.style.transition = '';
    }
    if (mode === 'pill') {
      ind.style.width = `${width}px`;
      ind.style.height = `${height}px`;
      ind.style.transform = `translate3d(${left}px, ${top}px, 0)`;
    } else {
      ind.style.transform = `translateX(${left}px) scaleX(${width})`;
    }
    ind.classList.add('is-ready');
    container.dataset.indicatorReady = '1';
    if (!instant && !positioned && !prefersReducedMotion()) {
      ind.getBoundingClientRect();
      ind.style.transition = '';
    }
    positioned = true;
    lastLeft = left;
    lastTop = top;
    lastWidth = width;
    lastHeight = height;
  };

  const currentLayoutSig = (): string => {
    const ch = container.children;
    let vis = 0;
    const parts: string[] = [];
    for (let i = 0; i < ch.length; i++) {
      const node = ch[i] as HTMLElement;
      if (node === ind) continue;
      const isHidden =
        node.hidden ||
        node.style.display === 'none' ||
        node.getAttribute('aria-hidden') === 'true' ||
        node.classList.contains('is-hidden') ||
        node.classList.contains('hidden');
      if (!isHidden) vis++;
      const id = node.dataset.windowId || node.dataset.paneId || node.dataset.tabId || node.tagName;
      parts.push(`${id}:${isHidden ? 0 : 1}:${(node.textContent || '').trim()}`);
    }
    return `${ch.length}:${vis}:${parts.join('|')}`;
  };

  const prepareSync = (instant = false): (() => void) | null => {
    if (!ind || destroyed) return null;
    if (!container.isConnected || !host.isConnected) {
      return () => {
        if (!ind || destroyed) return;
        ensureAttached();
        ind.classList.remove('is-ready');
        delete container.dataset.indicatorReady;
        lastActEl = null;
        lastLayoutSig = '';
      };
    }
    const needHostPos = ensureHostPositionedRead();
    const act = container.querySelector<HTMLElement>(activeSelector);
    if (!act) {
      return () => {
        if (!ind || destroyed) return;
        if (needHostPos) host.style.position = 'relative';
        ensureAttached();
        ind.classList.remove('is-ready');
        delete container.dataset.indicatorReady;
        lastActEl = null;
        lastLayoutSig = '';
      };
    }
    const layoutSig = !externalHost ? currentLayoutSig() : '';
    if (
      !instant &&
      !externalHost &&
      !needHostPos &&
      positioned &&
      lastActEl === act &&
      lastLayoutSig === layoutSig
    ) {
      return () => {
        if (!ind || destroyed) return;
        ensureAttached();
        ind.style.transition = '';
        ind.classList.add('is-ready');
        container.dataset.indicatorReady = '1';
      };
    }
    const m = measureItem(act, instant || needHostPos, needHostPos);
    if (m.width <= 0) {
      return () => {
        if (!ind || destroyed) return;
        if (needHostPos) host.style.position = 'relative';
        ensureAttached();
        ind.classList.remove('is-ready');
        delete container.dataset.indicatorReady;
        lastActEl = null;
        lastLayoutSig = '';
      };
    }
    return () => {
      if (!ind || destroyed) return;
      if (needHostPos) host.style.position = 'relative';
      ensureAttached();
      lastActEl = act;
      lastLayoutSig = layoutSig;
      if (
        positioned &&
        Math.abs(m.left - lastLeft) < 0.5 &&
        Math.abs(m.width - lastWidth) < 0.5 &&
        (mode === 'underline' || (Math.abs(m.top - lastTop) < 0.5 && Math.abs(m.height - lastHeight) < 0.5))
      ) {
        ind.style.transition = '';
        ind.classList.add('is-ready');
        container.dataset.indicatorReady = '1';
        return;
      }
      applyGeometry(m.left, m.top, m.width, m.height, instant);
    };
  };

  const sync = (instant = false): void => {
    const write = prepareSync(instant);
    if (write) write();
  };

  const setProgress = (
    fromEl: HTMLElement | null,
    toEl: HTMLElement | null,
    t: number,
  ): void => {
    if (!ind || destroyed || !fromEl || !container.isConnected || !host.isConnected) return;
    const fm = measureItem(fromEl);
    if (fm.width <= 0) return;
    const clamped = Math.min(1, Math.max(0, Math.abs(t)));
    if (!toEl) {
      const shift = Math.sign(t) * Math.min(10, clamped * 12);
      applyGeometry(fm.left + shift, fm.top, fm.width, fm.height, true);
      return;
    }
    const tm = measureItem(toEl);
    if (tm.width <= 0) {
      const shift = Math.sign(t) * Math.min(10, clamped * 12);
      applyGeometry(fm.left + shift, fm.top, fm.width, fm.height, true);
      return;
    }
    const left = fm.left + (tm.left - fm.left) * clamped;
    const top = fm.top + (tm.top - fm.top) * clamped;
    const width = fm.width + (tm.width - fm.width) * clamped;
    const height = fm.height + (tm.height - fm.height) * clamped;
    applyGeometry(left, top, width, height, true);
  };

  const onScroll = (): void => {
    if (!destroyed && externalHost) sync(true);
  };
  if (externalHost) {
    container.addEventListener('scroll', onScroll, { passive: true });
  }

  let ro: ResizeObserver | null = null;
  let pendingSyncInstant: boolean | null = null;
  const enqueueSelfSync = (instant: boolean): void => {
    if (!ind || destroyed) return;
    pendingSyncInstant = pendingSyncInstant === null ? instant : pendingSyncInstant && instant;
    enqueueBatchedSlidingSync(batchToken, () => {
      const useInstant = pendingSyncInstant ?? false;
      pendingSyncInstant = null;
      if (destroyed || !container.isConnected) return null;
      return prepareSync(useInstant);
    });
  };

  if (typeof ResizeObserver === 'function') {
    let lastRoW = -1;
    let lastRoH = -1;
    let pendingRoW = -1;
    let pendingRoH = -1;
    ro = new ResizeObserver((entries) => {
      if (destroyed) return;
      for (const ent of entries) {
        if (ent.target === container) {
          pendingRoW = ent.contentRect.width;
          pendingRoH = ent.contentRect.height;
        }
      }
      pendingSyncInstant = pendingSyncInstant === null ? true : pendingSyncInstant && true;
      enqueueBatchedSlidingSync(batchToken, () => {
        const useInstant = pendingSyncInstant ?? true;
        pendingSyncInstant = null;
        if (destroyed || !container.isConnected) {
          ro?.disconnect();
          return null;
        }
        const firstRoAlreadySynced =
          !externalHost &&
          lastRoW < 0 &&
          positioned &&
          lastActEl !== null &&
          lastActEl === container.querySelector<HTMLElement>(activeSelector) &&
          lastLayoutSig === currentLayoutSig();
        const unchanged =
          firstRoAlreadySynced ||
          (positioned &&
            lastRoW >= 0 &&
            pendingRoW >= 0 &&
            Math.abs(pendingRoW - lastRoW) < 1 &&
            Math.abs(pendingRoH - lastRoH) < 1 &&
            (externalHost || lastLayoutSig === currentLayoutSig()));
        lastRoW = pendingRoW;
        lastRoH = pendingRoH;
        if (unchanged) return null;
        cachedRects = new WeakMap();
        return prepareSync(useInstant);
      });
    });
    ro.observe(container);
    if (externalHost) ro.observe(host);
  }

  const scheduleSync = (instant = false): void => {
    enqueueSelfSync(instant);
  };

  return {
    element: ind,
    sync,
    scheduleSync,
    setProgress,
    destroy: () => {
      destroyed = true;
      PENDING_SLIDING_SYNCS.delete(batchToken);
      if (externalHost) {
        container.removeEventListener('scroll', onScroll);
      }
      pendingSyncInstant = null;
      ro?.disconnect();
      ro = null;
      delete container.dataset.indicatorReady;
    },
  };
}

const SWIPE_IGNORE_SELECTOR =
  'input, textarea, select, [contenteditable="true"], [data-swipe-ignore="1"], imp-tabs, .imp-tablist, .imp-tab, .gutter, .phone-stack-gutter, .imp-fb-fab, .w-fb-fab';

/**
 * Return true if an ancestor inside `surface` can natively scroll horizontally in the swipe direction.
 * @param {?EventTarget} target Event target node.
 * @param {!HTMLElement} surface Outer swipe surface boundary.
 * @param {number} dir Swipe direction (+1 = dragging left/scrolling right; -1 = dragging right/scrolling left).
 * @return {boolean} Whether an inner horizontal scroller should handle this gesture.
 */
function hasScrollableHorizontalAncestor(
  target: EventTarget | null,
  surface: HTMLElement,
  dir: -1 | 1,
): boolean {
  let cur: HTMLElement | null =
    target instanceof HTMLElement
      ? target
      : target instanceof Node
        ? target.parentElement
        : null;
  while (cur && cur !== surface && cur !== document.body) {
    if (cur.scrollWidth > cur.clientWidth + 2) {
      const ox = typeof window.getComputedStyle === 'function' ? window.getComputedStyle(cur).overflowX : '';
      if (ox === 'auto' || ox === 'scroll' || ox === 'overlay') {
        const canScrollDir =
          dir > 0
            ? cur.scrollLeft + cur.clientWidth < cur.scrollWidth - 2
            : cur.scrollLeft > 2;
        if (canScrollDir) return true;
      }
    }
    cur = cur.parentElement;
  }
  return false;
}

/**
 * Attach continuous 1:1 finger-tracking horizontal swipe paging with exponential edge rubber-band,
 * OS back-edge exclusion (`<=20px`), nested horizontal-scroller yield, and velocity-aware spring settle.
 * @param {!SwipePagerOpts} opts Swipe pager configuration.
 * @return {!SwipePagerHandle} Handle with `cancel()` and `destroy()`.
 */
export function attachSwipePager(opts: SwipePagerOpts): SwipePagerHandle {
  const { surface, getTrack, canSwipe, onCommit } = opts;
  const commitRatio = opts.commitRatio ?? 0.22;
  const minCommitPx = opts.minCommitPx ?? 56;
  const velocityCommit = opts.velocityCommitPxPerMs ?? 0.35;
  const axisSlopPx = opts.axisSlopPx ?? 8;
  const maxRubberBandPx = opts.maxRubberBandPx ?? 64;
  const edgeGuardPx = opts.edgeGuardPx ?? 20;

  const ac = new AbortController();
  const sig = ac.signal;

  const prevTouchAction = surface.style.touchAction;
  const computedTouchAction =
    typeof window !== 'undefined' && typeof window.getComputedStyle === 'function'
      ? window.getComputedStyle(surface).touchAction
      : '';
  const appliedTouchAction = !prevTouchAction && (!computedTouchAction || computedTouchAction === 'auto');
  if (appliedTouchAction) {
    surface.style.touchAction = 'pan-y';
  }

  let activeInput: 'touch' | 'pointer' | null = null;
  let activePointerId: number | null = null;
  let locked: 'none' | 'horizontal' | 'rejected' = 'none';
  let startX = 0;
  let startY = 0;
  let lastX = 0;
  let lastTime = 0;
  let velocityX = 0;
  let lastOffsetPx = 0;
  let suppressClickUntil = 0;
  let startTarget: EventTarget | null = null;
  let trackEl: HTMLElement | null = null;

  const resetTrackImmediate = (): void => {
    if (trackEl) {
      cancelMotion(trackEl);
      trackEl.style.transform = '';
      trackEl.style.willChange = '';
      delete trackEl.dataset.swipeTracking;
    }
    delete surface.dataset.swipeTracking;
  };

  const resetGestureState = (): void => {
    activeInput = null;
    activePointerId = null;
    locked = 'none';
    startTarget = null;
    lastOffsetPx = 0;
    velocityX = 0;
    trackEl = null;
  };

  const cancel = (): void => {
    if (activeInput === null && locked === 'none') return;
    resetTrackImmediate();
    resetGestureState();
    opts.onCancel?.();
  };

  const shouldStartAt = (x: number, target: EventTarget | null): boolean => {
    if (opts.isEnabled && !opts.isEnabled()) return false;
    if (document.body.classList.contains('is-pane-dragging')) return false;
    const vw = window.innerWidth || document.documentElement.clientWidth || 0;
    if (vw > 0 && edgeGuardPx > 0 && (x <= edgeGuardPx || x >= vw - edgeGuardPx)) {
      return false;
    }
    const el =
      target instanceof Element
        ? target
        : target instanceof Node
          ? target.parentElement
          : null;
    if (el?.closest(SWIPE_IGNORE_SELECTOR)) return false;
    return true;
  };

  const begin = (
    input: 'touch' | 'pointer',
    x: number,
    y: number,
    target: EventTarget | null,
    pointerId: number | null,
  ): void => {
    if (activeInput !== null) return;
    if (!shouldStartAt(x, target)) return;
    const track = getTrack();
    if (!track) return;
    activeInput = input;
    activePointerId = pointerId;
    locked = 'none';
    startX = x;
    startY = y;
    lastX = x;
    lastTime = typeof performance !== 'undefined' ? performance.now() : Date.now();
    velocityX = 0;
    lastOffsetPx = 0;
    startTarget = target;
    trackEl = track;
  };

  const move = (
    x: number,
    y: number,
    preventDefault: () => void,
  ): void => {
    if (activeInput === null || locked === 'rejected') return;
    const dx = x - startX;
    const dy = y - startY;
    const absDx = Math.abs(dx);
    const absDy = Math.abs(dy);

    if (locked === 'none') {
      if (Math.hypot(dx, dy) < axisSlopPx) return;
      if (absDx <= absDy * 1.25) {
        locked = 'rejected';
        return;
      }
      const dir: -1 | 1 = dx < 0 ? 1 : -1;
      if (hasScrollableHorizontalAncestor(startTarget, surface, dir)) {
        locked = 'rejected';
        return;
      }
      locked = 'horizontal';
      if (trackEl) {
        cancelMotion(trackEl);
        if (!prefersReducedMotion()) {
          trackEl.style.willChange = 'transform';
        }
        trackEl.dataset.swipeTracking = '1';
      }
      surface.dataset.swipeTracking = '1';
    }

    if (locked !== 'horizontal') return;
    preventDefault();

    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    const dt = Math.max(1, now - lastTime);
    const instV = (x - lastX) / dt;
    velocityX = velocityX * 0.35 + instV * 0.65;
    lastX = x;
    lastTime = now;

    const dir: -1 | 1 = dx < 0 ? 1 : -1;
    const allowed = canSwipe(dir);
    let offsetPx: number;
    if (allowed) {
      offsetPx = dx;
    } else {
      offsetPx = Math.sign(dx) * maxRubberBandPx * (1 - Math.exp(-absDx / (maxRubberBandPx * 2.2)));
    }
    lastOffsetPx = offsetPx;

    const width = Math.max(180, trackEl?.clientWidth || surface.clientWidth || window.innerWidth || 360);
    const fraction = Math.min(1, Math.abs(offsetPx) / width);
    if (trackEl && !prefersReducedMotion()) {
      trackEl.style.transform = `translate3d(${offsetPx.toFixed(1)}px, 0, 0)`;
    }
    opts.onProgress?.(fraction, dir, offsetPx);
  };

  const end = (aborted: boolean): void => {
    if (activeInput === null) return;
    const wasHorizontal = locked === 'horizontal';
    const track = trackEl;
    const offset = lastOffsetPx;
    const vx = velocityX;
    const dx = lastX - startX;
    resetGestureState();
    delete surface.dataset.swipeTracking;

    if (!wasHorizontal) return;
    suppressClickUntil = Date.now() + 260;
    if (track) delete track.dataset.swipeTracking;

    const dir: -1 | 1 = dx < 0 ? 1 : -1;
    const width = Math.max(180, track?.clientWidth || surface.clientWidth || window.innerWidth || 360);
    const distCommit = Math.abs(dx) >= Math.max(minCommitPx, width * commitRatio);
    const velCommit =
      Math.abs(vx) >= velocityCommit && Math.abs(dx) >= 18 && Math.sign(vx) === Math.sign(dx);
    const shouldCommit = !aborted && canSwipe(dir) && (distCommit || velCommit);

    if (shouldCommit) {
      if (track) {
        track.style.transform = '';
        track.style.willChange = '';
      }
      const remainingPx = Math.max(24, Math.min(width * 0.65, width - Math.abs(offset)));
      onCommit(dir, remainingPx);
      return;
    }

    // Spring settle back to origin on cancel or rubber-band edge release.
    if (track && !prefersReducedMotion() && Math.abs(offset) >= 1) {
      const fromTx = `translate3d(${offset.toFixed(1)}px, 0, 0)`;
      track.style.transform = '';
      void runWaapiAnimation(
        track,
        [{ transform: fromTx }, { transform: 'translate3d(0, 0, 0)' }],
        {
          duration: MOTION_DURATION.spring,
          easing: MOTION_EASING.springSettled,
          onCleanup: () => {
            track.style.transform = '';
            track.style.willChange = '';
          },
        },
      );
    } else if (track) {
      track.style.transform = '';
      track.style.willChange = '';
    }
    opts.onCancel?.();
  };

  surface.addEventListener(
    'click',
    (e: MouseEvent) => {
      if (Date.now() < suppressClickUntil) {
        e.preventDefault();
        e.stopPropagation();
      }
    },
    { capture: true, signal: sig },
  );

  surface.addEventListener(
    'touchstart',
    (e: TouchEvent) => {
      if (e.touches.length !== 1) {
        if (activeInput !== null) end(true);
        return;
      }
      const t = e.touches[0]!;
      begin('touch', t.clientX, t.clientY, e.target, null);
    },
    { passive: true, signal: sig },
  );

  surface.addEventListener(
    'touchmove',
    (e: TouchEvent) => {
      if (e.touches.length !== 1) {
        if (activeInput !== null) end(true);
        return;
      }
      if (activeInput === 'pointer') {
        // Real touch devices fire pointerdown before touchstart; keep browser
        // native horizontal panning blocked once horizontal lock engages.
        if (locked === 'horizontal' && e.cancelable) {
          e.preventDefault();
        }
        return;
      }
      if (activeInput !== 'touch') return;
      const t = e.touches[0]!;
      move(t.clientX, t.clientY, () => {
        if (e.cancelable) e.preventDefault();
      });
    },
    { passive: false, signal: sig },
  );

  surface.addEventListener(
    'touchend',
    () => {
      if (activeInput === 'touch') end(false);
    },
    { passive: true, signal: sig },
  );

  surface.addEventListener(
    'touchcancel',
    () => {
      if (activeInput !== null) end(true);
    },
    { passive: true, signal: sig },
  );

  surface.addEventListener(
    'pointerdown',
    (e: PointerEvent) => {
      if (e.pointerType !== 'touch' && e.pointerType !== 'pen') return;
      if (e.isPrimary === false) {
        if (activeInput !== null) end(true);
        return;
      }
      begin('pointer', e.clientX, e.clientY, e.target, e.pointerId);
    },
    { passive: true, signal: sig },
  );

  surface.addEventListener(
    'pointermove',
    (e: PointerEvent) => {
      if (activeInput !== 'pointer' || e.pointerId !== activePointerId) return;
      move(e.clientX, e.clientY, () => {
        if (e.cancelable) e.preventDefault();
      });
    },
    { passive: false, signal: sig },
  );

  const onPointerFinish = (aborted: boolean) => (e: PointerEvent): void => {
    if (activeInput !== 'pointer' || e.pointerId !== activePointerId) return;
    end(aborted);
  };
  surface.addEventListener('pointerup', onPointerFinish(false), { passive: true, signal: sig });
  surface.addEventListener('pointercancel', onPointerFinish(true), { passive: true, signal: sig });
  window.addEventListener('blur', () => cancel(), { passive: true, signal: sig });

  return {
    cancel,
    destroy: () => {
      cancel();
      ac.abort();
      if (appliedTouchAction) {
        surface.style.touchAction = prevTouchAction;
      }
    },
  };
}

const SHEET_DRAG_IGNORE_SELECTOR =
  'input, textarea, select, option, button, a[href], summary, [role="button"], [role="slider"], [contenteditable="true"], [data-sheet-no-drag], imp-pull-to-refresh, .imp-ptr-host, [data-imp-ptr-self="1"], [data-imp-ptr], .is-ptr-active';

function hasPullToRefreshAncestor(
  target: EventTarget | null,
  boundary: HTMLElement,
): boolean {
  let node: HTMLElement | null =
    target instanceof HTMLElement
      ? target
      : target instanceof Node
        ? target.parentElement
        : null;
  while (node && node !== boundary && boundary.contains(node)) {
    if (
      node.tagName === 'IMP-PULL-TO-REFRESH' ||
      node.classList.contains('imp-ptr-host') ||
      node.classList.contains('is-ptr-active') ||
      node.dataset.impPtrSelf === '1' ||
      Boolean(node.dataset.impPtr)
    ) {
      return true;
    }
    for (let ch = node.firstElementChild; ch; ch = ch.nextElementSibling) {
      if (
        ch instanceof HTMLElement &&
        (ch.dataset.impPtr === '1' || ch.dataset.impPtrSlot === '1')
      ) {
        return true;
      }
    }
    node = node.parentElement;
  }
  return false;
}

function hasScrolledVerticalAncestor(
  target: EventTarget | null,
  boundary: HTMLElement,
): boolean {
  let node: HTMLElement | null =
    target instanceof HTMLElement
      ? target
      : target instanceof Node
        ? target.parentElement
        : null;
  while (node && node !== boundary && boundary.contains(node)) {
    if (node.scrollHeight > node.clientHeight + 2 && node.scrollTop > 1) {
      return true;
    }
    node = node.parentElement;
  }
  return false;
}

/**
 * Attach a vertical drag-to-dismiss gesture to a mobile bottom sheet, yielding
 * to scrolled inner containers, dampening upward pulls, and committing on
 * distance or downward flick velocity (respecting `prefers-reduced-motion`).
 * @param {!SheetDragOpts} opts Bottom-sheet drag configuration.
 * @return {!SheetDragHandle} Handle with `cancel()` and `destroy()`.
 */
export function attachSheetDrag(opts: SheetDragOpts): SheetDragHandle {
  const { surface, getSheet, getScrim, onDismiss } = opts;
  const commitRatio = opts.commitRatio ?? 0.24;
  const minCommitPx = opts.minCommitPx ?? 64;
  const velocityCommit = opts.velocityCommitPxPerMs ?? 0.45;
  const axisSlopPx = opts.axisSlopPx ?? 8;
  const maxUpwardPx = opts.maxUpwardPx ?? 22;

  const ac = new AbortController();
  const sig = ac.signal;

  let activeInput: 'touch' | 'pointer' | null = null;
  let activePointerId: number | null = null;
  let locked: 'none' | 'vertical' | 'rejected' = 'none';
  let fromHandle = false;
  let startX = 0;
  let startY = 0;
  let lastY = 0;
  let lastTime = 0;
  let velocityY = 0;
  let lastOffsetPx = 0;
  let suppressClickUntil = 0;
  let startTarget: EventTarget | null = null;
  let sheetEl: HTMLElement | null = null;
  let scrimEl: HTMLElement | null = null;

  const clearVisuals = (): void => {
    if (sheetEl) {
      cancelMotion(sheetEl);
      sheetEl.style.transform = '';
      sheetEl.style.willChange = '';
      delete sheetEl.dataset.sheetDragging;
    }
    if (scrimEl) {
      scrimEl.style.opacity = '';
    }
    delete surface.dataset.sheetDragging;
  };

  const resetState = (): void => {
    activeInput = null;
    activePointerId = null;
    locked = 'none';
    fromHandle = false;
    startTarget = null;
    lastOffsetPx = 0;
    velocityY = 0;
    sheetEl = null;
    scrimEl = null;
  };

  const cancel = (): void => {
    if (activeInput === null && locked === 'none') return;
    clearVisuals();
    resetState();
    opts.onCancel?.();
  };

  const begin = (
    input: 'touch' | 'pointer',
    x: number,
    y: number,
    target: EventTarget | null,
    pointerId: number | null,
    isMouse: boolean,
  ): boolean => {
    if (activeInput !== null) return false;
    if (opts.isEnabled && !opts.isEnabled()) return false;
    if (typeof document !== 'undefined' && document.body?.classList.contains('is-pane-dragging')) {
      return false;
    }
    const sheet = getSheet();
    if (!sheet || !sheet.isConnected) return false;
    const el =
      target instanceof Element
        ? target
        : target instanceof Node
          ? target.parentElement
          : null;
    const isHandle = Boolean(el?.closest('[data-sheet-handle="1"]'));
    if (!isHandle) {
      if (isMouse) return false;
      if (el?.closest(SHEET_DRAG_IGNORE_SELECTOR)) return false;
      if (hasPullToRefreshAncestor(target, sheet)) return false;
      if (hasScrolledVerticalAncestor(target, sheet)) return false;
    }
    activeInput = input;
    activePointerId = pointerId;
    locked = 'none';
    fromHandle = isHandle;
    startX = x;
    startY = y;
    lastY = y;
    lastTime = performance.now();
    velocityY = 0;
    lastOffsetPx = 0;
    startTarget = target;
    sheetEl = sheet;
    scrimEl = getScrim?.() ?? null;
    return isHandle;
  };

  const move = (x: number, y: number, ev: Event): void => {
    if (activeInput === null || locked === 'rejected' || !sheetEl) return;
    const dx = x - startX;
    const dy = y - startY;
    if (locked === 'none') {
      const adx = Math.abs(dx);
      const ady = Math.abs(dy);
      const slop = fromHandle ? Math.min(4, axisSlopPx) : axisSlopPx;
      if (adx < slop && ady < slop) return;
      if (ady <= adx * 1.15) {
        locked = 'rejected';
        return;
      }
      if (
        !fromHandle &&
        (dy <= 0 ||
          hasPullToRefreshAncestor(startTarget, sheetEl) ||
          hasScrolledVerticalAncestor(startTarget, sheetEl))
      ) {
        locked = 'rejected';
        return;
      }
      locked = 'vertical';
      if (activeInput === 'pointer' && activePointerId !== null) {
        try {
          if (!surface.hasPointerCapture(activePointerId)) {
            surface.setPointerCapture(activePointerId);
          }
        } catch {
          // Ignore synthetic pointer events without an active pointer ID.
        }
      }
      cancelMotion(sheetEl);
      sheetEl.dataset.sheetDragging = '1';
      surface.dataset.sheetDragging = '1';
      sheetEl.style.willChange = 'transform';
    }

    if (ev.cancelable) ev.preventDefault();
    const now = performance.now();
    const dt = now - lastTime;
    if (dt > 0) {
      const instV = (y - lastY) / dt;
      velocityY = velocityY === 0 ? instV : velocityY * 0.35 + instV * 0.65;
    }
    lastY = y;
    lastTime = now;

    const offset =
      dy >= 0
        ? dy
        : -maxUpwardPx * (1 - Math.exp(dy / Math.max(48, maxUpwardPx * 4)));
    lastOffsetPx = offset;
    sheetEl.style.transform = `translate3d(0, ${offset.toFixed(1)}px, 0)`;
    const sheetH = Math.max(1, sheetEl.getBoundingClientRect().height || 320);
    const frac = Math.max(0, Math.min(1, offset / sheetH));
    if (scrimEl) {
      scrimEl.style.opacity = (1 - frac * 0.6).toFixed(3);
    }
    opts.onProgress?.(frac, offset);
  };

  const end = (): void => {
    if (activeInput === null) return;
    const wasLocked = locked === 'vertical';
    const sheet = sheetEl;
    const scrim = scrimEl;
    const offset = lastOffsetPx;
    const vel = velocityY;
    resetState();
    if (!wasLocked || !sheet) return;

    suppressClickUntil = performance.now() + 260;
    delete surface.dataset.sheetDragging;
    const sheetH = Math.max(1, sheet.getBoundingClientRect().height || 320);
    const threshold = Math.max(minCommitPx, sheetH * commitRatio);
    const shouldDismiss =
      offset >= threshold || (vel >= velocityCommit && offset >= 44);

    delete sheet.dataset.sheetDragging;
    if (scrim) scrim.style.opacity = '';
    if (shouldDismiss) {
      sheet.style.willChange = '';
      sheet.style.transform = '';
      onDismiss(Math.max(0, offset));
      return;
    }

    if (prefersReducedMotion() || Math.abs(offset) < 1) {
      sheet.style.transform = '';
      sheet.style.willChange = '';
      opts.onProgress?.(0, 0);
      opts.onCancel?.();
      return;
    }
    sheet.style.transform = '';
    void runWaapiAnimation(
      sheet,
      [
        { transform: `translate3d(0, ${offset.toFixed(1)}px, 0)` },
        { transform: 'translate3d(0, 0, 0)' },
      ],
      {
        duration: MOTION_DURATION.spring,
        easing: MOTION_EASING.springSettled,
        onCleanup: () => {
          sheet.style.willChange = '';
        },
        onComplete: () => {
          opts.onProgress?.(0, 0);
          opts.onCancel?.();
        },
      },
    );
  };

  surface.addEventListener(
    'touchstart',
    (ev: TouchEvent) => {
      if (ev.touches.length !== 1) {
        if (activeInput === 'touch') cancel();
        return;
      }
      const t = ev.touches[0];
      begin('touch', t.clientX, t.clientY, ev.target, null, false);
    },
    { passive: true, signal: sig },
  );
  surface.addEventListener(
    'touchmove',
    (ev: TouchEvent) => {
      if (ev.touches.length !== 1) {
        if (activeInput !== null) cancel();
        return;
      }
      if (activeInput === 'pointer') {
        // Real touch devices fire pointerdown before touchstart; pointermove
        // preventDefault() alone does not suppress native vertical touch panning
        // on non-handle areas (`touch-action: auto`). Cancel touchmove once
        // vertical sheet-drag lock engages (including when touchmove crosses
        // slop ahead of pointermove).
        if (locked === 'none') {
          const t = ev.touches[0];
          move(t.clientX, t.clientY, ev);
        } else if (locked === 'vertical' && ev.cancelable) {
          ev.preventDefault();
        }
        return;
      }
      if (activeInput !== 'touch') return;
      const t = ev.touches[0];
      move(t.clientX, t.clientY, ev);
    },
    { passive: false, signal: sig },
  );
  surface.addEventListener(
    'touchend',
    () => {
      if (activeInput === 'touch') end();
    },
    { passive: true, signal: sig },
  );
  surface.addEventListener(
    'touchcancel',
    () => {
      if (activeInput === 'touch') cancel();
    },
    { passive: true, signal: sig },
  );

  surface.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      if (activeInput !== null) return;
      const isMouse = ev.pointerType === 'mouse';
      if (isMouse && ev.button !== 0) return;
      const isHandle = begin('pointer', ev.clientX, ev.clientY, ev.target, ev.pointerId, isMouse);
      if (activeInput === 'pointer' && isHandle) {
        try {
          surface.setPointerCapture(ev.pointerId);
        } catch {
          // Ignore synthetic events without an active pointer ID.
        }
      }
    },
    { signal: sig },
  );
  surface.addEventListener(
    'pointermove',
    (ev: PointerEvent) => {
      if (activeInput !== 'pointer' || ev.pointerId !== activePointerId) return;
      move(ev.clientX, ev.clientY, ev);
    },
    { signal: sig },
  );
  const finishPointer = (ev: PointerEvent, isCancel: boolean): void => {
    if (activeInput !== 'pointer' || ev.pointerId !== activePointerId) return;
    try {
      if (surface.hasPointerCapture(ev.pointerId)) {
        surface.releasePointerCapture(ev.pointerId);
      }
    } catch {
      // Ignore synthetic events.
    }
    if (isCancel) cancel();
    else end();
  };
  surface.addEventListener(
    'pointerup',
    (ev: PointerEvent) => finishPointer(ev, false),
    { signal: sig },
  );
  surface.addEventListener(
    'pointercancel',
    (ev: PointerEvent) => finishPointer(ev, true),
    { signal: sig },
  );

  surface.addEventListener(
    'click',
    (ev: MouseEvent) => {
      if (performance.now() < suppressClickUntil) {
        ev.preventDefault();
        ev.stopPropagation();
      }
    },
    { capture: true, signal: sig },
  );

  return {
    cancel,
    destroy: () => {
      cancel();
      ac.abort();
    },
  };
}

/**
 * Compositor-only FLIP transition for drag/drop settle, pane swap/reorder, collapse/expand,
 * and split equalize. Snapshots rects before `mutate()`, applies DOM change synchronously,
 * and springs moved elements into their new positions via WAAPI `transform`.
 * @param {!HTMLElement|!Array<!HTMLElement>} elements Element or list of elements to animate.
 * @param {function(): void} mutate Synchronous DOM mutation function.
 * @param {!MotionFlipOpts=} opts Optional duration, easing, and scale flag.
 * @return {!Promise<!MotionResult>} Resolves once all FLIP animations settle.
 */
export async function animateFlip(
  elements: HTMLElement | readonly HTMLElement[],
  mutate: () => void,
  opts: MotionFlipOpts = {},
): Promise<MotionResult> {
  const list = (Array.isArray(elements) ? elements : [elements]).filter(
    (el): el is HTMLElement => Boolean(el && el.isConnected),
  );
  if (prefersReducedMotion() || list.length === 0) {
    mutate();
    return { finished: true, cancelled: false };
  }

  const beforeMap = new Map<HTMLElement, DOMRect>();
  for (const el of list) {
    cancelMotion(el);
    const r = el.getBoundingClientRect();
    if (r.width > 0 || r.height > 0) {
      beforeMap.set(el, r);
    }
  }

  mutate();

  const duration =
    typeof opts.durationMs === 'number' && opts.durationMs >= 0
      ? opts.durationMs
      : MOTION_DURATION.spring;
  const easing = opts.easing || MOTION_EASING.springSettled;
  const useScale = Boolean(opts.scale);

  const tasks: Array<Promise<MotionResult>> = [];
  for (const [el, before] of beforeMap.entries()) {
    if (!el.isConnected) continue;
    const after = el.getBoundingClientRect();
    if (after.width <= 0 && after.height <= 0) continue;
    const dx = before.left - after.left;
    const dy = before.top - after.top;
    const sx = useScale && after.width > 0 ? before.width / after.width : 1;
    const sy = useScale && after.height > 0 ? before.height / after.height : 1;
    const moved =
      Math.abs(dx) >= 1 ||
      Math.abs(dy) >= 1 ||
      (useScale && (Math.abs(sx - 1) >= 0.01 || Math.abs(sy - 1) >= 0.01));
    if (!moved) continue;
    const fromTx = useScale
      ? `translate3d(${dx.toFixed(1)}px, ${dy.toFixed(1)}px, 0) scale(${sx.toFixed(4)}, ${sy.toFixed(4)})`
      : `translate3d(${dx.toFixed(1)}px, ${dy.toFixed(1)}px, 0)`;
    const toTx = useScale ? 'translate3d(0, 0, 0) scale(1, 1)' : 'translate3d(0, 0, 0)';
    const prevOrigin = el.style.transformOrigin;
    if (useScale) el.style.transformOrigin = '0 0';
    tasks.push(
      runWaapiAnimation(
        el,
        [{ transform: fromTx }, { transform: toTx }],
        {
          duration,
          easing,
          onCleanup: () => {
            if (useScale) el.style.transformOrigin = prevOrigin;
          },
        },
      ),
    );
  }

  if (tasks.length === 0) return { finished: true, cancelled: false };
  const results = await Promise.all(tasks);
  return {
    finished: results.every((r) => r.finished),
    cancelled: results.some((r) => r.cancelled),
  };
}

/** Shared runtime motion helper object registered on `window.IMP_COMPONENTS.motion`. */
export const IMP_MOTION: ImpMotionApi = {
  easing: MOTION_EASING,
  duration: MOTION_DURATION,
  prefersReducedMotion,
  cancelMotion,
  animateEnter,
  animateDismiss,
  animateHeight,
  animateScroll,
  cancelScroll,
  animateIconAction,
  attachSlidingIndicator,
  attachSwipePager,
  attachSheetDrag,
  animateFlip,
};
