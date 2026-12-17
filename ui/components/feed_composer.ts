/**
 * @fileoverview Shared vertical Feed + Rich Composer grouped primitive (`<imp-feed-composer>`).
 *
 * Composes an optional pinned top header, a scrollable middle `<imp-feed>` (or custom feed
 * scroll host) with sticky-bottom helpers, an optional live banner slot, and a bottom-docked
 * rich `<imp-composer>` so Discussion, Channel Feed, Channel Thread, Agents -> Thread,
 * and merged Agent Detail share one consistent vertical flex/dock layout on desktop and mobile.
 */

import {createComposer, ImpComposer} from './composer';
import {createFeed, type FeedConfig, ImpFeed} from './feed';
import {syncOrderedChildren} from './list';

/** Configuration for `<imp-feed-composer>` / `createFeedComposer`. */
export interface FeedComposerConfig {
  /** Optional pinned top header element (`flex-shrink: 0`). */
  header?: Node | null;
  /** Optional banner element placed directly adjacent to the composer dock. */
  banner?: Node | null;
  /** Either declarative `FeedConfig` (creates `<imp-feed>`) or a custom middle feed container. */
  feed?: FeedConfig | HTMLElement | null;
  /** Extra CSS classes applied to the created `<imp-feed>` element. */
  feedClass?: string;
  /** Extra CSS classes applied to the middle scroll container (`.imp-feed-composer-body`). */
  bodyClass?: string;
  /** Either `ComposerConfig` (defaults `rich: true`) or a pre-built `<imp-composer>` element. */
  composer?: ComposerConfig | HTMLElement | null;
  /** Dock placement for the composer (`'bottom'` default, or `'top'` for top-docked feeds). */
  composerPlacement?: 'bottom' | 'top';
  /** Extra CSS classes applied to the composer dock (`.imp-feed-composer-dock`). */
  dockClass?: string;
  /** Optional attributes applied to the composer dock element. */
  dockAttrs?: Record<string, string>;
}

const DEFAULT_BOTTOM_SLOP_PX = 28;

/** Checks whether a value is a DOM Element node. */
function isElementNode(v: unknown): v is HTMLElement {
  return Boolean(v && typeof v === 'object' && (v as Node).nodeType === 1);
}

/**
 * Grouped vertical column custom element (`<imp-feed-composer>`) combining an optional
 * pinned header, scrollable middle feed, and bottom-docked rich composer.
 */
export class ImpFeedComposer extends HTMLElement {
  headerSlot!: HTMLDivElement;
  bodyEl!: HTMLDivElement;
  bannerSlot!: HTMLDivElement;
  dockEl!: HTMLDivElement;
  private initialized = false;
  private feedEl: ImpFeed | null = null;
  private composerEl: ImpComposer | null = null;
  private customFeedNode: HTMLElement | null = null;
  private appliedDockAttrs = new Set<string>();
  private cfg: FeedComposerConfig = {};

  connectedCallback(): void {
    this.ensureDom();
  }

  private ensureDom(): void {
    if (this.initialized) return;
    this.initialized = true;
    this.classList.add('imp-feed-composer');
    this.headerSlot = document.createElement('div');
    this.headerSlot.className = 'imp-feed-composer-hdr hidden';
    this.bodyEl = document.createElement('div');
    this.bodyEl.className = 'imp-feed-composer-body';
    this.bannerSlot = document.createElement('div');
    this.bannerSlot.className = 'imp-feed-composer-banner hidden';
    this.dockEl = document.createElement('div');
    this.dockEl.className = 'imp-feed-composer-dock';
    this.append(this.headerSlot, this.bodyEl, this.bannerSlot, this.dockEl);
  }

  /** Hosted `<imp-feed>` element when built from `FeedConfig` (or when `feed` is an `ImpFeed`). */
  get feed(): ImpFeed | null {
    return this.feedEl;
  }

  /** Hosted `<imp-composer>` element docked at the bottom. */
  get composer(): ImpComposer | null {
    return this.composerEl;
  }

  /** Current configuration snapshot. */
  get config(): FeedComposerConfig {
    return this.cfg;
  }

  /** Applies a full configuration to the grouped container. */
  set config(next: FeedComposerConfig) {
    this.cfg = next || {};
    this.applyConfig();
  }

  /** Updates the hosted `<imp-composer>` configuration in place (preserving DOM focus/drafts). */
  setComposerConfig(next: ComposerConfig): void {
    this.ensureDom();
    const richCfg: ComposerConfig = {rich: true, ...next};
    if (!this.composerEl) {
      this.composerEl = createComposer(richCfg);
      this.dockEl.replaceChildren(this.composerEl);
      this.dockEl.classList.remove('hidden');
      return;
    }
    this.composerEl.config = richCfg;
  }

  /** Returns true when the scrollable feed viewport is within `slopPx` of the bottom edge. */
  isNearBottom(slopPx = DEFAULT_BOTTOM_SLOP_PX): boolean {
    this.ensureDom();
    const scroller = this.scrollContainer();
    return scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop <= slopPx;
  }

  /** Scrolls the middle feed viewport to its bottom edge. */
  scrollToBottom(): void {
    this.ensureDom();
    const scroller = this.scrollContainer();
    scroller.scrollTop = scroller.scrollHeight;
  }

  /** Scrolls to bottom only if the user is already near the bottom edge. */
  scrollToBottomIfSticky(slopPx = DEFAULT_BOTTOM_SLOP_PX): boolean {
    if (!this.isNearBottom(slopPx)) return false;
    this.scrollToBottom();
    return true;
  }

  private scrollContainer(): HTMLElement {
    if (this.feedEl && this.feedEl.scrollHeight > this.feedEl.clientHeight + 2) {
      return this.feedEl;
    }
    if (this.customFeedNode && this.customFeedNode.scrollHeight > this.customFeedNode.clientHeight + 2) {
      return this.customFeedNode;
    }
    return this.bodyEl;
  }

  private applyConfig(): void {
    this.ensureDom();
    const c = this.cfg;
    const placement = c.composerPlacement === 'top' ? 'top' : 'bottom';
    this.classList.toggle('is-composer-top', placement === 'top');
    this.dataset.composerPlacement = placement;

    const orderedSlots =
      placement === 'top'
        ? [this.headerSlot, this.dockEl, this.bannerSlot, this.bodyEl]
        : [this.headerSlot, this.bodyEl, this.bannerSlot, this.dockEl];
    syncOrderedChildren(this, orderedSlots);

    // 1. Optional pinned header slot.
    this.headerSlot.replaceChildren();
    if (c.header) {
      this.headerSlot.appendChild(c.header);
      this.headerSlot.classList.remove('hidden');
    } else {
      this.headerSlot.classList.add('hidden');
    }

    // 2. Scrollable middle feed container.
    this.bodyEl.className = c.bodyClass
      ? `imp-feed-composer-body ${c.bodyClass}`
      : 'imp-feed-composer-body';
    this.bodyEl.replaceChildren();
    this.feedEl = null;
    this.customFeedNode = null;
    if (isElementNode(c.feed)) {
      if (c.feed instanceof ImpFeed || c.feed.tagName.toLowerCase() === 'imp-feed') {
        this.feedEl = c.feed as ImpFeed;
        if (c.feedClass) this.feedEl.classList.add(...c.feedClass.split(/\s+/).filter(Boolean));
        this.bodyEl.appendChild(this.feedEl);
      } else {
        this.customFeedNode = c.feed;
        this.bodyEl.appendChild(c.feed);
      }
    } else {
      const feed = createFeed((c.feed as FeedConfig) || {items: []});
      if (c.feedClass) feed.classList.add(...c.feedClass.split(/\s+/).filter(Boolean));
      this.feedEl = feed;
      this.bodyEl.appendChild(feed);
    }

    // 3. Optional banner slot above composer dock.
    this.bannerSlot.replaceChildren();
    if (c.banner) {
      this.bannerSlot.appendChild(c.banner);
      this.bannerSlot.classList.remove('hidden');
    } else {
      this.bannerSlot.classList.add('hidden');
    }

    // 4. Pinned bottom rich composer dock.
    this.dockEl.className = c.dockClass
      ? `imp-feed-composer-dock ${c.dockClass}`
      : 'imp-feed-composer-dock';
    const nextAttrs = c.dockAttrs || {};
    for (const prevKey of this.appliedDockAttrs) {
      if (!(prevKey in nextAttrs)) this.dockEl.removeAttribute(prevKey);
    }
    this.appliedDockAttrs.clear();
    for (const [k, v] of Object.entries(nextAttrs)) {
      this.dockEl.setAttribute(k, v);
      this.appliedDockAttrs.add(k);
    }
    this.dockEl.replaceChildren();
    this.composerEl = null;
    if (c.composer === null) {
      this.dockEl.classList.add('hidden');
    } else if (isElementNode(c.composer)) {
      if (c.composer instanceof ImpComposer || c.composer.tagName.toLowerCase() === 'imp-composer') {
        this.composerEl = c.composer as ImpComposer;
      }
      this.dockEl.appendChild(c.composer);
      this.dockEl.classList.remove('hidden');
    } else {
      const comp = createComposer({rich: true, ...(c.composer || {})});
      this.composerEl = comp;
      this.dockEl.appendChild(comp);
      this.dockEl.classList.remove('hidden');
    }
  }
}

/** Factory creating a configured `<imp-feed-composer>` vertical feed + rich composer group. */
export function createFeedComposer(cfg?: FeedComposerConfig): ImpFeedComposer {
  const el = document.createElement('imp-feed-composer') as ImpFeedComposer;
  el.config = cfg || {};
  return el;
}
