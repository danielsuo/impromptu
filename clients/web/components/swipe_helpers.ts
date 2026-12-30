// Shared lazy 4-slot logical row-swipe helper (start/end x short/long) for inbox-style scrollers.
// Zero I/O, zero JSON serialization, no paired .css (lazy adoptedStyleSheets in @layer components).

import { getActiveModalRoot, hasOpenOverlay } from '../core/focus';
import { attachDrag, isInOsEdgeGuard, rubberBand } from '../core/gesture';
import { getMotionScale, hapticTick } from '../core/motion';
import { type IconName, renderIconSvg } from './icon';
import { isEsc, isInHorizontalScroller, isInInactivePane, isRtl } from './scroll_helpers';

/** Logical swipe side (`start` = drag toward inline-end; `end` = drag toward inline-start). */
export type SwipeSide = 'start' | 'end';
/** Active or resting swipe tier resolved from inline drag distance and hysteresis. */
export type SwipeTier = 'none' | 'short' | 'long';
/** Armed swipe tier delivered on commit. */
export type SwipeActiveTier = 'short' | 'long';
/** Semantic tone for the swipe reveal rail. */
export type SwipeTone = 'accent' | 'ok' | 'warn' | 'danger' | 'neutral';
/** Action reversibility class (`one_way` snaps back cleanly and skips pre-confirm haptic). */
export type SwipeDoor = 'read' | 'two_way' | 'one_way';

export interface SwipeAction {
  readonly id: string;
  readonly label: string;
  readonly armedLabel?: string;
  readonly icon?: IconName | string;
  readonly tone?: SwipeTone;
  readonly door?: SwipeDoor;
}

export interface SwipeSideConfig {
  readonly short?: SwipeAction | null;
  readonly long?: SwipeAction | null;
}

export interface RowSwipeConfig {
  readonly start?: SwipeSideConfig | null;
  readonly end?: SwipeSideConfig | null;
}

export interface ResolveSwipeTierOptions {
  readonly shortThresholdPx?: number | undefined;
  readonly longThresholdPx?: number | undefined;
  readonly rowWidth?: number | undefined;
  readonly hysteresisPx?: number | undefined;
  readonly currentTier?: SwipeTier | undefined;
  readonly hasShort?: boolean | undefined;
  readonly hasLong?: boolean | undefined;
  readonly config?: RowSwipeConfig | null | undefined;
}

export interface RowSwipeCommitDetail {
  readonly row: HTMLElement;
  readonly side: SwipeSide;
  readonly tier: SwipeActiveTier;
  readonly action: SwipeAction;
  readonly inlineDx: number;
  readonly reduced: boolean;
}

export interface RowSwipeOptions {
  readonly rowSelector: string;
  readonly surfaceSelector?: string | undefined;
  readonly allowSurfaceSelector?: string | undefined;
  readonly resolveRow: (row: HTMLElement) => RowSwipeConfig | null | undefined;
  readonly onCommit: (detail: RowSwipeCommitDetail) => void;
  readonly canStart?: ((row: HTMLElement, ev: PointerEvent) => boolean) | undefined;
  readonly shortThresholdPx?: number | undefined;
  readonly longThresholdPx?: number | undefined;
  readonly hysteresisPx?: number | undefined;
  readonly clickSuppressMs?: number | undefined;
  readonly signal?: AbortSignal | undefined;
}

export interface RowSwipeHandle {
  cancel(): void;
  dispose(): void;
}

export const DEFAULT_SWIPE_SHORT_PX = 80;
export const DEFAULT_SWIPE_LONG_MIN_PX = 176;
export const DEFAULT_SWIPE_LONG_MAX_PX = 240;
export const DEFAULT_SWIPE_LONG_RATIO = 0.45;
export const DEFAULT_SWIPE_HYSTERESIS_PX = 14;
export const DEFAULT_SWIPE_CLICK_SUPPRESS_MS = 260;

export const SWIPE_RAIL_PART = 'swipe-rail' as const;
export const SWIPE_LABEL_PART = 'swipe-label' as const;
export const SWIPE_ICON_PART = 'swipe-icon' as const;

const ALWAYS_BLOCK_SEL =
  'a[href],input,select,textarea,imp-button,[contenteditable]:not([contenteditable="false"]),[data-no-swipe]';
const BTN_SEL = 'button,[role="button"]';
const TONES: ReadonlySet<string> = new Set<SwipeTone>(['accent', 'ok', 'warn', 'danger', 'neutral']);
const styledDocs = new WeakSet<Document>();

const SWIPE_CSS = `@layer components {
[data-imp-swipe-row] {
  position: relative;
  overflow: hidden;
  contain: layout style;
}
[data-imp-swipe-row] > [data-part="swipe-rail"] {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  gap: var(--imp-space-2);
  padding-inline: var(--imp-space-4);
  background: var(--imp-surface-3);
  color: var(--imp-fg-muted);
  font-family: var(--imp-font-sans);
  font-size: var(--imp-fs-xs);
  font-weight: var(--imp-fw-semibold);
  line-height: var(--imp-lh-control);
  letter-spacing: var(--imp-track-body);
  white-space: nowrap;
  opacity: 0;
  visibility: hidden;
  pointer-events: none;
  user-select: none;
  transition: opacity var(--imp-duration-fast) var(--imp-ease-standard),
    background-color var(--imp-duration-fast) var(--imp-ease-standard),
    color var(--imp-duration-fast) var(--imp-ease-standard);
}
[data-imp-swipe-row][data-swiping="true"] > [data-part="swipe-rail"] {
  opacity: 1;
  visibility: visible;
}
[data-imp-swipe-row][data-swipe-side="start"] > [data-part="swipe-rail"] {
  justify-content: flex-start;
}
[data-imp-swipe-row][data-swipe-side="end"] > [data-part="swipe-rail"] {
  justify-content: flex-end;
}
[data-imp-swipe-row][data-swipe-tone="accent"] > [data-part="swipe-rail"] {
  background: var(--imp-accent-soft);
  color: var(--imp-on-accent-soft);
}
[data-imp-swipe-row][data-swipe-tone="ok"] > [data-part="swipe-rail"] {
  background: var(--imp-ok-soft);
  color: var(--imp-on-ok-soft);
}
[data-imp-swipe-row][data-swipe-tone="warn"] > [data-part="swipe-rail"] {
  background: var(--imp-warn-soft);
  color: var(--imp-on-warn-soft);
}
[data-imp-swipe-row][data-swipe-tone="danger"] > [data-part="swipe-rail"] {
  background: var(--imp-danger-soft);
  color: var(--imp-on-danger-soft);
}
[data-imp-swipe-row][data-swipe-armed="true"][data-swipe-tone="neutral"] > [data-part="swipe-rail"] {
  background: var(--imp-surface-4);
  color: var(--imp-fg);
}
[data-imp-swipe-row][data-swipe-armed="true"][data-swipe-tone="accent"] > [data-part="swipe-rail"] {
  background: var(--imp-accent);
  color: var(--imp-accent-fg);
}
[data-imp-swipe-row][data-swipe-armed="true"][data-swipe-tone="ok"] > [data-part="swipe-rail"] {
  background: var(--imp-ok);
  color: var(--imp-ok-fg);
}
[data-imp-swipe-row][data-swipe-armed="true"][data-swipe-tone="warn"] > [data-part="swipe-rail"] {
  background: var(--imp-warn);
  color: var(--imp-warn-fg);
}
[data-imp-swipe-row][data-swipe-armed="true"][data-swipe-tone="danger"] > [data-part="swipe-rail"] {
  background: var(--imp-danger);
  color: var(--imp-danger-fg);
}
[data-imp-swipe-row] > [data-part="swipe-rail"] > [data-part="swipe-icon"] {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
}
[data-imp-swipe-row] > [data-part="swipe-rail"] > [data-part="swipe-icon"][hidden] {
  display: none;
}
[data-imp-swipe-row] > [data-part="swipe-rail"] > [data-part="swipe-label"] {
  overflow: hidden;
  text-overflow: ellipsis;
}
[data-imp-swipe-row][data-swipe-reduced="true"] > [data-part="swipe-rail"] {
  inset-block: var(--imp-space-1) auto;
  inset-inline: auto var(--imp-space-2);
  padding-block: var(--imp-space-0h);
  padding-inline: var(--imp-space-2);
  border: var(--imp-border-width) solid var(--imp-border-strong);
  border-radius: var(--imp-radius-full);
  z-index: var(--imp-z-raised);
  transition: none;
}
[data-imp-swipe-row] > [data-imp-swipe-surface] {
  position: relative;
  transition: transform var(--imp-duration-fast) var(--imp-ease-standard);
}
[data-imp-swipe-row][data-swiping="true"] > [data-imp-swipe-surface] {
  background: var(--imp-surface-1);
  transition: none;
}
:root:is([data-motion="reduce"], [data-motion="reduced"], [data-motion="none"]) [data-imp-swipe-row] > [data-part="swipe-rail"],
:root:is([data-motion="reduce"], [data-motion="reduced"], [data-motion="none"]) [data-imp-swipe-row] > [data-imp-swipe-surface] {
  transition: none;
}
@media (prefers-reduced-motion: reduce) {
  [data-imp-swipe-row] > [data-part="swipe-rail"],
  [data-imp-swipe-row] > [data-imp-swipe-surface] {
    transition: none;
  }
}
@media (forced-colors: active) {
  [data-imp-swipe-row] > [data-part="swipe-rail"] {
    background: Canvas;
    color: CanvasText;
    border: var(--imp-border-width) solid CanvasText;
  }
  [data-imp-swipe-row][data-swipe-armed="true"] > [data-part="swipe-rail"] {
    background: Highlight;
    color: HighlightText;
    border-color: Highlight;
  }
}
}`;

/** Lazily attaches the `@layer components` row-swipe stylesheet once per `Document`. */
export function ensureRowSwipeStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new Ctor();
    sheet.replaceSync(SWIPE_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    styledDocs.add(doc);
  } catch { /* non-browser shim */ }
}

/** Computes the default long-swipe threshold (`clamp(176, round(rowWidth * 0.45), 240)` and `> short + hysteresis`). */
export function computeSwipeLongThreshold(
  rowWidth = 375,
  shortPx = DEFAULT_SWIPE_SHORT_PX,
  hysteresisPx = DEFAULT_SWIPE_HYSTERESIS_PX,
): number {
  const s = Number.isFinite(shortPx) && shortPx > 0 ? shortPx : DEFAULT_SWIPE_SHORT_PX;
  const h = Number.isFinite(hysteresisPx) && hysteresisPx >= 0 ? hysteresisPx : DEFAULT_SWIPE_HYSTERESIS_PX;
  const w = Number.isFinite(rowWidth) && rowWidth > 0 ? rowWidth : 0;
  const scaled = Math.round(w * DEFAULT_SWIPE_LONG_RATIO);
  const clamped = Math.min(DEFAULT_SWIPE_LONG_MAX_PX, Math.max(DEFAULT_SWIPE_LONG_MIN_PX, scaled));
  return Math.max(clamped, Math.ceil(s + h + 1));
}

/** Pure, fail-closed swipe tier resolver with hysteresis and missing-slot handling. */
export function resolveSwipeTier(inlineDx: number, opts?: ResolveSwipeTierOptions): SwipeTier {
  if (!Number.isFinite(inlineDx) || inlineDx === 0) return 'none';
  if (opts?.shortThresholdPx !== undefined && (!Number.isFinite(opts.shortThresholdPx) || opts.shortThresholdPx <= 0)) {
    return 'none';
  }
  if (opts?.longThresholdPx !== undefined && (!Number.isFinite(opts.longThresholdPx) || opts.longThresholdPx <= 0)) {
    return 'none';
  }
  if (opts?.hysteresisPx !== undefined && (!Number.isFinite(opts.hysteresisPx) || opts.hysteresisPx < 0)) {
    return 'none';
  }

  let hasShort: boolean;
  let hasLong: boolean;
  if (opts?.config !== undefined) {
    const sideCfg = opts.config ? (inlineDx > 0 ? opts.config.start : opts.config.end) : null;
    hasShort = opts.hasShort ?? Boolean(sideCfg?.short);
    hasLong = opts.hasLong ?? Boolean(sideCfg?.long);
  } else {
    hasShort = opts?.hasShort ?? true;
    hasLong = opts?.hasLong ?? false;
  }
  if (!hasShort && !hasLong) return 'none';

  const dist = Math.abs(inlineDx);
  const shortPx = opts?.shortThresholdPx ?? DEFAULT_SWIPE_SHORT_PX;
  const hyst = opts?.hysteresisPx ?? DEFAULT_SWIPE_HYSTERESIS_PX;
  const effHyst = Math.min(hyst, Math.max(0, shortPx - 1));
  const longPx = opts?.longThresholdPx !== undefined
    ? (hasShort ? Math.max(opts.longThresholdPx, shortPx + hyst + 1) : opts.longThresholdPx)
    : computeSwipeLongThreshold(opts?.rowWidth, shortPx, hyst);
  const cur = opts?.currentTier ?? 'none';

  if (hasLong) {
    if (cur === 'long') {
      if (dist >= longPx - hyst) return 'long';
    } else if (dist >= longPx) {
      return 'long';
    }
  }
  if (hasShort) {
    const enterOrHold = cur === 'short' || cur === 'long' ? shortPx - effHyst : shortPx;
    return dist >= enterOrHold ? 'short' : 'none';
  }
  return 'none';
}

function tierRank(t: SwipeTier): number {
  return t === 'long' ? 2 : t === 'short' ? 1 : 0;
}

function setData(el: HTMLElement, key: string, value: string | null): void {
  if (value === null) delete el.dataset[key];
  else if (el.dataset[key] !== value) el.dataset[key] = value;
}

function hasAnySwipeSlot(cfg: RowSwipeConfig | null | undefined): cfg is RowSwipeConfig {
  return Boolean(cfg && (cfg.start?.short || cfg.start?.long || cfg.end?.short || cfg.end?.long));
}

function hasActiveSelection(doc: Document, scope: HTMLElement): boolean {
  const sel = doc.defaultView?.getSelection?.();
  if (!sel || sel.isCollapsed || !String(sel).trim()) return false;
  if (typeof sel.containsNode === 'function') {
    try { return sel.containsNode(scope, true); } catch { /* fall through */ }
  }
  return scope.contains(sel.anchorNode) || scope.contains(sel.focusNode);
}

function resolveRowKey(row: HTMLElement): string {
  return row.dataset['key'] ?? row.dataset['subject'] ?? row.dataset['id'] ?? '';
}

function resolveSurface(row: HTMLElement, surfaceSelector?: string): HTMLElement | null {
  if (surfaceSelector) {
    const hit = row.querySelector<HTMLElement>(surfaceSelector);
    return hit && hit.dataset['part'] !== SWIPE_RAIL_PART ? hit : null;
  }
  const explicit = row.querySelector<HTMLElement>('[data-part="swipe-surface"]');
  if (explicit) return explicit;
  const nonRail: HTMLElement[] = [];
  for (const child of Array.from(row.children)) {
    const h = child as HTMLElement;
    if (h.dataset?.['part'] !== SWIPE_RAIL_PART) nonRail.push(h);
  }
  return nonRail.length === 1 ? nonRail[0]! : row;
}

interface RailRefs {
  readonly rail: HTMLElement;
  readonly icon: HTMLElement;
  readonly label: HTMLElement;
  renderedIcon: string;
}

function ensureRail(doc: Document, row: HTMLElement, surface: HTMLElement): RailRefs {
  let rail: HTMLElement | null = null;
  for (const child of Array.from(row.children)) {
    const h = child as HTMLElement;
    if (h.dataset?.['part'] === SWIPE_RAIL_PART) { rail = h; break; }
  }
  if (!rail) {
    rail = doc.createElement('div');
    rail.dataset['part'] = SWIPE_RAIL_PART;
    rail.setAttribute('aria-hidden', 'true');
    const icon = doc.createElement('span');
    icon.dataset['part'] = SWIPE_ICON_PART;
    icon.setAttribute('aria-hidden', 'true');
    icon.hidden = true;
    const label = doc.createElement('span');
    label.dataset['part'] = SWIPE_LABEL_PART;
    rail.append(icon, label);
    row.insertBefore(rail, surface.parentElement === row ? surface : row.firstChild);
    return { rail, icon, label, renderedIcon: '' };
  }
  let icon = rail.querySelector<HTMLElement>(`[data-part="${SWIPE_ICON_PART}"]`);
  let label = rail.querySelector<HTMLElement>(`[data-part="${SWIPE_LABEL_PART}"]`);
  if (!icon) {
    icon = doc.createElement('span');
    icon.dataset['part'] = SWIPE_ICON_PART;
    icon.setAttribute('aria-hidden', 'true');
    icon.hidden = true;
    rail.insertBefore(icon, rail.firstChild);
  }
  if (!label) {
    label = doc.createElement('span');
    label.dataset['part'] = SWIPE_LABEL_PART;
    rail.appendChild(label);
  }
  return { rail, icon, label, renderedIcon: icon.dataset['swipeIconName'] ?? '' };
}

function syncRail(doc: Document, refs: RailRefs, action: SwipeAction, armed: boolean): void {
  const text = armed && action.armedLabel ? action.armedLabel : action.label;
  if (refs.label.textContent !== text) refs.label.textContent = text;
  const iconName = action.icon?.trim() ?? '';
  if (refs.renderedIcon !== iconName) {
    refs.renderedIcon = iconName;
    if (iconName) {
      refs.icon.dataset['swipeIconName'] = iconName;
      refs.icon.replaceChildren(renderIconSvg(doc, iconName, 'sm'));
      refs.icon.hidden = false;
    } else {
      delete refs.icon.dataset['swipeIconName'];
      refs.icon.replaceChildren();
      refs.icon.hidden = true;
    }
  }
}

interface ActiveSwipe {
  readonly row: HTMLElement;
  readonly surface: HTMLElement;
  readonly cfg: RowSwipeConfig;
  readonly rowWidth: number;
  readonly rowKey: string;
  readonly rtl: boolean;
  readonly reduced: boolean;
  dragAc: AbortController | null;
  rail: RailRefs | null;
  side: SwipeSide | null;
  tier: SwipeTier;
  locked: boolean;
}

/**
 * Delegates a single `attachDrag(..., { role: 'swipe-row', axis: 'x' })` listener across
 * `container` to drive 4-slot logical (`start`/`end` x `short`/`long`) touch/pen row swipes.
 */
export function attachRowSwipe(container: HTMLElement, opts: RowSwipeOptions): RowSwipeHandle {
  const outer = new AbortController();
  const extSig = opts.signal;
  if (extSig?.aborted) {
    outer.abort();
    return { cancel: () => undefined, dispose: () => undefined };
  }
  if (extSig) {
    extSig.addEventListener('abort', () => outer.abort(), { once: true, signal: outer.signal });
  }

  const doc = container.ownerDocument;
  ensureRowSwipeStyles(doc);
  const clickSuppressMs = Number.isFinite(opts.clickSuppressMs) && (opts.clickSuppressMs ?? 0) >= 0
    ? (opts.clickSuppressMs ?? DEFAULT_SWIPE_CLICK_SUPPRESS_MS)
    : DEFAULT_SWIPE_CLICK_SUPPRESS_MS;

  let active: ActiveSwipe | null = null;
  let suppressClickUntil = 0;

  const resetActive = (): void => {
    const cur = active;
    if (!cur) return;
    active = null;
    if (cur.locked && clickSuppressMs > 0) {
      suppressClickUntil = Date.now() + clickSuppressMs;
    }
    cur.dragAc?.abort();
    cur.dragAc = null;
    cur.surface.style.transform = '';
    setData(cur.row, 'swiping', null);
    setData(cur.row, 'swipeSide', null);
    setData(cur.row, 'swipeTier', null);
    setData(cur.row, 'swipeArmed', null);
    setData(cur.row, 'swipeTone', null);
    setData(cur.row, 'swipeReduced', null);
  };

  // Clear post-swipe click suppression on any fresh pointerdown so plain taps never drop.
  container.addEventListener('pointerdown', () => {
    suppressClickUntil = 0;
  }, { capture: true, passive: true, signal: outer.signal });

  // Suppress the single trailing synthetic click emitted right after a locked horizontal swipe.
  container.addEventListener('click', (ev: Event) => {
    if (suppressClickUntil > 0 && Date.now() < suppressClickUntil) {
      suppressClickUntil = 0;
      ev.preventDefault();
      ev.stopImmediatePropagation();
    } else if (suppressClickUntil > 0) {
      suppressClickUntil = 0;
    }
  }, { capture: true, signal: outer.signal });

  attachDrag(container, {
    signal: outer.signal,
    role: 'swipe-row',
    axis: 'x',
    canStart: (ev: PointerEvent): boolean => {
      if (ev.pointerType !== 'touch' && ev.pointerType !== 'pen') return false;
      const win = doc.defaultView;
      const vw = win ? (win.visualViewport?.width ?? win.innerWidth) : 0;
      if (isInOsEdgeGuard(ev.clientX, vw)) return false;
      if (getActiveModalRoot(doc) || hasOpenOverlay(doc) || isInInactivePane(container)) return false;

      const target = ev.target instanceof Element
        ? ev.target
        : (ev.target instanceof Node ? ev.target.parentElement : null);
      if (!target) return false;

      const row = target.closest<HTMLElement>(opts.rowSelector);
      if (!row || !row.isConnected || !container.contains(row) || isInInactivePane(row)) return false;
      if (hasActiveSelection(doc, row)) return false;
      if (isInHorizontalScroller(row, target) || isInHorizontalScroller(container, target)) return false;

      const blocked = target.closest(ALWAYS_BLOCK_SEL);
      if (blocked && (blocked === row || row.contains(blocked))) return false;

      const btn = target.closest(BTN_SEL);
      if (btn && (btn === row || row.contains(btn))) {
        const allow = Boolean(
          (opts.allowSurfaceSelector && btn.matches(opts.allowSurfaceSelector)) ||
          (opts.surfaceSelector && btn.matches(opts.surfaceSelector)),
        );
        if (!allow) return false;
      }

      if (opts.canStart && !opts.canStart(row, ev)) return false;
      const surface = resolveSurface(row, opts.surfaceSelector);
      if (!surface) return false;
      const cfg = opts.resolveRow(row);
      if (!hasAnySwipeSlot(cfg)) return false;

      resetActive();
      const rectWidth = row.getBoundingClientRect?.().width ?? 0;
      active = {
        row,
        surface,
        cfg,
        rowWidth: rectWidth > 0 ? rectWidth : (row.clientWidth || 375),
        rowKey: resolveRowKey(row),
        rtl: isRtl(row),
        reduced: getMotionScale(row) === 0,
        dragAc: null,
        rail: null,
        side: null,
        tier: 'none',
        locked: false,
      };
      return true;
    },
    onFrame: (f): void => {
      const cur = active;
      if (!cur) return;
      if (!cur.row.isConnected || !container.contains(cur.row) || resolveRowKey(cur.row) !== cur.rowKey) {
        resetActive();
        return;
      }

      if (f.phase === 'start' || f.phase === 'move') {
        if (!cur.locked) {
          cur.locked = true;
          const dragAc = new AbortController();
          cur.dragAc = dragAc;
          const onCancel = (): void => { resetActive(); };
          doc.addEventListener('keydown', (ke: Event) => {
            if (isEsc(ke as KeyboardEvent)) {
              ke.preventDefault();
              resetActive();
            }
          }, { capture: true, signal: dragAc.signal });
          container.addEventListener('scroll', onCancel, { passive: true, signal: dragAc.signal });
          doc.addEventListener('visibilitychange', () => {
            if (doc.hidden) resetActive();
          }, { passive: true, signal: dragAc.signal });
          doc.defaultView?.addEventListener('blur', onCancel, { passive: true, signal: dragAc.signal });
        }
        const raw = f.inlineDx;
        const side: SwipeSide | null = raw > 0 ? 'start' : raw < 0 ? 'end' : null;
        const sideCfg = side === 'start' ? cur.cfg.start : side === 'end' ? cur.cfg.end : null;
        if (!side || (!sideCfg?.short && !sideCfg?.long)) {
          cur.side = null;
          cur.tier = 'none';
          cur.surface.style.transform = '';
          setData(cur.row, 'swiping', null);
          setData(cur.row, 'swipeSide', null);
          setData(cur.row, 'swipeTier', null);
          setData(cur.row, 'swipeArmed', null);
          setData(cur.row, 'swipeTone', null);
          setData(cur.row, 'swipeReduced', null);
          return;
        }

        if (cur.side !== side) {
          cur.side = side;
          cur.tier = 'none';
        }
        const hasShort = Boolean(sideCfg.short);
        const hasLong = Boolean(sideCfg.long);
        const prevTier = cur.tier;
        const nextTier = resolveSwipeTier(raw, {
          shortThresholdPx: opts.shortThresholdPx,
          longThresholdPx: opts.longThresholdPx,
          rowWidth: cur.rowWidth,
          hysteresisPx: opts.hysteresisPx,
          currentTier: prevTier,
          hasShort,
          hasLong,
        });
        if (tierRank(nextTier) > tierRank(prevTier) && !cur.reduced) {
          hapticTick('threshold');
        }
        cur.tier = nextTier;

        const shortPx = opts.shortThresholdPx ?? DEFAULT_SWIPE_SHORT_PX;
        const hystPx = opts.hysteresisPx ?? DEFAULT_SWIPE_HYSTERESIS_PX;
        const longPx = opts.longThresholdPx ?? computeSwipeLongThreshold(cur.rowWidth, shortPx, hystPx);
        const maxLinear = hasLong ? longPx : Math.max(shortPx + 44, 132);
        const absDx = Math.abs(raw);
        const pos = absDx <= maxLinear ? absDx : maxLinear + rubberBand(absDx - maxLinear, 160);

        cur.row.setAttribute('data-imp-swipe-row', '');
        if (cur.surface !== cur.row) cur.surface.setAttribute('data-imp-swipe-surface', '');
        cur.rail ??= ensureRail(doc, cur.row, cur.surface);

        const shown = nextTier === 'long'
          ? sideCfg.long!
          : nextTier === 'short'
            ? sideCfg.short!
            : (sideCfg.short ?? sideCfg.long!);
        const tone = shown.tone && TONES.has(shown.tone) ? shown.tone : 'neutral';
        syncRail(doc, cur.rail, shown, nextTier !== 'none');

        setData(cur.row, 'swiping', 'true');
        setData(cur.row, 'swipeSide', side);
        setData(cur.row, 'swipeTier', nextTier === 'none' ? null : nextTier);
        setData(cur.row, 'swipeArmed', nextTier !== 'none' ? 'true' : null);
        setData(cur.row, 'swipeTone', tone);
        setData(cur.row, 'swipeReduced', cur.reduced ? 'true' : null);

        const physSign = (side === 'start' ? 1 : -1) * (cur.rtl ? -1 : 1);
        cur.surface.style.transform = !cur.reduced && pos > 0
          ? `translate3d(${Math.round(pos * physSign)}px, 0, 0)`
          : '';
        return;
      }

      const wasLocked = cur.locked;
      if (wasLocked && clickSuppressMs > 0) {
        suppressClickUntil = Date.now() + clickSuppressMs;
      }
      const side = cur.side;
      const sideCfg = side === 'start' ? cur.cfg.start : side === 'end' ? cur.cfg.end : null;
      const tier = f.phase === 'end' && side && sideCfg
        ? resolveSwipeTier(f.inlineDx, {
            shortThresholdPx: opts.shortThresholdPx,
            longThresholdPx: opts.longThresholdPx,
            rowWidth: cur.rowWidth,
            hysteresisPx: opts.hysteresisPx,
            currentTier: cur.tier,
            hasShort: Boolean(sideCfg.short),
            hasLong: Boolean(sideCfg.long),
          })
        : 'none';
      const action = tier === 'long' ? sideCfg?.long : tier === 'short' ? sideCfg?.short : null;
      const { row, reduced } = cur;
      const inlineDx = f.inlineDx;

      // Always reset surface and row attributes before invoking onCommit (gate-safe for one_way).
      resetActive();

      if (f.phase !== 'end' || !side || tier === 'none' || !action) return;
      if (!reduced && action.door !== 'one_way') {
        hapticTick('confirm');
      }
      opts.onCommit({ row, side, tier, action, inlineDx, reduced });
    },
  });

  outer.signal.addEventListener('abort', resetActive, { once: true });

  return {
    cancel: resetActive,
    dispose: () => {
      resetActive();
      outer.abort();
    },
  };
}
