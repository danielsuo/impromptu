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

type LogicalSide = 'top' | 'bottom' | 'start' | 'end';
type Align = 'center' | 'start' | 'end';

const DEFAULT_PLACEMENT: Placement = 'bottom-start';
const DEFAULT_OFFSET_PX = 6;
const SAFE_PADDING_PX = 8;
const ARROW_EDGE_PADDING_PX = 8;

interface SafeWorkRectHost extends Element {
  readonly safeWorkRect?: DOMRectReadOnly | { readonly value: DOMRectReadOnly };
}

function makeDomRect(x: number, y: number, width: number, height: number): DOMRectReadOnly {
  const w = Math.max(0, width);
  const h = Math.max(0, height);
  if (typeof DOMRectReadOnly === 'function') {
    return new DOMRectReadOnly(x, y, w, h);
  }
  return {
    x,
    y,
    width: w,
    height: h,
    top: y,
    right: x + w,
    bottom: y + h,
    left: x,
    toJSON() {
      return { x, y, width: w, height: h, top: y, right: x + w, bottom: y + h, left: x };
    },
  };
}

function clamp(value: number, min: number, max: number): number {
  if (max <= min) return min;
  return Math.min(max, Math.max(min, value));
}

function roundHalf(value: number): number {
  const r = Math.round(value * 2) / 2;
  return r === 0 ? 0 : r;
}

function parsePlacement(placement: Placement): { side: LogicalSide; align: Align } {
  const dash = placement.indexOf('-');
  if (dash === -1) {
    return { side: placement as LogicalSide, align: 'center' };
  }
  return {
    side: placement.slice(0, dash) as LogicalSide,
    align: placement.slice(dash + 1) as Align,
  };
}

function composePlacement(side: LogicalSide, align: Align): Placement {
  return align === 'center' ? side : `${side}-${align}`;
}

function oppositeSide(side: LogicalSide): LogicalSide {
  switch (side) {
    case 'top':
      return 'bottom';
    case 'bottom':
      return 'top';
    case 'start':
      return 'end';
    case 'end':
      return 'start';
  }
}

function toPhysicalSide(side: LogicalSide, rtl: boolean): PhysicalSide {
  if (side === 'start') return rtl ? 'right' : 'left';
  if (side === 'end') return rtl ? 'left' : 'right';
  return side;
}

function readPxVar(style: CSSStyleDeclaration, name: string): number {
  const raw = style.getPropertyValue(name).trim();
  if (raw === '') return 0;
  const parsed = Number.parseFloat(raw);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
}

function isRtlContext(el: Element | null, win: Window | null): boolean {
  if (!el) return false;
  if (win && typeof win.getComputedStyle === 'function') {
    const dir = win.getComputedStyle(el).direction;
    if (dir === 'rtl') return true;
    if (dir === 'ltr') return false;
  }
  return el.closest('[dir]')?.getAttribute('dir') === 'rtl';
}

function isRectObject(val: unknown): val is DOMRectReadOnly {
  return (
    typeof val === 'object' &&
    val !== null &&
    typeof (val as DOMRectReadOnly).left === 'number' &&
    typeof (val as DOMRectReadOnly).top === 'number' &&
    typeof (val as DOMRectReadOnly).width === 'number' &&
    typeof (val as DOMRectReadOnly).height === 'number'
  );
}

/**
 * Resolves the active `safeWorkRect` from an enclosing `[data-safe-work-rect]` host or `visualViewport`
 * minus `--imp-reserve-{top,bottom,start,end}`, `--imp-inset-{top,right,bottom,left}`, and `--imp-inset-kb`.
 */
export function resolveSafeWorkRect(context?: Element | null): DOMRectReadOnly {
  const doc = context?.ownerDocument ?? (typeof document !== 'undefined' ? document : null);
  const win = doc?.defaultView ?? (typeof window !== 'undefined' ? window : null);
  if (!doc || !win) return makeDomRect(0, 0, 0, 0);

  const shell = (context?.closest?.('[data-safe-work-rect]') ??
    doc.querySelector('[data-safe-work-rect]')) as SafeWorkRectHost | null;
  if (shell?.safeWorkRect !== undefined) {
    const candidate = shell.safeWorkRect;
    if (isRectObject(candidate)) return candidate;
    if (typeof candidate === 'object' && candidate !== null && isRectObject(candidate.value)) {
      return candidate.value;
    }
  }

  const vv = win.visualViewport;
  const vpLeft = vv?.offsetLeft ?? 0;
  const vpTop = vv?.offsetTop ?? 0;
  const vpWidth = vv?.width ?? win.innerWidth;
  const vpHeight = vv?.height ?? win.innerHeight;
  const vpRight = vpLeft + vpWidth;
  const vpBottom = vpTop + vpHeight;

  const source = shell ?? doc.documentElement;
  const style = win.getComputedStyle(source);
  const rtl = style.direction === 'rtl';

  const reserveTop = readPxVar(style, '--imp-reserve-top');
  const reserveBottom = readPxVar(style, '--imp-reserve-bottom');
  const reserveStart = readPxVar(style, '--imp-reserve-start');
  const reserveEnd = readPxVar(style, '--imp-reserve-end');
  const reserveLeft = rtl ? reserveEnd : reserveStart;
  const reserveRight = rtl ? reserveStart : reserveEnd;

  const insetTop = readPxVar(style, '--imp-inset-top');
  const insetRight = readPxVar(style, '--imp-inset-right');
  const insetBottom = readPxVar(style, '--imp-inset-bottom');
  const insetLeft = readPxVar(style, '--imp-inset-left');

  // Avoid double-counting keyboard height already deducted from `visualViewport.height`.
  const kbVar = readPxVar(style, '--imp-inset-kb');
  const vvShrink = Math.max(0, win.innerHeight - vpBottom);
  const extraKb = Math.max(0, kbVar - vvShrink);

  const left = vpLeft + Math.max(reserveLeft, insetLeft);
  const top = vpTop + Math.max(reserveTop, insetTop);
  const right = vpRight - Math.max(reserveRight, insetRight);
  const bottom = vpBottom - Math.max(reserveBottom, insetBottom) - extraKb;

  return makeDomRect(left, top, right - left, bottom - top);
}

/** Pure deterministic Top-Layer placement solver (flip, shift, clamp, arrow, `--imp-transform-origin`). */
export function computeFloatingPosition(input: ComputeFloatingInput): FloatingPosition {
  const { anchorRect: anchor, safeRect: safe } = input;
  const floatW = Math.max(0, input.floatingSize.width);
  const floatH = Math.max(0, input.floatingSize.height);
  const offset = input.offset ?? DEFAULT_OFFSET_PX;
  const doFlip = input.flip ?? true;
  const doShift = input.shift ?? true;
  const rtl = input.rtl ?? false;
  const rawPad = Math.max(0, input.padding ?? SAFE_PADDING_PX);

  const padX = safe.width >= rawPad * 2 ? rawPad : 0;
  const padY = safe.height >= rawPad * 2 ? rawPad : 0;
  const minX = safe.left + padX;
  const maxX = safe.right - padX;
  const minY = safe.top + padY;
  const maxY = safe.bottom - padY;
  const innerW = Math.max(0, maxX - minX);
  const innerH = Math.max(0, maxY - minY);

  const parsed = parsePlacement(input.placement ?? DEFAULT_PLACEMENT);
  let logicalSide = parsed.side;
  const align = parsed.align;

  const spaceFor = (phys: PhysicalSide): number => {
    switch (phys) {
      case 'top':
        return anchor.top - offset - minY;
      case 'bottom':
        return maxY - (anchor.bottom + offset);
      case 'left':
        return anchor.left - offset - minX;
      case 'right':
        return maxX - (anchor.right + offset);
    }
  };

  let side = toPhysicalSide(logicalSide, rtl);
  const needed = side === 'top' || side === 'bottom' ? floatH : floatW;
  const primarySpace = spaceFor(side);

  if (doFlip && needed > primarySpace) {
    const altLogical = oppositeSide(logicalSide);
    const altPhysical = toPhysicalSide(altLogical, rtl);
    if (spaceFor(altPhysical) > primarySpace) {
      logicalSide = altLogical;
      side = altPhysical;
    }
  }

  const chosenSpace = spaceFor(side);
  const isVertical = side === 'top' || side === 'bottom';

  const maxWidth = isVertical
    ? innerW
    : chosenSpace > 0
      ? Math.min(innerW, chosenSpace)
      : innerW;
  const maxHeight = !isVertical
    ? innerH
    : chosenSpace > 0
      ? Math.min(innerH, chosenSpace)
      : innerH;

  const effW = Math.min(floatW, maxWidth);
  const effH = Math.min(floatH, maxHeight);

  let x: number;
  let y: number;

  if (isVertical) {
    y = side === 'bottom' ? anchor.bottom + offset : anchor.top - offset - effH;
    if (align === 'start') {
      x = rtl ? anchor.right - effW : anchor.left;
    } else if (align === 'end') {
      x = rtl ? anchor.left : anchor.right - effW;
    } else {
      x = anchor.left + (anchor.width - effW) * 0.5;
    }
  } else {
    x = side === 'right' ? anchor.right + offset : anchor.left - offset - effW;
    if (align === 'start') {
      y = anchor.top;
    } else if (align === 'end') {
      y = anchor.bottom - effH;
    } else {
      y = anchor.top + (anchor.height - effH) * 0.5;
    }
  }

  if (doShift) {
    x = clamp(x, minX, maxX - effW);
    y = clamp(y, minY, maxY - effH);
  } else {
    // Even without cross-axis padding shift, never escape the outer `safeWorkRect`.
    x = clamp(x, safe.left, safe.right - effW);
    y = clamp(y, safe.top, safe.bottom - effH);
  }

  const anchorCenterX = anchor.left + anchor.width * 0.5;
  const anchorCenterY = anchor.top + anchor.height * 0.5;

  let originX: number;
  let originY: number;
  if (side === 'bottom') {
    originX = clamp(anchorCenterX - x, 0, effW);
    originY = 0;
  } else if (side === 'top') {
    originX = clamp(anchorCenterX - x, 0, effW);
    originY = effH;
  } else if (side === 'right') {
    originX = 0;
    originY = clamp(anchorCenterY - y, 0, effH);
  } else {
    originX = effW;
    originY = clamp(anchorCenterY - y, 0, effH);
  }

  let arrowX: number | null = null;
  let arrowY: number | null = null;
  if (input.arrowSize) {
    const aw = Math.max(0, input.arrowSize.width);
    const ah = Math.max(0, input.arrowSize.height);
    if (isVertical) {
      const pad = Math.min(ARROW_EDGE_PADDING_PX, Math.max(0, (effW - aw) * 0.5));
      arrowX = roundHalf(clamp(anchorCenterX - x - aw * 0.5, pad, effW - aw - pad));
    } else {
      const pad = Math.min(ARROW_EDGE_PADDING_PX, Math.max(0, (effH - ah) * 0.5));
      arrowY = roundHalf(clamp(anchorCenterY - y - ah * 0.5, pad, effH - ah - pad));
    }
  }

  return {
    x: roundHalf(x),
    y: roundHalf(y),
    placement: composePlacement(logicalSide, align),
    side,
    maxWidth: Math.max(0, Math.floor(maxWidth)),
    maxHeight: Math.max(0, Math.floor(maxHeight)),
    transformOrigin: `${roundHalf(originX)}px ${roundHalf(originY)}px`,
    arrowX,
    arrowY,
  };
}

function measureUnscaled(el: HTMLElement): { width: number; height: number } {
  const ow = el.offsetWidth;
  const oh = el.offsetHeight;
  if (ow > 0 || oh > 0) {
    return { width: ow, height: oh };
  }
  const rect = el.getBoundingClientRect();
  return { width: rect.width, height: rect.height };
}

/** Positions a Top-Layer `popover="manual"` surface against `anchor` and keeps it live until `signal` aborts. */
export function attachFloating(
  anchor: HTMLElement,
  floating: HTMLElement,
  opts: FloatingOptions,
): { update(): void } {
  const { signal } = opts;
  if (signal.aborted) {
    return { update: () => {} };
  }

  const doc = floating.ownerDocument;
  const win = doc.defaultView;
  let rafId: number | null = null;

  // Override UA Top-Layer `[popover] { inset: 0; margin: auto }` centering while preserving CSS `transform`.
  floating.style.position = 'fixed';
  floating.style.inset = 'auto';
  floating.style.margin = '0';

  const update = (): void => {
    if (signal.aborted || !anchor.isConnected || !floating.isConnected) return;

    const safe = opts.safeRect ? opts.safeRect() : resolveSafeWorkRect(anchor);
    const anchorRect = anchor.getBoundingClientRect();
    const rtl = isRtlContext(anchor, win);

    // Reset prior viewport clamp in the same task before measuring so reopening room flips accurately.
    floating.style.maxInlineSize = '';
    floating.style.maxBlockSize = '';
    if (opts.matchWidth) {
      const innerMax = Math.max(0, safe.width - (safe.width >= SAFE_PADDING_PX * 2 ? SAFE_PADDING_PX * 2 : 0));
      const matched = Math.min(anchorRect.width, innerMax);
      floating.style.inlineSize = `${roundHalf(matched)}px`;
    }

    const floatingSize = measureUnscaled(floating);
    const arrowSize = opts.arrow ? measureUnscaled(opts.arrow) : undefined;

    const pos = computeFloatingPosition({
      anchorRect,
      floatingSize,
      safeRect: safe,
      rtl,
      ...(opts.placement !== undefined ? { placement: opts.placement } : {}),
      ...(opts.offset !== undefined ? { offset: opts.offset } : {}),
      ...(opts.flip !== undefined ? { flip: opts.flip } : {}),
      ...(opts.shift !== undefined ? { shift: opts.shift } : {}),
      ...(arrowSize !== undefined ? { arrowSize } : {}),
    });

    floating.style.left = `${pos.x}px`;
    floating.style.top = `${pos.y}px`;
    floating.style.maxInlineSize = `${pos.maxWidth}px`;
    floating.style.maxBlockSize = `${pos.maxHeight}px`;
    floating.style.setProperty('--imp-transform-origin', pos.transformOrigin);
    floating.dataset.placement = pos.placement;
    floating.dataset.side = pos.side;

    if (opts.arrow) {
      opts.arrow.style.position = 'absolute';
      opts.arrow.style.left = pos.arrowX !== null ? `${pos.arrowX}px` : '';
      opts.arrow.style.top = pos.arrowY !== null ? `${pos.arrowY}px` : '';
      opts.arrow.dataset.side = pos.side;
    }
  };

  const schedule = (): void => {
    if (signal.aborted || rafId !== null) return;
    if (win && typeof win.requestAnimationFrame === 'function') {
      rafId = win.requestAnimationFrame(() => {
        rafId = null;
        update();
      });
    } else {
      update();
    }
  };

  let observer: ResizeObserver | null = null;
  if (typeof ResizeObserver === 'function') {
    observer = new ResizeObserver(schedule);
    observer.observe(anchor);
    observer.observe(floating);
    const shell = anchor.closest('[data-safe-work-rect]');
    if (shell) observer.observe(shell);
  }

  if (win) {
    win.addEventListener('scroll', schedule, { capture: true, passive: true, signal });
    win.addEventListener('resize', schedule, { passive: true, signal });
    const vv = win.visualViewport;
    if (vv) {
      vv.addEventListener('resize', schedule, { passive: true, signal });
      vv.addEventListener('scroll', schedule, { passive: true, signal });
    }
  }

  signal.addEventListener(
    'abort',
    () => {
      if (rafId !== null && win && typeof win.cancelAnimationFrame === 'function') {
        win.cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (observer !== null) {
        observer.disconnect();
        observer = null;
      }
    },
    { once: true },
  );

  update();
  return { update };
}
