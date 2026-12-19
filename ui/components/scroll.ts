// <imp-scroll> — native 60fps scroll container, sticky pin="bottom", rubber-band & root PTR (ui/SPEC.md §7.2.1, §7.3 #77).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { getActiveModalRoot } from '../core/focus';
import { getMotionScale, presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type ReadonlySignal, type Signal, computed, effect, signal } from '../core/reactive';
import { BOUNDARY_EPS_PX, type ScrollBounceHandle, attachSpringOverscroll } from './scroll_bounce';

export type ScrollAxis = 'y' | 'x' | 'both';
export type ScrollPin = 'none' | 'bottom';
export type ScrollRefreshHandler = () => Promise<void>;
export const BOTTOM_THRESHOLD_PX = 24;
const PTR_BLOCK_SEL = 'dialog,imp-dialog,imp-sheet,imp-drawer,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay],[data-ptr-block]';

export class ImpScroll extends HTMLElement {
  static readonly observedAttributes = ['axis', 'pin', 'bounce', 'fade'];
  private readonly _atBottom: Signal<boolean> = signal(true);
  private readonly _unread: Signal<number> = signal(0);
  private readonly _refreshing: Signal<boolean> = signal(false); private readonly _pinSig: Signal<ScrollPin> = signal('none');
  private _onRefresh: ScrollRefreshHandler | null = null; private _inflight: Promise<void> | null = null;
  private _ac: AbortController | null = null; private _overAc: AbortController | null = null;
  private _mo: MutationObserver | null = null; private _ro: ResizeObserver | null = null;
  private _jumpAnchor: HTMLDivElement | null = null; private _jumpBtn: HTMLButtonElement | null = null;
  private _drivable: DrivableHandle | null = null; private _followRaf: number | null = null; private _bounceCtrl: ScrollBounceHandle | null = null;
  private _pinned = true; private _autoScroll = false; private _mutating = false; private _ptrAllowed = false; private _lastTop = 0;

  get axis(): ScrollAxis { const v = this.getAttribute('axis'); return v === 'x' || v === 'both' ? v : 'y'; }
  set axis(v: ScrollAxis) { this.setAttribute('axis', v === 'x' || v === 'both' ? v : 'y'); }
  get pin(): ScrollPin { return this.getAttribute('pin') === 'bottom' ? 'bottom' : 'none'; }
  set pin(v: ScrollPin) { this.setAttribute('pin', v === 'bottom' ? 'bottom' : 'none'); }
  get bounce(): boolean { return this.getAttribute('bounce') !== 'false'; }
  set bounce(v: boolean) { this.setAttribute('bounce', v ? 'true' : 'false'); }
  get fade(): boolean { return this.hasAttribute('fade') && this.getAttribute('fade') !== 'false'; }
  set fade(v: boolean) { this.toggleAttribute('fade', v); }
  get onRefresh(): ScrollRefreshHandler | null { return this._onRefresh; }
  set onRefresh(fn: ScrollRefreshHandler | null) { this._onRefresh = fn; if (this.isConnected) { this._bindOverscroll(); this._drivable?.bumpEpoch(); } }
  get atBottom(): ReadonlySignal<boolean> { return this._atBottom; }
  get unreadCount(): ReadonlySignal<number> { return this._unread; }
  get refreshing(): ReadonlySignal<boolean> { return this._refreshing; }
  cancelOverscroll(): void { this._bounceCtrl?.cancel(); }
  scrollToBottom(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); this._bounceCtrl?.cancel();
    const target = Math.max(0, this.scrollHeight - this.clientHeight);
    this._autoScroll = true;
    try {
      if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: target, behavior: 'smooth' });
      else this.scrollTop = target;
      this._lastTop = this.scrollTop;
    } finally { this._autoScroll = false; }
    this._setBottom(true, true); this._unread.value = 0; this._syncJump(); this._syncFade();
  }
  scrollToTop(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); this._bounceCtrl?.cancel();
    if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: 0, behavior: 'smooth' });
    else this.scrollTop = 0;
    this._lastTop = this.scrollTop; this._setBottom(this._distBottom() <= BOTTOM_THRESHOLD_PX, true); this._syncFade();
  }
  scrollToKey(key: string): boolean {
    if (!key) return false;
    for (const el of this.querySelectorAll<HTMLElement>('[data-key]')) {
      if (el.dataset['key'] === key) { el.scrollIntoView?.({ block: 'nearest', behavior: getMotionScale(this) > 0 ? 'auto' : 'instant' }); this._onScroll(); return true; }
    }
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

  connectedCallback(): void {
    for (const k of ['axis', 'pin', 'bounce', 'fade', 'onRefresh'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    if (!this._jumpAnchor) {
      const a = document.createElement('div'), b = document.createElement('button');
      a.dataset['part'] = 'jump-anchor'; b.type = 'button'; b.dataset['part'] = 'jump'; b.textContent = 'Jump to latest'; b.hidden = true;
      a.appendChild(b); this._jumpAnchor = a; this._jumpBtn = b;
    }
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    this._pinned = this.pin === 'bottom' || this._distBottom() <= BOTTOM_THRESHOLD_PX;
    this._pinSig.value = this.pin; this._atBottom.value = this._pinned; this._unread.value = 0; this.toggleAttribute('data-at-bottom', this._pinned);
    presence(this._jumpBtn!, computed(() => this._pinSig.value === 'bottom' && !this._atBottom.value && this._unread.value > 0), { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._jumpBtn!, { signal: ac.signal, onPress: () => this.scrollToBottom() });
    this.addEventListener('scroll', () => this._onScroll(), { passive: true, signal: ac.signal });
    this.addEventListener('touchstart', (ev: TouchEvent) => { this._ptrAllowed = this._canPtr(ev.target); }, { capture: true, passive: true, signal: ac.signal });
    this.addEventListener('wheel', () => { this._ptrAllowed = false; }, { capture: true, passive: true, signal: ac.signal });
    this._bindOverscroll();
    if (this.pin === 'bottom') { this._ensureJump(); this._pinFlush(); }
    if (typeof MutationObserver === 'function') { this._mo = new MutationObserver((ms) => this._onMutate(ms)); this._mo.observe(this, { childList: true, subtree: true, characterData: true }); }
    if (typeof ResizeObserver === 'function') {
      this._ro = new ResizeObserver(() => { if (this.pin === 'bottom' && this._pinned) this._pinFlush(); this._syncFade(); });
      this._ro.observe(this);
    }
    this._drivable = attachDrivable(this, {
      kind: 'scroll', label: () => this.getAttribute('aria-label') ?? 'Scroll region',
      state: () => ({ axis: this.axis, pin: this.pin, atBottom: this._atBottom.peek(), unreadCount: this._unread.peek(), refreshing: this._refreshing.peek() }),
      commands: [
        { id: 'scroll.to', title: 'Scroll to position', description: 'Scroll to top, bottom, or keyed item.', door: 'read', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', required: ['target'], additionalProperties: false, properties: { target: { type: 'string', enum: ['top', 'bottom', 'key'] }, key: { type: 'string' } } },
          run: (a) => { if (a['target'] === 'top') { this.scrollToTop(); return true; } if (a['target'] === 'bottom') { this.scrollToBottom(); return true; } return typeof a['key'] === 'string' ? this.scrollToKey(a['key']) : false; } },
        { id: 'scroll.page', title: 'Scroll page', description: 'Scroll up or down by one page.', door: 'read', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', required: ['direction'], additionalProperties: false, properties: { direction: { type: 'string', enum: ['up', 'down'] } } },
          run: (a) => { this.scrollPage(a['direction'] === 'up' ? 'up' : 'down'); return this.scrollTop; } },
        { id: 'scroll.refresh', title: 'Refresh', description: 'Trigger scroll pull-to-refresh callback.', door: 'read', capabilities: ['ui.read'],
          run: async () => { if (!this._onRefresh) return false; await this.refresh(); return true; } },
      ],
    }, { signal: ac.signal });
    this._syncFade();
  }

  disconnectedCallback(): void {
    this._cancelFollow(); this._mo?.disconnect(); this._mo = null; this._ro?.disconnect(); this._ro = null;
    this._bounceCtrl = null; this._overAc?.abort(); this._overAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this.isConnected) return;
    if (name === 'axis' || name === 'bounce') this._bindOverscroll();
    if (name === 'pin') { this._pinSig.value = this.pin; if (this.pin === 'bottom') { this._ensureJump(); if (this._distBottom() <= BOTTOM_THRESHOLD_PX) { this._setBottom(true, false); this._pinFlush(); } } else { this._cancelFollow(); this._unread.value = 0; this._syncJump(); } }
    this._syncFade();
  }

  private _distBottom(): number { return Math.max(0, this.scrollHeight - this.clientHeight - this.scrollTop); }
  private _cancelFollow(): void { if (this._followRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._followRaf); this._followRaf = null; }
  private _syncJump(): void { if (this._jumpBtn) { const n = this._unread.peek(); this._jumpBtn.textContent = n > 0 ? `Jump to latest (${n})` : 'Jump to latest'; } }

  private _bindOverscroll(): void {
    this._bounceCtrl = null; this._overAc?.abort(); this._overAc = null;
    const hasPtr = this._onRefresh !== null && this.axis !== 'x';
    if (!this._ac || this._ac.signal.aborted || (!this.bounce && !hasPtr)) return;
    const oac = (this._overAc = new AbortController());
    const target = this.querySelector<HTMLElement>(':scope > [data-overscroll-target], :scope > [data-overscroll-clip] > [data-overscroll-target]') ?? this;
    this._bounceCtrl = attachSpringOverscroll(this, target, {
      signal: oac.signal, axis: this.axis === 'x' ? 'x' : 'y', bounce: this.bounce,
      isAuto: () => this._autoScroll,
      canPtr: () => hasPtr && this._ptrAllowed && this.scrollTop <= BOUNDARY_EPS_PX && !this.closest(PTR_BLOCK_SEL),
      ...(hasPtr ? { onRefresh: async () => { this._ptrAllowed = false; await this.refresh(); } } : {}),
    });
    if (this.axis === 'both') this.style.touchAction = 'pan-x pan-y';
  }

  private _canPtr(target: EventTarget | null): boolean {
    if (!this._onRefresh || this.axis === 'x' || this.scrollTop !== 0 || this.closest(PTR_BLOCK_SEL) || getActiveModalRoot(this.ownerDocument)) return false;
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
    const top = this.scrollTop, dist = this._distBottom(), up = top < this._lastTop - 0.5;
    this._lastTop = top;
    if (this._autoScroll) { this._syncFade(); return; }
    if (up && dist > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); }
    else if (dist <= BOTTOM_THRESHOLD_PX) { this._unread.value = 0; this._syncJump(); this._setBottom(true, true); }
    else if (this.pin !== 'bottom') this._setBottom(false, false);
    this._syncFade();
  }

  private _onMutate(ms: readonly MutationRecord[]): void {
    if (this._mutating || this.pin !== 'bottom') return;
    const roots = new Set<Node>(); let added = 0, hit = false;
    for (const m of ms) {
      if (this._jumpAnchor && (m.target === this._jumpAnchor || this._jumpAnchor.contains(m.target))) continue;
      hit = true;
      let a: Node | null = m.target; while (a && a !== this && !roots.has(a)) a = a.parentNode;
      if (m.type === 'childList' && a === this) for (const n of Array.from(m.addedNodes)) if (n !== this._jumpAnchor && n.nodeType === 1) { roots.add(n); added++; }
    }
    if (!hit) return;
    this._ensureJump();
    if (this._pinned) {
      this._pinFlush();
      if (this._followRaf === null && typeof requestAnimationFrame === 'function') {
        this._followRaf = requestAnimationFrame(() => { this._followRaf = null; if (this.isConnected && this.pin === 'bottom' && this._pinned) this._pinFlush(); });
      }
    } else if (added > 0) { this._unread.value = this._unread.peek() + added; this._syncJump(); this._drivable?.bumpEpoch(); }
  }

  private _ensureJump(): void {
    const a = this._jumpAnchor;
    if (!a || (a.parentElement === this && a.nextSibling === null)) return;
    this._mutating = true; try { this.appendChild(a); } finally { this._mo?.takeRecords(); this._mutating = false; }
  }
  private _pinFlush(): void {
    this._autoScroll = true;
    try { this.scrollTop = Math.max(0, this.scrollHeight - this.clientHeight); this._lastTop = this.scrollTop; } finally { this._autoScroll = false; }
    this._syncFade();
  }
  private _setBottom(next: boolean, emit: boolean): void {
    const changed = next !== this._pinned || next !== this._atBottom.peek();
    this._pinned = next; this._atBottom.value = next; this.toggleAttribute('data-at-bottom', next);
    if (changed) {
      this._drivable?.bumpEpoch();
      if (emit && this.pin === 'bottom') this.dispatchEvent(new CustomEvent('imp-pin-change', { bubbles: true, composed: true, detail: { pinned: next, atBottom: next } }));
    }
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
