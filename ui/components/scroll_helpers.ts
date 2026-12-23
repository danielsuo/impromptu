// Shared mobile virtual-keyboard scroll-anchoring & visual-viewport inset helper for <imp-scroll> and scroll surfaces.
import { isEditableElement } from '../core/focus';

export const KB_INSET_THRESHOLD_PX = 80;
export const LAYOUT_KB_THRESHOLD_PX = 120;
const MOBILE_MAX_WIDTH_PX = 768;
const COARSE_MEDIA = '(pointer: coarse), (hover: none) and (any-pointer: coarse)';
const WIDTH_EPS_PX = 2;
const SCROLL_EPS_PX = 1.5;
const DELTA_EPS_PX = 0.5;
const TOUCH_SLOP_PX = 4;
const FOCUS_PAD_PX = 8;

export interface KeyboardScrollSample {
  readonly clientHeight: number;
  readonly clientWidth: number;
  readonly scrollHeight: number;
  readonly scrollTop: number;
  readonly viewportWidth: number;
  readonly viewportHeight: number;
  readonly mobile: boolean;
  readonly editableFocused: boolean;
  readonly keyboardOpen: boolean;
  readonly keyboardInset: number;
  readonly touchScrolling?: boolean;
  readonly pinned?: boolean;
}

export interface VisualViewportInsets {
  readonly top: number;
  readonly bottom: number;
  readonly height: number;
  readonly layoutHeight: number;
  readonly keyboardOpen: boolean;
}

export interface KeyboardScrollAnchorOptions {
  readonly signal?: AbortSignal;
  /** Skip compensation when disabled (e.g. horizontal-only `axis="x"`). */
  readonly enabled?: () => boolean;
  /** Return true when the host owns bottom-pinning for this resize. */
  readonly isPinned?: () => boolean;
  /** Custom writer for the compensated scrollTop (defaults to `el.scrollTop = top`). */
  readonly applyScrollTop?: (top: number) => void;
  /** Invoked when a resize is observed while `isPinned()` returns true. */
  readonly onPinnedResize?: () => void;
  /** Set true when the host already drives `sync()` / `consumeScroll()` from its own ResizeObserver & scroll listener. */
  readonly manual?: boolean;
}

export interface KeyboardScrollAnchorHandle {
  /** Reconciles any pending container height delta synchronously; returns true if scrollTop was written. */
  sync(): boolean;
  /** Marks a scroll event; returns true when it matches a programmatic keyboard adjustment. */
  consumeScroll(): boolean;
  /** Records a host-initiated programmatic scrollTop write. */
  noteScroll(top: number, resetDeficit?: boolean): void;
  /** Resets tracked keyboard shrink and clamp remainder. */
  reset(): void;
  /** Disconnects observers and listeners. */
  dispose(): void;
}

const syncRegistry = new WeakMap<HTMLElement, () => boolean>();

interface DocTouchTracker {
  refs: number;
  target: EventTarget | null;
  moved: boolean;
  readonly ac: AbortController;
  clear: () => void;
}
const touchTrackers = new WeakMap<Document, DocTouchTracker>();

/**
 * Shares one passive document-level touch tracker across all anchored scrollers so individual
 * `<imp-scroll>` elements without `onRefresh` attach zero `touch*` listeners of their own.
 */
function acquireTouchTracker(doc: Document | null | undefined, win: Window | null): { readonly isScrolling: (el: HTMLElement) => boolean; readonly release: () => void } | null {
  if (!doc || typeof doc.addEventListener !== 'function') return null;
  let tr = touchTrackers.get(doc);
  if (!tr) {
    const ac = new AbortController();
    let gestureAc: AbortController | null = null;
    let startY: number | null = null;
    const clear = (): void => {
      startY = null;
      if (tr) { tr.target = null; tr.moved = false; }
      if (gestureAc) { const g = gestureAc; gestureAc = null; g.abort(); }
    };
    tr = { refs: 0, target: null, moved: false, ac, clear };
    const state = tr;
    doc.addEventListener('touchstart', (ev: TouchEvent) => {
      clear();
      const t = ev.touches[0];
      if (ev.touches.length !== 1 || !t || ac.signal.aborted) return;
      startY = t.clientY;
      state.target = ev.target;
      const gac = (gestureAc = new AbortController());
      const gopt = { passive: true, capture: true, signal: gac.signal } as const;
      doc.addEventListener('touchmove', (mv: TouchEvent) => {
        if (state.moved || startY === null) return;
        const mt = mv.touches[0];
        if (mt && Math.abs(mt.clientY - startY) > TOUCH_SLOP_PX) state.moved = true;
      }, gopt);
      doc.addEventListener('touchend', clear, gopt);
      doc.addEventListener('touchcancel', clear, gopt);
      win?.addEventListener?.('blur', clear, { passive: true, signal: gac.signal });
      doc.addEventListener('visibilitychange', () => { if (doc.hidden) clear(); }, { passive: true, signal: gac.signal });
    }, { passive: true, capture: true, signal: ac.signal });
    ac.signal.addEventListener('abort', clear, { once: true });
    touchTrackers.set(doc, tr);
  }
  const active = tr;
  active.refs++;
  let released = false;
  return {
    isScrolling: (el) => {
      if (!active.moved || !active.target) return false;
      if (active.target === el) return true;
      return typeof (active.target as Node).nodeType === 'number' && typeof el.contains === 'function' && el.contains(active.target as Node);
    },
    release: () => {
      if (released) return;
      released = true;
      if (--active.refs <= 0) {
        if (touchTrackers.get(doc) === active) touchTrackers.delete(doc);
        active.ac.abort();
      }
    },
  };
}

const parsePx = (v: string): number => {
  const n = Number.parseFloat(v);
  return Number.isFinite(n) && n > 0 ? n : 0;
};

/** Returns true on compact (<= 768px) or coarse-pointer viewports where a soft keyboard can appear. */
export function isMobileKeyboardViewport(win: Window | null | undefined): boolean {
  if (!win) return false;
  const w = win.innerWidth || win.document?.documentElement?.clientWidth || 0;
  if (w > 0 && w <= MOBILE_MAX_WIDTH_PX) return true;
  try {
    return Boolean(win.matchMedia?.(COARSE_MEDIA).matches);
  } catch {
    return false;
  }
}

/** Returns true when `el` is an editable control or embedded frame that can summon a soft keyboard. */
export function isKeyboardFocusTarget(el: Element | null | undefined): boolean {
  if (!el) return false;
  if (isEditableElement(el)) return true;
  return el.tagName === 'IFRAME';
}

/** Reads deduplicated visual-viewport / `--imp-inset-kb` insets without jittering on address-bar micro-resizes. */
export function readVisualViewportInsets(
  doc: Document,
  win: Window | null | undefined,
  wasOpen = false,
  host?: Element | null,
): VisualViewportInsets {
  if (!win) return { top: 0, bottom: 0, height: 0, layoutHeight: 0, keyboardOpen: false };
  const lh = Math.max(0, win.innerHeight || doc.documentElement?.clientHeight || 0);
  const gcs = typeof win.getComputedStyle === 'function' ? win.getComputedStyle.bind(win) : null;
  // Read external --imp-inset-kb from :root only; <imp-shell> mirrors derived visualViewport
  // insets onto its own inline style, which may lag behind sibling visualViewport listeners.
  const extKb = gcs && doc.documentElement ? parsePx(gcs(doc.documentElement).getPropertyValue('--imp-inset-kb')) : 0;
  const vv = win.visualViewport;
  const ok = Boolean(vv && lh > 0 && vv.height > 0 && Math.abs((vv.scale || 1) - 1) < 0.05);
  const rawTop = ok ? Math.max(0, Math.min(lh, Math.round(vv!.offsetTop))) : 0;
  const rawBot = ok ? Math.max(0, Math.round(lh - (vv!.offsetTop + vv!.height))) : 0;
  const shrink = rawTop + rawBot;
  const shellKb = Boolean(host?.closest?.('imp-shell[data-kb-open]') ?? doc.querySelector?.('imp-shell[data-kb-open]'));
  const editable = isKeyboardFocusTarget(doc.activeElement);
  const activeVv = shrink > 0 && (shrink >= KB_INSET_THRESHOLD_PX || extKb > 0 || shellKb || wasOpen || (editable && isMobileKeyboardViewport(win)));
  const top = activeVv ? rawTop : 0;
  const bottom = Math.min(Math.max(0, lh - top), Math.max(extKb, activeVv ? rawBot : 0));
  return {
    top,
    bottom,
    height: Math.max(0, lh - top - bottom),
    layoutHeight: lh,
    keyboardOpen: shellKb || top + bottom >= KB_INSET_THRESHOLD_PX,
  };
}

/**
 * Pure bottom-edge scroll-anchor state machine for mobile virtual-keyboard rise, resize, and dismiss.
 * Preserves pre-clamp remainders and recovers browser-clamped `scrollTop` when a container grows back,
 * so open -> resize -> dismiss round-trips return to the exact prior offset unless the user scrolls.
 */
export class KeyboardScrollAnchor {
  private _lastCh = 0;
  private _lastCw = 0;
  private _lastVw = 0;
  private _lastVh = 0;
  private _lastTop = 0;
  private _hidden = false;
  private _kbShrink = 0;
  private _deficit = 0;
  private _wasKbActive = false;
  private _openedWithKb = false;
  private _pendingTop: number | null = null;
  private _lastTarget: number | null = null;

  get active(): boolean {
    return this._wasKbActive || this._kbShrink > DELTA_EPS_PX;
  }

  get shrinkPx(): number {
    return this._kbShrink;
  }

  reset(): void {
    this._lastCh = 0;
    this._lastCw = 0;
    this._lastVw = 0;
    this._lastVh = 0;
    this._lastTop = 0;
    this._hidden = false;
    this._kbShrink = 0;
    this._deficit = 0;
    this._wasKbActive = false;
    this._openedWithKb = false;
    this._pendingTop = null;
    this._lastTarget = null;
  }

  noteScroll(top: number, resetDeficit = false): void {
    this._lastTop = top;
    this._pendingTop = null;
    this._lastTarget = null;
    if (resetDeficit) this._deficit = 0;
  }

  /** Accounts for subpixel DOM rounding right after writing the target returned by `step()`. */
  commitApplied(actualTop: number): void {
    if (this._lastTarget !== null) {
      const diff = this._lastTarget - actualTop;
      if (this._wasKbActive && Math.abs(diff) <= SCROLL_EPS_PX) this._deficit += diff;
      this._lastTarget = null;
    }
    this._lastTop = actualTop;
    this._pendingTop = actualTop;
  }

  /** Processes a scroll event at `scrollTop`; returns true if it matches our programmatic adjustment. */
  onScroll(scrollTop: number): boolean {
    if (this._pendingTop !== null && Math.abs(scrollTop - this._pendingTop) <= SCROLL_EPS_PX) {
      this._pendingTop = null;
      this._lastTop = scrollTop;
      return true;
    }
    this._pendingTop = null;
    if (Math.abs(scrollTop - this._lastTop) > SCROLL_EPS_PX) {
      this._lastTop = scrollTop;
      this._deficit = 0;
    }
    return false;
  }

  /**
   * Advances the anchor with a fresh geometry sample.
   * Returns the new `scrollTop` to apply, or `null` when no scroll write is needed.
   */
  step(
    s: KeyboardScrollSample,
    clampTarget?: (candidate: number, currentTop: number, maxTop: number) => number,
  ): number | null {
    this._lastTarget = null;
    if (s.clientHeight <= 0) {
      this._hidden = true;
      return null;
    }
    const explicitKb =
      s.keyboardOpen ||
      s.keyboardInset >= KB_INSET_THRESHOLD_PX ||
      (s.keyboardInset > 0 && (s.editableFocused || this._wasKbActive || this._kbShrink > DELTA_EPS_PX));
    const activeNow = explicitKb || (s.mobile && s.editableFocused);

    if (this._lastCh <= 0 || this._hidden) {
      this._hidden = false;
      this._kbShrink = 0;
      this._deficit = 0;
      this._openedWithKb = explicitKb;
      this._pendingTop = null;
      this._record(s, s.scrollTop, explicitKb);
      return null;
    }

    const cwChanged = this._lastCw > 0 && s.clientWidth > 0 && Math.abs(s.clientWidth - this._lastCw) > WIDTH_EPS_PX;
    const vwChanged = this._lastVw > 0 && s.viewportWidth > 0 && Math.abs(s.viewportWidth - this._lastVw) > WIDTH_EPS_PX;
    if (cwChanged || vwChanged) {
      this._kbShrink = 0;
      this._deficit = 0;
      this._openedWithKb = explicitKb;
      this._pendingTop = null;
      this._record(s, s.scrollTop, explicitKb);
      return null;
    }

    const dh = this._lastCh - s.clientHeight;
    if (Math.abs(dh) < DELTA_EPS_PX) {
      this._lastVh = s.viewportHeight;
      if (explicitKb) this._wasKbActive = true;
      else if (!activeNow && this._kbShrink <= DELTA_EPS_PX) this._wasKbActive = false;
      if (this._pendingTop === null && Math.abs(s.scrollTop - this._lastTop) > SCROLL_EPS_PX) {
        this._lastTop = s.scrollTop;
        this._deficit = 0;
      }
      return null;
    }

    const vhShrink = this._lastVh > 0 && s.viewportHeight > 0 ? this._lastVh - s.viewportHeight : 0;
    const inSession = this._kbShrink > DELTA_EPS_PX || this._wasKbActive;
    const unfocusedLayoutKb = s.mobile && dh > 0 && vhShrink >= LAYOUT_KB_THRESHOLD_PX;
    const chromeReflow = inSession && Math.abs(vhShrink) <= 1;
    const composerGrowBack = dh < 0 && s.mobile && s.editableFocused && Math.abs(vhShrink) <= 1;
    const isKb = dh > 0 ? (activeNow || unfocusedLayoutKb || chromeReflow) : (inSession || explicitKb || composerGrowBack);
    if (!isKb) {
      this._kbShrink = 0;
      this._deficit = 0;
      this._pendingTop = null;
      this._record(s, s.scrollTop, explicitKb);
      return null;
    }

    let effDh = dh;
    if (dh < 0 && !activeNow && !this._openedWithKb && this._kbShrink > DELTA_EPS_PX) {
      effDh = Math.max(dh, -this._kbShrink);
    }
    const nextShrink = Math.max(0, this._kbShrink + effDh);
    const nextActive = explicitKb || nextShrink > DELTA_EPS_PX;
    if (!nextActive) this._openedWithKb = false;

    if (s.pinned || s.touchScrolling) {
      this._kbShrink = nextShrink;
      this._deficit = 0;
      this._pendingTop = null;
      this._record(s, s.scrollTop, nextActive);
      return null;
    }

    const maxTop = Math.max(0, s.scrollHeight - s.clientHeight);
    const preClamped = dh < 0 && this._lastTop > maxTop + DELTA_EPS_PX && Math.abs(s.scrollTop - maxTop) <= SCROLL_EPS_PX;
    if (!preClamped && this._pendingTop === null && Math.abs(s.scrollTop - this._lastTop) > SCROLL_EPS_PX) {
      this._deficit = 0;
    }
    const baseTop = preClamped ? this._lastTop : s.scrollTop;
    const want = baseTop + this._deficit + effDh;
    const clamped = Math.max(0, Math.min(maxTop, want));
    const finalTop = clampTarget ? Math.max(0, Math.min(maxTop, clampTarget(clamped, s.scrollTop, maxTop))) : clamped;

    this._kbShrink = nextShrink;
    this._deficit = nextActive ? want - finalTop : 0;
    this._record(s, finalTop, nextActive);

    if (Math.abs(finalTop - s.scrollTop) > 0.25) {
      this._pendingTop = finalTop;
      this._lastTarget = finalTop;
      return finalTop;
    }
    if (preClamped) this._pendingTop = finalTop;
    return null;
  }

  private _record(s: KeyboardScrollSample, top: number, active: boolean): void {
    this._lastCh = s.clientHeight;
    this._lastCw = s.clientWidth;
    this._lastVw = s.viewportWidth;
    this._lastVh = s.viewportHeight;
    this._lastTop = top;
    this._wasKbActive = active;
  }
}

function isStickyWithin(target: Element, root: HTMLElement, win: Window): boolean {
  for (let cur: Element | null = target; cur && cur !== root; cur = cur.parentElement) {
    const pos = win.getComputedStyle(cur).position;
    if (pos === 'sticky' || pos === 'fixed') return true;
  }
  return false;
}

function keepFocusedEditableVisible(
  el: HTMLElement,
  win: Window | null,
  candidate: number,
  currentTop: number,
  maxTop: number,
): number {
  const ae = el.ownerDocument?.activeElement;
  if (!win || typeof win.getComputedStyle !== 'function' || !ae || ae === el || !el.contains(ae) || !isEditableElement(ae)) return candidate;
  if (isStickyWithin(ae, el, win)) return candidate;
  const er = el.getBoundingClientRect();
  const field = ae.closest?.('imp-field, label');
  const rawAr = ae.getBoundingClientRect();
  if (er.height <= 0 || rawAr.height <= 0) return candidate;
  const delta = candidate - currentTop;
  let stickyTop = er.top;
  if (el.children.length <= 32) {
    for (const ch of Array.from(el.children)) {
      if (ch === ae || ch.contains(ae) || win.getComputedStyle(ch).position !== 'sticky') continue;
      const cr = ch.getBoundingClientRect();
      if (cr.height > 0 && cr.top <= er.top + 2 && cr.bottom < er.bottom) stickyTop = Math.max(stickyTop, cr.bottom);
    }
  }
  const avail = Math.max(0, er.bottom - stickyTop);
  const fr = field && field !== el && el.contains(field) ? field.getBoundingClientRect() : null;
  const ar = fr && fr.height > 0 && fr.height <= avail ? fr : rawAr;
  const pad = Math.min(FOCUS_PAD_PX, Math.max(0, (avail - ar.height) / 2));
  const lo = stickyTop + pad;
  const hi = er.bottom - pad;
  let next = candidate;
  const newBot = ar.bottom - delta;
  if (newBot > hi) next += newBot - hi;
  const newTop = ar.top - (next - currentTop);
  if (newTop < lo) next -= lo - newTop;
  return Math.max(0, Math.min(maxTop, next));
}

/** Triggers an immediate synchronous keyboard scroll-anchor pass on `el` if one is attached. */
export function syncKeyboardScroll(el: HTMLElement | null | undefined): boolean {
  return el ? (syncRegistry.get(el)?.() ?? false) : false;
}

/**
 * Attaches mobile virtual-keyboard bottom-edge scroll anchoring to any vertical scroll container.
 * Cleans up all `ResizeObserver`, `visualViewport`, `window`, and element listeners on abort/dispose.
 */
export function attachKeyboardScrollAnchor(
  el: HTMLElement,
  opts: KeyboardScrollAnchorOptions = {},
): KeyboardScrollAnchorHandle {
  const anchor = new KeyboardScrollAnchor();
  const ac = new AbortController();
  const extSig = opts.signal;
  if (extSig) {
    if (extSig.aborted) ac.abort();
    else extSig.addEventListener('abort', () => ac.abort(), { once: true, signal: ac.signal });
  }
  const doc = el.ownerDocument;
  const win = doc?.defaultView ?? null;
  let touch: ReturnType<typeof acquireTouchTracker> = null;
  let ro: ResizeObserver | null = null;
  let vvAc: AbortController | null = null;
  let vvRef: VisualViewport | null = null;
  let lastSeenCh = el.clientHeight;

  const bindVv = (): void => {
    if (!win || ac.signal.aborted) return;
    const vv = win.visualViewport ?? null;
    if (vv === vvRef) return;
    vvAc?.abort();
    vvAc = null;
    vvRef = vv;
    if (!vv) return;
    const vac = (vvAc = new AbortController());
    const onVv = (): void => { sync(); };
    vv.addEventListener('resize', onVv, { passive: true, signal: vac.signal });
    vv.addEventListener('scroll', onVv, { passive: true, signal: vac.signal });
  };

  const sample = (): KeyboardScrollSample => {
    const ins = doc ? readVisualViewportInsets(doc, win, anchor.active, el) : { top: 0, bottom: 0, height: 0, layoutHeight: 0, keyboardOpen: false };
    const vw = win ? (win.innerWidth || doc?.documentElement?.clientWidth || 0) : 0;
    return {
      clientHeight: el.clientHeight || 0,
      clientWidth: el.clientWidth || 0,
      scrollHeight: el.scrollHeight || 0,
      scrollTop: el.scrollTop || 0,
      viewportWidth: vw,
      viewportHeight: ins.layoutHeight,
      mobile: isMobileKeyboardViewport(win),
      editableFocused: isKeyboardFocusTarget(doc?.activeElement),
      keyboardOpen: ins.keyboardOpen,
      keyboardInset: ins.top + ins.bottom,
      touchScrolling: Boolean(touch?.isScrolling(el)),
      pinned: Boolean(opts.isPinned?.()),
    };
  };

  const sync = (): boolean => {
    if (ac.signal.aborted) return false;
    bindVv();
    if (opts.enabled && !opts.enabled()) {
      lastSeenCh = el.clientHeight;
      anchor.reset();
      return false;
    }
    const prevCh = lastSeenCh;
    const s = sample();
    lastSeenCh = s.clientHeight;
    const next = anchor.step(s, (cand, cur, max) => keepFocusedEditableVisible(el, win, cand, cur, max));
    if (s.pinned && s.clientHeight > 0 && s.clientHeight !== prevCh) {
      opts.onPinnedResize?.();
      anchor.noteScroll(el.scrollTop, true);
      return false;
    }
    if (next === null) return false;
    if (opts.applyScrollTop) opts.applyScrollTop(next);
    else el.scrollTop = next;
    anchor.commitApplied(el.scrollTop);
    return true;
  };

  const consumeScroll = (): boolean => {
    if (ac.signal.aborted) return false;
    if (el.clientHeight !== lastSeenCh) {
      const wrote = sync();
      if (wrote) return true;
    }
    return anchor.onScroll(el.scrollTop);
  };

  const cleanup = (): void => {
    vvAc?.abort();
    vvAc = null;
    vvRef = null;
    ro?.disconnect();
    ro = null;
    touch?.release();
    touch = null;
    if (syncRegistry.get(el) === sync) syncRegistry.delete(el);
  };

  const dispose = (): void => {
    if (!ac.signal.aborted) ac.abort();
    cleanup();
  };

  if (!ac.signal.aborted) {
    syncRegistry.set(el, sync);
    touch = acquireTouchTracker(doc, win);
    const lopt = { passive: true, signal: ac.signal } as const;
    win?.addEventListener?.('resize', () => { sync(); }, lopt);
    bindVv();
    if (!opts.manual) {
      el.addEventListener('scroll', () => { consumeScroll(); }, lopt);
      if (typeof ResizeObserver === 'function') {
        ro = new ResizeObserver(() => { sync(); });
        ro.observe(el);
      }
    }
    ac.signal.addEventListener('abort', cleanup, { once: true });
    sync();
  }

  return {
    sync,
    consumeScroll,
    noteScroll: (top, resetDeficit = false) => {
      anchor.noteScroll(top, resetDeficit);
    },
    reset: () => {
      lastSeenCh = el.clientHeight;
      anchor.reset();
    },
    dispose,
  };
}
