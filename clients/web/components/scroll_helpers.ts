// Shared mobile virtual-keyboard scroll-anchoring, inactive-pane containment & pauseable ResizeObserver helpers.
import { getActiveModalRoot, isEditableElement, isElementInert } from '../core/focus';
import { type SpringController, isHydrating, isReducedMotion, spring } from '../core/motion';
import type { VirtualRange, Virtualizer } from '../core/virtual';

export const BOTTOM_THRESHOLD_PX = 24;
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
const rebaseRegistry = new WeakMap<HTMLElement, () => void>();
const baseSubs = new WeakMap<HTMLElement, Set<(top: number, ch: number, sh: number) => void>>();
const pinGuards = new WeakMap<HTMLElement, BottomPinGuard>();
const INTENT_MS = 800;
const FLING_MS = 1200;
const LAYOUT_ATTRS = ['style', 'class', 'hidden'];
const UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home']);

interface DocTouchTracker {
  refs: number;
  target: EventTarget | null;
  moved: boolean;
  pullUp: boolean;
  flingUntil: number;
  flingTarget: EventTarget | null;
  readonly ac: AbortController;
  clear: () => void;
}
const touchTrackers = new WeakMap<Document, DocTouchTracker>();

const matchesElTarget = (el: HTMLElement, t: EventTarget | null): boolean =>
  Boolean(t && (t === el || (typeof (t as Node).nodeType === 'number' && typeof el.contains === 'function' && el.contains(t as Node))));

const clearDocFling = (el: HTMLElement): void => {
  const tr = el.ownerDocument ? touchTrackers.get(el.ownerDocument) : undefined;
  if (tr && matchesElTarget(el, tr.flingTarget)) {
    tr.flingUntil = 0;
    tr.flingTarget = null;
  }
};

const hasDocTouch = (el: HTMLElement): boolean => {
  const tr = el.ownerDocument ? touchTrackers.get(el.ownerDocument) : undefined;
  if (!tr) return false;
  if (matchesElTarget(el, tr.target)) return true;
  return tr.flingUntil > 0 && Date.now() < tr.flingUntil && matchesElTarget(el, tr.flingTarget);
};

// Shared passive document touch tracker for anchored scrollers.
function acquireTouchTracker(doc: Document | null | undefined, win: Window | null): { readonly isScrolling: (el: HTMLElement) => boolean; readonly release: () => void } | null {
  if (!doc || typeof doc.addEventListener !== 'function') return null;
  let tr = touchTrackers.get(doc);
  if (!tr) {
    const ac = new AbortController();
    let gestureAc: AbortController | null = null;
    let startY: number | null = null;
    let minY: number | null = null;
    let maxY: number | null = null;
    const clear = (fling = false): void => {
      const prevT = tr?.target ?? null;
      const wasPullUp = Boolean(tr?.pullUp);
      startY = null;
      minY = null;
      maxY = null;
      if (tr) {
        tr.target = null;
        tr.moved = false;
        tr.pullUp = false;
        if (fling && wasPullUp && prevT) {
          tr.flingUntil = Date.now() + FLING_MS;
          tr.flingTarget = prevT;
        } else if (!fling) {
          tr.flingUntil = 0;
          tr.flingTarget = null;
        }
      }
      if (gestureAc) { const g = gestureAc; gestureAc = null; g.abort(); }
    };
    tr = { refs: 0, target: null, moved: false, pullUp: false, flingUntil: 0, flingTarget: null, ac, clear: () => clear(false) };
    const state = tr;
    doc.addEventListener('touchstart', (ev: TouchEvent) => {
      clear(false);
      const t = ev.touches[0];
      if (ev.touches.length !== 1 || !t || ac.signal.aborted) return;
      startY = t.clientY;
      minY = t.clientY;
      maxY = t.clientY;
      state.target = ev.target;
      const gac = (gestureAc = new AbortController());
      const gopt = { passive: true, capture: true, signal: gac.signal } as const;
      doc.addEventListener('touchmove', (mv: TouchEvent) => {
        if (startY === null || minY === null || maxY === null) return;
        const mt = mv.touches[0];
        if (!mt) return;
        const y = mt.clientY;
        if (!state.moved && Math.abs(y - startY) > TOUCH_SLOP_PX) state.moved = true;
        if (y - minY > TOUCH_SLOP_PX) { state.pullUp = true; minY = y; maxY = Math.max(maxY, y); }
        else if (maxY - y > TOUCH_SLOP_PX) { state.pullUp = false; maxY = y; minY = Math.min(minY, y); }
        else { if (y < minY) minY = y; if (y > maxY) maxY = y; }
      }, gopt);
      doc.addEventListener('touchend', () => clear(true), gopt);
      doc.addEventListener('touchcancel', () => clear(true), gopt);
      win?.addEventListener?.('blur', () => clear(false), { passive: true, signal: gac.signal });
      doc.addEventListener('visibilitychange', () => { if (doc.hidden) clear(false); }, { passive: true, signal: gac.signal });
    }, { passive: true, capture: true, signal: ac.signal });
    doc.addEventListener('scrollend', (ev: Event) => {
      if (!state.target && state.flingTarget && ev.target && matchesElTarget(ev.target as HTMLElement, state.flingTarget)) {
        state.flingUntil = 0;
        state.flingTarget = null;
      }
    }, { passive: true, capture: true, signal: ac.signal });
    ac.signal.addEventListener('abort', () => clear(false), { once: true });
    touchTrackers.set(doc, tr);
  }
  const active = tr;
  active.refs++;
  let released = false;
  return {
    isScrolling: (el) => Boolean(active.moved && matchesElTarget(el, active.target)),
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

export function isKeyboardFocusTarget(el: Element | null | undefined): boolean {
  if (!el) return false;
  if (isEditableElement(el)) return true;
  return el.tagName === 'IFRAME';
}

/** Reads deduplicated visual-viewport / `--imp-inset-kb` insets. */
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
  // When iOS WKWebView pans visualViewport down by `top`, `extKb` (full screen keyboard height)
  // already includes that pan; subtract `top` so `top + bottom` never double-counts the keyboard.
  const bottom = Math.min(Math.max(0, lh - top), Math.max(0, extKb - top, activeVv ? rawBot : 0));
  return {
    top,
    bottom,
    height: Math.max(0, lh - top - bottom),
    layoutHeight: lh,
    keyboardOpen: shellKb || top + bottom >= KB_INSET_THRESHOLD_PX,
  };
}

/** Bottom-edge scroll-anchor state machine for mobile virtual-keyboard resize. */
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
    this._lastCh = this._lastCw = this._lastVw = this._lastVh = this._lastTop = this._kbShrink = this._deficit = 0;
    this._hidden = this._wasKbActive = this._openedWithKb = false;
    this._pendingTop = this._lastTarget = null;
  }
  markHidden(): void {
    this._hidden = true;
    this._lastTarget = null;
  }

  noteScroll(top: number, resetDeficit = false): void {
    this._lastTop = top;
    this._pendingTop = null;
    this._lastTarget = null;
    if (resetDeficit) this._deficit = 0;
  }

  /** Accepts a non-keyboard container height change (e.g. sibling bar) without altering keyboard shrink state. */
  rebase(clientHeight: number, clientWidth: number, scrollTop: number): void {
    if (clientHeight <= 0) { this.markHidden(); return; }
    if (this._lastCh <= 0 || this._hidden) return;
    this._lastCh = clientHeight;
    if (clientWidth > 0) this._lastCw = clientWidth;
    this._lastTop = scrollTop;
    this._pendingTop = null;
    this._lastTarget = null;
  }

  commitApplied(actualTop: number): void {
    if (this._lastTarget !== null) {
      const diff = this._lastTarget - actualTop;
      if (this._wasKbActive && Math.abs(diff) <= SCROLL_EPS_PX) this._deficit += diff;
      this._lastTarget = null;
    }
    this._lastTop = actualTop;
    this._pendingTop = actualTop;
  }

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
    const cwChanged = this._lastCw > 0 && s.clientWidth > 0 && Math.abs(s.clientWidth - this._lastCw) > WIDTH_EPS_PX;
    const vwChanged = this._lastVw > 0 && s.viewportWidth > 0 && Math.abs(s.viewportWidth - this._lastVw) > WIDTH_EPS_PX;
    if (this._lastCh <= 0 || this._hidden || cwChanged || vwChanged) {
      this._hidden = false;
      this._kbShrink = this._deficit = 0;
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
  const stickyCands: Element[] = el.children.length <= 32 ? Array.from(el.children) : [];
  const anc: Element[] = [];
  for (let a = ae.parentElement; a && a !== el; a = a.parentElement) anc.push(a);
  for (let i = anc.length - 1; i >= 0; i--) {
    for (const c of Array.from(anc[i]!.children ?? [])) if (c.getAttribute?.('data-imp-sticky-head') != null) stickyCands.push(c);
  }
  for (const ch of stickyCands) {
    if (ch === ae || ch.contains(ae) || win.getComputedStyle(ch).position !== 'sticky') continue;
    const cr = ch.getBoundingClientRect();
    if (cr.height > 0 && cr.top <= stickyTop + 2 && cr.bottom < er.bottom) stickyTop = Math.max(stickyTop, cr.bottom);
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

export function syncKeyboardScroll(el: HTMLElement | null | undefined): boolean {
  return el ? (syncRegistry.get(el)?.() ?? false) : false;
}

/** Rebases a scroller's keyboard-anchor baseline after a non-keyboard sibling bar/chrome resize. */
export function rebaseKeyboardScroll(el: HTMLElement | null | undefined): void {
  if (el) rebaseRegistry.get(el)?.();
}
/** Attaches mobile virtual-keyboard bottom-edge scroll anchoring to `el`. */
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
  let ro: VisibleResizeObserver | null = null;
  let vvAc: AbortController | null = null;
  let vvRef: VisualViewport | null = null;
  let resumeRaf = 0;
  let lastSeenCh = isInInactivePane(el) ? 0 : (el.clientHeight || 0);

  const cancelResumeRaf = (): void => {
    if (!resumeRaf) return;
    const id = resumeRaf;
    resumeRaf = 0;
    if (typeof win?.cancelAnimationFrame === 'function') win.cancelAnimationFrame(id);
  };

  const scheduleResumeSync = (): void => {
    cancelResumeRaf();
    if (typeof win?.requestAnimationFrame === 'function') {
      resumeRaf = win.requestAnimationFrame(() => {
        resumeRaf = 0;
        sync();
      });
    } else {
      sync();
    }
  };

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
    if (isInInactivePane(el)) {
      lastSeenCh = 0;
      anchor.markHidden();
      return false;
    }
    bindVv();
    if (opts.enabled && !opts.enabled()) {
      lastSeenCh = el.clientHeight;
      anchor.reset();
      return false;
    }
    if ((el.clientHeight || 0) <= 0) {
      lastSeenCh = 0;
      anchor.markHidden();
      return false;
    }
    const prevCh = lastSeenCh;
    const s = sample();
    lastSeenCh = s.clientHeight;
    const next = anchor.step(s, (cand, cur, max) => keepFocusedEditableVisible(el, win, cand, cur, max));
    if (s.pinned && !s.touchScrolling && !isScrollGestureActive(el) && !hasScrollIntent(el) && s.clientHeight > 0 && s.clientHeight !== prevCh) {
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
    if (ac.signal.aborted || isInInactivePane(el)) return false;
    if (el.clientHeight !== lastSeenCh) {
      const wrote = sync();
      if (wrote) return true;
    }
    return anchor.onScroll(el.scrollTop);
  };

  const rebase = (): void => {
    if (ac.signal.aborted) return;
    if (isInInactivePane(el)) { lastSeenCh = 0; anchor.markHidden(); return; }
    const ch = el.clientHeight || 0;
    lastSeenCh = ch;
    anchor.rebase(ch, el.clientWidth || 0, el.scrollTop || 0);
  };

  const cleanup = (): void => {
    cancelResumeRaf();
    vvAc?.abort();
    vvAc = null;
    vvRef = null;
    ro?.disconnect();
    ro = null;
    touch?.release();
    touch = null;
    if (syncRegistry.get(el) === sync) syncRegistry.delete(el);
    if (rebaseRegistry.get(el) === rebase) rebaseRegistry.delete(el);
  };

  const dispose = (): void => {
    if (!ac.signal.aborted) ac.abort();
    cleanup();
  };

  if (!ac.signal.aborted) {
    syncRegistry.set(el, sync);
    rebaseRegistry.set(el, rebase);
    touch = acquireTouchTracker(doc, win);
    const lopt = { passive: true, signal: ac.signal } as const;
    win?.addEventListener?.('resize', () => { sync(); }, lopt);
    bindVv();
    if (!opts.manual) {
      el.addEventListener('scroll', () => { consumeScroll(); }, lopt);
      ro = createVisibleResizeObserver(el, () => { sync(); }, {
        probe: el,
        onHide: () => { cancelResumeRaf(); lastSeenCh = 0; anchor.markHidden(); },
        onResume: scheduleResumeSync,
      });
      ro.observe(el);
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
      lastSeenCh = isInInactivePane(el) ? 0 : (el.clientHeight || 0);
      anchor.reset();
    },
    dispose,
  };
}

export interface BottomPinGuardOptions {
  readonly signal: AbortSignal;
  readonly isAuto: () => boolean;
  readonly isIgnored?: (target: Node) => boolean;
  readonly onLayout: () => void;
  readonly isUserUp?: (bottomPx: number, holdRest?: boolean) => boolean;
}

export interface BottomPinGuard {
  setActive(active: boolean): void;
  hasIntent(): boolean;
  isGesture(): boolean;
  markIntent(): void;
  isClamp(): boolean;
  drain(clearIntent?: boolean): void;
  isUserUp(bottomPx: number, holdRest?: boolean): boolean;
  dispose(): void;
}

/** Subscribes to programmatic/layout scroll-baseline updates shared between `<imp-scroll>` and its host. */
export function onScrollBaseline(
  el: HTMLElement,
  cb: (top: number, ch: number, sh: number) => void,
  signal: AbortSignal,
): void {
  if (signal.aborted) return;
  let set = baseSubs.get(el);
  if (!set) { set = new Set(); baseSubs.set(el, set); }
  set.add(cb);
  signal.addEventListener('abort', () => {
    set!.delete(cb);
    if (!set!.size) baseSubs.delete(el);
  }, { once: true });
}

/** Broadcasts a programmatic or layout-clamped scroll baseline without mutating user-scroll deltas. */
export function noteScrollBaseline(el: HTMLElement, top: number, ch: number, sh: number): void {
  const set = baseSubs.get(el);
  if (set) for (const cb of set) cb(top, ch, sh);
}

export const hasScrollIntent = (el: HTMLElement | null | undefined): boolean =>
  Boolean(el && pinGuards.get(el)?.hasIntent());

/** True while a touch/pointer hold or upward touch fling is active on `el` (even when unpinned). */
export const isScrollGestureActive = (el: HTMLElement | null | undefined): boolean =>
  Boolean(el && (pinGuards.get(el)?.isGesture() || hasDocTouch(el)));

export const isPinLayoutClamp = (el: HTMLElement | null | undefined): boolean =>
  Boolean(el && pinGuards.get(el)?.isClamp());

export const hasUserScrollUp = (el: HTMLElement | null | undefined, bottomPx: number, holdRest = false): boolean =>
  Boolean(el && pinGuards.get(el)?.isUserUp(bottomPx, holdRest));

/** Distinguishes user/explicit upward scrolls from same-tick layout shrink-clamp-grow while pinned. */
export function attachBottomPinGuard(el: HTMLElement, opts: BottomPinGuardOptions): BottomPinGuard {
  const ac = new AbortController();
  let actAc: AbortController | null = null;
  let holdAc: AbortController | null = null;
  let active = false, dirty = 0, queued = false, held = false, holdTouch = false;
  let touchMoved = false, touchMinY: number | null = null, touchMaxY: number | null = null, until = 0, flingUntil = 0, disposed = false;
  let slots: Element[] = [];
  const hasIntent = (): boolean => held || (until > 0 && Date.now() < until) || hasDocTouch(el);
  const isGesture = (): boolean => held || (flingUntil > 0 && Date.now() < flingUntil) || hasDocTouch(el);
  const markIntent = (ms = INTENT_MS, isFling = false): void => {
    const exp = Date.now() + ms;
    if (exp > until) until = exp;
    if (isFling && exp > flingUntil) flingUntil = exp;
  };
  const isEl = (n: Node): boolean => n.nodeType === 1;
  const hasNode = (ns: NodeList | undefined, fn: (n: Node) => boolean): boolean => {
    for (let i = 0; i < (ns?.length ?? 0); i++) if (fn(ns![i]!)) return true;
    return false;
  };
  // Bit 1: content mutation inside `el` (already flushed by host MO); bit 2: needs `onLayout()`.
  const classify = (recs: readonly MutationRecord[]): number => {
    let kind = 0;
    for (const r of recs) {
      const t = r.target;
      if (t.isConnected === false || opts.isIgnored?.(t)) continue;
      if (r.type === 'attributes') { kind |= 2; continue; }
      if (el.contains(t)) {
        const ign = opts.isIgnored;
        if (r.type === 'childList' && t === el && ign && (r.addedNodes?.length || r.removedNodes?.length)
          && !hasNode(r.addedNodes, (n) => !ign(n)) && !hasNode(r.removedNodes, (n) => !ign(n))) continue;
        kind |= 1;
      } else if (slots.some((s) => s.contains(t)) && (hasNode(r.addedNodes, isEl) || hasNode(r.removedNodes, isEl))) {
        kind |= 2;
      }
    }
    return kind;
  };
  const flush = (): void => {
    queued = false;
    const d = dirty;
    dirty = 0;
    if (!disposed && active && (d & 2) && !isInInactivePane(el)) opts.onLayout();
  };
  const mo = typeof MutationObserver === 'function' ? new MutationObserver((recs) => {
    if (disposed || !active) return;
    const k = classify(recs);
    if (k & 2) { dirty |= k; flush(); }
  }) : null;
  const observe = (): void => {
    slots = [];
    if (!mo) return;
    mo.observe(el, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: LAYOUT_ATTRS });
    for (let p = el.parentElement; p; p = p.parentElement) {
      mo.observe(p, { attributes: true, attributeFilter: LAYOUT_ATTRS });
    }
    const sh = el.closest?.('imp-shell');
    // In-flow bottombar (e.g. non-iOS mobile) can clear/reflow/restore blocks or auto-grow
    // in one tick (clamping scrollTop without firing RO); skip characterData/text-only edits.
    const bot = sh?.querySelector?.(':scope > [data-slot="bottombar"]');
    if (bot) { slots.push(bot); mo.observe(bot, { childList: true, subtree: true, attributes: true, attributeFilter: LAYOUT_ATTRS }); }
    const top = sh?.querySelector?.(':scope > [data-slot="topbar"]');
    if (top) { slots.push(top); mo.observe(top, { childList: true, attributes: true, attributeFilter: LAYOUT_ATTRS }); }
  };
  const endHold = (fling: boolean, reconcile = false): void => {
    const wasHeld = held;
    held = false; holdTouch = false; touchMinY = null; touchMaxY = null; touchMoved = false;
    if (holdAc) { const h = holdAc; holdAc = null; h.abort(); }
    if (fling) markIntent(FLING_MS, true);
    else if (wasHeld && reconcile && active && !disposed && !hasIntent() && !isInInactivePane(el)) opts.onLayout();
  };
  const armHold = (isTouch: boolean, y: number | null): void => {
    endHold(false);
    held = true; holdTouch = isTouch; touchMinY = y; touchMaxY = y;
    const startTop = el.scrollTop;
    const h = (holdAc = new AbortController());
    const ho = { passive: true, capture: true, signal: h.signal } as const;
    const tgt = el.ownerDocument ?? el;
    if (isTouch) {
      tgt.addEventListener('touchmove', (ev) => {
        const t = (ev as TouchEvent).touches?.[0];
        if (!t || touchMinY === null || touchMaxY === null) return;
        const cy = t.clientY;
        if (cy - touchMinY > TOUCH_SLOP_PX) { touchMoved = true; touchMinY = cy; touchMaxY = Math.max(touchMaxY, cy); }
        else if (touchMaxY - cy > TOUCH_SLOP_PX) { touchMoved = false; touchMaxY = cy; touchMinY = Math.min(touchMinY, cy); }
        else { if (cy < touchMinY) touchMinY = cy; if (cy > touchMaxY) touchMaxY = cy; }
      }, ho);
      const finishTouch = (): void => {
        const pulled = touchMoved || el.scrollTop < startTop - 0.5;
        endHold(pulled, !pulled);
      };
      tgt.addEventListener('touchend', finishTouch, ho);
      tgt.addEventListener('touchcancel', finishTouch, ho);
    } else {
      tgt.addEventListener('pointerup', () => endHold(true), ho);
      tgt.addEventListener('pointercancel', () => endHold(false), ho);
    }
    el.ownerDocument?.defaultView?.addEventListener?.('blur', () => endHold(false), { passive: true, signal: h.signal });
  };

  let wrappedTop = false;
  const wrappedFns: Array<'scrollTo' | 'scrollBy'> = [];
  if (!opts.signal.aborted) {
    if (!Object.prototype.hasOwnProperty.call(el, 'scrollTop')) {
      let desc: PropertyDescriptor | undefined;
      for (let p = Object.getPrototypeOf(el); p && !desc; p = Object.getPrototypeOf(p)) {
        desc = Object.getOwnPropertyDescriptor(p, 'scrollTop');
      }
      if (desc?.get && desc.set) {
        const g = desc.get, s = desc.set;
        Object.defineProperty(el, 'scrollTop', {
          configurable: true,
          enumerable: desc.enumerable ?? true,
          get() { return g.call(this) as number; },
          set(v: number) {
            if (active && !opts.isAuto()) {
              const cur = g.call(this) as number, n = Number(v);
              if (cur > 0 && (Number.isFinite(n) ? n : 0) < cur - 0.5) markIntent();
            }
            s.call(this, v);
          },
        });
        wrappedTop = true;
      }
    }
    for (const k of ['scrollTo', 'scrollBy'] as const) {
      const orig = el[k];
      if (typeof orig === 'function' && !Object.prototype.hasOwnProperty.call(el, k)) {
        Object.defineProperty(el, k, {
          configurable: true,
          writable: true,
          value(...args: unknown[]) {
            if (active && !opts.isAuto()) {
              const a = args[0], raw = typeof a === 'object' && a !== null ? (a as ScrollToOptions).top : args[1];
              if (raw !== undefined) {
                const n = Number(raw), y = Number.isFinite(n) ? n : 0;
                if (k === 'scrollBy') { if (y < -0.5 && el.scrollTop > 0) markIntent(); }
                else { const cur = el.scrollTop; if (cur > 0 && y < cur - 0.5) markIntent(); }
              }
            }
            return (orig as (...a: unknown[]) => unknown).apply(this, args);
          },
        });
        wrappedFns.push(k);
      }
    }
  }
  const bindIntent = (): void => {
    actAc?.abort();
    const a = (actAc = new AbortController());
    const lo = { passive: true, signal: a.signal } as const;
    el.addEventListener('wheel', (ev) => { const w = ev as WheelEvent; if (w.deltaY < 0 && !w.ctrlKey) markIntent(); }, lo);
    el.addEventListener('touchstart', (ev) => { const t = (ev as TouchEvent).touches?.[0]; if (t) armHold(true, t.clientY); }, lo);
    el.addEventListener('pointerdown', (ev) => {
      const p = ev as PointerEvent;
      if (p.pointerType === 'touch' || holdTouch) return;
      if (p.target === el || p.button === 1) armHold(false, null);
    }, lo);
    el.addEventListener('scrollend', () => { if (!held) { until = 0; flingUntil = 0; clearDocFling(el); } }, lo);
    el.ownerDocument?.addEventListener?.('keydown', (ev) => {
      const k = ev as KeyboardEvent;
      if ((UP_KEYS.has(k.key) || (k.key === ' ' && k.shiftKey)) && !isEditableElement(k.target as Element | null)) markIntent();
    }, { passive: true, capture: true, signal: a.signal });
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true; active = false; dirty = 0; until = 0; flingUntil = 0; slots = [];
    actAc?.abort(); actAc = null;
    endHold(false);
    mo?.disconnect();
    if (wrappedTop) delete (el as { scrollTop?: number }).scrollTop;
    for (const k of wrappedFns) delete (el as unknown as Record<string, unknown>)[k];
    if (pinGuards.get(el) === guard) pinGuards.delete(el);
    ac.abort();
  };
  const guard: BottomPinGuard = {
    setActive(next) {
      if (disposed || next === active) return;
      active = next; dirty = 0;
      if (next) { bindIntent(); observe(); }
      else { actAc?.abort(); actAc = null; until = 0; if (held) endHold(!holdTouch || touchMoved, false); else flingUntil = 0; slots = []; mo?.disconnect(); }
    },
    hasIntent,
    isGesture,
    markIntent: () => markIntent(),
    isClamp() {
      if (disposed || !active || hasIntent()) return false;
      if (!dirty && mo) {
        const recs = mo.takeRecords();
        const k = recs.length ? classify(recs) : 0;
        if (k) {
          dirty = k;
          if (!queued) { queued = true; queueMicrotask(flush); }
        }
      }
      return dirty !== 0;
    },
    drain(clearIntent = false) {
      dirty = 0;
      if (active) mo?.takeRecords();
      if (clearIntent) { until = 0; flingUntil = 0; clearDocFling(el); }
    },
    isUserUp: (bp, holdRest) => Boolean(opts.isUserUp?.(bp, holdRest)),
    dispose,
  };
  if (opts.signal.aborted) dispose();
  else {
    pinGuards.set(el, guard);
    opts.signal.addEventListener('abort', dispose, { once: true, signal: ac.signal });
  }
  return guard;
}

/** Computes a padded scrollTop for a mounted feed row (accounting for log padding, reserve & dividers). */
export function computeAlignedScrollTop(
  sc: HTMLElement,
  log: HTMLElement | null,
  el: HTMLElement,
  align: 'start' | 'center' | 'end' | 'nearest',
  fallback: number,
): number {
  const sr = sc.getBoundingClientRect();
  if (sr.height <= 0) return fallback;
  const er = el.getBoundingClientRect();
  const win = sc.ownerDocument?.defaultView;
  const cs = log && typeof win?.getComputedStyle === 'function' ? win.getComputedStyle(log) : null;
  const pt = cs ? parsePx(cs.paddingTop) : 0;
  const pb = cs ? parsePx(cs.paddingBottom) : 0;
  const ch = sc.clientHeight, top = sc.scrollTop;
  const st = top + (er.top - sr.top), en = st + er.height;
  const avail = Math.max(0, ch - pt - pb), startTop = st - pt, endTop = en + pb - ch;
  const want = align === 'start' ? startTop
    : align === 'end' ? endTop
    : align === 'center' ? startTop - (avail - er.height) * 0.5
    : er.top < sr.top + pt ? startTop
    : er.bottom > sr.top + ch - pb ? (er.height >= avail ? startTop : endTop)
    : top;
  return Math.max(0, Math.min(Math.max(0, sc.scrollHeight - ch), want));
}

export const KB_DISMISS_SLOP_PX = 16;
export const KB_DISMISS_EDGE_PX = 20;
const KB_DISMISS_COMPOSER_SEL = 'imp-omnibox,imp-composer';
const KB_DISMISS_EXCLUDE_SEL = [
  'imp-omnibox', 'imp-composer', '[data-slot="bottombar"]', '[popover]',
  '[data-part="popup"]', '[data-part="attachments"]', '[data-part="attach-picker"]', '[data-part="attach-tray"]',
  'dialog', 'imp-dialog', 'imp-confirm-gate', 'imp-popover', 'imp-menu', 'imp-sheet',
  'imp-drawer:not([pin="docked"])', '[role="dialog"]', '[role="alertdialog"]', '[role="menu"]',
  '[aria-modal="true"]', '[data-overlay]:not([data-overlay="false"])', '[data-kb-keep-open]', '[data-imp-preserve-overlays]',
].join(',');
const kbDismissDocs = new WeakMap<Document, number>();

export interface KeyboardScrollDismissOptions {
  readonly signal?: AbortSignal;
  readonly onDismiss?: (el: HTMLElement) => void;
}

/** True while an active mobile touch gesture is armed to dismiss (or just dismissed) a focused composer keyboard. */
export function isKeyboardDismissActive(doc: Document | null | undefined): boolean {
  return Boolean(doc && (kbDismissDocs.get(doc) ?? 0) > 0);
}

/** Passively blurs a focused omnibox/composer once on deliberate mobile downward touch drag or downward scroll. */
export function attachKeyboardScrollDismiss(
  host: HTMLElement,
  opts: KeyboardScrollDismissOptions = {},
): () => void {
  const doc = host.ownerDocument;
  const win = doc?.defaultView ?? null;
  if (!doc || !win || opts.signal?.aborted) return () => {};
  const ac = new AbortController();
  opts.signal?.addEventListener('abort', () => ac.abort(), { once: true, signal: ac.signal });
  let gestureAc: AbortController | null = null;
  let armed = false;
  const clear = (): void => {
    if (armed) {
      armed = false;
      const next = (kbDismissDocs.get(doc) ?? 1) - 1;
      if (next > 0) kbDismissDocs.set(doc, next);
      else kbDismissDocs.delete(doc);
    }
    if (gestureAc) { const g = gestureAc; gestureAc = null; g.abort(); }
  };
  ac.signal.addEventListener('abort', clear, { once: true });

  host.addEventListener('touchstart', (ev: TouchEvent) => {
    clear();
    const t0 = ev.touches[0];
    if (ac.signal.aborted || host.inert || ev.touches.length !== 1 || !t0 || !isMobileKeyboardViewport(win)) return;
    const ae = doc.activeElement as HTMLElement | null;
    if (!ae || !isEditableElement(ae) || !ae.closest?.(KB_DISMISS_COMPOSER_SEL) || !host.contains(ae) || typeof ae.blur !== 'function') return;
    if (getActiveModalRoot(doc)) return;
    const raw = ev.target as { nodeType?: number; parentElement?: Element | null } | null;
    const targetEl = raw?.nodeType === 1 ? (raw as unknown as Element) : (raw?.parentElement ?? null);
    if (!targetEl || !host.contains(targetEl) || isEditableElement(targetEl) || targetEl.closest?.(KB_DISMISS_EXCLUDE_SEL)) return;
    const vw = win.visualViewport?.width || win.innerWidth || 0;
    const vh = win.innerHeight || 0;
    if (
      (vw > KB_DISMISS_EDGE_PX * 2 && (t0.clientX <= KB_DISMISS_EDGE_PX || t0.clientX >= vw - KB_DISMISS_EDGE_PX)) ||
      (vh > KB_DISMISS_EDGE_PX * 2 && (t0.clientY <= KB_DISMISS_EDGE_PX || t0.clientY >= vh - KB_DISMISS_EDGE_PX))
    ) return;

    const scrollers = new Map<HTMLElement, number>();
    const gcs = typeof win.getComputedStyle === 'function' ? win.getComputedStyle.bind(win) : null;
    for (let cur: Element | null = targetEl; cur && host.contains(cur); cur = cur.parentElement) {
      const el = cur as HTMLElement;
      if (el.clientHeight > 0 && el.scrollTop + el.clientHeight < el.scrollHeight - SCROLL_EPS_PX) {
        const oy = gcs ? gcs(el).overflowY : '';
        if (oy === 'auto' || oy === 'scroll' || oy === 'overlay') scrollers.set(el, el.scrollTop);
      }
      if (cur === host) break;
    }

    armed = true;
    kbDismissDocs.set(doc, (kbDismissDocs.get(doc) ?? 0) + 1);
    const gac = (gestureAc = new AbortController());
    const id = t0.identifier, sx = t0.clientX, sy = t0.clientY;
    let axis: 'none' | 'v' | 'done' = 'none';
    let sawUp = false;
    const dismiss = (): void => {
      if (axis === 'done') return;
      axis = 'done';
      if (doc.activeElement === ae) {
        ae.blur();
        opts.onDismiss?.(ae);
      }
    };
    const copt = { passive: true, capture: true, signal: gac.signal } as const;
    const bopt = { passive: true, signal: gac.signal } as const;
    doc.addEventListener('touchmove', (mv: TouchEvent) => {
      if (axis === 'done') return;
      const t = mv.touches[0];
      if (mv.touches.length !== 1 || !t || t.identifier !== id) { axis = 'done'; return; }
      const dx = t.clientX - sx, dy = t.clientY - sy;
      const ax = Math.abs(dx), ay = Math.abs(dy);
      if (axis === 'none') {
        if (ax < KB_DISMISS_SLOP_PX && ay < KB_DISMISS_SLOP_PX) return;
        if (ay <= ax) { axis = 'done'; return; }
        axis = 'v';
      }
      if (dy >= KB_DISMISS_SLOP_PX) { dismiss(); return; }
      if (dy <= -KB_DISMISS_SLOP_PX) {
        sawUp = true;
        for (const [el, baseTop] of scrollers) {
          if (el.scrollTop > baseTop + SCROLL_EPS_PX) { dismiss(); return; }
        }
      }
    }, copt);
    if (scrollers.size > 0) {
      host.addEventListener('scroll', (sev: Event) => {
        if (axis === 'done') return;
        const el = sev.target as HTMLElement | null;
        if (!el || !scrollers.has(el)) return;
        const baseTop = scrollers.get(el)!;
        if (axis === 'none') scrollers.set(el, el.scrollTop);
        else if (sawUp && el.scrollTop > baseTop + SCROLL_EPS_PX) dismiss();
      }, copt);
    }
    const clearSoon = (): void => { queueMicrotask(() => { if (gestureAc === gac) clear(); }); };
    doc.addEventListener('touchend', clearSoon, copt);
    doc.addEventListener('touchcancel', clearSoon, copt);
    doc.addEventListener('touchend', clear, bopt);
    doc.addEventListener('touchcancel', clear, bopt);
    win.addEventListener?.('blur', clear, bopt);
    doc.addEventListener('visibilitychange', () => { if (doc.hidden) clear(); }, bopt);
  }, { passive: true, capture: true, signal: ac.signal });

  return () => { ac.abort(); };
}

const INACTIVE_ATTRS = ['hidden', 'data-pane-inactive', 'data-detail-hidden'];

interface VisSub {
  readonly host: Element;
  readonly sync: () => void;
}
interface DocVisTracker {
  readonly subs: Set<VisSub>;
  readonly mo: MutationObserver | null;
}
const visTrackers = new WeakMap<Document, DocVisTracker>();
const paneA11y = new WeakMap<HTMLElement, { readonly ownedInert: boolean; readonly prevAria: string | null }>();

/** True when `el` is marked inactive (`<imp-split data-detail-hidden>` stays active). */
export function isSelfInactivePane(el: Element | null | undefined): boolean {
  if (!el) return false;
  if ((el as HTMLElement).hidden || el.hasAttribute?.('hidden')) return true;
  if (el.getAttribute?.('data-pane-inactive') === 'true') return true;
  return el.tagName !== 'IMP-SPLIT' && el.getAttribute?.('data-detail-hidden') === 'true';
}

/** Returns true when `el` or any ancestor is marked hidden/inactive (zero layout reads). */
export function isInInactivePane(el: Element | null | undefined): boolean {
  for (let cur: Element | null | undefined = el; cur; cur = cur.parentElement) {
    if (isSelfInactivePane(cur)) return true;
  }
  return false;
}

function dispatchVis(tr: DocVisTracker, roots: Iterable<Node>): void {
  const hits: VisSub[] = [];
  const seen = new Set<VisSub>();
  for (const root of roots) {
    const el = root as Element;
    const hasKids = Boolean(el.firstChild) && typeof el.contains === 'function';
    for (const sub of tr.subs) {
      if (seen.has(sub)) continue;
      if (root === sub.host || (hasKids && el.contains(sub.host))) {
        seen.add(sub);
        hits.push(sub);
      }
    }
  }
  if (hits.length > 1) {
    hits.sort((a, b) => {
      if (a.host === b.host || typeof a.host.compareDocumentPosition !== 'function') return 0;
      const pos = a.host.compareDocumentPosition(b.host);
      return pos & 2 ? 1 : pos & 4 ? -1 : 0;
    });
  }
  for (const sub of hits) {
    if (tr.subs.has(sub)) sub.sync();
  }
}

function subscribeVis(host: Element, sync: () => void): () => void {
  const doc = host.ownerDocument;
  if (!doc) return () => {};
  let tr = visTrackers.get(doc);
  if (!tr) {
    const subs = new Set<VisSub>();
    let mo: MutationObserver | null = null;
    if (doc.documentElement && typeof MutationObserver === 'function') {
      mo = new MutationObserver((recs) => {
        const roots = new Set<Node>();
        for (const r of recs) {
          const t = r.target;
          if (r.attributeName === 'data-detail-hidden' && (t as Element).tagName === 'IMP-SPLIT') continue;
          roots.add(t);
        }
        if (roots.size && tr) dispatchVis(tr, roots);
      });
      mo.observe(doc.documentElement, { attributes: true, subtree: true, attributeFilter: INACTIVE_ATTRS });
    }
    tr = { subs, mo };
    visTrackers.set(doc, tr);
  }
  const active = tr;
  const sub: VisSub = { host, sync };
  active.subs.add(sub);
  return () => {
    if (!active.subs.delete(sub) || active.subs.size > 0) return;
    if (visTrackers.get(doc) === active) visTrackers.delete(doc);
    active.mo?.disconnect();
  };
}

/** Syncs `inert` and `aria-hidden` on an inactive or exiting pane and flushes visibility subscribers. */
export function syncPaneContainment(el: HTMLElement): boolean {
  const inactive = isSelfInactivePane(el) || el.getAttribute?.('data-slide-state') === 'exiting';
  if (inactive) {
    if (!paneA11y.has(el)) {
      paneA11y.set(el, {
        ownedInert: !(el.inert || el.hasAttribute?.('inert')),
        prevAria: el.getAttribute?.('aria-hidden') ?? null,
      });
    }
    const ae = el.ownerDocument?.activeElement as (Element & { blur?: () => void }) | null | undefined;
    if (ae && (ae === el || el.contains?.(ae))) ae.blur?.();
    if (!el.inert) el.inert = true;
    if (el.getAttribute?.('aria-hidden') !== 'true') el.setAttribute('aria-hidden', 'true');
  } else {
    const saved = paneA11y.get(el);
    if (saved) {
      paneA11y.delete(el);
      if (saved.ownedInert && !el.hasAttribute?.('data-offscreen') && !el.hasAttribute?.('data-collapsed')) {
        el.inert = false;
        el.removeAttribute?.('inert');
      }
      if (saved.prevAria === null) el.removeAttribute?.('aria-hidden');
      else el.setAttribute('aria-hidden', saved.prevAria);
    }
  }
  const doc = el.ownerDocument;
  const tr = doc ? visTrackers.get(doc) : undefined;
  if (tr) dispatchVis(tr, [el]);
  return inactive;
}

export interface VisibleResizeObserverOptions {
  readonly signal?: AbortSignal;
  /** Primary container target kept observed while 0-sized (without inactive attrs) to detect CSS reveal. */
  readonly probe?: Element;
  readonly onHide?: () => void;
  readonly onResume?: () => void;
}

export interface VisibleResizeObserver {
  readonly paused: boolean;
  observe(target: Element, options?: ResizeObserverOptions): void;
  unobserve(target: Element): void;
  sync(): void;
  disconnect(): void;
}

function isZeroEntry(e: ResizeObserverEntry, contentOnly = false): boolean {
  const primary = contentOnly ? e.contentBoxSize?.[0] : e.borderBoxSize?.[0];
  if (primary) return primary.inlineSize <= 0 || primary.blockSize <= 0;
  const cr = e.contentRect;
  if (cr) return cr.width <= 0 || cr.height <= 0;
  const bb = e.borderBoxSize?.[0];
  return Boolean(bb && (bb.inlineSize <= 0 || bb.blockSize <= 0));
}

/** Pauseable `ResizeObserver` that detaches while `host` is inactive or `probe` is 0-sized. */
export function createVisibleResizeObserver(
  host: Element,
  onResize: (entries: readonly ResizeObserverEntry[]) => void,
  opts: VisibleResizeObserverOptions = {},
): VisibleResizeObserver {
  const probe = opts.probe;
  const targets = new Map<Element, ResizeObserverOptions | undefined>();
  const attached = new Set<Element>();
  let paused = isInInactivePane(host);
  let zeroPaused = false;
  let resuming = false;
  let disposed = false;

  const attachOne = (t: Element, o: ResizeObserverOptions | undefined): void => {
    if (!ro || attached.has(t)) return;
    attached.add(t);
    if (o) ro.observe(t, o);
    else ro.observe(t);
  };
  const detachOne = (t: Element): void => {
    if (!attached.delete(t)) return;
    if (ro && typeof ro.unobserve === 'function') ro.unobserve(t);
  };
  const attachAll = (): void => {
    if (!ro || disposed || paused) return;
    if (zeroPaused) {
      if (probe && targets.has(probe)) attachOne(probe, targets.get(probe));
      return;
    }
    for (const [t, o] of targets) attachOne(t, o);
  };
  const detachAll = (): void => {
    if (!ro) return;
    attached.clear();
    ro.disconnect();
  };

  const sync = (): void => {
    if (disposed) return;
    const next = isInInactivePane(host);
    if (next === paused) return;
    paused = next;
    zeroPaused = false;
    if (next) {
      detachAll();
      opts.onHide?.();
    } else {
      resuming = true;
      try { opts.onResume?.(); } finally { resuming = false; }
      attachAll();
    }
  };

  const ro = typeof ResizeObserver === 'function' ? new ResizeObserver((raw) => {
    if (disposed) return;
    if (paused || isInInactivePane(host)) { sync(); return; }
    const entries = Array.isArray(raw) ? raw : [];
    let woke = false;
    if (entries.length > 0) {
      const pe = probe ? entries.find((e) => e.target === probe) : undefined;
      if (pe) {
        if (isZeroEntry(pe, true)) {
          if (!zeroPaused) {
            zeroPaused = true;
            for (const t of [...attached]) if (t !== probe) detachOne(t);
            opts.onHide?.();
          }
          return;
        }
        if (zeroPaused) {
          zeroPaused = false;
          woke = true;
        }
      } else if (zeroPaused || entries.every((e) => isZeroEntry(e))) {
        return;
      }
    }
    onResize(entries);
    if (woke) attachAll();
  }) : null;

  const unsub = subscribeVis(host, sync);
  const disconnect = (): void => {
    if (disposed) return;
    disposed = true;
    opts.signal?.removeEventListener('abort', disconnect);
    targets.clear();
    detachAll();
    unsub();
  };
  if (opts.signal) {
    if (opts.signal.aborted) disconnect();
    else opts.signal.addEventListener('abort', disconnect, { once: true });
  }

  return {
    get paused() { return paused; },
    observe(target, options) {
      if (disposed) return;
      targets.set(target, options);
      if (!paused && !resuming && (!zeroPaused || target === probe)) attachOne(target, options);
    },
    unobserve(target) {
      targets.delete(target);
      detachOne(target);
    },
    sync,
    disconnect,
  };
}

export interface VisibleListVirtualizerOptions {
  readonly keyOf: (target: Element) => string | undefined;
  readonly isRendering: () => boolean;
  readonly paint: (range: VirtualRange) => void;
  readonly syncSpacers: (before: number, after: number) => void;
  readonly signal: AbortSignal;
}

export interface VisibleListVirtualizerHandle {
  observe(el: Element): void;
  unobserve(el: Element): void;
  jump(top: number): void;
  rebuild(): void;
  disconnect(): void;
}

/** Pauseable vertical virtualizer binding for `<imp-list>`. */
export function attachVisibleListVirtualizer(
  el: HTMLElement,
  virt: Virtualizer,
  opts: VisibleListVirtualizerOptions,
): VisibleListVirtualizerHandle {
  const sig = opts.signal;
  let hidden = isInInactivePane(el) || el.clientHeight <= 0;
  let lastTop = hidden ? 0 : el.scrollTop;
  let lastStart = -1;
  let lastEnd = -1;
  let expTop: number | null = null;
  let paintRaf: number | null = null;
  let disposed = false;

  const cancelRaf = (): void => {
    if (paintRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(paintRaf);
    paintRaf = null;
  };
  const doPaint = (r: VirtualRange): void => {
    cancelRaf();
    lastStart = r.startIndex;
    lastEnd = r.endIndex;
    opts.paint(r);
  };
  const syncMountedSpacers = (): void => {
    const n = virt.count;
    const s = Math.max(0, Math.min(lastStart, n));
    const e = Math.max(s, Math.min(lastEnd, n));
    opts.syncSpacers(s > 0 ? virt.offsetOf(s) : 0, Math.max(0, virt.totalSize - (e < n ? virt.offsetOf(e) : virt.totalSize)));
  };
  const syncView = (force: boolean): void => {
    if (disposed || sig.aborted) return;
    if (isInInactivePane(el)) { hidden = true; return; }
    const ch = el.clientHeight;
    if (ch <= 0) { hidden = true; return; }
    const wh = hidden;
    hidden = false;
    const cur = el.scrollTop;
    if (wh && lastTop > 0 && cur === 0) {
      virt.setViewport(Math.min(lastTop, Math.max(0, virt.totalSize - ch)), ch);
      doPaint(virt.range());
      expTop = lastTop;
      el.scrollTop = lastTop;
      lastTop = el.scrollTop;
      return;
    }
    lastTop = cur;
    virt.setViewport(cur, ch);
    const r = virt.range();
    if (force || wh || r.startIndex !== lastStart || r.endIndex !== lastEnd) doPaint(r);
    else opts.syncSpacers(r.offsetBefore, r.offsetAfter);
  };
  const schedPaint = (): void => {
    if (typeof requestAnimationFrame !== 'function') { syncView(false); return; }
    if (paintRaf === null) paintRaf = requestAnimationFrame(() => { paintRaf = null; syncView(false); });
  };

  const ro = createVisibleResizeObserver(el, (entries) => {
    if (disposed || sig.aborted || opts.isRendering()) return;
    if (isInInactivePane(el) || el.clientHeight <= 0) { hidden = true; return; }
    const hasRowEntry = entries.some((e) => e.target !== el);
    if (hidden) {
      if (hasRowEntry) { schedPaint(); return; }
      syncView(false);
    }
    let dirty = false;
    let selfCh = false;
    let adj = 0;
    for (const e of entries) {
      if (e.target === el) { selfCh = true; continue; }
      const k = opts.keyOf(e.target);
      if (k === undefined) continue;
      const h = e.borderBoxSize?.[0]?.blockSize ?? (e.target as HTMLElement).offsetHeight;
      if (!Number.isFinite(h) || h <= 0) continue;
      const idx = virt.indexOfKey(k);
      if (idx >= 0 && Math.abs(h - virt.sizeOf(idx)) > 0.5) {
        adj += virt.measureIndex(idx, h);
        dirty = true;
      }
    }
    if (!dirty && !selfCh) return;
    if (dirty) {
      if (adj > 0) {
        syncMountedSpacers();
        expTop = virt.scrollOffset;
        el.scrollTop = expTop;
      } else if (adj < 0) {
        expTop = virt.scrollOffset;
        el.scrollTop = expTop;
        syncMountedSpacers();
      } else {
        syncMountedSpacers();
      }
    }
    const ch = el.clientHeight;
    lastTop = el.scrollTop;
    virt.setViewport(lastTop, ch);
    const r = virt.range();
    if (r.startIndex !== lastStart || r.endIndex !== lastEnd) {
      if (hasRowEntry) schedPaint();
      else doPaint(r);
    }
  }, {
    probe: el,
    onHide: () => { cancelRaf(); hidden = true; },
    onResume: () => { syncView(false); },
  });
  ro.observe(el);

  el.addEventListener('scroll', () => {
    if (disposed || sig.aborted) return;
    if (isInInactivePane(el) || el.clientHeight <= 0) { hidden = true; return; }
    const cur = el.scrollTop;
    if (hidden) {
      if (cur === 0 && lastTop > 0) return;
      hidden = false;
    }
    if (expTop !== null) {
      const t = expTop;
      expTop = null;
      if (Math.abs(cur - t) < 1) { lastTop = cur; return; }
    }
    syncView(false);
  }, { passive: true, signal: sig });

  const disconnect = (): void => {
    if (disposed) return;
    disposed = true;
    sig.removeEventListener('abort', disconnect);
    cancelRaf();
    ro.disconnect();
  };
  if (sig.aborted) disconnect();
  else sig.addEventListener('abort', disconnect, { once: true });

  return {
    observe: (row) => ro.observe(row, { box: 'border-box' }),
    unobserve: (row) => ro.unobserve(row),
    jump(top) {
      lastTop = Math.max(0, top);
      const ch = isInInactivePane(el) ? 0 : el.clientHeight;
      if (ch <= 0) {
        hidden = true;
        virt.setViewport(lastTop, virt.viewportSize);
        doPaint(virt.range());
        return;
      }
      hidden = false;
      virt.setViewport(lastTop, ch);
      doPaint(virt.range());
      expTop = lastTop;
      el.scrollTop = lastTop;
      lastTop = el.scrollTop;
    },
    rebuild() {
      const ch = isInInactivePane(el) ? 0 : el.clientHeight;
      if (ch <= 0) {
        hidden = true;
        const vp = virt.viewportSize;
        lastTop = Math.min(lastTop, Math.max(0, virt.totalSize - vp));
        virt.setViewport(lastTop, vp);
        doPaint(virt.range());
        return;
      }
      syncView(true);
    },
    disconnect,
  };
}

const STABLE_TOUCH_DEFER_MAX_MS = 4_000;

export interface StableScrollBodyOptions {
  readonly body: HTMLElement;
  /** Active scroll container (defaults to `body`; e.g. an enclosing `<imp-drawer>`). */
  readonly getScroller?: () => HTMLElement | null;
  /** Safety cap (ms) before flushing a swap deferred during an active touch gesture (default 4000). */
  readonly deferMaxMs?: number;
}

export interface StableScrollCommitOptions {
  /** Identity of the rendered view/tab; changing it applies immediately and resets `scrollTop` to 0. */
  readonly key: string;
  /** Optional hidden closure/callback version token appended to the DOM snapshot. */
  readonly token?: string;
  /** Bypass active-touch deferral for synchronous user-initiated mutations. */
  readonly immediate?: boolean;
}

export interface StableScrollBodyHandle {
  /** Attaches passive document touch tracking scoped to `signal` (replaces any prior binding). */
  bind(signal: AbortSignal): void;
  /**
   * Builds candidate content into a detached stage (whose post-commit `querySelector*` calls
   * delegate to the live `body`), skips identical renders, defers same-key updates during active
   * touch gestures, swaps via insert-before-remove preserving `scrollTop`, and resets `scrollTop`
   * on key changes. `build` may return an extra closure-revision token.
   */
  commit(
    opts: StableScrollCommitOptions,
    build: (target: HTMLElement) => string | void,
  ): 'applied' | 'noop' | 'deferred';
  /** Clears cached key/snapshot and any deferred swap (optionally resetting `scrollTop` to 0). */
  reset(resetScroll?: boolean): void;
}

function pushTok(out: string[], s: string): void {
  out.push(String(s.length), ':', s);
}

function snapOptions(list: readonly unknown[], out: string[]): void {
  out.push('[', String(list.length), ':');
  for (const item of list) {
    if (!item || typeof item !== 'object') { pushTok(out, String(item)); continue; }
    const r = item as Record<string, unknown>;
    pushTok(out, String(r['value'] ?? ''));
    pushTok(out, String(r['label'] ?? ''));
    out.push(r['disabled'] ? '1' : '0');
    if (Array.isArray(r['options'])) snapOptions(r['options'], out);
  }
  out.push(']');
}

function snapNode(node: Node, out: string[]): void {
  const nt = node.nodeType;
  if (nt !== 1) {
    out.push('N', String(nt), ':');
    pushTok(out, node.nodeValue ?? '');
    return;
  }
  const el = node as Element;
  const tag = el.tagName;
  out.push('E');
  pushTok(out, tag);
  const attrs = el.attributes;
  out.push(String(attrs.length), ':');
  for (let i = 0; i < attrs.length; i++) {
    const a = attrs[i]!;
    pushTok(out, a.name);
    pushTok(out, a.value);
  }
  const rec = el as unknown as Record<string, unknown>;
  if ((tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag.includes('-')) && typeof rec['value'] === 'string') {
    out.push('V');
    pushTok(out, rec['value']);
  }
  if (typeof rec['checked'] === 'boolean') out.push(rec['checked'] ? 'C1' : 'C0');
  if (Array.isArray(rec['options'])) snapOptions(rec['options'], out);
  const kids = el.childNodes;
  out.push('(', String(kids.length), ':');
  for (let i = 0; i < kids.length; i++) snapNode(kids[i]!, out);
  out.push(')');
}

/** Keeps a scrollable detail/sheet body stable across background refreshes. */
export function createStableScrollBody(opts: StableScrollBodyOptions): StableScrollBodyHandle {
  const { body, getScroller } = opts;
  const deferMaxMs = opts.deferMaxMs ?? STABLE_TOUCH_DEFER_MAX_MS;
  const scroller = (): HTMLElement => getScroller?.() ?? body;
  let curKey: string | null = null;
  let curSig = '';
  let touchActive = false;
  let bindAc: AbortController | null = null;
  let gestureAc: AbortController | null = null;
  let deferTimer: ReturnType<typeof setTimeout> | null = null;
  let flushTimer: ReturnType<typeof setTimeout> | null = null;
  let pending: { readonly key: string; readonly sig: string; readonly stage: HTMLElement } | null = null;

  const clearPending = (): void => {
    pending = null;
    if (flushTimer !== null) { clearTimeout(flushTimer); flushTimer = null; }
  };

  const containsTarget = (host: HTMLElement, target: EventTarget | null): boolean =>
    target === host || (target !== null && typeof (target as Node).nodeType === 'number' && typeof host.contains === 'function' && host.contains(target as Node));

  const apply = (key: string, sig: string, stage: HTMLElement, preserve: boolean): void => {
    clearPending();
    const sc = scroller();
    const prevTop = preserve ? sc.scrollTop : 0;
    const old = Array.from(body.childNodes);
    const frag = body.ownerDocument.createDocumentFragment();
    frag.append(...Array.from(stage.childNodes));
    body.append(frag);
    for (const n of old) n.remove();
    curKey = key;
    curSig = sig;
    if (preserve) {
      if (sc.scrollTop !== prevTop) sc.scrollTop = prevTop;
    } else {
      if (sc.scrollTop !== 0) sc.scrollTop = 0;
      if (body !== sc && body.scrollTop !== 0) body.scrollTop = 0;
    }
  };

  const clearGesture = (): void => {
    touchActive = false;
    if (deferTimer !== null) { clearTimeout(deferTimer); deferTimer = null; }
    if (gestureAc) { const g = gestureAc; gestureAc = null; g.abort(); }
  };

  const endTouch = (): void => {
    clearGesture();
    if (!pending || flushTimer !== null) return;
    // Defer one macrotask so a tap's trailing click lands on the original connected control.
    flushTimer = setTimeout(() => {
      flushTimer = null;
      const next = pending;
      if (!next || touchActive) return;
      const ae = body.ownerDocument?.activeElement ?? null;
      if (
        (ae && containsTarget(body, ae) && isEditableElement(ae)) ||
        body.querySelector('[role="combobox"][aria-expanded="true"]') !== null
      ) {
        clearPending();
        return;
      }
      apply(next.key, next.sig, next.stage, curKey === next.key);
    }, 0);
  };

  return {
    bind(signal) {
      bindAc?.abort();
      bindAc = null;
      if (signal.aborted) return;
      const doc = body.ownerDocument;
      if (!doc || typeof doc.addEventListener !== 'function') return;
      const win = doc.defaultView;
      const ac = (bindAc = new AbortController());
      const stop = (): void => { clearGesture(); clearPending(); if (bindAc === ac) bindAc = null; };
      ac.signal.addEventListener('abort', stop, { once: true });
      signal.addEventListener('abort', () => ac.abort(), { once: true, signal: ac.signal });
      doc.addEventListener('touchstart', (ev: TouchEvent) => {
        if (!containsTarget(body, ev.target) && !containsTarget(scroller(), ev.target)) return;
        if (flushTimer !== null) { clearTimeout(flushTimer); flushTimer = null; }
        clearGesture();
        touchActive = true;
        deferTimer = setTimeout(endTouch, deferMaxMs);
        const gac = (gestureAc = new AbortController());
        const gopt = { passive: true, capture: true, signal: gac.signal } as const;
        doc.addEventListener('touchend', (te: TouchEvent) => { if (!te.touches?.length) endTouch(); }, gopt);
        doc.addEventListener('touchcancel', endTouch, gopt);
        win?.addEventListener?.('blur', endTouch, { passive: true, signal: gac.signal });
        doc.addEventListener('visibilitychange', () => { if (doc.hidden) endTouch(); }, { passive: true, signal: gac.signal });
      }, { passive: true, capture: true, signal: ac.signal });
    },
    commit(cOpts, build) {
      const stage = body.ownerDocument.createElement('div');
      const origQs = stage.querySelector.bind(stage);
      const origQsa = stage.querySelectorAll.bind(stage);
      let built = false;
      stage.querySelector = ((sel: string) => (built ? body.querySelector(sel) : origQs(sel))) as typeof stage.querySelector;
      stage.querySelectorAll = ((sel: string) => (built ? body.querySelectorAll(sel) : origQsa(sel))) as typeof stage.querySelectorAll;
      const extra = build(stage);
      built = true;
      const parts: string[] = [];
      pushTok(parts, cOpts.token ?? '');
      pushTok(parts, typeof extra === 'string' ? extra : '');
      const kids = stage.childNodes;
      parts.push(String(kids.length), ':');
      for (let i = 0; i < kids.length; i++) snapNode(kids[i]!, parts);
      const sig = parts.join('');
      const sameKey = curKey === cOpts.key;
      if (sameKey && curSig === sig && (body.firstChild !== null || stage.firstChild === null)) {
        clearPending();
        return 'noop';
      }
      if (sameKey && touchActive && !cOpts.immediate) {
        pending = { key: cOpts.key, sig, stage };
        return 'deferred';
      }
      apply(cOpts.key, sig, stage, sameKey);
      return 'applied';
    },
    reset(resetScroll = false) {
      clearPending();
      curKey = null;
      curSig = '';
      if (!resetScroll) return;
      const sc = scroller();
      if (sc.scrollTop !== 0) sc.scrollTop = 0;
      if (body !== sc && body.scrollTop !== 0) body.scrollTop = 0;
    },
  };
}

/** Shared critically-damped pane/overlay slide timings (ms; scaled by `--imp-motion-scale`). */
export const PANE_ENTER_MS = 175;
export const PANE_EXIT_MS = 125;
export type PaneSlideSide = 'start' | 'end' | 'top' | 'bottom';
export interface PaneSlideOptions {
  readonly side?: PaneSlideSide;
  readonly sizePx?: number;
  readonly instant?: boolean;
  readonly signal?: AbortSignal;
  readonly onSettled?: () => void;
}
export const OVERLAY_ESC_SEQ = Symbol.for('imp.overlay.escSeq');
type LockMap = WeakMap<Document, { n: number; ov: string; sx: number; sy: number }>;
const OVERLAY_LOCK = Symbol.for('imp.overlay.scrollLock');
const NO_SWIPE = 'input[type="range"],[role="slider"],imp-slider,imp-canvas-annotator,iframe,imp-frame,[data-no-edge-swipe]';

export function setOverlayScrollLock(d: Document, on: boolean): void {
  const m = (((globalThis as Record<symbol, LockMap | undefined>)[OVERLAY_LOCK]) ??= new WeakMap());
  const c = m.get(d); const h = d.documentElement; const w = d.defaultView;
  if (on) { if (c) c.n++; else m.set(d, { n: 1, ov: h.style.overflow, sx: w?.scrollX ?? 0, sy: w?.scrollY ?? 0 }); h.style.overflow = 'hidden'; }
  else if (c && --c.n <= 0) {
    h.style.overflow = c.ov; m.delete(d);
    if (w && typeof w.scrollTo === 'function' && ((w.scrollX ?? 0) !== c.sx || (w.scrollY ?? 0) !== c.sy)) w.scrollTo(c.sx, c.sy);
  }
}
export function isRtl(el: HTMLElement): boolean {
  const doc = el.ownerDocument;
  for (let cur: Element | null = el; cur;) {
    const inl = (cur as { style?: { direction?: string } }).style?.direction?.toLowerCase();
    if (inl === 'rtl' || inl === 'ltr') return inl === 'rtl';
    const d = cur.getAttribute?.('dir')?.toLowerCase();
    if (d === 'rtl' || d === 'ltr') return d === 'rtl';
    if (d === 'auto') return doc?.defaultView?.getComputedStyle?.(el).direction === 'rtl';
    let next: Element | null = cur.parentElement ?? null;
    if (!next && typeof cur.getRootNode === 'function') {
      const rn = cur.getRootNode() as { host?: Element | null } | null;
      if (rn && rn !== doc && rn.host && rn.host !== cur) next = rn.host;
    }
    cur = next;
  }
  return false;
}
export function createBoolSignal() {
  let v = false; const s = new Set<(b: boolean) => void>();
  return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } };
}
export function upgradeProps(el: object, ks: readonly string[]): void {
  const r = el as Record<string, unknown>;
  for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; }
}
export const TAB_SEL = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
export const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
export const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
export const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
export const stampEsc = (el: HTMLElement): void => { const g = globalThis as Record<symbol, number | undefined>; el.dataset['impEsc'] = String((g[OVERLAY_ESC_SEQ] = (g[OVERLAY_ESC_SEQ] ?? 0) + 1)); };
export const isTopEsc = (r: HTMLElement): boolean => !isElementInert(r) && !Array.from(r.ownerDocument.querySelectorAll<HTMLElement>('[data-imp-esc]')).some((p) => p !== r && !isElementInert(p) && Number(p.dataset['impEsc']) > Number(r.dataset['impEsc']));
/** Returns `true` when `target` lies inside a horizontally scrollable descendant, frame, or drag control of `host`. */
export function isInHorizontalScroller(host: HTMLElement, target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object' || (target as Partial<Element>).nodeType !== 1) return false;
  const el0 = target as Element;
  const hit = typeof el0.closest === 'function' ? el0.closest(NO_SWIPE) : null;
  if (hit && hit !== host && (typeof host.contains !== 'function' || host.contains(hit))) return true;
  const win = host.ownerDocument?.defaultView;
  for (let el: Element | null = el0; el && el !== host; el = el.parentElement) {
    const ox = el.scrollWidth > el.clientWidth + 1 && win ? win.getComputedStyle(el).overflowX : '';
    if (ox === 'auto' || ox === 'scroll') return true;
  }
  return false;
}

interface SlideRec {
  sp: SpringController; open: boolean; side: PaneSlideSide; prevSide: string | undefined;
  gc: string; gr: string; hadGrid: boolean; tok: number;
  onSettled: (() => void) | undefined; off: (() => void) | null;
}
const slides = new WeakMap<HTMLElement, SlideRec>();
const syncA11y = (el: HTMLElement): void => { if (typeof el.setAttribute === 'function') syncPaneContainment(el); };
const restoreGrid = (el: HTMLElement, r: SlideRec): void => {
  const st = el.style;
  if (!st) return;
  st.removeProperty('--_slide-sz');
  if (r.hadGrid) { if (!st.gridColumn) st.gridColumn = r.gc; if (!st.gridRow) st.gridRow = r.gr; r.hadGrid = false; }
};
const clearSlide = (el: HTMLElement, r: SlideRec): void => {
  slides.delete(el); r.tok++; r.off?.(); r.off = null;
  delete el.dataset['slideState'];
  if (r.prevSide === undefined) delete el.dataset['slideSide']; else el.dataset['slideSide'] = r.prevSide;
  restoreGrid(el, r);
};

/** Cancels any in-flight pane slide; optionally invokes its deferred `onSettled` callback first. */
export function cancelPaneSlide(el: HTMLElement, settle = false): void {
  const r = slides.get(el);
  if (!r) return;
  const cb = settle ? r.onSettled : undefined;
  clearSlide(el, r); r.sp.stop(); cb?.(); syncA11y(el);
}

/** Shared interruptible pane slide lifecycle; caller supplies the compositor transform formatter. */
export function runPaneSlide(
  el: HTMLElement, open: boolean, fmt: (xPct: number, yPct: number) => string, opts?: PaneSlideOptions,
): boolean {
  const st = el.style, sig = opts?.signal, side: PaneSlideSide = opts?.side ?? (el.dataset['slideSide'] as PaneSlideSide | undefined) ?? 'end';
  const skip = Boolean(opts?.instant || sig?.aborted || !el.isConnected || !st || typeof el.animate !== 'function' || isHydrating() || isReducedMotion(el));
  let r = slides.get(el);
  const bindSig = (rec: SlideRec): void => {
    rec.off?.(); rec.off = null;
    if (!sig) return;
    const fn = (): void => cancelPaneSlide(el, false);
    sig.addEventListener('abort', fn, { once: true });
    rec.off = () => sig.removeEventListener('abort', fn);
  };
  if (r && !skip && r.open === open && r.side === side) {
    if (opts?.onSettled) r.onSettled = opts.onSettled;
    if (sig) bindSig(r);
    return true;
  }
  const vert = side === 'top' || side === 'bottom';
  const tgt = open ? 0 : 100;
  const atTarget = Boolean(r && Math.abs(r.sp.value.peek() - tgt) <= 0.01 && Math.abs(r.sp.velocity()) <= 0.001);
  const sz = open || skip || atTarget ? 0 : (opts?.sizePx ?? (vert ? el.offsetHeight : el.offsetWidth));
  if (skip || atTarget || (!open && !(sz > 0))) {
    if (r) { clearSlide(el, r); r.sp.stop(); }
    opts?.onSettled?.(); syncA11y(el);
    return false;
  }
  if (!r) {
    const rec: SlideRec = {
      sp: null as unknown as SpringController, open, side, prevSide: el.dataset['slideSide'],
      gc: '', gr: '', hadGrid: false, tok: 0, onSettled: opts?.onSettled, off: null,
    };
    rec.sp = spring(open ? 100 : 0, {
      preset: 'snappy', root: el,
      effects: () => {
        const s = rec.side, vAxis = s === 'top' || s === 'bottom';
        const sgn = vAxis ? (s === 'bottom' ? 1 : -1) : (s === 'end' ? 1 : -1) * (isRtl(el) ? -1 : 1);
        return [{ element: el, transform: (v) => { const n = Math.round(v * 100) / 100, d = n ? sgn * n : 0; return fmt(vAxis ? 0 : d, vAxis ? d : 0); } }];
      },
    });
    slides.set(el, (r = rec));
  }
  const rec = r, tok = ++rec.tok;
  rec.open = open; rec.side = side; rec.onSettled = opts?.onSettled;
  el.dataset['slideSide'] = side;
  el.dataset['slideState'] = open ? 'entering' : 'exiting';
  if (open) restoreGrid(el, rec);
  else {
    if (!rec.hadGrid) { rec.gc = st.gridColumn; rec.gr = st.gridRow; rec.hadGrid = true; }
    st.gridColumn = st.gridRow = '';
    st.setProperty('--_slide-sz', `${Math.round(sz)}px`);
  }
  syncA11y(el); bindSig(rec);
  const done = (): void => {
    if (slides.get(el) !== rec || rec.tok !== tok) return;
    const cb = rec.onSettled; clearSlide(el, rec); cb?.(); syncA11y(el);
  };
  void rec.sp.retarget(tgt, { durationMs: open ? PANE_ENTER_MS : PANE_EXIT_MS }).then(done);
  return true;
}
