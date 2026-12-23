// <imp-scroll> — native 60fps scroll container, sticky pin="bottom", opt-in root PTR & progressive load-more (ui/SPEC.md §7.2.1, §7.3 #77).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { getActiveModalRoot } from '../core/focus';
import { isInOsEdgeGuard } from '../core/gesture';
import { getMotionScale, presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type ReadonlySignal, type Signal, computed, effect, signal } from '../core/reactive';
import { type KeyboardScrollAnchorHandle, attachKeyboardScrollAnchor } from './scroll_helpers';

export type ScrollAxis = 'y' | 'x' | 'both';
export type ScrollPin = 'none' | 'bottom';
export type ScrollLoadDir = 'start' | 'end';
export type ScrollLoadMoreState = 'idle' | 'loading' | 'error' | 'exhausted';
export type ScrollRefreshHandler = () => Promise<void>;
export type ScrollLoadMoreHandler = () => void | Promise<void>;
interface StartAnchor { readonly el: HTMLElement | null; readonly relTop: number; readonly top: number; readonly h: number; }
export const BOTTOM_THRESHOLD_PX = 24;
export const LOAD_MORE_THRESHOLD_PX = 64;
const PTR_THRESHOLD_PX = 64, PTR_SLOP_PX = 10, BOUNDARY_EPS_PX = 1;
const PTR_BLOCK_SEL = 'dialog,imp-dialog,imp-sheet,imp-drawer,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay],[data-ptr-block]';

export class ImpScroll extends HTMLElement {
  static readonly observedAttributes = ['axis', 'pin', 'bounce', 'fade', 'has-more', 'load-dir'];
  private readonly _atBottom: Signal<boolean> = signal(true); private readonly _unread: Signal<number> = signal(0);
  private readonly _refreshing: Signal<boolean> = signal(false); private readonly _loadingMore: Signal<boolean> = signal(false);
  private readonly _pinSig: Signal<ScrollPin> = signal('none');
  private _onRefresh: ScrollRefreshHandler | null = null; private _inflight: Promise<void> | null = null;
  private _onLoadMore: ScrollLoadMoreHandler | null = null; private _moreInflight: Promise<void> | null = null;
  private _ac: AbortController | null = null; private _ptrAc: AbortController | null = null; private _morePressAc: AbortController | null = null;
  private _mo: MutationObserver | null = null; private _ro: ResizeObserver | null = null;
  private _jumpAnchor: HTMLDivElement | null = null; private _jumpBtn: HTMLButtonElement | null = null;
  private _moreEl: HTMLDivElement | null = null; private _moreStatus: HTMLSpanElement | null = null;
  private _moreLabel: HTMLSpanElement | null = null; private _moreBtn: HTMLButtonElement | null = null;
  private _drivable: DrivableHandle | null = null; private _followRaf: number | null = null; private _kb: KeyboardScrollAnchorHandle | null = null;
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
  get atBottom(): ReadonlySignal<boolean> { return this._atBottom; }
  get unreadCount(): ReadonlySignal<number> { return this._unread; }
  get refreshing(): ReadonlySignal<boolean> { return this._refreshing; }
  get loadingMore(): ReadonlySignal<boolean> { return this._loadingMore; }
  scrollToOffset(top: number): void {
    this._cancelFollow(); const ch = this.clientHeight, wh = this._hidden, max = Math.max(0, this.scrollHeight - ch);
    this._writeTop(Math.max(0, ch > 0 ? Math.min(max, top) : top)); if (ch > 0 && !wh) this._kb?.noteScroll(this.scrollTop); else { if (wh && ch > 0) this._kb?.reset(); this._kb?.sync(); }
    if (this._moreBusy) this._moreAnchored = true;
  }
  scrollToBottom(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); const ch = this.clientHeight, target = Math.max(0, this.scrollHeight - ch); this._autoScroll = true;
    try {
      if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: target, behavior: 'smooth' });
      else this.scrollTop = target;
      this._hidden = ch <= 0; this._lastTop = ch > 0 ? this.scrollTop : 0; this._lastCh = ch; this._lastH = this.scrollHeight;
    } finally { this._autoScroll = false; }
    this._kb?.noteScroll(this.scrollTop, true);
    if (this._moreBusy) this._moreAnchored = true;
    if (this.loadDir === 'start') { this._moreArmed = true; if (this._moreError) { this._moreError = false; this._syncMore(); } }
    this._setBottom(true, true); this._syncFade();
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
    for (const el of this.querySelectorAll<HTMLElement>('[data-key]')) if (el.dataset['key'] === key) { el.scrollIntoView?.({ block: 'nearest', behavior: getMotionScale(this) > 0 ? 'auto' : 'instant' }); this._onScroll(); return true; }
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
        else if (start && anchored && !(this.pin === 'bottom' && this._pinned) && nextMoreH !== prevMoreH) this.scrollToOffset(this.scrollTop + (nextMoreH - prevMoreH));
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
    for (const k of ['axis', 'pin', 'bounce', 'fade', 'hasMore', 'loadDir', 'onRefresh', 'onLoadMore'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    const doc = this.ownerDocument ?? document;
    if (!this._jumpAnchor) {
      const a = doc.createElement('div'), b = doc.createElement('button');
      a.className = 'imp-scroll-jump-anchor'; a.dataset['part'] = 'jump-anchor'; b.type = 'button'; b.dataset['part'] = 'jump'; b.textContent = 'Jump to latest'; b.hidden = true;
      a.appendChild(b); this._jumpAnchor = a; this._jumpBtn = b;
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._pinned = this.pin === 'bottom' || this._distBottom() <= BOTTOM_THRESHOLD_PX;
    this._pinSig.value = this.pin; this._atBottom.value = this._pinned; this._unread.value = 0; this._moreArmed = true; this.toggleAttribute('data-at-bottom', this._pinned);
    presence(this._jumpBtn!, computed(() => this._pinSig.value === 'bottom' && !this._atBottom.value && this._unread.value > 0), { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._jumpBtn!, { signal: ac.signal, onPress: () => this.scrollToBottom() });
    this.addEventListener('scroll', () => this._onScroll(), { passive: true, signal: ac.signal });
    this._bindPtr(); this._bindMorePress(); this._syncMore(); this._hidden = this.clientHeight <= 0;
    if (this.pin === 'bottom') { this._ensureJump(); this._pinFlush(); } else { this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; }
    this._kb = attachKeyboardScrollAnchor(this, { signal: ac.signal, manual: true, enabled: () => this.axis !== 'x' && !(this._hidden && this.clientHeight > 0), isPinned: () => this.pin === 'bottom' && this._pinned, applyScrollTop: (t) => this._writeTop(t), onPinnedResize: () => this._pinFlush() });
    if (typeof MutationObserver === 'function') { this._mo = new MutationObserver((ms) => this._onMutate(ms)); this._mo.observe(this, { childList: true, subtree: true, characterData: true }); }
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(() => { if (this.clientHeight <= 0) { this._hidden = true; this._kb?.sync(); if (this._pinned) { this._lastTop = 0; this._lastCh = 0; } return; } const wh = this._hidden; this._hidden = false; if (!wh) this._kb?.sync(); if (this.pin === 'bottom' && this._pinned) this._pinFlush(); else { if (wh && this._lastTop > 0 && this.scrollTop === 0) this.scrollToOffset(this._lastTop); if (this._distBottom() <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true); } if (wh) { this._kb?.reset(); this._kb?.sync(); } this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; this._syncFade(); }); this._ro.observe(this); }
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
    this._syncFade();
  }

  disconnectedCallback(): void {
    this._cancelFollow(); this._mo?.disconnect(); this._mo = null; this._ro?.disconnect(); this._ro = null;
    this._kb?.dispose(); this._kb = null; this._morePressAc?.abort(); this._morePressAc = null; this._ptrAc?.abort(); this._ptrAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this.isConnected) return;
    if (name === 'axis') { this._bindPtr(); this._kb?.sync(); }
    if (name === 'pin') { this._pinSig.value = this.pin; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; if (this.pin === 'bottom') { this._ensureJump(); if (this._distBottom() <= BOTTOM_THRESHOLD_PX) { this._setBottom(true, false); this._pinFlush(); } } else { this._cancelFollow(); this._unread.value = 0; this._syncJump(); } this._syncMore(); }
    if (name === 'has-more' || name === 'load-dir') { if (name === 'has-more' && this.hasMore) { this._moreError = false; this._moreArmed = true; } this._syncMore(); this._drivable?.bumpEpoch(); }
    this._syncFade();
  }

  private _distBottom(): number { return Math.max(0, this.scrollHeight - this.clientHeight - this.scrollTop); }
  private _edgeDist(): number { return this.loadDir === 'start' ? this.scrollTop : this._distBottom(); }
  private _cancelFollow(): void { if (this._followRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._followRaf); this._followRaf = null; }
  private _syncJump(): void { if (this._jumpBtn) { const n = this._unread.peek(); this._jumpBtn.textContent = n > 0 ? `Jump to latest (${n})` : 'Jump to latest'; } }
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
    if (!active && !this._moreSeen) { this.removeAttribute('data-load-state'); this.removeAttribute('data-loading-more'); return; }
    this._moreSeen = true;
    const dir = this.loadDir, start = dir === 'start';
    const st: ScrollLoadMoreState = this._moreBusy ? 'loading' : !hm ? 'exhausted' : this._moreError ? 'error' : 'idle';
    this.setAttribute('data-load-state', st); this.toggleAttribute('data-loading-more', this._moreBusy);
    const show = this._moreBusy || hm, wasShown = Boolean(this._moreEl && !this._moreEl.hidden && this._moreEl.parentElement === this);
    const stick = this.pin === 'bottom' && this._pinned, keepStart = anchorStart && start && !stick && !this._moreBusy && !this._hidden && this.clientHeight > 0 && this.scrollTop > 0;
    if (!show) {
      const prevH = wasShown && keepStart ? this._moreEl!.offsetHeight : 0; if (this._moreEl) this._moreEl.hidden = true;
      if (wasShown && !this._moreBusy && this.clientHeight > 0) { if (stick) this._pinFlush(); else if (prevH > 0) this.scrollToOffset(this.scrollTop - prevH); }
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
    this._moreEl.dataset['dir'] = dir; this._moreEl.hidden = false;
    this._moreStatus!.hidden = !this._moreBusy; this._moreBtn!.hidden = this._moreBusy;
    this._moreLabel!.textContent = start ? 'Loading earlier…' : 'Loading more…';
    this._moreBtn!.textContent = this._moreError ? (start ? 'Retry loading earlier' : 'Retry loading more') : (start ? 'Load earlier' : 'Load more');
    this._ensureMore();
    if (!wasShown && !this._moreBusy && this.clientHeight > 0) { if (stick) this._pinFlush(); else if (keepStart && this._moreEl.offsetHeight > 0) this.scrollToOffset(this.scrollTop + this._moreEl.offsetHeight); }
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
    if (!this._onRefresh || this.axis === 'x' || this.scrollTop > BOUNDARY_EPS_PX || this.closest(PTR_BLOCK_SEL) || getActiveModalRoot(this.ownerDocument)) return false;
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
    const ch = this.clientHeight; if (ch <= 0) { this._hidden = true; this._kb?.sync(); if (this._pinned) { this._lastTop = 0; this._lastCh = 0; } return; }
    if (this._hidden && !this._autoScroll) { if (this.scrollTop === 0) { if (this.pin === 'bottom' && this._pinned) { this._pinFlush(); this._kb?.reset(); this._kb?.sync(); return; } if (this._lastTop > 0) return; } this._hidden = false; this._kb?.reset(); this._kb?.sync(); }
    else if (this._autoScroll || this._kb?.consumeScroll()) { this._lastTop = this.scrollTop; this._lastCh = ch; this._lastH = this.scrollHeight; this._syncFade(); return; }
    const top = this.scrollTop, dist = this._distBottom(), up = top < this._lastTop - 1 && (this._lastCh <= 0 || top + ch < this._lastTop + this._lastCh - 1), down = top > this._lastTop + 1;
    if (Math.abs(top - this._lastTop) > 1 || ch !== this._lastCh || dist <= BOTTOM_THRESHOLD_PX) { this._lastTop = top; this._lastCh = ch; }
    this._lastH = this.scrollHeight;
    if (up && dist > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); }
    else if (dist <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true);
    else if (this.pin !== 'bottom') this._setBottom(false, false);
    if (this.axis !== 'x' && this.hasMore && !this._moreInflight) {
      const start = this.loadDir === 'start', ed = start ? top : dist, toward = start ? up : down;
      if (ed > LOAD_MORE_THRESHOLD_PX) { this._moreArmed = true; if (this._moreError) { this._moreError = false; this._syncMore(); } }
      else if (toward && this._moreArmed && !this._moreError) void this.loadMore().catch(() => undefined);
    }
    this._syncFade();
  }

  private _onMutate(ms: readonly MutationRecord[]): void {
    if (this._mutating) return;
    const pinnedMode = this.pin === 'bottom', hasMoreChrome = Boolean(this._moreEl && !this._moreEl.hidden);
    if (!pinnedMode && !hasMoreChrome) return;
    const roots = new Set<Node>(); let added = 0, hit = false;
    for (const m of ms) {
      if (this._jumpAnchor && (m.target === this._jumpAnchor || this._jumpAnchor.contains(m.target))) continue;
      if (this._moreEl && (m.target === this._moreEl || this._moreEl.contains(m.target))) continue;
      hit = true;
      if (!pinnedMode) continue;
      let a: Node | null = m.target; while (a && a !== this && !roots.has(a)) a = a.parentNode;
      if (m.type === 'childList' && a === this) for (const n of Array.from(m.addedNodes)) if (n !== this._jumpAnchor && n !== this._moreEl && n.nodeType === 1) { roots.add(n); added++; }
    }
    if (!hit) return;
    if (hasMoreChrome) this._ensureMore();
    if (!pinnedMode) { this._lastH = this.scrollHeight; return; }
    this._ensureJump();
    if (this._moreBusy && this.loadDir === 'start') { this._lastH = this.scrollHeight; return; }
    const ch = this.clientHeight, pd = Math.max(0, this._lastH - ch) - this.scrollTop, wasBot = !this._pinned && ch > 0 && this._lastH > 0 && pd >= -1 && pd <= BOTTOM_THRESHOLD_PX;
    if (this._pinned || wasBot || (ch > 0 && this._distBottom() <= BOTTOM_THRESHOLD_PX)) {
      if (!this._pinned) this._setBottom(true, true);
      this._pinFlush();
      if (this._followRaf === null && typeof requestAnimationFrame === 'function') this._followRaf = requestAnimationFrame(() => { this._followRaf = null; if (this.isConnected && this.pin === 'bottom' && this._pinned) this._pinFlush(); });
    } else if (added > 0) { this._unread.value = this._unread.peek() + added; this._syncJump(); this._drivable?.bumpEpoch(); }
    this._lastH = this.scrollHeight;
  }

  private _ensureJump(): void {
    const a = this._jumpAnchor;
    if (!a || (a.parentElement === this && a.nextSibling === null)) return;
    this._mutating = true; try { this.appendChild(a); } finally { this._mo?.takeRecords(); this._mutating = false; }
  }
  private _writeTop(top: number, resetHidden = false): void {
    this._autoScroll = true;
    try { const ch = this.clientHeight; this.scrollTop = top; if (ch > 0) { this._hidden = false; this._lastTop = this.scrollTop; this._lastCh = ch; this._lastH = this.scrollHeight; } else { this._hidden = true; if (resetHidden) { this._lastTop = 0; this._lastCh = 0; this._lastH = this.scrollHeight; } } } finally { this._autoScroll = false; }
    this._syncFade();
  }
  private _pinFlush(): void { this._writeTop(Math.max(0, this.scrollHeight - this.clientHeight), true); if (this.clientHeight > 0) this._kb?.noteScroll(this.scrollTop, true); else this._kb?.sync(); }
  private _setBottom(next: boolean, emit: boolean): void {
    const changed = next !== this._pinned || next !== this._atBottom.peek();
    this._pinned = next; this.toggleAttribute('data-at-bottom', next); if (next && this._jumpBtn) this._jumpBtn.hidden = true; if (next && this._unread.peek() > 0) { this._unread.value = 0; this._syncJump(); }
    this._atBottom.value = next;
    if (changed) { this._drivable?.bumpEpoch(); if (emit && this.pin === 'bottom') this.dispatchEvent(new CustomEvent('imp-pin-change', { bubbles: true, composed: true, detail: { pinned: next, atBottom: next } })); }
  }
  private _syncFade(): void {
    if (!this.fade) { this.removeAttribute('data-fade-start'); this.removeAttribute('data-fade-end'); return; }
    const s = this.axis === 'x' ? Math.abs(this.scrollLeft) : this.scrollTop;
    const e = this.axis === 'x' ? this.scrollWidth - this.clientWidth - Math.abs(this.scrollLeft) : this._distBottom();
    this.toggleAttribute('data-fade-start', s > 1); this.toggleAttribute('data-fade-end', e > 1);
  }
}

export function defineScroll(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-scroll')) customElements.define('imp-scroll', ImpScroll);
}
defineScroll();
