// Shared mobile virtual-keyboard scroll-anchoring, inactive-pane containment & pauseable ResizeObserver helpers.
import { isEditableElement } from '../core/focus';
import type { VirtualRange, Virtualizer } from '../core/virtual';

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

  /** Marks the scroller hidden without reading layout so the next visible sample re-baselines cleanly. */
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
  let ro: VisibleResizeObserver | null = null;
  let vvAc: AbortController | null = null;
  let vvRef: VisualViewport | null = null;
  let lastSeenCh = isInInactivePane(el) ? 0 : (el.clientHeight || 0);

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
    if (ac.signal.aborted || isInInactivePane(el)) return false;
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
      ro = createVisibleResizeObserver(el, () => { sync(); }, {
        probe: el,
        onHide: () => { lastSeenCh = 0; anchor.markHidden(); },
        onResume: () => { sync(); },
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

/**
 * Returns true when `el` itself carries an inactive-pane attribute (zero layout reads).
 * `<imp-split data-detail-hidden="true">` is excluded because its primary pane remains visible.
 */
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

/**
 * Synchronously toggles `inert` and `aria-hidden="true"` on an inactive `<imp-pane>` (blurring any
 * focused descendant first and preserving caller-owned attributes), then flushes visibility
 * subscribers inside `el` in ancestor-before-descendant order.
 */
export function syncPaneContainment(el: HTMLElement): boolean {
  const inactive = isSelfInactivePane(el);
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

/**
 * Wraps `ResizeObserver` so targets disconnect while `host` sits inside an inactive pane and
 * short-circuit (keeping only `probe` observed) while `probe` is 0-sized, re-observing cleanly on
 * reveal via one shared ref-counted document `MutationObserver`.
 */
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

/**
 * Pauseable vertical virtualizer binding for `<imp-list>` replacing `Virtualizer.attach()`'s
 * always-on `ResizeObserver` while preserving mounted rows, item measurements, and scroll offset
 * across inactive/hidden/0-sized transitions.
 */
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

/**
 * Keeps a scrollable detail/sheet body stable across background refreshes without forcing
 * `*_render.ts` callers to touch `scrollTop` or timers directly.
 */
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
