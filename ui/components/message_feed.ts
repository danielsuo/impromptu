/**
 * @fileoverview Reusable Store-free `<imp-message-feed>` composite primitive.
 *
 * Composes `<imp-pull-to-refresh>`, anchored bidirectional scroll & pagination
 * (short-container auto-fill, top history status pill, unread divider, Jump-to-latest
 * pill), an optional pinned header slot, `<imp-feed>`, an optional live banner slot,
 * and `<imp-feed-composer>` (top- or bottom-docked).
 */

import {type ConstructionDoorKind} from './construction';
import {type ImpComposer} from './composer';
import {
  alignFeedItemInScroller,
  captureFeedAnchor,
  createFeed,
  type FeedConfig,
  type FeedItemConfig,
  type FeedScrollAnchor,
  type FeedVirtualizationStats,
  ImpFeed,
  restoreFeedAnchor,
} from './feed';
import {createFeedComposer, ImpFeedComposer} from './feed_composer';
import {createIcon} from './icon';
import {syncOrderedChildren} from './list';
import {animateScroll, cancelScroll} from './motion';
import {createPullToRefresh, ImpPullToRefresh} from './pull_to_refresh';

/** Labels customizing the top pagination status indicator in `<imp-message-feed>`. */
export interface MessageFeedHistoryLabels {
  loading?: string;
  loadMore?: string;
  beginning?: string;
}

/** Configuration for `<imp-message-feed>` / `createMessageFeed` (100% Store-free). */
export interface MessageFeedConfig {
  /** Keyed feed items rendered in `<imp-feed>`. */
  items: readonly FeedItemConfig[];
  /** Optional pinned header element rendered above the scrollable feed viewport. */
  header?: Node | null;
  /** Optional node rendered inside the scrollable viewport above `<imp-feed>` (e.g., pinned root). */
  leading?: Node | null;
  /** Optional node rendered inside the scrollable viewport below `<imp-feed>` (e.g., live activity). */
  trailing?: Node | null;
  /** Optional live banner element (e.g., typing/working indicator) adjacent to the composer dock. */
  banner?: Node | null;
  /** Empty state card or title string when `items` is empty (`null` suppresses the empty card). */
  empty?: StateCardConfig | string | null;
  /** Initial loading state forwarded to `<imp-feed>`. */
  loading?: boolean;
  /** Loading label forwarded to `<imp-feed>`. */
  loadingText?: string;
  /** Optional item key directly before which an unread divider is rendered. */
  unreadDividerBeforeKey?: string | null;
  /** Text label for the unread divider (default `'New messages'`). */
  unreadDividerLabel?: string;
  /** Whether older history pages exist above the current window. */
  hasMore?: boolean;
  /** External loading-older flag (OR'd with internal pagination in-flight state). */
  loadingOlder?: boolean;
  /** Async callback loading an older page of items; return `false` to halt auto-fill retries. */
  onLoadOlder?: () => boolean | void | Promise<boolean | void>;
  /** Automatically call `onLoadOlder` when content does not fill the viewport (default `true`). */
  autoFill?: boolean;
  /** Top-scroll threshold in pixels for eager older-page loading (default `480`). */
  eagerLoadThresholdPx?: number;
  /** Labels for the top pagination status pill. */
  historyLabels?: MessageFeedHistoryLabels;
  /** Show the `beginning` status pill once `!hasMore && items.length > 0` (default `false`). */
  showBeginningLabel?: boolean;
  /** Enable/configure `<imp-pull-to-refresh>` (`false` disables PTR; default enabled when `onRefresh` set). */
  pullToRefresh?: boolean | Omit<PullToRefreshElementConfig, 'scroller' | 'onRefresh'>;
  /** Stable key shared across pull-to-refresh mounts. */
  refreshKey?: string;
  /** Async callback invoked on pull-to-refresh gesture or `triggerRefresh()`. */
  onRefresh?: () => void | Promise<void>;
  /** Stick to bottom on new arrivals when user is at bottom (default `true`). */
  stickToBottom?: boolean;
  /** Distance from bottom (px) at which the Jump-to-latest pill appears (default `72`). */
  jumpThresholdPx?: number;
  /** Default Jump-to-latest button label when no unseen items are counted (default `'Jump to latest'`). */
  jumpToLatestLabel?: string;
  /** Either `ComposerConfig` (rich defaults true), a pre-built `<imp-composer>`, or `null` to hide dock. */
  composer?: ComposerConfig | HTMLElement | null;
  /** Dock placement for the composer (`'bottom'` default or `'top'`). */
  composerPlacement?: 'bottom' | 'top';
  /** Extra CSS classes for the outer `<imp-message-feed>` host. */
  className?: string;
  /** Extra CSS classes for the inner `<imp-feed>`. */
  feedClass?: string;
  /** Extra CSS classes for the composer dock. */
  dockClass?: string;
  /** Optional attributes applied to the composer dock. */
  dockAttrs?: Record<string, string>;
  /** Accessible label forwarded to `<imp-feed>`. */
  ariaLabel?: string;
  /** Enable CSS `content-visibility: auto` virtualization on feed items (default `true`). */
  virtualize?: boolean;
  /** Construction Mode door hint forwarded to `<imp-feed>`. */
  door?: ConstructionDoorKind;
  /** Animate newly inserted items via Construction Mode when true. */
  animateNew?: boolean;
}

const MF_STICK_BOTTOM_PX = 28;
const MF_DEFAULT_JUMP_THRESHOLD_PX = 72;
const MF_DEFAULT_EAGER_TOP_PX = 480;
const MF_AUTO_FILL_SLOP_PX = 40;

/**
 * Compute pixel distance from the bottom edge of a scrollable element.
 * @param {!HTMLElement} el
 * @return {number}
 */
function mfDistanceFromBottom(el: HTMLElement): number {
  return Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
}

/**
 * Check whether an element is a text input, textarea, or contenteditable editor.
 * @param {*} el
 * @return {boolean}
 */
function mfIsEditorEl(el: unknown): el is HTMLElement {
  return (
    el instanceof HTMLElement &&
    (el instanceof HTMLInputElement ||
      el instanceof HTMLTextAreaElement ||
      el.isContentEditable)
  );
}

/**
 * Reusable Store-free `<imp-message-feed>` composite combining `<imp-pull-to-refresh>`,
 * bidirectional anchored scroll & pagination, Jump-to-latest pill, unread divider,
 * optional pinned header slot, `<imp-feed>`, and `<imp-feed-composer>`.
 */
export class ImpMessageFeed extends HTMLElement {
  private _initialized = false;
  private _cfg: MessageFeedConfig = {items: []};
  private _hasConfig = false;
  private _wasConnectedOnce = false;
  private _shell!: ImpFeedComposer;
  private _viewportEl!: HTMLDivElement;
  private _ptrEl!: ImpPullToRefresh;
  private _scrollerEl!: HTMLDivElement;
  private _historyBarEl!: HTMLDivElement;
  private _leadingSlotEl!: HTMLDivElement;
  private _trailingSlotEl!: HTMLDivElement;
  private _feedEl!: ImpFeed;
  private _jumpBtn!: HTMLButtonElement;

  private _headerRef: Node | null | undefined = undefined;
  private _leadingRef: Node | null | undefined = undefined;
  private _trailingRef: Node | null | undefined = undefined;
  private _bannerRef: Node | null | undefined = undefined;
  private _appliedDockAttrs = new Set<string>();
  private _composerNodeRef: HTMLElement | null = null;
  private _composerCfgRef: ComposerConfig | null | undefined = undefined;
  private _ptrSig = '';
  private _historySig = '';

  private _stuckToBottom = true;
  private _savedScrollTop: number | null = null;
  private _needsReconnectRestore = false;
  private _anchor: FeedScrollAnchor | null = null;
  private _lastScrollTop = 0;
  private _lastClientHeight = 0;
  private _expectedScrollTop = -1;
  private _restoringUntil = 0;
  private _restoringFramePending = false;
  private _restoringFrameRaf = 0;
  private _restoringFrameGen = 0;
  private _reconnectSettling = false;
  private _restoringScroll = false;
  private _smoothScrolling = false;
  private _userScrollGen = 0;

  private _unseenCount = 0;
  private _lastJumpLabel = '';
  private _knownKeys = new Set<string>();
  private _hasSeededKnown = false;
  private _lastTailKey: string | null = null;
  private _loadingOlder = false;
  private _lastAutoFillSig = '';
  private _autoFillExhausted = false;
  private _prefetchedOnScrollUp = false;
  private _autoFillRaf = 0;
  private _cvSyncRaf = 0;
  private _applyPosRaf = 0;
  private _applyPosGen = 0;
  private _restoreEditorOnJump: HTMLElement | null = null;

  private _ac: AbortController | null = null;
  private _ro: ResizeObserver | null = null;

  connectedCallback(): void {
    this.ensureDom();
    this._bindListeners();
    if (!this._wasConnectedOnce) {
      this._wasConnectedOnce = true;
      if (this._hasConfig) this.applyConfig();
      return;
    }
    if (this._hasConfig) {
      this._syncPullToRefresh();
      const posGen = ++this._applyPosGen;
      const scrollGen = this._userScrollGen;
      queueMicrotask(() => {
        if (!this.isConnected || posGen !== this._applyPosGen) {
          return;
        }
        if (scrollGen === this._userScrollGen) {
          this._runApplyPos(true, this._anchor);
        }
        this._bindImageLoadPinning();
        this._scheduleAutoFillCheck();
      });
    }
  }

  disconnectedCallback(): void {
    if (
      !this._stuckToBottom &&
      (this._anchor !== null || typeof this._savedScrollTop === 'number')
    ) {
      if (this._savedScrollTop === null && this._lastScrollTop > 0) {
        this._savedScrollTop = this._lastScrollTop;
      }
      this._needsReconnectRestore = true;
    }
    this._smoothScrolling = false;
    this._reconnectSettling = false;
    this._restoringFramePending = false;
    this._restoringFrameGen++;
    this._applyPosGen++;
    if (this._scrollerEl) cancelScroll(this._scrollerEl);
    if (typeof cancelAnimationFrame === 'function') {
      if (this._autoFillRaf) cancelAnimationFrame(this._autoFillRaf);
      if (this._cvSyncRaf) cancelAnimationFrame(this._cvSyncRaf);
      if (this._applyPosRaf) cancelAnimationFrame(this._applyPosRaf);
      if (this._restoringFrameRaf) cancelAnimationFrame(this._restoringFrameRaf);
    }
    this._autoFillRaf = 0;
    this._cvSyncRaf = 0;
    this._applyPosRaf = 0;
    this._restoringFrameRaf = 0;
    this._ac?.abort();
    this._ac = null;
    this._ro?.disconnect();
    this._ro = null;
  }

  /**
   * Hosted `<imp-feed>` element.
   * @return {!ImpFeed}
   */
  get feed(): ImpFeed {
    this.ensureDom();
    return this._feedEl;
  }

  /**
   * Hosted `<imp-composer>` element (or null when hidden/custom).
   * @return {?ImpComposer}
   */
  get composer(): ImpComposer | null {
    this.ensureDom();
    return this._shell.composer;
  }

  /**
   * Hosted `<imp-feed-composer>` layout shell.
   * @return {!ImpFeedComposer}
   */
  get shell(): ImpFeedComposer {
    this.ensureDom();
    return this._shell;
  }

  /**
   * Hosted `<imp-pull-to-refresh>` wrapper element.
   * @return {!ImpPullToRefresh}
   */
  get pullToRefresh(): ImpPullToRefresh {
    this.ensureDom();
    return this._ptrEl;
  }

  /**
   * Primary scrollable viewport element inside `<imp-pull-to-refresh>`.
   * @return {!HTMLElement}
   */
  get scroller(): HTMLElement {
    this.ensureDom();
    return this._scrollerEl;
  }

  /**
   * Floating Jump-to-latest pill button element.
   * @return {!HTMLButtonElement}
   */
  get jumpButton(): HTMLButtonElement {
    this.ensureDom();
    return this._jumpBtn;
  }

  /**
   * Number of newly arrived unseen items while scrolled away from bottom.
   * @return {number}
   */
  get unseenCount(): number {
    return this._unseenCount;
  }

  /**
   * Whether scroll position is currently anchored to the bottom edge.
   * @return {boolean}
   */
  get stuckToBottom(): boolean {
    return this._stuckToBottom;
  }

  get config(): MessageFeedConfig {
    return this._cfg;
  }

  set config(next: MessageFeedConfig) {
    this._hasConfig = true;
    this._cfg = next || {items: []};
    this.applyConfig();
  }

  /** Update only feed items in place while preserving anchor, composer drafts, and DOM identity. */
  setItems(
    items: readonly FeedItemConfig[],
    opts?: {
      hasMore?: boolean;
      loadingOlder?: boolean;
      unreadDividerBeforeKey?: string | null;
      unreadDividerLabel?: string;
    },
  ): void {
    this._hasConfig = true;
    this._cfg = {
      ...this._cfg,
      items: items || [],
      ...(opts && 'hasMore' in opts ? {hasMore: opts.hasMore} : {}),
      ...(opts && 'loadingOlder' in opts ? {loadingOlder: opts.loadingOlder} : {}),
      ...(opts && 'unreadDividerBeforeKey' in opts
        ? {unreadDividerBeforeKey: opts.unreadDividerBeforeKey}
        : {}),
      ...(opts && 'unreadDividerLabel' in opts
        ? {unreadDividerLabel: opts.unreadDividerLabel}
        : {}),
    };
    this.applyConfig();
  }

  /** Update composer configuration in place without losing focus or draft text. */
  setComposerConfig(next: ComposerConfig): void {
    this.ensureDom();
    this._composerNodeRef = null;
    this._composerCfgRef = next;
    this._cfg = {...this._cfg, composer: next};
    this._shell.setComposerConfig(next);
  }

  /**
   * Returns true when scroll viewport is within `slopPx` of the bottom edge.
   * @param {number=} slopPx
   * @return {boolean}
   */
  isNearBottom(slopPx = MF_STICK_BOTTOM_PX): boolean {
    this.ensureDom();
    return mfDistanceFromBottom(this._scrollerEl) <= slopPx;
  }

  /** Mark the feed as pinned to bottom (clearing unseen counter, known keys, and scroll anchor). */
  pinToBottom(): void {
    this._smoothScrolling = false;
    if (this._scrollerEl) cancelScroll(this._scrollerEl);
    this._stuckToBottom = true;
    this._unseenCount = 0;
    this._anchor = null;
    this._savedScrollTop = null;
    this._needsReconnectRestore = false;
    this._knownKeys.clear();
    this._hasSeededKnown = false;
    this._lastTailKey = null;
    this._lastAutoFillSig = '';
    this._autoFillExhausted = false;
    this._prefetchedOnScrollUp = false;
    if (this._initialized) {
      this._pinBottomSync();
    }
  }

  /** Scroll viewport to the latest message at the bottom edge. */
  scrollToBottom(smooth = false): void {
    this.ensureDom();
    this._stuckToBottom = true;
    this._unseenCount = 0;
    this._anchor = null;
    this._updateJumpButton();
    if (smooth) {
      this._feedEl.prepareBottomPin(this._scrollerEl);
      const targetTop = Math.max(
        0,
        this._scrollerEl.scrollHeight - this._scrollerEl.clientHeight,
      );
      this._smoothScrolling = true;
      void animateScroll(this._scrollerEl, {
        top: targetTop,
        durationMs: 240,
        onCancel: () => {
          this._smoothScrolling = false;
          this._stuckToBottom = false;
          this._savedScrollTop = this._scrollerEl.scrollTop;
          this._expectedScrollTop = this._scrollerEl.scrollTop;
          this._anchor = captureFeedAnchor(this._scrollerEl, this._feedEl);
          this._updateJumpButton();
        },
        onFinish: () => {
          this._smoothScrolling = false;
          this._stuckToBottom = true;
          this._unseenCount = 0;
          this._pinBottomSync();
        },
      });
      return;
    }
    this._pinBottomSync();
  }

  /**
   * Scroll a keyed item into view inside the virtualized scroller and lock its scroll anchor.
   */
  scrollToKey(
    key: string,
    opts?: {block?: 'start' | 'center' | 'nearest'},
  ): boolean {
    this.ensureDom();
    this._smoothScrolling = false;
    cancelScroll(this._scrollerEl);
    const target = this._feedEl.prepareKeyReveal(key, this._scrollerEl, () => {
      if (!this._scrollerEl.isConnected || this._smoothScrolling) return;
      if (Math.abs(this._scrollerEl.scrollTop - this._lastScrollTop) > 4) return;
      if (!this._stuckToBottom && this._anchor) {
        this._restoreAnchorSync(this._anchor);
      }
    });
    if (!target) return false;
    this._userScrollGen++;
    this._restoringScroll = true;
    this._restoringUntil = performance.now() + 80;
    try {
      alignFeedItemInScroller(this._scrollerEl, target, opts?.block || 'start');
      const curTop = this._scrollerEl.scrollTop;
      this._savedScrollTop = curTop;
      this._lastScrollTop = curTop;
      this._expectedScrollTop = curTop;
      this._lastClientHeight = this._scrollerEl.clientHeight;
      const nearBottom = mfDistanceFromBottom(this._scrollerEl) <= MF_STICK_BOTTOM_PX;
      this._stuckToBottom = this._isStickyMode() && nearBottom;
      if (this._stuckToBottom) {
        this._unseenCount = 0;
        this._anchor = null;
      } else {
        if (!this._hasSeededKnown) {
          const curItems = this._cfg.items || [];
          if (curItems.length > 0) {
            for (const it of curItems) this._knownKeys.add(String(it.key));
            this._lastTailKey = String(curItems[curItems.length - 1].key);
            this._hasSeededKnown = true;
          }
        }
        this._anchor = captureFeedAnchor(this._scrollerEl, this._feedEl);
      }
      this._updateScrolledAttr();
      this._updateJumpButton();
    } finally {
      this._restoringScroll = false;
    }
    return true;
  }

  /** On-demand diagnostic snapshot of rendered vs `content-visibility: auto` skipped items. */
  getVirtualizationStats(): FeedVirtualizationStats {
    this.ensureDom();
    return this._feedEl.getVirtualizationStats();
  }

  /** Programmatically trigger pull-to-refresh (if enabled / `onRefresh` supplied). */
  async triggerRefresh(): Promise<void> {
    this.ensureDom();
    if (this._ptrEl.handle) {
      await this._ptrEl.triggerRefresh();
      return;
    }
    if (typeof this._cfg.onRefresh === 'function') {
      await this._cfg.onRefresh();
    }
  }

  /**
   * Programmatically trigger older-page pagination if `hasMore` and `onLoadOlder` are configured.
   * @return {!Promise<boolean>}
   */
  async loadOlder(): Promise<boolean> {
    this.ensureDom();
    if (this._loadingOlder || this._cfg.loadingOlder) return false;
    if (!this._cfg.hasMore || typeof this._cfg.onLoadOlder !== 'function') return false;

    this._loadingOlder = true;
    this._renderHistoryBar();
    const prevCount = (this._cfg.items || []).length;
    try {
      const res = await this._cfg.onLoadOlder();
      if (res === false) {
        this._autoFillExhausted = true;
        return false;
      }
      const nextCount = (this._cfg.items || []).length;
      if (nextCount <= prevCount) {
        this._autoFillExhausted = true;
        return false;
      }
      return true;
    } finally {
      this._loadingOlder = false;
      this._renderHistoryBar();
      this._scheduleAutoFillCheck();
    }
  }

  private ensureDom(): void {
    if (this._initialized) return;
    this._initialized = true;
    this.classList.add('imp-message-feed');

    this._viewportEl = document.createElement('div');
    this._viewportEl.className = 'imp-mf-viewport';

    this._ptrEl = createPullToRefresh();
    this._ptrEl.classList.add('imp-mf-ptr');

    this._scrollerEl = document.createElement('div');
    this._scrollerEl.className = 'imp-ptr-scroll imp-mf-scroller';
    this._scrollerEl.dataset.mfScroller = '1';

    this._historyBarEl = document.createElement('div');
    this._historyBarEl.className = 'imp-mf-history-wrap hidden';

    this._leadingSlotEl = document.createElement('div');
    this._leadingSlotEl.className = 'imp-mf-leading hidden';

    this._feedEl = createFeed({
      items: [],
      stickToBottom: false,
      externalScroller: true,
    });
    this._feedEl.classList.add('imp-mf-feed');

    this._trailingSlotEl = document.createElement('div');
    this._trailingSlotEl.className = 'imp-mf-trailing hidden';

    this._scrollerEl.append(
      this._historyBarEl,
      this._leadingSlotEl,
      this._feedEl,
      this._trailingSlotEl,
    );
    this._ptrEl.appendChild(this._scrollerEl);

    this._jumpBtn = document.createElement('button');
    this._jumpBtn.type = 'button';
    this._jumpBtn.className = 'imp-mf-jump-latest hidden';
    this._jumpBtn.hidden = true;
    this._jumpBtn.dataset.mfJumpLatest = '1';
    this._jumpBtn.setAttribute('aria-label', 'Jump to latest messages');

    this._viewportEl.append(this._ptrEl, this._jumpBtn);

    this._shell = createFeedComposer({
      feed: this._viewportEl,
      bodyClass: 'imp-mf-shell-body',
      composer: null,
    });
    this._shell.classList.add('imp-mf-shell');
    this.appendChild(this._shell);
  }

  private _isStickyMode(): boolean {
    return this._cfg.stickToBottom !== false;
  }

  private _pinBottomSync(prepareCv = true): void {
    if (!this._scrollerEl.isConnected) return;
    const ch = this._scrollerEl.clientHeight;
    let sh = this._scrollerEl.scrollHeight;
    const overflows = ch > 0 && sh > ch + 2;
    if (prepareCv && overflows) {
      this._feedEl.prepareBottomPin(
        this._scrollerEl,
        () => {
          if (
            this._scrollerEl.isConnected &&
            !this._smoothScrolling &&
            this._isStickyMode() &&
            this._stuckToBottom &&
            Math.abs(this._scrollerEl.scrollTop - this._lastScrollTop) <= 4
          ) {
            this._pinBottomSync(false);
          }
        },
        {clientHeight: ch, scrollHeight: sh},
      );
      sh = this._scrollerEl.scrollHeight;
    }
    this._restoringScroll = true;
    this._armRestoringWindow();
    try {
      let curTop = 0;
      if (sh > ch + 2 || ch <= 0) {
        this._scrollerEl.scrollTop = sh;
        curTop = this._scrollerEl.scrollTop;
      } else if (this._lastScrollTop !== 0) {
        this._scrollerEl.scrollTop = 0;
      }
      this._savedScrollTop = curTop;
      this._lastScrollTop = curTop;
      this._expectedScrollTop = curTop;
      this._lastClientHeight = ch;
      this._updateScrolledAttr(curTop);
      this._updateJumpButton();
    } finally {
      this._restoringScroll = false;
    }
  }

  private _armRestoringWindow(): void {
    this._restoringUntil = performance.now() + 250;
    const gen = ++this._restoringFrameGen;
    this._restoringFramePending = true;
    if (typeof requestAnimationFrame === 'function') {
      if (this._restoringFrameRaf) cancelAnimationFrame(this._restoringFrameRaf);
      this._restoringFrameRaf = requestAnimationFrame(() => {
        if (this._restoringFrameGen !== gen) return;
        this._restoringFrameRaf = requestAnimationFrame(() => {
          this._restoringFrameRaf = 0;
          if (this._restoringFrameGen === gen) {
            this._restoringFramePending = false;
          }
        });
      });
    } else {
      this._restoringFramePending = false;
    }
  }

  private _restoreAnchorSync(anchor: FeedScrollAnchor): void {
    if (!this._scrollerEl.isConnected) return;
    this._restoringScroll = true;
    this._armRestoringWindow();
    try {
      restoreFeedAnchor(this._scrollerEl, anchor, this._feedEl);
      this._savedScrollTop = this._scrollerEl.scrollTop;
      this._lastScrollTop = this._scrollerEl.scrollTop;
      this._expectedScrollTop = this._scrollerEl.scrollTop;
      this._updateScrolledAttr();
      this._updateJumpButton();
    } finally {
      this._restoringScroll = false;
    }
  }

  private _scheduleCvPinSync(): void {
    if (this._cvSyncRaf) return;
    const run = (): void => {
      this._cvSyncRaf = 0;
      if (!this._scrollerEl.isConnected || this._smoothScrolling) return;
      if (Math.abs(this._scrollerEl.scrollTop - this._lastScrollTop) > 4) return;
      if (this._isStickyMode() && this._stuckToBottom) {
        this._pinBottomSync(false);
      } else if (!this._stuckToBottom && this._anchor) {
        this._restoreAnchorSync(this._anchor);
      }
    };
    if (typeof requestAnimationFrame === 'function') {
      this._cvSyncRaf = requestAnimationFrame(run);
    } else {
      queueMicrotask(run);
    }
  }

  private _updateScrolledAttr(knownTop?: number): void {
    const top = typeof knownTop === 'number' ? knownTop : this._scrollerEl.scrollTop;
    if (top > 0) {
      if (this._viewportEl.dataset.scrolled !== '1') {
        this._viewportEl.dataset.scrolled = '1';
      }
    } else if ('scrolled' in this._viewportEl.dataset) {
      delete this._viewportEl.dataset.scrolled;
    }
  }

  private _updateJumpButton(): void {
    const threshold =
      typeof this._cfg.jumpThresholdPx === 'number'
        ? Math.max(0, this._cfg.jumpThresholdPx)
        : MF_DEFAULT_JUMP_THRESHOLD_PX;
    const shouldShow =
      !this._stuckToBottom &&
      (this._unseenCount > 0 || mfDistanceFromBottom(this._scrollerEl) > threshold);
    if (this._jumpBtn.hidden === shouldShow) {
      this._jumpBtn.classList.toggle('hidden', !shouldShow);
      this._jumpBtn.hidden = !shouldShow;
    }
    if (!shouldShow) return;

    const baseLabel = this._cfg.jumpToLatestLabel || 'Jump to latest';
    const hasUnseen = this._unseenCount > 0;
    this._jumpBtn.classList.toggle('has-unseen', hasUnseen);
    const labelText = hasUnseen
      ? `${this._unseenCount} new · ${baseLabel}`
      : baseLabel;
    this._jumpBtn.dataset.unseenCount = String(this._unseenCount);
    if (this._lastJumpLabel !== labelText) {
      this._lastJumpLabel = labelText;
      const labelEl = document.createElement('span');
      labelEl.textContent = labelText;
      this._jumpBtn.replaceChildren(createIcon('chevron-down', 13), labelEl);
    }
  }

  private _renderHistoryBar(): void {
    const loading = this._loadingOlder || Boolean(this._cfg.loadingOlder);
    const hasMore = Boolean(this._cfg.hasMore);
    const hasItems = (this._cfg.items || []).length > 0;
    const labels = this._cfg.historyLabels || {};

    if (loading) {
      const text = labels.loading || 'Loading earlier…';
      const sig = `loading:${text}`;
      if (this._historySig === sig) return;
      this._historySig = sig;
      const pill = document.createElement('span');
      pill.className = 'imp-mf-history-status is-loading';
      pill.dataset.mfHistoryStatus = 'loading';
      pill.setAttribute('role', 'status');
      pill.textContent = text;
      this._historyBarEl.replaceChildren(pill);
      this._historyBarEl.classList.remove('hidden');
      return;
    }

    if (hasMore && typeof this._cfg.onLoadOlder === 'function') {
      const text = labels.loadMore || 'Load earlier';
      const sig = `more:${text}`;
      if (this._historySig === sig) return;
      this._historySig = sig;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-mf-history-status is-interactive';
      btn.dataset.mfLoadOlder = '1';
      btn.dataset.mfHistoryStatus = 'more';
      btn.textContent = text;
      btn.onclick = (ev: MouseEvent) => {
        ev.stopPropagation();
        this._autoFillExhausted = false;
        void this.loadOlder();
      };
      this._historyBarEl.replaceChildren(btn);
      this._historyBarEl.classList.remove('hidden');
      return;
    }

    if (!hasMore && hasItems && this._cfg.showBeginningLabel) {
      const text = labels.beginning || 'Beginning of conversation';
      const sig = `beginning:${text}`;
      if (this._historySig === sig) return;
      this._historySig = sig;
      const pill = document.createElement('span');
      pill.className = 'imp-mf-history-status';
      pill.dataset.mfHistoryStatus = 'beginning';
      pill.textContent = text;
      this._historyBarEl.replaceChildren(pill);
      this._historyBarEl.classList.remove('hidden');
      return;
    }

    if (this._historySig === 'hidden') return;
    this._historySig = 'hidden';
    if (this._historyBarEl.childNodes.length > 0) this._historyBarEl.replaceChildren();
    this._historyBarEl.classList.add('hidden');
  }

  private _maybeTriggerOlderOnScroll(scrollingUp: boolean): void {
    if (!scrollingUp) return;
    if (this._loadingOlder || this._cfg.loadingOlder || !this._cfg.hasMore) return;
    if (typeof this._cfg.onLoadOlder !== 'function') return;
    const explicit = typeof this._cfg.eagerLoadThresholdPx === 'number';
    const threshold = explicit
      ? Math.max(0, this._cfg.eagerLoadThresholdPx!)
      : Math.max(MF_DEFAULT_EAGER_TOP_PX, this._scrollerEl.clientHeight * 1.5);
    if ((!explicit && !this._prefetchedOnScrollUp) || this._scrollerEl.scrollTop <= threshold) {
      this._prefetchedOnScrollUp = true;
      void this.loadOlder();
    }
  }

  private _scheduleAutoFillCheck(): void {
    if (this._cfg.autoFill === false) return;
    if (this._autoFillExhausted || this._loadingOlder || this._cfg.loadingOlder) return;
    if (!this._cfg.hasMore || typeof this._cfg.onLoadOlder !== 'function') return;
    if (!this.isConnected) return;
    const run = (): void => {
      this._autoFillRaf = 0;
      if (!this.isConnected || this._loadingOlder || this._cfg.loadingOlder) return;
      if (this._autoFillExhausted || !this._cfg.hasMore) return;
      const items = this._cfg.items || [];
      const sig = `${items.length}:${items[0]?.key || ''}`;
      if (sig === this._lastAutoFillSig) return;
      const ch = this._scrollerEl.clientHeight;
      const sh = this._scrollerEl.scrollHeight;
      if (ch > 0 && sh <= ch + MF_AUTO_FILL_SLOP_PX) {
        this._lastAutoFillSig = sig;
        void this.loadOlder();
      }
    };
    if (typeof requestAnimationFrame === 'function') {
      if (this._autoFillRaf) cancelAnimationFrame(this._autoFillRaf);
      this._autoFillRaf = requestAnimationFrame(run);
    } else {
      queueMicrotask(run);
    }
  }

  private _syncPullToRefresh(): void {
    const cfg = this._cfg;
    const enabled =
      cfg.pullToRefresh !== false &&
      (typeof cfg.onRefresh === 'function' ||
        (Boolean(cfg.pullToRefresh) && typeof cfg.pullToRefresh === 'object'));

    if (!enabled) {
      if (this._ptrSig !== 'off') {
        this._ptrSig = 'off';
        this._ptrEl.handle?.destroy();
      }
      return;
    }

    const extra =
      cfg.pullToRefresh && typeof cfg.pullToRefresh === 'object'
        ? cfg.pullToRefresh
        : {};
    const ptrKey = cfg.refreshKey || extra.key || '';
    const nextSig = JSON.stringify({
      key: ptrKey,
      mouseDrag: Boolean(extra.mouseDrag),
      showStatus: extra.showStatus ?? false,
      labels: extra.labels || null,
    });
    if (nextSig === this._ptrSig && this._ptrEl.handle) return;
    this._ptrSig = nextSig;

    this._ptrEl.config = {
      ...extra,
      key: ptrKey || undefined,
      scroller: this._scrollerEl,
      showStatus: extra.showStatus ?? false,
      onPullStart: () => {
        this._maybeTriggerOlderOnScroll(true);
        extra.onPullStart?.();
      },
      onWheelUp: () => {
        this._maybeTriggerOlderOnScroll(true);
        extra.onWheelUp?.();
      },
      onRefresh: async () => {
        if (typeof this._cfg.onRefresh === 'function') {
          await this._cfg.onRefresh();
        }
      },
    };
  }

  private _syncShellSlots(): void {
    const c = this._cfg;
    const placement = c.composerPlacement === 'top' ? 'top' : 'bottom';
    const nextHostCls = [
      'imp-message-feed',
      placement === 'top' ? 'is-composer-top' : '',
      c.className || '',
    ]
      .filter(Boolean)
      .join(' ');
    if (this.className !== nextHostCls) this.className = nextHostCls;
    if (this.dataset.composerPlacement !== placement) this.dataset.composerPlacement = placement;
    const isTop = placement === 'top';
    if (this._shell.classList.contains('is-composer-top') !== isTop) {
      this._shell.classList.toggle('is-composer-top', isTop);
    }
    if (this._shell.dataset.composerPlacement !== placement) {
      this._shell.dataset.composerPlacement = placement;
    }

    const orderedShell =
      placement === 'top'
        ? [this._shell.headerSlot, this._shell.dockEl, this._shell.bannerSlot, this._shell.bodyEl]
        : [this._shell.headerSlot, this._shell.bodyEl, this._shell.bannerSlot, this._shell.dockEl];
    syncOrderedChildren(this._shell, orderedShell);

    // Pinned header slot (only replace DOM when node reference changes).
    const nextHeader = c.header ?? null;
    if (nextHeader !== this._headerRef) {
      this._headerRef = nextHeader;
      this._shell.headerSlot.replaceChildren();
      if (nextHeader) {
        this._shell.headerSlot.appendChild(nextHeader);
        this._shell.headerSlot.classList.remove('hidden');
      } else {
        this._shell.headerSlot.classList.add('hidden');
      }
    }

    // Optional leading scroll slot (inside scroller, above `<imp-feed>`).
    const nextLeading = c.leading ?? null;
    if (nextLeading !== this._leadingRef) {
      this._leadingRef = nextLeading;
      this._leadingSlotEl.replaceChildren();
      if (nextLeading) {
        this._leadingSlotEl.appendChild(nextLeading);
        this._leadingSlotEl.classList.remove('hidden');
      } else {
        this._leadingSlotEl.classList.add('hidden');
      }
    }

    // Optional trailing scroll slot (inside scroller, below `<imp-feed>`).
    const nextTrailing = c.trailing ?? null;
    if (nextTrailing !== this._trailingRef) {
      this._trailingRef = nextTrailing;
      this._trailingSlotEl.replaceChildren();
      if (nextTrailing) {
        this._trailingSlotEl.appendChild(nextTrailing);
        this._trailingSlotEl.classList.remove('hidden');
      } else {
        this._trailingSlotEl.classList.add('hidden');
      }
    }

    // Optional banner slot adjacent to dock.
    const nextBanner = c.banner ?? null;
    if (nextBanner !== this._bannerRef) {
      this._bannerRef = nextBanner;
      this._shell.bannerSlot.replaceChildren();
      if (nextBanner) {
        this._shell.bannerSlot.appendChild(nextBanner);
        this._shell.bannerSlot.classList.remove('hidden');
      } else {
        this._shell.bannerSlot.classList.add('hidden');
      }
    }

    // Composer dock classes & attributes (remove stale keys when dockAttrs changes).
    const nextDockCls = c.dockClass
      ? `imp-feed-composer-dock ${c.dockClass}`
      : 'imp-feed-composer-dock';
    const isComposerHidden = c.composer === null || c.composer === undefined;
    const fullDockCls = isComposerHidden ? `${nextDockCls} hidden` : nextDockCls;
    if (this._shell.dockEl.className !== fullDockCls) {
      this._shell.dockEl.className = fullDockCls;
    }
    const nextDockAttrs = c.dockAttrs || {};
    for (const prevKey of this._appliedDockAttrs) {
      if (!(prevKey in nextDockAttrs)) {
        this._shell.dockEl.removeAttribute(prevKey);
      }
    }
    this._appliedDockAttrs.clear();
    for (const [k, v] of Object.entries(nextDockAttrs)) {
      if (this._shell.dockEl.getAttribute(k) !== v) {
        this._shell.dockEl.setAttribute(k, v);
      }
      this._appliedDockAttrs.add(k);
    }

    // Composer slot (preserves active focus/draft on config updates).
    if (c.composer === null || c.composer === undefined) {
      this._composerNodeRef = null;
      this._composerCfgRef = null;
      if (this._shell.dockEl.childNodes.length > 0) this._shell.dockEl.replaceChildren();
    } else if (c.composer instanceof HTMLElement) {
      this._composerCfgRef = null;
      if (this._composerNodeRef !== c.composer) {
        this._composerNodeRef = c.composer;
        this._shell.dockEl.replaceChildren(c.composer);
      }
    } else {
      this._composerNodeRef = null;
      if (this._composerCfgRef !== c.composer) {
        this._composerCfgRef = c.composer;
        this._shell.setComposerConfig(c.composer);
      }
    }
  }

  private _bindImageLoadPinning(): void {
    this._scrollerEl.querySelectorAll<HTMLImageElement>('img').forEach((img) => {
      if (img.dataset.mfImgBound === '1' || img.complete) return;
      img.dataset.mfImgBound = '1';
      img.addEventListener(
        'load',
        () => {
          if (this._isStickyMode() && this._stuckToBottom) {
            this._pinBottomSync();
          }
        },
        {once: true},
      );
    });
  }

  private _runApplyPos(prepareCv: boolean, preAnchor: FeedScrollAnchor | null): boolean {
    if (!this._scrollerEl.isConnected) return false;
    const stickyEnabled = this._isStickyMode();
    let needsMicrotaskFollowup = true;
    let pinnedCh = 0;
    let pinnedSh = 0;
    if (stickyEnabled && this._stuckToBottom) {
      pinnedCh = this._scrollerEl.clientHeight;
      pinnedSh = this._scrollerEl.scrollHeight;
      const overflows = pinnedCh > 0 && pinnedSh > pinnedCh + 2;
      if (prepareCv && overflows) {
        const revealed = this._feedEl.prepareBottomPin(
          this._scrollerEl,
          () => {
            if (
              this._scrollerEl.isConnected &&
              !this._smoothScrolling &&
              this._isStickyMode() &&
              this._stuckToBottom &&
              Math.abs(this._scrollerEl.scrollTop - this._lastScrollTop) <= 4
            ) {
              this._pinBottomSync(false);
            }
          },
          {clientHeight: pinnedCh, scrollHeight: pinnedSh},
        );
        if (revealed) pinnedSh = this._scrollerEl.scrollHeight;
      }
      needsMicrotaskFollowup = pinnedCh <= 0 || pinnedSh > pinnedCh + 2;
    }
    this._restoringScroll = true;
    this._armRestoringWindow();
    try {
      let curTop = 0;
      if (stickyEnabled && this._stuckToBottom) {
        this._needsReconnectRestore = false;
        this._reconnectSettling = false;
        if (pinnedSh > pinnedCh + 2 || pinnedCh <= 0) {
          this._scrollerEl.scrollTop = pinnedSh;
          curTop = pinnedCh > 0 ? Math.max(0, pinnedSh - pinnedCh) : this._scrollerEl.scrollTop;
        } else if (this._lastScrollTop !== 0) {
          this._scrollerEl.scrollTop = 0;
        }
        this._savedScrollTop = curTop;
        this._lastScrollTop = curTop;
      } else if (preAnchor) {
        const hasLayout = this._scrollerEl.clientHeight > 0;
        if (this._needsReconnectRestore && hasLayout) {
          this._needsReconnectRestore = false;
          if (typeof this._savedScrollTop === 'number' && this._savedScrollTop > 0) {
            this._scrollerEl.scrollTop = this._savedScrollTop;
          }
          const savedAnchor = preAnchor;
          const willSettleAsync =
            this._feedEl.isVirtualized &&
            this._feedEl.isConnected &&
            this._feedEl.getItemElement(preAnchor.key) !== null;
          this._reconnectSettling = willSettleAsync;
          this._feedEl.prepareKeyReveal(preAnchor.key, this._scrollerEl, () => {
            const wasSettling = this._reconnectSettling;
            this._reconnectSettling = false;
            if (!this._scrollerEl.isConnected || this._smoothScrolling) return;
            if (!wasSettling && Math.abs(this._scrollerEl.scrollTop - this._lastScrollTop) > 4) {
              return;
            }
            if (!this._stuckToBottom && (wasSettling ? savedAnchor : this._anchor)) {
              const targetAnchor = wasSettling ? savedAnchor : this._anchor!;
              this._anchor = targetAnchor;
              this._restoreAnchorSync(targetAnchor);
            }
          });
        }
        if (!this._needsReconnectRestore) {
          restoreFeedAnchor(this._scrollerEl, preAnchor, this._feedEl);
          curTop = this._scrollerEl.scrollTop;
          this._savedScrollTop = curTop;
          this._lastScrollTop = curTop;
        } else {
          curTop = this._savedScrollTop ?? this._lastScrollTop;
        }
      } else if (typeof this._savedScrollTop === 'number') {
        if (!this._needsReconnectRestore || this._scrollerEl.clientHeight > 0) {
          this._needsReconnectRestore = false;
          this._scrollerEl.scrollTop = this._savedScrollTop;
          curTop = this._scrollerEl.scrollTop;
          this._lastScrollTop = curTop;
        } else {
          curTop = this._savedScrollTop;
        }
      } else {
        curTop = this._scrollerEl.scrollTop;
      }
      this._expectedScrollTop = curTop;
      this._updateScrolledAttr(curTop);
      this._updateJumpButton();
    } finally {
      this._restoringScroll = false;
    }
    return needsMicrotaskFollowup;
  }

  private _schedulePosSync(preAnchor: FeedScrollAnchor | null, runSync: boolean): void {
    const posGen = ++this._applyPosGen;
    if (this._applyPosRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._applyPosRaf);
      this._applyPosRaf = 0;
    }
    if (!this._scrollerEl.isConnected) {
      return;
    }
    const scrollGen = this._userScrollGen;
    if (runSync) {
      const needsFollowup = this._runApplyPos(true, preAnchor);
      if (needsFollowup) {
        if (typeof requestAnimationFrame === 'function') {
          this._applyPosRaf = requestAnimationFrame(() => {
            this._applyPosRaf = 0;
            if (this._applyPosGen === posGen && this._userScrollGen === scrollGen) {
              this._runApplyPos(true, preAnchor);
            }
          });
        } else {
          queueMicrotask(() => {
            if (this._applyPosGen === posGen && this._userScrollGen === scrollGen) {
              this._runApplyPos(false, preAnchor);
            }
          });
        }
      }
      this._bindImageLoadPinning();
      this._scheduleAutoFillCheck();
      return;
    }
    if (typeof requestAnimationFrame === 'function') {
      this._applyPosRaf = requestAnimationFrame(() => {
        this._applyPosRaf = 0;
        if (this._applyPosGen === posGen && this._scrollerEl.isConnected) {
          if (this._userScrollGen === scrollGen) {
            this._runApplyPos(true, preAnchor);
          }
          this._bindImageLoadPinning();
          this._scheduleAutoFillCheck();
        }
      });
    } else {
      queueMicrotask(() => {
        if (this._applyPosGen === posGen && this._scrollerEl.isConnected) {
          if (this._userScrollGen === scrollGen) {
            this._runApplyPos(false, preAnchor);
          }
          this._bindImageLoadPinning();
          this._scheduleAutoFillCheck();
        }
      });
    }
  }

  private applyConfig(): void {
    this.ensureDom();
    this._syncShellSlots();
    this._syncPullToRefresh();

    const c = this._cfg;
    const items = c.items || [];
    const stickyEnabled = this._isStickyMode();
    if (!stickyEnabled) {
      this._stuckToBottom = false;
    }

    // Capture visual scroll anchor BEFORE updating `<imp-feed>` children.
    // On reconnect after detach (where the browser reset `scrollTop` to 0), preserve the
    // pre-detach `_anchor` + `_savedScrollTop` instead of clobbering them with row 0.
    let preAnchor: FeedScrollAnchor | null = null;
    if (!this._stuckToBottom && this._scrollerEl.isConnected) {
      if (this._needsReconnectRestore) {
        preAnchor = this._anchor;
      } else {
        preAnchor = captureFeedAnchor(this._scrollerEl, this._feedEl) || this._anchor;
        if (preAnchor) {
          this._anchor = preAnchor;
          this._savedScrollTop = this._scrollerEl.scrollTop;
        }
      }
    }

    // Track unseen tail arrivals vs older prepended items.
    const nextKeys = items.map((it) => String(it.key));
    if (!this._hasSeededKnown) {
      if (nextKeys.length > 0) {
        for (const k of nextKeys) this._knownKeys.add(k);
        this._lastTailKey = nextKeys[nextKeys.length - 1];
        this._hasSeededKnown = true;
      }
    } else if (this._stuckToBottom) {
      for (const k of nextKeys) this._knownKeys.add(k);
      if (nextKeys.length > 0) this._lastTailKey = nextKeys[nextKeys.length - 1];
      this._unseenCount = 0;
    } else {
      const prevTailIdx = this._lastTailKey ? nextKeys.lastIndexOf(this._lastTailKey) : -1;
      const tailStart = prevTailIdx >= 0 ? prevTailIdx + 1 : 0;
      for (let i = 0; i < nextKeys.length; i++) {
        const k = nextKeys[i];
        if (!this._knownKeys.has(k)) {
          this._knownKeys.add(k);
          if (!this._loadingOlder && !c.loadingOlder && i >= tailStart) {
            this._unseenCount++;
          }
        }
      }
      if (nextKeys.length > 0) this._lastTailKey = nextKeys[nextKeys.length - 1];
    }

    if (nextKeys.length > 0) {
      this._autoFillExhausted = false;
    }

    this._renderHistoryBar();

    const feedCfg: FeedConfig = {
      items,
      empty: c.empty,
      loading: c.loading,
      loadingText: c.loadingText,
      className: ['imp-mf-feed', c.feedClass || ''].filter(Boolean).join(' '),
      ariaLabel: c.ariaLabel,
      stickToBottom: false,
      externalScroller: true,
      unreadDividerBeforeKey: c.unreadDividerBeforeKey,
      unreadDividerLabel: c.unreadDividerLabel,
      virtualize: c.virtualize,
      door: c.door,
      animateNew: c.animateNew,
    };
    this._feedEl.config = feedCfg;

    const deferToRaf =
      typeof requestAnimationFrame === 'function' &&
      ((stickyEnabled && this._stuckToBottom) || this._needsReconnectRestore);
    this._schedulePosSync(preAnchor, !deferToRaf);
  }

  private _bindListeners(): void {
    this._ac?.abort();
    this._ro?.disconnect();
    this._ac = new AbortController();
    const sig = this._ac.signal;

    const snapshotEditor = (preserveExisting: boolean): void => {
      if (mfIsEditorEl(document.activeElement)) {
        this._restoreEditorOnJump = document.activeElement;
      } else if (!preserveExisting) {
        this._restoreEditorOnJump = null;
      }
    };

    this._jumpBtn.addEventListener(
      'touchstart',
      () => snapshotEditor(false),
      {passive: true, signal: sig},
    );
    this._jumpBtn.addEventListener(
      'pointerdown',
      (ev: PointerEvent) => {
        snapshotEditor(ev.pointerType === 'touch');
        ev.preventDefault();
      },
      {signal: sig},
    );
    this._jumpBtn.addEventListener(
      'mousedown',
      (ev: MouseEvent) => {
        snapshotEditor(true);
        ev.preventDefault();
      },
      {signal: sig},
    );
    this._jumpBtn.addEventListener(
      'touchcancel',
      () => {
        this._restoreEditorOnJump = null;
      },
      {passive: true, signal: sig},
    );
    this._jumpBtn.addEventListener(
      'pointercancel',
      () => {
        this._restoreEditorOnJump = null;
      },
      {signal: sig},
    );
    this._jumpBtn.addEventListener(
      'click',
      (ev: MouseEvent) => {
        ev.stopPropagation();
        const editor = this._restoreEditorOnJump;
        this._restoreEditorOnJump = null;
        if (editor && editor.isConnected && document.activeElement !== editor) {
          editor.focus({preventScroll: true});
        }
        this.scrollToBottom(true);
      },
      {signal: sig},
    );

    const cancelReconnectSettle = (): void => {
      this._reconnectSettling = false;
    };
    this._scrollerEl.addEventListener('wheel', cancelReconnectSettle, {passive: true, signal: sig});
    this._scrollerEl.addEventListener('touchstart', cancelReconnectSettle, {
      passive: true,
      signal: sig,
    });
    this._scrollerEl.addEventListener('pointerdown', cancelReconnectSettle, {
      passive: true,
      signal: sig,
    });
    this._scrollerEl.addEventListener('keydown', cancelReconnectSettle, {signal: sig});

    this._scrollerEl.addEventListener(
      'scroll',
      (ev: Event) => {
        if (!this._scrollerEl.isConnected || this._restoringScroll) return;
        if (this._smoothScrolling) {
          const t = this._scrollerEl.scrollTop;
          if (
            t > this._lastScrollTop + 0.5 ||
            (ev.isTrusted && Math.abs(t - this._lastScrollTop) <= 0.5)
          ) {
            this._lastScrollTop = t;
            this._updateScrolledAttr();
            return;
          }
          this._smoothScrolling = false;
          cancelScroll(this._scrollerEl);
        }
        const curTop = this._scrollerEl.scrollTop;
        const inRestoringWindow =
          this._restoringFramePending || performance.now() < this._restoringUntil;
        if (
          this._restoringScroll ||
          this._needsReconnectRestore ||
          (ev.isTrusted && this._reconnectSettling) ||
          (inRestoringWindow &&
            this._expectedScrollTop >= 0 &&
            Math.abs(curTop - this._expectedScrollTop) <= 4)
        ) {
          this._updateScrolledAttr(curTop);
          return;
        }
        this._reconnectSettling = false;
        const curClientH = this._scrollerEl.clientHeight;
        if (curClientH < this._lastClientHeight - 1) {
          this._lastClientHeight = curClientH;
          if (
            this._isStickyMode() &&
            this._stuckToBottom &&
            Math.abs(curTop - this._lastScrollTop) <= 4
          ) {
            this._pinBottomSync();
            return;
          }
        } else {
          this._lastClientHeight = curClientH;
        }
        this._userScrollGen++;
        const scrollingUp = curTop < this._lastScrollTop - 0.5;
        this._lastScrollTop = curTop;

        const dist = mfDistanceFromBottom(this._scrollerEl);
        const nearBottom = dist <= MF_STICK_BOTTOM_PX;
        this._stuckToBottom = this._isStickyMode() && nearBottom;
        if (this._stuckToBottom) {
          this._unseenCount = 0;
          this._anchor = null;
        } else {
          if (!this._hasSeededKnown) {
            const curItems = this._cfg.items || [];
            if (curItems.length > 0) {
              for (const it of curItems) this._knownKeys.add(String(it.key));
              this._lastTailKey = String(curItems[curItems.length - 1].key);
              this._hasSeededKnown = true;
            }
          }
          this._anchor = captureFeedAnchor(this._scrollerEl, this._feedEl);
        }
        this._savedScrollTop = curTop;
        this._updateScrolledAttr();
        this._updateJumpButton();
        if (!this._stuckToBottom) {
          this._maybeTriggerOlderOnScroll(scrollingUp);
        }
      },
      {passive: true, signal: sig},
    );

    this._scrollerEl.addEventListener(
      'contentvisibilityautostatechange',
      () => {
        if (
          !this._scrollerEl.isConnected ||
          this._restoringScroll ||
          this._smoothScrolling ||
          !this._feedEl.isVirtualized
        ) {
          return;
        }
        this._scheduleCvPinSync();
      },
      {capture: true, passive: true, signal: sig},
    );

    if (typeof ResizeObserver === 'function') {
      this._ro = new ResizeObserver(() => {
        if (!this._scrollerEl.isConnected) return;
        const curH = this._scrollerEl.clientHeight;
        const changed = Math.abs(curH - this._lastClientHeight) >= 1;
        this._lastClientHeight = curH;
        if (changed && this._isStickyMode() && this._stuckToBottom) {
          this._pinBottomSync();
        }
        if (changed) {
          this._scheduleAutoFillCheck();
        }
      });
      this._ro.observe(this._scrollerEl);
    }

    const onViewportResize = (): void => {
      if (!this._scrollerEl.isConnected || !this._isStickyMode() || !this._stuckToBottom) {
        return;
      }
      this._pinBottomSync();
      queueMicrotask(() => {
        if (this._isStickyMode() && this._stuckToBottom) this._pinBottomSync();
      });
    };
    window.addEventListener('resize', onViewportResize, {signal: sig});
    if (typeof window !== 'undefined' && window.visualViewport) {
      window.visualViewport.addEventListener('resize', onViewportResize, {signal: sig});
    }

    this.addEventListener(
      'focusin',
      (ev: FocusEvent) => {
        if (!mfIsEditorEl(ev.target) || !this._isStickyMode()) return;
        if (!this._stuckToBottom && mfDistanceFromBottom(this._scrollerEl) > MF_STICK_BOTTOM_PX) {
          return;
        }
        this._stuckToBottom = true;
        this._pinBottomSync();
        window.setTimeout(() => {
          if (this._stuckToBottom) this._pinBottomSync();
        }, 120);
        window.setTimeout(() => {
          if (this._stuckToBottom) this._pinBottomSync();
        }, 280);
      },
      {signal: sig},
    );
  }
}

/**
 * Create a Store-free `<imp-message-feed>` composite element combining
 * `<imp-pull-to-refresh>`, anchored bidirectional scroll & pagination,
 * `<imp-feed>`, and `<imp-feed-composer>`. Omit `cfg` to mount first and
 * apply the initial configuration in a single connected pass.
 * @param {!MessageFeedConfig=} cfg
 * @return {!ImpMessageFeed}
 */
export function createMessageFeed(cfg?: MessageFeedConfig): ImpMessageFeed {
  const el = document.createElement('imp-message-feed') as ImpMessageFeed;
  if (cfg) el.config = cfg;
  return el;
}
