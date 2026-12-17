import {
  animateConstructionStage,
  type ConstructionDoorKind,
  shouldAnimateConstruction,
} from './construction';
import {createIcon} from './icon';
import {syncOrderedChildren} from './list';
import {createStateCard} from './state';

/** Interactive or informational chip displayed inside a feed item header. */
export interface FeedChip {
  label: string;
  title?: string;
  ariaLabel?: string;
  tone?: 'neutral' | 'accent' | 'ok' | 'warn' | 'bad';
  className?: string;
  onClick?: (ev: MouseEvent) => void;
}

/** Hover/focus action button displayed on a feed item card. */
export interface FeedAction {
  id?: string;
  label: string;
  icon?: IconName;
  title?: string;
  ariaLabel?: string;
  tone?: 'neutral' | 'accent' | 'danger';
  className?: string;
  onClick: (ev: MouseEvent) => void;
}

/** Configuration for a single message or activity item rendered in `<imp-feed>`. */
export interface FeedItemConfig {
  key: string;
  author: string;
  avatarText?: string;
  avatarKind?: 'human' | 'agent';
  role?: string;
  timestampText?: string;
  timestampTitle?: string;
  headerTitle?: string;
  onAuthorClick?: (ev: MouseEvent) => void;
  chips?: readonly FeedChip[];
  title?: string;
  body?: Node | string | null;
  bodyClassName?: string;
  attachments?: Node | null;
  actions?: readonly FeedAction[];
  replyCount?: number;
  unreadReplyCount?: number;
  replyLabel?: string;
  replyMeta?: string;
  replyPreview?: Node | string | null;
  onReplyClick?: (ev: MouseEvent) => void;
  footer?: Node | null;
  trailing?: Node | null;
  grouped?: boolean;
  hasNextGrouped?: boolean;
  selected?: boolean;
  unread?: boolean;
  unreadTitle?: string;
  mentioned?: boolean;
  optimistic?: boolean;
  dividerBefore?: string | null;
  className?: string;
  dataset?: Record<string, string>;
  signature?: string;
  onClick?: (ev: MouseEvent) => void;
}

/** Configuration for `<imp-feed>`. */
export interface FeedConfig {
  items: readonly FeedItemConfig[];
  empty?: StateCardConfig | string | null;
  loading?: boolean;
  loadingText?: string;
  className?: string;
  ariaLabel?: string;
  stickToBottom?: boolean;
  /**
   * True when scrolling and anchor preservation are owned by an ancestor container (such as
   * `<imp-message-feed>`), skipping self-scroller layout probes on `<imp-feed>`.
   */
  externalScroller?: boolean;
  unreadDividerBeforeKey?: string | null;
  unreadDividerLabel?: string;
  /**
   * Enable CSS `content-visibility: auto` + `contain-intrinsic-size` offscreen skipping
   * with bottom-pin and mid-feed scroll-anchor preservation (default `true`).
   */
  virtualize?: boolean;
  door?: ConstructionDoorKind;
  animateNew?: boolean;
}

/** Viewport-relative scroll anchor for preserving reading position across DOM & CV shifts. */
export interface FeedScrollAnchor {
  readonly key: string;
  readonly offsetFromTop: number;
  readonly prevTop: number;
  readonly prevHeight: number;
}

/** On-demand diagnostic snapshot of `<imp-feed>` `content-visibility: auto` skipping. */
export interface FeedVirtualizationStats {
  readonly virtualized: boolean;
  readonly total: number;
  readonly rendered: number;
  readonly skipped: number;
}

const FEED_STICK_BOTTOM_PX = 36;

function isFeedRowCvSkipped(row: HTMLElement): boolean {
  const probe = row.firstElementChild;
  if (!probe || typeof probe.checkVisibility !== 'function') return false;
  return !probe.checkVisibility({contentVisibilityAuto: true});
}

/**
 * Estimate the browser's `content-visibility: auto` proximity skirt in pixels.
 * @param {!HTMLElement} scroller
 * @param {number=} knownClientHeight
 * @return {number}
 */
function feedCvReachPx(scroller: HTMLElement, knownClientHeight?: number): number {
  const vh =
    typeof window !== 'undefined' && typeof window.innerHeight === 'number'
      ? window.innerHeight
      : 0;
  const ch =
    typeof knownClientHeight === 'number' ? knownClientHeight : scroller.clientHeight;
  return Math.ceil(1.5 * Math.max(vh, ch));
}

function escapeFeedKeyAttr(value: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
    return CSS.escape(value);
  }
  return value.replace(/["\\]/g, '\\$&');
}

/**
 * Locate the topmost visible keyed feed item inside `scroller` in O(log N) layout reads.
 */
export function captureFeedAnchor(
  scroller: HTMLElement,
  feed?: ImpFeed | null,
): FeedScrollAnchor | null {
  const items: readonly HTMLElement[] = feed
    ? feed.itemElements
    : Array.from(
        scroller.querySelectorAll<HTMLElement>('article.imp-feed-item[data-feed-key]'),
      );
  if (!items.length) return null;
  const sRect = scroller.getBoundingClientRect();
  const topEdge = sRect.top + 1;

  // Binary-search monotonically ordered feed rows for first `rect.bottom > topEdge`.
  let lo = 0;
  let hi = items.length - 1;
  let foundIdx = -1;
  let foundTop = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const r = items[mid].getBoundingClientRect();
    if (r.bottom > topEdge) {
      foundIdx = mid;
      foundTop = r.top;
      hi = mid - 1;
    } else {
      lo = mid + 1;
    }
  }
  if (foundIdx < 0) return null;
  const key = items[foundIdx].dataset.feedKey;
  if (!key) return null;
  return {
    key,
    offsetFromTop: foundTop - sRect.top,
    prevTop: scroller.scrollTop,
    prevHeight: scroller.scrollHeight,
  };
}

/**
 * Restore `scroller.scrollTop` so the anchored item stays at its exact prior viewport offset.
 */
export function restoreFeedAnchor(
  scroller: HTMLElement,
  anchor: FeedScrollAnchor,
  feed?: ImpFeed | null,
): void {
  const target =
    (feed ? feed.getItemElement(anchor.key) : null) ||
    scroller.querySelector<HTMLElement>(
      `article.imp-feed-item[data-feed-key="${escapeFeedKeyAttr(anchor.key)}"]`,
    );
  if (target && scroller.contains(target)) {
    const sRect = scroller.getBoundingClientRect();
    const r = target.getBoundingClientRect();
    const delta = r.top - sRect.top - anchor.offsetFromTop;
    if (Math.abs(delta) > 0.5) {
      scroller.scrollTop = Math.max(0, scroller.scrollTop + delta);
    }
    return;
  }
  const heightDelta = scroller.scrollHeight - anchor.prevHeight;
  scroller.scrollTop = Math.max(0, anchor.prevTop + heightDelta);
}

/**
 * Align `target` within `scroller` without triggering ancestor page scroll.
 */
export function alignFeedItemInScroller(
  scroller: HTMLElement,
  target: HTMLElement,
  block: 'start' | 'center' | 'nearest' = 'start',
): void {
  const sRect = scroller.getBoundingClientRect();
  const r = target.getBoundingClientRect();
  const relTop = r.top - sRect.top;
  const relBottom = r.bottom - sRect.top;
  const ch = scroller.clientHeight;
  if (block === 'center') {
    const delta = relTop - Math.max(0, (ch - r.height) / 2);
    scroller.scrollTop = Math.max(0, scroller.scrollTop + delta);
    return;
  }
  if (block === 'nearest') {
    if (relTop < 0) {
      scroller.scrollTop = Math.max(0, scroller.scrollTop + relTop);
    } else if (relBottom > ch) {
      scroller.scrollTop = Math.max(0, scroller.scrollTop + (relBottom - ch));
    }
    return;
  }
  scroller.scrollTop = Math.max(0, scroller.scrollTop + relTop);
}

/**
 * Derive crisp 1-2 character avatar initials from an author name.
 * @param {string} name Display name or handle.
 * @return {string} Uppercase 1-2 character avatar initials.
 */
export function feedAuthorInitials(name: string): string {
  const clean = String(name || '')
    .trim()
    .replace(/^@/, '');
  if (!clean) return '?';
  const parts = clean.split(/[\s._-]+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0] || ''}${parts[1][0] || ''}`.toUpperCase();
  }
  const m = clean.match(/^([a-zA-Z]+)(\d+)$/);
  if (m) return `${m[1][0] || ''}${m[2][0] || ''}`.toUpperCase();
  return clean.slice(0, 2).toUpperCase();
}

/**
 * Build a chip pill or interactive button for a feed item header.
 * @param {!FeedChip} chip Chip descriptor.
 * @return {!HTMLElement} Rendered chip element.
 */
function buildFeedChip(chip: FeedChip): HTMLElement {
  const toneCls = chip.tone ? ` is-${chip.tone}` : '';
  const cls = ['imp-feed-chip', toneCls.trim(), chip.className || '']
    .filter(Boolean)
    .join(' ');
  if (typeof chip.onClick === 'function') {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = `${cls} is-interactive`;
    btn.textContent = chip.label;
    if (chip.title) btn.title = chip.title;
    if (chip.ariaLabel) btn.setAttribute('aria-label', chip.ariaLabel);
    btn.onclick = (ev) => {
      ev.stopPropagation();
      chip.onClick?.(ev);
    };
    return btn;
  }
  const span = document.createElement('span');
  span.className = cls;
  span.textContent = chip.label;
  if (chip.title) span.title = chip.title;
  if (chip.ariaLabel) span.setAttribute('aria-label', chip.ariaLabel);
  return span;
}

/**
 * Build the hover/focus action toolbar for a feed item.
 * @param {!Array<!FeedAction>} actions
 * @return {?HTMLElement}
 */
function buildFeedActionBar(actions: readonly FeedAction[]): HTMLElement | null {
  if (!actions.length) return null;
  const bar = document.createElement('div');
  bar.className = 'imp-feed-actions';
  bar.setAttribute('role', 'toolbar');
  bar.setAttribute('aria-label', 'Message actions');
  for (const act of actions) {
    if (!act || (!act.label && !act.icon)) continue;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = [
      'imp-feed-action-btn',
      act.tone ? `is-${act.tone}` : '',
      act.className || '',
    ]
      .filter(Boolean)
      .join(' ');
    if (act.id) btn.dataset.feedAction = act.id;
    btn.title = act.title || act.label;
    btn.setAttribute('aria-label', act.ariaLabel || act.label);
    if (act.icon) btn.appendChild(createIcon(act.icon, 13));
    if (act.label) {
      const span = document.createElement('span');
      span.textContent = act.label;
      btn.appendChild(span);
    }
    btn.onclick = (ev) => {
      ev.stopPropagation();
      act.onClick(ev);
    };
    bar.appendChild(btn);
  }
  return bar.childElementCount > 0 ? bar : null;
}

/**
 * Build the reply-count footer button for a feed item.
 * @param {!FeedItemConfig} item
 * @return {?HTMLButtonElement}
 */
function buildFeedReplyButton(item: FeedItemConfig): HTMLButtonElement | null {
  const count = typeof item.replyCount === 'number' ? Math.max(0, item.replyCount) : 0;
  const unreadReplies =
    typeof item.unreadReplyCount === 'number' ? Math.max(0, item.unreadReplyCount) : 0;
  const hasExplicitLabel = Boolean(item.replyLabel);
  if (count <= 0 && !hasExplicitLabel) {
    return null;
  }
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = [
    'imp-feed-reply-btn',
    unreadReplies > 0 ? 'has-unread' : '',
    count === 0 ? 'is-empty' : '',
  ]
    .filter(Boolean)
    .join(' ');
  btn.dataset.feedReplyBtn = '1';
  if (unreadReplies > 0) btn.dataset.unreadReplies = String(unreadReplies);

  const countSpan = document.createElement('span');
  countSpan.className = 'imp-feed-reply-count';
  countSpan.textContent =
    item.replyLabel || `${count} repl${count === 1 ? 'y' : 'ies'}`;
  btn.appendChild(countSpan);

  const metaParts: string[] = [];
  if (unreadReplies > 0) metaParts.push(`${unreadReplies} new`);
  if (item.replyMeta) metaParts.push(item.replyMeta);
  if (metaParts.length) {
    const metaSpan = document.createElement('span');
    metaSpan.className = 'imp-feed-reply-meta';
    metaSpan.textContent = `· ${metaParts.join(' · ')}`;
    btn.appendChild(metaSpan);
  }

  btn.onclick = (ev) => {
    ev.stopPropagation();
    item.onReplyClick?.(ev);
  };
  return btn;
}

/**
 * Build an unread separator divider rendered before a target feed item.
 * @param {string} forKey
 * @param {string} label
 * @return {!HTMLElement}
 */
function buildFeedDivider(forKey: string, label: string): HTMLElement {
  const div = document.createElement('div');
  div.className = 'imp-feed-divider';
  div.setAttribute('role', 'separator');
  div.dataset.feedDividerFor = forKey;
  const span = document.createElement('span');
  span.className = 'imp-feed-divider-label';
  span.textContent = label;
  div.appendChild(span);
  return div;
}

/**
 * Populate or update a keyed `<article class="imp-feed-item">` DOM element.
 * @param {!HTMLElement} el Feed item element.
 * @param {!FeedItemConfig} item Feed item configuration.
 * @return {boolean} Whether the item DOM mutated.
 */
function populateFeedItem(el: HTMLElement, item: FeedItemConfig): boolean {
  const nextCls = [
    'imp-feed-item',
    item.grouped ? 'is-grouped' : '',
    item.hasNextGrouped ? 'has-next-grouped' : '',
    item.selected ? 'is-selected' : '',
    item.unread ? 'is-unread' : '',
    item.mentioned ? 'is-mentioned' : '',
    item.optimistic ? 'is-optimistic' : '',
    item.onClick ? 'is-interactive' : '',
    item.className || '',
  ]
    .filter(Boolean)
    .join(' ');
  if (el.className !== nextCls) el.className = nextCls;
  if (el.getAttribute('role') !== 'article') el.setAttribute('role', 'article');
  if (el.dataset.feedKey !== item.key) el.dataset.feedKey = item.key;

  if (item.dataset) {
    for (const [k, v] of Object.entries(item.dataset)) {
      if (v != null) {
        const sv = String(v);
        if (el.dataset[k] !== sv) el.dataset[k] = sv;
      }
    }
  }
  el.onclick = item.onClick ? (ev) => item.onClick?.(ev) : null;

  const sig = item.signature;
  if (sig && el.dataset.feedSig === sig && el.firstElementChild) {
    let mutated = false;
    if (item.timestampText) {
      const timeEl = el.querySelector<HTMLElement>(
        item.grouped ? '.imp-feed-gutter-time' : '.imp-feed-time',
      );
      if (timeEl) {
        if (timeEl.textContent !== item.timestampText) {
          timeEl.textContent = item.timestampText;
          mutated = true;
        }
        if (item.timestampTitle && timeEl.title !== item.timestampTitle) {
          timeEl.title = item.timestampTitle;
        }
      }
    }
    const unreadReplies =
      typeof item.unreadReplyCount === 'number' ? Math.max(0, item.unreadReplyCount) : 0;
    if (item.replyMeta || unreadReplies > 0) {
      const metaEl = el.querySelector<HTMLElement>('.imp-feed-reply-meta');
      if (metaEl) {
        const metaParts: string[] = [];
        if (unreadReplies > 0) metaParts.push(`${unreadReplies} new`);
        if (item.replyMeta) metaParts.push(item.replyMeta);
        const nextMeta = metaParts.length ? `· ${metaParts.join(' · ')}` : '';
        if (metaEl.textContent !== nextMeta) {
          metaEl.textContent = nextMeta;
          mutated = true;
        }
      }
    }
    return mutated;
  }

  const children: Node[] = [];

  if (item.actions && item.actions.length) {
    const actionBar = buildFeedActionBar(item.actions);
    if (actionBar) children.push(actionBar);
  }

  if (item.grouped) {
    if (item.timestampText || item.unread || item.trailing) {
      const compactHdr = document.createElement('div');
      compactHdr.className = 'imp-feed-compact-meta';
      if (item.unread) {
        const dot = document.createElement('span');
        dot.className = 'imp-feed-unread-dot';
        dot.setAttribute('aria-label', 'Unread');
        if (item.unreadTitle) dot.title = item.unreadTitle;
        compactHdr.appendChild(dot);
      }
      if (item.timestampText) {
        const timeEl = document.createElement('span');
        timeEl.className = 'imp-feed-gutter-time';
        timeEl.textContent = item.timestampText;
        if (item.timestampTitle) timeEl.title = item.timestampTitle;
        compactHdr.appendChild(timeEl);
      }
      if (item.trailing) {
        const trailingEl = document.createElement('span');
        trailingEl.className = 'imp-feed-trailing';
        trailingEl.appendChild(item.trailing);
        compactHdr.appendChild(trailingEl);
      }
      children.push(compactHdr);
    }
  } else {
    const hdr = document.createElement('div');
    hdr.className = 'imp-feed-hdr';
    if (item.headerTitle) hdr.title = item.headerTitle;

    if (item.unread) {
      const dot = document.createElement('span');
      dot.className = 'imp-feed-unread-dot';
      dot.setAttribute('aria-label', 'Unread');
      if (item.unreadTitle) dot.title = item.unreadTitle;
      hdr.appendChild(dot);
    }

    const avatarKind = item.avatarKind || 'agent';
    const avatar = document.createElement('span');
    avatar.className = `imp-feed-avatar is-${avatarKind}`;
    avatar.setAttribute('aria-hidden', 'true');
    avatar.textContent = item.avatarText || feedAuthorInitials(item.author);
    hdr.appendChild(avatar);

    if (typeof item.onAuthorClick === 'function') {
      const authorBtn = document.createElement('button');
      authorBtn.type = 'button';
      authorBtn.className = 'imp-feed-author is-interactive';
      authorBtn.textContent = item.author;
      authorBtn.onclick = (ev) => {
        ev.stopPropagation();
        item.onAuthorClick?.(ev);
      };
      hdr.appendChild(authorBtn);
    } else {
      const authorEl = document.createElement('span');
      authorEl.className = 'imp-feed-author';
      authorEl.textContent = item.author;
      hdr.appendChild(authorEl);
    }

    if (item.role) {
      const roleEl = document.createElement('span');
      roleEl.className = 'imp-feed-role';
      roleEl.textContent = item.role;
      hdr.appendChild(roleEl);
    }

    if (item.timestampText) {
      const timeEl = document.createElement('span');
      timeEl.className = 'imp-feed-time';
      timeEl.textContent = item.timestampText;
      if (item.timestampTitle) timeEl.title = item.timestampTitle;
      hdr.appendChild(timeEl);
    }

    if (item.chips && item.chips.length) {
      const chipsEl = document.createElement('span');
      chipsEl.className = 'imp-feed-chips';
      for (const chip of item.chips) {
        if (chip && chip.label) chipsEl.appendChild(buildFeedChip(chip));
      }
      if (chipsEl.childElementCount > 0) hdr.appendChild(chipsEl);
    }

    if (item.trailing) {
      const trailingEl = document.createElement('span');
      trailingEl.className = 'imp-feed-trailing';
      trailingEl.appendChild(item.trailing);
      hdr.appendChild(trailingEl);
    }

    children.push(hdr);
  }

  if (item.title) {
    const titleEl = document.createElement('div');
    titleEl.className = 'imp-feed-title';
    titleEl.textContent = item.title;
    children.push(titleEl);
  }

  if (item.body != null && item.body !== '') {
    const bodyEl = document.createElement('div');
    bodyEl.className = ['imp-feed-body', item.bodyClassName || '']
      .filter(Boolean)
      .join(' ');
    if (item.body instanceof Node) {
      bodyEl.appendChild(item.body);
    } else {
      const p = document.createElement('p');
      p.className = 'imp-feed-p';
      p.textContent = String(item.body);
      bodyEl.appendChild(p);
    }
    children.push(bodyEl);
  }

  if (item.attachments) {
    const attSlot = document.createElement('div');
    attSlot.className = 'imp-feed-attachments';
    attSlot.appendChild(item.attachments);
    children.push(attSlot);
  }

  const replyBtn = buildFeedReplyButton(item);
  if (replyBtn || item.replyPreview || item.footer) {
    const footEl = document.createElement('div');
    footEl.className = 'imp-feed-foot';
    if (replyBtn) footEl.appendChild(replyBtn);
    if (item.replyPreview) {
      const prevEl = document.createElement('div');
      prevEl.className = 'imp-feed-reply-preview';
      if (item.replyPreview instanceof Node) {
        prevEl.appendChild(item.replyPreview);
      } else {
        prevEl.textContent = String(item.replyPreview);
      }
      footEl.appendChild(prevEl);
    }
    if (item.footer) footEl.appendChild(item.footer);
    children.push(footEl);
  }

  el.replaceChildren(...children);
  if (sig) el.dataset.feedSig = sig;
  else delete el.dataset.feedSig;
  return true;
}

/** Shared flat-hairline message & activity feed element (`<imp-feed>`). */
export class ImpFeed extends HTMLElement {
  private _built = false;
  private _cfg: FeedConfig = {items: []};
  private _stuckToBottom = true;
  private _anchor: FeedScrollAnchor | null = null;
  private _lastScrollTop = 0;
  private _lastClientHeight = -1;
  private _expectedScrollTop = -1;
  private _restoringUntil = 0;
  private _restoringScroll = false;
  private _ac: AbortController | null = null;
  private _ro: ResizeObserver | null = null;
  private _pinRaf = 0;
  private _cvSyncRaf = 0;
  private _cvReleaseRaf = 0;
  private _cvReleaseGen = 0;
  private _cvHeld = new Set<HTMLElement>();
  private _cvHeldBottomTail: HTMLElement | null = null;
  private _cvSettleCallbacks = new Set<() => void>();
  private _measuredRowHeights = new WeakMap<
    HTMLElement,
    {sig: string; width: number; height: number}
  >();
  private _orderedItems: HTMLElement[] = [];
  private _nodeByKey = new Map<string, HTMLElement>();
  private _dividerByKey = new Map<string, HTMLElement>();

  get stuckToBottom(): boolean {
    return this._stuckToBottom;
  }

  /** Whether CSS `content-visibility: auto` virtualization is active on items. */
  get isVirtualized(): boolean {
    return this._cfg.virtualize !== false;
  }

  /** Monotonically ordered rendered `<article class="imp-feed-item">` elements. */
  get itemElements(): readonly HTMLElement[] {
    return this._orderedItems;
  }

  /** O(1) lookup of a rendered feed item element by `FeedItemConfig.key`. */
  getItemElement(key: string): HTMLElement | null {
    const el = this._nodeByKey.get(String(key));
    return el && el.isConnected ? el : null;
  }

  /**
   * Compute an on-demand snapshot of rendered vs `content-visibility: auto` skipped items.
   * Intended for diagnostics and tests (not called on the scroll hot path).
   */
  getVirtualizationStats(): FeedVirtualizationStats {
    const total = this._orderedItems.length;
    if (!this.isVirtualized || total === 0) {
      return {virtualized: this.isVirtualized, total, rendered: total, skipped: 0};
    }
    let skipped = 0;
    for (const row of this._orderedItems) {
      if (isFeedRowCvSkipped(row)) skipped++;
    }
    return {
      virtualized: true,
      total,
      rendered: total - skipped,
      skipped,
    };
  }

  /**
   * Temporarily reveal skipped items across the browser's bottom `content-visibility: auto`
   * reach so bottom pins measure true rendered block heights and cache `auto` intrinsic sizes.
   * @param {!HTMLElement=} scroller Optional scroll container.
   * @param {function():void=} onSettled Optional callback after CV holds release.
   * @param {{clientHeight: number, scrollHeight: number, scrollTop: (number|undefined)}=} metrics Optional cached metrics.
   * @return {boolean} Whether any skipped items were newly revealed.
   */
  prepareBottomPin(
    scroller?: HTMLElement,
    onSettled?: () => void,
    metrics?: {clientHeight: number; scrollHeight: number; scrollTop?: number},
  ): boolean {
    if (!this.isVirtualized || !this.isConnected || !this._orderedItems.length) {
      return false;
    }
    const host = scroller || this;
    const hostCh = metrics ? metrics.clientHeight : host.clientHeight;
    if (hostCh <= 0) return false;
    const hostSh = metrics ? metrics.scrollHeight : host.scrollHeight;
    if (hostSh <= hostCh + 2) return false;
    const lastItem = this._orderedItems[this._orderedItems.length - 1];
    if (lastItem && this._cvHeldBottomTail === lastItem && this._cvHeld.has(lastItem)) {
      if (onSettled) {
        this._cvSettleCallbacks.add(onSettled);
        this._scheduleCvRelease();
      }
      return false;
    }
    const hostSt =
      metrics && typeof metrics.scrollTop === 'number' ? metrics.scrollTop : host.scrollTop;
    const distFromBottom = hostSh - hostSt - hostCh;
    // When already within stick-to-bottom slop and the tail row is not CV-skipped,
    // the entire bottom viewport is already onscreen and unskipped.
    if (
      !this._cvHeld.size &&
      distFromBottom <= FEED_STICK_BOTTOM_PX &&
      lastItem &&
      !isFeedRowCvSkipped(lastItem)
    ) {
      return false;
    }
    const budgetPx = hostCh + feedCvReachPx(host, hostCh);
    const revealed = this._holdRange(this.lastElementChild, -1, budgetPx);
    if (lastItem && this._cvHeld.has(lastItem)) {
      this._cvHeldBottomTail = lastItem;
    }
    if (onSettled) this._cvSettleCallbacks.add(onSettled);
    if (this._cvHeld.size > 0 || this._cvSettleCallbacks.size > 0) {
      this._scheduleCvRelease();
    }
    return revealed;
  }

  /**
   * Temporarily reveal skipped items surrounding `key` so programmatic key jumps land cleanly.
   */
  prepareKeyReveal(
    key: string,
    scroller?: HTMLElement,
    onSettled?: () => void,
  ): HTMLElement | null {
    const target = this.getItemElement(key);
    if (!target) return null;
    if (this.isVirtualized && this.isConnected) {
      const host = scroller || this;
      if (host.clientHeight > 0) {
        const pad = Math.max(host.clientHeight, Math.ceil(feedCvReachPx(host) * 0.6));
        this._holdRange(target, -1, pad);
        this._holdRange(target.nextElementSibling, 1, pad);
        if (onSettled) this._cvSettleCallbacks.add(onSettled);
        if (this._cvHeld.size > 0 || this._cvSettleCallbacks.size > 0) {
          this._scheduleCvRelease();
        }
      }
    }
    return target;
  }

  /**
   * Scroll a keyed item into view with exact `content-visibility: auto` pin preservation.
   */
  scrollToKey(
    key: string,
    opts?: {block?: 'start' | 'center' | 'nearest'},
  ): boolean {
    const target = this.prepareKeyReveal(key, this, () => {
      if (!this.isConnected || this._stuckToBottom || !this._anchor) return;
      if (Math.abs(this.scrollTop - this._lastScrollTop) > 4) return;
      this._restoreAnchorSync(this._anchor);
    });
    if (!target) return false;
    const block = opts?.block || 'start';
    this._restoringScroll = true;
    try {
      alignFeedItemInScroller(this, target, block);
      this._markProgrammaticScroll();
      const nearBottom =
        this.scrollHeight <= this.clientHeight + 2 ||
        this.scrollHeight - this.scrollTop - this.clientHeight <= FEED_STICK_BOTTOM_PX;
      this._stuckToBottom = Boolean(this._cfg.stickToBottom) && nearBottom;
      this._anchor = this._stuckToBottom ? null : captureFeedAnchor(this, this);
    } finally {
      this._restoringScroll = false;
    }
    return true;
  }

  scrollToBottom(smooth = false): void {
    this._stuckToBottom = true;
    this._anchor = null;
    this._pinBottomIfStuck(smooth, true);
  }

  private _holdRange(startEl: Element | null, dir: -1 | 1, budgetPx: number): boolean {
    let cur = startEl;
    let covered = 0;
    const toReveal: HTMLElement[] = [];
    const hostW = this.clientWidth || 480;
    const charsPerLine = Math.max(50, Math.ceil(hostW / 5.5));
    // Pass 1 (read-only): walk rows in a single pass with zero interleaved DOM writes.
    while (cur && covered < budgetPx) {
      const el = cur as HTMLElement;
      const h = el.offsetHeight;
      if (
        el.classList.contains('imp-feed-item') &&
        el.dataset.cvHold !== '1' &&
        isFeedRowCvSkipped(el)
      ) {
        toReveal.push(el);
        const sig = el.dataset.feedSig;
        const remembered = sig ? this._measuredRowHeights.get(el) : undefined;
        const est =
          remembered && remembered.sig === sig && remembered.width > 0
            ? Math.abs(remembered.width - hostW) <= 16
              ? remembered.height
              : Math.max(80, Math.round((remembered.height * remembered.width) / hostW))
            : 32 + Math.floor((el.textContent?.length || 0) / charsPerLine) * 16;
        covered += Math.max(h, 80, est);
      } else {
        covered += h;
      }
      cur = dir < 0 ? cur.previousElementSibling : cur.nextElementSibling;
    }
    if (!toReveal.length) return false;
    // Pass 2 (write-only): reveal all collected skipped rows together.
    for (const row of toReveal) {
      row.dataset.cvHold = '1';
      this._cvHeld.add(row);
    }
    return true;
  }

  private _clearCvHolds(recordHeights = false): void {
    if (recordHeights && this.isConnected && this._cvHeld.size > 0) {
      const hostW = this.clientWidth;
      if (hostW > 0) {
        for (const row of this._cvHeld) {
          const sig = row.dataset.feedSig;
          if (!sig) continue;
          const rh = row.offsetHeight;
          if (rh > 0) this._measuredRowHeights.set(row, {sig, width: hostW, height: rh});
        }
      }
    }
    for (const row of this._cvHeld) {
      delete row.dataset.cvHold;
    }
    this._cvHeld.clear();
    this._cvHeldBottomTail = null;
  }

  private _scheduleCvRelease(): void {
    if (this._cvReleaseRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._cvReleaseRaf);
      this._cvReleaseRaf = 0;
    }
    const gen = ++this._cvReleaseGen;
    const flush = (): void => {
      this._cvReleaseRaf = 0;
      if (gen !== this._cvReleaseGen || !this.isConnected) return;
      this._clearCvHolds(true);
      const callbacks = Array.from(this._cvSettleCallbacks);
      this._cvSettleCallbacks.clear();
      for (const fn of callbacks) fn();
      if (callbacks.length > 0 && typeof requestAnimationFrame === 'function') {
        this._cvReleaseRaf = requestAnimationFrame(() => {
          this._cvReleaseRaf = 0;
          if (gen !== this._cvReleaseGen || !this.isConnected) return;
          for (const fn of callbacks) fn();
        });
      }
    };
    if (typeof requestAnimationFrame === 'function') {
      this._cvReleaseRaf = requestAnimationFrame(() => {
        if (gen !== this._cvReleaseGen || !this.isConnected) return;
        this._cvReleaseRaf = requestAnimationFrame(flush);
      });
    } else {
      queueMicrotask(flush);
    }
  }

  private _isOwnScroller(): boolean {
    if (this._cfg.externalScroller) return false;
    return this.clientHeight > 0 && this.scrollHeight > this.clientHeight + 2;
  }

  private _markProgrammaticScroll(): void {
    this._lastScrollTop = this.scrollTop;
    this._lastClientHeight = this.clientHeight;
    this._expectedScrollTop = this.scrollTop;
    this._restoringUntil =
      (typeof performance !== 'undefined' ? performance.now() : Date.now()) + 120;
  }

  private _restoreAnchorSync(anchor: FeedScrollAnchor): void {
    if (!this.isConnected) return;
    this._restoringScroll = true;
    try {
      restoreFeedAnchor(this, anchor, this);
      this._markProgrammaticScroll();
    } finally {
      this._restoringScroll = false;
    }
  }

  private _scheduleCvPinSync(): void {
    if (this._cvSyncRaf) return;
    const run = (): void => {
      this._cvSyncRaf = 0;
      if (!this.isConnected || !this._isOwnScroller()) return;
      if (Math.abs(this.scrollTop - this._lastScrollTop) > 4) return;
      if (this._cfg.stickToBottom && this._stuckToBottom) {
        this._pinBottomIfStuck(false, false);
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

  private _scheduleStickyPin(): void {
    if (!this._cfg.stickToBottom || !this._stuckToBottom) return;
    if (typeof requestAnimationFrame !== 'function') {
      if (this.isConnected) {
        this._lastClientHeight = this.clientHeight;
        this._pinBottomIfStuck();
      }
      return;
    }
    if (this._pinRaf) return;
    this._pinRaf = requestAnimationFrame(() => {
      this._pinRaf = 0;
      if (!this.isConnected || !this._cfg.stickToBottom || !this._stuckToBottom) return;
      if (!this._orderedItems.length && this.children.length === 0) return;
      const ch = this.clientHeight;
      this._lastClientHeight = ch;
      this._pinBottomIfStuck(false, false, ch);
    });
  }

  private _isEditorTarget(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    return (
      target instanceof HTMLInputElement ||
      target instanceof HTMLTextAreaElement ||
      target.isContentEditable
    );
  }

  private _pinBottomIfStuck(
    smooth = false,
    allowForce = false,
    knownClientHeight?: number,
  ): void {
    if ((!allowForce && !this._cfg.stickToBottom) || !this._stuckToBottom || !this.isConnected) {
      return;
    }
    if (!this._orderedItems.length && this.children.length === 0) {
      return;
    }
    const ch = typeof knownClientHeight === 'number' ? knownClientHeight : this.clientHeight;
    if (ch <= 0) {
      this._lastClientHeight = ch;
      return;
    }
    const sh = this.scrollHeight;
    if (sh <= ch + 2) {
      this._lastScrollTop = 0;
      this._lastClientHeight = ch;
      return;
    }
    const st = this.scrollTop;
    let targetSh = sh;
    if (allowForce || this._cfg.stickToBottom) {
      const revealed = this.prepareBottomPin(
        this,
        () => {
          if (
            this.isConnected &&
            this._stuckToBottom &&
            (allowForce || this._cfg.stickToBottom) &&
            Math.abs(this.scrollTop - this._lastScrollTop) <= 4
          ) {
            this._pinBottomNoHold();
          }
        },
        {clientHeight: ch, scrollHeight: sh, scrollTop: st},
      );
      if (revealed) targetSh = this.scrollHeight;
    }
    if (Math.abs(targetSh - ch - st) <= 1 && !this._cvHeld.size) {
      this._lastScrollTop = st;
      this._lastClientHeight = ch;
      return;
    }
    this._restoringScroll = true;
    try {
      if (smooth && typeof this.scrollTo === 'function') {
        const reduced =
          typeof window !== 'undefined' &&
          typeof window.matchMedia === 'function' &&
          window.matchMedia('(prefers-reduced-motion: reduce)').matches;
        this.scrollTo({
          top: targetSh,
          behavior: reduced ? 'auto' : 'smooth',
        });
        this._lastScrollTop = this.scrollTop;
        this._lastClientHeight = ch;
      } else {
        this.scrollTop = targetSh;
        this._markProgrammaticScroll();
      }
    } finally {
      this._restoringScroll = false;
    }
  }

  private _pinBottomNoHold(): void {
    if (!this.isConnected) return;
    this._restoringScroll = true;
    try {
      this.scrollTop = this.scrollHeight;
      this._markProgrammaticScroll();
    } finally {
      this._restoringScroll = false;
    }
  }

  private _bindStickyListeners(): void {
    this._ac?.abort();
    this._ro?.disconnect();
    this._ac = null;
    this._ro = null;
    if (this._cfg.externalScroller) return;
    this._ac = new AbortController();
    const sig = this._ac.signal;

    this.addEventListener(
      'scroll',
      () => {
        if (this._restoringScroll || !this.isConnected || this._cfg.externalScroller) return;
        const curTop = this.scrollTop;
        const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
        if (
          now < this._restoringUntil &&
          this._expectedScrollTop >= 0 &&
          Math.abs(curTop - this._expectedScrollTop) <= 4
        ) {
          this._lastScrollTop = curTop;
          if (
            this._cfg.stickToBottom &&
            this._stuckToBottom &&
            this.scrollHeight - curTop - this.clientHeight > 1
          ) {
            this._pinBottomNoHold();
          }
          return;
        }
        const curH = this.clientHeight;
        if (curH < this._lastClientHeight - 1) {
          this._lastClientHeight = curH;
          if (this._cfg.stickToBottom && this._stuckToBottom) {
            this._pinBottomIfStuck(false, false, curH);
            return;
          }
        } else {
          this._lastClientHeight = curH;
        }
        this._expectedScrollTop = -1;
        this._lastScrollTop = curTop;
        const curSh = this.scrollHeight;
        const nearBottom =
          curSh <= curH + 2 ||
          curSh - curTop - curH <= FEED_STICK_BOTTOM_PX;
        this._stuckToBottom = Boolean(this._cfg.stickToBottom) && nearBottom;
        const ownScroller = curH > 0 && curSh > curH + 2;
        this._anchor =
          !this._stuckToBottom && ownScroller
            ? captureFeedAnchor(this, this)
            : null;
      },
      {passive: true, signal: sig},
    );

    this.addEventListener(
      'contentvisibilityautostatechange',
      () => {
        if (
          this._cvSyncRaf ||
          this._restoringScroll ||
          !this.isVirtualized ||
          !this.isConnected ||
          this._cfg.externalScroller ||
          this._lastClientHeight < 0
        ) {
          return;
        }
        if ((!this._cfg.stickToBottom || !this._stuckToBottom) && !this._anchor) return;
        this._scheduleCvPinSync();
      },
      {capture: true, passive: true, signal: sig},
    );

    if (typeof ResizeObserver === 'function') {
      this._ro = new ResizeObserver((entries) => {
        if (
          !this.isConnected ||
          this._cfg.externalScroller ||
          !this._cfg.stickToBottom ||
          !this._stuckToBottom
        ) {
          return;
        }
        const entry = entries[entries.length - 1];
        const curH = entry ? Math.round(entry.contentRect.height) : this.clientHeight;
        const prevH = this._lastClientHeight;
        this._lastClientHeight = curH;
        if ((prevH < 0 && curH > 0) || (prevH >= 0 && Math.abs(curH - prevH) >= 1)) {
          this._pinBottomIfStuck(false, false, curH);
        }
      });
      this._ro.observe(this);
    }

    const onViewportResize = (): void => {
      if (!this.isConnected || !this._cfg.stickToBottom || !this._stuckToBottom) return;
      this._pinBottomIfStuck();
      queueMicrotask(() => this._pinBottomIfStuck());
    };
    window.addEventListener('resize', onViewportResize, {signal: sig});
    if (typeof window !== 'undefined' && window.visualViewport) {
      window.visualViewport.addEventListener('resize', onViewportResize, {signal: sig});
    }

    const scope =
      this.closest<HTMLElement>(
        '.pane, .imp-message-feed, .imp-feed-composer',
      ) ||
      this.parentElement ||
      this;
    scope.addEventListener(
      'focusin',
      (ev) => {
        if (!this._isEditorTarget(ev.target) || !this._cfg.stickToBottom) return;
        const nearBottom =
          this._stuckToBottom ||
          this.scrollHeight <= this.clientHeight + 2 ||
          this.scrollHeight - this.scrollTop - this.clientHeight <= 36;
        if (!nearBottom) return;
        this._stuckToBottom = true;
        this._pinBottomIfStuck();
        window.setTimeout(() => this._pinBottomIfStuck(), 120);
        window.setTimeout(() => this._pinBottomIfStuck(), 280);
      },
      {signal: sig},
    );
  }

  connectedCallback(): void {
    if (!this._built) this.render();
    this._bindStickyListeners();
    // Pin populated virtualized feeds in rAF before Blink's content-visibility:
    // auto pass runs at scrollTop=0 and unlocks offscreen top rows.
    if (
      this._cfg.stickToBottom &&
      this._stuckToBottom &&
      ((this.isVirtualized && this._orderedItems.length > 0) ||
        typeof ResizeObserver !== 'function' ||
        this._cfg.externalScroller)
    ) {
      this._scheduleStickyPin();
    }
  }

  disconnectedCallback(): void {
    const cancelRaf =
      typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : null;
    if (this._pinRaf && cancelRaf) cancelRaf(this._pinRaf);
    if (this._cvSyncRaf && cancelRaf) cancelRaf(this._cvSyncRaf);
    if (this._cvReleaseRaf && cancelRaf) cancelRaf(this._cvReleaseRaf);
    this._pinRaf = 0;
    this._cvSyncRaf = 0;
    this._cvReleaseRaf = 0;
    this._lastClientHeight = -1;
    this._expectedScrollTop = -1;
    this._restoringUntil = 0;
    this._cvReleaseGen++;
    this._cvSettleCallbacks.clear();
    this._clearCvHolds();
    this._ac?.abort();
    this._ac = null;
    this._ro?.disconnect();
    this._ro = null;
  }

  set config(cfg: FeedConfig) {
    const prevExt = Boolean(this._cfg.externalScroller);
    this._cfg = cfg || {items: []};
    if (this.isConnected && prevExt !== Boolean(this._cfg.externalScroller)) {
      this._bindStickyListeners();
    }
    this.render();
  }

  get config(): FeedConfig {
    return this._cfg;
  }

  set items(items: readonly FeedItemConfig[]) {
    this._cfg = {...this._cfg, items: items || []};
    this.render();
  }

  get items(): readonly FeedItemConfig[] {
    return this._cfg.items;
  }

  render(): void {
    const firstRender = !this._built;
    this._built = true;
    const cfg = this._cfg;
    const wasNearBottom =
      Boolean(cfg.stickToBottom) &&
      (firstRender ||
        this._stuckToBottom ||
        !this.isConnected ||
        this.scrollHeight <= this.clientHeight + 2 ||
        this.scrollHeight - this.scrollTop - this.clientHeight <= FEED_STICK_BOTTOM_PX);
    const preAnchor =
      !firstRender && !wasNearBottom && this.isConnected && this._isOwnScroller()
        ? captureFeedAnchor(this, this) || this._anchor
        : null;

    const nextCls = ['imp-feed', cfg.className || ''].filter(Boolean).join(' ');
    if (this.className !== nextCls) this.className = nextCls;
    const nextVirt = cfg.virtualize === false ? '0' : '1';
    if (this.dataset.virtualize !== nextVirt) this.dataset.virtualize = nextVirt;
    if (this.getAttribute('role') !== 'feed') this.setAttribute('role', 'feed');
    if (cfg.ariaLabel) {
      if (this.getAttribute('aria-label') !== cfg.ariaLabel) {
        this.setAttribute('aria-label', cfg.ariaLabel);
      }
    } else if (this.hasAttribute('aria-label')) {
      this.removeAttribute('aria-label');
    }

    if (cfg.loading) {
      this._clearCvHolds();
      this._orderedItems = [];
      this._nodeByKey.clear();
      this._dividerByKey.clear();
      this.replaceChildren(
        createStateCard({
          state: 'loading',
          title: cfg.loadingText || 'Loading…',
        }),
      );
      return;
    }

    const items = cfg.items || [];
    if (!items.length) {
      this._clearCvHolds();
      this._orderedItems = [];
      this._nodeByKey.clear();
      this._dividerByKey.clear();
      if (cfg.empty === null) {
        this.replaceChildren();
        return;
      }
      const emptyCfg: StateCardConfig =
        typeof cfg.empty === 'string'
          ? {state: 'empty', title: cfg.empty}
          : cfg.empty || {state: 'empty', title: 'Nothing here yet'};
      this.replaceChildren(createStateCard(emptyCfg));
      return;
    }

    const nextNodes = new Map<string, HTMLElement>();
    const nextDividers = new Map<string, HTMLElement>();
    const ordered: HTMLElement[] = [];
    const orderedItems: HTMLElement[] = [];
    const inserted: HTMLElement[] = [];
    let anyMutated = false;

    for (const item of items) {
      const key = String(item.key);
      const dividerLabel =
        item.dividerBefore ||
        (cfg.unreadDividerBeforeKey && cfg.unreadDividerBeforeKey === key
          ? cfg.unreadDividerLabel || 'New messages'
          : null);
      if (dividerLabel) {
        let divEl = this._dividerByKey.get(key);
        if (!divEl) {
          divEl = buildFeedDivider(key, dividerLabel);
          anyMutated = true;
        } else {
          const lbl = divEl.querySelector<HTMLElement>('.imp-feed-divider-label');
          if (lbl && lbl.textContent !== dividerLabel) {
            lbl.textContent = dividerLabel;
            anyMutated = true;
          }
        }
        nextDividers.set(key, divEl);
        ordered.push(divEl);
      }

      let el = this._nodeByKey.get(key);
      const isNew = !el;
      if (!el) {
        el = document.createElement('article');
        inserted.push(el);
      }
      if (el.dataset.buildKey !== key) el.dataset.buildKey = key;
      if (cfg.door) {
        if (el.dataset.buildDoor !== cfg.door) el.dataset.buildDoor = cfg.door;
      } else if ('buildDoor' in el.dataset) {
        delete el.dataset.buildDoor;
      }
      if (populateFeedItem(el, item)) anyMutated = true;
      nextNodes.set(key, el);
      ordered.push(el);
      orderedItems.push(el);
      if (isNew && cfg.animateNew === true) {
        el.dataset.buildStage = 'live';
      }
    }

    const prevOrderedLen = this._orderedItems.length;
    this._orderedItems = orderedItems;
    this._nodeByKey = nextNodes;
    this._dividerByKey = nextDividers;
    syncOrderedChildren(this, ordered);

    if (cfg.animateNew === true && inserted.length && shouldAnimateConstruction(this)) {
      const maxStagger = 6;
      for (let i = 0; i < inserted.length; i++) {
        const delayMs = Math.min(i, maxStagger) * 20;
        void animateConstructionStage(inserted[i], 'live', {
          door: cfg.door,
          delayMs,
        });
      }
    }

    if (cfg.stickToBottom && wasNearBottom) {
      this._stuckToBottom = true;
      this._anchor = null;
      if (this.isConnected) {
        if (this._lastClientHeight >= 0 && (inserted.length > 0 || anyMutated || prevOrderedLen !== orderedItems.length)) {
          this._pinBottomIfStuck(false, false, this._lastClientHeight);
          this._scheduleStickyPin();
        } else if (
          this._lastClientHeight < 0 &&
          ((this.isVirtualized && orderedItems.length > 0) ||
            typeof ResizeObserver !== 'function' ||
            cfg.externalScroller)
        ) {
          this._scheduleStickyPin();
        }
      }
    } else if (preAnchor && this.isConnected) {
      this._stuckToBottom = false;
      this._anchor = preAnchor;
      this._restoreAnchorSync(preAnchor);
    }
  }
}

/**
 * Create a shared keyed `<imp-feed>` element for message and activity streams.
 * @param {!FeedConfig} cfg Feed configuration options.
 * @return {!ImpFeed} Feed custom element.
 */
export function createFeed(cfg: FeedConfig): ImpFeed {
  const el = document.createElement('imp-feed') as ImpFeed;
  el.config = cfg;
  return el;
}
