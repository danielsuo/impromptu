// <imp-scroll> — native 60fps scroll container, sticky pin="bottom", native OS overscroll & opt-in root PTR (ui/SPEC.md §7.2.1, §7.3 #77).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { getActiveModalRoot } from '../core/focus';
import { isInOsEdgeGuard } from '../core/gesture';
import { getMotionScale, presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type ReadonlySignal, type Signal, computed, effect, signal } from '../core/reactive';

export type ScrollAxis = 'y' | 'x' | 'both';
export type ScrollPin = 'none' | 'bottom';
export type ScrollRefreshHandler = () => Promise<void>;
export const BOTTOM_THRESHOLD_PX = 24;
const PTR_THRESHOLD_PX = 64, PTR_SLOP_PX = 10, BOUNDARY_EPS_PX = 1;
const PTR_BLOCK_SEL = 'dialog,imp-dialog,imp-sheet,imp-drawer,[role="dialog"],[role="alertdialog"],[aria-modal="true"],[data-overlay],[data-ptr-block]';

export class ImpScroll extends HTMLElement {
  static readonly observedAttributes = ['axis', 'pin', 'bounce', 'fade'];
  private readonly _atBottom: Signal<boolean> = signal(true); private readonly _unread: Signal<number> = signal(0);
  private readonly _refreshing: Signal<boolean> = signal(false); private readonly _pinSig: Signal<ScrollPin> = signal('none');
  private _onRefresh: ScrollRefreshHandler | null = null; private _inflight: Promise<void> | null = null;
  private _ac: AbortController | null = null; private _ptrAc: AbortController | null = null;
  private _mo: MutationObserver | null = null; private _ro: ResizeObserver | null = null;
  private _jumpAnchor: HTMLDivElement | null = null; private _jumpBtn: HTMLButtonElement | null = null;
  private _drivable: DrivableHandle | null = null; private _followRaf: number | null = null;
  private _pinned = true; private _autoScroll = false; private _mutating = false; private _lastTop = 0; private _lastCh = 0; private _lastH = 0;

  get axis(): ScrollAxis { const v = this.getAttribute('axis'); return v === 'x' || v === 'both' ? v : 'y'; }
  set axis(v: ScrollAxis) { this.setAttribute('axis', v === 'x' || v === 'both' ? v : 'y'); }
  get pin(): ScrollPin { return this.getAttribute('pin') === 'bottom' ? 'bottom' : 'none'; }
  set pin(v: ScrollPin) { this.setAttribute('pin', v === 'bottom' ? 'bottom' : 'none'); }
  get bounce(): boolean { return this.getAttribute('bounce') !== 'false'; }
  set bounce(v: boolean) { this.setAttribute('bounce', v ? 'true' : 'false'); }
  get fade(): boolean { return this.hasAttribute('fade') && this.getAttribute('fade') !== 'false'; }
  set fade(v: boolean) { this.toggleAttribute('fade', v); }
  get onRefresh(): ScrollRefreshHandler | null { return this._onRefresh; }
  set onRefresh(fn: ScrollRefreshHandler | null) { this._onRefresh = fn; if (this.isConnected) { this._bindPtr(); this._drivable?.bumpEpoch(); } }
  get atBottom(): ReadonlySignal<boolean> { return this._atBottom; }
  get unreadCount(): ReadonlySignal<number> { return this._unread; }
  get refreshing(): ReadonlySignal<boolean> { return this._refreshing; }
  scrollToBottom(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow(); const target = Math.max(0, this.scrollHeight - this.clientHeight); this._autoScroll = true;
    try {
      if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: target, behavior: 'smooth' });
      else this.scrollTop = target;
      this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight;
    } finally { this._autoScroll = false; }
    this._setBottom(true, true); this._syncFade();
  }
  scrollToTop(opts?: { readonly behavior?: ScrollBehavior }): void {
    this._cancelFollow();
    if (opts?.behavior === 'smooth' && getMotionScale(this) > 0 && typeof this.scrollTo === 'function') this.scrollTo({ top: 0, behavior: 'smooth' });
    else this.scrollTop = 0;
    this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; this._setBottom(this._distBottom() <= BOTTOM_THRESHOLD_PX, true); this._syncFade();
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

  connectedCallback(): void {
    for (const k of ['axis', 'pin', 'bounce', 'fade', 'onRefresh'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    if (!this._jumpAnchor) {
      const a = document.createElement('div'), b = document.createElement('button');
      a.className = 'imp-scroll-jump-anchor'; a.dataset['part'] = 'jump-anchor'; b.type = 'button'; b.dataset['part'] = 'jump'; b.textContent = 'Jump to latest'; b.hidden = true;
      a.appendChild(b); this._jumpAnchor = a; this._jumpBtn = b;
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._pinned = this.pin === 'bottom' || this._distBottom() <= BOTTOM_THRESHOLD_PX;
    this._pinSig.value = this.pin; this._atBottom.value = this._pinned; this._unread.value = 0; this.toggleAttribute('data-at-bottom', this._pinned);
    presence(this._jumpBtn!, computed(() => this._pinSig.value === 'bottom' && !this._atBottom.value && this._unread.value > 0), { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._jumpBtn!, { signal: ac.signal, onPress: () => this.scrollToBottom() });
    this.addEventListener('scroll', () => this._onScroll(), { passive: true, signal: ac.signal });
    this._bindPtr();
    if (this.pin === 'bottom') { this._ensureJump(); this._pinFlush(); } else { this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; }
    if (typeof MutationObserver === 'function') { this._mo = new MutationObserver((ms) => this._onMutate(ms)); this._mo.observe(this, { childList: true, subtree: true, characterData: true }); }
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(() => { if (this.clientHeight <= 0) { if (this._pinned) { this._lastTop = 0; this._lastCh = 0; } return; } if (this.pin === 'bottom' && this._pinned) this._pinFlush(); else if (this._distBottom() <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true); this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; this._syncFade(); }); this._ro.observe(this); }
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
    this._ptrAc?.abort(); this._ptrAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this.isConnected) return;
    if (name === 'axis') this._bindPtr();
    if (name === 'pin') { this._pinSig.value = this.pin; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; if (this.pin === 'bottom') { this._ensureJump(); if (this._distBottom() <= BOTTOM_THRESHOLD_PX) { this._setBottom(true, false); this._pinFlush(); } } else { this._cancelFollow(); this._unread.value = 0; this._syncJump(); } }
    this._syncFade();
  }

  private _distBottom(): number { return Math.max(0, this.scrollHeight - this.clientHeight - this.scrollTop); }
  private _cancelFollow(): void { if (this._followRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._followRaf); this._followRaf = null; }
  private _syncJump(): void { if (this._jumpBtn) { const n = this._unread.peek(); this._jumpBtn.textContent = n > 0 ? `Jump to latest (${n})` : 'Jump to latest'; } }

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
    const ch = this.clientHeight; if (ch <= 0) { if (this._pinned) { this._lastTop = 0; this._lastCh = 0; } return; }
    const top = this.scrollTop, dist = this._distBottom(), up = top < this._lastTop - 1 && (this._lastCh <= 0 || top + ch < this._lastTop + this._lastCh - 1);
    if (Math.abs(top - this._lastTop) > 1 || ch !== this._lastCh || dist <= BOTTOM_THRESHOLD_PX) { this._lastTop = top; this._lastCh = ch; }
    this._lastH = this.scrollHeight; if (this._autoScroll) { this._syncFade(); return; }
    if (up && dist > BOTTOM_THRESHOLD_PX) { this._cancelFollow(); this._setBottom(false, true); }
    else if (dist <= BOTTOM_THRESHOLD_PX) this._setBottom(true, true);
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
  private _pinFlush(): void {
    this._autoScroll = true;
    try { this.scrollTop = Math.max(0, this.scrollHeight - this.clientHeight); this._lastTop = this.scrollTop; this._lastCh = this.clientHeight; this._lastH = this.scrollHeight; } finally { this._autoScroll = false; }
    this._syncFade();
  }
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
