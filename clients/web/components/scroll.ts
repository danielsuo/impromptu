// <imp-scroll> — native 60fps scroll container, sticky pin="bottom", opt-in root PTR & progressive load-more (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { getActiveModalRoot } from '../core/focus';
import { isInOsEdgeGuard } from '../core/gesture';
import { getMotionScale, presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type ReadonlySignal, type Signal, computed, effect, signal } from '../core/reactive';
import { BOTTOM_THRESHOLD_PX, type BottomPinGuard, type KeyboardScrollAnchorHandle, type VisibleResizeObserver, attachBottomPinGuard, attachKeyboardScrollAnchor, createVisibleResizeObserver, isInInactivePane, isKeyboardDismissActive, isScrollGestureActive, noteScrollBaseline, onScrollBaseline, upgradeProps } from './scroll_helpers';
import type { RowSwipeHandle, RowSwipeOptions } from './swipe_helpers';

export type ScrollAxis = 'y' | 'x' | 'both'; export type ScrollPin = 'none' | 'bottom';
export type ScrollLoadDir = 'start' | 'end'; export type ScrollLoadMoreState = 'idle' | 'loading' | 'error' | 'exhausted';
export type ScrollRefreshHandler = () => Promise<void>; export type ScrollLoadMoreHandler = () => void | Promise<void>;
interface StartAnchor { readonly el: HTMLElement | null; readonly relTop: number; readonly top: number; readonly h: number; }
export { BOTTOM_THRESHOLD_PX }; export const LOAD_MORE_THRESHOLD_PX = 64;
const PTR_THRESHOLD_PX = 64, PTR_SLOP_PX = 10, BOUNDARY_EPS_PX = 1;
const PTR_BLOCK_SEL = 'dialog,imp-dialog,imp-sheet,imp-drawer,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay],[data-ptr-block]';
let swipeLoad: Promise<typeof import('./swipe_helpers')> | null = null;
const loadSwipe = (): Promise<typeof import('./swipe_helpers')> => (swipeLoad ??= import('./swipe_helpers.js').catch((e: unknown) => { swipeLoad = null; throw e; }));
export class ImpScroll extends HTMLElement {
  static readonly observedAttributes = ['axis', 'pin', 'bounce', 'fade', 'has-more', 'load-dir'];
  private readonly _atBottom: Signal<boolean> = signal(true); private readonly _unread: Signal<number> = signal(0);
  private readonly _refreshing: Signal<boolean> = signal(false); private readonly _loadingMore: Signal<boolean> = signal(false);
  private readonly _pinSig: Signal<ScrollPin> = signal('none');
  private _onRefresh: ScrollRefreshHandler | null = null; private _inflight: Promise<void> | null = null;
  private _onLoadMore: ScrollLoadMoreHandler | null = null; private _moreInflight: Promise<void> | null = null;
  private _rowSwipe: RowSwipeOptions | null = null; private _swipeAc: AbortController | null = null; private _swipeH: RowSwipeHandle | null = null; private _swipeTok = 0;
  private _ac: AbortController | null = null; private _ptrAc: AbortController | null = null; private _morePressAc: AbortController | null = null;
  private _mo: MutationObserver | null = null; private _ro: VisibleResizeObserver | null = null;
  private _jumpAnchor: HTMLDivElement | null = null; private _jumpBtn: HTMLButtonElement | null = null;
  private _moreEl: HTMLDivElement | null = null; private _moreStatus: HTMLSpanElement | null = null;
  private _moreLabel: HTMLSpanElement | null = null; private _moreBtn: HTMLButtonElement | null = null;
  private _drivable: DrivableHandle | null = null; private _followRaf: number | null = null; private _kb: KeyboardScrollAnchorHandle | null = null; private _pg: BottomPinGuard | null = null;
  private _pinned = true; private _hidden = false; private _autoScroll = false; private _mutating = false; private _lastTop = 0; private _lastCh = 0; private _lastH = 0;
  private _moreBusy = false; private _moreError = false; private _moreArmed = true; private _moreSeen = false; private _moreAnchored = false;

  get axis(): ScrollAxis { const v = this.getAttribute('axis'); return v === 'x' || v === 'both' ? v : 'y'; }
  set axis(v: ScrollAxis) { this.setAttribute('axis', v === 'x' || v === 'both' ? v : 'y'); }
  get pin(): ScrollPin { return this.getAttribute('pin') === 'bottom' ? 'bottom' : 'none'; }
  set pin(v: ScrollPin) { this.setAttribute('pin', v === 'bottom' ? 'bottom' : 'none'); }
  get bounce(): boolean { return this.getAttribute('bounce') !== 'false'; }
  set bounce(v: boolean) { this.setAttribute('bounce', v ? 'true' : 'false'); }
  get fade(): boolean { return this.hasAttribute('fade') && this.getAttribute('fade') !== 'false'; }
  set fade(v: boolean) { this.toggleAttribute('fade', v); }
  get hasMore(): boolean { return this.hasAttribute('has-more') && this.getAttribute('has-more') !== 'false'; }
  set hasMore(v: boolean) { this.toggleAttribute('has-more', Boolean(v)); }
  get loadDir(): ScrollLoadDir { const v = this.getAttribute('load-dir'); return v === 'start' || v === 'end' ? v : (this.pin === 'bottom' ? 'start' : 'end'); }
  set loadDir(v: ScrollLoadDir) { this.setAttribute('load-dir', v === 'start' ? 'start' : 'end'); }
  get onRefresh(): ScrollRefreshHandler | null { return this._onRefresh; }
  set onRefresh(fn: ScrollRefreshHandler | null) { this._onRefresh = fn; if (this.isConnected) { this._bindPtr(); this._drivable?.bumpEpoch(); } }
  get onLoadMore(): ScrollLoadMoreHandler | null { return this._onLoadMore; }
  set onLoadMore(fn: ScrollLoadMoreHandler | null) { this._onLoadMore = typeof fn === 'function' ? fn : null; if (this.isConnected) { this._syncMore(); this._drivable?.bumpEpoch(); } }
  get rowSwipe(): RowSwipeOptions | null { return this._rowSwipe; }
  set rowSwipe(opts: RowSwipeOptions | null) { this._rowSwipe = opts && typeof opts === 'object' ? opts : null; if (this.isConnected) this._bindSwipe(); }
  get atBottom(): ReadonlySignal<boolean> { return this._atBottom; }
  get unreadCount(): ReadonlySignal<number> { return this._unread; }
  get refreshing(): ReadonlySignal<boolean> { return this._refreshing; }
  get loadingMore(): ReadonlySignal<boolean> { return this._loadingMore; }
  scrollToOffset(top: number): void {
    this._cancelFollow(); if (isInInactivePane(this)) { this._hidden = true; this._lastTop = Math.max(0, top); this._kb?.sync(); if (this._moreBusy) this._moreAnchored = true; return; } const ch = this.clientHeight; const sh = this.scrollHeight; const wh = this._hidden; const max = Math.max(0, sh - ch);
    this._writeTop(Math.max(0, ch > 0 ? Math.min(max, top) : top), false, ch, sh); if (ch > 0 && !wh) this._kb?.noteScroll(this._lastTop); else { if (wh && ch > 0) this._kb?.reset(); this._kb?.sync(); }
    if (this._moreBusy) this._moreAnchored = true;
  }
  scrollToBottom(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); const recs = this._mo?.takeRecords(); const wasInt = Boolean(this._pg?.hasIntent()); this._pg?.drain(true);
    if (recs?.some((m) => m.type === 'childList' && m.target === this)) { this._ensureMore(); if (this.pin === 'bottom') this._ensureJump(); }
    const hid = isInInactivePane(this); const ch = hid ? 0 : this.clientHeight; const sh = hid ? 0 : this.scrollHeight; const target = Math.max(0, sh - ch); this._autoScroll = true;
    try {
      if (!hid && opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: target, behavior: 'smooth' });
      else if (!hid && (ch <= 0 || wasInt || Math.abs(this.scrollTop - target) > 0.5)) this.scrollTop = target;
      this._hidden = ch <= 0; this._lastTop = ch > 0 ? this.scrollTop : 0; this._lastCh = ch; this._lastH = sh; if (ch > 0) noteScrollBaseline(this, this._lastTop, ch, sh);
    } finally { this._autoScroll = false; }
    if (hid) this._kb?.sync(); else this._kb?.noteScroll(this._lastTop, true); if (this._moreBusy) this._moreAnchored = true;
    if (this.loadDir === 'start') { this._moreArmed = true; if (this._moreError) { this._moreError = false; this._syncMore(); } }
    this._setBottom(true, true); if (!hid) this._syncFade(this._lastTop, Math.max(0, sh - ch - this._lastTop));
  }
  scrollToTop(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); this._kb?.sync();
    if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: 0, behavior: 'smooth' });
    else this.scrollTop = 0;
    if (this._moreBusy) this._moreAnchored = true;
    if (this.loadDir === 'end') { this._moreArmed = true; if (this._moreError) { this._moreError = false; this._syncMore(); } }
    if (this.clientHeight > 0) this._hidden = false; this._lastTop = 0; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; this._kb?.noteScroll(this.scrollTop, true); this._setBottom(this._distBottom() <= BOTTOM_THRESHOLD_PX, true); this._syncFade();
  }
  scrollToKey(key: string): boolean {
    if (!key) return false;
    for (const el of this.querySelectorAll<HTMLElement>('[data-key]')) if (el.dataset['key'] === key) { this._pg?.markIntent(); el.scrollIntoView?.({ block: 'nearest', behavior: getMotionScale(this) > 0 ? 'auto' : 'instant' }); this._onScroll(); return true; }
    return false;
  }
  scrollPage(dir: 'up' | 'down'): void {
    const d = Math.max(40, Math.round(this.clientHeight * 0.85)) * (dir === 'down' ? 1 : -1);
    this.scrollTop = Math.max(0, Math.min(Math.max(0, this.scrollHeight - this.clientHeight), this.scrollTop + d));
    this._onScroll();
  }
  refresh(): Promise<void> {
    if (this._inflight) return this._inflight;
    const fn = this._onRefresh;
    if (!fn || this.closest(PTR_BLOCK_SEL) || getActiveModalRoot(this.ownerDocument)) return Promise.resolve();
    this._refreshing.value = true; this.toggleAttribute('data-refreshing', true); this._drivable?.bumpEpoch();
    const p = Promise.resolve().then(() => fn()).finally(() => {
      this._inflight = null; this._refreshing.value = false; this.toggleAttribute('data-refreshing', false); this._drivable?.bumpEpoch();
    });
    this._inflight = p; return p;
  }
  loadMore(): Promise<void> {
    if (this._moreInflight) return this._moreInflight;
    if (!this.hasMore) return Promise.resolve();
    const dir = this.loadDir, fn = this._onLoadMore;
    if (!fn) { this._moreArmed = false; this.dispatchEvent(new CustomEvent('imp-load-more', { bubbles: true, composed: true, detail: { direction: dir } })); return Promise.resolve(); }
    const start = dir === 'start', anchor = start && this.isConnected ? this._captureAnchor() : null;
    this._moreBusy = true; this._moreError = false; this._moreArmed = false; this._moreAnchored = false;
    this.dispatchEvent(new CustomEvent('imp-load-more', { bubbles: true, composed: true, detail: { direction: dir } }));
    this._syncMore(); this._loadingMore.value = true; this._drivable?.bumpEpoch();
    const p = Promise.resolve().then(() => fn()).catch((err: unknown) => { this._moreError = true; throw err; }).finally(() => {
      const anchored = this._moreAnchored;
      if (this.isConnected && start && this._mo?.takeRecords().length) { this._ensureMore(); if (this.pin === 'bottom') this._ensureJump(); }
      const prevMoreH = start && this.isConnected && this._moreEl && !this._moreEl.hidden ? this._moreEl.offsetHeight : 0;
      this._moreInflight = null; this._moreBusy = false; this._moreAnchored = false;
      if (this.isConnected) {
        this._syncMore(false);
        const nextMoreH = start && this._moreEl && !this._moreEl.hidden ? this._moreEl.offsetHeight : 0;
        if (start && anchor && !anchored) this._restoreAnchor(anchor);
        else if (start && anchored && nextMoreH !== prevMoreH) { if (this.pin === 'bottom' && this._pinned) { if (!isInInactivePane(this)) this._pinFlush(); } else this.scrollToOffset(this.scrollTop + (nextMoreH - prevMoreH)); }
      }
      this._loadingMore.value = false;
      if (this.isConnected) {
        if (!this._moreError && this._edgeDist() > LOAD_MORE_THRESHOLD_PX) this._moreArmed = true;
        if (this.clientHeight > 0) {
          if (this._distBottom() <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true);
          else if (start && this._pinned) this._setBottom(false, true);
        }
        this._lastH = this.scrollHeight; this._syncFade(); this._drivable?.bumpEpoch();
      }
    });
    this._moreInflight = p; return p;
  }
  connectedCallback(): void {
    upgradeProps(this, ['axis', 'pin', 'bounce', 'fade', 'hasMore', 'loadDir', 'onRefresh', 'onLoadMore', 'rowSwipe']);
    const doc = this.ownerDocument ?? document;
    if (!this._jumpAnchor) {
      const a = doc.createElement('div'), b = doc.createElement('button');
      a.className = 'imp-scroll-jump-anchor'; a.dataset['part'] = 'jump-anchor'; b.type = 'button'; b.dataset['part'] = 'jump'; b.textContent = 'Jump to latest'; b.hidden = true;
      a.appendChild(b); this._jumpAnchor = a; this._jumpBtn = b;
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    const hid0 = isInInactivePane(this); this._pinned = this.pin === 'bottom' || hid0 || this._distBottom() <= BOTTOM_THRESHOLD_PX;
    this._pinSig.value = this.pin; this._atBottom.value = this._pinned; this._unread.value = 0; this._moreArmed = true; this.toggleAttribute('data-at-bottom', this._pinned);
    presence(this._jumpBtn!, computed(() => this._pinSig.value === 'bottom' && !this._atBottom.value && this._unread.value > 0), { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._jumpBtn!, { signal: ac.signal, onPress: () => this.scrollToBottom() });
    this.addEventListener('scroll', () => this._onScroll(), { passive: true, signal: ac.signal }); onScrollBaseline(this, (t, c, h) => { if (c > 0) { this._lastTop = t; this._lastCh = c; this._lastH = h; } }, ac.signal);
    this.closest?.('imp-shell')?.addEventListener('imp-safe-rect-change', () => this._reconcilePin(), { signal: ac.signal });
    this._bindPtr(); this._bindSwipe(); this._bindMorePress(); this._syncMore(); this._hidden = hid0 || this.clientHeight <= 0;
    if (this.pin === 'bottom') { this._ensureJump(); if (!hid0) this._pinFlush(); } else if (!hid0) { this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; }
    this._kb = attachKeyboardScrollAnchor(this, { signal: ac.signal, manual: true, enabled: () => this.axis !== 'x' && !(this._hidden && this.clientHeight > 0), isPinned: () => this.pin === 'bottom' && this._pinned, applyScrollTop: (t) => this._writeTop(t), onPinnedResize: () => this._reconcilePin() }); this._pg = attachBottomPinGuard(this, { signal: ac.signal, isAuto: () => this._autoScroll, isIgnored: (t) => this._mutating || this._isChrome(t), onLayout: () => this._reconcilePin(), isUserUp: (bp, holdRest) => { if (isInInactivePane(this)) return false; if (this._pg?.isGesture() || isScrollGestureActive(this)) return true; if (this._pinned && !this._pg?.hasIntent() && !holdRest) return false; const ch = this.clientHeight; if (ch <= 0) return false; const sh = this.scrollHeight, top = this.scrollTop, dist = Math.max(0, sh - ch - top), up = this._isUp(top, ch), off = this._lastH > 0 && this._lastCh > 0 && this._lastH - this._lastCh - this._lastTop > 1; return (dist > 1 && Boolean(this._pg?.hasIntent()) && (up || off)) || ((!this._pinned || up) && dist > bp) || Boolean(holdRest && !this._hidden && dist > 1 && dist <= bp && sh === this._lastH && ch === this._lastCh && !up); } }); this._syncGuard();
    if (typeof MutationObserver === 'function') { this._mo = new MutationObserver((ms) => this._onMutate(ms)); this._mo.observe(this, { childList: true, subtree: true, characterData: true }); }
    const onHide = (): void => { this._cancelFollow(); this._hidden = true; this._pg?.setActive(false); this._kb?.sync(); if (this.pin === 'bottom' && this._pinned) { this._lastTop = 0; this._lastCh = 0; } }; const onRes = (): void => { if (isInInactivePane(this) || this.clientHeight <= 0) { onHide(); return; } const wh = this._hidden; this._hidden = false; if (!wh) this._kb?.sync(); if (this.pin === 'bottom' && this._pinned) { if (wh) this._pinFlush(); else this._reconcilePin(); } else { if (wh && this._lastTop > 0 && this.scrollTop === 0) this.scrollToOffset(this._lastTop); if (!this._pg?.isGesture() && !isScrollGestureActive(this) && this._distBottom() <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true); } if (wh) { this._kb?.reset(); this._kb?.sync(); } this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; this._syncGuard(); this._syncFade(); }; this._ro = createVisibleResizeObserver(this, onRes, { probe: this, onHide, onResume: onRes, signal: ac.signal }); this._ro.observe(this);
    this._drivable = attachDrivable(this, {
      kind: 'scroll', label: () => this.getAttribute('aria-label') ?? 'Scroll region',
      state: () => ({ axis: this.axis, pin: this.pin, atBottom: this._atBottom.peek(), unreadCount: this._unread.peek(), refreshing: this._refreshing.peek(), hasMore: this.hasMore, loadDir: this.loadDir, loadingMore: this._loadingMore.peek() }),
      commands: [
        { id: 'scroll.to', title: 'Scroll to position', description: 'Scroll to top, bottom, or keyed item.', door: 'read', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', required: ['target'], additionalProperties: false, properties: { target: { type: 'string', enum: ['top', 'bottom', 'key'] }, key: { type: 'string' } } },
          run: (a) => { if (a['target'] === 'top') { this.scrollToTop(); return true; } if (a['target'] === 'bottom') { this.scrollToBottom(); return true; } return typeof a['key'] === 'string' ? this.scrollToKey(a['key']) : false; } },
        { id: 'scroll.page', title: 'Scroll page', description: 'Scroll up or down by one page.', door: 'read', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', required: ['direction'], additionalProperties: false, properties: { direction: { type: 'string', enum: ['up', 'down'] } } },
          run: (a) => { this.scrollPage(a['direction'] === 'up' ? 'up' : 'down'); return this.scrollTop; } },
        { id: 'scroll.refresh', title: 'Refresh', description: 'Trigger scroll pull-to-refresh callback.', door: 'read', capabilities: ['ui.read'],
          run: async () => { if (!this._onRefresh) return false; await this.refresh(); return true; } },
        { id: 'scroll.load_more', title: 'Load more', description: 'Page in more items at the configured scroll edge.', door: 'read', capabilities: ['ui.read'],
          run: async () => { if (!this.hasMore || !this._onLoadMore) return false; await this.loadMore(); return true; } },
      ],
    }, { signal: ac.signal });
    if (!hid0) this._syncFade();
  }
  disconnectedCallback(): void {
    this._cancelFollow(); this._unbindSwipe(); this._mo?.disconnect(); this._mo = null; this._ro?.disconnect(); this._ro = null;
    this._pg?.dispose(); this._pg = null; this._kb?.dispose(); this._kb = null; this._morePressAc?.abort(); this._morePressAc = null; this._ptrAc?.abort(); this._ptrAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this.isConnected) return;
    if (name === 'axis') { this._bindPtr(); this._bindSwipe(); this._kb?.sync(); }
    if (name === 'pin') { this._pinSig.value = this.pin; if (this.pin === 'bottom') { this._ensureJump(); if (isInInactivePane(this)) { this._hidden = true; this._setBottom(true, false); } else { const ch = this.clientHeight; const sh = this.scrollHeight; this._lastCh = ch; this._lastH = sh; if (Math.max(0, sh - ch - this.scrollTop) <= BOTTOM_THRESHOLD_PX) { this._pinFlush(ch, sh); this._setBottom(true, false); } } } else { this._cancelFollow(); if (this._unread.peek() > 0) { this._unread.value = 0; this._syncJump(); } } this._syncGuard(); this._syncMore(); }
    if (name === 'has-more' || name === 'load-dir') { if (name === 'has-more' && this.hasMore) { this._moreError = false; this._moreArmed = true; } this._syncMore(); this._drivable?.bumpEpoch(); }
    if (!isInInactivePane(this)) this._syncFade();
  }
  private _distBottom(): number { return Math.max(0, this.scrollHeight - this.clientHeight - this.scrollTop); }
  private _edgeDist(): number { return this.loadDir === 'start' ? this.scrollTop : this._distBottom(); }
  private _cancelFollow(): void { if (this._followRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._followRaf); this._followRaf = null; }
  private _syncJump(): void { if (this._jumpBtn) { const n = this._unread.peek(); const t = n > 0 ? `Jump to latest (${n})` : 'Jump to latest'; if (this._jumpBtn.textContent !== t) this._jumpBtn.textContent = t; } }
  private _bindMorePress(): void {
    this._morePressAc?.abort(); this._morePressAc = null;
    if (!this._moreBtn || !this._ac || this._ac.signal.aborted) return;
    const mac = (this._morePressAc = new AbortController());
    attachPress(this._moreBtn, { signal: mac.signal, onPress: () => { void this.loadMore().catch(() => undefined); } });
  }
  private _ensureMore(): void {
    const el = this._moreEl; if (!el || el.hidden) return;
    const ref = this.loadDir === 'start' ? this.firstChild : (this._jumpAnchor?.parentElement === this ? this._jumpAnchor : null);
    if (el.parentElement === this && (this.loadDir === 'start' ? el.previousSibling === null : el.nextSibling === ref)) return;
    this._mutating = true; try { this.insertBefore(el, ref === el ? null : ref); } finally { this._mo?.takeRecords(); this._mutating = false; }
  }
  private _syncMore(anchorStart = true): void {
    const hm = this.hasMore, active = this._onLoadMore !== null || hm || this._moreBusy;
    if (!active && !this._moreSeen) { if (this.hasAttribute('data-load-state')) this.removeAttribute('data-load-state'); if (this.hasAttribute('data-loading-more')) this.removeAttribute('data-loading-more'); return; }
    this._moreSeen = true;
    const dir = this.loadDir; const start = dir === 'start'; const st: ScrollLoadMoreState = this._moreBusy ? 'loading' : !hm ? 'exhausted' : this._moreError ? 'error' : 'idle';
    const show = this._moreBusy || hm; const wasShown = Boolean(this._moreEl && !this._moreEl.hidden && this._moreEl.parentElement === this); const stick = this.pin === 'bottom' && this._pinned;
    const keepStart = show !== wasShown && anchorStart && start && !stick && !this._moreBusy && !this._hidden && !isInInactivePane(this) && this.clientHeight > 0 && this.scrollTop > 0;
    const prevH = !show && wasShown && keepStart ? this._moreEl!.offsetHeight : 0;
    if (this.getAttribute('data-load-state') !== st) this.setAttribute('data-load-state', st);
    if (this.hasAttribute('data-loading-more') !== this._moreBusy) this.toggleAttribute('data-loading-more', this._moreBusy);
    if (!show) {
      if (this._moreEl && !this._moreEl.hidden) this._moreEl.hidden = true;
      if (wasShown && !this._moreBusy && !isInInactivePane(this) && this.clientHeight > 0) { if (stick) this._pinFlush(); else if (prevH > 0) this.scrollToOffset(this.scrollTop - prevH); }
      return;
    }
    if (!this._moreEl) {
      const doc = this.ownerDocument ?? document, el = doc.createElement('div'), status = doc.createElement('span');
      const spin = doc.createElement('span'), lbl = doc.createElement('span'), btn = doc.createElement('button');
      el.dataset['part'] = 'load-more';
      status.dataset['part'] = 'load-more-status'; status.setAttribute('role', 'status'); status.setAttribute('aria-live', 'polite');
      spin.className = 'imp-scroll-more-spinner'; spin.setAttribute('aria-hidden', 'true'); lbl.dataset['part'] = 'load-more-label';
      btn.type = 'button'; btn.dataset['part'] = 'load-more-btn';
      status.append(spin, lbl); el.append(status, btn);
      this._moreEl = el; this._moreStatus = status; this._moreLabel = lbl; this._moreBtn = btn; this._bindMorePress();
    }
    if (this._moreEl.dataset['dir'] !== dir) this._moreEl.dataset['dir'] = dir; if (this._moreEl.hidden) this._moreEl.hidden = false;
    if (this._moreStatus!.hidden !== !this._moreBusy) this._moreStatus!.hidden = !this._moreBusy; if (this._moreBtn!.hidden !== this._moreBusy) this._moreBtn!.hidden = this._moreBusy;
    const lt = start ? 'Loading earlier…' : 'Loading more…'; const bt = this._moreError ? (start ? 'Retry loading earlier' : 'Retry loading more') : (start ? 'Load earlier' : 'Load more');
    if (this._moreLabel!.textContent !== lt) this._moreLabel!.textContent = lt; if (this._moreBtn!.textContent !== bt) this._moreBtn!.textContent = bt;
    this._ensureMore();
    if (!wasShown && !this._moreBusy && !isInInactivePane(this) && this.clientHeight > 0) { if (stick) this._pinFlush(); else if (keepStart && this._moreEl.offsetHeight > 0) this.scrollToOffset(this.scrollTop + this._moreEl.offsetHeight); }
  }
  private _captureAnchor(): StartAnchor {
    const base = this.getBoundingClientRect().top, keyed = this.querySelectorAll<HTMLElement>('[data-key]');
    let pool: Iterable<Element> = keyed;
    if (!keyed.length) {
      const kids = Array.from(this.children).filter((c) => c !== this._jumpAnchor && c !== this._moreEl);
      pool = kids.length === 1 && kids[0]!.children.length > 0 ? kids[0]!.children : kids;
    }
    for (const c of pool) {
      if (c === this._jumpAnchor || c === this._moreEl || (this._moreEl && this._moreEl.contains(c))) continue;
      const r = c.getBoundingClientRect();
      if (r.bottom > base + 0.5) return { el: c as HTMLElement, relTop: r.top - base, top: this.scrollTop, h: this.scrollHeight };
    }
    return { el: null, relTop: 0, top: this.scrollTop, h: this.scrollHeight };
  }
  private _restoreAnchor(a: StartAnchor): void {
    if (a.el && a.el.isConnected && this.contains(a.el)) {
      const drift = a.el.getBoundingClientRect().top - this.getBoundingClientRect().top - a.relTop;
      if (Math.abs(drift) > 0.25) this.scrollToOffset(this.scrollTop + drift);
    } else if (this.scrollHeight > a.h) { this.scrollToOffset(a.top + (this.scrollHeight - a.h)); }
  }
  private _unbindSwipe(): void { this._swipeTok++; this._swipeH?.dispose(); this._swipeH = null; this._swipeAc?.abort(); this._swipeAc = null; }
  private _bindSwipe(): void {
    this._unbindSwipe();
    const opts = this._rowSwipe; if (!this._ac || this._ac.signal.aborted || !opts || this.axis !== 'y') return;
    const tok = this._swipeTok, sac = (this._swipeAc = new AbortController()), ext = opts.signal;
    if (ext) { if (ext.aborted) { sac.abort(); return; } ext.addEventListener('abort', () => sac.abort(), { once: true, signal: sac.signal }); }
    void loadSwipe().then((m) => { if (tok === this._swipeTok && this.isConnected && !sac.signal.aborted && this._rowSwipe === opts && this.axis === 'y') this._swipeH = m.attachRowSwipe(this, { ...opts, signal: sac.signal }); }).catch(() => { if (tok === this._swipeTok && this._swipeAc === sac) { sac.abort(); this._swipeAc = null; } });
  }
  private _bindPtr(): void {
    this._ptrAc?.abort(); this._ptrAc = null;
    if (!this._ac || this._ac.signal.aborted || !this._onRefresh || this.axis === 'x') return;
    const pac = (this._ptrAc = new AbortController()); const doc = this.ownerDocument; const win = doc.defaultView;
    let touchAc: AbortController | null = null;
    const disarm = (): void => { if (touchAc) { const c = touchAc; touchAc = null; c.abort(); } };
    pac.signal.addEventListener('abort', disarm, { once: true });
    this.addEventListener('touchstart', (ev: TouchEvent) => {
      disarm();
      const t0 = ev.touches[0]; const vw = win ? (win.visualViewport?.width ?? win.innerWidth) : 0;
      if (ev.touches.length !== 1 || !t0 || isInOsEdgeGuard(t0.clientX, vw) || !this._canPtr(ev.target)) return;
      const sx = t0.clientX; const sy = t0.clientY; const tc = (touchAc = new AbortController()); const opt = { passive: true, signal: tc.signal } as const;
      let pulling = false; let raw = 0;
      this.addEventListener('touchmove', (mv: TouchEvent) => {
        const t = mv.touches[0]; if (mv.touches.length !== 1 || !t || this.scrollTop > BOUNDARY_EPS_PX) { disarm(); return; }
        const dx = t.clientX - sx; const dy = t.clientY - sy;
        if (!pulling) { if (Math.hypot(dx, dy) < PTR_SLOP_PX) return; if (dy <= 0 || Math.abs(dy) <= Math.abs(dx)) { disarm(); return; } pulling = true; }
        raw = dy > 0 ? Math.max(0, dy - PTR_SLOP_PX) : 0;
      }, opt);
      this.addEventListener('touchend', () => { const p = raw; disarm(); if (p >= PTR_THRESHOLD_PX && this.scrollTop <= BOUNDARY_EPS_PX && this._canPtr(ev.target)) void this.refresh(); }, opt);
      this.addEventListener('touchcancel', disarm, opt); win?.addEventListener('blur', disarm, opt);
      doc.addEventListener('visibilitychange', () => { if (doc.hidden) disarm(); }, opt);
    }, { passive: true, signal: pac.signal });
  }
  private _canPtr(target: EventTarget | null): boolean {
    if (!this._onRefresh || this.axis === 'x' || this.scrollTop > BOUNDARY_EPS_PX || isKeyboardDismissActive(this.ownerDocument) || this.closest(PTR_BLOCK_SEL) || getActiveModalRoot(this.ownerDocument)) return false;
    const win = this.ownerDocument?.defaultView;
    let el: Element | null = target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
    while (el && el !== this && this.contains(el)) {
      if (el.tagName === 'IMP-SCROLL' || el.matches(PTR_BLOCK_SEL)) return false;
      if (el instanceof HTMLElement && win) { const oy = win.getComputedStyle(el).overflowY; if ((oy === 'auto' || oy === 'scroll') && el.scrollHeight > el.clientHeight) return false; }
      el = el.parentElement;
    }
    return true;
  }
  private _onScroll(): void {
    const ch = isInInactivePane(this) ? 0 : this.clientHeight; if (ch <= 0) { this._hidden = true; this._pg?.setActive(false); this._kb?.sync(); if (this.pin === 'bottom' && this._pinned) { this._lastTop = 0; this._lastCh = 0; } return; }
    if (this._hidden && !this._autoScroll) { if (this.scrollTop === 0) { if (this.pin === 'bottom' && this._pinned) { this._pinFlush(); this._kb?.reset(); this._kb?.sync(); return; } if (this._lastTop > 0) return; } this._hidden = false; this._syncGuard(); this._kb?.reset(); this._kb?.sync(); }
    else if (this._autoScroll || this._kb?.consumeScroll()) { const t = this.scrollTop; const sh = this.scrollHeight; this._lastTop = t; this._lastCh = ch; this._lastH = sh; this._syncFade(t, Math.max(0, sh - ch - t)); return; }
    const top = this.scrollTop; const sh = this.scrollHeight; const dist = Math.max(0, sh - ch - top); const up = this._isUp(top, ch) && dist > BOUNDARY_EPS_PX; const down = top > this._lastTop + 1; const gest = Boolean(this._pg?.isGesture() || isScrollGestureActive(this));
    if (up && this.pin === 'bottom' && this._pinned && this._pg?.isClamp()) { this._pinFlush(ch, sh); this._pg.drain(); return; }
    const hold = this.pin === 'bottom' && this._pinned && !up && dist > BOUNDARY_EPS_PX; if (!hold && (Math.abs(top - this._lastTop) > 1 || ch !== this._lastCh || (dist <= BOTTOM_THRESHOLD_PX && (!gest && !this._pg?.hasIntent() || down)))) { this._lastTop = top; this._lastCh = ch; } else if (down) this._lastTop = top; if (!hold) this._lastH = sh;
    if (up && dist > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); }
    else if (dist <= BOTTOM_THRESHOLD_PX) { if (down && dist <= BOUNDARY_EPS_PX) this._pg?.drain(true); if (!gest || this._pinned || down) this._setBottom(true, true); }
    else if (this.pin !== 'bottom') this._setBottom(false, false);
    if (this.axis !== 'x' && this.hasMore && !this._moreInflight) {
      const start = this.loadDir === 'start', ed = start ? top : dist, toward = start ? up : down;
      if (ed > LOAD_MORE_THRESHOLD_PX) { this._moreArmed = true; if (this._moreError) { this._moreError = false; this._syncMore(); } }
      else if (toward && this._moreArmed && !this._moreError) void this.loadMore().catch(() => undefined);
    }
    this._syncFade(top, dist);
  }
  private _onMutate(ms: readonly MutationRecord[]): void {
    if (this._mutating) return;
    const pinnedMode = this.pin === 'bottom', hasMoreChrome = Boolean(this._moreEl && !this._moreEl.hidden);
    if (!pinnedMode) { if (hasMoreChrome && ms.some((m) => m.type === 'childList' && m.target === this)) this._ensureMore(); return; }
    const roots = new Set<Node>(); let added = 0; let hit = false; let direct = false;
    for (const m of ms) {
      if (this._isChrome(m.target) || (m.type === 'childList' && (m.addedNodes.length || m.removedNodes.length) && Array.from(m.addedNodes).every((n) => this._isChrome(n)) && Array.from(m.removedNodes).every((n) => this._isChrome(n)))) continue;
      let a: Node | null = m.target; while (a && a !== this && !roots.has(a)) a = a.parentNode;
      if (!a) continue;
      hit = true; if (m.type === 'childList' && m.target === this) direct = true;
      if (m.type === 'childList' && a === this) for (const n of Array.from(m.addedNodes)) if (n.nodeType === 1 && !this._isChrome(n)) { roots.add(n); added++; }
    }
    if (!hit) return;
    if (direct) { if (hasMoreChrome) this._ensureMore(); this._ensureJump(); }
    if (this._moreBusy && this.loadDir === 'start') return;
    if (isInInactivePane(this)) { this._hidden = true; this._pg?.setActive(false); if (!this._pinned && added > 0) { this._unread.value = this._unread.peek() + added; this._syncJump(); this._drivable?.bumpEpoch(); } return; } const ch = this.clientHeight, sh = this.scrollHeight, top = this.scrollTop, dist = Math.max(0, sh - ch - top), pd = Math.max(0, this._lastH - ch) - top, up = this._isUp(top, ch);
    if (this._pinned && this._pg?.hasIntent() && up && dist > BOTTOM_THRESHOLD_PX && (this._lastH > 0 ? pd : dist) > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); } else if (this._pinned && this._holdPin(ch, sh, dist, up)) return;
    const wasBot = !this._pinned && ch > 0 && this._lastH > 0 && pd >= -1 && pd <= BOTTOM_THRESHOLD_PX;
    if (!this._holdPin(ch, sh, dist, up) && (this._pinned || wasBot || (ch > 0 && dist <= BOTTOM_THRESHOLD_PX))) {
      this._pinFlush(ch, sh); if (!this._pinned) this._setBottom(true, true);
      if (ch > 0 && this._followRaf === null && typeof requestAnimationFrame === 'function') this._followRaf = requestAnimationFrame(() => { this._followRaf = null; this._reconcilePin(); });
    } else { this._lastH = sh; if (added > 0) { this._unread.value = this._unread.peek() + added; this._syncJump(); this._drivable?.bumpEpoch(); } }
  }
  private _isChrome(t: Node): boolean { return Boolean((this._jumpAnchor && (t === this._jumpAnchor || this._jumpAnchor.contains(t))) || (this._moreEl && (t === this._moreEl || this._moreEl.contains(t))) || ((t.nodeType === 1 ? t as Element : t.parentElement)?.closest?.('[data-part="swipe-rail"]'))); }
  private _isUp(top: number, ch: number): boolean { return top < this._lastTop - 1 && (this._lastCh <= 0 || top + ch < this._lastTop + this._lastCh - 1); }
  private _syncGuard(): void { this._pg?.setActive(this.pin === 'bottom' && this._pinned && !this._hidden); }
  private _holdPin(ch: number, sh: number, dist: number, up: boolean): boolean { if (this._hidden || ch <= 0) return false; if (this._pg?.isGesture() || isScrollGestureActive(this)) return true; if (dist <= 1) return false; const off = this._lastH > 0 && this._lastCh > 0 && this._lastH - this._lastCh - this._lastTop > 1; return Boolean((this._pg?.hasIntent() && (up || off)) || (dist <= BOTTOM_THRESHOLD_PX && sh === this._lastH && ch === this._lastCh && !up)); }
  private _reconcilePin(): void { if (!this.isConnected || this.pin !== 'bottom' || !this._pinned || (this._moreBusy && this.loadDir === 'start') || isInInactivePane(this)) return; const ch = this.clientHeight; if (ch <= 0) return; const sh = this.scrollHeight, top = this.scrollTop, dist = Math.max(0, sh - ch - top), pd = this._lastH > 0 ? Math.max(0, this._lastH - ch) - top : dist, up = this._isUp(top, ch); if (this._holdPin(ch, sh, dist, up)) { if (up && this._pg?.hasIntent() && pd > BOTTOM_THRESHOLD_PX && dist > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); } return; } if (dist > 1) this._pinFlush(ch, sh); else if (this._hidden || top !== this._lastTop || ch !== this._lastCh || sh !== this._lastH) { this._hidden = false; this._lastTop = top; this._lastCh = ch; this._lastH = sh; noteScrollBaseline(this, top, ch, sh); this._syncGuard(); this._syncFade(top, dist); } }
  private _ensureJump(): void { const a = this._jumpAnchor; if (!a || (a.parentElement === this && a.nextSibling === null)) return; this._mutating = true; try { this.appendChild(a); } finally { this._mo?.takeRecords(); this._mutating = false; } }
  private _writeTop(top: number, resetHidden = false, ch = this.clientHeight, sh = this.scrollHeight): void {
    this._autoScroll = true; let cur = 0;
    try { if (ch <= 0 || Math.abs(this.scrollTop - top) > 0.25) this.scrollTop = top; if (ch > 0) { this._hidden = false; cur = this._lastTop = this.scrollTop; this._lastCh = ch; this._lastH = sh; noteScrollBaseline(this, cur, ch, sh); } else { this._hidden = true; if (resetHidden) { this._lastTop = 0; this._lastCh = 0; this._lastH = sh; } } } finally { this._autoScroll = false; }
    this._syncGuard(); this._syncFade(cur, Math.max(0, sh - ch - cur));
  }
  private _pinFlush(ch = this.clientHeight, sh = this.scrollHeight): void { this._writeTop(Math.max(0, sh - ch), true, ch, sh); if (ch > 0) this._kb?.noteScroll(this._lastTop, true); else this._kb?.sync(); }
  private _setBottom(next: boolean, emit: boolean): void {
    const changed = next !== this._pinned || next !== this._atBottom.peek();
    this._pinned = next; this._syncGuard(); if (this.hasAttribute('data-at-bottom') !== next) this.toggleAttribute('data-at-bottom', next);
    if (next && this._jumpBtn && !this._jumpBtn.hidden) this._jumpBtn.hidden = true; if (next && this._unread.peek() > 0) { this._unread.value = 0; this._syncJump(); }
    this._atBottom.value = next;
    if (changed) { this._drivable?.bumpEpoch(); if (emit && this.pin === 'bottom') this.dispatchEvent(new CustomEvent('imp-pin-change', { bubbles: true, composed: true, detail: { pinned: next, atBottom: next } })); }
  }
  private _syncFade(top?: number, dist?: number): void {
    if (!this.fade) { if (this.hasAttribute('data-fade-start')) this.removeAttribute('data-fade-start'); if (this.hasAttribute('data-fade-end')) this.removeAttribute('data-fade-end'); return; }
    const x = this.axis === 'x'; const s = x ? Math.abs(this.scrollLeft) : (top ?? this.scrollTop); const e = x ? this.scrollWidth - this.clientWidth - s : (dist ?? this._distBottom());
    if (this.hasAttribute('data-fade-start') !== (s > 1)) this.toggleAttribute('data-fade-start', s > 1);
    if (this.hasAttribute('data-fade-end') !== (e > 1)) this.toggleAttribute('data-fade-end', e > 1);
  }
}
export function defineScroll(): void { if (typeof customElements !== 'undefined' && !customElements.get('imp-scroll')) customElements.define('imp-scroll', ImpScroll); }
defineScroll();
