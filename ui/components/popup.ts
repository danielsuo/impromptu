import {
  animateDismiss,
  animateEnter,
  attachSheetDrag,
  cancelMotion,
  type SheetDragHandle,
} from './motion';

let impPopupSeq = 0;

/** Viewport width threshold (px) at or below which `mobileSheet` overlays adapt into bottom sheets. */
export const MOBILE_SHEET_MAX_WIDTH = 768;

/** Selector matching transient inline menus/pickers that consume Escape before a host popup. */
export const TRANSIENT_POPOVER_SELECTOR =
  '.imp-menu.is-open:not([hidden]), .imp-cmp-ac-popup:not(.hidden):not([hidden]), .imp-cmp-emoji-pop:not(.hidden):not([hidden]), .imp-cmp-tools-pop:not(.hidden):not([hidden]), .imp-cmp-send-menu.is-open:not([hidden]), .mp-info-popover.is-open:not([hidden])';

/** Selector matching all feedback trigger buttons/FABs across header and floating layers. */
export const FEEDBACK_TRIGGER_SELECTOR =
  'button[data-action="mobile-feedback"], [data-feedback-btn="1"], .w-feedback-btn, [data-feedback-fab="1"], .imp-fb-fab';
/** Selector matching an active, visible feedback modal/overlay. */
export const FEEDBACK_OVERLAY_SELECTOR =
  '[data-fb-modal="1"].is-open:not([hidden]), .w-fb-veil.is-open:not([hidden]), .w-fb-popup-veil.is-open:not([hidden])';

/**
 * Return true while the feedback modal/overlay is currently open.
 * @return {boolean} Whether a feedback overlay is open.
 */
export function isFeedbackOverlayActive(): boolean {
  if (typeof document === 'undefined') return false;
  return Boolean(document.querySelector(FEEDBACK_OVERLAY_SELECTOR));
}

/**
 * Return true if `target` belongs to a feedback trigger button, FAB, or feedback overlay.
 * @param {?EventTarget} target Event target node.
 * @return {boolean} Whether target belongs to feedback UI.
 */
export function isFeedbackInteractionTarget(target: EventTarget | null): boolean {
  if (typeof Element === 'undefined' || !(target instanceof Element)) return false;
  return Boolean(
    target.closest(
      `${FEEDBACK_TRIGGER_SELECTOR}, [data-fb-modal="1"], imp-feedback-modal, .w-fb-float-root, .w-fb-veil, .w-fb-popup-veil`,
    ),
  );
}

/**
 * Return the visible, enabled feedback trigger under `(clientX, clientY)`, if any.
 * @param {number} clientX Pointer X coordinate.
 * @param {number} clientY Pointer Y coordinate.
 * @param {number=} detail Optional click detail count.
 * @return {?HTMLElement} Matching feedback trigger element or null.
 */
export function findFeedbackTriggerAtPoint(
  clientX: number,
  clientY: number,
  detail?: number,
): HTMLElement | null {
  if (typeof document === 'undefined') return null;
  if (!Number.isFinite(clientX) || !Number.isFinite(clientY)) return null;
  if (detail === 0 && clientX === 0 && clientY === 0) return null;
  const candidates = document.querySelectorAll<HTMLElement>(FEEDBACK_TRIGGER_SELECTOR);
  for (const el of Array.from(candidates)) {
    if (!el.isConnected || el.hasAttribute('hidden')) continue;
    if ((el as HTMLButtonElement).disabled) continue;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) {
      continue;
    }
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (clientX >= r.left && clientX <= r.right && clientY >= r.top && clientY <= r.bottom) {
      return el;
    }
  }
  return null;
}

/**
 * Per-realm popup coordinator state shared between the bundled `/components.js`
 * custom-element runtime and standalone `/sdk/components.js` (`@imp/components`) ESM imports.
 */
interface PopupRealmState {
  openStack: ImpPopup[];
  inertNodes: Set<HTMLElement>;
  floatingHosts: Set<HTMLElement>;
  handledFeedbackEvents: WeakSet<Event>;
}

const POPUP_REALM_KEY = Symbol.for('imp.popup.realmState');

function getPopupRealmState(): PopupRealmState {
  const g = globalThis as unknown as Record<symbol, PopupRealmState | undefined>;
  let state = g[POPUP_REALM_KEY];
  if (!state) {
    state = {
      openStack: [],
      inertNodes: new Set<HTMLElement>(),
      floatingHosts: new Set<HTMLElement>(),
      handledFeedbackEvents: new WeakSet<Event>(),
    };
    g[POPUP_REALM_KEY] = state;
  } else if (!state.floatingHosts) {
    state.floatingHosts = new Set<HTMLElement>();
  }
  return state;
}

const popupRealm = getPopupRealmState();
const handledFeedbackBackdropEvents = popupRealm.handledFeedbackEvents;

/**
 * Intercept a modal backdrop pointer/click event if it targets a visible feedback trigger,
 * keeping the underlying modal open while triggering feedback capture independently.
 * @param {!MouseEvent|!PointerEvent} ev Backdrop pointer or mouse event.
 * @return {boolean} True when the event targeted a feedback trigger and was handled.
 */
export function triggerFeedbackFromBackdropEvent(
  ev: MouseEvent | PointerEvent,
): boolean {
  if (handledFeedbackBackdropEvents.has(ev)) return true;
  if (isFeedbackOverlayActive()) return false;
  const btn = findFeedbackTriggerAtPoint(ev.clientX, ev.clientY, ev.detail);
  if (!btn) return false;
  handledFeedbackBackdropEvents.add(ev);
  ev.preventDefault();
  ev.stopPropagation();
  if (ev.type === 'click' && typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent('imp:feedback-open'));
    if (!isFeedbackOverlayActive() && !btn.closest('[inert]')) {
      btn.click();
    }
  }
  return true;
}

const openPopupStack = popupRealm.openStack;
const managedInertNodes = popupRealm.inertNodes;
const managedFloatingHosts = popupRealm.floatingHosts;
const BASE_MODAL_Z = 60;
const MAX_MODAL_Z = 78;
const TOP_LAYER_MODAL_Z = 300;

function hasActiveGlobalMenu(topPopup: ImpPopup): boolean {
  if (typeof document === 'undefined') return false;
  const menus = document.querySelectorAll<HTMLElement>('.imp-menu.is-open:not([hidden])');
  for (const menu of Array.from(menus)) {
    if (menu.closest('[inert], [hidden]')) continue;
    if (topPopup.config?.topLayer && !topPopup.contains(menu)) continue;
    return true;
  }
  return false;
}

function clearSettledFloatingHostZ(host: HTMLElement | null): void {
  if (!host) return;
  if (
    !host.isConnected ||
    !host.querySelector('imp-popup:is(.is-open, .is-leaving):not([hidden])')
  ) {
    host.style.removeProperty('--imp-widget-z');
    managedFloatingHosts.delete(host);
  }
}

function pruneOpenPopupStack(): void {
  for (let i = openPopupStack.length - 1; i >= 0; i--) {
    const entry = openPopupStack[i];
    if (!entry.isConnected || !entry.isOpen()) {
      openPopupStack.splice(i, 1);
    }
  }
}

function wantsBackgroundInert(popup: ImpPopup): boolean {
  const cfg = popup.config;
  if (!cfg) return true;
  if (cfg.inertBackground === false) return false;
  return cfg.variant !== 'popover';
}

function isMobileSheetEnabled(cfg: PopupConfig): boolean {
  if (cfg.topLayer || cfg.variant === 'popover') return false;
  if (typeof cfg.mobileSheet === 'boolean') return cfg.mobileSheet;
  return cfg.variant === 'drawer' || cfg.variant === 'sheet';
}

/**
 * Return connected, open `<imp-popup>` overlays in strict bottom-to-top LIFO order.
 * @return {!Array<!ImpPopup>} Active popup stack snapshot.
 */
export function getOpenPopupStack(): readonly ImpPopup[] {
  pruneOpenPopupStack();
  return openPopupStack.slice();
}

/**
 * Return the topmost connected, open `<imp-popup>` overlay, or null when empty.
 * @return {?ImpPopup} Topmost open popup.
 */
export function getTopOpenPopup(): ImpPopup | null {
  pruneOpenPopupStack();
  if (openPopupStack.length > 0) {
    return openPopupStack[openPopupStack.length - 1];
  }
  if (typeof document === 'undefined') return null;
  const fallback = document.querySelectorAll<ImpPopup>('imp-popup.is-open:not([hidden])');
  return fallback.length > 0 ? fallback[fallback.length - 1] : null;
}

/**
 * Dismiss the topmost Escape-closeable `<imp-popup>` in LIFO order, honoring `onBeforeEsc`.
 * @return {boolean} True when an open popup consumed the dismissal.
 */
export function dismissTopPopup(): boolean {
  const top = getTopOpenPopup();
  if (!top || top.config?.closeOnEsc === false) return false;
  if (
    typeof top.config?.onBeforeEsc === 'function' &&
    top.config.onBeforeEsc() === true
  ) {
    return true;
  }
  top.close();
  return true;
}

interface PopoverCapableElement extends HTMLElement {
  popover: string | null;
  showPopover: () => void;
  hidePopover: () => void;
}

/**
 * Return true when `el` exposes the HTML Popover API (`showPopover`/`hidePopover`).
 * @param {!HTMLElement} el Candidate element.
 * @return {boolean} Whether the element supports manual popover methods.
 */
function supportsPopover(el: HTMLElement): el is PopoverCapableElement {
  return (
    typeof (el as { showPopover?: unknown }).showPopover === 'function' &&
    typeof (el as { hidePopover?: unknown }).hidePopover === 'function'
  );
}

/**
 * Promote active toast containers into the native browser Top Layer whenever a
 * `topLayer` popup (e.g. Feedback) is open or exiting so feedback toasts paint
 * above the Feedback backdrop; demote them back once all top-layer popups hide.
 */
export function syncTopLayerToasts(): void {
  if (typeof document === 'undefined') return;
  const hasTopLayerPopup =
    openPopupStack.some((p) => p.isConnected && Boolean(p.config?.topLayer)) ||
    Boolean(
      document.querySelector(
        'imp-popup[popover]:is(.is-open, .is-leaving):not([hidden])',
      ),
    );
  const containers = document.querySelectorAll<HTMLElement>(
    '#floatingLayer [data-widget-kind="toast"], #toastLayer, #imp-toast-stack',
  );
  for (const el of Array.from(containers)) {
    if (hasTopLayerPopup) {
      if (!supportsPopover(el)) continue;
      try {
        if (el.getAttribute('popover') !== 'manual') {
          el.setAttribute('popover', 'manual');
        }
        if (el.matches(':popover-open')) {
          el.hidePopover();
        }
        el.showPopover();
      } catch {
        // Ignore if detached or environment lacks Popover API support.
      }
    } else if (el.hasAttribute('popover')) {
      try {
        if (supportsPopover(el) && el.matches(':popover-open')) {
          el.hidePopover();
        }
      } catch {
        // Ignore.
      }
      el.removeAttribute('popover');
    }
  }
}

/** Synchronize Z-layer order and `inert` state across `openPopupStack` so stacked overlays stay LIFO-ordered and interactive. */
function syncOpenPopupInert(): void {
  if (typeof document === 'undefined' || !document.body) return;
  for (const node of managedInertNodes) {
    if (node && node.isConnected) {
      node.inert = false;
      node.removeAttribute('inert');
    }
  }
  managedInertNodes.clear();

  pruneOpenPopupStack();

  const activeHostZ = new Map<HTMLElement, number>();
  for (let i = 0; i < openPopupStack.length; i++) {
    const entry = openPopupStack[i];
    const isTopLayer = Boolean(entry.config?.topLayer);
    const z = isTopLayer
      ? TOP_LAYER_MODAL_Z
      : Math.min(MAX_MODAL_Z, BASE_MODAL_Z + i * 2);
    entry.style.setProperty('--imp-popup-z', String(z));
    entry.dataset.stackIndex = String(i);
    const floatingHost = entry.closest<HTMLElement>('.tmux-floating-widget');
    if (floatingHost) {
      const prevZ = activeHostZ.get(floatingHost) ?? 0;
      if (z > prevZ) activeHostZ.set(floatingHost, z);
    }
  }
  for (const host of Array.from(managedFloatingHosts)) {
    if (!activeHostZ.has(host)) {
      clearSettledFloatingHostZ(host);
    }
  }
  for (const [host, z] of activeHostZ) {
    host.style.setProperty('--imp-widget-z', String(z));
    managedFloatingHosts.add(host);
  }

  let top: ImpPopup | null = null;
  for (let i = openPopupStack.length - 1; i >= 0; i--) {
    if (wantsBackgroundInert(openPopupStack[i])) {
      top = openPopupStack[i];
      break;
    }
  }
  if (!top) return;
  const markInert = (node: HTMLElement): void => {
    if (node.hasAttribute('inert')) return;
    node.inert = true;
    managedInertNodes.add(node);
  };
  const isToastContainer = (el: HTMLElement): boolean =>
    el.id === 'imp-toast-stack' ||
    el.classList.contains('tmux-toast-layer') ||
    el.dataset.widgetKind === 'toast';

  const markSiblingsInert = (container: HTMLElement, target: HTMLElement): void => {
    for (const child of Array.from(container.children)) {
      if (!(child instanceof HTMLElement)) continue;
      if (child === target || isToastContainer(child)) continue;
      if (child.contains(target)) {
        markSiblingsInert(child, target);
      } else {
        markInert(child);
      }
    }
  };

  const hasOuterModalUnderneath = openPopupStack.some((p) => {
    if (p === top) return false;
    for (const bodyChild of Array.from(document.body.children)) {
      if (
        bodyChild instanceof HTMLElement &&
        bodyChild.contains(top) &&
        !bodyChild.contains(p)
      ) {
        return true;
      }
    }
    return false;
  });

  const topInFloatingLayer = Boolean(
    top.closest('#floatingLayer, .tmux-floating-layer'),
  );
  for (const bodyChild of Array.from(document.body.children)) {
    if (!(bodyChild instanceof HTMLElement)) continue;
    if (bodyChild === top || isToastContainer(bodyChild)) continue;
    if (bodyChild.contains(top)) {
      if (
        topInFloatingLayer ||
        hasOuterModalUnderneath ||
        openPopupStack.length > 1
      ) {
        markSiblingsInert(bodyChild, top);
      }
    } else {
      markInert(bodyChild);
    }
  }
}

const POPUP_FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

function isVisibleFocusable(el: HTMLElement): boolean {
  if (el.hasAttribute('hidden') || el.getAttribute('aria-hidden') === 'true') {
    return false;
  }
  if (el.closest('[hidden], [aria-hidden="true"]')) return false;
  const style =
    typeof window !== 'undefined' && window.getComputedStyle
      ? window.getComputedStyle(el)
      : null;
  if (style && (style.display === 'none' || style.visibility === 'hidden')) {
    return false;
  }
  return true;
}

/**
 * Return visible, focusable elements inside a dialog container.
 * @param {!HTMLElement} root Dialog card element.
 * @return {!Array<!HTMLElement>} Ordered focusable elements.
 */
export function popupFocusables(root: HTMLElement): HTMLElement[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>(POPUP_FOCUSABLE_SELECTOR),
  ).filter(isVisibleFocusable);
}

/**
 * Create a 1.75px-stroke SVG close icon.
 * @return {!SVGSVGElement} Close icon SVG element.
 */
function makeCloseIconSvg(): SVGSVGElement {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', '16');
  svg.setAttribute('height', '16');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  p.setAttribute('d', 'M18 6 6 18M6 6l12 12');
  svg.appendChild(p);
  return svg;
}

/**
 * Compute and apply origin-aware CSS `--transform-origin` / `transformOrigin` on a popover
 * relative to its trigger element so open/close scale emanates from the anchor.
 * @param {?HTMLElement=} popover Floating popover or dialog card element.
 * @param {?HTMLElement=} anchor Trigger element that opened the popover.
 */
export function setPopoverOrigin(
  popover: HTMLElement | null | undefined,
  anchor?: HTMLElement | null,
): void {
  if (!popover) return;
  if (!anchor || !anchor.isConnected) {
    popover.style.setProperty('--transform-origin', 'center');
    popover.style.transformOrigin = 'center';
    return;
  }
  const pr = popover.getBoundingClientRect();
  const ar = anchor.getBoundingClientRect();
  if (pr.width <= 0 || pr.height <= 0) {
    popover.style.setProperty('--transform-origin', 'top center');
    popover.style.transformOrigin = 'top center';
    return;
  }
  const cx = ar.left + ar.width / 2 - pr.left;
  const cy = ar.top + ar.height / 2 - pr.top;
  const ox = Math.round(Math.max(0, Math.min(pr.width, cx)));
  const oy = Math.round(Math.max(0, Math.min(pr.height, cy)));
  const val = `${ox}px ${oy}px`;
  popover.style.setProperty('--transform-origin', val);
  popover.style.transformOrigin = val;
}

/** Accessible modal / drawer / sheet / popover custom element (`<imp-popup>`). */
export class ImpPopup extends HTMLElement {
  private _built = false;
  private _open = true;
  private _cfg: PopupConfig = {};
  private _previousFocus: HTMLElement | null = null;
  private _previousSelector: string | null = null;
  private _winAbort: AbortController | null = null;
  private _hdrObserver: ResizeObserver | null = null;
  private _sheetDrag: SheetDragHandle | null = null;
  private _dismissPromise: Promise<void> | null = null;
  private _titleId = `imp-popup-title-${++impPopupSeq}`;
  bodyEl: HTMLDivElement | null = null;
  cardEl: HTMLDivElement | null = null;

  private _capturePreviousFocus(el: Element | null): void {
    if (!(el instanceof HTMLElement) || this.contains(el)) return;
    if (typeof document !== 'undefined' && (el === document.body || el === document.documentElement)) {
      return;
    }
    this._previousFocus = el;
    this._previousSelector = null;
    if (el.id) {
      this._previousSelector = `#${CSS.escape(el.id)}`;
    } else if (el.dataset.attId) {
      this._previousSelector = `[data-att-id="${CSS.escape(el.dataset.attId)}"]`;
    } else if (el.classList.contains('imp-md-att-img-btn')) {
      const postId = el.closest<HTMLElement>('[data-post-id]')?.dataset.postId;
      this._previousSelector = postId
        ? `[data-post-id="${CSS.escape(postId)}"] .imp-md-att-img-btn`
        : 'imp-feed .imp-md-att-img-btn';
    } else if (el.dataset.action) {
      const paneId = el.closest<HTMLElement>('#stage .pane[data-pane-id]')?.dataset.paneId;
      this._previousSelector = paneId
        ? `#stage .pane[data-pane-id="${CSS.escape(paneId)}"] [data-action="${CSS.escape(el.dataset.action)}"]`
        : `[data-action="${CSS.escape(el.dataset.action)}"]`;
    } else if (el.hasAttribute('data-onboarding-pill-open')) {
      this._previousSelector = '[data-onboarding-pill-open]';
    } else if (el.hasAttribute('data-aux-toggle')) {
      this._previousSelector = '[data-aux-toggle]';
    } else if (el.hasAttribute('data-inbox-toggle')) {
      this._previousSelector = '[data-inbox-toggle]';
    } else if (el.hasAttribute('data-branch-toggle')) {
      this._previousSelector = '[data-branch-toggle]';
    } else if (el.hasAttribute('data-friction-toggle')) {
      this._previousSelector = '[data-friction-toggle]';
    }
  }

  /** Return true when this overlay is currently presented as a bottom sheet. */
  isSheetPresentation(): boolean {
    if (this._cfg.variant === 'sheet') return true;
    if (!isMobileSheetEnabled(this._cfg)) return false;
    return typeof window !== 'undefined' && window.innerWidth <= MOBILE_SHEET_MAX_WIDTH;
  }

  private _syncDrawerTopOffset(): void {
    if (typeof document === 'undefined' || this._cfg.variant !== 'drawer') {
      this.style.removeProperty('--imp-drawer-top');
      return;
    }
    const hdr = document.querySelector<HTMLElement>('.app > header');
    const hdrBottom = hdr ? Math.max(0, Math.ceil(hdr.getBoundingClientRect().bottom)) : 0;
    this.style.setProperty('--imp-drawer-top', `${hdrBottom}px`);
  }

  private _animateCardEnter(): void {
    if (!this.cardEl) return;
    if (this.dataset.motionPreset === 'pop') {
      void animateEnter(this.cardEl, 'pop');
      return;
    }
    if (this.isSheetPresentation()) {
      if (this._cfg.variant === 'drawer') {
        void animateEnter(this.cardEl, 'sheet', {
          keyframes: [
            {opacity: 1, transform: 'translate3d(0, 36px, 0)'},
            {opacity: 1, transform: 'translate3d(0, 0, 0)'},
          ],
        });
        return;
      }
      void animateEnter(this.cardEl, 'sheet');
      return;
    }
    if (this._cfg.variant === 'drawer') {
      void animateEnter(this.cardEl, 'drawer', {
        direction: this._cfg.side === 'left' ? 'left' : 'right',
      });
      return;
    }
    void animateEnter(this.cardEl, 'modal');
  }

  private _animateCardDismiss(dragOffsetPx?: number): Promise<{finished: boolean; cancelled: boolean}> {
    if (!this.cardEl) {
      return Promise.resolve({finished: true, cancelled: false});
    }
    if (this.dataset.motionPreset === 'pop' && !(typeof dragOffsetPx === 'number' && dragOffsetPx > 0)) {
      return animateDismiss(this.cardEl, 'pop');
    }
    if (this.isSheetPresentation()) {
      if (typeof dragOffsetPx === 'number' && dragOffsetPx > 0) {
        const sheetH = Math.max(
          dragOffsetPx + 64,
          Math.round(this.cardEl.getBoundingClientRect().height || 320),
        );
        return animateDismiss(this.cardEl, 'sheet', undefined, {
          keyframes: [
            {opacity: 1, transform: `translate3d(0, ${dragOffsetPx.toFixed(1)}px, 0)`},
            {opacity: this._cfg.variant === 'drawer' ? 1 : 0, transform: `translate3d(0, ${sheetH}px, 0)`},
          ],
        });
      }
      if (this._cfg.variant === 'drawer') {
        return animateDismiss(this.cardEl, 'sheet', undefined, {
          keyframes: [
            {opacity: 1, transform: 'translate3d(0, 0, 0)'},
            {opacity: 1, transform: 'translate3d(0, 44px, 0)'},
          ],
        });
      }
      return animateDismiss(this.cardEl, 'sheet');
    }
    if (this._cfg.variant === 'drawer') {
      return animateDismiss(this.cardEl, 'drawer', undefined, {
        direction: this._cfg.side === 'left' ? 'left' : 'right',
      });
    }
    return animateDismiss(this.cardEl, 'modal');
  }

  private _promoteTopLayer(): void {
    if (!this._cfg.topLayer) return;
    if (this.getAttribute('popover') !== 'manual') {
      this.setAttribute('popover', 'manual');
    }
    if (!this.isConnected || !supportsPopover(this)) return;
    try {
      if (this.matches(':popover-open')) {
        this.hidePopover();
      }
      this.showPopover();
    } catch {
      // Ignore if environment lacks Popover API support.
    }
  }

  private _demoteTopLayer(): void {
    if (!supportsPopover(this)) return;
    try {
      if (this.matches(':popover-open')) {
        this.hidePopover();
      }
    } catch {
      // Ignore.
    }
  }

  connectedCallback(): void {
    if (!this._built) this.render();
    else {
      this._bindListeners();
      this._bindSheetDrag();
    }
    if (this._open) {
      if (!this._previousFocus) {
        if (this._cfg.focusTrigger) {
          this._capturePreviousFocus(this._cfg.focusTrigger);
        } else if (typeof document !== 'undefined') {
          this._capturePreviousFocus(document.activeElement);
        }
      }
      this.removeAttribute('hidden');
      this.classList.remove('is-leaving');
      this.classList.add('is-open');
      this._setBackgroundInert(true);
      this._promoteTopLayer();
      syncTopLayerToasts();
      this._syncDrawerTopOffset();
      this._applyOrigin();
      if (this._cfg.variant !== 'drawer') {
        void animateEnter(this, 'scrim');
      }
      this._animateCardEnter();
      if (!openPopupStack.length || openPopupStack[openPopupStack.length - 1] === this) {
        this.focusInitial();
      }
    }
  }

  disconnectedCallback(): void {
    const wasOpen = this._open;
    this._open = false;
    this._winAbort?.abort();
    this._winAbort = null;
    this._hdrObserver?.disconnect();
    this._hdrObserver = null;
    this._sheetDrag?.destroy();
    this._sheetDrag = null;
    cancelMotion(this);
    if (this.cardEl) cancelMotion(this.cardEl);
    this._demoteTopLayer();
    this._setBackgroundInert(false);
    this.style.removeProperty('--imp-popup-z');
    delete this.dataset.stackIndex;
    syncTopLayerToasts();
    if (wasOpen) {
      this._restorePreviousFocus();
    }
  }

  set config(cfg: PopupConfig) {
    const wasOpen = this._built && this._open;
    this._cfg = cfg ? {...cfg} : {};
    this._open = this._cfg.open !== false;
    if (wasOpen && !this._open && this.isConnected) {
      this._demoteTopLayer();
      this._setBackgroundInert(false);
      syncTopLayerToasts();
    }
    if (this._open && !this._previousFocus) {
      if (this._cfg.focusTrigger) {
        this._capturePreviousFocus(this._cfg.focusTrigger);
      } else if (typeof document !== 'undefined') {
        this._capturePreviousFocus(document.activeElement);
      }
    }
    this.render();
  }

  get config(): PopupConfig {
    return this._cfg;
  }

  isOpen(): boolean {
    return this._open;
  }

  waitForClose(): Promise<void> {
    return this._dismissPromise ?? Promise.resolve();
  }

  open(anchor?: HTMLElement | null, focusTrigger?: HTMLElement | null): void {
    if (anchor !== undefined) this._cfg.anchor = anchor;
    if (focusTrigger !== undefined) this._cfg.focusTrigger = focusTrigger;
    if (!this._built) this.render();
    const wasAlreadyOpen = this._open && this.classList.contains('is-open');
    if (!wasAlreadyOpen) {
      cancelMotion(this);
      if (this.cardEl) cancelMotion(this.cardEl);
    }
    this._dismissPromise = null;
    if (focusTrigger) {
      this._capturePreviousFocus(focusTrigger);
    } else if (!this._previousFocus) {
      if (this._cfg.focusTrigger) {
        this._capturePreviousFocus(this._cfg.focusTrigger);
      } else if (typeof document !== 'undefined') {
        this._capturePreviousFocus(document.activeElement);
      }
    }
    this._open = true;
    this._cfg.open = true;
    this.removeAttribute('hidden');
    this.classList.remove('is-leaving');
    this.classList.add('is-open');
    this._setBackgroundInert(true);
    this._promoteTopLayer();
    syncTopLayerToasts();
    this._syncDrawerTopOffset();
    this._applyOrigin();
    if (!wasAlreadyOpen) {
      if (this._cfg.variant !== 'drawer') {
        void animateEnter(this, 'scrim');
      }
      this._animateCardEnter();
    }
    if (!openPopupStack.length || openPopupStack[openPopupStack.length - 1] === this) {
      if (!wasAlreadyOpen || (typeof document !== 'undefined' && !this.contains(document.activeElement))) {
        this.focusInitial();
      }
    }
  }

  close(): void {
    this._closeInternal();
  }

  private _closeInternal(dragOffsetPx?: number): void {
    if (!this._open && !this.classList.contains('is-open')) return;
    this._open = false;
    this._cfg.open = false;
    this._sheetDrag?.cancel();
    this.classList.remove('is-open');
    if (this.isConnected) this.classList.add('is-leaving');
    const savedSel = this._cfg.restoreFocus === false ? null : this._previousSelector;
    this._setBackgroundInert(false);
    this._restorePreviousFocus();
    const floatingHost = this.closest<HTMLElement>('.tmux-floating-widget');
    if (this.isConnected) {
      const p1 =
        this._cfg.variant === 'drawer'
          ? Promise.resolve({finished: true, cancelled: false})
          : animateDismiss(this, 'scrim');
      const p2 = this._animateCardDismiss(dragOffsetPx);
      this._dismissPromise = Promise.all([p1, p2]).then(([r1, r2]) => {
        if (!this._open && !r1.cancelled && !r2.cancelled) {
          this.classList.remove('is-leaving');
          this.setAttribute('hidden', 'hidden');
          this.style.removeProperty('--imp-popup-z');
          delete this.dataset.stackIndex;
          clearSettledFloatingHostZ(floatingHost);
          this._demoteTopLayer();
          syncTopLayerToasts();
        }
      });
    } else {
      this.classList.remove('is-leaving');
      this.setAttribute('hidden', 'hidden');
      this.style.removeProperty('--imp-popup-z');
      delete this.dataset.stackIndex;
      clearSettledFloatingHostZ(floatingHost);
      this._demoteTopLayer();
      syncTopLayerToasts();
      this._dismissPromise = Promise.resolve();
    }
    if (typeof this._cfg.onClose === 'function') this._cfg.onClose();
    else this.dispatchEvent(new CustomEvent('imp-close', {bubbles: true}));
    if (
      savedSel &&
      typeof document !== 'undefined' &&
      (!document.activeElement || document.activeElement === document.body)
    ) {
      const fallback = document.querySelector<HTMLElement>(savedSel);
      if (
        fallback &&
        fallback.isConnected &&
        !this.contains(fallback) &&
        !fallback.hasAttribute('hidden') &&
        !fallback.closest('[inert], [hidden]')
      ) {
        fallback.focus({preventScroll: true});
      }
    }
  }

  private _setBackgroundInert(enable: boolean): void {
    if (typeof document === 'undefined' || !document.body) return;
    if (enable) {
      if (!this.isConnected) return;
      const existingIdx = openPopupStack.indexOf(this);
      if (existingIdx !== -1) openPopupStack.splice(existingIdx, 1);
      if (this._cfg.topLayer) {
        openPopupStack.push(this);
      } else {
        const topIdx = openPopupStack.findIndex((p) => Boolean(p.config?.topLayer));
        if (topIdx >= 0) openPopupStack.splice(topIdx, 0, this);
        else openPopupStack.push(this);
      }
      syncOpenPopupInert();
      return;
    }
    const idx = openPopupStack.indexOf(this);
    if (idx !== -1) {
      openPopupStack.splice(idx, 1);
    }
    delete this.dataset.stackIndex;
    syncOpenPopupInert();
  }

  focusInitial(): void {
    if (!this._open || !this.isConnected || !this.cardEl) return;
    const isEligible = (el: HTMLElement | null): el is HTMLElement =>
      Boolean(
        el &&
          !el.hasAttribute('hidden') &&
          el.getAttribute('aria-hidden') !== 'true' &&
          !el.closest('[hidden], [aria-hidden="true"]') &&
          el.style.display !== 'none' &&
          el.style.visibility !== 'hidden',
      );
    const auto = this.cardEl.querySelector<HTMLElement>('[autofocus]');
    if (isEligible(auto)) {
      auto.focus({preventScroll: true});
      if (typeof document === 'undefined' || document.activeElement === auto) return;
    }
    for (const el of Array.from(this.cardEl.querySelectorAll<HTMLElement>(POPUP_FOCUSABLE_SELECTOR))) {
      if (!isEligible(el)) continue;
      el.focus({preventScroll: true});
      if (typeof document === 'undefined' || document.activeElement === el) return;
    }
    this.cardEl.focus({preventScroll: true});
  }

  private _applyOrigin(): void {
    if (!this.cardEl) return;
    if (this._cfg.variant === 'drawer' || this._cfg.variant === 'sheet') {
      this.cardEl.style.removeProperty('--transform-origin');
      this.cardEl.style.transformOrigin = '';
      return;
    }
    if (this._cfg.anchor) {
      setPopoverOrigin(this.cardEl, this._cfg.anchor);
    } else {
      this.cardEl.style.setProperty('--transform-origin', 'center');
      this.cardEl.style.transformOrigin = 'center';
    }
  }

  private _restorePreviousFocus(): void {
    const prev = this._previousFocus;
    const sel = this._previousSelector;
    this._previousFocus = null;
    this._previousSelector = null;
    this._cfg.focusTrigger = null;
    if (this._cfg.restoreFocus === false) {
      return;
    }
    const isEligible = (el: HTMLElement | null): el is HTMLElement =>
      Boolean(
        el &&
          el.isConnected &&
          !this.contains(el) &&
          !el.hasAttribute('hidden') &&
          !el.closest('[inert], [hidden]'),
      );
    let target: HTMLElement | null = isEligible(prev) ? prev : null;
    if (!target && sel && typeof document !== 'undefined') {
      const candidate = document.querySelector<HTMLElement>(sel);
      if (isEligible(candidate)) {
        target = candidate;
      }
    }
    if (target) {
      const focusTarget =
        target.tagName === 'IMP-BUTTON'
          ? target.querySelector<HTMLElement>('button:not([disabled])') || target
          : target;
      focusTarget.focus({preventScroll: true});
      if (typeof document === 'undefined' || document.activeElement === focusTarget) {
        return;
      }
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          if (
            focusTarget.isConnected &&
            !focusTarget.hasAttribute('hidden') &&
            !focusTarget.closest('[inert], [hidden]')
          ) {
            focusTarget.focus({preventScroll: true});
          }
        });
        return;
      }
    }
    const nextTop = getTopOpenPopup();
    if (
      nextTop &&
      nextTop !== this &&
      (typeof document === 'undefined' || !nextTop.contains(document.activeElement))
    ) {
      nextTop.focusInitial();
    }
  }

  private _bindSheetDrag(): void {
    this._sheetDrag?.destroy();
    this._sheetDrag = null;
    if (typeof window === 'undefined' || !this.cardEl) return;
    if (this._cfg.sheetDrag === false) return;
    if (this._cfg.variant !== 'sheet' && !isMobileSheetEnabled(this._cfg)) return;
    this._sheetDrag = attachSheetDrag({
      surface: this.cardEl,
      getSheet: () => this.cardEl,
      getScrim: () => (this._cfg.variant === 'drawer' ? null : this),
      isEnabled: () =>
        this._open &&
        this.isConnected &&
        this._cfg.sheetDrag !== false &&
        this.isSheetPresentation() &&
        getTopOpenPopup() === this,
      onDismiss: (offsetPx) => this._closeInternal(offsetPx),
    });
  }

  private _bindListeners(): void {
    this._winAbort?.abort();
    this._hdrObserver?.disconnect();
    this._hdrObserver = null;
    if (typeof window === 'undefined') {
      this._winAbort = null;
      return;
    }
    this._winAbort = new AbortController();
    window.addEventListener(
      'resize',
      () => {
        if (this._open && this.isConnected) this._syncDrawerTopOffset();
      },
      {signal: this._winAbort.signal},
    );
    if (
      this._cfg.variant === 'drawer' &&
      typeof document !== 'undefined' &&
      typeof ResizeObserver !== 'undefined'
    ) {
      const hdr = document.querySelector<HTMLElement>('.app > header');
      if (hdr) {
        this._hdrObserver = new ResizeObserver(() => {
          if (this._open && this.isConnected) this._syncDrawerTopOffset();
        });
        this._hdrObserver.observe(hdr);
      }
    }
    window.addEventListener(
      'keydown',
      (e: KeyboardEvent) => {
        if (!this._open || !this.isConnected) return;
        if (getTopOpenPopup() !== this) return;
        if (
          e.key === 'Escape' &&
          !e.defaultPrevented &&
          this._cfg.closeOnEsc !== false
        ) {
          if (
            this.querySelector(TRANSIENT_POPOVER_SELECTOR) ||
            hasActiveGlobalMenu(this)
          ) {
            return;
          }
          e.preventDefault();
          e.stopPropagation();
          dismissTopPopup();
          return;
        }
        if (e.key === 'Tab' && this._cfg.trapFocus !== false && this.cardEl) {
          const items = popupFocusables(this.cardEl);
          if (!items.length) {
            e.preventDefault();
            this.cardEl.focus({preventScroll: true});
            return;
          }
          const first = items[0];
          const last = items[items.length - 1];
          const active = document.activeElement;
          if (!this.cardEl.contains(active)) {
            e.preventDefault();
            (e.shiftKey ? last : first).focus({preventScroll: true});
          } else if (e.shiftKey && active === first) {
            e.preventDefault();
            last.focus({preventScroll: true});
          } else if (!e.shiftKey && active === last) {
            e.preventDefault();
            first.focus({preventScroll: true});
          }
        }
      },
      {signal: this._winAbort.signal},
    );
  }

  render(): void {
    this._built = true;
    this._sheetDrag?.destroy();
    this._sheetDrag = null;
    const cfg = this._cfg || {};
    if (cfg.open === false) this._open = false;
    this.innerHTML = '';

    this.classList.add('imp-popup-backdrop');
    this.classList.remove(
      'is-modal',
      'is-danger',
      'is-popover',
      'is-drawer',
      'is-sheet',
      'is-flush-body',
    );
    this.dataset.variant = cfg.variant || 'modal';
    if (cfg.variant) this.classList.add(`is-${cfg.variant}`);
    if (cfg.flushBody) this.classList.add('is-flush-body');
    if (cfg.variant === 'drawer') {
      this.dataset.side = cfg.side === 'left' ? 'left' : 'right';
    } else {
      delete this.dataset.side;
    }
    const mobileSheet = isMobileSheetEnabled(cfg);
    if (mobileSheet) {
      this.dataset.mobileSheet = '1';
    } else {
      delete this.dataset.mobileSheet;
    }
    if (cfg.className) {
      for (const token of cfg.className.split(/\s+/).filter(Boolean)) {
        this.classList.add(token);
      }
    }
    this.classList.toggle('is-open', this._open);
    this._syncDrawerTopOffset();
    if (!this._open) {
      this.setAttribute('hidden', 'hidden');
    } else {
      this.removeAttribute('hidden');
    }
    const hadPopoverAttr = this.hasAttribute('popover');
    if (cfg.topLayer) {
      if (this.getAttribute('popover') !== 'manual') {
        this.setAttribute('popover', 'manual');
      }
    } else if (hadPopoverAttr) {
      this._demoteTopLayer();
      this.removeAttribute('popover');
    }
    if (cfg.id) this.id = cfg.id;

    this.setAttribute('role', 'dialog');
    this.setAttribute('aria-modal', 'true');
    if (cfg.hideHeader) {
      this.removeAttribute('aria-labelledby');
      this.setAttribute('aria-label', cfg.ariaLabel || cfg.title || 'Dialog');
    } else {
      this.removeAttribute('aria-label');
      this.setAttribute('aria-labelledby', this._titleId);
    }

    this.onpointerdown = (e: PointerEvent) => {
      if (cfg.closeOnBackdrop !== false && e.target === this) {
        triggerFeedbackFromBackdropEvent(e);
      }
    };

    this.onmousedown = (e: MouseEvent) => {
      if (cfg.closeOnBackdrop !== false && e.target === this) {
        triggerFeedbackFromBackdropEvent(e);
      }
    };

    this.onclick = (e: MouseEvent) => {
      if (cfg.closeOnBackdrop !== false && e.target === this) {
        if (triggerFeedbackFromBackdropEvent(e)) return;
        this.close();
      }
    };

    const card = document.createElement('div');
    card.className = `imp-popup-card${cfg.cardClassName ? ` ${cfg.cardClassName}` : ''}`;
    if (cfg.cardId) card.id = cfg.cardId;
    card.tabIndex = -1;
    if (cfg.width) card.style.setProperty('--imp-popup-width', cfg.width);
    if (cfg.height) card.style.setProperty('--imp-popup-height', cfg.height);

    if (cfg.sheetDrag !== false && (cfg.variant === 'sheet' || mobileSheet)) {
      const handle = document.createElement('div');
      handle.className = 'imp-popup-sheet-handle';
      handle.dataset.sheetHandle = '1';
      handle.setAttribute('aria-hidden', 'true');
      const pill = document.createElement('span');
      pill.className = 'imp-popup-sheet-pill';
      handle.appendChild(pill);
      card.appendChild(handle);
    }

    const body = document.createElement('div');
    body.className = 'imp-popup-body';
    if (cfg.content instanceof Node) body.appendChild(cfg.content);

    if (!cfg.hideHeader) {
      const hdr = document.createElement('div');
      hdr.className = 'imp-popup-hdr';
      const ttl = document.createElement('span');
      ttl.id = this._titleId;
      ttl.className = 'imp-popup-title';
      ttl.textContent = cfg.title || 'Dialog';
      const sp = document.createElement('span');
      sp.className = 'imp-spacer';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-popup-close imp-btn';
      btn.setAttribute('aria-label', 'Close dialog');
      btn.title = 'Close (Esc)';
      btn.appendChild(makeCloseIconSvg());
      btn.onclick = () => this.close();
      hdr.append(ttl, sp);
      if (Array.isArray(cfg.headerActions)) {
        for (const act of cfg.headerActions) {
          if (act instanceof Node) hdr.appendChild(act);
        }
      }
      hdr.appendChild(btn);
      card.append(hdr, body);
    } else {
      card.append(body);
    }

    this.appendChild(card);
    this.cardEl = card;
    this.bodyEl = body;
    this._bindListeners();
    this._bindSheetDrag();
    this._syncDrawerTopOffset();
    this._applyOrigin();
    if (this._open && this.isConnected) {
      this._setBackgroundInert(true);
      if (cfg.topLayer) {
        this._promoteTopLayer();
        syncTopLayerToasts();
      } else if (hadPopoverAttr) {
        syncTopLayerToasts();
      }
      if (!openPopupStack.length || openPopupStack[openPopupStack.length - 1] === this) {
        this.focusInitial();
      }
    } else if (!cfg.topLayer && hadPopoverAttr) {
      syncTopLayerToasts();
    }
  }
}

/**
 * Create an accessible modal or popover dialog element.
 * @param {!Object} cfg Popup configuration.
 * @return {!ImpPopup} Popup dialog custom element.
 */
export function createPopup(cfg: PopupConfig): ImpPopup {
  const el = document.createElement('imp-popup') as ImpPopup;
  el.config = cfg;
  return el;
}
