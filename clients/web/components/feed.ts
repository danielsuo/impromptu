// <imp-feed> — 10k+ variable-height Fenwick-virtualized stream over <imp-scroll> (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { ensureFocusVisible, isEditableElement } from '../core/focus';
import { formatCount } from '../core/format';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type ReadonlySignal, type Signal, effect, signal } from '../core/reactive';
import { type ScrollAlign, type VirtualRange, type Virtualizer, createVirtualizer } from '../core/virtual';
import { defineIcon } from './icon';
import { type ImpMessage, type MessageStatus, type MessageTimestamp, defineMessage } from './message';
import { emitImp, isImeComposing, makeEl, makeIcon, upgradeProps } from './omnibox';
import { BOTTOM_THRESHOLD_PX, type ImpScroll, type ScrollPin, type ScrollRefreshHandler, defineScroll } from './scroll';
import { type VisibleResizeObserver, computeAlignedScrollTop, createVisibleResizeObserver, hasScrollIntent, isInInactivePane, isPinLayoutClamp, isScrollGestureActive, noteScrollBaseline, onScrollBaseline, syncKeyboardScroll } from './scroll_helpers';

export type FeedPin = ScrollPin;
export type FeedKeyResolver<T = unknown> = string | ((item: T, index: number) => string);
export type FeedItemRenderer<T = unknown> = (item: T, index: number, prev?: HTMLElement) => HTMLElement;
export type FeedLoadOlderHandler = () => void | Promise<void>;
export interface FeedDefaultItem {
  readonly id?: string | number; readonly key?: string | number; readonly author?: string; readonly avatar?: string;
  readonly timestamp?: MessageTimestamp; readonly body?: string; readonly text?: string; readonly status?: MessageStatus;
  readonly pending?: boolean; readonly tainted?: boolean; readonly replyCount?: number;
}
interface MountedEntry<T> { item: T; index: number; wrap: HTMLDivElement; content: HTMLElement; }
export interface FeedScrollAnchor { readonly key: string; readonly index: number; readonly relTop: number; }
export interface FeedScrollState { readonly pinned: boolean; readonly anchors: readonly FeedScrollAnchor[]; readonly top: number; }

/** Sentinel `unread-after-key` value placing the unread divider before the very first item. */
export const FEED_UNREAD_START_KEY = 'imp:unread-start' as const;
/** Options for atomic `ImpFeed.replaceItems` stream replacement. */
export interface FeedReplaceOptions { readonly unreadAfterKey?: string | null; readonly anchorKey?: string | null; readonly followBottom?: boolean; }
const DEFAULT_ESTIMATE_PX = 72, DEFAULT_OVERSCAN = 4, MAX_SIZE_CACHE = 512, MIN_OVERSCAN_PX = 600;

function resolveKey<T>(item: T, index: number, spec: FeedKeyResolver<T>): string {
  if (typeof spec === 'function') return String(spec(item, index));
  if (item && typeof item === 'object') {
    const r = item as Record<string, unknown>, v = r[spec] ?? r['id'] ?? r['key'];
    if (typeof v === 'string' || typeof v === 'number') return String(v);
  }
  return String(index);
}

function defaultRender(doc: Document, item: unknown, key: string, prev?: HTMLElement): HTMLElement {
  if (item && typeof item === 'object' && ('author' in item || 'body' in item)) {
    const d = item as FeedDefaultItem, m = (prev?.tagName === 'IMP-MESSAGE' ? prev : doc.createElement('imp-message')) as ImpMessage;
    m.dataset['key'] = key;
    Object.assign(m, { author: typeof d.author === 'string' ? d.author : '', avatar: typeof d.avatar === 'string' ? d.avatar : '',
      timestamp: d.timestamp ?? '', status: d.status ?? 'sent', pending: Boolean(d.pending), tainted: Boolean(d.tainted),
      replyCount: typeof d.replyCount === 'number' ? d.replyCount : 0,
      body: typeof d.body === 'string' ? d.body : typeof d.text === 'string' ? d.text : '' });
    return m;
  }
  const el = prev?.dataset['defaultRow'] !== undefined ? prev : makeEl(doc, 'div', 'imp-feed-text');
  el.dataset['defaultRow'] = ''; el.textContent = typeof item === 'string' ? item : String((item as FeedDefaultItem | null)?.text ?? item ?? '');
  return el;
}

export class ImpFeed<T = FeedDefaultItem> extends HTMLElement {
  static readonly observedAttributes = ['pin', 'streaming', 'unread-after-key', 'has-more'] as const;
  private readonly _pinnedSig: Signal<boolean> = signal(true); private readonly _unreadSig: Signal<number> = signal(0);
  private readonly _jumpOpen: Signal<boolean> = signal(false); private readonly _olderSig: Signal<boolean> = signal(false);
  private readonly _mounted = new Map<string, MountedEntry<T>>(); private readonly _wrapKey = new WeakMap<Element, string>(); private readonly _sizeCache = new Map<string, number>();
  private _items: readonly T[] = []; private _keys: string[] = []; private _itemKey: FeedKeyResolver<T> = 'id';
  private _renderItem: FeedItemRenderer<T> | null = null; private _onLoadOlder: FeedLoadOlderHandler | null = null;
  private _onRefresh: ScrollRefreshHandler | null = null; private _olderRun: Promise<void> | null = null;
  private _focusedKey: string | null = null; private _hasMoreSet = false; private _syncingAttr = false; private _streamGen = 0; private _writingTop = false; private _hidden = false; private _lastTop = 0; private _lastCh = 0; private _lastSh = 0; private _lastCw = 0; private _logPad = 0; private _vpOff = 0; private _vpH = 400; private _winStart = 0; private _winEnd = 0; private _saved: FeedScrollState | null = null; private _restored: FeedScrollAnchor | null = null;
  private _ac: AbortController | null = null; private _ro: VisibleResizeObserver | null = null; private _winRaf: number | null = null;
  private _virt: Virtualizer | null = null; private _drivable: DrivableHandle | null = null;
  private _scroller: ImpScroll | null = null; private _log: HTMLDivElement | null = null;
  private _spTop: HTMLDivElement | null = null; private _spBot: HTMLDivElement | null = null; private _divider: HTMLDivElement | null = null;
  private _emptyEl: HTMLDivElement | null = null; private _jumpBtn: HTMLButtonElement | null = null; private _jumpText: HTMLSpanElement | null = null;

  get items(): readonly T[] { return this._items; }
  set items(next: readonly T[]) { this._applyItems(Array.isArray(next) ? next : []); }
  /** Atomically updates `unreadAfterKey` and `items`, jumping straight to `anchorKey` when its tail exceeds the viewport, or directly to bottom when `followBottom` is set. */
  replaceItems(next: readonly T[], opts?: FeedReplaceOptions): boolean {
    if (opts && 'unreadAfterKey' in opts) {
      this._syncingAttr = true;
      try { this.unreadAfterKey = opts.unreadAfterKey ?? null; } finally { this._syncingAttr = false; }
    }
    return this._applyItems(Array.isArray(next) ? next : [], false, opts?.anchorKey ?? null, Boolean(opts?.followBottom));
  }
  get itemKey(): FeedKeyResolver<T> { return this._itemKey; }
  set itemKey(v: FeedKeyResolver<T>) { this._itemKey = v ?? 'id'; if (this._ac) this._applyItems(this._items, true); }
  get renderItem(): FeedItemRenderer<T> | null { return this._renderItem; }
  set renderItem(fn: FeedItemRenderer<T> | null) { this._renderItem = typeof fn === 'function' ? fn : null; if (this._ac) { this._clearMounted(); this._renderWindow(true); this._drivable?.bumpEpoch(); } }
  get pin(): FeedPin { return this.getAttribute('pin') === 'none' ? 'none' : 'bottom'; }
  set pin(v: FeedPin) { this.setAttribute('pin', v === 'none' ? 'none' : 'bottom'); }
  get hasMore(): boolean { return this.hasAttribute('has-more') && this.getAttribute('has-more') !== 'false'; }
  set hasMore(v: boolean) { this._hasMoreSet = true; this.toggleAttribute('has-more', Boolean(v)); this._syncLoadMore(); }
  get onLoadOlder(): FeedLoadOlderHandler | null { return this._onLoadOlder; }
  set onLoadOlder(fn: FeedLoadOlderHandler | null) { this._onLoadOlder = typeof fn === 'function' ? fn : null; this._syncLoadMore(); this._drivable?.bumpEpoch(); }
  get onRefresh(): ScrollRefreshHandler | null { return this._onRefresh; }
  set onRefresh(fn: ScrollRefreshHandler | null) { this._onRefresh = typeof fn === 'function' ? fn : null; if (this._scroller) this._scroller.onRefresh = this._onRefresh; this._drivable?.bumpEpoch(); }
  get streaming(): boolean { return this.hasAttribute('streaming'); }
  set streaming(v: boolean) { this.toggleAttribute('streaming', Boolean(v)); }
  get unreadAfterKey(): string | null { return this.getAttribute('unread-after-key'); }
  set unreadAfterKey(v: string | null) { if (v) this.setAttribute('unread-after-key', v); else this.removeAttribute('unread-after-key'); }
  get pinned(): ReadonlySignal<boolean> { return this._pinnedSig; }
  get unreadCount(): ReadonlySignal<number> { return this._unreadSig; }
  get scrollerElement(): ImpScroll | null { return this._scroller; }
  get mountedCount(): number { return this._mounted.size; }

  updateItem(key: string, next: T): boolean {
    const idx = this._virt?.indexOfKey(key) ?? -1; if (idx < 0) return false;
    const sc = this._scroller, hidden = this._checkHidden(), wasRest = !hidden && !this._hidden && sc ? this._wasOffBottom() && !this._movedUp(sc.scrollTop, sc.clientHeight) : false, pSh = this._lastSh, pCh = this._lastCh; if (!hidden && !this._hidden) this._syncPin();
    const holding = !hidden && sc ? this._isHolding(sc.scrollTop, sc.clientHeight, sc.scrollHeight) : false;
    const stick = this._shouldStick() && !holding, locked = hidden ? 0 : (sc?.scrollTop ?? 0), entry = this._mounted.get(key);
    this._items = this._items.map((x, i) => (i === idx ? next : x));
    if (entry) { this._patchEntry(entry, next, idx); if (!hidden) this._measureEntries([entry], stick && !this._hidden); }
    if (!hidden && sc) { if (this._hidden) this.restoreScroll(); else if (stick) this._flushBottom(false, wasRest ? [pSh, pCh] : null); else { if (Math.abs(sc.scrollTop - locked) > 0.5) this._setTop(locked); if (!holding && this._isAtBottom()) this._pinAtBottom(); this._recordScroll(); } }
    this._drivable?.bumpEpoch(); return true;
  }
  saveScroll(): FeedScrollState | null {
    const sc = this._scroller; if (!sc || !this._items.length) return null;
    if (!this._checkHidden() && !this._hidden) { if (Math.abs(sc.scrollTop - this._lastTop) > 1) this._onScroll(true); else this._syncPin(); this._recordScroll(); } return this._saved;
  }
  restoreScroll(state?: FeedScrollState | null): boolean {
    const st = state === undefined ? this._saved : state, sc = this._scroller, virt = this._virt; if (state) this._saved = state; if (!st || !sc || !virt || !this._items.length) return false;
    if (this._checkHidden()) { this._setPinned(this.pin === 'bottom' && st.pinned); return false; }
    this._hidden = false; if (st.pinned && this.pin === 'bottom') { this._flushBottom(); this._pinAtBottom(); this._drivable?.bumpEpoch(); return true; }
    this._setPinned(false); const hit = st.anchors.length ? this._pickAnchor(st.anchors) : null;
    if (hit) { this._restoreAnchor(hit); this._restored = hit; } else { this._restored = null; this._setVp(Math.max(0, st.top - this._lead()), this._viewH()); this._renderWindow(false); this._measureEntries(Array.from(this._mounted.values()), false); this._setTop(st.top); }
    if (this._isAtBottom()) this._pinAtBottom(); this._lastCw = sc.clientWidth; this._recordScroll(); this._drivable?.bumpEpoch(); return true;
  }
  jumpToLatest(): void { this._streamGen++; this._saved = { pinned: true, anchors: [], top: 0 }; this._flushBottom(false); this._setPinned(true); this._setUnread(0); this._drivable?.bumpEpoch(); }
  scrollToItem(keyOrIdx: string | number, opts?: { readonly align?: ScrollAlign; readonly focus?: boolean }): boolean {
    const virt = this._virt, sc = this._scroller; if (!virt || !sc || !this._items.length) return false;
    const idx = typeof keyOrIdx === 'number' ? Math.trunc(keyOrIdx) : virt.indexOfKey(keyOrIdx);
    if (!(idx >= 0 && idx < this._items.length)) return false;
    const align = opts?.align ?? 'start', key = this._keys[idx]!, lead = isInInactivePane(this) ? 0 : this._lead();
    if (opts?.focus) { this._focusedKey = key; virt.setPinnedKey(key); }
    this._restored = null; if (this._checkHidden()) { this._setPinned(false); this._saved = { pinned: false, anchors: [{ key, index: idx, relTop: 0 }], top: virt.offsetOf(idx) }; this._drivable?.bumpEpoch(); return true; } this._hidden = false; if (sc.pin !== 'none') sc.pin = 'none';
    const vh = this._viewH();
    for (let pass = 0; pass < 3; pass++) {
      this._setVp(Math.max(0, sc.scrollTop - lead), vh); const target = virt.scrollToIndex(idx, { align });
      this._setVp(target, vh); const fresh = this._renderWindow(false);
      const hit = this._mounted.get(key); if (!hit) { this._setTop(target + lead); break; }
      const ch = pass === 0 ? this._measureEntries(Array.from(this._mounted.values()), false) : (fresh.length > 0 && this._measureEntries(fresh, false));
      const refined = computeAlignedScrollTop(sc, this._log, hit.wrap, align, virt.scrollToIndex(idx, { align }) + lead);
      if (Math.abs(refined - sc.scrollTop) <= 0.5 && (!ch || pass > 0)) break;
      if (Math.abs(refined - sc.scrollTop) > 0.5) this._setTop(refined);
    }
    const atEnd = this._isAtBottom(); this._setPinned(this.pin === 'bottom' && atEnd); if (atEnd) this._setUnread(0); this._lastCw = sc.clientWidth; this._recordScroll();
    if (opts?.focus) {
      for (const [k, e] of this._mounted) e.wrap.tabIndex = k === key ? 0 : -1;
      const wrap = this._mounted.get(key)?.wrap; if (wrap) { wrap.focus({ preventScroll: true }); ensureFocusVisible(wrap); }
      emitImp(this, 'imp-select', { keys: [key] });
    }
    this._drivable?.bumpEpoch(); return true;
  }
  loadOlder(): Promise<void> {
    if (this._olderRun) return this._olderRun;
    if (!this._onLoadOlder) return Promise.resolve();
    if (this._scroller && this.hasMore) return this._scroller.loadMore();
    return this._hasMoreSet ? Promise.resolve() : this._runLoadOlder();
  }
  private _runLoadOlder(): Promise<void> {
    if (this._olderRun) return this._olderRun;
    const fn = this._onLoadOlder; if (!fn) return Promise.resolve();
    const sc0 = this._scroller; const vis0 = !this._checkHidden() && !this._hidden; if (vis0 && Math.abs(sc0!.scrollTop - this._lastTop) > 1) this._onScroll(true);
    const anchors = vis0 ? this._captureAnchors() : (this._saved && !this._saved.pinned ? this._saved.anchors : []), wasPinned = this._pinnedSig.peek(), gen = this._streamGen;
    if (anchors.length) { this._setPinned(false); if (vis0) this._saved = { pinned: false, anchors: anchors.slice(0, 4), top: sc0!.scrollTop }; }
    this._olderSig.value = true; this._syncBusy();
    return (this._olderRun = Promise.resolve().then(() => fn()).finally(() => {
      this._olderRun = null; this._olderSig.value = false; if (!this._ac) return;
      this._syncBusy(); const vis = !this._checkHidden() && !this._hidden;
      if (this._streamGen === gen && anchors.length) { if (this._shouldStick()) { if (vis) this._flushBottom(); else this._scroller?.scrollToBottom(); } else if (vis && !this._pinnedSig.peek()) { const hit = this._pickAnchor(anchors); if (hit) this._restoreAnchor(hit); } }
      if (this._isAtBottom() || (wasPinned && !anchors.length && this.pin === 'bottom')) this._pinAtBottom();
      if (vis) this._recordScroll(); this._drivable?.bumpEpoch();
    }));
  }

  connectedCallback(): void {
    defineScroll(); defineMessage(); defineIcon();
    if (this.hasAttribute('has-more')) this._hasMoreSet = true;
    upgradeProps(this, ['pin', 'streaming', 'unreadAfterKey', 'hasMore', 'itemKey', 'renderItem', 'onLoadOlder', 'onRefresh', 'items']);
    this._ac?.abort();
    const ac = (this._ac = new AbortController()), cmd = { door: 'two-way', capabilities: ['ui.navigate'], expose: { omnibox: false } } as const;
    this._ensureDom(ac.signal);
    this._keys = this._items.map((it, i) => resolveKey(it, i, this._itemKey));
    this._virt = createVirtualizer({ count: this._keys.length, estimateSize: DEFAULT_ESTIMATE_PX, keyFor: (i) => this._keys[i]!, overscan: DEFAULT_OVERSCAN, signal: ac.signal });
    const hid0 = isInInactivePane(this); this._hidden = hid0 || (this._scroller?.clientHeight ?? 0) <= 0; this._lastCw = hid0 ? 0 : (this._scroller?.clientWidth ?? 0); this._saved = null; this._restored = null;
    this._setPinned(this.pin === 'bottom'); this._setUnread(0); this._syncBusy(); this._syncEmpty();
    if (this._shouldStick()) this._flushBottom(); else { this._renderWindow(!this._hidden); this._recordScroll(); }
    const snap = (): (() => void) => { const top = this._scroller?.scrollTop ?? 0, p = this._pinnedSig.peek(); return () => { if (p) this.jumpToLatest(); else { this._setPinned(false); this._setTop(top); this._renderWindow(true); } }; };
    this._drivable = attachDrivable(this, {
      kind: 'feed', label: () => this.getAttribute('aria-label') ?? 'Message stream',
      state: () => ({ count: this._items.length, pin: this.pin, pinned: this._pinnedSig.peek(), unreadCount: this._unreadSig.peek(),
        streaming: this.streaming, hasMore: this.hasMore, loadingOlder: this._olderSig.peek(), focusedKey: this._focusedKey, unreadAfterKey: this.unreadAfterKey }),
      commands: [
        { ...cmd, id: 'feed.scroll_to', title: 'Scroll stream to item', description: 'Scrolls to an item key, index, top, or bottom.',
          argsSchema: { type: 'object', additionalProperties: false, properties: { itemKey: { type: 'string' }, index: { type: 'integer', minimum: 0 },
            position: { type: 'string', enum: ['top', 'bottom'] }, align: { type: 'string', enum: ['start', 'center', 'end', 'nearest'] }, focus: { type: 'boolean' } } },
          run: (a: { readonly itemKey?: string; readonly index?: number; readonly position?: 'top' | 'bottom'; readonly align?: ScrollAlign; readonly focus?: boolean }) => {
            const undo = snap(), o = { ...(a.align ? { align: a.align } : {}), ...(a.focus !== undefined ? { focus: a.focus } : {}) };
            const ok = a.position === 'bottom' ? (this.jumpToLatest(), true) : a.position === 'top' ? this.scrollToItem(0, { align: 'start' })
              : typeof a.itemKey === 'string' ? this.scrollToItem(a.itemKey, o) : typeof a.index === 'number' ? this.scrollToItem(a.index, o) : false;
            return { value: ok, undo };
          } },
        { ...cmd, id: 'feed.jump_latest', title: 'Jump to latest', description: 'Scrolls to latest and clears unread count.', run: () => { const undo = snap(); this.jumpToLatest(); return { value: true, undo }; } },
        { ...cmd, id: 'feed.load_older', title: 'Load older entries', description: 'Loads older history preserving scroll anchor.', run: async () => this._onLoadOlder ? (await this.loadOlder(), true) : false },
      ],
    }, { signal: ac.signal });
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._cancelWin(); this._ro?.disconnect(); this._ro = null; this._ac?.abort(); this._ac = null; this._clearMounted(); this._sizeCache.clear(); this._virt = null; this._drivable = null; }
  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal || !this._ac || this._syncingAttr) return;
    if (name === 'pin') { const b = this.pin === 'bottom'; this._setPinned(b); if (b) this.jumpToLatest(); else if (this._isAtBottom()) this._setUnread(0); }
    else if (name === 'streaming') { this._syncBusy(); if (this.streaming && this._shouldStick()) { const sc = this._scroller; if (!this._hidden && !this._checkHidden()) this._syncPin(); if (this._shouldStick() && sc && !this._isHolding(sc.scrollTop, sc.clientHeight, sc.scrollHeight)) this._flushBottom(); } }
    else if (name === 'unread-after-key') { const sc = this._scroller, vis = !this._hidden && !this._checkHidden(); if (vis) this._syncPin(); this._renderWindow(false); if (vis && sc && this._shouldStick() && !this._isHolding(sc.scrollTop, sc.clientHeight, sc.scrollHeight)) this._flushBottom(); }
    else if (name === 'has-more') { this._hasMoreSet = true; this._syncLoadMore(); }
    this._drivable?.bumpEpoch();
  }
  private _syncLoadMore(): void {
    const sc = this._scroller; if (!sc) return;
    sc.loadDir = 'start';
    const wantFn = Boolean(this._onLoadOlder);
    if (wantFn && !sc.onLoadMore) sc.onLoadMore = () => this._runLoadOlder();
    else if (!wantFn && sc.onLoadMore) sc.onLoadMore = null;
    const wantMore = wantFn && this.hasMore; if (sc.hasMore !== wantMore) { const vis = !this._hidden && !isInInactivePane(this) && sc.clientHeight > 0, prev = vis ? sc.scrollTop : 0; sc.hasMore = wantMore; if (vis && sc.scrollTop !== prev) this._lastTop = sc.scrollTop; }
  }
  private _ensureDom(sig: AbortSignal): void {
    const doc = this.ownerDocument;
    if (!this._scroller) {
      const sc = Object.assign(doc.createElement('imp-scroll') as ImpScroll, { className: 'imp-feed-scroll', pin: 'bottom' as const, loadDir: 'start' as const });
      sc.dataset['part'] = 'scroller'; sc.dataset['impChrome'] = '';
      const log = makeEl(doc, 'div', 'imp-feed-log', 'log');
      for (const [k, v] of [['role', 'log'], ['aria-live', 'polite'], ['aria-relevant', 'additions text'], ['aria-atomic', 'false']] as const) log.setAttribute(k, v);
      const spTop = makeEl(doc, 'div', 'imp-feed-spacer', 'spacer-top'), spBot = makeEl(doc, 'div', 'imp-feed-spacer', 'spacer-bottom');
      spTop.setAttribute('aria-hidden', 'true'); spBot.setAttribute('aria-hidden', 'true'); log.append(spTop, spBot);
      const div = makeEl(doc, 'div', 'imp-feed-unread', 'unread-divider'), empty = Object.assign(makeEl(doc, 'div', 'imp-feed-empty', 'empty', 'No messages yet'), { hidden: true });
      div.setAttribute('role', 'separator'); div.setAttribute('aria-label', 'Unread messages'); div.appendChild(makeEl(doc, 'span', 'imp-feed-unread-label', undefined, 'New'));
      sc.append(log, empty);
      const wrap = makeEl(doc, 'div', 'imp-feed-jump-wrap', 'jump-wrap'), jump = Object.assign(makeEl(doc, 'button', 'imp-feed-jump', 'jump'), { type: 'button' as const, hidden: true });
      const txt = makeEl(doc, 'span', 'imp-feed-jump-label', undefined, 'Latest');
      wrap.dataset['impChrome'] = ''; jump.append(makeIcon(doc, 'arrow-down'), txt); wrap.appendChild(jump);
      Object.assign(this, { _scroller: sc, _log: log, _spTop: spTop, _spBot: spBot, _divider: div, _emptyEl: empty, _jumpBtn: jump, _jumpText: txt });
      this.append(sc, wrap);
    }
    this._scroller!.onRefresh = this._onRefresh; this._syncLoadMore(); this._log!.setAttribute('aria-label', this.getAttribute('aria-label') ?? 'Messages');
    presence(this._jumpBtn!, this._jumpOpen, { keepAlive: true, effect: (fn, o) => effect(fn, { ...o, lane: 'P0' }), signal: sig });
    attachPress(this._jumpBtn!, { signal: sig, onPress: () => this.jumpToLatest() });
    this._scroller!.addEventListener('imp-pin-change', (ev) => ev.stopPropagation(), { signal: sig }); onScrollBaseline(this._scroller!, (t, c, h) => { if (c > 0 && !this._hidden) { this._lastTop = t; this._lastCh = c; this._lastSh = h; } }, sig);
    this._scroller!.addEventListener('scroll', () => this._onScroll(), { passive: true, signal: sig });
    this._scroller!.addEventListener('scrollend', () => this._recordScroll(), { passive: true, signal: sig });
    this.addEventListener('keydown', (ev: KeyboardEvent) => this._onKeyDown(ev), { signal: sig });
    const ro = createVisibleResizeObserver(this, (es) => this._onResize(es), { probe: this._scroller!, onHide: () => { this._cancelWin(); this._hidden = true; if (this._pinnedSig.peek()) { this._lastTop = 0; this._lastCh = 0; } }, onResume: () => this._onResize([]), signal: sig });
    if (typeof ResizeObserver === 'function') { this._ro = ro; ro.observe(this._scroller!); ro.observe(this._log!, { box: 'border-box' }); }
  }

  private _viewH(): number { return isInInactivePane(this) ? (this._lastCh || 400) : (this._scroller?.clientHeight || 400); }
  private _distBottom(): number { const s = this._scroller; return s ? Math.max(0, s.scrollHeight - s.clientHeight - s.scrollTop) : 0; }
  private _isAtBottom(): boolean { const s = this._scroller; return Boolean(s && !isInInactivePane(this) && s.clientHeight > 0 && this._distBottom() <= BOTTOM_THRESHOLD_PX); }
  private _shouldStick(): boolean { return this.pin === 'bottom' && this._pinnedSig.peek(); }
  private _movedUp(top: number, ch: number): boolean { return top < this._lastTop - 1 && (this._lastCh <= 0 || top + ch < this._lastTop + this._lastCh - 1); }
  private _wasOffBottom(): boolean { return this._lastSh > 0 && this._lastCh > 0 && this._lastSh - this._lastCh - this._lastTop > 1; }
  private _isHolding(top: number, ch: number, sh: number): boolean {
    const s = this._scroller; if (!s) return false;
    if (isScrollGestureActive(s)) return true;
    const dist = Math.max(0, sh - ch - top);
    return dist > 1 && hasScrollIntent(s) && (this._movedUp(top, ch) || this._wasOffBottom());
  }
  private _pinAtBottom(top?: number, ch?: number, sh?: number): void {
    if (this.pin === 'bottom') this._setPinned(true, 0);
    if (this._unreadSig.peek() > 0) this._setUnread(0); else this._syncJump(0);
    const s = this._scroller;
    if (top !== undefined && ch !== undefined) { if (ch > 0) { this._lastTop = top; this._lastCh = ch; if (sh !== undefined) this._lastSh = sh; } }
    else if (s && !isInInactivePane(this) && s.clientHeight > 0) { this._lastTop = s.scrollTop; this._lastCh = s.clientHeight; this._lastSh = s.scrollHeight; }
  }
  private _checkHidden(): boolean { const s = this._scroller; if (s && !isInInactivePane(this) && s.clientHeight > 0) return false; this._hidden = true; if (this._pinnedSig.peek()) { this._lastTop = 0; this._lastCh = 0; this._lastSh = 0; } return true; }
  private _syncPad(s: ImpScroll): void { this._logPad = this._spTop && this._spTop.offsetParent === s ? Math.max(0, this._spTop.offsetTop - this._lead()) : 0; }
  private _recordScroll(fast?: { readonly top: number; readonly base: number }): void {
    const s = this._scroller, v = this._virt; if (!s || !v || this._hidden || !this._items.length || (!fast && (isInInactivePane(this) || s.clientHeight <= 0))) return;
    if (!fast) this._syncPad(s); if (this._shouldStick()) { this._saved = { pinned: true, anchors: [], top: fast ? fast.top : s.scrollTop }; return; }
    if (!fast) { this._saved = { pinned: false, anchors: this._captureAnchors().slice(0, 4), top: s.scrollTop }; return; }
    const i0 = v.indexAtOffset(Math.max(0, fast.top - fast.base)), out: FeedScrollAnchor[] = [];
    for (let i = i0; i < Math.min(this._keys.length, i0 + 4); i++) out.push({ key: this._keys[i]!, index: i, relTop: fast.base + v.offsetOf(i) - fast.top }); this._saved = { pinned: false, anchors: out, top: fast.top };
  }
  private _syncPin(): void { const s = this._scroller; if (!s || this._checkHidden() || this._hidden) return; if (s.clientHeight !== this._lastCh && syncKeyboardScroll(s)) { this._lastTop = s.scrollTop; this._lastCh = s.clientHeight; this._lastSh = s.scrollHeight; } const top = s.scrollTop, ch = s.clientHeight, sh = s.scrollHeight, dist = Math.max(0, sh - ch - top); if (dist <= BOTTOM_THRESHOLD_PX) { if (!this._isHolding(top, ch, sh)) { this._pinAtBottom(top, ch, sh); if (dist <= 1) noteScrollBaseline(s, top, ch, sh); } } else if (this._pinnedSig.peek() && this._movedUp(top, ch) && !isPinLayoutClamp(s)) this._setPinned(false, dist); }
  private _lead(): number { const l = this._log, prev = l?.previousElementSibling as HTMLElement | null; return l && !l.hidden && prev && !prev.hidden ? prev.offsetHeight : 0; }
  private _setTop(top: number): void { const s = this._scroller; if (!s || this._checkHidden()) return; this._writingTop = true; try { s.scrollToOffset(Math.max(0, top)); this._lastTop = s.scrollTop; this._lastCh = s.clientHeight; this._lastSh = s.scrollHeight; } finally { this._writingTop = false; } }
  private _setPinned(next: boolean, dist?: number): void {
    if (next) this._restored = null; const ch = next !== this._pinnedSig.peek(), want: ScrollPin = this.pin === 'bottom' && next ? 'bottom' : 'none';
    this._pinnedSig.value = next;
    if (this._scroller && this._scroller.pin !== want) this._scroller.pin = want;
    if (this.hasAttribute('data-pinned') !== next) this.toggleAttribute('data-pinned', next);
    if (next && this._unreadSig.peek() > 0) this._setUnread(0); else this._syncJump(dist);
    if (ch) emitImp(this, 'imp-pin-change', { pinned: next });
  }
  private _setUnread(n: number): void {
    const c = Math.max(0, Math.trunc(n)), s = formatCount(c, { decimals: 0 });
    this._unreadSig.value = c;
    if (this._jumpText && this._jumpBtn) { this._jumpText.textContent = c > 0 ? `${s} new` : 'Jump to latest'; this._jumpBtn.setAttribute('aria-label', c > 0 ? `Jump to ${s} new messages` : 'Jump to latest'); }
    this._syncJump();
  }
  private _syncJump(dist?: number): void {
    const s = !this._pinnedSig.peek() && this._unreadSig.peek() > 0 && !(dist !== undefined ? dist <= BOTTOM_THRESHOLD_PX : this._isAtBottom());
    if (!s && this._jumpBtn && !this._jumpBtn.hidden) this._jumpBtn.hidden = this._jumpBtn.inert = true;
    this._jumpOpen.value = s;
    if (s && this._jumpBtn && (this._jumpBtn.hidden || this._jumpBtn.inert)) this._jumpBtn.hidden = this._jumpBtn.inert = false;
  }
  private _syncBusy(): void { this._log?.setAttribute('aria-busy', String(this.streaming || this._olderSig.peek())); }
  private _syncEmpty(): void {
    const e = !this._items.length; this.toggleAttribute('data-empty', e);
    if (this._emptyEl) this._emptyEl.hidden = !e || Boolean(this.querySelector(':scope > [data-slot="empty"]'));
    if (this._log) this._log.hidden = e;
  }

  private _captureAnchors(): FeedScrollAnchor[] {
    const sc = this._scroller; if (!sc || sc.clientHeight <= 0 || !this._mounted.size) return [];
    const sr = sc.getBoundingClientRect(), top = sr.top, bot = sr.bottom, out: FeedScrollAnchor[] = [];
    for (const [key, e] of this._mounted) { const r = e.wrap.getBoundingClientRect(); if (r.bottom > top + 0.5 && (bot <= top || r.top < bot)) out.push({ key, index: e.index, relTop: r.top - top }); }
    out.sort((a, b) => a.index - b.index); return out;
  }
  private _pickAnchor(anchors: readonly FeedScrollAnchor[], keys?: readonly string[]): FeedScrollAnchor | null {
    const idxOf = (k: string): number => (keys ? keys.indexOf(k) : (this._virt?.indexOfKey(k) ?? -1));
    let first: FeedScrollAnchor | null = null;
    for (const a of anchors) { const ni = idxOf(a.key); if (ni > a.index) return a; if (ni >= 0 && !first) first = a; }
    return first;
  }
  private _snapTop(top: number): number {
    const t = Math.max(0, top), d = this.ownerDocument.defaultView?.devicePixelRatio || 0;
    return d > 0 ? Math.round(t * d) / d : t;
  }
  private _restoreAnchor(anchor: FeedScrollAnchor): void {
    const virt = this._virt, sc = this._scroller, idx = virt?.indexOfKey(anchor.key) ?? -1; if (!virt || !sc || idx < 0) return;
    const lead = this._lead(), base = lead + this._logPad, estTop = Math.max(0, base + virt.offsetOf(idx) - anchor.relTop), vh = this._viewH();
    // Write spacers before scrollTop so history prepend near top/tail never clamps.
    this._setVp(Math.max(0, estTop - base), vh); this._renderWindow(false); this._setTop(this._snapTop(estTop));
    for (let pass = 0; pass < 3; pass++) {
      const ch = this._measureEntries(Array.from(this._mounted.values()), false);
      const hit = this._mounted.get(anchor.key); if (!hit) { if (pass === 0) { this._setVp(virt.offsetOf(idx), vh); this._renderWindow(false); continue; } break; }
      const drift = hit.wrap.getBoundingClientRect().top - sc.getBoundingClientRect().top - anchor.relTop;
      const target = this._snapTop(sc.scrollTop + drift), needTop = Math.abs(target - sc.scrollTop) > 0.25;
      if (needTop) this._setTop(target);
      this._setVp(Math.max(0, sc.scrollTop - base), vh); const r = this._range();
      if (!needTop && (!ch || (r.startIndex === this._winStart && r.endIndex === this._winEnd))) break;
      this._renderWindow(false, r);
    }
  }
  private _setVp(off: number, h: number): void { this._vpOff = off; this._vpH = h; this._virt?.setViewport(off, h); }
  private _noteSize(key: string | undefined, h: number): void {
    if (!key || !(h > 0)) return;
    const c = this._sizeCache;
    if (c.has(key)) c.delete(key);
    else if (c.size >= MAX_SIZE_CACHE) { const k0 = c.keys().next().value; if (k0 !== undefined) c.delete(k0); }
    c.set(key, h);
  }
  private _range(): VirtualRange {
    const v = this._virt!, r = v.range();
    if (r.items.length <= 3) return r;
    const vh = this._vpH, cs = Math.max(0, Math.min(this._vpOff, Math.max(0, r.totalSize - vh))), ce = cs + vh, pad = Math.max(vh, MIN_OVERSCAN_PX);
    let fv = -1, lv = -1;
    for (const it of r.items) {
      if (it.index < r.startIndex || it.index >= r.endIndex) continue;
      if (it.end > cs && it.start < ce) { if (fv < 0) fv = it.index; lv = it.index; }
    }
    if (fv < 0) return r;
    let s = Math.max(r.startIndex, fv - 1), e = Math.min(r.endIndex, lv + 2);
    while (s > r.startIndex && v.offsetOf(s) > cs - pad) s--;
    while (e < r.endIndex && v.offsetOf(e) < ce + pad) e++;
    if (s === r.startIndex && e === r.endIndex) return r;
    const n = this._items.length, items = r.items.filter((it) => (it.index >= s && it.index < e) || it.pinned);
    return { startIndex: s, endIndex: e, totalSize: r.totalSize, offsetBefore: s > 0 ? v.offsetOf(s) : 0, offsetAfter: Math.max(0, r.totalSize - (e < n ? v.offsetOf(e) : r.totalSize)), items };
  }
  private _syncOffscreen(r: VirtualRange): void {
    const vh = this._vpH, cs = Math.max(0, Math.min(this._vpOff, Math.max(0, r.totalSize - vh))), ce = cs + vh;
    for (const vi of r.items) {
      const k = this._keys[vi.index], e = k !== undefined ? this._mounted.get(k) : undefined;
      if (!e || k === undefined) continue;
      const off = this._sizeCache.has(k) && !vi.pinned && this._focusedKey !== k && (vi.end <= cs || vi.start >= ce);
      if (e.wrap.hasAttribute('data-offscreen') !== off) e.wrap.toggleAttribute('data-offscreen', off);
    }
  }
  private _applyItems(next: readonly T[], rebuild = false, anchorKey: string | null = null, followBottom = false): boolean {
    if (!this._ac || !this._virt || !this._scroller) { this._items = next; return false; }
    const hidden = this._checkHidden(), sc = this._scroller, preSh = this._lastSh, preCh = this._lastCh, preRest = !followBottom && !hidden && !this._hidden && this._wasOffBottom() && !this._movedUp(sc.scrollTop, sc.clientHeight); if (!this._olderSig.peek() && !this._hidden) this._syncPin();
    const prev = this._keys, old = this._items, pLen = prev.length, pFirst = pLen ? prev[0]! : null, pLast = pLen ? prev[pLen - 1]! : null;
    const keys = next.map((it, i) => (!rebuild && i < pLen && it === old[i] ? prev[i]! : resolveKey(it, i, this._itemKey)));
    const fi = pFirst !== null && keys.length > 0 ? (keys[0] === pFirst ? 0 : keys.indexOf(pFirst)) : -1;
    const li = pLast !== null ? keys.lastIndexOf(pLast) : -1, added = pLen > 0 && li >= 0 && li < keys.length - 1 ? keys.length - 1 - li : 0;
    const saved = this._saved, holding = !followBottom && !hidden && this._isHolding(sc.scrollTop, sc.clientHeight, sc.scrollHeight), stick = (followBottom || this._shouldStick()) && !holding;
    const mayOverlap = fi >= 0 || li >= 0 || (!anchorKey && keys.length > 0 && Array.from(this._mounted.keys()).some((k) => keys.includes(k)));
    const anchors = !stick && pLen && mayOverlap ? (this._hidden ? (saved && !saved.pinned ? saved.anchors : []) : this._captureAnchors()) : [];
    const anchor = anchors.length ? this._pickAnchor(anchors, keys) : null, ai = anchor ? keys.indexOf(anchor.key) : -1, shifted = fi > 0 || Boolean(anchor && ai >= 0 && ai !== anchor.index);
    const replaced = !rebuild && !stick && pLen > 0 && keys.length > 0 && fi < 0 && li < 0 && !anchor;
    if (followBottom || replaced || (!keys.length && pLen > 0)) { this._streamGen++; this._restored = null; }
    this._items = next; this._keys = keys; this._virt.setItems({ count: keys.length, keyFor: (i) => this._keys[i]! });
    if (this._sizeCache.size && (pLen === 0 || replaced || (fi < 0 && li < 0))) {
      const cw = hidden ? 0 : sc.clientWidth;
      if (cw > 0 && this._lastCw > 0 && cw !== this._lastCw) this._sizeCache.clear();
      else { for (let i = 0; i < keys.length; i++) {
        const sh = this._sizeCache.get(keys[i]!);
        if (sh !== undefined && Math.abs(sh - this._virt.sizeOf(i)) > 0.5) this._virt.measureIndex(i, sh);
      } }
    }
    this._syncEmpty();
    let anchored = false;
    if (!keys.length) { this._clearMounted(); this._syncSpacers(); this._lastTop = 0; this._lastSh = 0; this._saved = null; this._pinAtBottom(); }
    else if (stick || (this.pin === 'bottom' && (pLen === 0 || replaced))) {
      const ti = !followBottom && anchorKey && !hidden ? this._virt.indexOfKey(anchorKey) : -1;
      if (ti >= 0 && this._virt.totalSize - this._virt.offsetOf(ti) > this._viewH()) {
        if (replaced) this._setUnread(0);
        anchored = this.scrollToItem(ti, { align: 'start' });
      } else { this._flushBottom(false, preRest && !added && pLen > 0 && !replaced ? [preSh, preCh] : null); this._pinAtBottom(); }
    }
    else if (hidden || this._hidden) {
      if (replaced) { this._setUnread(0); this._saved = { pinned: false, anchors: [], top: 0 }; }
      if (hidden) { this._setVp(!replaced && ai >= 0 ? Math.max(0, this._virt.offsetOf(ai) - anchor!.relTop) : (replaced ? 0 : (saved?.top ?? 0)), this._viewH()); this._renderWindow(false); }
      else this.restoreScroll(replaced ? this._saved : (saved ?? { pinned: false, anchors: [], top: this._lastTop }));
      if (!replaced && added > 0 && !this._pinnedSig.peek()) this._setUnread(this._unreadSig.peek() + added);
    } else if (shifted && anchor) { this._setPinned(false); this._restoreAnchor(anchor); if (!holding && this._isAtBottom()) this._pinAtBottom(); else if (added > 0) this._setUnread(this._unreadSig.peek() + added); this._recordScroll(); }
    else {
      if (replaced) this._setUnread(0); const locked = sc.scrollTop;
      this._setVp(Math.max(0, locked - this._lead() - this._logPad), this._viewH()); this._renderWindow(false); this._measureEntries(Array.from(this._mounted.values()), false);
      if (Math.abs(sc.scrollTop - locked) > 0.5) this._setTop(locked);
      if (!holding && this._isAtBottom()) this._pinAtBottom(); else if (added > 0 && !this._pinnedSig.peek()) this._setUnread(this._unreadSig.peek() + added); this._recordScroll();
    }
    if (!anchored) this._drivable?.bumpEpoch();
    return anchored;
  }
  private _flushBottom(measureAll = true, holdRest: readonly [number, number] | null = null): void {
    const virt = this._virt, sc = this._scroller; if (!virt || !sc || !this._items.length) return;
    const wasHidden = this._hidden, hidden = this._checkHidden(); if (!hidden) this._hidden = false;
    const cw = hidden ? 0 : sc.clientWidth, wCh = !hidden && cw > 0 && this._lastCw > 0 && cw !== this._lastCw;
    if (wCh) this._sizeCache.clear();
    const vh = this._viewH(), full = measureAll || wasHidden || wCh;
    for (let pass = 0; pass < (hidden ? 1 : 3); pass++) {
      this._setVp(Math.max(0, virt.totalSize - vh), vh); const fresh = this._renderWindow(false);
      const targets = pass === 0 && full ? Array.from(this._mounted.values()) : fresh;
      const ch = !hidden && targets.length > 0 && this._measureEntries(targets, false);
      if (!ch) break;
    }
    if (holdRest && !hidden && !wasHidden && !wCh) {
      const nCh = sc.clientHeight, nSh = sc.scrollHeight, nTop = sc.scrollTop, dist = Math.max(0, nSh - nCh - nTop);
      if (dist > 1 && dist <= BOTTOM_THRESHOLD_PX && nSh === holdRest[0] && nCh === holdRest[1]) {
        this._lastTop = nTop; this._lastCh = nCh; this._lastSh = nSh;
        if (cw !== this._lastCw || this._logPad === 0) { this._lastCw = cw; this._syncPad(sc); }
        this._saved = { pinned: true, anchors: [], top: nTop };
        return;
      }
    }
    this._writingTop = true; try { sc.scrollToBottom(); this._lastTop = hidden ? 0 : sc.scrollTop; this._lastCh = hidden ? 0 : sc.clientHeight; this._lastSh = hidden ? 0 : sc.scrollHeight; } finally { this._writingTop = false; }
    if (!hidden && (cw !== this._lastCw || this._logPad === 0)) { this._lastCw = cw; this._syncPad(sc); } this._saved = { pinned: true, anchors: [], top: this._lastTop };
  }
  private _cancelWin(): void { if (this._winRaf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._winRaf); this._winRaf = null; }
  private _schedWindow(): void {
    if (typeof requestAnimationFrame !== 'function') { this._renderWindow(true); return; }
    if (this._winRaf !== null) return;
    this._winRaf = requestAnimationFrame(() => {
      this._winRaf = null; const sc = this._scroller; const v = this._virt;
      if (!this._ac || !sc || !v || this._checkHidden() || this._hidden) return;
      if (this._shouldStick()) { this._syncPin(); if (this._shouldStick() && !this._isHolding(sc.scrollTop, sc.clientHeight, sc.scrollHeight)) { this._flushBottom(); return; } }
      this._setVp(Math.max(0, sc.scrollTop - this._lead() - this._logPad), sc.clientHeight);
      const r = this._range();
      if (r.startIndex !== this._winStart || r.endIndex !== this._winEnd) this._renderWindow(false, r);
      else this._syncOffscreen(r);
    });
  }
  private _onScroll(sync = false): void {
    const sc = this._scroller, virt = this._virt; if (!sc || !virt || this._writingTop || this._checkHidden()) return;
    if (this._hidden) { const t0 = sc.scrollTop; const d0 = this._distBottom(); if ((t0 === 0 || Math.abs(t0 - this._lastTop) <= 1 || (d0 <= 1 && this._lastTop > t0) || (this._shouldStick() && d0 <= BOTTOM_THRESHOLD_PX)) && this.restoreScroll()) return; this._hidden = false; }
    if (sc.clientHeight !== this._lastCh && syncKeyboardScroll(sc)) { this._lastTop = sc.scrollTop; this._lastCh = sc.clientHeight; this._lastSh = sc.scrollHeight; }
    // Batch all geometry reads before pin/attribute/DOM writes to avoid forced synchronous layout.
    const top = sc.scrollTop; const ch = sc.clientHeight; const sh = sc.scrollHeight; const dist = Math.max(0, sh - ch - top); const lead = this._lead(); const base = lead + this._logPad; const up = this._movedUp(top, ch) && dist > 1; const down = top > this._lastTop + 1; const gest = isScrollGestureActive(sc);
    if (this._shouldStick() && !gest && !hasScrollIntent(sc) && dist > 1 && ((up && isPinLayoutClamp(sc)) || (!up && (dist > BOTTOM_THRESHOLD_PX || isPinLayoutClamp(sc))))) { this._flushBottom(); return; }
    if (Math.abs(top - this._lastTop) > 1 || gest || hasScrollIntent(sc)) this._restored = null;
    const holdGrow = this._shouldStick() && !up && dist > 1;
    if (!holdGrow && (Math.abs(top - this._lastTop) > 1 || ch !== this._lastCh || (dist <= BOTTOM_THRESHOLD_PX && ((!gest && !hasScrollIntent(sc)) || down)))) { this._lastTop = top; this._lastCh = ch; this._lastSh = sh; } else if (down) this._lastTop = top;
    if (up && dist > BOTTOM_THRESHOLD_PX) this._setPinned(false, dist);
    else if (dist <= BOTTOM_THRESHOLD_PX && (!gest || this._pinnedSig.peek() || down)) { if ((holdGrow || ((gest || (dist > 1 && hasScrollIntent(sc))) && !down)) && this._pinnedSig.peek()) { if (this._unreadSig.peek() > 0) this._setUnread(0); } else this._pinAtBottom(top, ch, sh); }
    this._setVp(Math.max(0, top - base), ch);
    const r = this._range();
    if (r.startIndex === this._winStart && r.endIndex === this._winEnd && (this._mounted.size > 0 || !this._items.length)) { this._syncOffscreen(r); this._recordScroll({ top, base }); return; }
    const fresh = this._renderWindow(false, r);
    if (!sync && this._ro) { this._recordScroll({ top, base }); return; }
    const adj = fresh.length ? this._measureBatch(fresh, false) : 0;
    if (this._shouldStick() && !this._isHolding(top, ch, sh)) { if (fresh.length && this._distBottom() > dist + 1) this._flushBottom(); else this._recordScroll({ top, base }); }
    else { if (adj !== 0) this._setTop(sc.scrollTop + adj); if (!gest && fresh.length && (this._winEnd >= this._items.length || dist <= BOTTOM_THRESHOLD_PX * 4) && this._isAtBottom()) this._pinAtBottom(); this._recordScroll({ top: adj !== 0 ? this._lastTop : top, base }); }
  }
  private _onResize(entries: readonly ResizeObserverEntry[]): void {
    const virt = this._virt, sc = this._scroller; if (!virt || !sc || !this._ac || this._checkHidden()) return;
    if (this._hidden) { this._hidden = false; const cw0 = sc.clientWidth; if (this._lastCw > 0 && cw0 !== this._lastCw) this._sizeCache.clear(); this._lastCw = cw0; if (this._shouldStick()) { this._flushBottom(); this._pinAtBottom(); return; } if (this._saved && this.restoreScroll(this._saved)) return; this._setVp(Math.max(0, sc.scrollTop - this._lead() - this._logPad), this._viewH()); this._renderWindow(true); this._recordScroll(); return; }
    if ((sc.clientHeight !== this._lastCh || entries.some((e) => e.target === sc)) && syncKeyboardScroll(sc)) { this._lastTop = sc.scrollTop; this._lastCh = sc.clientHeight; this._lastSh = sc.scrollHeight; }
    if (entries.some((e) => e.target === sc || e.target === this._log)) this._syncPad(sc);
    const top = sc.scrollTop; const ch = sc.clientHeight; const sh = sc.scrollHeight; const cw = sc.clientWidth; const lead = this._lead(); const base = lead + this._logPad;
    const vTop = Math.max(0, top - base), first = virt.indexAtOffset(vTop), firstOff = first < this._items.length ? virt.offsetOf(first) : Number.POSITIVE_INFINITY;
    let scCh = false; let logCh = false; let itemCh = false; let adj = 0;
    for (const e of entries) { if (e.target === sc) scCh = true; else if (e.target === this._log) logCh = true; }
    const wCh = scCh && this._lastCw > 0 && cw !== this._lastCw;
    if (wCh) this._sizeCache.clear();
    for (const e of entries) {
      if (e.target === sc || e.target === this._log) continue;
      const m = this._mounted.get(this._wrapKey.get(e.target) ?? ''); if (!m) continue;
      const h = e.borderBoxSize?.[0]?.blockSize ?? m.wrap.getBoundingClientRect().height, prev = virt.sizeOf(m.index);
      if (h > 0) {
        this._noteSize(this._keys[m.index], h);
        if (Math.abs(h - prev) > 0.5) { virt.measureIndex(m.index, h); itemCh = true; if (m.index < first || (m.index === first && firstOff + h <= vTop + 0.5)) adj += h - prev; }
      }
    }
    this._lastCw = cw;
    if (!scCh && !itemCh && !logCh) return;
    const dist = Math.max(0, sh - ch - top); const spCh = itemCh && this._syncSpacers(); const gest = isScrollGestureActive(sc);
    const userUp = dist > 1 && (hasScrollIntent(sc) || !sc.atBottom.peek()) && (this._movedUp(top, ch) || this._wasOffBottom());
    const hold = gest || userUp;
    if (this._shouldStick() && userUp && dist > BOTTOM_THRESHOLD_PX && (this._lastSh <= 0 || Math.max(0, this._lastSh - ch) - top > BOTTOM_THRESHOLD_PX)) this._setPinned(false, dist);
    if (this._shouldStick() && !hold) { if (itemCh || scCh || (logCh && dist > 1)) this._flushBottom(wCh); else if (logCh && dist <= 1) { this._lastTop = top; this._lastCh = ch; this._lastSh = sh; noteScrollBaseline(sc, top, ch, sh); } }
    else {
      const still = Math.abs(top - this._lastTop) <= 1 || dist <= 1; if (!still || gest || hasScrollIntent(sc)) this._restored = null; const rHit = !this._shouldStick() && (itemCh || logCh) && this._restored ? this._pickAnchor([this._restored]) : null;
      const wHit = rHit ?? (!this._shouldStick() && wCh && itemCh && still && this._saved && !this._saved.pinned ? this._pickAnchor(this._saved.anchors) : null);
      if (wHit) { const ws = this._winStart, we = this._winEnd; this._restoreAnchor(wHit); if (!hold && this._isAtBottom()) this._pinAtBottom(); this._recordScroll(); const a0 = this._saved?.anchors[0]; if (rHit && this._winStart === ws && this._winEnd === we && ((a0?.key === rHit.key && Math.abs(a0.relTop - rHit.relTop) <= 0.6) || (sc.scrollTop === 0 && top === 0))) this._restored = null; return; }
      const adjBase = adj < 0 && dist <= 1 && ch === this._lastCh && this._lastTop > top + 0.5 ? this._lastTop : top;
      if (adj !== 0) this._setTop(adjBase + adj);
      const curTop = adj !== 0 ? this._lastTop : top;
      if (scCh || itemCh) { this._setVp(Math.max(0, curTop - base), ch); const r = this._range(); if (r.startIndex !== this._winStart || r.endIndex !== this._winEnd) this._schedWindow(); }
      const curDist = spCh ? this._distBottom() : Math.max(0, sh - ch - curTop);
      if (!hold && curDist <= BOTTOM_THRESHOLD_PX) this._pinAtBottom(curTop, ch, sh);
      if (scCh) this._recordScroll(); else if (itemCh) this._recordScroll({ top: curTop, base });
    }
  }

  private _renderWindow(measure: boolean, pre?: VirtualRange): Array<MountedEntry<T>> {
    this._cancelWin();
    const virt = this._virt, log = this._log, spTop = this._spTop, spBot = this._spBot, div = this._divider;
    if (!virt || !log || !spTop || !spBot || !div) return [];
    const r = pre ?? this._range(); const uKey = this.unreadAfterKey; const uIdx = uKey ? virt.indexOfKey(uKey) : -1;
    const vh = this._vpH, cs = Math.max(0, Math.min(this._vpOff, Math.max(0, r.totalSize - vh))), ce = cs + vh;
    const divAt = uIdx >= 0 ? (uIdx + 1 < this._items.length ? uIdx + 1 : -1) : (uKey === FEED_UNREAD_START_KEY && this._items.length ? 0 : -1);
    this._winStart = r.startIndex; this._winEnd = r.endIndex;
    this._writeSpacers(r.offsetBefore, r.offsetAfter);
    const keep = new Set<string>(), fresh: MountedEntry<T>[] = [], doc = this.ownerDocument;
    let cur: ChildNode = spTop; let wantDiv = false;
    for (const vi of r.items) { const k = this._keys[vi.index]; if (k !== undefined && this._items[vi.index] !== undefined) { keep.add(k); if (vi.index === divAt) wantDiv = true; } }
    // Evict departing rows before inserting so kept rows stay in place without reparenting.
    if (!wantDiv && div.parentElement === log) div.remove();
    for (const [k, e] of this._mounted) if (!keep.has(k)) { this._ro?.unobserve(e.wrap); e.wrap.remove(); this._mounted.delete(k); }
    for (const vi of r.items) {
      const idx = vi.index, key = this._keys[idx], item = this._items[idx];
      if (key === undefined || item === undefined) continue;
      if (idx === divAt) { if (cur.nextSibling !== div) log.insertBefore(div, cur.nextSibling); cur = div; }
      let e = this._mounted.get(key);
      if (!e) {
        const wrap = makeEl(doc, 'div', 'imp-feed-item', 'item');
        wrap.dataset['key'] = key; wrap.dataset['index'] = String(idx);
        const content = this._renderItem ? this._renderItem(item, idx) : defaultRender(doc, item, key);
        wrap.appendChild(content); e = { item, index: idx, wrap, content };
        this._mounted.set(key, e); this._wrapKey.set(wrap, key); this._ro?.observe(wrap, { box: 'border-box' }); fresh.push(e);
      } else { if (e.index !== idx) { e.index = idx; e.wrap.dataset['index'] = String(idx); } if (e.item !== item) { this._patchEntry(e, item, idx); fresh.push(e); } }
      const sh = this._sizeCache.get(key);
      if (sh !== undefined) { const iv = `auto ${Math.round(sh * 64) / 64}px`; if (e.wrap.style.containIntrinsicBlockSize !== iv) e.wrap.style.containIntrinsicBlockSize = iv; }
      const off = sh !== undefined && !vi.pinned && this._focusedKey !== key && (vi.end <= cs || vi.start >= ce);
      if (e.wrap.hasAttribute('data-offscreen') !== off) e.wrap.toggleAttribute('data-offscreen', off);
      const ti = this._focusedKey === key || (this._focusedKey === null && idx === r.endIndex - 1) ? 0 : -1;
      if (e.wrap.tabIndex !== ti) e.wrap.tabIndex = ti;
      if (cur.nextSibling !== e.wrap) log.insertBefore(e.wrap, cur.nextSibling);
      cur = e.wrap;
    }
    if (measure && fresh.length) this._measureEntries(fresh, this._shouldStick());
    return fresh;
  }
  private _patchEntry(e: MountedEntry<T>, item: T, idx: number): void {
    e.item = item; e.index = idx;
    const next = this._renderItem ? this._renderItem(item, idx, e.content) : defaultRender(this.ownerDocument, item, this._keys[idx] ?? String(idx), e.content);
    if (next !== e.content) { e.content = next; e.wrap.replaceChildren(next); }
  }
  private _measureEntries(entries: readonly MountedEntry<T>[], pinned: boolean): boolean { return !Number.isNaN(this._measureBatch(entries, pinned, true)); }
  private _measureBatch(entries: readonly MountedEntry<T>[], pinned: boolean, flag = false): number {
    const virt = this._virt; if (!virt || !entries.length || isInInactivePane(this)) return flag ? Number.NaN : 0;
    const hs = entries.map((e) => e.wrap.getBoundingClientRect().height);
    let ch = false, adj = 0;
    for (let i = 0; i < entries.length; i++) {
      const h = hs[i]!, idx = entries[i]!.index;
      if (h > 0) {
        this._noteSize(this._keys[idx], h);
        if (Math.abs(h - virt.sizeOf(idx)) > 0.5) { adj += virt.measureIndex(idx, h); ch = true; }
      }
    }
    if (ch) { this._syncSpacers(); if (pinned && this._scroller) this._setTop(Math.max(0, this._scroller.scrollHeight - this._scroller.clientHeight)); }
    return flag ? (ch ? 1 : Number.NaN) : adj;
  }
  private _writeSpacers(before: number, after: number): boolean {
    const t = this._spTop; const b = this._spBot; if (!t || !b) return false;
    const tv = `${before}px`; const bv = `${after}px`; let ch = false;
    if (t.style.blockSize !== tv) { t.style.blockSize = tv; ch = true; }
    if (b.style.blockSize !== bv) { b.style.blockSize = bv; ch = true; }
    return ch;
  }
  private _syncSpacers(): boolean {
    const v = this._virt; const n = this._items.length; if (!v) return false;
    const s = Math.min(this._winStart, n), e = Math.min(this._winEnd, n);
    return this._writeSpacers(s > 0 ? v.offsetOf(s) : 0, Math.max(0, v.totalSize - (e < n ? v.offsetOf(e) : v.totalSize)));
  }
  private _clearMounted(): void {
    for (const e of this._mounted.values()) { this._ro?.unobserve(e.wrap); e.wrap.remove(); }
    this._mounted.clear(); this._winStart = 0; this._winEnd = 0; this._divider?.remove();
  }
  private _onKeyDown(ev: KeyboardEvent): void {
    if (isImeComposing(ev) || ev.ctrlKey || ev.metaKey || ev.altKey || !this._items.length) return;
    const tgt = ev.target as HTMLElement | null;
    if (isEditableElement(tgt) || (tgt?.closest('button,a[href]') && (ev.key === 'j' || ev.key === 'k' || ev.key === 'Home' || ev.key === 'End'))) return;
    const cur = this._focusedKey !== null ? (this._virt?.indexOfKey(this._focusedKey) ?? -1) : -1, n = this._items.length;
    const next = ev.key === 'ArrowDown' || (ev.key === 'j' && !ev.shiftKey) ? (cur < 0 ? 0 : Math.min(n - 1, cur + 1))
      : ev.key === 'ArrowUp' || (ev.key === 'k' && !ev.shiftKey) ? (cur < 0 ? n - 1 : Math.max(0, cur - 1))
      : ev.key === 'Home' ? 0 : ev.key === 'End' ? n - 1 : -1;
    if (next >= 0) { ev.preventDefault(); this.scrollToItem(next, { align: 'nearest', focus: true }); }
  }
}

export function defineFeed(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-feed')) customElements.define('imp-feed', ImpFeed);
}
defineFeed();
