/**
 * Unified pointer, touch, pen, keyboard, and assistive-technology click-commit press primitive.
 * Domain-free, zero-dependency headless behavior (`ui/SPEC.md` §3.1).
 */

export type InputModality = 'mouse' | 'touch' | 'pen' | 'keyboard' | 'virtual';

export interface PressEvent {
  readonly target: HTMLElement;
  /** `'virtual'` marks assistive-technology synthetic clicks (`detail === 0` with no prior key/pointer press). */
  readonly modality: InputModality;
  readonly shiftKey: boolean;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
}

export interface PressOptions {
  readonly signal: AbortSignal;
  readonly disabled?: () => boolean;
  readonly onPress: (ev: PressEvent) => void;
  /** Fires after 500ms on coarse/stylus pointers unless slop-canceled; never suppresses `contextmenu`. */
  readonly onLongPress?: (ev: PressEvent) => void;
  readonly onPressChange?: (pressed: boolean) => void;
}

const FINE_SLOP_PX = 4;
const TOUCH_SLOP_PX = 10;
const TOUCH_HIGHLIGHT_DELAY_MS = 45;
const LONG_PRESS_MS = 500;
const MODALITY_TTL_MS = 500;
const SUPPRESS_CLICK_TTL_MS = 400;

const NATIVE_BUTTON_INPUT_TYPES = new Set(['button', 'submit', 'reset', 'image']);
const NATIVE_SPACE_INPUT_TYPES = new Set(['button', 'submit', 'reset', 'image', 'checkbox', 'radio']);

interface ModifierSource {
  readonly shiftKey: boolean;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
}

interface ActivePointer {
  readonly id: number;
  readonly modality: 'mouse' | 'touch' | 'pen';
  readonly startX: number;
  readonly startY: number;
  readonly controller: AbortController;
  canceled: boolean;
  longPressed: boolean;
}

function nowMs(): number {
  return typeof performance !== 'undefined' ? performance.now() : Date.now();
}

function pointerModality(pointerType: string): 'mouse' | 'touch' | 'pen' {
  if (pointerType === 'touch' || pointerType === 'pen') return pointerType;
  return 'mouse';
}

function isNativeEnterTarget(el: HTMLElement): boolean {
  const tag = el.tagName;
  if (tag === 'BUTTON' || tag === 'SUMMARY') return true;
  if ((tag === 'A' || tag === 'AREA') && el.hasAttribute('href')) return true;
  if (tag === 'INPUT') {
    return NATIVE_BUTTON_INPUT_TYPES.has((el as HTMLInputElement).type.toLowerCase());
  }
  return false;
}

function isNativeSpaceTarget(el: HTMLElement): boolean {
  const tag = el.tagName;
  if (tag === 'BUTTON' || tag === 'SUMMARY') return true;
  if (tag === 'INPUT') {
    return NATIVE_SPACE_INPUT_TYPES.has((el as HTMLInputElement).type.toLowerCase());
  }
  return false;
}

function isLinkWithoutButtonRole(el: HTMLElement): boolean {
  const tag = el.tagName;
  return (tag === 'A' || tag === 'AREA') && el.hasAttribute('href') && el.getAttribute('role') !== 'button';
}

function isNestedInteractiveTarget(host: HTMLElement, target: EventTarget | null): boolean {
  if (!(target instanceof Element) || target === host) return false;
  const hit = target.closest(
    'button, input, textarea, select, summary, a[href], area[href], [contenteditable=""], [contenteditable="true"]',
  );
  return hit !== null && hit !== host && host.contains(hit);
}

function isPointInside(el: HTMLElement, x: number, y: number): boolean {
  const rect = el.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return true;
  return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

function isComposingKey(ev: KeyboardEvent): boolean {
  return ev.isComposing || ev.keyCode === 229 || ev.key === 'Process' || ev.key === 'Dead';
}

export function attachPress(el: HTMLElement, opts: PressOptions): void {
  const { signal } = opts;
  if (signal.aborted) return;

  const doc = el.ownerDocument;
  const win = doc.defaultView;

  let pressed = false;
  let activePointer: ActivePointer | null = null;
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;
  let longPressTimer: ReturnType<typeof setTimeout> | null = null;
  let committedPointer: { readonly modality: 'mouse' | 'touch' | 'pen'; readonly expiresAt: number } | null = null;
  let pendingKeyboardUntil = 0;
  let suppressClickUntil = 0;
  let spaceActive = false;
  let spaceCanceled = false;
  let enterActive = false;

  const isDisabled = (): boolean =>
    Boolean(opts.disabled?.()) ||
    el.inert ||
    el.hasAttribute('disabled') ||
    el.getAttribute('aria-disabled') === 'true';

  const makeEvent = (modality: InputModality, src: ModifierSource): PressEvent => ({
    target: el,
    modality,
    shiftKey: src.shiftKey,
    metaKey: src.metaKey,
    ctrlKey: src.ctrlKey,
    altKey: src.altKey,
  });

  const setPressed = (next: boolean): void => {
    if (pressed === next) return;
    pressed = next;
    el.toggleAttribute('data-pressed', next);
    opts.onPressChange?.(next);
  };

  const clearTimers = (): void => {
    if (highlightTimer !== null) {
      clearTimeout(highlightTimer);
      highlightTimer = null;
    }
    if (longPressTimer !== null) {
      clearTimeout(longPressTimer);
      longPressTimer = null;
    }
  };

  const releaseActivePointer = (): void => {
    clearTimers();
    if (activePointer !== null) {
      const ctrl = activePointer.controller;
      activePointer = null;
      ctrl.abort();
    }
  };

  const markPointerCanceled = (): void => {
    if (activePointer === null || activePointer.canceled) return;
    activePointer.canceled = true;
    clearTimers();
    committedPointer = null;
    if (!spaceActive && !enterActive) {
      setPressed(false);
    }
  };

  const abortPointerPress = (suppressClick: boolean): void => {
    if (activePointer === null) return;
    activePointer.canceled = true;
    releaseActivePointer();
    committedPointer = null;
    if (suppressClick) {
      suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
    }
    if (!spaceActive && !enterActive) {
      setPressed(false);
    }
  };

  el.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      if (isDisabled() || !ev.isPrimary || isNestedInteractiveTarget(el, ev.target)) return;
      if (ev.pointerType === 'mouse' ? ev.button !== 0 : ev.button > 0) return;

      releaseActivePointer();
      committedPointer = null;
      pendingKeyboardUntil = 0;
      suppressClickUntil = 0;

      const modality = pointerModality(ev.pointerType);
      const slop = modality === 'touch' ? TOUCH_SLOP_PX : FINE_SLOP_PX;
      const controller = new AbortController();
      const pointer: ActivePointer = {
        id: ev.pointerId,
        modality,
        startX: ev.clientX,
        startY: ev.clientY,
        controller,
        canceled: false,
        longPressed: false,
      };
      activePointer = pointer;

      if (modality === 'touch') {
        highlightTimer = setTimeout(() => {
          highlightTimer = null;
          if (activePointer === pointer && !pointer.canceled && !pointer.longPressed && !isDisabled()) {
            setPressed(true);
          }
        }, TOUCH_HIGHLIGHT_DELAY_MS);
      } else {
        setPressed(true);
      }

      if (opts.onLongPress && (modality === 'touch' || modality === 'pen')) {
        const mods: ModifierSource = {
          shiftKey: ev.shiftKey,
          metaKey: ev.metaKey,
          ctrlKey: ev.ctrlKey,
          altKey: ev.altKey,
        };
        longPressTimer = setTimeout(() => {
          longPressTimer = null;
          if (activePointer !== pointer || pointer.canceled || isDisabled()) return;
          pointer.longPressed = true;
          suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
          setPressed(false);
          opts.onLongPress?.(makeEvent(modality, mods));
        }, LONG_PRESS_MS);
      }

      const trackOpts: AddEventListenerOptions = { passive: true, signal: controller.signal };
      const globalTarget: EventTarget = win ?? doc;

      globalTarget.addEventListener(
        'pointermove',
        (raw: Event) => {
          const move = raw as PointerEvent;
          if (activePointer !== pointer || move.pointerId !== pointer.id || pointer.canceled) return;
          const dist = Math.hypot(move.clientX - pointer.startX, move.clientY - pointer.startY);
          if (dist > slop || !isPointInside(el, move.clientX, move.clientY)) {
            markPointerCanceled();
          }
        },
        trackOpts,
      );

      globalTarget.addEventListener(
        'pointerup',
        (raw: Event) => {
          const up = raw as PointerEvent;
          if (activePointer !== pointer || up.pointerId !== pointer.id) return;
          const inside = isPointInside(el, up.clientX, up.clientY);
          const dist = Math.hypot(up.clientX - pointer.startX, up.clientY - pointer.startY);
          const valid = !pointer.canceled && !pointer.longPressed && !isDisabled() && inside && dist <= slop;
          releaseActivePointer();
          if (!spaceActive && !enterActive) {
            setPressed(false);
          }
          if (valid) {
            committedPointer = { modality: pointer.modality, expiresAt: nowMs() + MODALITY_TTL_MS };
          } else {
            committedPointer = null;
            if (inside) {
              suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
            }
          }
        },
        trackOpts,
      );

      globalTarget.addEventListener(
        'pointercancel',
        (raw: Event) => {
          const cancel = raw as PointerEvent;
          if (activePointer === pointer && cancel.pointerId === pointer.id) {
            abortPointerPress(true);
          }
        },
        trackOpts,
      );

      el.addEventListener(
        'lostpointercapture',
        (cap: PointerEvent) => {
          if (activePointer === pointer && cap.pointerId === pointer.id) {
            abortPointerPress(true);
          }
        },
        trackOpts,
      );

      globalTarget.addEventListener(
        'scroll',
        (sev: Event) => {
          if (activePointer !== pointer) return;
          const t = sev.target;
          if (t === doc || t === win || (t instanceof Node && t.contains(el))) {
            markPointerCanceled();
          }
        },
        { capture: true, passive: true, signal: controller.signal },
      );

      if (win) {
        win.addEventListener('blur', () => abortPointerPress(false), trackOpts);
      }
    },
    { passive: true, signal },
  );

  el.addEventListener(
    'keydown',
    (ev: KeyboardEvent) => {
      if (isComposingKey(ev)) return;

      if (ev.key === 'Escape' && spaceActive) {
        spaceCanceled = true;
        pendingKeyboardUntil = 0;
        suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
        if (!enterActive && activePointer === null) {
          setPressed(false);
        }
        return;
      }

      if (ev.defaultPrevented || isDisabled() || isNestedInteractiveTarget(el, ev.target)) return;

      if (ev.key === 'Enter') {
        if (ev.repeat) {
          if (isNativeEnterTarget(el)) {
            suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
          } else {
            ev.preventDefault();
          }
          return;
        }
        suppressClickUntil = 0;
        committedPointer = null;
        enterActive = true;
        setPressed(true);
        if (isNativeEnterTarget(el)) {
          pendingKeyboardUntil = nowMs() + MODALITY_TTL_MS;
        } else {
          ev.preventDefault();
          opts.onPress(makeEvent('keyboard', ev));
        }
        return;
      }

      if (ev.key === ' ' || ev.key === 'Spacebar') {
        if (isLinkWithoutButtonRole(el)) return;
        const nativeSpace = isNativeSpaceTarget(el);
        if (!nativeSpace) {
          ev.preventDefault();
        }
        if (ev.repeat) return;
        suppressClickUntil = 0;
        committedPointer = null;
        spaceActive = true;
        spaceCanceled = false;
        setPressed(true);
      }
    },
    { signal },
  );

  el.addEventListener(
    'keyup',
    (ev: KeyboardEvent) => {
      if (ev.key === 'Enter' && enterActive) {
        enterActive = false;
        if (!spaceActive && activePointer === null) {
          setPressed(false);
        }
        return;
      }

      if ((ev.key === ' ' || ev.key === 'Spacebar') && spaceActive) {
        const canceled = spaceCanceled;
        spaceActive = false;
        spaceCanceled = false;
        if (!enterActive && activePointer === null) {
          setPressed(false);
        }
        const nativeSpace = isNativeSpaceTarget(el);
        if (canceled || isDisabled()) {
          if (nativeSpace) {
            ev.preventDefault();
            suppressClickUntil = nowMs() + SUPPRESS_CLICK_TTL_MS;
          }
          return;
        }
        if (nativeSpace) {
          pendingKeyboardUntil = nowMs() + MODALITY_TTL_MS;
        } else {
          ev.preventDefault();
          if (!isNestedInteractiveTarget(el, ev.target)) {
            opts.onPress(makeEvent('keyboard', ev));
          }
        }
      }
    },
    { signal },
  );

  el.addEventListener(
    'blur',
    () => {
      spaceActive = false;
      spaceCanceled = false;
      enterActive = false;
      pendingKeyboardUntil = 0;
      if (activePointer === null) {
        setPressed(false);
      }
    },
    { passive: true, signal },
  );

  el.addEventListener(
    'click',
    (ev: MouseEvent) => {
      const t = nowMs();
      if (isDisabled()) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        committedPointer = null;
        pendingKeyboardUntil = 0;
        return;
      }
      if (t < suppressClickUntil) {
        suppressClickUntil = 0;
        committedPointer = null;
        pendingKeyboardUntil = 0;
        ev.preventDefault();
        ev.stopImmediatePropagation();
        return;
      }
      if (isNestedInteractiveTarget(el, ev.target)) return;

      let modality: InputModality;
      if (ev.detail === 0 && t <= pendingKeyboardUntil) {
        modality = 'keyboard';
      } else if (committedPointer !== null && t <= committedPointer.expiresAt) {
        modality = committedPointer.modality;
      } else if (ev.detail === 0) {
        modality = 'virtual';
      } else {
        const pt = 'pointerType' in ev ? String((ev as PointerEvent).pointerType) : '';
        modality = pt === 'touch' || pt === 'pen' ? pt : 'mouse';
      }

      committedPointer = null;
      pendingKeyboardUntil = 0;
      opts.onPress(makeEvent(modality, ev));
    },
    { signal },
  );

  signal.addEventListener(
    'abort',
    () => {
      releaseActivePointer();
      committedPointer = null;
      pendingKeyboardUntil = 0;
      suppressClickUntil = 0;
      spaceActive = false;
      spaceCanceled = false;
      enterActive = false;
      setPressed(false);
    },
    { once: true },
  );
}
