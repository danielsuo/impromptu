// workbench.topbar — Top strip: inline-start Back button, calm breadcrumb caption, <=2 icon-only status slots, always-visible refresh icon, and fixed feedback trigger.
import type { Dispatcher } from '@imp/core/dispatch';
import type { Placement } from '@imp/core/floating';
import { getResponderChain, isElementInert, isElementVisible } from '@imp/core/focus';
import { MISSING_VALUE, formatRelativeTime } from '@imp/core/format';
import { attachLongPress } from '@imp/core/gesture';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import {
  type CancelQueuedOptions,
  type CancelQueuedResult,
  type CommitOp,
  type ConflictChoice,
  type EditQueuedPatch,
  type EditQueuedResult,
  type JsonObject,
  type JsonValue,
  type MutateInput,
  type OutboxEntry,
  type SyncStatus,
  collectParkedOpIds,
  resolveCommitBadge,
} from '@imp/core/state';
import type { ImpMenu, MenuItem } from '@imp/components/menu';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type DialStageHandle, createDialStage, formatDialPctNumber, syncDialStage } from '@imp/components/dial_helpers';
import { type ImpIcon, defineIcon, hasIcon } from '@imp/components/icon';
import { ATTENTION_SIGILS, syncIconCountBadge } from '@imp/components/message_helpers';
import { type ImpPopover, WHICH_KEY_DELAY_MS, isCoarseOnlyTouch, resolveAuxOpenKey } from '@imp/components/popover';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import { ACTION_BLOB_UPLOAD, ACTION_FEEDBACK_SUBMIT, ACTION_REPLY_SEND, UNAVAILABLE_OFFLINE } from './offline_cache';
import { type LinkedWorkbenchInfo, type SpaceInfo, shouldShowSpaceFilter } from './pages';
import type { SpaceFilterOverlayHandle, SpaceFilterOverlayOptions } from './aux_views';

/** DOM id for the fixed inline-start topbar Back button. */
export const BACK_BUTTON_ID = 'imp-wb-btn-back';
/** DOM id for the fixed top-right topbar feedback trigger button. */
export const FEEDBACK_BUTTON_ID = 'imp-wb-feedback-btn';
/** Canonical DOM id for the active feedback modal dialog. */
export const FEEDBACK_DIALOG_ID = 'workbench-feedback-dialog';

const TOPBAR_SVG_NS = 'http://www.w3.org/2000/svg';

interface HeldAutoPopover {
  readonly el: HTMLElement;
  readonly prevAttr: string;
}

interface AutoPopoverHoldState {
  count: number;
  readonly items: HeldAutoPopover[];
}

const autoPopoverHolds = new WeakMap<Document, AutoPopoverHoldState>();
const FEEDBACK_OVERLAY_SURFACE_SELECTORS = [
  'imp-drawer[open], imp-sheet[open], dialog[open], imp-toast, [role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]',
  ':popover-open',
] as const;
const FEEDBACK_TRIGGER_CLICK_GRACE_MS = 400;
const FEEDBACK_SCRIM_MAX_ALPHA = 0.98;
const FEEDBACK_SCRIM_EDGE_TOL_PX = 2;

function isTriggerElementLike(v: unknown): v is Element {
  return Boolean(v && typeof v === 'object' && (v as Node).nodeType === 1);
}

function pointInTriggerRect(
  r: Pick<DOMRectReadOnly, 'left' | 'top' | 'right' | 'bottom' | 'width' | 'height'>,
  x: number,
  y: number,
): boolean {
  return r.width > 0 && r.height > 0 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
}

function matchesTriggerSelectorSafe(el: Element, selector: string): boolean {
  if (typeof el.matches !== 'function') return false;
  try {
    return el.matches(selector);
  } catch {
    return false;
  }
}

function readTriggerCssColorAlpha(color: string): number {
  const c = color.trim().toLowerCase();
  if (!c || c === 'transparent') return 0;
  const match =
    /\/\s*([0-9]*\.?[0-9]+)(%?)\s*\)$/.exec(c) ??
    /^(?:rgba|hsla)\([^,]+,[^,]+,[^,]+,\s*([0-9]*\.?[0-9]+)(%?)\s*\)$/.exec(c);
  if (!match) return 1;
  const raw = Number.parseFloat(match[1] ?? '');
  if (!Number.isFinite(raw)) return 1;
  return Math.max(0, Math.min(1, match[2] === '%' ? raw / 100 : raw));
}

export function queryOpenPopovers(doc: Document): HTMLElement[] {
  if (typeof doc.querySelectorAll !== 'function') return [];
  try {
    return Array.from(doc.querySelectorAll<HTMLElement>(':popover-open'));
  } catch {
    return [];
  }
}

function withMutedPopoverFlip(doc: Document, targets: ReadonlySet<HTMLElement>, fn: () => void): void {
  const host = doc.defaultView ?? doc;
  const canListen = typeof host.addEventListener === 'function' && typeof host.removeEventListener === 'function';
  const prevActive = isTriggerElementLike(doc.activeElement) ? (doc.activeElement as HTMLElement) : null;
  const isTargetNode = (t: EventTarget | null): boolean => {
    if (!isTriggerElementLike(t)) return false;
    for (const el of targets) {
      if (el === t || (typeof el.contains === 'function' && el.contains(t))) return true;
    }
    return false;
  };
  const muteToggle = (ev: Event): void => {
    if (isTriggerElementLike(ev.target) && targets.has(ev.target as HTMLElement)) ev.stopImmediatePropagation();
  };
  const muteFocus = (ev: Event): void => {
    if (isTargetNode(ev.target)) ev.stopImmediatePropagation();
  };
  if (canListen) {
    host.addEventListener('beforetoggle', muteToggle, true);
    host.addEventListener('blur', muteFocus, true);
    host.addEventListener('focusout', muteFocus, true);
    host.addEventListener('focus', muteFocus, true);
    host.addEventListener('focusin', muteFocus, true);
  }
  try {
    fn();
    if (prevActive && prevActive.isConnected && doc.activeElement !== prevActive && typeof prevActive.focus === 'function') {
      prevActive.focus({ preventScroll: true });
    }
  } finally {
    if (canListen) {
      host.removeEventListener('beforetoggle', muteToggle, true);
      host.removeEventListener('blur', muteFocus, true);
      host.removeEventListener('focusout', muteFocus, true);
      host.removeEventListener('focus', muteFocus, true);
      host.removeEventListener('focusin', muteFocus, true);
    }
  }
}

function isAutoPopoverAttr(raw: string | null): raw is string {
  if (raw === null) return false;
  const v = raw.trim().toLowerCase();
  return v === '' || v === 'auto' || v === 'hint';
}

/** Reference-counted hold switching open auto/hint popovers to manual across feedback capture/modal open. */
export function holdAutoPopovers(doc: Document): () => void {
  let state = autoPopoverHolds.get(doc);
  if (!state) {
    state = { count: 0, items: [] };
    autoPopoverHolds.set(doc, state);
  }
  state.count++;

  const already = new Set(state.items.map((it) => it.el));
  const fresh = queryOpenPopovers(doc).filter((el) => {
    if (already.has(el)) return false;
    if (typeof el.closest === 'function' && el.closest('[data-widget="workbench.feedback"]')) return false;
    return isAutoPopoverAttr(el.getAttribute('popover'));
  });
  if (fresh.length > 0) {
    fresh.sort((a, b) => {
      if (a === b) return 0;
      if (a.contains(b) || getResponderChain(b).includes(a)) return -1;
      if (b.contains(a) || getResponderChain(a).includes(b)) return 1;
      return 0;
    });
    const snaps = fresh.map((el) => ({
      el,
      prevAttr: el.getAttribute('popover') ?? 'auto',
      scrollTop: el.scrollTop,
      scrollLeft: el.scrollLeft,
    }));
    withMutedPopoverFlip(doc, new Set(fresh), () => {
      for (const s of snaps) {
        s.el.setAttribute('popover', 'manual');
        if (!matchesTriggerSelectorSafe(s.el, ':popover-open') && typeof s.el.showPopover === 'function') {
          try { s.el.showPopover(); } catch { /* ignore disconnected popover */ }
        }
        s.el.scrollTop = s.scrollTop;
        s.el.scrollLeft = s.scrollLeft;
        state!.items.push({ el: s.el, prevAttr: s.prevAttr });
      }
    });
  }

  let released = false;
  return () => {
    if (released) return;
    released = true;
    const cur = autoPopoverHolds.get(doc);
    if (!cur) return;
    cur.count--;
    if (cur.count > 0) return;
    autoPopoverHolds.delete(doc);
    if (cur.items.length === 0) return;
    const snaps = cur.items
      .filter((it) => it.el.isConnected && it.el.getAttribute('popover') === 'manual')
      .map((it) => ({
        ...it,
        wasOpen: matchesTriggerSelectorSafe(it.el, ':popover-open'),
        scrollTop: it.el.scrollTop,
        scrollLeft: it.el.scrollLeft,
      }));
    if (snaps.length === 0) return;
    withMutedPopoverFlip(doc, new Set(snaps.map((s) => s.el)), () => {
      for (const s of snaps) {
        s.el.setAttribute('popover', s.prevAttr);
        if (s.wasOpen && !matchesTriggerSelectorSafe(s.el, ':popover-open') && typeof s.el.showPopover === 'function') {
          try { s.el.showPopover(); } catch { /* ignore disconnected popover */ }
        }
        s.el.scrollTop = s.scrollTop;
        s.el.scrollLeft = s.scrollLeft;
      }
    });
  };
}

function isTranslucentTriggerStyle(cs: CSSStyleDeclaration | undefined): boolean {
  if (!cs) return true;
  const bgImg = (cs.backgroundImage ?? '').trim();
  if (bgImg && bgImg !== 'none') return false;
  const op = Number.parseFloat(cs.opacity || '1');
  const effOp = Number.isFinite(op) ? Math.max(0, Math.min(1, op)) : 1;
  return readTriggerCssColorAlpha(cs.backgroundColor ?? '') * effOp < FEEDBACK_SCRIM_MAX_ALPHA;
}

function isModalDialogBackdrop(el: Element, x: number, y: number, win: Window | null): boolean {
  if (el.tagName.toUpperCase() !== 'DIALOG' || !el.hasAttribute('open')) return false;
  if (!matchesTriggerSelectorSafe(el, ':modal')) return false;
  if (typeof el.closest === 'function' && el.closest('[data-widget="workbench.feedback"]')) return false;
  if (pointInTriggerRect(el.getBoundingClientRect(), x, y)) return false;
  return isTranslucentTriggerStyle(win?.getComputedStyle?.(el, '::backdrop'));
}

function isOverlayScrim(el: Element, button: HTMLElement, doc: Document, win: Window | null): boolean {
  if (el === button || el.contains(button) || button.contains(el)) return false;
  if (
    el.getAttribute('data-focus-live') === 'scrim' ||
    el.hasAttribute('data-imp-drawer-scrim') ||
    el.hasAttribute('data-imp-sheet-scrim') ||
    el.hasAttribute('data-imp-scrim')
  ) {
    return isTranslucentTriggerStyle(win?.getComputedStyle?.(el));
  }
  const tag = el.tagName.toUpperCase();
  if (tag !== 'DIV' && tag !== 'SPAN') return false;
  const role = el.getAttribute('role');
  if (role && role !== 'presentation' && role !== 'none') return false;
  if (el.childElementCount > 0 || (el.textContent ?? '').trim().length > 0) return false;
  const cs = win?.getComputedStyle?.(el);
  if (!cs || cs.position !== 'fixed' || !isTranslucentTriggerStyle(cs)) return false;
  const vpW = win?.innerWidth || doc.documentElement?.clientWidth || 0;
  const vpH = win?.innerHeight || doc.documentElement?.clientHeight || 0;
  if (vpW <= 0 || vpH <= 0) return false;
  const r = el.getBoundingClientRect();
  return (
    r.left <= FEEDBACK_SCRIM_EDGE_TOL_PX &&
    r.top <= FEEDBACK_SCRIM_EDGE_TOL_PX &&
    r.right >= vpW - FEEDBACK_SCRIM_EDGE_TOL_PX &&
    r.bottom >= vpH - FEEDBACK_SCRIM_EDGE_TOL_PX
  );
}

function isCoveredByOverlaySurface(doc: Document, button: HTMLElement, x: number, y: number, win: Window | null): boolean {
  if (typeof doc.querySelectorAll !== 'function') return false;
  for (const sel of FEEDBACK_OVERLAY_SURFACE_SELECTORS) {
    let list: NodeListOf<Element>;
    try {
      list = doc.querySelectorAll(sel);
    } catch {
      continue;
    }
    for (const el of list) {
      if (el === button || el.contains(button) || button.contains(el)) continue;
      if (el.hasAttribute('data-imp-toast-region')) continue;
      const st = el.getAttribute('data-state');
      if (st === 'exiting' || st === 'closed') continue;
      if (!isElementVisible(el)) continue;
      const cs = win?.getComputedStyle?.(el);
      if (cs?.pointerEvents === 'none') continue;
      if (isOverlayScrim(el, button, doc, win)) continue;
      if (pointInTriggerRect(el.getBoundingClientRect(), x, y)) return true;
    }
  }
  return false;
}

function isDirectTriggerTarget(button: HTMLElement, target: EventTarget | null): boolean {
  if (!target) return false;
  if (target === button) return true;
  return typeof button.contains === 'function' && isTriggerElementLike(target) && button.contains(target);
}

/** Returns true when `(clientX, clientY)` hits the fixed feedback trigger directly or only through a translucent scrim. */
export function isFeedbackTriggerHit(
  button: HTMLElement,
  target: EventTarget | null,
  clientX: number,
  clientY: number,
  requireInRect = false,
): boolean {
  if (button.hidden || (button as HTMLButtonElement).disabled) return false;
  const direct = isDirectTriggerTarget(button, target);
  if (direct && !requireInRect) return true;
  if (!Number.isFinite(clientX) || !Number.isFinite(clientY)) return false;
  if (typeof button.getBoundingClientRect !== 'function') return false;
  if (!pointInTriggerRect(button.getBoundingClientRect(), clientX, clientY)) return false;
  if (isTriggerElementLike(button) && !isElementVisible(button)) return false;
  if (direct) return true;

  if (!isTriggerElementLike(target)) return false;
  const doc = button.ownerDocument;
  if (!doc) return false;
  const win = doc.defaultView ?? null;
  const btnInert = isElementInert(button);
  const targetIsModalBd = isModalDialogBackdrop(target, clientX, clientY, win);
  const targetIsScrim = !targetIsModalBd && isOverlayScrim(target, button, doc, win);
  const targetIsInertAncestor = !targetIsModalBd && !targetIsScrim && btnInert && target.contains(button);
  if (!targetIsModalBd && !targetIsScrim && !targetIsInertAncestor) return false;

  if (isCoveredByOverlaySurface(doc, button, clientX, clientY, win)) return false;

  if (typeof doc.elementsFromPoint === 'function') {
    let sawModalBd = targetIsModalBd;
    for (const el of doc.elementsFromPoint(clientX, clientY)) {
      if (el === button || button.contains(el)) return true;
      if (isModalDialogBackdrop(el, clientX, clientY, win)) {
        sawModalBd = true;
        continue;
      }
      if (isOverlayScrim(el, button, doc, win)) continue;
      if ((btnInert || sawModalBd) && el.contains(button)) continue;
      return false;
    }
    return btnInert || sawModalBd;
  }
  return true;
}

export interface FeedbackTriggerGuardOptions {
  readonly button: HTMLElement;
  readonly isActive: () => boolean;
  readonly onActivate: (source: 'pointer' | 'keyboard') => void | PromiseLike<unknown>;
  readonly onPointerDown?: () => void;
  readonly signal: AbortSignal;
}

/** Capture-phase guard around the fixed feedback trigger preserving focus and open overlays before capture. */
export function attachFeedbackTriggerGuard(opts: FeedbackTriggerGuardOptions): void {
  const { button, isActive, onActivate, onPointerDown, signal } = opts;
  if (signal.aborted) return;
  const doc = button.ownerDocument;
  const host = doc?.defaultView ?? doc;

  const preventDirectBlur = (ev: MouseEvent): void => {
    if (isActive() && !(ev.button > 0)) {
      if (ev.type === 'pointerdown' && (ev as PointerEvent).isPrimary !== false) onPointerDown?.();
      ev.preventDefault();
    }
  };
  button.addEventListener('pointerdown', preventDirectBlur, { signal });
  button.addEventListener('mousedown', preventDirectBlur, { signal });

  if (!doc || !host || typeof host.addEventListener !== 'function') return;

  interface ArmedPress {
    readonly pointerId: number;
    readonly downX: number;
    readonly downY: number;
    readonly downTarget: EventTarget | null;
    readonly direct: boolean;
    released: boolean;
    releasedInside: boolean;
    releaseHold: (() => void) | null;
    timer: ReturnType<typeof setTimeout> | undefined;
  }

  let armed: ArmedPress | null = null;

  const disarm = (keepHold = false): (() => void) | null => {
    if (!armed) return null;
    const cur = armed;
    armed = null;
    if (cur.timer !== undefined) clearTimeout(cur.timer);
    const hold = cur.releaseHold;
    cur.releaseHold = null;
    if (!keepHold) {
      hold?.();
      return null;
    }
    return hold;
  };

  const runActivate = (source: 'pointer' | 'keyboard', existingHold: (() => void) | null): void => {
    const hold = existingHold ?? holdAutoPopovers(doc);
    let pending: void | PromiseLike<unknown>;
    try {
      pending = onActivate(source);
    } catch (err) {
      hold();
      throw err;
    }
    if (pending && typeof pending.then === 'function') {
      void Promise.resolve(pending).then(hold, hold);
    } else {
      hold();
    }
  };

  const cap = { capture: true, signal } as const;

  host.addEventListener('pointerdown', (raw: Event) => {
    const ev = raw as PointerEvent;
    if (ev.isPrimary === false) return;
    disarm();
    if (!isActive() || ev.button > 0) return;
    if (!isFeedbackTriggerHit(button, ev.target, ev.clientX, ev.clientY, false)) return;
    onPointerDown?.();
    ev.preventDefault();
    ev.stopImmediatePropagation();
    armed = {
      pointerId: ev.pointerId,
      downX: ev.clientX,
      downY: ev.clientY,
      downTarget: ev.target,
      direct: isDirectTriggerTarget(button, ev.target),
      released: false,
      releasedInside: false,
      releaseHold: holdAutoPopovers(doc),
      timer: undefined,
    };
  }, cap);

  host.addEventListener('mousedown', (raw: Event) => {
    const ev = raw as MouseEvent;
    if (!isActive() || ev.button > 0) return;
    const fromArmed = Boolean(armed && (!armed.released || ev.target === armed.downTarget));
    if (!fromArmed && !isFeedbackTriggerHit(button, ev.target, ev.clientX, ev.clientY, false)) return;
    ev.preventDefault();
    ev.stopImmediatePropagation();
  }, cap);

  host.addEventListener('touchstart', (raw: Event) => {
    const ev = raw as TouchEvent;
    if (!isActive() || !ev.touches || ev.touches.length !== 1) return;
    const t = ev.touches[0]!;
    if (!isFeedbackTriggerHit(button, ev.target, t.clientX, t.clientY, false)) return;
    ev.stopImmediatePropagation();
  }, { capture: true, passive: true, signal });

  host.addEventListener('pointerup', (raw: Event) => {
    const ev = raw as PointerEvent;
    if (!armed || ev.pointerId !== armed.pointerId) return;
    const syntheticZero =
      armed.direct &&
      isDirectTriggerTarget(button, ev.target) &&
      armed.downX === 0 &&
      armed.downY === 0 &&
      ev.clientX === 0 &&
      ev.clientY === 0;
    armed.released = true;
    armed.releasedInside =
      syntheticZero || isFeedbackTriggerHit(button, ev.target, ev.clientX, ev.clientY, true);
    ev.preventDefault();
    ev.stopImmediatePropagation();
    if (armed.timer !== undefined) clearTimeout(armed.timer);
    armed.timer = setTimeout(() => { disarm(); }, FEEDBACK_TRIGGER_CLICK_GRACE_MS);
  }, cap);

  host.addEventListener('pointercancel', (raw: Event) => {
    const ev = raw as PointerEvent;
    if (!armed || ev.pointerId !== armed.pointerId) return;
    disarm();
  }, cap);

  host.addEventListener('click', (raw: Event) => {
    const ev = raw as MouseEvent;
    if (armed) {
      if (
        armed.released &&
        ev.detail === 0 &&
        ev.target !== armed.downTarget &&
        !isDirectTriggerTarget(button, ev.target)
      ) {
        disarm();
        return;
      }
      const wasInside = armed.released
        ? armed.releasedInside
        : isFeedbackTriggerHit(button, ev.target, ev.clientX, ev.clientY, true);
      const hold = disarm(wasInside);
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (wasInside && isActive()) runActivate('pointer', hold);
      else hold?.();
      return;
    }
    if (!isActive() || ev.button > 0) return;
    const direct = isDirectTriggerTarget(button, ev.target);
    if (!direct && (ev.detail <= 0 || !isFeedbackTriggerHit(button, ev.target, ev.clientX, ev.clientY, true))) return;
    ev.preventDefault();
    ev.stopImmediatePropagation();
    runActivate(ev.detail === 0 ? 'keyboard' : 'pointer', null);
  }, cap);

  host.addEventListener('keydown', () => { if (armed) disarm(); }, cap);
  host.addEventListener('blur', () => { if (armed) disarm(); }, { signal });
  signal.addEventListener('abort', () => { disarm(); }, { once: true });
}

/** Builds the stroked multi-part inline SVG bug icon with grouped hover-animated parts. */
export function makeFeedbackBugIcon(doc: Document): SVGSVGElement {
  const el = <K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string>, ...kids: SVGElement[]): SVGElementTagNameMap[K] => {
    const n = doc.createElementNS(TOPBAR_SVG_NS, tag);
    for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
    if (kids.length) n.append(...kids);
    return n;
  };
  const p = (d: string) => el('path', { d });
  const dot = (cx: string, cy: string, r: string) => el('circle', { cx, cy, r, fill: 'currentColor', stroke: 'none' });
  const g = (cls: string, ...kids: SVGElement[]) => el('g', { class: cls }, ...kids);
  return el(
    'svg',
    {
      viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.5',
      'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true',
      focusable: 'false', class: 'imp-wb-fb-bug-svg',
    },
    g('imp-bug-legs-a', p('M8.1 11.4L4.7 9.6'), p('M16.5 14.2H20.1'), p('M8.1 16.9L4.8 19.0')),
    g('imp-bug-legs-b', p('M15.9 11.4L19.3 9.6'), p('M7.5 14.2H3.9'), p('M15.9 16.9L19.2 19.0')),
    g(
      'imp-bug-body',
      g('imp-bug-ant-l', p('M10.2 6.8L8.2 3.8'), dot('7.9', '3.5', '0.65')),
      g('imp-bug-ant-r', p('M13.8 6.8L15.8 3.8'), dot('16.1', '3.5', '0.65')),
      p('M9.1 9.0a2.9 2.9 0 0 1 5.8 0'),
      el('rect', { x: '7.5', y: '8.8', width: '9', height: '11.4', rx: '4.5' }),
      p('M7.9 12.1h8.2'),
      p('M12 12.1v8.0'),
      dot('10.1', '15.0', '0.55'),
      dot('13.9', '15.0', '0.55'),
      dot('10.2', '17.5', '0.45'),
      dot('13.8', '17.5', '0.45'),
    ),
  );
}

export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export type ChromeIndicatorTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface ChromeSecondaryBadge {
  readonly tone: ChromeIndicatorTone;
  readonly count: number;
  readonly cap?: number;
}

export interface ChromeIndicator {
  readonly tone: ChromeIndicatorTone;
  readonly glyph?: 'dot' | 'triangle' | 'ring';
  readonly count?: number;
  readonly cap?: number;
  /** Optional `0..100` radial dial percentage (`null` renders `—`); replaces the static icon and suppresses primary `count` badges. */
  readonly gauge?: number | null;
  /** Optional secondary count badge anchored at the icon's bottom-end corner (hidden when `count < 1`). */
  readonly secondary?: ChromeSecondaryBadge;
  readonly sprite?: () => SVGSVGElement;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export { formatDialPctNumber };

/** Mutable per-slot visual handle shared by `topbar` and `bottombar` for `sprite` and `gauge` indicators. */
export interface ChromeSlotVisual {
  sprite: SVGSVGElement | null;
  gauge: DialStageHandle | null;
}

/** Syncs a chrome slot's `sprite` or lazy `[data-imp-dial]` `gauge` in place (hiding the static icon when active). */
export function syncChromeSlotIcon(
  doc: Document,
  host: HTMLElement,
  before: Node | null,
  vis: ChromeSlotVisual,
  ind: ChromeIndicator | null,
  icon?: HTMLElement,
  btn?: HTMLElement,
): void {
  if (ind?.sprite) {
    const s = ind.sprite();
    s.setAttribute('aria-hidden', 'true');
    if (vis.sprite) vis.sprite.replaceWith(s);
    else host.insertBefore(s, before);
    vis.sprite = s;
  } else {
    vis.sprite?.remove();
    vis.sprite = null;
  }
  const show = Boolean(ind && ind.gauge !== undefined && !ind.sprite);
  if (show) {
    const had = vis.gauge;
    const h = had ?? (vis.gauge = createDialStage(doc));
    if (!had) host.insertBefore(h.stage, before);
    const g = ind!.gauge;
    const p = g != null && Number.isFinite(g) ? Math.min(100, Math.max(0, g)) : null;
    syncDialStage(h, p === null ? null : p / 100, p, false, ind!.tone);
    h.stage.hidden = false;
  } else if (vis.gauge) {
    vis.gauge.stage.hidden = true;
  }
  if (icon) icon.hidden = Boolean(ind?.sprite) || show;
  if (btn) {
    if (show) { if (btn.dataset['gauge'] !== 'true') btn.dataset['gauge'] = 'true'; }
    else if ('gauge' in btn.dataset) delete btn.dataset['gauge'];
  }
}

export interface ChromeSlotContribution {
  readonly id: string;
  readonly plugin: string;
  readonly region: ChromeRegion;
  readonly order: number;
  readonly icon: string;
  /** Optional concise single-line label shown in the expanded vertical navigation rail (defaults to `ariaLabel`). */
  readonly label?: string;
  readonly ariaLabel: string;
  readonly disabled?: ReadonlySignal<boolean>;
  readonly action:
    | { readonly kind: 'view'; readonly viewId: string }
    | { readonly kind: 'command'; readonly commandId: string };
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly renderPopover?: (root: HTMLElement, ctx: { readonly close: () => void; readonly signal: AbortSignal }) => void;
  /** Optional v2 widget mount for self-contained icon-only chrome slots. */
  readonly mountWidget?: (host: HTMLElement, signal: AbortSignal) => void | (() => void);
}

export const MAX_TOP_STATUS_SLOTS = 2;

const VIEW_TITLES: Readonly<Record<string, string>> = Object.freeze({
  settings: 'Settings',
});

/** Popup role surfaced on an interactive root breadcrumb trigger. */
export type BreadcrumbPopupKind = 'dialog' | 'menu' | 'listbox';

/** Formats a non-negative navigation/breadcrumb badge count (`''` when `< 1`, capped at `cap+`, default `99`). */
export function formatNavBadgeCount(count: number, cap = 99): string {
  if (!Number.isFinite(count) || count < 1) return '';
  const n = Math.floor(count);
  const c = Number.isFinite(cap) ? Math.max(1, Math.min(999, Math.floor(cap))) : 99;
  return n > c ? `${c}+` : String(n);
}

/** Generic plugin-supplied toggle action bound to a breadcrumb count or mention badge pill. */
export interface BreadcrumbBadgeAction {
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  readonly pressed?: boolean;
  readonly ariaLabel?: string;
  readonly title?: string;
  readonly focusKey?: string;
  /** Optional filter-shortcut ID; folds a matching shortcut-only active filter into this pressed badge. */
  readonly filterKey?: string;
}

/** Generic plugin-supplied action bound to the active view's root or leaf breadcrumb control. */
export interface BreadcrumbAction {
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly pressed?: boolean;
  readonly controls?: string;
  readonly ariaLabel?: string;
  readonly title?: string;
  /** Subtle non-shifting indicator dot (e.g. unread activity in a sibling section). */
  readonly indicator?: boolean;
  readonly indicatorCount?: number;
  /** Optional direct unread mention count in sibling sections (upgrades indicator to `@`). */
  readonly indicatorMentions?: number;
  /** Optional unread count pill rendered beside the root trigger when it is the sole breadcrumb (depth 1). */
  readonly badgeCount?: number;
  /** Optional registered `<imp-icon>` name rendered before the paired count pill (plain numeric when omitted). */
  readonly badgeIcon?: string;
  /** Optional direct unread mention count pill paired with `badgeCount` at depth 1. */
  readonly mentionBadgeCount?: number;
  /** Optional disjoint waiting-on-viewer count pill at depth 1 (never clamped to or subtracted from `badgeCount`). */
  readonly waitingBadgeCount?: number;
  /** Optional toggle action bound to the paired unread count pill (stays visible as `0` while `pressed`). */
  readonly badgeAction?: BreadcrumbBadgeAction;
  /** Optional toggle action bound to the paired mention count pill (stays visible as `0` with `at-sign` while `pressed`). */
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  /** Optional toggle action bound to the waiting count pill (stays visible as `0` while `pressed`). */
  readonly waitingBadgeAction?: BreadcrumbBadgeAction;
  readonly focusKey?: string;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single segment rendered in the Workbench top-bar `<nav aria-label="Breadcrumb">`. */
export interface BreadcrumbSegment {
  readonly label: string;
  readonly title?: string;
  readonly meta?: string;
  readonly badge?: number;
  readonly badgeIcon?: string;
  readonly mentionBadge?: number;
  readonly waitingBadge?: number;
  readonly badgeAction?: BreadcrumbBadgeAction;
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  readonly waitingBadgeAction?: BreadcrumbBadgeAction;
  readonly onActivate?: () => void;
  readonly action?: BreadcrumbAction;
}

/** Canonical semantic role for standardized `#pane-topbar` page actions. */
export type TopbarViewActionRole = 'create' | 'refresh';

/** User-selectable placement for a page's primary `role: 'create'` action in `#pane-topbar`. */
export type TopbarCreatePlacement = 'start' | 'before-refresh' | 'after-refresh';

/** Default placement for every CRUD page's primary creation action (inline-start of refresh). */
export const DEFAULT_CREATE_PLACEMENT: TopbarCreatePlacement = 'before-refresh';

/** Ordered `role: 'create'` placements from inline-start to inline-end. */
export const TOPBAR_CREATE_PLACEMENTS: readonly TopbarCreatePlacement[] = Object.freeze([
  'start',
  'before-refresh',
  'after-refresh',
]);

/** Sparse per-view user customization for `#pane-topbar` page action placement and order. */
export interface TopbarActionLayout {
  readonly createPlacement?: TopbarCreatePlacement;
  readonly order?: readonly string[];
}

/** Reactive wiring for per-view user-movable `#pane-topbar` page actions. */
export interface WorkbenchTopbarActionLayoutOptions {
  readonly layout: ReadonlySignal<TopbarActionLayout | null>;
  readonly onChange: (viewId: string, next: TopbarActionLayout | null, reason: 'move' | 'reset') => void;
}

/** Imperative handle returned by `mountWorkbenchTopbar`. */
export interface WorkbenchTopbarSpacesOptions {
  readonly spaces: ReadonlySignal<readonly SpaceInfo[]>;
  readonly linkedWorkbenches: ReadonlySignal<readonly LinkedWorkbenchInfo[]>;
  readonly activeSpaceId: ReadonlySignal<string>;
  readonly onSelectSpace: (spaceId: string) => void;
  readonly onOpenLinkedWorkbench?: (link: LinkedWorkbenchInfo) => void;
  readonly onManageSpaces?: () => void;
  readonly onWillOpenOverlay?: () => void;
  readonly openOverlay?: (opts: SpaceFilterOverlayOptions) => Promise<SpaceFilterOverlayHandle>;
}

export interface MountedWorkbenchTopbar {
  readonly filterBarHost: HTMLElement;
  readonly filterBarBefore: HTMLElement;
  readonly filterBadgeKey: ReadonlySignal<string>;
  openActionMenu(actionId?: string): boolean;
  toggleSpaceFilter(anchor?: HTMLElement): void;
  closeSpaceFilter(): void;
  isSpaceFilterOpen(): boolean;
  getSpaceFilterButton(): HTMLButtonElement | null;
}

/** Generic plugin-supplied icon-only page action rendered inline in `#pane-topbar`. */
export interface TopbarViewAction {
  readonly id: string;
  readonly role?: TopbarViewActionRole;
  readonly icon: string;
  readonly ariaLabel: string;
  readonly title?: string;
  readonly action?: string;
  readonly part?: string;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly active?: boolean;
  readonly pressed?: boolean;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly controls?: string;
  readonly indicator?: boolean;
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  /** Optional primary-pointerdown hook (e.g. lazy dialog chunk prefetch before click). */
  readonly onPointerDown?: (trigger: HTMLButtonElement) => void;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single compact tab item rendered inline beside a depth-1 view title in `#pane-topbar`. */
export interface TopbarViewTabItem {
  readonly id: string;
  readonly label: string;
  readonly count?: string;
}

/** Generic plugin-supplied compact inline sub-navigation strip for depth-1 top-level views. */
export interface TopbarViewTabs {
  readonly ariaLabel: string;
  readonly value: string;
  readonly items: readonly TopbarViewTabItem[];
  readonly onChange: (id: string) => void;
}

let topbarActionSeq = 0;

/** Optional reactive wiring for the fixed top-right feedback icon button. */
export interface WorkbenchTopbarFeedbackOptions {
  readonly enabled: ReadonlySignal<boolean>;
  /** Reserves the trailing feedback button width while initial settings hydrate (prevents reload-btn CLS). */
  readonly reserveSlot?: ReadonlySignal<boolean>;
  readonly open: ReadonlySignal<boolean>;
  readonly opening?: ReadonlySignal<boolean>;
  readonly queuedCount?: ReadonlySignal<number>;
  readonly chord?: ReadonlySignal<string>;
  readonly onOpen?: (trigger: HTMLButtonElement, source: 'pointer' | 'keyboard') => void | Promise<unknown>;
  readonly onPointerDown?: () => void;
}

export const SYNC_QUEUE_POPOVER_ID = 'imp-wb-sync-queue';
const SYNC_CHIP_TICK_MS = 60_000;

export interface SyncChipView {
  readonly kind: 'offline' | 'reconnecting' | 'syncing' | 'review';
  readonly tone: 'neutral' | 'accent' | 'warn';
  readonly icon: 'wifi-off' | 'refresh-cw' | 'alert-triangle';
  readonly fullLabel: string;
  readonly compactLabel: string;
  readonly badgeCount: number;
  readonly ariaLabel: string;
  readonly tooltip: string;
  readonly spinning: boolean;
  readonly needsTick: boolean;
}

export interface SyncQueueConflictDiffRow {
  readonly field: string;
  readonly local: string;
  readonly server: string;
}

export interface SyncQueueStateLike {
  readonly sync: ReadonlySignal<SyncStatus>;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  editQueued(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict(clientOpId: string, choice: ConflictChoice): Promise<void>;
  checkUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  dismissOp(clientOpId: string): void;
  retryNow(): void;
}

export interface WorkbenchTopbarSyncOptions {
  readonly state: SyncQueueStateLike;
  readonly now?: () => number;
  /** Hides the live `review`-only chip (e.g. mobile full-screen thread view) while keeping active sync/offline visible. */
  readonly hideReview?: ReadonlySignal<boolean>;
  /** Shows the calm `"Updating server — reconnecting..."` status pill during self-update drain/swap/restart. */
  readonly serverUpdating?: ReadonlySignal<boolean>;
  readonly canRestoreDraft?: (entry: OutboxEntry) => boolean;
  readonly onRestoreDraft?: (entry: OutboxEntry) => Promise<boolean> | boolean;
  readonly onNotify?: (message: string, tone: 'neutral' | 'ok' | 'warn' | 'danger') => void;
}

export interface WorkbenchTopbarOptions {
  readonly view: ReadonlySignal<string>;
  readonly canGoBack?: ReadonlySignal<boolean>;
  readonly getViewTitle?: (viewId: string) => string | undefined;
  readonly breadcrumbs?: ReadonlySignal<readonly BreadcrumbSegment[]>;
  readonly viewActions?: ReadonlySignal<readonly TopbarViewAction[]>;
  readonly viewTabs?: ReadonlySignal<TopbarViewTabs | null>;
  readonly slots: ReadonlySignal<readonly ChromeSlotContribution[]>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
  readonly updateAvailable?: ReadonlySignal<string | null>;
  /** Total pending updates when server/package updates are present (`0` when idle or UI-only). */
  readonly updateCount?: ReadonlySignal<number>;
  readonly onOpenUpdates?: () => void;
  readonly onReload?: () => void | Promise<boolean | void>;
  readonly onOpenSwitcher?: () => void;
  readonly sync?: WorkbenchTopbarSyncOptions;
  readonly feedback?: WorkbenchTopbarFeedbackOptions;
  readonly actionLayout?: WorkbenchTopbarActionLayoutOptions;
  readonly spaces?: WorkbenchTopbarSpacesOptions;
}

const isJsonRecord = (v: unknown): v is JsonObject =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const MAX_ACTION_ORDER_LEN = 32;
const MAX_ACTION_ID_LEN = 64;

const isCreateViewAction = (a: Pick<TopbarViewAction, 'role'>): boolean => a.role === 'create';
const isRefreshViewAction = (a: Pick<TopbarViewAction, 'id' | 'icon' | 'role'>): boolean =>
  a.role === 'refresh' || a.icon === 'refresh-cw' || a.id === 'refresh';
const sameIds = (a: readonly string[], b: readonly string[]): boolean =>
  a.length === b.length && a.every((id, i) => id === b[i]);

/** Type guard for supported `role: 'create'` topbar placements. */
export function isTopbarCreatePlacement(raw: unknown): raw is TopbarCreatePlacement {
  return raw === 'start' || raw === 'before-refresh' || raw === 'after-refresh';
}

/** Normalizes an untrusted per-view action layout, returning `null` for the default layout. */
export function normalizeTopbarActionLayout(raw: unknown): TopbarActionLayout | null {
  if (!isJsonRecord(raw)) return null;
  const rawCp = raw['createPlacement'];
  const createPlacement = rawCp === 'start' || rawCp === 'after-refresh' ? rawCp : undefined;
  let order: string[] | undefined;
  if (Array.isArray(raw['order'])) {
    const seen = new Set<string>();
    for (const item of raw['order']) {
      if (typeof item !== 'string') continue;
      const id = item.trim();
      if (!id || id.length > MAX_ACTION_ID_LEN || seen.has(id)) continue;
      seen.add(id);
      if (seen.size >= MAX_ACTION_ORDER_LEN) break;
    }
    if (seen.size > 0) order = [...seen];
  }
  if (!createPlacement && !order) return null;
  return Object.freeze({
    ...(createPlacement ? { createPlacement } : {}),
    ...(order ? { order: Object.freeze(order) } : {}),
  });
}

/** Structural equality for normalized or optional per-view action layouts. */
export function sameTopbarActionLayout(
  a: TopbarActionLayout | null | undefined,
  b: TopbarActionLayout | null | undefined,
): boolean {
  const cpA = a?.createPlacement ?? DEFAULT_CREATE_PLACEMENT;
  const cpB = b?.createPlacement ?? DEFAULT_CREATE_PLACEMENT;
  return cpA === cpB && sameIds(a?.order ?? [], b?.order ?? []);
}

/**
 * Orders `#pane-topbar` actions canonically: `[...other, ...create, ...refresh]` by default
 * (placing `role: 'create'` immediately inline-start of refresh), preserving un-roled lists
 * and applying optional user `createPlacement` / `order` overrides.
 */
export function orderTopbarViewActions(
  list: readonly TopbarViewAction[],
  layout?: TopbarActionLayout | null,
): readonly TopbarViewAction[] {
  if (list.length <= 1) return list;
  const placement = layout?.createPlacement ?? DEFAULT_CREATE_PLACEMENT;
  const hasRole = list.some((a) => a.role === 'create' || a.role === 'refresh');
  const groupByPlacement = (src: readonly TopbarViewAction[]): TopbarViewAction[] => {
    const others: TopbarViewAction[] = [];
    const creates: TopbarViewAction[] = [];
    const refreshes: TopbarViewAction[] = [];
    for (const a of src) {
      if (isCreateViewAction(a)) creates.push(a);
      else if (isRefreshViewAction(a)) refreshes.push(a);
      else others.push(a);
    }
    if (placement === 'start') return [...creates, ...others, ...refreshes];
    if (placement === 'after-refresh') return [...others, ...refreshes, ...creates];
    return [...others, ...creates, ...refreshes];
  };
  let out = hasRole ? groupByPlacement(list) : [...list];
  if (layout?.order && layout.order.length > 0) {
    const byId = new Map<string, TopbarViewAction>();
    for (const a of out) if (!byId.has(a.id)) byId.set(a.id, a);
    const used = new Set<string>();
    const ranked: TopbarViewAction[] = [];
    for (const id of layout.order) {
      const hit = byId.get(id);
      if (hit && !used.has(id)) { used.add(id); ranked.push(hit); }
    }
    for (const a of out) if (!used.has(a.id)) { used.add(a.id); ranked.push(a); }
    if (hasRole && placement !== DEFAULT_CREATE_PLACEMENT) {
      const creates = ranked.filter(isCreateViewAction);
      const rest = ranked.filter((a) => !isCreateViewAction(a));
      out = placement === 'start' ? [...creates, ...rest] : [...rest, ...creates];
    } else {
      out = ranked;
    }
  }
  return out.length === list.length && out.every((a, i) => a === list[i]) ? list : Object.freeze(out);
}

function keptSiblingOrder(
  ordered: readonly TopbarViewAction[],
  def: readonly TopbarViewAction[],
  omit: (a: TopbarViewAction) => boolean,
): readonly string[] | undefined {
  const curIds = ordered.filter((a) => !omit(a)).map((a) => a.id);
  const defIds = def.filter((a) => !omit(a)).map((a) => a.id);
  return sameIds(curIds, defIds) ? undefined : curIds;
}

/** Sets `createPlacement` while preserving any custom non-create sibling action order. */
export function setTopbarCreatePlacement(
  list: readonly TopbarViewAction[],
  current: TopbarActionLayout | null | undefined,
  placement: TopbarCreatePlacement,
): TopbarActionLayout | null {
  const cur = normalizeTopbarActionLayout(current);
  const ordered = orderTopbarViewActions(list, cur);
  const kept = cur?.order
    ? keptSiblingOrder(ordered, orderTopbarViewActions(list, null), isCreateViewAction)
    : undefined;
  let order = kept;
  if (kept && placement === DEFAULT_CREATE_PLACEMENT) {
    const creates = ordered.filter(isCreateViewAction).map((a) => a.id);
    const ri = kept.findIndex((id) => {
      const a = ordered.find((x) => x.id === id);
      return a ? isRefreshViewAction(a) : false;
    });
    const ins = ri >= 0 ? ri : kept.length;
    order = [...kept.slice(0, ins), ...creates, ...kept.slice(ins)];
  }
  return normalizeTopbarActionLayout({
    createPlacement: placement,
    ...(order ? { order } : {}),
  });
}

/** Steps an action one logical inline slot (`-1` start, `+1` end), returning `null` at default. */
export function stepTopbarActionLayout(
  list: readonly TopbarViewAction[],
  current: TopbarActionLayout | null | undefined,
  actionId: string,
  delta: -1 | 1,
): TopbarActionLayout | null {
  const cur = normalizeTopbarActionLayout(current);
  const target = list.find((a) => a.id === actionId);
  if (!target) return cur;
  const def = orderTopbarViewActions(list, null);
  const defIds = def.map((a) => a.id);
  const ordered = orderTopbarViewActions(list, cur);
  const placement = cur?.createPlacement ?? DEFAULT_CREATE_PLACEMENT;
  const toOrder = (ids: readonly string[], cp?: TopbarCreatePlacement): TopbarActionLayout | null => {
    if ((!cp || cp === DEFAULT_CREATE_PLACEMENT) && sameIds(ids, defIds)) return null;
    return normalizeTopbarActionLayout({ ...(cp ? { createPlacement: cp } : {}), order: ids });
  };
  if (isCreateViewAction(target)) {
    const rest = ordered.filter((a) => a.id !== actionId);
    if (placement === 'start') {
      return delta < 0 ? cur : toOrder([actionId, ...rest.map((a) => a.id)]);
    }
    if (placement === 'after-refresh') {
      if (delta > 0) return cur;
      const ri = rest.findIndex(isRefreshViewAction);
      const ins = ri >= 0 ? ri : rest.length;
      const rIds = rest.map((a) => a.id);
      return toOrder([...rIds.slice(0, ins), actionId, ...rIds.slice(ins)]);
    }
    const idx = ordered.findIndex((a) => a.id === actionId);
    const nextIdx = idx + delta;
    const kept = keptSiblingOrder(ordered, def, (a) => a.id === actionId);
    const withCp = (cp: TopbarCreatePlacement): TopbarActionLayout | null =>
      normalizeTopbarActionLayout({ createPlacement: cp, ...(kept ? { order: kept } : {}) });
    if (nextIdx < 0) return withCp('start');
    if (nextIdx >= ordered.length) return withCp('after-refresh');
    const ids = ordered.map((a) => a.id);
    [ids[idx], ids[nextIdx]] = [ids[nextIdx]!, ids[idx]!];
    if (delta > 0) {
      const after = withCp('after-refresh');
      if (sameIds(ids, orderTopbarViewActions(list, after).map((a) => a.id))) return after;
    }
    return toOrder(ids);
  }
  const idx = ordered.findIndex((a) => a.id === actionId);
  const nextIdx = idx + delta;
  if (idx < 0 || nextIdx < 0 || nextIdx >= ordered.length) return cur;
  const ids = ordered.map((a) => a.id);
  [ids[idx], ids[nextIdx]] = [ids[nextIdx]!, ids[idx]!];
  return toOrder(ids, cur?.createPlacement);
}

/** Formats the quiet shell-owned `#pane-topbar` sync chip (`null` when healthy/hidden; `specs/offline.md` §4.3). */
export function formatSyncChipState(sync: SyncStatus, nowMs = Date.now()): SyncChipView | null {
  const reviewCount = Math.max(0, (sync.conflictCount ?? 0) + (sync.unknownCount ?? 0) + (sync.failedCount ?? 0));
  const pendingCount = Math.max(0, sync.visiblePendingCount ?? sync.pendingCount ?? 0);
  const phase = sync.phase;

  if (phase === 'offline') {
    const ts = typeof sync.lastSyncedAt === 'number' && Number.isFinite(sync.lastSyncedAt) ? sync.lastSyncedAt : null;
    const rawAgo = ts !== null ? formatRelativeTime(ts, { now: nowMs, style: 'short' }) : '';
    const ago = rawAgo && rawAgo !== MISSING_VALUE ? rawAgo : '';
    const rawNarrow = ts !== null ? formatRelativeTime(ts, { now: nowMs, style: 'narrow' }) : '';
    const narrow = rawNarrow && rawNarrow !== MISSING_VALUE ? rawNarrow.replace(/\s+ago$/i, '') : '';
    const parts = [ago ? `Offline \u00b7 updated ${ago}` : 'Offline'];
    if (pendingCount > 0) parts.push(`${pendingCount} queued`);
    if (reviewCount > 0) parts.push(`${reviewCount} need review`);
    const fullLabel = parts.join(' \u00b7 ');
    const compactLabel = narrow ? `Offline \u00b7 ${narrow}` : 'Offline';
    const hasWarn = reviewCount > 0 || Boolean(sync.authRequired);
    const detail = sync.authRequired ? 'Session expired \u00b7 sign in to resume syncing' : fullLabel;
    return {
      kind: 'offline',
      tone: hasWarn ? 'warn' : 'neutral',
      icon: hasWarn ? 'alert-triangle' : 'wifi-off',
      fullLabel,
      compactLabel,
      badgeCount: pendingCount + reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: false,
      needsTick: ts !== null,
    };
  }

  if (phase === 'reconnecting') {
    const base = 'Reconnecting\u2026';
    const parts = [base];
    if (pendingCount > 0) parts.push(`${pendingCount} queued`);
    if (reviewCount > 0) parts.push(`${reviewCount} need review`);
    const detail = sync.authRequired ? 'Session expired \u00b7 sign in to resume syncing' : parts.join(' \u00b7 ');
    return {
      kind: 'reconnecting',
      tone: reviewCount > 0 || sync.authRequired ? 'warn' : 'neutral',
      icon: reviewCount > 0 || sync.authRequired ? 'alert-triangle' : 'refresh-cw',
      fullLabel: base,
      compactLabel: base,
      badgeCount: pendingCount + reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: !sync.authRequired && reviewCount === 0,
      needsTick: false,
    };
  }

  const queuedCount = Math.min(pendingCount, Math.max(0, sync.visibleQueuedCount ?? 0));
  const allQueued = pendingCount > 0 && queuedCount >= pendingCount;
  const pendLabel = `${pendingCount} ${allQueued ? 'queued' : 'pending'}`;

  if (reviewCount > 0) {
    const fullLabel = `${reviewCount} need review`;
    const detail = pendingCount > 0 ? `${fullLabel} \u00b7 ${pendLabel}` : fullLabel;
    return {
      kind: 'review',
      tone: 'warn',
      icon: 'alert-triangle',
      fullLabel,
      compactLabel: '',
      badgeCount: reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: false,
      needsTick: false,
    };
  }

  if (pendingCount > 0) {
    return {
      kind: 'syncing',
      tone: allQueued ? 'neutral' : 'accent',
      icon: 'refresh-cw',
      fullLabel: pendLabel,
      compactLabel: pendLabel,
      badgeCount: 0,
      ariaLabel: `${pendLabel}. Open Sync & Queue`,
      tooltip: pendLabel,
      spinning: phase === 'live' && !allQueued,
      needsTick: false,
    };
  }

  return null;
}

/** Collects transitive non-acked `dependsOn` dependent IDs for `rootId` (excluding `rootId`). */
export function collectOutboxDependents(outbox: readonly OutboxEntry[], rootId: string): string[] {
  const seen = new Set<string>([rootId]);
  const out: string[] = [];
  let grew = true;
  while (grew) {
    grew = false;
    for (const e of outbox) {
      if (e.status === 'acked' || seen.has(e.clientOpId)) continue;
      if (e.dependsOn.some((d) => seen.has(d))) {
        seen.add(e.clientOpId);
        out.push(e.clientOpId);
        grew = true;
      }
    }
  }
  return out;
}

function isAttentionStatus(status: OutboxEntry['status']): boolean {
  return status === 'conflict' || status === 'unknown' || status === 'failed';
}

function formatDiffVal(v: unknown): string {
  if (v === undefined) return '(unset)';
  if (typeof v === 'string') return v.length > 160 ? `${v.slice(0, 157)}\u2026` : v;
  try {
    const s = JSON.stringify(v);
    return s.length > 160 ? `${s.slice(0, 157)}\u2026` : s;
  } catch {
    return String(v);
  }
}

function extractLocalFields(entry: OutboxEntry): Record<string, JsonValue> {
  const out: Record<string, JsonValue> = {};
  if (entry.action) {
    const p = entry.action.payload;
    const src = isJsonRecord(p['body']) ? p['body'] : p;
    for (const [k, v] of Object.entries(src)) {
      if (k === 'expected_version' || k === 'attempted' || k === 'context' || k === 'images') continue;
      out[k] = v;
    }
    return out;
  }
  for (const op of entry.ops) {
    if ('PatchNode' in op) Object.assign(out, op.PatchNode.patch);
    else if ('PutNode' in op) Object.assign(out, op.PutNode.body);
    else if ('TablePatch' in op) Object.assign(out, op.TablePatch.fields);
    else if ('TablePut' in op) Object.assign(out, op.TablePut.values);
  }
  return out;
}

/** Builds a compact local-vs-server field diff for a `conflict` outbox entry. */
export function buildConflictDiffRows(entry: OutboxEntry): SyncQueueConflictDiffRow[] {
  const cf = entry.conflict;
  if (!cf) return [];
  const local = extractLocalFields(entry);
  const server = cf.serverFields;
  if (server['__deleted'] === true) {
    return [{ field: 'status', local: 'Modified', server: 'Deleted on server' }];
  }
  const keys = new Set<string>([...Object.keys(local), ...Object.keys(server)]);
  const rows: SyncQueueConflictDiffRow[] = [];
  for (const k of keys) {
    if (k === 'client_op_id' || k === 'created_at' || k === 'updated_at') continue;
    const lv = local[k];
    const sv = server[k];
    if (lv === undefined && Object.keys(local).length > 0) continue;
    const ls = formatDiffVal(lv);
    const ss = formatDiffVal(sv);
    if (ls === ss) continue;
    rows.push({ field: k, local: ls, server: ss });
    if (rows.length >= 8) break;
  }
  if (rows.length === 0) {
    for (const k of Object.keys(server).slice(0, 4)) {
      rows.push({ field: k, local: formatDiffVal(local[k]), server: formatDiffVal(server[k]) });
    }
  }
  return rows;
}

function describeOutboxEntry(entry: OutboxEntry): string {
  if (entry.label?.trim()) return entry.label.trim();
  if (entry.action) {
    const p = entry.action.payload;
    if (entry.action.kind === ACTION_REPLY_SEND && typeof p['body'] === 'string') {
      return `Message: ${p['body'].trim() || '(attachment)'}`.slice(0, 72);
    }
    if (entry.action.kind === ACTION_FEEDBACK_SUBMIT && typeof p['title'] === 'string') {
      return `Feedback: ${p['title'].trim()}`.slice(0, 72);
    }
    return entry.action.kind;
  }
  for (const op of entry.ops) {
    if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') {
      return `Message: ${op.PutNode.body['body'].trim() || '(attachment)'}`.slice(0, 72);
    }
    if ('PatchNode' in op) return `Update ${op.PatchNode.id}`;
    if ('PutNode' in op) return `Create ${op.PutNode.id ?? 'item'}`;
    if ('TablePut' in op || 'TableDelete' in op || 'TablePatch' in op) return 'Table update';
  }
  return 'Queued change';
}

interface EditableOutboxSpec {
  readonly mode: 'text' | 'json';
  readonly fieldLabel: string;
  readonly initial: string;
  readonly apply: (raw: string, serverVersion?: number) => {
    readonly ops: readonly CommitOp[];
    readonly payload?: JsonObject;
    readonly label?: string;
  };
}

function rebaseActionPayload(payload: JsonObject, serverVersion?: number): JsonObject {
  if (typeof serverVersion !== 'number' || !Number.isFinite(serverVersion)) return payload;
  let next = payload;
  if ('expected_version' in next) {
    next = { ...next, expected_version: serverVersion };
  }
  const body = next['body'];
  if (isJsonRecord(body) && 'expected_version' in body) {
    next = { ...next, body: { ...body, expected_version: serverVersion } };
  }
  return next;
}

function rewriteMessageOpsBody(ops: readonly CommitOp[], body: string): CommitOp[] {
  return ops.map((op) => {
    if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') {
      return { PutNode: { ...op.PutNode, body: { ...op.PutNode.body, body } } };
    }
    if ('PatchNode' in op && typeof op.PatchNode.patch['body'] === 'string') {
      return { PatchNode: { ...op.PatchNode, patch: { ...op.PatchNode.patch, body } } };
    }
    if ('EmitEvent' in op && op.EmitEvent.payload && typeof op.EmitEvent.payload['body'] === 'string') {
      return { EmitEvent: { ...op.EmitEvent, payload: { ...op.EmitEvent.payload, body } } };
    }
    return op;
  });
}

function getEditableSpec(entry: OutboxEntry): EditableOutboxSpec | null {
  if (entry.action) {
    const { kind, payload } = entry.action;
    if (kind === ACTION_BLOB_UPLOAD) return null;
    if (kind === ACTION_REPLY_SEND && typeof payload['body'] === 'string') {
      return {
        mode: 'text',
        fieldLabel: 'Message',
        initial: payload['body'],
        apply: (raw) => {
          const hasAtt = Array.isArray(payload['attachments']) && payload['attachments'].length > 0;
          if (!raw.trim() && !hasAtt) throw new Error('Message cannot be empty.');
          return {
            ops: entry.ops,
            payload: { ...payload, body: raw },
            label: `Message: ${raw.trim() || '(attachment)'}`.slice(0, 60),
          };
        },
      };
    }
    if (kind === 'channel.update' && typeof payload['description'] === 'string') {
      return {
        mode: 'text',
        fieldLabel: 'Channel topic',
        initial: payload['description'],
        apply: (raw, sv) => ({
          ops: entry.ops.map((op) => ('PatchNode' in op
            ? { PatchNode: { ...op.PatchNode, patch: { ...op.PatchNode.patch, description: raw.trim() } } }
            : op)),
          payload: rebaseActionPayload({ ...payload, description: raw.trim() }, sv),
        }),
      };
    }
    if (kind === 'channel.create' && typeof payload['name'] === 'string') {
      if (entry.status === 'queued' && payload['attempted'] === true) return null;
      return {
        mode: 'text',
        fieldLabel: 'Channel name',
        initial: payload['name'],
        apply: (raw) => {
          const name = raw.trim().toLowerCase().replace(/^[>#]/, '').trim();
          if (!name) throw new Error('Channel name is required.');
          return {
            ops: entry.ops.map((op) => ('PutNode' in op
              ? { PutNode: { ...op.PutNode, id: `channel:${name}`, body: { ...op.PutNode.body, name, label: name } } }
              : op)),
            payload: { ...payload, name },
            label: `Create > ${name}`.slice(0, 60),
          };
        },
      };
    }
    if (kind === ACTION_FEEDBACK_SUBMIT && typeof payload['title'] === 'string') {
      const editable: JsonObject = {
        title: payload['title'],
        body: typeof payload['body'] === 'string' ? payload['body'] : '',
      };
      return {
        mode: 'json',
        fieldLabel: 'Feedback (JSON)',
        initial: JSON.stringify(editable, null, 2),
        apply: (raw) => {
          const parsed: unknown = JSON.parse(raw);
          if (!isJsonRecord(parsed) || typeof parsed['title'] !== 'string' || !parsed['title'].trim()) {
            throw new Error('Provide a JSON object with a non-empty "title".');
          }
          const body = typeof parsed['body'] === 'string' ? parsed['body'] : '';
          return {
            ops: entry.ops,
            payload: { ...payload, title: parsed['title'], body },
            label: `Feedback: ${parsed['title'].trim()}`.slice(0, 60),
          };
        },
      };
    }
    return {
      mode: 'json',
      fieldLabel: 'Payload (JSON)',
      initial: JSON.stringify(payload, null, 2),
      apply: (raw, sv) => {
        const parsed: unknown = JSON.parse(raw);
        if (!isJsonRecord(parsed)) throw new Error('Expected a JSON object.');
        return { ops: entry.ops, payload: rebaseActionPayload(parsed, sv) };
      },
    };
  }

  const msgOp = entry.ops.find((op) => 'PutNode' in op && typeof op.PutNode.body['body'] === 'string');
  if (msgOp && 'PutNode' in msgOp) {
    return {
      mode: 'text',
      fieldLabel: 'Message',
      initial: String(msgOp.PutNode.body['body']),
      apply: (raw) => {
        const hasAtt = Array.isArray(msgOp.PutNode.body['attachments']) && msgOp.PutNode.body['attachments'].length > 0;
        if (!raw.trim() && !hasAtt) throw new Error('Message cannot be empty.');
        return {
          ops: rewriteMessageOpsBody(entry.ops, raw),
          label: `Message: ${raw.trim() || '(attachment)'}`.slice(0, 60),
        };
      },
    };
  }

  const patchIdx = entry.ops.findIndex((op) => 'PatchNode' in op);
  if (patchIdx >= 0) {
    const pOp = entry.ops[patchIdx] as { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } };
    const keys = Object.keys(pOp.PatchNode.patch);
    if (keys.length === 1 && typeof pOp.PatchNode.patch[keys[0]!] === 'string') {
      const k = keys[0]!;
      return {
        mode: 'text',
        fieldLabel: k,
        initial: String(pOp.PatchNode.patch[k]),
        apply: (raw) => ({
          ops: entry.ops.map((op, i) => (i === patchIdx ? { PatchNode: { id: pOp.PatchNode.id, patch: { [k]: raw } } } : op)),
        }),
      };
    }
    return {
      mode: 'json',
      fieldLabel: 'Fields (JSON)',
      initial: JSON.stringify(pOp.PatchNode.patch, null, 2),
      apply: (raw) => {
        const parsed: unknown = JSON.parse(raw);
        if (!isJsonRecord(parsed)) throw new Error('Expected a JSON object.');
        return {
          ops: entry.ops.map((op, i) => (i === patchIdx ? { PatchNode: { id: pOp.PatchNode.id, patch: parsed } } : op)),
        };
      },
    };
  }

  return null;
}

/** Builds the `ConflictChoice` for `Keep mine`, rebasing action `expected_version` onto `serverVersion`. */
export function buildKeepMineChoice(entry: OutboxEntry): ConflictChoice {
  const sv = entry.conflict?.serverVersion;
  if (entry.action && typeof sv === 'number' && Number.isFinite(sv)) {
    const rebased = rebaseActionPayload(entry.action.payload, sv);
    if (rebased !== entry.action.payload) {
      return { merged: entry.ops, payload: rebased };
    }
  }
  return 'keep-mine';
}

/** Renders the interactive Sync & Queue popover/sheet body (`specs/offline.md` §§4.3, 5.4). */
export function renderSyncQueuePanel(
  root: HTMLElement,
  opts: WorkbenchTopbarSyncOptions & {
    readonly close: () => void;
    readonly signal: AbortSignal;
  },
): void {
  defineBadge();
  defineButton();
  defineIcon();
  const doc = root.ownerDocument;
  const now = opts.now ?? Date.now;
  const st = opts.state;

  const panel = doc.createElement('div');
  panel.className = 'imp-wb-sync-panel';
  panel.dataset['part'] = 'sync-queue-panel';

  const head = doc.createElement('div');
  head.className = 'imp-wb-sync-head';
  const headText = doc.createElement('div');
  headText.className = 'imp-wb-sync-head-text';
  const heading = doc.createElement('h2');
  heading.className = 'imp-wb-sync-title';
  heading.textContent = 'Sync & Queue';
  const subtitle = doc.createElement('p');
  subtitle.className = 'imp-wb-sync-sub';
  subtitle.dataset['part'] = 'sync-queue-status';
  headText.append(heading, subtitle);

  const headActions = doc.createElement('div');
  headActions.className = 'imp-wb-sync-head-actions';
  const retryBtn = doc.createElement('imp-button') as ImpButton;
  retryBtn.size = 'sm';
  retryBtn.variant = 'ghost';
  retryBtn.dataset['action'] = 'sync-retry-now';
  retryBtn.textContent = 'Retry now';
  retryBtn.addEventListener('click', () => {
    if (opts.signal.aborted) return;
    st.retryNow();
  }, { signal: opts.signal });

  const closeBtn = doc.createElement('button');
  closeBtn.type = 'button';
  closeBtn.className = 'imp-wb-icon-btn imp-wb-sync-close';
  closeBtn.dataset['action'] = 'sync-close';
  closeBtn.setAttribute('aria-label', 'Close Sync & Queue');
  const closeIcon = doc.createElement('imp-icon') as ImpIcon;
  closeIcon.name = 'x';
  closeIcon.size = 'sm';
  closeIcon.setAttribute('aria-hidden', 'true');
  closeBtn.appendChild(closeIcon);
  closeBtn.addEventListener('click', () => opts.close(), { signal: opts.signal });
  headActions.append(retryBtn, closeBtn);
  head.append(headText, headActions);

  const degradedEl = doc.createElement('p');
  degradedEl.className = 'imp-wb-sync-note';
  degradedEl.dataset['part'] = 'sync-storage-degraded';
  degradedEl.textContent = 'Offline persistence is unavailable across reloads.';
  degradedEl.hidden = true;

  const feedbackEl = doc.createElement('p');
  feedbackEl.className = 'imp-wb-sync-note';
  feedbackEl.dataset['part'] = 'sync-queue-notice';
  feedbackEl.setAttribute('role', 'status');
  feedbackEl.setAttribute('aria-live', 'polite');
  feedbackEl.hidden = true;

  const listEl = doc.createElement('div');
  listEl.className = 'imp-wb-sync-list';
  listEl.dataset['part'] = 'sync-queue-list';
  attachKeyboardScrollAnchor(listEl, { signal: opts.signal });

  panel.append(head, degradedEl, feedbackEl, listEl);
  root.replaceChildren(panel);

  let editingId: string | null = null;
  let editDraft = '';
  let editError = '';
  let confirmDrop: {
    readonly id: string;
    readonly kind: 'cancel' | 'restore' | 'take-server';
    readonly dependents: readonly string[];
  } | null = null;
  let notice = '';
  const busyIds = new Set<string>();

  const setNotice = (msg: string): void => {
    notice = msg;
    feedbackEl.textContent = msg;
    feedbackEl.hidden = !msg;
  };

  const mkBtn = (
    label: string,
    action: string,
    variant: ImpButton['variant'],
    onClick: () => void,
    tone?: ImpButton['tone'],
    disabled = false,
  ): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = variant;
    if (tone) b.tone = tone;
    b.disabled = disabled;
    b.dataset['action'] = action;
    b.textContent = label;
    b.addEventListener('click', (ev) => {
      ev.stopPropagation();
      if (!opts.signal.aborted && !b.disabled) onClick();
    }, { signal: opts.signal });
    return b;
  };

  const runCancel = async (entry: OutboxEntry, cascade: boolean, restore: boolean): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    const deps = collectOutboxDependents(st.outbox.peek(), id);
    if (deps.length > 0 && !cascade) {
      confirmDrop = { id, kind: restore ? 'restore' : 'cancel', dependents: deps };
      render();
      return;
    }
    busyIds.add(id);
    setNotice('');
    render();
    try {
      let restored = false;
      if (restore && opts.onRestoreDraft) {
        restored = Boolean(await opts.onRestoreDraft(entry));
        if (!restored) {
          setNotice('Could not restore draft; queued item kept.');
          return;
        }
      }
      const res = await st.cancelQueued(id, cascade ? { cascade: true } : undefined);
      if (!res.ok) {
        if (res.reason === 'has_dependents') {
          confirmDrop = { id, kind: restore ? 'restore' : 'cancel', dependents: res.dependents ?? [] };
        } else if (res.reason === 'already_sending') {
          setNotice('Already sending \u2014 cannot cancel.');
        }
        return;
      }
      confirmDrop = null;
      if (editingId === id) editingId = null;
      if (restored) {
        setNotice('Draft restored.');
        opts.onNotify?.('Draft restored', 'neutral');
      } else if (res.cancelled.length > 1) {
        setNotice(`Cancelled ${res.cancelled.length} queued items.`);
      }
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const runTakeServer = async (entry: OutboxEntry, dropDependents: boolean): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    busyIds.add(id);
    setNotice('');
    confirmDrop = null;
    render();
    try {
      if (dropDependents) {
        const deps = collectOutboxDependents(st.outbox.peek(), id).reverse();
        for (const depId of deps) {
          const dep = st.outbox.peek().find((e) => e.clientOpId === depId);
          if (!dep) continue;
          if (dep.status === 'queued') await st.cancelQueued(depId, { cascade: true, force: true });
          else if (dep.status === 'conflict') await st.resolveConflict(depId, 'take-server');
          else if (dep.status === 'failed' || dep.status === 'unknown') st.dismissOp(depId);
        }
      }
      await st.resolveConflict(id, 'take-server');
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const runSaveEdit = async (entry: OutboxEntry, spec: EditableOutboxSpec): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    let built: ReturnType<EditableOutboxSpec['apply']>;
    try {
      built = spec.apply(editDraft, entry.conflict?.serverVersion);
    } catch (err) {
      editError = err instanceof Error ? err.message : 'Invalid value.';
      render();
      return;
    }
    editError = '';
    setNotice('');
    busyIds.add(id);
    try {
      if (entry.status === 'queued') {
        const res = await st.editQueued(id, {
          ops: built.ops,
          ...(built.payload ? { payload: built.payload } : {}),
          ...(built.label !== undefined ? { label: built.label } : {}),
        });
        if (!res.ok) {
          setNotice(res.reason === 'already_sending' ? 'Already sending \u2014 cannot edit.' : 'Item is no longer queued.');
        }
        editingId = null;
      } else if (entry.status === 'conflict') {
        editingId = null;
        render();
        await st.resolveConflict(id, {
          merged: built.ops,
          ...(built.payload ? { payload: built.payload } : {}),
        });
      } else if (entry.status === 'failed') {
        const next = await st.enqueue({
          door: entry.door,
          ops: built.ops,
          ...(entry.dependsOn.length > 0 ? { dependsOn: entry.dependsOn } : {}),
          ...(entry.preconditions.length > 0 ? { preconditions: entry.preconditions } : {}),
          ...(entry.action ? { action: { kind: entry.action.kind, payload: built.payload ?? entry.action.payload } } : {}),
          ...(entry.blobRefs?.length ? { blobRefs: entry.blobRefs } : {}),
          ...(entry.mergePolicy ? { mergePolicy: entry.mergePolicy } : {}),
          ...(entry.quiet !== undefined ? { quiet: entry.quiet } : {}),
          ...((built.label ?? entry.label) !== undefined ? { label: built.label ?? entry.label } : {}),
        });
        for (const dep of st.outbox.peek()) {
          if (dep.status === 'queued' && dep.attempts === 0 && dep.dependsOn.includes(id)) {
            await st.editQueued(dep.clientOpId, {
              dependsOn: dep.dependsOn.map((d) => (d === id ? next.clientOpId : d)),
            }).catch(() => undefined);
          }
        }
        st.dismissOp(id);
        editingId = null;
      }
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const render = (): void => {
    if (opts.signal.aborted) return;
    const sync = st.sync.peek();
    const outbox = st.outbox.peek();
    const nowMs = now();
    const chip = formatSyncChipState(sync, nowMs);
    subtitle.textContent = sync.authRequired
      ? 'Session expired \u00b7 sign in to resume syncing'
      : chip
        ? chip.tooltip
        : 'Connected \u00b7 up to date';
    degradedEl.hidden = sync.storageDegraded !== true;
    feedbackEl.textContent = notice;
    feedbackEl.hidden = !notice;

    const active = outbox.filter((e) => e.status !== 'acked');
    const visible = active.filter((e) => !e.quiet || isAttentionStatus(e.status));
    const quietCount = active.length - visible.length;
    const hasPending = active.some((e) => e.status === 'queued');
    retryBtn.hidden = !hasPending;
    retryBtn.disabled = sync.phase !== 'live' || sync.authRequired === true;
    retryBtn.title = retryBtn.disabled ? UNAVAILABLE_OFFLINE : 'Retry queued changes now';

    if (visible.length === 0) {
      const empty = doc.createElement('p');
      empty.className = 'imp-wb-sync-empty';
      empty.dataset['part'] = 'sync-queue-empty';
      empty.textContent = quietCount > 0
        ? `${quietCount} background update${quietCount === 1 ? '' : 's'} queued.`
        : 'No queued changes.';
      listEl.replaceChildren(empty);
      return;
    }

    const prevEditCard = editingId
      ? Array.from(listEl.children).find((el): el is HTMLElement =>
          el instanceof HTMLElement && el.dataset['opId'] === editingId && el.dataset['editKey'] !== undefined)
      : undefined;
    const parkedIds = collectParkedOpIds(active);
    const syncOff = sync.phase === 'offline' || sync.phase === 'reconnecting' || sync.authRequired === true;
    const items: HTMLElement[] = [];
    for (const entry of visible) {
      const id = entry.clientOpId;
      const busy = busyIds.has(id);
      if (editingId === id && prevEditCard && prevEditCard.dataset['editKey'] === `${entry.status}|${busy ? 1 : 0}|${editError}`) {
        items.push(prevEditCard);
        continue;
      }
      const card = doc.createElement('div');
      card.className = 'imp-wb-sync-item';
      card.dataset['part'] = 'sync-queue-item';
      card.dataset['opId'] = id;
      card.dataset['status'] = entry.status;

      const top = doc.createElement('div');
      top.className = 'imp-wb-sync-item-top';
      const badge = doc.createElement('imp-badge') as ImpBadge;
      badge.size = 'sm';
      badge.variant = 'soft';
      badge.dataset['part'] = 'sync-item-badge';
      const bi = resolveCommitBadge(entry.status, {
        offline: syncOff,
        attempts: parkedIds.has(id) ? 1 : entry.attempts,
        needsProbe: entry.needsProbe,
      })!;
      badge.tone = bi.tone;
      badge.dataset['commitState'] = bi.state;
      badge.textContent = bi.label;
      const title = doc.createElement('span');
      title.className = 'imp-wb-sync-item-title';
      title.textContent = describeOutboxEntry(entry);
      const time = doc.createElement('span');
      time.className = 'imp-wb-sync-item-time';
      const rel = formatRelativeTime(entry.createdAt, { now: nowMs, style: 'narrow' });
      time.textContent = rel === MISSING_VALUE ? '' : rel;
      top.append(badge, title, time);
      card.appendChild(top);

      const deps = collectOutboxDependents(outbox, id);
      if (deps.length > 0) {
        const depNote = doc.createElement('p');
        depNote.className = 'imp-wb-sync-item-meta';
        depNote.textContent = `${deps.length} dependent item${deps.length === 1 ? '' : 's'} waiting`;
        card.appendChild(depNote);
      }

      if (entry.status === 'conflict' && entry.conflict) {
        const reason = doc.createElement('p');
        reason.className = 'imp-wb-sync-item-meta';
        reason.textContent = `${entry.conflict.reason} (server v${entry.conflict.serverVersion})`;
        card.appendChild(reason);
        const rows = buildConflictDiffRows(entry);
        if (rows.length > 0) {
          const diff = doc.createElement('dl');
          diff.className = 'imp-wb-sync-diff';
          diff.dataset['part'] = 'sync-conflict-diff';
          for (const r of rows) {
            const dt = doc.createElement('dt');
            dt.textContent = r.field;
            const dd = doc.createElement('dd');
            dd.textContent = `Yours: ${r.local} \u00b7 Server: ${r.server}`;
            diff.append(dt, dd);
          }
          card.appendChild(diff);
        }
      } else if (entry.error?.message) {
        const errEl = doc.createElement('p');
        errEl.className = 'imp-wb-sync-item-meta';
        errEl.dataset['part'] = 'sync-item-error';
        errEl.textContent = entry.error.message;
        card.appendChild(errEl);
      } else if (entry.status === 'unknown') {
        const unkEl = doc.createElement('p');
        unkEl.className = 'imp-wb-sync-item-meta';
        unkEl.textContent = 'Delivery outcome is uncertain. Check status before retrying.';
        card.appendChild(unkEl);
      }

      const spec = getEditableSpec(entry);
      const canRestore = Boolean(opts.onRestoreDraft && (opts.canRestoreDraft ? opts.canRestoreDraft(entry) : false));

      if (editingId === id && spec) {
        card.dataset['editKey'] = `${entry.status}|${busy ? 1 : 0}|${editError}`;
        const editInputId = `${SYNC_QUEUE_POPOVER_ID}-edit`;
        const form = doc.createElement('div');
        form.className = 'imp-wb-sync-edit';
        form.dataset['part'] = 'sync-edit-form';
        const lbl = doc.createElement('label');
        lbl.className = 'imp-wb-sync-item-meta';
        lbl.htmlFor = editInputId;
        lbl.textContent = spec.fieldLabel;
        const ta = doc.createElement('textarea');
        ta.id = editInputId;
        ta.className = 'imp-wb-sync-textarea';
        ta.dataset['part'] = 'sync-edit-input';
        ta.rows = spec.mode === 'json' ? 4 : 2;
        ta.value = editDraft;
        ta.setAttribute('aria-label', spec.fieldLabel);
        ta.addEventListener('input', () => { editDraft = ta.value; }, { signal: opts.signal });
        ta.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key === 'Escape') {
            ev.preventDefault();
            ev.stopPropagation();
            editingId = null;
            editError = '';
            render();
          } else if (ev.key === 'Enter' && (ev.metaKey || ev.ctrlKey)) {
            ev.preventDefault();
            void runSaveEdit(entry, spec);
          }
        }, { signal: opts.signal });
        form.append(lbl, ta);
        if (editError) {
          const ee = doc.createElement('p');
          ee.className = 'imp-wb-sync-note';
          ee.setAttribute('role', 'alert');
          ee.textContent = editError;
          form.appendChild(ee);
        }
        const eActs = doc.createElement('div');
        eActs.className = 'imp-wb-sync-actions';
        eActs.append(
          mkBtn(entry.status === 'queued' ? 'Save' : 'Save & retry', 'sync-edit-save', 'primary', () => {
            void runSaveEdit(entry, spec);
          }, undefined, busy),
          mkBtn('Cancel', 'sync-edit-cancel', 'ghost', () => {
            editingId = null;
            editError = '';
            render();
          }, undefined, busy),
        );
        form.appendChild(eActs);
        card.appendChild(form);
      } else if (confirmDrop && confirmDrop.id === id) {
        const cd = confirmDrop;
        const n = cd.dependents.length;
        const box = doc.createElement('div');
        box.className = 'imp-wb-sync-confirm';
        box.dataset['part'] = 'sync-cascade-confirm';
        box.setAttribute('role', 'alert');
        const prompt = doc.createElement('p');
        prompt.className = 'imp-wb-sync-item-meta';
        prompt.textContent = cd.kind === 'take-server'
          ? `Take server version? ${n} dependent item${n === 1 ? '' : 's'} depend on this change.`
          : `Cancel this and ${n} dependent item${n === 1 ? '' : 's'}?`;
        const cActs = doc.createElement('div');
        cActs.className = 'imp-wb-sync-actions';
        if (cd.kind === 'take-server') {
          cActs.append(
            mkBtn(`Drop all (${n + 1})`, 'sync-confirm-cascade', 'danger', () => { void runTakeServer(entry, true); }, undefined, busy),
            mkBtn('Drop only this', 'sync-confirm-single', 'secondary', () => { void runTakeServer(entry, false); }, undefined, busy),
          );
        } else {
          cActs.append(
            mkBtn(`Cancel ${n + 1} items`, 'sync-confirm-cascade', 'danger', () => {
              void runCancel(entry, true, cd.kind === 'restore');
            }, undefined, busy),
          );
        }
        cActs.append(mkBtn('Keep', 'sync-confirm-keep', 'ghost', () => { confirmDrop = null; render(); }, undefined, busy));
        box.append(prompt, cActs);
        card.appendChild(box);
      } else {
        const acts = doc.createElement('div');
        acts.className = 'imp-wb-sync-actions';
        if (entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe) {
          if (spec) {
            acts.appendChild(mkBtn('Edit', 'sync-edit', 'ghost', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy));
          }
          if (canRestore) {
            acts.appendChild(mkBtn('Restore to draft', 'sync-restore-draft', 'ghost', () => {
              void runCancel(entry, false, true);
            }, undefined, busy));
          }
          acts.appendChild(mkBtn('Cancel', 'sync-cancel', 'ghost', () => {
            void runCancel(entry, false, false);
          }, 'danger', busy));
        } else if (entry.status === 'conflict') {
          acts.appendChild(mkBtn('Keep mine', 'sync-keep-mine', 'secondary', () => {
            setNotice('');
            void st.resolveConflict(id, buildKeepMineChoice(entry)).catch((err: unknown) => {
              if (!opts.signal.aborted) setNotice(err instanceof Error ? err.message : String(err));
            });
          }, undefined, busy));
          acts.appendChild(mkBtn('Take server', 'sync-take-server', 'ghost', () => {
            if (deps.length > 0) {
              confirmDrop = { id, kind: 'take-server', dependents: deps };
              render();
            } else {
              void runTakeServer(entry, false);
            }
          }, undefined, busy));
          if (spec) {
            acts.appendChild(mkBtn('Edit & retry', 'sync-edit-retry', 'outline', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy));
          }
        } else if (entry.status === 'unknown') {
          const off = sync.phase !== 'live' || sync.authRequired === true;
          const chk = mkBtn('Check status', 'sync-check-status', 'secondary', () => {
            busyIds.add(id);
            setNotice('');
            render();
            void st.checkUnknown(id).catch((err: unknown) => {
              setNotice(err instanceof Error ? err.message : String(err));
            }).finally(() => {
              busyIds.delete(id);
              if (!opts.signal.aborted) render();
            });
          }, undefined, busy || off);
          if (off) chk.title = UNAVAILABLE_OFFLINE;
          acts.appendChild(chk);
          const retryOff = off && entry.door === 'one-way';
          const rBtn = mkBtn('Retry', 'sync-retry-unknown', 'outline', () => {
            setNotice('');
            void st.retryUnknown(id).catch((err: unknown) => {
              if (!opts.signal.aborted) setNotice(err instanceof Error ? err.message : String(err));
            });
          }, undefined, busy || retryOff);
          if (retryOff) rBtn.title = UNAVAILABLE_OFFLINE;
          acts.appendChild(rBtn);
          acts.appendChild(mkBtn('Discard', 'sync-discard', 'ghost', () => {
            st.dismissOp(id);
          }, 'danger', busy));
        } else if (entry.status === 'failed') {
          if (spec) {
            const editOff = (sync.phase !== 'live' || sync.authRequired === true) && entry.door === 'one-way';
            const erBtn = mkBtn('Edit & retry', 'sync-edit-retry', 'outline', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy || editOff);
            if (editOff) erBtn.title = UNAVAILABLE_OFFLINE;
            acts.appendChild(erBtn);
          }
          if (canRestore) {
            acts.appendChild(mkBtn('Restore to draft', 'sync-restore-draft', 'ghost', () => {
              busyIds.add(id);
              render();
              void Promise.resolve(opts.onRestoreDraft!(entry)).then((ok) => {
                if (ok) {
                  st.dismissOp(id);
                  setNotice('Draft restored.');
                } else {
                  setNotice('Could not restore draft; item kept.');
                }
              }).finally(() => {
                busyIds.delete(id);
                if (!opts.signal.aborted) render();
              });
            }, undefined, busy));
          }
          acts.appendChild(mkBtn('Discard', 'sync-discard', 'ghost', () => {
            st.dismissOp(id);
          }, 'danger', busy));
        }
        if (acts.childNodes.length > 0) card.appendChild(acts);
      }
      items.push(card);
    }
    const activeTa = prevEditCard && typeof HTMLTextAreaElement !== 'undefined'
      && doc.activeElement instanceof HTMLTextAreaElement && prevEditCard.contains(doc.activeElement)
      ? doc.activeElement
      : null;
    if (items.length === listEl.children.length && items.every((el, i) => listEl.children[i] === el)) return;
    listEl.replaceChildren(...items);
    if (activeTa?.isConnected && doc.activeElement !== activeTa) activeTa.focus({ preventScroll: true });
  };

  let lastOutbox: readonly OutboxEntry[] | null = null;
  let lastSyncKey = '';
  const stop = effect(() => {
    const s = st.sync.value;
    const ob = st.outbox.value;
    const sk = `${s.phase}|${s.authRequired ? 1 : 0}|${s.lastSyncedAt ?? ''}|${s.storageDegraded ? 1 : 0}|${s.visiblePendingCount ?? s.pendingCount}|${s.visibleQueuedCount ?? 0}|${s.conflictCount}|${s.unknownCount}|${s.failedCount ?? 0}`;
    if (ob === lastOutbox && sk === lastSyncKey) return;
    lastOutbox = ob;
    lastSyncKey = sk;
    untrack(render);
  });
  opts.signal.addEventListener('abort', stop, { once: true });
}

export function selectTopStatusSlots(all: readonly ChromeSlotContribution[]): readonly ChromeSlotContribution[] {
  return [...all]
    .filter((s) => s.region === 'top-status')
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id))
    .slice(0, MAX_TOP_STATUS_SLOTS);
}

export function attachBarRoving(
  container: HTMLElement,
  getButtons: () => readonly HTMLButtonElement[],
  signal: AbortSignal,
): (preferred?: HTMLButtonElement) => void {
  const syncTabStops = (preferred?: HTMLButtonElement): void => {
    const buttons = getButtons();
    const enabled = buttons.filter((b) => !b.disabled && !b.hidden && !b.inert);
    const active = preferred && enabled.includes(preferred)
      ? preferred
      : enabled.find((b) => b.getAttribute('tabindex') === '0')
        ?? enabled.find((b) => b.getAttribute('tabindex') === null && b.tabIndex === 0)
        ?? enabled[0]
        ?? null;
    for (const btn of buttons) {
      const next = btn === active ? 0 : -1;
      const nextAttr = next === 0 ? '0' : '-1';
      if (btn.getAttribute('tabindex') !== nextAttr) btn.tabIndex = next;
    }
  };

  container.addEventListener('focusin', (ev) => {
    const btn = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (btn && getButtons().includes(btn) && !btn.disabled) syncTabStops(btn);
  }, { signal });

  container.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
    const vertical = container.dataset['orientation'] === 'vertical';
    const isPrev = vertical ? ev.key === 'ArrowUp' : ev.key === 'ArrowLeft';
    const isNext = vertical ? ev.key === 'ArrowDown' : ev.key === 'ArrowRight';
    if (!isPrev && !isNext && ev.key !== 'Home' && ev.key !== 'End') return;
    const cur = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (!cur || !getButtons().includes(cur)) return;
    const enabled = getButtons().filter((b) => !b.disabled && !b.hidden && !b.inert);
    if (enabled.length < 2) return;
    const idx = enabled.indexOf(cur);
    if (idx < 0) return;
    const rtl = !vertical && (container.ownerDocument.documentElement.dir === 'rtl' ||
      getComputedStyle(container).direction === 'rtl');
    let nextIdx = idx;
    if (ev.key === 'Home') nextIdx = 0;
    else if (ev.key === 'End') nextIdx = enabled.length - 1;
    else {
      const step = isNext !== rtl ? 1 : -1;
      nextIdx = (idx + step + enabled.length) % enabled.length;
    }
    const target = enabled[nextIdx];
    if (target && target !== cur) {
      ev.preventDefault();
      syncTabStops(target);
      target.focus();
    }
  }, { signal });

  return (preferred?: HTMLButtonElement) => syncTabStops(preferred);
}

export interface SlotAuxPopoverHandle {
  isOpen(): boolean;
  close(restoreFocus?: boolean): void;
  setPlacement(placement: Placement): void;
  dispose(): void;
}

const AUX_FOCUS_SEL =
  'imp-row:not([disabled]),a[href],button:not([disabled]),imp-button:not([disabled]),[tabindex]:not([tabindex="-1"])';

/** Immediately hides an `<imp-tooltip>` and clears any open popover state. */
export function dismissTooltipNow(tip: Element): void {
  const pop = tip as Element & { hide?: () => void; hidePopover?: () => void; matches?: (sel: string) => boolean };
  if (typeof pop.hide === 'function') pop.hide();
  if (tip.getAttribute('open') !== null) tip.removeAttribute('open');
  if (typeof pop.hidePopover === 'function' && typeof pop.matches === 'function') {
    try {
      if (pop.matches(':popover-open')) pop.hidePopover();
    } catch {
      /* ignore detached/non-popover element */
    }
  }
}

/** Toggles an `<imp-tooltip>`'s `disabled` attribute, dismissing it immediately when suppressed. */
export function setTooltipSuppressed(tip: Element, suppressed: boolean): void {
  if (suppressed) {
    if (tip.getAttribute('disabled') === null) tip.setAttribute('disabled', '');
    dismissTooltipNow(tip);
  } else if (tip.getAttribute('disabled') !== null) {
    tip.removeAttribute('disabled');
  }
}

/** Keeps at most one non-nested `<imp-popover>` open inside a chrome bar or nav rail. */
export function attachExclusivePopovers(container: HTMLElement, signal: AbortSignal): void {
  container.addEventListener('imp-open-change', (ev) => {
    const target = ev.target as Element | null;
    const detail = (ev as CustomEvent<{ open?: boolean }>).detail;
    if (!target || target.tagName !== 'IMP-POPOVER' || !detail?.open) return;
    for (const other of container.querySelectorAll('imp-popover[open], imp-tooltip[open]')) {
      if (other === target || other.contains(target) || target.contains(other)) continue;
      const p = other as ImpPopover;
      if (typeof p.hide === 'function') p.hide();
      else p.open = false;
    }
  }, { signal });
}

/** Wires a chrome/nav slot's `renderPopover` onto a lazy `[data-imp-aux="hover"]` `<imp-popover>`. */
export function attachSlotAuxPopover(opts: {
  readonly container: HTMLElement;
  readonly button: HTMLButtonElement;
  readonly label: string;
  readonly render: NonNullable<ChromeSlotContribution['renderPopover']>;
  readonly getPlacement: () => Placement;
  readonly signal: AbortSignal;
  readonly onOpenChange?: (open: boolean) => void;
}): SlotAuxPopoverHandle {
  const { container, button, label, render, getPlacement, signal, onOpenChange } = opts;
  const doc = button.ownerDocument;
  let pop: ImpPopover | null = null;
  let popAc: AbortController | null = null;
  let firstHoverT: ReturnType<typeof setTimeout> | undefined;
  const clearFirst = (): void => {
    if (firstHoverT !== undefined) {
      clearTimeout(firstHoverT);
      firstHoverT = undefined;
    }
  };
  const close = (restoreFocus = false): void => {
    clearFirst();
    const wasOpen = Boolean(pop?.open);
    if (pop) {
      if (typeof pop.hide === 'function') pop.hide();
      else pop.open = false;
    }
    popAc?.abort();
    popAc = null;
    button.setAttribute('aria-expanded', 'false');
    if (restoreFocus && wasOpen) button.focus({ preventScroll: true });
  };
  const ensurePop = (): ImpPopover => {
    if (pop) return pop;
    const p = doc.createElement('imp-popover') as ImpPopover;
    p.dataset['impAux'] = 'hover';
    if (button.dataset['slotId']) p.dataset['auxFor'] = button.dataset['slotId'];
    p.dataset['hoverDelay'] = String(WHICH_KEY_DELAY_MS);
    p.trigger = 'hover';
    p.placement = getPlacement();
    p.setAttribute('role', 'dialog');
    p.setAttribute('aria-label', `${label} summary`);
    p.anchor = button;
    p.addEventListener('imp-open-change', (ev) => {
      if (ev.target !== p) return;
      if (p.open) {
        if (button.disabled) {
          close(false);
          return;
        }
        p.placement = getPlacement();
        popAc?.abort();
        popAc = new AbortController();
        const body = doc.createElement('div');
        render(body, { close: () => close(true), signal: popAc.signal });
        if (body.querySelector(':scope > [data-aux], :scope > [data-imp-aux]')) {
          body.dataset['impAux'] = '';
        } else {
          body.dataset['aux'] = 'body';
        }
        p.replaceChildren(body);
        button.setAttribute('aria-expanded', 'true');
        onOpenChange?.(true);
        p.updatePosition?.();
      } else {
        popAc?.abort();
        popAc = null;
        button.setAttribute('aria-expanded', 'false');
        onOpenChange?.(false);
      }
    }, { signal });
    p.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape' && !ev.defaultPrevented) {
        ev.preventDefault();
        ev.stopPropagation();
        close(true);
      }
    }, { signal });
    container.append(p);
    pop = p;
    return p;
  };

  button.setAttribute('aria-haspopup', 'dialog');
  button.setAttribute('aria-expanded', 'false');
  button.addEventListener('pointerenter', (ev) => {
    const d = container.querySelector('imp-popover[open]') ? 140 : WHICH_KEY_DELAY_MS;
    if (pop) { pop.disabled = button.disabled; pop.dataset['hoverDelay'] = String(d); return; }
    if (button.disabled || ev.pointerType === 'touch' || isCoarseOnlyTouch(doc)) return;
    clearFirst();
    const p = ensurePop();
    firstHoverT = setTimeout(() => {
      firstHoverT = undefined;
      if (!signal.aborted && !button.disabled && !isElementInert(button) && !isCoarseOnlyTouch(doc)) p.show(button);
    }, d);
  }, { signal });
  button.addEventListener('pointerleave', clearFirst, { signal });
  button.addEventListener('pointerdown', clearFirst, { passive: true, signal });
  button.addEventListener('keydown', (ev) => {
    if (!button.disabled && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey && ev.key === resolveAuxOpenKey(button)) {
      ev.preventDefault();
      ev.stopPropagation();
      clearFirst();
      const p = ensurePop();
      p.disabled = false;
      p.placement = getPlacement();
      p.show(button);
      const ff = (): boolean => { const el = p.querySelector<HTMLElement>(AUX_FOCUS_SEL); el?.focus({ preventScroll: true }); return Boolean(el); };
      if (!ff() && popAc) p.addEventListener('imp-aux-ready', () => { if (p.open && doc.activeElement === button) ff(); }, { once: true, signal: popAc.signal });
    } else if (ev.key === 'Escape' && pop?.open) {
      ev.preventDefault();
      ev.stopPropagation();
      close(true);
    }
  }, { signal });
  signal.addEventListener('abort', clearFirst, { once: true });

  return {
    isOpen: () => Boolean(pop?.open),
    close,
    setPlacement: (placement) => { if (pop) pop.setAttribute('placement', placement); },
    dispose: () => {
      close(false);
      pop?.remove();
      pop = null;
    },
  };
}

const syncAttr = (el: HTMLElement, name: string, value: string | undefined): void => {
  if (value !== undefined && value !== '') {
    if (el.getAttribute(name) !== value) el.setAttribute(name, value);
  } else if (el.hasAttribute(name)) {
    el.removeAttribute(name);
  }
};

const mkTbEl = <K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls: string,
  part?: string,
): HTMLElementTagNameMap[K] => {
  const el = doc.createElement(tag);
  if (tag === 'button') (el as HTMLButtonElement).type = 'button';
  el.className = cls;
  if (part) el.dataset['part'] = part;
  return el;
};

/** Single active-filter scope entry reconciled by {@link createActiveFilterBar}. */
export interface ActiveFilterItem {
  readonly id: string;
  readonly scopeLabel: string;
  readonly display: string;
  readonly summary: string;
  readonly count: number;
  readonly mergeIds?: readonly string[];
  readonly expanded?: boolean;
  readonly controls?: string;
}

/** Shared `0px`-when-inactive `[data-part="active-filters"]` strip & pressed `[data-filter-key]` badge merger. */
export interface ActiveFilterBar {
  sync(items: readonly ActiveFilterItem[]): boolean;
  reset(): void;
  getEdit(id: string): HTMLButtonElement | undefined;
}

/** Creates a lazy `[data-part="active-filters"]` strip mounted inside `host` before `before`. */
export function createActiveFilterBar(
  host: HTMLElement,
  before: Element | null | undefined,
  onEdit: (id: string, edit: HTMLButtonElement) => void,
  onClear: (id: string, ev: MouseEvent) => void,
  sig: AbortSignal,
): ActiveFilterBar {
  const doc = host.ownerDocument;
  let strip: HTMLDivElement | null = null;
  const pills = new Map<string, { w: HTMLSpanElement; e: HTMLButtonElement; l: HTMLSpanElement; c: HTMLButtonElement }>();
  const ic = (n: string): ImpIcon => Object.assign(doc.createElement('imp-icon') as ImpIcon, { name: n, size: 'sm' as const });
  const sync = (items: readonly ActiveFilterItem[]): boolean => {
    const all = typeof host.querySelectorAll === 'function'
      ? Array.from(host.querySelectorAll<HTMLElement>('[data-filter-key]'))
      : [];
    const pressed = new Map<string, HTMLElement>();
    for (const b of all) {
      const k = b.getAttribute('data-filter-key');
      if (k && !b.hidden && b.hasAttribute('aria-pressed') && !b.closest?.('[hidden]')) pressed.set(k, b);
    }
    const merged = new Set<HTMLElement>();
    const keep = new Set<string>();
    const ordered: HTMLSpanElement[] = [];
    for (const it of items) {
      const m = it.mergeIds;
      if (m?.length && m.every((k) => pressed.has(k))) {
        for (const k of m) merged.add(pressed.get(k)!);
        continue;
      }
      const id = it.id;
      keep.add(id);
      let p = pills.get(id);
      if (!p) {
        defineIcon();
        const w = mkTbEl(doc, 'span', 'imp-wb-active-filter', 'active-filter');
        w.dataset['scopeId'] = id;
        const mkB = (act: 'edit' | 'clear', fn: (b: HTMLButtonElement, ev: MouseEvent) => void): HTMLButtonElement => {
          const b = mkTbEl(doc, 'button', `imp-wb-active-filter-${act}`);
          b.dataset['action'] = `${act}-active-filter`;
          b.dataset['scopeId'] = id;
          b.addEventListener('click', (ev) => { ev.preventDefault(); ev.stopPropagation(); fn(b, ev); }, { signal: sig });
          return b;
        };
        const e = mkB('edit', (b) => onEdit(id, b));
        e.setAttribute('aria-haspopup', 'listbox');
        const l = mkTbEl(doc, 'span', 'imp-wb-active-filter-label');
        e.append(ic('filter'), l);
        const c = mkB('clear', (_b, ev) => onClear(id, ev));
        c.appendChild(ic('x'));
        w.append(e, c);
        pills.set(id, (p = { w, e, l, c }));
      }
      if (p.l.textContent !== it.display) p.l.textContent = it.display;
      syncAttr(p.e, 'data-count', it.count > 1 ? String(it.count) : undefined);
      const ea = `Edit ${it.scopeLabel} filter: ${it.summary}`;
      syncAttr(p.e, 'aria-label', ea);
      if (p.e.title !== ea) p.e.title = ea;
      const ca = `Clear ${it.scopeLabel} filter`;
      syncAttr(p.c, 'aria-label', ca);
      if (p.c.title !== ca) p.c.title = ca;
      const exp = Boolean(it.expanded);
      p.e.setAttribute('aria-expanded', String(exp));
      syncAttr(p.e, 'aria-controls', exp ? it.controls : undefined);
      ordered.push(p.w);
    }
    for (const b of all) syncAttr(b, 'data-filter-merged', merged.has(b) ? 'true' : undefined);
    for (const [id, p] of pills) if (!keep.has(id)) { p.w.remove(); pills.delete(id); }
    const vis = ordered.length > 0;
    if (vis) {
      if (!strip) {
        strip = mkTbEl(doc, 'div', 'imp-wb-active-filters', 'active-filters');
        strip.setAttribute('role', 'group');
        strip.setAttribute('aria-label', 'Active filters');
        if (before?.parentNode === host) host.insertBefore(strip, before);
        else host.appendChild(strip);
      }
      strip.hidden = false;
      if (ordered.length !== strip.children.length || ordered.some((el, i) => strip!.children[i] !== el)) {
        strip.replaceChildren(...ordered);
      }
      host.dataset['hasFilters'] = 'true';
    } else {
      if (strip) strip.hidden = true;
      delete host.dataset['hasFilters'];
    }
    return vis;
  };
  return {
    sync,
    reset: () => { sync([]); strip?.remove(); strip = null; },
    getEdit: (id) => pills.get(id)?.e,
  };
}

export function mountWorkbenchTopbar(root: HTMLElement, opts: WorkbenchTopbarOptions): MountedWorkbenchTopbar {
  defineIcon();

  const doc = root.ownerDocument;
  const bar = doc.createElement('div');
  bar.className = 'imp-wb-topbar';
  bar.dataset['widget'] = 'workbench.topbar';

  const backBtn = doc.createElement('button');
  backBtn.type = 'button';
  backBtn.id = BACK_BUTTON_ID;
  backBtn.className = 'imp-wb-icon-btn imp-wb-back-btn';
  backBtn.dataset['part'] = 'nav-back';
  backBtn.dataset['action'] = 'nav-back';
  backBtn.dataset['icon'] = 'arrow-left';
  backBtn.dataset['active'] = 'false';
  backBtn.setAttribute('aria-label', 'Back');

  const backIcon = doc.createElement('imp-icon') as ImpIcon;
  backIcon.name = 'arrow-left';
  backIcon.size = 'md';
  backIcon.setAttribute('aria-hidden', 'true');
  backBtn.append(backIcon);

  const backTip = doc.createElement('imp-tooltip') as ImpTooltip;
  backTip.setAttribute('anchor', BACK_BUTTON_ID);
  backTip.setAttribute('placement', 'bottom-start');
  backTip.setAttribute('text', 'Back');

  backBtn.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (backBtn.disabled || backBtn.hidden) return;
    dismissTooltipNow(backTip);
    const source: 'pointer' | 'keyboard' = ev.detail === 0 ? 'keyboard' : 'pointer';
    void opts.dispatcher.dispatch('workbench.nav.back', undefined, { source, target: backBtn });
  }, { signal: opts.signal });

  const titleEl = doc.createElement('nav');
  titleEl.className = 'imp-wb-topbar-title';
  titleEl.dataset['part'] = 'context-title';
  titleEl.setAttribute('aria-label', 'Breadcrumb');

  const crumbListEl = doc.createElement('ol');
  crumbListEl.className = 'imp-wb-breadcrumb-list';
  titleEl.appendChild(crumbListEl);

  const rightEl = doc.createElement('div');
  rightEl.className = 'imp-wb-topbar-right';

  const reloadBtn = doc.createElement('button');
  reloadBtn.type = 'button';
  reloadBtn.className = 'imp-wb-icon-btn imp-wb-reload-btn';
  reloadBtn.dataset['action'] = 'reload-ui';
  reloadBtn.setAttribute('aria-label', 'Refresh');
  reloadBtn.title = 'Refresh';

  const reloadIcon = doc.createElement('imp-icon') as ImpIcon;
  reloadIcon.name = 'refresh-cw';
  reloadIcon.size = 'md';
  reloadIcon.setAttribute('aria-hidden', 'true');

  const reloadPip = doc.createElement('span');
  reloadPip.className = 'imp-wb-slot-pip';
  reloadPip.dataset['part'] = 'update-indicator';
  reloadPip.setAttribute('aria-hidden', 'true');
  reloadPip.hidden = true;

  reloadBtn.append(reloadIcon, reloadPip);
  reloadBtn.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (reloadBtn.disabled || reloadBtn.hidden) return;
    if ((opts.updateCount?.peek() ?? 0) > 0 && opts.onOpenUpdates) {
      opts.onOpenUpdates();
      return;
    }
    reloadBtn.disabled = true;
    reloadBtn.setAttribute('aria-busy', 'true');
    reloadBtn.dataset['loading'] = 'true';
    if (opts.onReload) {
      const res = opts.onReload();
      if (res && typeof res.then === 'function') {
        const reset = (): void => {
          if (!opts.signal.aborted) {
            reloadBtn.disabled = false;
            reloadBtn.removeAttribute('aria-busy');
            delete reloadBtn.dataset['loading'];
          }
        };
        void res.then((reloaded) => {
          if (reloaded === false) reset();
        }, reset);
      }
    } else {
      const source = ev.detail === 0 ? 'keyboard' : 'pointer';
      void opts.dispatcher.dispatch('workbench.reload', undefined, { source, target: reloadBtn });
    }
  }, { signal: opts.signal });

  let switcherBtn: HTMLButtonElement | null = null;
  if (opts.onOpenSwitcher) {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-icon-btn imp-wb-switcher-btn';
    btn.dataset['action'] = 'open-instance-switcher';
    btn.setAttribute('aria-label', 'Switch server');
    btn.title = 'Switch server';
    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = 'chevrons-up-down';
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');
    btn.append(icon);
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      opts.onOpenSwitcher?.();
    }, { signal: opts.signal });
    switcherBtn = btn;
  }

  const actionsEl = doc.createElement('div');
  actionsEl.className = 'imp-wb-topbar-actions';
  actionsEl.dataset['part'] = 'view-actions';
  actionsEl.setAttribute('role', 'toolbar');
  actionsEl.setAttribute('aria-label', 'Page actions');

  const createSlotEl = doc.createElement('div');
  createSlotEl.className = 'imp-wb-topbar-actions';
  createSlotEl.dataset['part'] = 'view-actions-create';
  createSlotEl.setAttribute('role', 'toolbar');
  createSlotEl.setAttribute('aria-label', 'Create actions');

  const tabsEl = doc.createElement('div');
  tabsEl.className = 'imp-wb-topbar-tabs';
  tabsEl.dataset['part'] = 'view-tabs';
  tabsEl.setAttribute('role', 'tablist');

  const statusEl = doc.createElement('div');
  statusEl.className = 'imp-wb-topbar-status';
  statusEl.dataset['part'] = 'top-status';
  statusEl.setAttribute('role', 'toolbar');
  statusEl.setAttribute('aria-label', 'Status');

  let feedbackBtn: HTMLButtonElement | null = null;
  let feedbackPip: HTMLSpanElement | null = null;
  let feedbackMounted = false;
  let feedbackPending = false;
  const fbOpts = opts.feedback;

  const syncFeedbackBusy = (): void => {
    if (!feedbackBtn || !fbOpts) return;
    const busy = feedbackPending || Boolean(fbOpts.opening?.peek());
    if (busy) feedbackBtn.setAttribute('aria-busy', 'true');
    else feedbackBtn.removeAttribute('aria-busy');
  };

  const ensureFeedbackButton = (): HTMLButtonElement => {
    if (feedbackBtn) return feedbackBtn;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = FEEDBACK_BUTTON_ID;
    btn.className = 'imp-wb-icon-btn imp-wb-feedback-btn';
    btn.dataset['action'] = 'open-feedback';
    btn.dataset['part'] = 'feedback-trigger';
    btn.setAttribute('data-imp-preserve-overlays', '');
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    btn.setAttribute('aria-label', 'Send feedback');
    btn.title = 'Send feedback';

    const icon = makeFeedbackBugIcon(doc);
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    const isFeedbackActive = (): boolean =>
      Boolean(fbOpts && feedbackMounted && !btn.disabled && !btn.hidden && fbOpts.enabled.peek() && !fbOpts.open.peek());

    const activateFeedback = (source: 'pointer' | 'keyboard'): void | PromiseLike<unknown> => {
      if (!fbOpts || !isFeedbackActive() || fbOpts.opening?.peek() || feedbackPending) return;
      const pending = fbOpts.onOpen
        ? fbOpts.onOpen(btn, source)
        : opts.dispatcher.dispatch('workbench.feedback.open', undefined, { source, target: btn });
      if (pending && typeof (pending as PromiseLike<unknown>).then === 'function') {
        feedbackPending = true;
        syncFeedbackBusy();
        const clearPending = (): void => {
          feedbackPending = false;
          syncFeedbackBusy();
        };
        void Promise.resolve(pending).then(clearPending, clearPending);
        return pending;
      }
      return undefined;
    };

    btn.append(icon, pip);
    attachFeedbackTriggerGuard({
      button: btn,
      isActive: isFeedbackActive,
      onActivate: activateFeedback,
      ...(fbOpts?.onPointerDown ? { onPointerDown: fbOpts.onPointerDown } : {}),
      signal: opts.signal,
    });
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      const source: 'pointer' | 'keyboard' = ev.detail === 0 ? 'keyboard' : 'pointer';
      void activateFeedback(source);
    }, { signal: opts.signal });

    feedbackBtn = btn;
    feedbackPip = pip;
    return btn;
  };

  if (switcherBtn) rightEl.append(statusEl, switcherBtn, reloadBtn);
  else rightEl.append(statusEl, reloadBtn);
  bar.append(backBtn, titleEl, rightEl, backTip);
  root.replaceChildren(bar);

  const beforeFilters = (): HTMLElement =>
    Array.from(bar.children).find((c) => (c as HTMLElement).dataset?.['part'] === 'active-filters') as HTMLElement | undefined ?? rightEl;
  const filterBadgeSig = signal('');
  let badgeGen = 0;
  let crumbFilterKeys = '';

  const findBackFocusFallback = (): HTMLButtonElement | null => {
    const fs = beforeFilters();
    for (const group of [titleEl, createSlotEl, tabsEl, ...(fs === rightEl ? [] : [fs]), rightEl]) {
      if (group.parentNode !== bar || typeof group.querySelectorAll !== 'function') continue;
      for (const btn of group.querySelectorAll<HTMLButtonElement>('button')) {
        if (btn === backBtn || btn.disabled || btn.hidden || btn.inert) continue;
        if (typeof btn.tabIndex === 'number' && btn.tabIndex < 0) continue;
        if (isElementInert(btn) || !isElementVisible(btn)) continue;
        return btn;
      }
    }
    return null;
  };

  let backFocusRescueSeq = 0;
  const stopBack = effect(() => {
    const canBack = Boolean(opts.canGoBack?.value);
    const hadFocus = !canBack && doc.activeElement === backBtn;
    if (hadFocus && typeof backBtn.blur === 'function') backBtn.blur();
    // Back stays mounted in the exact same inline-start slot when disabled (0px breadcrumb shift).
    backBtn.disabled = !canBack;
    backBtn.setAttribute('aria-disabled', canBack ? 'false' : 'true');
    setTooltipSuppressed(backTip, !canBack);
    const seq = ++backFocusRescueSeq;
    if (!hadFocus) return;
    // Defer two microtasks so goBack()'s 1-microtask origin focus restore runs first when present.
    queueMicrotask(() => {
      queueMicrotask(() => {
        if (opts.signal.aborted || seq !== backFocusRescueSeq || !backBtn.disabled) return;
        const ae = doc.activeElement;
        if (ae && ae !== backBtn && ae !== doc.body && ae !== doc.documentElement) return;
        const fallback = findBackFocusFallback();
        if (fallback && typeof fallback.focus === 'function') fallback.focus({ preventScroll: true });
      });
    });
  });

  interface MountedTopSlotEntry {
    readonly id: string;
    readonly getButton: () => HTMLButtonElement | null;
    readonly dispose: () => void;
  }

  let mounted: MountedTopSlotEntry[] = [];
  const syncRoving = attachBarRoving(
    statusEl,
    () => mounted.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    opts.signal,
  );
  attachExclusivePopovers(statusEl, opts.signal);

  const clearMounted = (): void => {
    for (const m of mounted) m.dispose();
    mounted = [];
    statusEl.replaceChildren();
  };

  const buildSlot = (slot: ChromeSlotContribution): MountedTopSlotEntry => {
    const slotAc = new AbortController();
    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      statusEl.append(host);
      let cleanup: (() => void) | null = null;
      const ret = slot.mountWidget(host, slotAc.signal);
      if (typeof ret === 'function') cleanup = ret;
      const resolvePrimaryBtn = (): HTMLButtonElement | null => {
        const btn = host.querySelector('button');
        if (btn instanceof HTMLButtonElement) {
          btn.dataset['slotId'] = slot.id;
          btn.dataset['plugin'] = slot.plugin;
          return btn;
        }
        return null;
      };
      const stopActive = effect(() => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const btn = resolvePrimaryBtn();
        if (btn) {
          btn.dataset['active'] = isActive ? 'true' : 'false';
          if (isActive) btn.setAttribute('aria-current', 'page');
          else btn.removeAttribute('aria-current');
        }
        host.dataset['active'] = isActive ? 'true' : 'false';
        syncRoving();
      });
      return {
        id: slot.id,
        getButton: resolvePrimaryBtn,
        dispose() {
          stopActive();
          slotAc.abort();
          try { cleanup?.(); } catch { /* ignore teardown error */ }
          host.remove();
        },
      };
    }

    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = `imp-wb-top-${slot.id.replace(/[^a-z0-9_-]/gi, '-')}`;
    btn.className = 'imp-wb-icon-btn';
    btn.dataset['slotId'] = slot.id;
    btn.dataset['plugin'] = slot.plugin;
    btn.setAttribute('aria-label', slot.ariaLabel);

    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = slot.icon;
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    btn.append(icon, pip);

    const tip = doc.createElement('imp-tooltip') as ImpTooltip;
    tip.setAttribute('anchor', btn.id);
    tip.setAttribute('placement', 'bottom-end');
    tip.setAttribute('text', slot.ariaLabel);

    const auxPop = slot.renderPopover
      ? attachSlotAuxPopover({
          container: statusEl,
          button: btn,
          label: slot.ariaLabel,
          render: slot.renderPopover,
          getPlacement: () => 'bottom-end',
          signal: slotAc.signal,
          onOpenChange: (open) => { tip.disabled = open || btn.disabled; },
        })
      : null;

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      tip.removeAttribute('open');
      auxPop?.close(false);
      if (slot.action.kind === 'view') {
        opts.navigateView(slot.action.viewId);
      } else {
        void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: btn });
      }
    }, { signal: slotAc.signal });

    const vis: ChromeSlotVisual = { sprite: null, gauge: null };
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      btn.disabled = isDisabled;
      if (isDisabled) auxPop?.close(false);
      btn.dataset['active'] = isActive ? 'true' : 'false';
      if (isActive) btn.setAttribute('aria-current', 'page');
      else btn.removeAttribute('aria-current');

      const label = (ind?.ariaLabel || slot.ariaLabel).trim() || slot.id;
      const tipText = (ind?.tooltip || label).trim();
      btn.setAttribute('aria-label', label);
      tip.setAttribute('text', tipText);

      syncChromeSlotIcon(doc, btn, pip, vis, ind, icon, btn);

      if (ind?.glyph) {
        pip.hidden = false;
        pip.dataset['glyph'] = ind.glyph;
        pip.dataset['tone'] = ind.tone;
      } else {
        pip.hidden = true;
        delete pip.dataset['glyph'];
        delete pip.dataset['tone'];
      }
      syncRoving();
    });

    statusEl.append(btn, tip);
    return {
      id: slot.id,
      getButton: () => btn,
      dispose() {
        stopSlot();
        auxPop?.dispose();
        slotAc.abort();
        tip.remove();
        btn.remove();
      },
    };
  };

  let lastCrumbSig = '';
  let crumbActions: Array<(() => void) | undefined> = [];
  const rootActionBtnId = `imp-wb-view-action-${++topbarActionSeq}`;
  let rootActionLi: HTMLLIElement | null = null;
  let rootActionBtn: HTMLButtonElement | null = null;
  let rootActionLabel: HTMLSpanElement | null = null;
  let rootActionDot: HTMLSpanElement | null = null;
  let rootActionSep: HTMLSpanElement | null = null;
  let currentRootAction: BreadcrumbAction | null = null;
  let currentLeafAction: BreadcrumbAction | null = null;
  let lastTriggerCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
  let lastTriggerEl: HTMLButtonElement | null = null;

  const notifyRootTrigger = (
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = lastTriggerCb;
    const prevEl = lastTriggerEl;
    if (prevCb === cb && prevEl === el) return;
    lastTriggerCb = cb;
    lastTriggerEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const ensureRootActionNodes = (): void => {
    if (rootActionLi && rootActionBtn && rootActionLabel && rootActionDot && rootActionSep) return;
    const li = doc.createElement('li');
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = rootActionBtnId;
    btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-trigger';
    btn.dataset['crumbIndex'] = '0';
    btn.dataset['viewAction'] = 'true';

    const lbl = doc.createElement('span');
    lbl.className = 'imp-wb-breadcrumb-label';

    const dot = doc.createElement('span');
    dot.className = 'imp-wb-breadcrumb-dot';
    dot.dataset['part'] = 'breadcrumb-indicator';
    dot.setAttribute('aria-hidden', 'true');
    dot.hidden = true;

    btn.append(lbl, dot);
    btn.addEventListener(
      'click',
      (ev) => {
        ev.preventDefault();
        currentRootAction?.onActivate(btn);
      },
      { signal: opts.signal },
    );

    const sep = doc.createElement('span');
    sep.className = 'imp-wb-breadcrumb-sep';
    sep.setAttribute('aria-hidden', 'true');
    sep.textContent = '›';

    li.appendChild(btn);
    rootActionLi = li;
    rootActionBtn = btn;
    rootActionLabel = lbl;
    rootActionDot = dot;
    rootActionSep = sep;
  };

  const buildCrumbNodes = (list: readonly BreadcrumbSegment[], startIdx: number): HTMLLIElement[] => {
    const nodes: HTMLLIElement[] = [];
    for (let i = startIdx; i < list.length; i++) {
      const seg = list[i]!;
      const isLast = i === list.length - 1;
      const li = doc.createElement('li');
      li.className = isLast
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : i === 0
          ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root'
          : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-mid';

      const tooltip = (seg.title || seg.label).trim();
      if (!isLast && seg.onActivate) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-breadcrumb-link';
        btn.dataset['part'] = i === 0 ? 'breadcrumb-parent' : 'breadcrumb-ancestor';
        btn.dataset['crumbIndex'] = String(i);
        btn.textContent = seg.label;
        btn.title = `Back to ${tooltip}`;
        const idx = i;
        btn.addEventListener(
          'click',
          (ev) => {
            ev.preventDefault();
            crumbActions[idx]?.();
          },
          { signal: opts.signal },
        );
        li.appendChild(btn);
      } else if (isLast) {
        const leafAct = seg.action;
        const cur = doc.createElement(leafAct ? 'button' : 'span');
        if (leafAct) {
          const btn = cur as HTMLButtonElement;
          btn.type = 'button';
          btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-current imp-wb-breadcrumb-toggle';
          btn.dataset['crumbIndex'] = String(i);
          btn.addEventListener(
            'click',
            (ev) => {
              ev.preventDefault();
              currentLeafAction?.onActivate(btn);
            },
            { signal: opts.signal },
          );
        } else {
          cur.className = 'imp-wb-breadcrumb-current';
        }
        cur.dataset['part'] = 'breadcrumb-current';
        cur.setAttribute('aria-current', 'page');
        cur.textContent = seg.label;
        if (!leafAct && list.length > 1) cur.title = tooltip;
        li.appendChild(cur);
        if (seg.meta) {
          const metaEl = doc.createElement('span');
          metaEl.className = 'imp-wb-breadcrumb-meta';
          metaEl.dataset['part'] = 'breadcrumb-meta';
          metaEl.textContent = seg.meta;
          li.appendChild(metaEl);
        }
      } else {
        const span = doc.createElement('span');
        span.className = 'imp-wb-breadcrumb-text';
        span.textContent = seg.label;
        span.title = tooltip;
        li.appendChild(span);
      }

      if (!isLast) {
        const sep = doc.createElement('span');
        sep.className = 'imp-wb-breadcrumb-sep';
        sep.setAttribute('aria-hidden', 'true');
        sep.textContent = '›';
        li.appendChild(sep);
      }
      nodes.push(li);
    }
    return nodes;
  };

  const floorPos = (raw: number | undefined): number =>
    typeof raw === 'number' && Number.isFinite(raw) && raw >= 1 ? Math.floor(raw) : 0;

  const badgeActionByBtn = new WeakMap<HTMLButtonElement, BreadcrumbBadgeAction>();

  const focusCrumbFallback = (li: HTMLElement): void => {
    const fallback = li.children[0] as HTMLElement | undefined;
    if (fallback && fallback.tagName === 'BUTTON' && !fallback.hidden && typeof fallback.focus === 'function') {
      fallback.focus({ preventScroll: true });
    }
  };

  const setCrumbPillText = (pill: HTMLElement | undefined, text: string, iconName?: string): void => {
    syncIconCountBadge(pill, text, iconName && hasIcon(iconName) ? iconName : undefined, { doc, onCreateIcon: defineIcon });
  };

  const applyCrumbBadge = (
    li: HTMLElement,
    existing: HTMLElement | null,
    beforeEl: Element | null,
    part: string,
    className: string,
    tone: 'accent' | 'warn',
    variant: 'soft' | 'solid',
    text: string,
    aria: string,
    action?: BreadcrumbBadgeAction,
    iconName?: string,
  ): HTMLElement | null => {
    if (!text) {
      if (existing) {
        if (existing.tagName === 'BUTTON') {
          badgeActionByBtn.delete(existing as HTMLButtonElement);
          if (doc.activeElement === existing) focusCrumbFallback(li);
          setCrumbPillText(existing.children[0] as ImpBadge | undefined, '', iconName);
          for (const a of ['aria-pressed', 'data-focus-key', 'data-filter-key', 'data-filter-merged']) syncAttr(existing, a, undefined);
          if (existing.title) existing.title = '';
        } else {
          setCrumbPillText(existing, '', iconName);
        }
        if (!existing.hidden) existing.hidden = true;
        existing.removeAttribute('aria-label');
      }
      return existing;
    }
    const wantBtn = Boolean(action);
    const wantTag = wantBtn ? 'BUTTON' : 'IMP-BADGE';
    let host = existing;
    if (!host || host.tagName !== wantTag) {
      const prev = host;
      const wasFocused = Boolean(prev && doc.activeElement === prev);
      if (prev?.tagName === 'BUTTON') badgeActionByBtn.delete(prev as HTMLButtonElement);
      defineBadge();
      const pill = doc.createElement('imp-badge') as ImpBadge;
      pill.className = className;
      pill.tone = tone;
      pill.variant = variant;
      pill.size = 'sm';
      if (wantBtn) {
        pill.setAttribute('aria-hidden', 'true');
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-breadcrumb-badge-btn';
        btn.dataset['part'] = part;
        btn.dataset['tone'] = tone;
        btn.appendChild(pill);
        btn.addEventListener(
          'click',
          (ev) => {
            ev.preventDefault();
            badgeActionByBtn.get(btn)?.onActivate(btn);
          },
          { signal: opts.signal },
        );
        host = btn;
      } else {
        pill.dataset['part'] = part;
        host = pill;
      }
      const ref = prev ?? beforeEl;
      if (ref) li.insertBefore(host, ref);
      else li.appendChild(host);
      if (wasFocused) {
        if (wantBtn && typeof host.focus === 'function') host.focus({ preventScroll: true });
        else focusCrumbFallback(li);
      }
      prev?.remove();
      if (action?.filterKey) badgeGen++;
    }
    const pill = (wantBtn ? host.children[0] : host) as ImpBadge;
    if (pill.tone !== tone) pill.tone = tone;
    if (pill.variant !== variant) pill.variant = variant;
    setCrumbPillText(pill, text, iconName);
    const wantAria = action?.ariaLabel || aria;
    if (host.getAttribute('aria-label') !== wantAria) host.setAttribute('aria-label', wantAria);
    if (wantBtn && action) {
      badgeActionByBtn.set(host as HTMLButtonElement, action);
      syncAttr(host, 'aria-pressed', typeof action.pressed === 'boolean' ? String(action.pressed) : undefined);
      syncAttr(host, 'data-focus-key', action.focusKey);
      syncAttr(host, 'data-filter-key', action.filterKey);
      if (!action.filterKey) syncAttr(host, 'data-filter-merged', undefined);
      else crumbFilterKeys += `,${part}:${action.filterKey}:${action.pressed ? 1 : 0}`;
      const wantTitle = (action.title || wantAria).trim();
      if (host.title !== wantTitle) host.title = wantTitle;
    }
    if (host.hidden) {
      host.hidden = false;
      if (action?.filterKey) badgeGen++;
    }
    return host;
  };

  const syncCrumbBadge = (
    li: HTMLElement | null,
    rawCount: number | undefined,
    rawMentions?: number,
    badgeAction?: BreadcrumbBadgeAction,
    mentionBadgeAction?: BreadcrumbBadgeAction,
    rawWaiting?: number,
    waitingBadgeAction?: BreadcrumbBadgeAction,
    badgeIcon?: string,
  ): void => {
    if (!li) return;
    const total = floorPos(rawCount);
    const rawM = floorPos(rawMentions);
    const mentions = rawCount === undefined ? rawM : Math.min(rawM, total);
    const other = rawCount === undefined ? 0 : total - mentions;
    const waiting = floorPos(rawWaiting);
    let mentionBadge: HTMLElement | null = null;
    let badge: HTMLElement | null = null;
    let waitingBadge: HTMLElement | null = null;
    let beforeEl: Element | null = null;
    for (let i = 0; i < li.children.length; i++) {
      const ch = li.children[i] as HTMLElement;
      const part = ch.dataset?.['part'];
      if (part === 'breadcrumb-mention-badge') mentionBadge = ch;
      else if (part === 'breadcrumb-badge') badge = ch;
      else if (part === 'breadcrumb-waiting-badge') waitingBadge = ch;
      else if (!beforeEl && (part === 'breadcrumb-meta' || ch.className === 'imp-wb-breadcrumb-sep')) beforeEl = ch;
    }
    const { waiting: ws, mention: ms, unread: us } = ATTENTION_SIGILS;
    const wPressed = waitingBadgeAction?.pressed === true;
    const wText = waiting > 0 ? formatNavBadgeCount(waiting) : (wPressed ? '0' : '');
    const wAria = `${waiting} waiting on you`;
    applyCrumbBadge(
      li, waitingBadge, mentionBadge ?? badge ?? beforeEl,
      'breadcrumb-waiting-badge', 'imp-wb-breadcrumb-badge imp-wb-breadcrumb-waiting',
      ws.tone, wPressed ? 'solid' : ws.variant, wText, wAria, waitingBadgeAction, ws.icon,
    );
    const mPressed = mentionBadgeAction?.pressed === true;
    const mText = mentions > 0 ? formatNavBadgeCount(mentions) : (mPressed ? '0' : '');
    const mAria = `${mentions} unread ${mentions === 1 ? 'mention' : 'mentions'}`;
    applyCrumbBadge(
      li, mentionBadge, badge ?? beforeEl,
      'breadcrumb-mention-badge', 'imp-wb-breadcrumb-badge imp-wb-breadcrumb-mention',
      ms.tone, ms.variant, mText, mAria, mentionBadgeAction, ms.icon,
    );
    const uPressed = badgeAction?.pressed === true;
    const uText = other > 0 ? formatNavBadgeCount(other) : (uPressed ? '0' : '');
    const uAria = `${other}${mentions > 0 ? ' other' : ''} unread`;
    applyCrumbBadge(
      li, badge, beforeEl,
      'breadcrumb-badge', 'imp-wb-breadcrumb-badge',
      us.tone, uPressed ? 'solid' : us.variant, uText, uAria, badgeAction, badgeIcon,
    );
  };

  const crumbSig = (s: BreadcrumbSegment, isLast: boolean): string =>
    `${s.label}\0${s.title ?? ''}\0${s.meta ?? ''}\0${!isLast && s.onActivate ? 1 : 0}\0${isLast && s.action ? 1 : 0}`;

  const syncLeafAction = (li: HTMLElement | null, seg: BreadcrumbSegment): void => {
    const act = seg.action ?? null;
    currentLeafAction = act;
    const btn = (li?.children[0] as HTMLButtonElement | undefined) ?? null;
    if (!act || !btn || btn.tagName !== 'BUTTON') return;
    syncAttr(btn, 'aria-pressed', typeof act.pressed === 'boolean' ? String(act.pressed) : undefined);
    syncAttr(btn, 'aria-haspopup', act.hasPopup);
    syncAttr(btn, 'aria-expanded', typeof act.expanded === 'boolean' ? String(act.expanded) : undefined);
    syncAttr(btn, 'aria-controls', act.controls);
    syncAttr(btn, 'aria-label', act.ariaLabel);
    syncAttr(btn, 'data-focus-key', act.focusKey);
    const wantTitle = (act.title || seg.title || seg.label).trim();
    if (btn.title !== wantTitle) btn.title = wantTitle;
  };

  const syncLeafCrumb = (leafSeg: BreadcrumbSegment): void => {
    const leafLi = (crumbListEl.children[crumbListEl.children.length - 1] as HTMLElement | undefined) ?? null;
    syncLeafAction(leafLi, leafSeg);
    syncCrumbBadge(
      leafLi,
      leafSeg.badge,
      leafSeg.mentionBadge,
      leafSeg.badgeAction ?? leafSeg.action?.badgeAction,
      leafSeg.mentionBadgeAction ?? leafSeg.action?.mentionBadgeAction,
      leafSeg.waitingBadge,
      leafSeg.waitingBadgeAction ?? leafSeg.action?.waitingBadgeAction,
      leafSeg.badgeIcon ?? leafSeg.action?.badgeIcon,
    );
  };

  const renderBreadcrumbs = (rawSegments: readonly BreadcrumbSegment[], fallbackTitle: string): void => {
    const list: readonly BreadcrumbSegment[] =
      rawSegments.length > 0 ? rawSegments : [{ label: fallbackTitle }];
    crumbActions = list.map((s) => s.onActivate);
    const rootSeg = list[0]!;
    const rootAction = rootSeg.action ?? null;

    if (rootAction) {
      ensureRootActionNodes();
      const li = rootActionLi!;
      const btn = rootActionBtn!;
      const lbl = rootActionLabel!;
      const dot = rootActionDot!;
      const sep = rootActionSep!;
      currentRootAction = rootAction;

      // Update the root action button in place so live state/tail updates preserve DOM identity & focus.
      const isOnly = list.length === 1;
      const wantLiClass = isOnly
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root';
      if (li.className !== wantLiClass) li.className = wantLiClass;
      const wantPart = isOnly ? 'breadcrumb-current' : 'breadcrumb-parent';
      if (btn.dataset['part'] !== wantPart) btn.dataset['part'] = wantPart;
      syncAttr(btn, 'aria-current', isOnly ? 'page' : undefined);
      if (lbl.textContent !== rootSeg.label) lbl.textContent = rootSeg.label;
      syncAttr(btn, 'aria-haspopup', rootAction.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof rootAction.expanded === 'boolean' ? (rootAction.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', rootAction.controls);
      syncAttr(btn, 'aria-label', rootAction.ariaLabel);
      syncAttr(btn, 'data-focus-key', rootAction.focusKey);
      const wantTitle = (rootAction.title || rootSeg.title || rootSeg.label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const showInd = rootAction.indicator === true;
      const indCount = typeof rootAction.indicatorCount === 'number' && Number.isFinite(rootAction.indicatorCount)
        ? Math.max(0, Math.floor(rootAction.indicatorCount))
        : undefined;
      const rawIndMentions = floorPos(rootAction.indicatorMentions);
      const indMentions = indCount !== undefined ? Math.min(rawIndMentions, indCount) : rawIndMentions;
      const showMentionInd = showInd && indMentions > 0;
      if (dot.hidden !== !showInd) dot.hidden = !showInd;
      const dotText = showMentionInd ? '@' : '';
      if (dot.textContent !== dotText) dot.textContent = dotText;
      syncAttr(dot, 'data-kind', showMentionInd ? 'mention' : (showInd ? 'unread' : undefined));
      btn.toggleAttribute('data-has-indicator', showInd);
      btn.toggleAttribute('data-has-mention-indicator', showMentionInd);
      syncAttr(btn, 'data-indicator-count', indCount !== undefined ? String(indCount) : undefined);
      syncAttr(btn, 'data-indicator-mentions', indMentions > 0 ? String(indMentions) : undefined);

      if (!isOnly && sep.parentNode !== li) li.appendChild(sep);
      else if (isOnly && sep.parentNode === li) sep.remove();

      const tailSig = `A\x01${list.slice(1).map((s, j) => crumbSig(s, j + 1 === list.length - 1)).join('\x01')}`;
      if (tailSig !== lastCrumbSig || crumbListEl.firstElementChild !== li) {
        lastCrumbSig = tailSig;
        titleEl.dataset['depth'] = String(list.length);
        const tail = buildCrumbNodes(list, 1);
        if (crumbListEl.firstElementChild !== li) {
          crumbListEl.replaceChildren(li, ...tail);
        } else {
          while (li.nextSibling) li.nextSibling.remove();
          if (tail.length > 0) crumbListEl.append(...tail);
        }
      }
      if (isOnly) {
        currentLeafAction = null;
        syncCrumbBadge(
          li,
          rootAction.badgeCount ?? rootSeg.badge,
          rootAction.mentionBadgeCount ?? rootSeg.mentionBadge,
          rootAction.badgeAction ?? rootSeg.badgeAction,
          rootAction.mentionBadgeAction ?? rootSeg.mentionBadgeAction,
          rootAction.waitingBadgeCount ?? rootSeg.waitingBadge,
          rootAction.waitingBadgeAction ?? rootSeg.waitingBadgeAction,
          rootAction.badgeIcon ?? rootSeg.badgeIcon,
        );
      } else {
        syncCrumbBadge(li, 0, 0);
        syncLeafCrumb(list[list.length - 1]!);
      }
      if (titleEl.dataset['rootAction'] !== 'true') titleEl.dataset['rootAction'] = 'true';
      notifyRootTrigger(rootAction.onTriggerChange, btn);
      return;
    }

    currentRootAction = null;
    if (titleEl.dataset['rootAction'] !== undefined) delete titleEl.dataset['rootAction'];
    const sig = `P\x01${list.map((s, idx) => crumbSig(s, idx === list.length - 1)).join('\x01')}`;
    if (sig !== lastCrumbSig) {
      lastCrumbSig = sig;
      titleEl.dataset['depth'] = String(list.length);
      crumbListEl.replaceChildren(...buildCrumbNodes(list, 0));
    }
    syncLeafCrumb(list[list.length - 1]!);
    notifyRootTrigger(undefined, null);
  };

  interface MountedViewActionEntry {
    readonly key: string;
    readonly btn: HTMLButtonElement;
    readonly icon: ImpIcon;
    readonly pip: HTMLSpanElement;
    readonly ac: AbortController;
    spec: TopbarViewAction;
    lastCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
    lastEl: HTMLButtonElement | null;
  }

  const layoutOpts = opts.actionLayout;
  let mountedActions: MountedViewActionEntry[] = [];
  let mainActions: MountedViewActionEntry[] = [];
  let slotActions: MountedViewActionEntry[] = [];
  let currentRawActions: readonly TopbarViewAction[] = [];
  let currentLayout: TopbarActionLayout | null = null;
  let currentHasUpdate = false;
  let actionsAnchor: HTMLElement | null = null;
  let createSlotMode: 'none' | 'start' | 'after-refresh' = 'none';
  let actionMenu: ImpMenu | null = null;
  let actionMenuSeq = 0;
  let syncBtn: HTMLButtonElement | null = null;

  const isBarRtl = (): boolean =>
    doc.documentElement?.dir === 'rtl' ||
    doc.defaultView?.getComputedStyle?.(bar).direction === 'rtl';

  const closeActionMenu = (): void => {
    actionMenuSeq += 1;
    const m = actionMenu;
    if (!m) return;
    actionMenu = null;
    if (m.open && typeof m.hide === 'function') m.hide();
    m.remove();
  };

  const openActionMenuFor = (entry: MountedViewActionEntry, pt?: { readonly x: number; readonly y: number }): boolean => {
    if (!layoutOpts || opts.signal.aborted || !doc.body) return false;
    const cur = layoutOpts.layout.peek();
    const list = currentRawActions;
    if (!isCreateViewAction(entry.spec) && list.length < 2 && cur === null) return false;
    closeActionMenu();
    const seq = actionMenuSeq;
    const viewId = opts.view.peek();
    const spec = entry.spec;
    const rect = typeof entry.btn.getBoundingClientRect === 'function' ? entry.btn.getBoundingClientRect() : null;
    const rtl = isBarRtl();
    const x = pt && (pt.x !== 0 || pt.y !== 0) ? pt.x : rect ? (rtl ? rect.left : rect.right) : 0;
    const y = pt && (pt.x !== 0 || pt.y !== 0) ? pt.y : rect ? rect.bottom : 0;
    void import('@imp/components/menu').then(() => {
      if (opts.signal.aborted || seq !== actionMenuSeq || opts.view.peek() !== viewId) return;
      const latest = layoutOpts.layout.peek();
      const latestList = currentRawActions;
      const prevL = stepTopbarActionLayout(latestList, latest, spec.id, -1);
      const nextL = stepTopbarActionLayout(latestList, latest, spec.id, 1);
      const apply = (next: TopbarActionLayout | null, reason: 'move' | 'reset'): void => {
        layoutOpts.onChange(viewId, next, reason);
      };
      const items: MenuItem[] = [
        { id: 'move-prev', label: rtl ? 'Move right' : 'Move left', disabled: sameTopbarActionLayout(latest, prevL), onSelect: () => apply(prevL, 'move') },
        { id: 'move-next', label: rtl ? 'Move left' : 'Move right', disabled: sameTopbarActionLayout(latest, nextL), onSelect: () => apply(nextL, 'move') },
      ];
      if (isCreateViewAction(spec)) {
        const cp = latest?.createPlacement ?? DEFAULT_CREATE_PLACEMENT;
        items.push(
          { kind: 'separator' },
          { kind: 'radio', id: 'place:start', group: 'place', label: 'Beside title', checked: cp === 'start' },
          { kind: 'radio', id: 'place:before-refresh', group: 'place', label: 'Before refresh (default)', checked: cp === DEFAULT_CREATE_PLACEMENT && !latest?.order?.length },
          { kind: 'radio', id: 'place:after-refresh', group: 'place', label: 'After refresh', checked: cp === 'after-refresh' },
        );
      }
      items.push(
        { kind: 'separator' },
        { id: 'reset', label: 'Reset to default', disabled: latest === null, onSelect: () => apply(null, 'reset') },
      );
      const menu = doc.createElement('imp-menu') as ImpMenu;
      menu.dataset['part'] = 'view-action-menu';
      menu.setAttribute('aria-label', 'Action placement');
      menu.placement = 'bottom-end';
      if (rtl) menu.setAttribute('dir', 'rtl');
      menu.addEventListener('imp-change', (ev) => {
        const id = (ev as CustomEvent<{ id?: string }>).detail?.id ?? '';
        if (!id.startsWith('place:')) return;
        const p = id.slice(6);
        if (!isTopbarCreatePlacement(p)) return;
        const next = setTopbarCreatePlacement(latestList, latest, p);
        apply(next, p === DEFAULT_CREATE_PLACEMENT && next === null ? 'reset' : 'move');
      }, { signal: opts.signal });
      menu.addEventListener('imp-close', () => {
        if (actionMenu === menu) actionMenu = null;
        menu.remove();
      }, { once: true, signal: opts.signal });
      doc.body.appendChild(menu);
      menu.items = items;
      actionMenu = menu;
      // Use showAt (no anchor binding) so the trigger keeps its own aria-haspopup (e.g. "dialog").
      menu.showAt(x, y);
    }).catch(() => undefined);
    return true;
  };

  const syncReloadVisibility = (): void => {
    const hasViewRefresh = mountedActions.some((entry) => isRefreshViewAction(entry.spec));
    // Avoid rendering two adjacent `refresh-cw` icons (view-local refresh + shell reload-ui)
    // when the active view owns its refresh action and no UI update is waiting to reload.
    reloadBtn.hidden = hasViewRefresh && !currentHasUpdate;
  };
  const syncActionsRoving = attachBarRoving(
    actionsEl,
    () => mainActions.map((m) => m.btn),
    opts.signal,
  );
  const syncCreateSlotRoving = attachBarRoving(
    createSlotEl,
    () => slotActions.map((m) => m.btn),
    opts.signal,
  );
  const placeSyncChip = (btn: HTMLButtonElement): void => {
    const anchor = actionsEl.parentNode === rightEl && actionsAnchor === statusEl ? actionsEl : statusEl;
    if (btn.parentNode !== rightEl || btn.nextSibling !== anchor) {
      rightEl.insertBefore(btn, anchor);
    }
  };
  const sameEntries = (a: readonly MountedViewActionEntry[], b: readonly MountedViewActionEntry[]): boolean =>
    a.length === b.length && a.every((e, i) => e === b[i]);

  const placeMountedActions = (): void => {
    syncReloadVisibility();
    const hasCreate = mountedActions.some((e) => isCreateViewAction(e.spec));
    const placement = hasCreate ? (currentLayout?.createPlacement ?? DEFAULT_CREATE_PLACEMENT) : DEFAULT_CREATE_PLACEMENT;
    if (placement === DEFAULT_CREATE_PLACEMENT) delete bar.dataset['createPlacement'];
    else bar.dataset['createPlacement'] = placement;

    const wantSlot: 'none' | 'start' | 'after-refresh' =
      placement === 'start'
        ? 'start'
        : placement === 'after-refresh' && !reloadBtn.hidden
          ? 'after-refresh'
          : 'none';
    const nextMain = wantSlot === 'none' ? mountedActions : mountedActions.filter((e) => !isCreateViewAction(e.spec));
    const nextSlot = wantSlot === 'none' ? [] : mountedActions.filter((e) => isCreateViewAction(e.spec));
    const prevFocus = doc.activeElement;

    if (!sameEntries(mainActions, nextMain)) {
      mainActions = nextMain;
      actionsEl.replaceChildren(...nextMain.map((e) => e.btn));
    }
    if (!sameEntries(slotActions, nextSlot)) {
      slotActions = nextSlot;
      createSlotEl.replaceChildren(...nextSlot.map((e) => e.btn));
    }

    if (nextMain.length > 0) {
      // Keep CRUD create immediately inline-start of reload-ui when top-status/switcher is visible,
      // while preserving ['view-actions', 'top-status', 'reload-ui', ...] when empty or non-CRUD.
      const wantAnchor = hasCreate && (mounted.length > 0 || switcherBtn !== null) ? reloadBtn : statusEl;
      if (actionsEl.parentNode !== rightEl || actionsAnchor !== wantAnchor) {
        rightEl.insertBefore(actionsEl, wantAnchor);
        actionsAnchor = wantAnchor;
      }
    } else if (actionsEl.parentNode === rightEl) {
      actionsEl.remove();
      actionsAnchor = null;
    }

    if (nextSlot.length > 0 && wantSlot !== 'none') {
      if (wantSlot === 'start') {
        if (createSlotEl.parentNode !== bar || createSlotMode !== 'start') {
          bar.insertBefore(createSlotEl, tabsEl.parentNode === bar ? tabsEl : beforeFilters());
          createSlotMode = 'start';
        }
      } else if (createSlotEl.parentNode !== rightEl || createSlotMode !== 'after-refresh') {
        const fbRef = feedbackMounted && feedbackBtn?.parentNode === rightEl ? feedbackBtn : null;
        rightEl.insertBefore(createSlotEl, fbRef);
        createSlotMode = 'after-refresh';
      }
    } else if (createSlotEl.parentNode) {
      createSlotEl.remove();
      createSlotMode = 'none';
    }

    if (syncBtn && syncBtn.parentNode === rightEl) placeSyncChip(syncBtn);
    syncActionsRoving();
    if (nextSlot.length > 0) syncCreateSlotRoving();
    if (prevFocus && mountedActions.some((e) => e.btn === prevFocus) && doc.activeElement !== prevFocus) {
      (prevFocus as HTMLElement).focus({ preventScroll: true });
    }
  };

  const notifyActionTrigger = (
    entry: MountedViewActionEntry,
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = entry.lastCb;
    const prevEl = entry.lastEl;
    if (prevCb === cb && prevEl === el) return;
    entry.lastCb = cb;
    entry.lastEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const clearMountedActions = (): void => {
    closeActionMenu();
    for (const entry of mountedActions) {
      entry.ac.abort();
      notifyActionTrigger(entry, undefined, null);
      entry.btn.remove();
    }
    mountedActions = [];
    mainActions = [];
    slotActions = [];
    currentRawActions = [];
    if (actionsEl.parentNode === rightEl) actionsEl.remove();
    if (createSlotEl.parentNode) createSlotEl.remove();
    actionsAnchor = null;
    createSlotMode = 'none';
    delete bar.dataset['createPlacement'];
    syncReloadVisibility();
  };

  const renderViewActions = (
    viewId: string,
    list: readonly TopbarViewAction[],
    layout: TopbarActionLayout | null,
  ): void => {
    currentLayout = layout;
    if (list.length === 0) {
      if (mountedActions.length > 0 || actionsEl.parentNode === rightEl || createSlotEl.parentNode) clearMountedActions();
      return;
    }
    currentRawActions = list;
    const ordered = orderTopbarViewActions(list, layout);
    const prevByKey = new Map<string, MountedViewActionEntry>();
    for (const entry of mountedActions) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewActionEntry[] = [];
    const seenKeys = new Set<string>();

    for (const spec of ordered) {
      const key = `${viewId}\0${spec.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-icon-btn imp-wb-view-action-btn';
        const icon = doc.createElement('imp-icon') as ImpIcon;
        icon.size = 'md';
        icon.setAttribute('aria-hidden', 'true');
        const pip = doc.createElement('span');
        pip.className = 'imp-wb-slot-pip';
        pip.dataset['part'] = 'action-indicator';
        pip.setAttribute('aria-hidden', 'true');
        pip.hidden = true;
        btn.append(icon, pip);
        const entryAc = new AbortController();
        let suppressClickUntil = 0;
        const created: MountedViewActionEntry = {
          key,
          btn,
          icon,
          pip,
          ac: entryAc,
          spec,
          lastCb: undefined,
          lastEl: null,
        };
        btn.addEventListener('pointerdown', (ev: PointerEvent) => {
          suppressClickUntil = 0;
          if (ev.button !== 0 || btn.disabled || btn.hidden || created.spec.disabled) return;
          created.spec.onPointerDown?.(btn);
        }, { passive: true, signal: entryAc.signal });
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          if (suppressClickUntil > 0 && Date.now() < suppressClickUntil) {
            suppressClickUntil = 0;
            return;
          }
          if (btn.disabled || btn.hidden || created.spec.disabled || created.spec.loading) return;
          created.spec.onActivate(btn);
        }, { signal: entryAc.signal });
        if (layoutOpts) {
          btn.addEventListener('keydown', (ev: KeyboardEvent) => {
            if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
            if (ev.key !== 'ArrowLeft' && ev.key !== 'ArrowRight') return;
            const delta: -1 | 1 = (ev.key === 'ArrowRight') !== isBarRtl() ? 1 : -1;
            const cur = layoutOpts.layout.peek();
            const next = stepTopbarActionLayout(currentRawActions, cur, created.spec.id, delta);
            if (sameTopbarActionLayout(cur, next)) return;
            ev.preventDefault();
            layoutOpts.onChange(opts.view.peek(), next, 'move');
          }, { signal: entryAc.signal });
          btn.addEventListener('contextmenu', (ev: MouseEvent) => {
            if (openActionMenuFor(created, { x: ev.clientX, y: ev.clientY })) ev.preventDefault();
          }, { signal: entryAc.signal });
          if (typeof doc.addEventListener === 'function') {
            attachLongPress(btn, {
              signal: entryAc.signal,
              onLongPress: (lp) => {
                if (lp.pointerType === 'mouse') return;
                if (openActionMenuFor(created, { x: lp.clientX, y: lp.clientY })) {
                  suppressClickUntil = Date.now() + 500;
                }
              },
            });
          }
        }
        entry = created;
      } else {
        prevByKey.delete(key);
        entry.spec = spec;
      }

      const { btn, icon, pip } = entry;
      if (icon.name !== spec.icon) icon.name = spec.icon;
      btn.dataset['viewActionId'] = spec.id;
      syncAttr(btn, 'data-action-role', spec.role);
      syncAttr(btn, 'data-action', spec.action);
      syncAttr(btn, 'data-part', spec.part);
      const label = spec.ariaLabel.trim() || spec.id;
      syncAttr(btn, 'aria-label', label);
      const wantTitle = (spec.title || label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const isLoading = spec.loading === true;
      const isDisabled = spec.disabled === true;
      // Keep loading-only actions focusable (aria-disabled + click guard) so keyboard/pointer
      // activation does not drop focus to <body> while an action is in flight.
      btn.disabled = isDisabled;
      syncAttr(btn, 'aria-busy', isLoading ? 'true' : undefined);
      syncAttr(btn, 'aria-disabled', isLoading && !isDisabled ? 'true' : undefined);
      if (isLoading) btn.dataset['loading'] = 'true';
      else delete btn.dataset['loading'];
      const isActive = spec.active === true || spec.pressed === true;
      btn.dataset['active'] = isActive ? 'true' : 'false';
      syncAttr(
        btn,
        'aria-pressed',
        typeof spec.pressed === 'boolean' ? (spec.pressed ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-haspopup', spec.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof spec.expanded === 'boolean' ? (spec.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', spec.controls);
      pip.hidden = spec.indicator !== true;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) {
      stale.ac.abort();
      notifyActionTrigger(stale, undefined, null);
      stale.btn.remove();
    }

    mountedActions = nextEntries;
    placeMountedActions();
    for (const entry of nextEntries) {
      notifyActionTrigger(entry, entry.spec.onTriggerChange, entry.btn);
    }
  };

  interface MountedViewTabEntry {
    readonly key: string;
    readonly id: string;
    readonly btn: HTMLButtonElement;
    readonly labelEl: HTMLSpanElement;
    readonly countEl: HTMLSpanElement;
  }

  let mountedTabs: MountedViewTabEntry[] = [];
  let currentViewTabs: TopbarViewTabs | null = null;
  let lastTabsViewId = '';
  let lastSelectedTabKey = '';
  let pendingTabReveal = false;
  const syncTabsRoving = attachBarRoving(
    tabsEl,
    () => mountedTabs.map((t) => t.btn),
    opts.signal,
  );

  const syncTabsFade = (): void => {
    if (tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    const scrollW = tabsEl.scrollWidth ?? 0;
    if (clientW <= 0 || scrollW <= clientW + 1) {
      tabsEl.removeAttribute('data-fade-start');
      tabsEl.removeAttribute('data-fade-end');
      return;
    }
    const start = Math.abs(tabsEl.scrollLeft ?? 0);
    const end = scrollW - clientW - start;
    tabsEl.toggleAttribute('data-fade-start', start > 1);
    tabsEl.toggleAttribute('data-fade-end', end > 1);
  };

  const revealTab = (btn: HTMLButtonElement | null): void => {
    if (!btn || tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    if (clientW <= 0) {
      pendingTabReveal = true;
      return;
    }
    pendingTabReveal = false;
    if ((tabsEl.scrollWidth ?? 0) > clientW + 1) {
      btn.scrollIntoView?.({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
    }
    syncTabsFade();
  };

  let tabsPointerActive = false;
  tabsEl.addEventListener('scroll', syncTabsFade, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerdown', () => { tabsPointerActive = true; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerup', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointercancel', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('keydown', () => { tabsPointerActive = false; }, { signal: opts.signal });
  tabsEl.addEventListener('focusin', (ev) => {
    const fromPointer = tabsPointerActive;
    tabsPointerActive = false;
    const entry = mountedTabs.find((t) => t.btn === ev.target);
    // Avoid scrolling a partially visible tab out from under the pointer between pointerdown and click;
    // selection change reveals it after click, while keyboard focus reveals immediately.
    if (!entry || (fromPointer && !entry.btn.matches?.(':focus-visible'))) return;
    revealTab(entry.btn);
  }, { signal: opts.signal });
  let lastTabsW = 0;
  const tabsRo = typeof ResizeObserver === 'function'
    ? new ResizeObserver(() => {
        const w = tabsEl.clientWidth ?? 0;
        const shrunk = lastTabsW > 0 && w > 0 && w < lastTabsW;
        lastTabsW = w;
        if ((pendingTabReveal || (shrunk && !tabsPointerActive)) && currentViewTabs) {
          const sel = mountedTabs.find((t) => t.id === currentViewTabs?.value)?.btn ?? null;
          revealTab(sel);
        } else {
          syncTabsFade();
        }
      })
    : null;
  tabsRo?.observe(tabsEl);

  let tabsMeasureRaf: number | null = null;
  let pendingTabsResetScroll = false;
  let pendingTabsRevealBtn: HTMLButtonElement | null = null;
  const cancelTabsMeasure = (): void => {
    if (tabsMeasureRaf !== null) {
      doc.defaultView?.cancelAnimationFrame?.(tabsMeasureRaf);
      tabsMeasureRaf = null;
    }
    pendingTabsResetScroll = false;
    pendingTabsRevealBtn = null;
  };
  opts.signal.addEventListener('abort', cancelTabsMeasure, { once: true });

  const clearMountedTabs = (): void => {
    cancelTabsMeasure();
    currentViewTabs = null;
    lastTabsViewId = '';
    lastSelectedTabKey = '';
    pendingTabReveal = false;
    if (mountedTabs.length > 0) {
      mountedTabs = [];
      tabsEl.replaceChildren();
    }
    tabsEl.removeAttribute('data-fade-start');
    tabsEl.removeAttribute('data-fade-end');
    if (tabsEl.parentNode === bar) tabsEl.remove();
    if (bar.dataset['hasTabs'] !== undefined) delete bar.dataset['hasTabs'];
  };

  const renderViewTabs = (viewId: string, tabs: TopbarViewTabs | null, depth: number): void => {
    if (!tabs || tabs.items.length === 0 || depth > 1) {
      clearMountedTabs();
      return;
    }
    currentViewTabs = tabs;
    syncAttr(tabsEl, 'aria-label', tabs.ariaLabel.trim() || 'View sections');
    const prevByKey = new Map<string, MountedViewTabEntry>();
    for (const entry of mountedTabs) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewTabEntry[] = [];
    const seenKeys = new Set<string>();
    let selectedBtn: HTMLButtonElement | null = null;

    for (const item of tabs.items) {
      const key = `${viewId}\0${item.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-topbar-tab';
        btn.setAttribute('role', 'tab');
        btn.dataset['tabId'] = item.id;
        const labelEl = doc.createElement('span');
        labelEl.className = 'imp-wb-topbar-tab-label';
        const countEl = doc.createElement('span');
        countEl.className = 'imp-wb-topbar-tab-count';
        countEl.hidden = true;
        btn.append(labelEl, countEl);
        const itemId = item.id;
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          currentViewTabs?.onChange(itemId);
        }, { signal: opts.signal });
        entry = { key, id: itemId, btn, labelEl, countEl };
      } else {
        prevByKey.delete(key);
      }

      if (entry.labelEl.textContent !== item.label) entry.labelEl.textContent = item.label;
      if (item.count !== undefined && item.count !== '') {
        if (entry.countEl.textContent !== item.count) entry.countEl.textContent = item.count;
        entry.countEl.hidden = false;
      } else {
        entry.countEl.hidden = true;
      }
      const selected = item.id === tabs.value;
      syncAttr(entry.btn, 'aria-selected', selected ? 'true' : 'false');
      entry.btn.dataset['active'] = selected ? 'true' : 'false';
      if (selected) selectedBtn = entry.btn;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) stale.btn.remove();
    const orderChanged =
      nextEntries.length !== mountedTabs.length
      || nextEntries.some((e, i) => mountedTabs[i] !== e);
    mountedTabs = nextEntries;
    if (orderChanged) {
      tabsEl.replaceChildren(...nextEntries.map((e) => e.btn));
    }
    if (tabsEl.parentNode !== bar) {
      bar.insertBefore(tabsEl, beforeFilters());
    }
    if (bar.dataset['hasTabs'] !== 'true') bar.dataset['hasTabs'] = 'true';
    const focusInside = nextEntries.some((e) => e.btn === doc.activeElement);
    if (!focusInside && selectedBtn) {
      for (const e of nextEntries) {
        const next = e.btn === selectedBtn ? 0 : -1;
        if (e.btn.getAttribute('tabindex') !== (next === 0 ? '0' : '-1')) e.btn.tabIndex = next;
      }
    } else {
      syncTabsRoving();
    }
    const viewChanged = viewId !== lastTabsViewId;
    const selectedKey = selectedBtn ? `${viewId}\0${tabs.value}` : '';
    const selectionChanged = selectedKey !== lastSelectedTabKey;
    lastTabsViewId = viewId;
    lastSelectedTabKey = selectedKey;
    const raf = doc.defaultView?.requestAnimationFrame;
    if (typeof raf === 'function') {
      if (viewChanged) pendingTabsResetScroll = true;
      if ((viewChanged || selectionChanged) && selectedBtn) pendingTabsRevealBtn = selectedBtn;
      if (tabsMeasureRaf === null) {
        tabsMeasureRaf = raf.call(doc.defaultView, () => {
          tabsMeasureRaf = null;
          const resetScroll = pendingTabsResetScroll;
          const targetBtn = pendingTabsRevealBtn;
          pendingTabsResetScroll = false;
          pendingTabsRevealBtn = null;
          if (opts.signal.aborted || tabsEl.parentNode !== bar) return;
          if (resetScroll && tabsEl.scrollLeft) tabsEl.scrollLeft = 0;
          if (targetBtn && targetBtn.parentNode === tabsEl) revealTab(targetBtn);
          else syncTabsFade();
        });
      }
    } else {
      if (viewChanged && tabsEl.scrollLeft) tabsEl.scrollLeft = 0;
      if ((viewChanged || selectionChanged) && selectedBtn) {
        revealTab(selectedBtn);
      } else {
        syncTabsFade();
      }
    }
  };

  const stopTitle = effect(() => {
    const v = opts.view.value;
    const fallback = opts.getViewTitle?.(v) ?? VIEW_TITLES[v] ?? 'Impromptu';
    const rawSegments = opts.breadcrumbs?.value ?? [];
    crumbFilterKeys = '';
    renderBreadcrumbs(rawSegments, fallback);
    const nextFk = crumbFilterKeys ? `${titleEl.dataset['depth']}:${badgeGen}${crumbFilterKeys}` : '';
    if (filterBadgeSig.peek() !== nextFk) filterBadgeSig.value = nextFk;
  }, { lane: 'P0' });

  let lastActionsViewId = '';
  const stopViewActions = opts.viewActions
    ? effect(() => {
        const v = opts.view.value;
        const list = opts.viewActions!.value;
        const layout = layoutOpts ? layoutOpts.layout.value : null;
        untrack(() => {
          if (v !== lastActionsViewId) {
            lastActionsViewId = v;
            closeActionMenu();
          }
          renderViewActions(v, list, layout);
        });
      })
    : null;

  const stopViewTabs = opts.viewTabs
    ? effect(() => {
        const v = opts.view.value;
        const tabs = opts.viewTabs!.value;
        const depth = Math.max(1, opts.breadcrumbs?.value.length ?? 1);
        untrack(() => renderViewTabs(v, tabs, depth));
      })
    : null;

  // Isolated from stopTitle so reactive update-ready state changes never rebuild breadcrumbs or disturb focus.
  const stopUpdate = effect(() => {
    const hasUi = Boolean(opts.updateAvailable?.value?.trim());
    const cnt = Math.max(0, opts.updateCount?.value ?? 0);
    const hasUpdate = hasUi || cnt > 0;
    currentHasUpdate = hasUpdate;
    const label = cnt > 0
      ? `${cnt} update${cnt === 1 ? '' : 's'} available \u2014 open Settings`
      : hasUi ? 'Reload to update' : 'Refresh';
    syncAttr(reloadBtn, 'aria-label', label);
    if (reloadBtn.title !== label) reloadBtn.title = label;
    reloadPip.hidden = !hasUpdate;
    if (hasUpdate) {
      reloadBtn.dataset['updateReady'] = 'true';
      reloadBtn.dataset['updateCount'] = String(cnt || 1);
      reloadPip.dataset['count'] = String(cnt || 1);
      if (cnt > 0) reloadPip.dataset['tone'] = 'warn';
      else delete reloadPip.dataset['tone'];
    } else {
      delete reloadBtn.dataset['updateReady'];
      delete reloadBtn.dataset['updateCount'];
      delete reloadPip.dataset['count'];
      delete reloadPip.dataset['tone'];
    }
    if (mountedActions.length > 0 && currentLayout?.createPlacement === 'after-refresh') {
      placeMountedActions();
    } else {
      syncReloadVisibility();
    }
  });

  // Fixed trailing feedback trigger: stays anchored rightmost immediately after reloadBtn,
  // and detaches cleanly when feedback is disabled or unconfigured.
  const stopFeedback = fbOpts
    ? effect(() => {
        const enabled = fbOpts.enabled.value;
        const reserve = Boolean(fbOpts.reserveSlot?.value);
        const isOpen = fbOpts.open.value;
        const isOpening = Boolean(fbOpts.opening?.value);
        const queued = fbOpts.queuedCount?.value ?? 0;
        const chord = fbOpts.chord?.value.trim() ?? '';
        if (!enabled) {
          if (feedbackMounted && feedbackBtn) {
            feedbackBtn.remove();
            feedbackMounted = false;
          }
          if (reserve) rightEl.dataset['feedbackReserved'] = 'true';
          else delete rightEl.dataset['feedbackReserved'];
          return;
        }
        delete rightEl.dataset['feedbackReserved'];
        const btn = ensureFeedbackButton();
        const ariaLabel = queued > 0 ? `Send feedback (${queued} queued)` : 'Send feedback';
        btn.setAttribute('aria-label', ariaLabel);
        btn.title = chord ? `${ariaLabel} (${chord})` : ariaLabel;
        btn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        if (isOpen) {
          btn.setAttribute('aria-controls', FEEDBACK_DIALOG_ID);
          btn.dataset['active'] = 'true';
        } else {
          btn.removeAttribute('aria-controls');
          btn.dataset['active'] = 'false';
        }
        if (isOpening || feedbackPending) btn.setAttribute('aria-busy', 'true');
        else btn.removeAttribute('aria-busy');
        if (feedbackPip) feedbackPip.hidden = queued <= 0;
        if (!feedbackMounted || btn.parentNode !== rightEl) {
          rightEl.append(btn);
          feedbackMounted = true;
        }
      })
    : null;

  // Quiet shell-owned offline/sync status chip + Sync & Queue popover (specs/offline.md).
  // Kept outside [data-part="top-status"] so MAX_TOP_STATUS_SLOTS stays reserved for plugins, and
  // detached when healthy so #pane-topbar keeps zero extra chrome or DOM children.
  const syncOpts = opts.sync;
  let syncIcon: ImpIcon | null = null;
  let syncFullEl: HTMLSpanElement | null = null;
  let syncCompactEl: HTMLSpanElement | null = null;
  let syncBadgeEl: HTMLSpanElement | null = null;
  let syncPop: ImpPopover | null = null;
  let syncPopAc: AbortController | null = null;
  let syncTickTimer: ReturnType<typeof setInterval> | null = null;
  const syncNowTick = signal(0);
  const syncOpenSig = signal(false);
  const clearSyncTick = (): void => {
    if (syncTickTimer !== null) {
      clearInterval(syncTickTimer);
      syncTickTimer = null;
    }
  };
  const closeSyncPop = (): void => {
    if (syncPop?.open) syncPop.open = false;
    syncPopAc?.abort();
    syncPopAc = null;
    if (syncOpenSig.peek()) syncOpenSig.value = false;
  };
  const ensureSyncBtn = (): HTMLButtonElement => {
    if (syncBtn) return syncBtn;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-sync-chip';
    btn.dataset['part'] = 'sync-chip';
    btn.dataset['action'] = 'open-sync-queue';
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    const ic = doc.createElement('imp-icon') as ImpIcon;
    ic.name = 'wifi-off';
    ic.size = 'sm';
    ic.setAttribute('aria-hidden', 'true');
    const full = doc.createElement('span');
    full.className = 'imp-wb-sync-label-full';
    const compact = doc.createElement('span');
    compact.className = 'imp-wb-sync-label-compact';
    const badge = doc.createElement('span');
    badge.className = 'imp-wb-sync-badge';
    badge.hidden = true;
    btn.append(ic, full, compact, badge);

    const openSyncPop = (): void => {
      if (!syncOpts || opts.signal.aborted) return;
      if (!syncPop) {
        syncPop = doc.createElement('imp-popover') as ImpPopover;
        syncPop.id = SYNC_QUEUE_POPOVER_ID;
        syncPop.className = 'imp-wb-sync-popover';
        syncPop.trigger = 'manual';
        syncPop.placement = 'bottom-end';
        syncPop.setAttribute('role', 'dialog');
        syncPop.setAttribute('aria-label', 'Sync & Queue');
        syncPop.addEventListener('imp-close', () => {
          syncPopAc?.abort();
          syncPopAc = null;
          if (syncOpenSig.peek()) syncOpenSig.value = false;
        }, { signal: opts.signal });
        (doc.body ?? bar).appendChild(syncPop);
      }
      syncPop.anchor = btn;
      syncPopAc?.abort();
      syncPopAc = new AbortController();
      renderSyncQueuePanel(syncPop, {
        ...syncOpts,
        close: () => {
          closeSyncPop();
          if (btn.isConnected && !btn.hidden) btn.focus({ preventScroll: true });
        },
        signal: syncPopAc.signal,
      });
      syncOpenSig.value = true;
      if (typeof syncPop.show === 'function') syncPop.show(btn);
      else syncPop.open = true;
    };

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      if (syncOpenSig.peek() || syncPop?.open) closeSyncPop();
      else openSyncPop();
    }, { signal: opts.signal });
    btn.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'ArrowDown' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
        ev.preventDefault();
        if (!syncOpenSig.peek()) openSyncPop();
      }
    }, { signal: opts.signal });

    syncBtn = btn;
    syncIcon = ic;
    syncFullEl = full;
    syncCompactEl = compact;
    syncBadgeEl = badge;
    return btn;
  };
  const stopSync = syncOpts
    ? effect(() => {
        const s = syncOpts.state.sync.value;
        void syncNowTick.value;
        const isOpen = syncOpenSig.value;
        const hideReview = syncOpts.hideReview?.value === true;
        const srvUpd = syncOpts.serverUpdating?.value === true;
        const nowMs = (syncOpts.now ?? Date.now)();
        const updLbl = 'Updating server \u2014 reconnecting...';
        const rawView: SyncChipView | null = srvUpd
          ? { kind: 'reconnecting', tone: 'warn', icon: 'refresh-cw', fullLabel: updLbl, compactLabel: updLbl, badgeCount: 0, ariaLabel: `${updLbl} Drafts stay saved locally.`, tooltip: updLbl, spinning: true, needsTick: false }
          : formatSyncChipState(s, nowMs);
        const view = hideReview && rawView?.kind === 'review'
          ? formatSyncChipState({ ...s, conflictCount: 0, unknownCount: 0, failedCount: 0 }, nowMs)
          : rawView;
        if (view?.needsTick) {
          if (syncTickTimer === null) {
            syncTickTimer = setInterval(() => {
              if (!opts.signal.aborted) syncNowTick.value = syncNowTick.peek() + 1;
            }, SYNC_CHIP_TICK_MS);
            (syncTickTimer as { unref?(): void }).unref?.();
          }
        } else {
          clearSyncTick();
        }
        if (!view && !isOpen) {
          delete bar.dataset['hasSync'];
          delete bar.dataset['syncCompactIcon'];
          if (syncBtn) {
            syncBtn.hidden = true;
            if (syncBtn.parentNode) syncBtn.remove();
          }
          return;
        }
        const btn = ensureSyncBtn();
        btn.hidden = false;
        bar.dataset['hasSync'] = 'true';
        const shown: SyncChipView = (isOpen ? rawView : view) ?? {
          kind: 'syncing',
          tone: 'neutral',
          icon: 'refresh-cw',
          fullLabel: 'Synced',
          compactLabel: 'Synced',
          badgeCount: 0,
          ariaLabel: 'Synced. Close Sync & Queue',
          tooltip: 'Synced',
          spinning: false,
          needsTick: false,
        };
        btn.dataset['kind'] = shown.kind;
        btn.dataset['tone'] = shown.tone;
        btn.dataset['spinning'] = shown.spinning ? 'true' : 'false';
        if (srvUpd) btn.dataset['updateReconnecting'] = 'true';
        else delete btn.dataset['updateReconnecting'];
        if (shown.compactLabel.length === 0) {
          btn.dataset['compactIcon'] = 'true';
          bar.dataset['syncCompactIcon'] = 'true';
        } else {
          delete btn.dataset['compactIcon'];
          delete bar.dataset['syncCompactIcon'];
        }
        syncAttr(btn, 'aria-label', shown.ariaLabel);
        if (btn.title !== shown.tooltip) btn.title = shown.tooltip;
        syncAttr(btn, 'aria-expanded', isOpen ? 'true' : 'false');
        syncAttr(btn, 'aria-controls', isOpen ? SYNC_QUEUE_POPOVER_ID : undefined);
        if (syncIcon && syncIcon.name !== shown.icon) syncIcon.name = shown.icon;
        if (syncFullEl && syncFullEl.textContent !== shown.fullLabel) syncFullEl.textContent = shown.fullLabel;
        if (syncCompactEl && syncCompactEl.textContent !== shown.compactLabel) syncCompactEl.textContent = shown.compactLabel;
        if (syncBadgeEl) {
          const bTxt = formatNavBadgeCount(shown.badgeCount);
          syncBadgeEl.hidden = !bTxt;
          if (syncBadgeEl.textContent !== bTxt) syncBadgeEl.textContent = bTxt;
        }
        placeSyncChip(btn);
      })
    : null;

  const stopSlots = effect(() => {
    const next = selectTopStatusSlots(opts.slots.value);
    untrack(() => {
      clearMounted();
      mounted = next.map(buildSlot);
      if (mountedActions.length > 0) placeMountedActions();
      syncRoving();
    });
  });

  // Shared Spaces filter (0 DOM & 0 px when N=1 and 0 Linked Workbenches).
  let spaceWrap: HTMLDivElement | null = null;
  let spaceBtn: HTMLButtonElement | null = null;
  let spaceIconEl: ImpIcon | null = null;
  let spaceLabelEl: HTMLSpanElement | null = null;
  let spaceDotEl: HTMLSpanElement | null = null;
  let spaceClearBtn: HTMLButtonElement | null = null;
  let spaceOverlay: SpaceFilterOverlayHandle | null = null;
  let spaceOverlaySeq = 0;

  const closeSpaceFilter = (): void => {
    spaceOverlaySeq++;
    const ov = spaceOverlay;
    spaceOverlay = null;
    if (spaceBtn) spaceBtn.setAttribute('aria-expanded', 'false');
    ov?.close();
  };

  const openSpaceFilter = (explicitAnchor?: HTMLElement): void => {
    const spOpts = opts.spaces;
    if (!spOpts) return;
    const anchor = explicitAnchor && explicitAnchor.isConnected ? explicitAnchor : spaceBtn;
    if (!anchor) return;
    spOpts.onWillOpenOverlay?.();
    const seq = ++spaceOverlaySeq;
    if (spaceBtn && anchor === spaceBtn) spaceBtn.setAttribute('aria-expanded', 'true');
    const loader = spOpts.openOverlay
      ? spOpts.openOverlay
      : (o: SpaceFilterOverlayOptions) => import('./aux_views').then((m) => m.openSpaceFilterOverlay(o));
    void loader({
      anchor,
      spaces: spOpts.spaces.peek(),
      linkedWorkbenches: spOpts.linkedWorkbenches.peek(),
      activeSpaceId: spOpts.activeSpaceId.peek(),
      viewportWidth: doc.defaultView?.innerWidth ?? 1024,
      isCoarseTouch: isCoarseOnlyTouch(doc),
      onSelectSpace: (id) => spOpts.onSelectSpace(id),
      ...(spOpts.onOpenLinkedWorkbench ? { onOpenLinkedWorkbench: spOpts.onOpenLinkedWorkbench } : {}),
      ...(spOpts.onManageSpaces ? { onManageSpaces: spOpts.onManageSpaces } : {}),
      onClose: () => {
        if (seq === spaceOverlaySeq) {
          spaceOverlay = null;
          if (spaceBtn) spaceBtn.setAttribute('aria-expanded', 'false');
        }
      },
      signal: opts.signal,
    }).then((h) => {
      if (seq !== spaceOverlaySeq || opts.signal.aborted) {
        h.close();
        return;
      }
      spaceOverlay = h;
    }).catch(() => {
      if (seq === spaceOverlaySeq && spaceBtn) spaceBtn.setAttribute('aria-expanded', 'false');
    });
  };

  const toggleSpaceFilter = (anchor?: HTMLElement): void => {
    if (spaceOverlay || spaceBtn?.getAttribute('aria-expanded') === 'true') closeSpaceFilter();
    else openSpaceFilter(anchor);
  };

  const stopSpaces = opts.spaces
    ? effect(() => {
        const spOpts = opts.spaces!;
        const list = spOpts.spaces.value;
        const links = spOpts.linkedWorkbenches.value;
        const activeId = spOpts.activeSpaceId.value;
        untrack(() => {
          if (!shouldShowSpaceFilter(list, links)) {
            closeSpaceFilter();
            if (spaceWrap) {
              spaceWrap.remove();
              spaceWrap = null; spaceBtn = null; spaceIconEl = null;
              spaceLabelEl = null; spaceDotEl = null; spaceClearBtn = null;
            }
            return;
          }
          if (!spaceWrap) {
            spaceWrap = doc.createElement('div');
            spaceWrap.className = 'imp-wb-space-wrap';
            spaceWrap.dataset['part'] = 'space-filter-wrap';
            spaceBtn = doc.createElement('button');
            spaceBtn.type = 'button';
            spaceBtn.className = 'imp-wb-space-btn';
            spaceBtn.dataset['part'] = 'space-filter';
            spaceBtn.setAttribute('aria-haspopup', 'listbox');
            spaceBtn.setAttribute('aria-expanded', 'false');
            spaceIconEl = doc.createElement('imp-icon') as ImpIcon;
            spaceIconEl.name = 'users';
            spaceIconEl.size = 'sm';
            spaceLabelEl = doc.createElement('span');
            spaceLabelEl.className = 'imp-wb-space-label';
            spaceDotEl = doc.createElement('span');
            spaceDotEl.className = 'imp-wb-space-dot';
            spaceDotEl.dataset['part'] = 'space-attention-dot';
            spaceDotEl.hidden = true;
            const chev = doc.createElement('imp-icon') as ImpIcon;
            chev.name = 'chevron-down';
            chev.size = 'sm';
            spaceBtn.append(spaceIconEl, spaceLabelEl, spaceDotEl, chev);
            spaceBtn.addEventListener('click', (ev) => {
              ev.stopPropagation();
              toggleSpaceFilter();
            }, { signal: opts.signal });
            spaceClearBtn = doc.createElement('button');
            spaceClearBtn.type = 'button';
            spaceClearBtn.className = 'imp-wb-space-clear';
            spaceClearBtn.dataset['part'] = 'space-filter-clear';
            spaceClearBtn.setAttribute('aria-label', 'Show all spaces');
            spaceClearBtn.title = 'Show all spaces';
            const xIc = doc.createElement('imp-icon') as ImpIcon;
            xIc.name = 'x';
            xIc.size = 'sm';
            spaceClearBtn.append(xIc);
            spaceClearBtn.addEventListener('click', (ev) => {
              ev.stopPropagation();
              closeSpaceFilter();
              spOpts.onSelectSpace('');
            }, { signal: opts.signal });
            spaceWrap.append(spaceBtn, spaceClearBtn);
            bar.insertBefore(spaceWrap, titleEl);
          }
          const active = activeId ? list.find((s) => s.id === activeId) : undefined;
          const label = active ? active.displayName : 'All spaces';
          if (spaceLabelEl && spaceLabelEl.textContent !== label) spaceLabelEl.textContent = label;
          if (spaceIconEl) spaceIconEl.name = active ? (active.isShared ? 'users' : 'user') : 'layers';
          if (spaceBtn) {
            if (activeId) spaceBtn.dataset['filtered'] = 'true';
            else delete spaceBtn.dataset['filtered'];
            spaceBtn.setAttribute('aria-label', `Space filter: ${label}`);
            spaceBtn.title = `Space: ${label}`;
          }
          if (spaceClearBtn) spaceClearBtn.hidden = !activeId;
          const otherAttention = activeId
            ? list.some((s) => s.id !== activeId && ((s.waitingForMe || 0) > 0 || (s.openApprovals || 0) > 0))
            : false;
          if (spaceDotEl) spaceDotEl.hidden = !otherAttention;
        });
      })
    : null;

  opts.signal.addEventListener('abort', () => {
    stopSpaces?.();
    closeSpaceFilter();
    stopBack();
    dismissTooltipNow(backTip);
    stopTitle();
    stopViewActions?.();
    stopViewTabs?.();
    stopUpdate();
    stopFeedback?.();
    stopSync?.();
    clearSyncTick();
    closeSyncPop();
    syncPop?.remove();
    syncPop = null;
    stopSlots();
    tabsRo?.disconnect();
    currentRootAction = null;
    currentLeafAction = null;
    notifyRootTrigger(undefined, null);
    clearMountedActions();
    clearMountedTabs();
    clearMounted();
  }, { once: true });

  return {
    filterBarHost: bar,
    filterBarBefore: rightEl,
    filterBadgeKey: filterBadgeSig,
    openActionMenu(actionId?: string): boolean {
      const target = actionId
        ? mountedActions.find((e) => e.spec.id === actionId)
        : mountedActions.find((e) => isCreateViewAction(e.spec)) ?? mountedActions[0];
      return target ? openActionMenuFor(target) : false;
    },
    toggleSpaceFilter,
    closeSpaceFilter,
    isSpaceFilterOpen: () => Boolean(spaceOverlay),
    getSpaceFilterButton: () => spaceBtn,
  };
}
