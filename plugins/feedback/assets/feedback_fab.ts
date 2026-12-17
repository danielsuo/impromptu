const FEEDBACK_FAB_STYLE_ID = 'imp-feedback-fab-css';
const FEEDBACK_FAB_MIN_WIDTH = 44;
const FEEDBACK_FAB_HEIGHT = 32;
const FEEDBACK_FAB_FALLBACK_WIDTH = 44;
const FEEDBACK_FAB_MARGIN = 12;
const FEEDBACK_FAB_DRAG_THRESHOLD = 6;
const DEFAULT_FAB_POS_KEY = 'impromptu.feedbackFabPos';
const MODAL_OPEN_SELECTOR =
  'imp-popup.is-open, .imp-popup-backdrop.is-open, .w-fb-veil.is-open, .w-omni-backdrop, [role="dialog"][aria-modal="true"]:not(imp-popup):not(.imp-popup-backdrop):not(.w-fb-veil):not([hidden])';
const BUG_SVG_NS = 'http://www.w3.org/2000/svg';

const BUG_ICON_PATHS: ReadonlyArray<{ d: string; cls: string }> = [
  { d: 'm8 2 1.88 1.88', cls: 'imp-bug-ant imp-bug-ant-l' },
  { d: 'M14.12 3.88 16 2', cls: 'imp-bug-ant imp-bug-ant-r' },
  { d: 'M9 7.13v-1a3.003 3.003 0 1 1 6 0v1', cls: 'imp-bug-body imp-bug-head' },
  {
    d: 'M12 20c-3.3 0-6-2.7-6-6v-3a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v3c0 3.3-2.7 6-6 6',
    cls: 'imp-bug-body imp-bug-shell',
  },
  { d: 'M12 20v-9', cls: 'imp-bug-body imp-bug-spine' },
  { d: 'M6.53 9C4.6 8.8 3 7.1 3 5', cls: 'imp-bug-leg imp-bug-leg-l1' },
  { d: 'M6 13H2', cls: 'imp-bug-leg imp-bug-leg-l2' },
  { d: 'M3 21c0-2.1 1.7-3.9 3.8-4', cls: 'imp-bug-leg imp-bug-leg-l3' },
  { d: 'M20.97 5c0 2.1-1.6 3.8-3.5 4', cls: 'imp-bug-leg imp-bug-leg-r1' },
  { d: 'M22 13h-4', cls: 'imp-bug-leg imp-bug-leg-r2' },
  { d: 'M17.2 17c2.1.1 3.8 1.9 3.8 4', cls: 'imp-bug-leg imp-bug-leg-r3' },
];

const FEEDBACK_FAB_CSS = `@layer components {
  .imp-fb-fab {
    width: auto;
    min-width: ${FEEDBACK_FAB_MIN_WIDTH}px;
    height: ${FEEDBACK_FAB_HEIGHT}px;
    min-height: ${FEEDBACK_FAB_HEIGHT}px;
    border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid color-mix(in oklch, var(--accent) 42%, transparent);
    background: color-mix(in oklch, var(--accent) 10%, var(--imp-surface-base, var(--surface)));
    color: var(--fg);
    box-shadow: var(--shadow-pane);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    cursor: grab;
    touch-action: none;
    user-select: none;
    padding: 0 12px;
    font: 600 12.5px/1 var(--imp-font-sans, ui-sans-serif, system-ui, sans-serif);
    letter-spacing: 0.01em;
    white-space: nowrap;
  }
  .imp-fb-fab-label {
    line-height: 1;
  }
  .imp-fb-fab:not(.is-floating) {
    cursor: pointer;
    touch-action: manipulation;
    box-shadow: none;
    min-width: 28px;
    height: 28px;
    min-height: 28px;
    padding: 0 8px;
    border-radius: var(--imp-radius-sm, 6px);
  }
  @media (max-width: 1100px) {
    header .imp-fb-fab:not(.is-floating) .imp-fb-fab-label {
      display: none;
    }
    header .imp-fb-fab:not(.is-floating) {
      width: 32px;
      min-width: 32px;
      padding: 0;
    }
  }
  @media (max-width: 768px), (pointer: coarse) {
    header .imp-fb-fab:not(.is-floating) {
      width: 44px;
      min-width: 44px;
      height: 44px;
      min-height: 44px;
      padding: 0;
    }
    .imp-fb-fab.is-floating {
      min-width: 44px;
    }
    .imp-fb-fab.is-floating::after {
      content: '';
      position: absolute;
      inset: -6px 0;
    }
  }
  .imp-fb-fab.is-floating {
    position: fixed;
    z-index: calc(var(--imp-z-dock, 40) + 4);
    pointer-events: auto;
  }
  @media (max-width: 768px) {
    body[data-viewport-mode="phone"] .imp-fb-fab.is-floating,
    body .imp-fb-fab.is-floating {
      display: none;
      pointer-events: none;
    }
  }
  body:has(imp-popup.is-open, .imp-popup-backdrop.is-open, .w-fb-veil.is-open, .w-omni-backdrop, [role="dialog"][aria-modal="true"]:not(imp-popup):not(.imp-popup-backdrop):not(.w-fb-veil):not([hidden])) .imp-fb-fab.is-floating,
  .imp-fb-fab.is-floating[data-modal-hidden="1"],
  .imp-fb-fab.is-floating[hidden],
  .imp-fb-fab[hidden] { display: none; pointer-events: none; }
  .imp-fb-fab svg,
  button.w-fb-fab svg {
    width: 18px;
    height: 18px;
    display: block;
    flex-shrink: 0;
    overflow: visible;
  }
  button.w-fb-fab,
  .imp-fb-fab {
    transition: color 0.16s ease, border-color 0.16s ease, box-shadow 0.16s ease, transform 0.14s ease;
  }
  button.w-fb-fab:focus-visible,
  button.w-fb-fab.is-pressed:not(.dragging),
  button.w-fb-fab:active:not(.dragging),
  .imp-fb-fab:focus-visible,
  .imp-fb-fab.is-pressed:not(.dragging),
  .imp-fb-fab:active:not(.dragging) {
    color: var(--bad);
    border-color: var(--bad);
    box-shadow: var(--shadow-float), 0 0 0 3px color-mix(in oklch, var(--bad) 24%, transparent);
    transform: translateY(-1px);
  }
  @media (hover: hover) and (pointer: fine), (pointer: none) {
    button.w-fb-fab:hover:not(.is-touch),
    .imp-fb-fab:hover:not(.is-touch) {
      color: var(--bad);
      border-color: var(--bad);
      box-shadow: var(--shadow-float), 0 0 0 3px color-mix(in oklch, var(--bad) 24%, transparent);
      transform: translateY(-1px);
    }
  }
  button.w-fb-fab:focus-visible,
  .imp-fb-fab:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  button.w-fb-fab.dragging,
  .imp-fb-fab.dragging {
    cursor: grabbing;
    transition: none;
    will-change: transform;
    box-shadow: var(--shadow-float);
  }

  /* Bug-crawl micro-animation keyframes live in shared COMPONENT_CSS (ui/components/index.ts)
   * so FAB, header feedback, and pane bug icons share a single source of truth. */

  @media (prefers-reduced-motion: reduce) {
    button.w-fb-fab,
    .imp-fb-fab {
      transition: color 0.1s ease, border-color 0.1s ease, box-shadow 0.1s ease;
    }
    button.w-fb-fab:hover,
    button.w-fb-fab:focus-visible,
    button.w-fb-fab.is-pressed:not(.dragging),
    button.w-fb-fab:active:not(.dragging),
    .imp-fb-fab:hover,
    .imp-fb-fab:focus-visible,
    .imp-fb-fab.is-pressed:not(.dragging),
    .imp-fb-fab:active:not(.dragging) {
      transform: none;
    }
  }
}
`;

/** Inject scoped feedback FAB + bug-crawl CSS once into document.head. */
export function ensureFeedbackFabStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(FEEDBACK_FAB_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = FEEDBACK_FAB_STYLE_ID;
  style.textContent = FEEDBACK_FAB_CSS;
  document.head.appendChild(style);
}

/**
 * Build the 24x24 bug SVG with semantic classes for legs, antennae, and body.
 * @param {!Object=} opts Optional bug icon configuration.
 * @return {!SVGSVGElement} Bug icon SVG element.
 */
export function createBugIconSvg(opts?: BugIconOptions): SVGSVGElement {
  const svg = document.createElementNS(BUG_SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  if (typeof opts?.size === 'number' && Number.isFinite(opts.size) && opts.size > 0) {
    const dim = String(opts.size);
    svg.setAttribute('width', dim);
    svg.setAttribute('height', dim);
  }
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', String(opts?.strokeWidth ?? 2));
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  if (opts?.className) {
    svg.setAttribute('class', opts.className);
  }
  for (const item of BUG_ICON_PATHS) {
    const p = document.createElementNS(BUG_SVG_NS, 'path');
    p.setAttribute('d', item.d);
    p.setAttribute('class', item.cls);
    svg.appendChild(p);
  }
  return svg;
}

/**
 * Measure the bottom footer clearance height in pixels for floating FAB clamping.
 * @return {number} Minimum clearance above the bottom edge in pixels.
 */
function footerRectIfDocked(): DOMRect | null {
  if (typeof document === 'undefined') return null;
  const footer = document.querySelector<HTMLElement>('footer');
  if (!footer) return null;
  const rect = footer.getBoundingClientRect();
  const vh = typeof window !== 'undefined' ? window.innerHeight || 720 : 720;
  return rect.height >= 28 && rect.bottom >= vh - 8 ? rect : null;
}

/**
 * Measure the bottom footer clearance height in pixels for floating FAB clamping.
 * @return {number} Minimum clearance above the bottom edge in pixels.
 */
function footerClearancePx(): number {
  const rect = footerRectIfDocked();
  if (rect) return 4;
  return 4;
}

/**
 * Clamp a feedback FAB coordinate pair within the active viewport margins.
 * @param {number} x Desired left coordinate in pixels.
 * @param {number} y Desired top coordinate in pixels.
 * @param {number=} fabW Rendered FAB width in pixels.
 * @param {number=} fabH Rendered FAB height in pixels.
 * @return {!Object} Clamped {x, y} pixel coordinates.
 */
function clampFeedbackFabPos(
  x: number,
  y: number,
  fabW = FEEDBACK_FAB_FALLBACK_WIDTH,
  fabH = FEEDBACK_FAB_HEIGHT,
): { x: number; y: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth || 1280 : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight || 720 : 720;
  const w = Math.max(FEEDBACK_FAB_MIN_WIDTH, fabW);
  const h = Math.max(32, fabH);
  const footerClear = footerClearancePx();
  const maxX = Math.max(FEEDBACK_FAB_MARGIN, vw - w - FEEDBACK_FAB_MARGIN);
  const maxY = Math.max(FEEDBACK_FAB_MARGIN, vh - h - footerClear);
  return {
    x: Math.min(Math.max(FEEDBACK_FAB_MARGIN, Math.round(x)), maxX),
    y: Math.min(Math.max(FEEDBACK_FAB_MARGIN, Math.round(y)), maxY),
  };
}

/**
 * Load the persisted feedback FAB position from localStorage or compute a default.
 * @param {string} storageKey LocalStorage key for persisting normalized coordinates.
 * @param {number=} fabW Rendered FAB width in pixels.
 * @param {number=} fabH Rendered FAB height in pixels.
 * @return {!Object} Initial {x, y} pixel coordinates.
 */
function loadFeedbackFabPosState(
  storageKey: string,
  fabW = FEEDBACK_FAB_FALLBACK_WIDTH,
  fabH = FEEDBACK_FAB_HEIGHT,
): { pos: { x: number; y: number }; custom: boolean } {
  const vw = typeof window !== 'undefined' ? window.innerWidth || 1280 : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight || 720 : 720;
  const w = Math.max(FEEDBACK_FAB_MIN_WIDTH, fabW);
  const h = Math.max(32, fabH);
  const footerRect = footerRectIfDocked();
  let defY = footerRect
    ? Math.round(footerRect.top + Math.max(2, (footerRect.height - h) / 2))
    : Math.max(FEEDBACK_FAB_MARGIN, vh - h - 4);
  const defX = Math.max(FEEDBACK_FAB_MARGIN, vw - w - 12);
  if (!footerRect && typeof document !== 'undefined') {
    const composers = document.querySelectorAll<HTMLElement>(
      '.imp-composer-btn[data-composer-send="1"], [data-composer-send="1"], .imp-feed-composer-dock .imp-composer-btn',
    );
    for (const cta of composers) {
      const r = cta.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      const overlapsX = defX < r.right + 6 && defX + w > r.left - 6;
      const overlapsY = defY < r.bottom + 6 && defY + h > r.top - 6;
      if (overlapsX && overlapsY) {
        defY = Math.max(FEEDBACK_FAB_MARGIN, Math.round(r.top - h - 10));
      }
    }
  }
  const def = {
    x: defX,
    y: Math.max(FEEDBACK_FAB_MARGIN, defY),
  };
  try {
    const raw = localStorage.getItem(storageKey);
    if (!raw) return { pos: def, custom: false };
    const parsed = JSON.parse(raw) as { x?: unknown; y?: unknown };
    if (typeof parsed.x === 'number' && typeof parsed.y === 'number') {
      const px = parsed.x <= 1 ? parsed.x * vw : parsed.x;
      const py = parsed.y <= 1 ? parsed.y * vh : parsed.y;
      return { pos: clampFeedbackFabPos(px, py, w, h), custom: true };
    }
  } catch {
    // Ignore malformed storage.
  }
  return { pos: def, custom: false };
}

/**
 * Persist normalized feedback FAB coordinates into localStorage.
 * @param {string} storageKey LocalStorage key.
 * @param {number} x Left coordinate in pixels.
 * @param {number} y Top coordinate in pixels.
 */
function saveFeedbackFabPos(storageKey: string, x: number, y: number): void {
  const vw = Math.max(1, typeof window !== 'undefined' ? window.innerWidth || 1280 : 1280);
  const vh = Math.max(1, typeof window !== 'undefined' ? window.innerHeight || 720 : 720);
  try {
    localStorage.setItem(storageKey, JSON.stringify({ x: x / vw, y: y / vh }));
  } catch {
    // Ignore storage failures.
  }
}

/** Standalone draggable bug floating action button (`<imp-feedback-fab>`). */
export class ImpFeedbackFab extends HTMLElement {
  private _built = false;
  private _cfg: FeedbackFabConfig = {};
  private _btn: HTMLButtonElement | null = null;
  private _pos: { x: number; y: number } | null = null;
  private _hasCustomPos = false;
  private _winAbort: AbortController | null = null;
  private _modalObs: MutationObserver | null = null;
  private _dragRaf = 0;

  connectedCallback(): void {
    ensureFeedbackFabStyles();
    if (!this._built) {
      this.render();
    } else {
      this._bindWindowListeners();
    }
  }

  disconnectedCallback(): void {
    if (this._dragRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._dragRaf);
      this._dragRaf = 0;
    }
    if (this._winAbort) {
      this._winAbort.abort();
      this._winAbort = null;
    }
    if (this._modalObs) {
      this._modalObs.disconnect();
      this._modalObs = null;
    }
  }

  set config(cfg: FeedbackFabConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  get config(): FeedbackFabConfig {
    return this._cfg;
  }

  get button(): HTMLButtonElement | null {
    return this._btn;
  }

  clearActiveState(): void {
    if (!this._btn) return;
    this._btn.classList.remove('is-pressed', 'dragging');
    this._btn.blur();
  }

  private _fabSize(): { w: number; h: number } {
    const w = this._btn && this._btn.offsetWidth > 0 ? this._btn.offsetWidth : FEEDBACK_FAB_FALLBACK_WIDTH;
    const h = this._btn && this._btn.offsetHeight > 0 ? this._btn.offsetHeight : FEEDBACK_FAB_HEIGHT;
    return { w, h };
  }

  setPosition(x: number, y: number, persist = false): void {
    const { w, h } = this._fabSize();
    this._pos = clampFeedbackFabPos(x, y, w, h);
    this._hasCustomPos = true;
    this._applyPos();
    if (persist && this._isDraggable()) {
      saveFeedbackFabPos(this._storageKey(), this._pos.x, this._pos.y);
    }
  }

  private _storageKey(): string {
    return this._cfg.storageKey ?? this.getAttribute('storage-key') ?? DEFAULT_FAB_POS_KEY;
  }

  private _isFloating(): boolean {
    if (typeof this._cfg.floating === 'boolean') return this._cfg.floating;
    const attr = this.getAttribute('floating');
    return attr !== 'false';
  }

  private _isDraggable(): boolean {
    if (!this._isFloating()) return false;
    if (typeof this._cfg.draggable === 'boolean') return this._cfg.draggable;
    return this.getAttribute('draggable') !== 'false';
  }

  private _applyPos(): void {
    if (!this._btn || !this._isFloating()) return;
    const { w, h } = this._fabSize();
    if (!this._pos) {
      if (this._cfg.position) {
        this._pos = clampFeedbackFabPos(this._cfg.position.x, this._cfg.position.y, w, h);
        this._hasCustomPos = true;
      } else {
        const loaded = loadFeedbackFabPosState(this._storageKey(), w, h);
        this._pos = loaded.pos;
        this._hasCustomPos = loaded.custom;
      }
    } else {
      this._pos = clampFeedbackFabPos(this._pos.x, this._pos.y, w, h);
    }
    this._btn.style.transform = '';
    this._btn.style.left = `${this._pos.x}px`;
    this._btn.style.top = `${this._pos.y}px`;
  }

  private _syncModalVisibility(): void {
    if (!this._btn || !this._isFloating() || typeof document === 'undefined') return;
    const anyModal = Boolean(document.querySelector(MODAL_OPEN_SELECTOR));
    if (anyModal) {
      this._btn.setAttribute('data-modal-hidden', '1');
    } else {
      this._btn.removeAttribute('data-modal-hidden');
    }
  }

  private _bindWindowListeners(): void {
    if (this._winAbort) this._winAbort.abort();
    if (this._modalObs) {
      this._modalObs.disconnect();
      this._modalObs = null;
    }
    if (typeof window === 'undefined' || !this._isFloating()) {
      this._winAbort = null;
      return;
    }
    this._winAbort = new AbortController();
    window.addEventListener(
      'resize',
      () => {
        if (!this._btn?.classList.contains('dragging')) {
          if (!this._hasCustomPos) {
            this._pos = null;
          }
          this._applyPos();
        }
      },
      { signal: this._winAbort.signal },
    );
    if (typeof MutationObserver === 'function' && typeof document !== 'undefined' && document.body) {
      this._modalObs = new MutationObserver(() => this._syncModalVisibility());
      this._modalObs.observe(document.body, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ['class', 'hidden', 'aria-modal'],
      });
    }
    this._syncModalVisibility();
  }

  private _bindDragHandlers(
    btn: HTMLButtonElement,
    storageKey: string,
    releaseAndBlur: () => void,
    onSwallowClick: () => void,
  ): void {
    let dragState: { id: number; sx: number; sy: number; ox: number; oy: number; w: number; h: number; moved: boolean } | null = null;
    btn.addEventListener('pointerdown', (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse' && ev.button !== 0) return;
      const { w, h } = this._fabSize();
      const cur = this._pos ? clampFeedbackFabPos(this._pos.x, this._pos.y, w, h) : loadFeedbackFabPosState(storageKey, w, h).pos;
      this._pos = cur;
      this._applyPos();
      dragState = {
        id: ev.pointerId,
        sx: ev.clientX,
        sy: ev.clientY,
        ox: cur.x,
        oy: cur.y,
        w,
        h,
        moved: false,
      };
      if (typeof btn.setPointerCapture === 'function') {
        try {
          btn.setPointerCapture(ev.pointerId);
        } catch {
          // Synthetic pointer events in tests may not have an active pointer id.
        }
      }
    });
    btn.addEventListener('pointermove', (ev: PointerEvent) => {
      if (!dragState || dragState.id !== ev.pointerId) return;
      const dx = ev.clientX - dragState.sx;
      const dy = ev.clientY - dragState.sy;
      if (!dragState.moved && Math.hypot(dx, dy) >= FEEDBACK_FAB_DRAG_THRESHOLD) {
        dragState.moved = true;
        btn.classList.remove('is-pressed');
        btn.classList.add('dragging');
      }
      if (dragState.moved) {
        const nextPos = clampFeedbackFabPos(
          dragState.ox + dx,
          dragState.oy + dy,
          dragState.w,
          dragState.h,
        );
        this._pos = nextPos;
        const tx = nextPos.x - dragState.ox;
        const ty = nextPos.y - dragState.oy;
        const applyDragTransform = (): void => {
          this._dragRaf = 0;
          if (!dragState?.moved) return;
          btn.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;
        };
        if (typeof requestAnimationFrame === 'function') {
          if (this._dragRaf) cancelAnimationFrame(this._dragRaf);
          this._dragRaf = requestAnimationFrame(applyDragTransform);
        } else {
          applyDragTransform();
        }
      }
    });
    const endDrag = (ev: PointerEvent) => {
      if (!dragState || dragState.id !== ev.pointerId) return;
      const moved = dragState.moved;
      dragState = null;
      if (this._dragRaf && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(this._dragRaf);
        this._dragRaf = 0;
      }
      if (moved) {
        btn.style.transition = 'none';
        this._applyPos();
        void btn.getBoundingClientRect();
        btn.classList.remove('dragging');
        btn.style.transition = '';
      } else {
        btn.classList.remove('dragging');
        btn.style.transform = '';
      }
      releaseAndBlur();
      if (moved && this._pos) {
        this._hasCustomPos = true;
        onSwallowClick();
        saveFeedbackFabPos(storageKey, this._pos.x, this._pos.y);
      }
    };
    btn.addEventListener('pointerup', endDrag);
    btn.addEventListener('pointercancel', endDrag);
  }

  render(): void {
    ensureFeedbackFabStyles();
    this._built = true;
    this.innerHTML = '';

    const floating = this._isFloating();
    const draggable = this._isDraggable();
    const storageKey = this._storageKey();
    const title = this._cfg.title ?? this.getAttribute('title') ?? (floating ? 'Send feedback (drag to move)' : 'Send feedback');
    const ariaLabel = this._cfg.ariaLabel ?? this.getAttribute('aria-label') ?? 'Send feedback';

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = floating ? 'imp-fb-fab is-floating' : 'imp-fb-fab';
    btn.setAttribute('data-imp-fb-fab', '1');
    btn.setAttribute('data-feedback-fab', '1');
    btn.title = title;
    btn.setAttribute('aria-label', ariaLabel);
    if (this._cfg.hidden || this.hasAttribute('hidden')) {
      btn.hidden = true;
    }
    btn.appendChild(createBugIconSvg());
    const labelSpan = document.createElement('span');
    labelSpan.className = 'imp-fb-fab-label';
    labelSpan.textContent = 'Feedback';
    btn.appendChild(labelSpan);

    this._btn = btn;
    if (floating) {
      this._pos = null;
      this._applyPos();
    }

    let swallowClick = false;
    const clearPressed = (): void => {
      btn.classList.remove('is-pressed');
    };
    const releaseAndBlur = (): void => {
      clearPressed();
      btn.blur();
    };

    btn.addEventListener('mousedown', (ev: MouseEvent) => {
      if (ev.button === 0) ev.preventDefault();
    });
    btn.addEventListener('pointerdown', (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse' && ev.button !== 0) return;
      if (ev.pointerType === 'touch') {
        btn.classList.add('is-touch');
      } else if (ev.pointerType === 'mouse') {
        btn.classList.remove('is-touch');
      }
      btn.classList.add('is-pressed');
    });
    btn.addEventListener('pointerenter', (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse') btn.classList.remove('is-touch');
    });
    btn.addEventListener('pointermove', (ev: PointerEvent) => {
      if (ev.pointerType === 'mouse') btn.classList.remove('is-touch');
    });
    btn.addEventListener('pointerup', releaseAndBlur);
    btn.addEventListener('pointercancel', releaseAndBlur);
    btn.addEventListener('pointerleave', clearPressed);
    btn.addEventListener('touchstart', () => {
      btn.classList.add('is-touch');
      btn.classList.add('is-pressed');
    }, { passive: true });
    btn.addEventListener('touchend', releaseAndBlur);
    btn.addEventListener('touchcancel', releaseAndBlur);
    btn.addEventListener('blur', clearPressed);

    if (draggable) {
      this._bindDragHandlers(btn, storageKey, releaseAndBlur, () => {
        swallowClick = true;
      });
    }

    btn.addEventListener('click', (ev: MouseEvent) => {
      releaseAndBlur();
      if (swallowClick) {
        swallowClick = false;
        ev.preventDefault();
        ev.stopPropagation();
        return;
      }
      if (typeof this._cfg.onClick === 'function') {
        this._cfg.onClick(ev);
      } else if (fabHostBridge?.open) {
        fabHostBridge.open();
      } else if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('imp:feedback-open'));
      }
    });

    this.appendChild(btn);
    if (floating && typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => {
        if (!this._hasCustomPos) this._pos = null;
        this._applyPos();
      });
    }
    this._bindWindowListeners();
  }
}

/** Host callbacks supplied to `<imp-feedback-fab>` and `feedback-fab` widget rendering. */
export interface FeedbackFabHostBridge {
  isDevMode: () => boolean;
  isOpen: () => boolean;
  open: () => void;
  registerWidget: (desc: WidgetDescriptor) => void;
}

let fabHostBridge: FeedbackFabHostBridge | null = null;

/** Inject host callbacks for `<imp-feedback-fab>` and `feedback-fab` widget rendering. */
export function setFeedbackFabHost(host: FeedbackFabHostBridge | null): void {
  fabHostBridge = host;
}

/**
 * Create a configured `<imp-feedback-fab>` element.
 * @param {!Object=} cfg Feedback FAB configuration options.
 * @return {!HTMLElement} Configured feedback FAB custom element.
 */
export function createFeedbackFab(cfg: FeedbackFabConfig = {}): ImpFeedbackFab {
  const el = document.createElement('imp-feedback-fab') as ImpFeedbackFab;
  el.config = cfg;
  return el;
}

/** Register `feedback-fab` widget idempotently using the injected host or custom-event fallback. */
export function registerFeedbackFabWidget(host?: FeedbackFabHostBridge): void {
  ensureFeedbackFabStyles();
  if (host) {
    fabHostBridge = host;
  }
  const activeHost = host || fabHostBridge;
  if (!activeHost) return;
  activeHost.registerWidget({
    kind: 'feedback-fab',
    title: 'Feedback FAB',
    splitMenu: false,
    render: (body: HTMLElement, pane: TmuxPane) => {
      body.innerHTML = '';
      const spec = (pane?.spec || {}) as Record<string, unknown>;
      const floating = Boolean(pane?.floating || spec.mode === 'floating');
      const respectDevMode =
        spec.respect_dev_mode === true || (floating && spec.always_show !== true);
      const bridge = fabHostBridge || activeHost;
      const devMode = bridge.isDevMode();
      const modalOpen = bridge.isOpen();
      const fab = createFeedbackFab({
        floating,
        draggable: spec.draggable !== false,
        hidden: respectDevMode && (!devMode || modalOpen),
        title: typeof spec.title === 'string' ? spec.title : undefined,
        ariaLabel: typeof spec.ariaLabel === 'string' ? spec.ariaLabel : undefined,
        storageKey: typeof spec.storageKey === 'string' ? spec.storageKey : undefined,
        onClick: () => bridge.open(),
      });
      fab.setAttribute('data-feedback-fab-widget', '1');
      body.appendChild(fab);
    },
  });
}
