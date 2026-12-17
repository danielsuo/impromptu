/**
 * @fileoverview Channel View widgets (`channels`, `channel-feed`, `thread`) composed
 * directly from `@imp/components` (`<imp-list>`, `createItemRow`, `<imp-message-feed>`,
 * `<imp-feed>`, `createStateCard`, `createIcon`), `@imp/motion`, `@imp/doors`, and the
 * shared `channel_store.ts` Store/SSE/pagination adapter.
 */

import {
  createFeed,
  createIcon,
  createItemRow,
  createList,
  createMessageFeed,
  createStateCard,
  type FeedChip,
  type FeedItemConfig,
  type ImpFeed,
  type ImpList,
  type ImpMessageFeed,
  type ImpRow,
} from '@imp/components';
import { propose } from '@imp/doors';
import { animateEnter, animateHeight } from '@imp/motion';
import {
  buildMentionCandidates,
  buildSlackIndex as buildChannelIndex,
  buildTagCandidates,
  displayChannel,
  extractPostDisplay,
  isValidChannelName,
  normalizeChannelName,
} from './channels_index';
import { renderFeedBanner, renderPostLive, renderThreadLive } from './channel_live';
import { renderPostAttachments, renderRichPostBody } from './channel_markdown';
import {
  CHANNEL_DOORS,
  CHANNEL_PAGE_SIZE,
  THREAD_PAGE_SIZE,
  bindFeedPin,
  channelFeedKey,
  collectChannelPostIds,
  computeFeedWindow,
  consumeArrivalHighlight,
  countChannelUnread,
  getFeedPageState,
  getOtherReaders,
  hydrateFeedLatest,
  isHumanMentioned,
  isNodeReadByHuman,
  isOptimisticId,
  loadOlderFeedPage,
  markNodesRead,
  mergeFeedState,
  refreshFeedLatest,
  rememberChannelRoots,
  resolvePostId,
  setFeedRefreshing,
  stablePostKey,
  submitChannelPost,
  syncChannelUnreads,
  threadFeedKey,
  trackFeedArrivals,
  unbindFeedPin,
  withOptimisticState,
} from './channel_store';
import { channelsHost } from './types';

export { CHANNEL_DOORS };

function I() {
  return channelsHost();
}
const CSS_ID = 'imp-channel-views-css';
const REPLY_GROUP_WINDOW_MS = 5 * 60 * 1000;
const INITIAL_SYNC_FEED_POSTS = 10;
const INITIAL_SYNC_THREAD_POSTS = 25;
const FEED_HYDRATE_CHUNK_SIZE = 8;

/** Inject channel widget scoped CSS into the document head once. */
export function ensureChannelViewStyles(): void {
  if (typeof document === 'undefined' || !document.head || document.getElementById(CSS_ID)) return;
  const css = document.createElement('style');
  css.id = CSS_ID;
  css.textContent = `@layer widgets {
      @keyframes w-ch-arrival {
        0% { background-color: color-mix(in oklch, var(--accent) 15%, transparent); }
        100% { background-color: transparent; }
      }
      .w-ch-sidebar, .w-ch-feed, .w-ch-thread {
        display: flex; flex-direction: column; gap: 4px; min-height: 0; height: 100%;
      }
      .w-ch-sidebar { gap: 6px; }
      .w-slack-ch-hdr {
        display: flex; align-items: center; justify-content: space-between; gap: 6px;
        font-size: var(--imp-fs-xs); font-weight: 700; text-transform: uppercase;
        letter-spacing: 0.04em; color: var(--muted); flex-shrink: 0;
      }
      .w-ch-hdr-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
      .w-ch-add-btn, .w-ch-thread-close {
        display: inline-flex; align-items: center; justify-content: center;
        min-width: 24px; min-height: 24px; padding: 2px 6px; border-radius: 6px;
        border: 1px solid transparent; background: transparent; color: var(--muted);
        cursor: pointer; font-size: 15px; font-weight: 600; line-height: 1; flex-shrink: 0;
        transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease),
          color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
      }
      .w-ch-thread-close { min-width: 28px; min-height: 28px; }
      .w-ch-mark-read-btn {
        font-size: 10px; font-weight: 600; padding: 1px 7px; min-height: 0; border-radius: 999px;
        border: 1px solid var(--imp-hairline-strong, var(--bd));
        background: var(--imp-surface-high, var(--surface)); color: var(--muted);
        cursor: pointer; line-height: 16px; white-space: nowrap; flex-shrink: 0;
        transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease),
          color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
      }
      .w-ch-mark-read-btn.hidden, .w-ch-form.hidden { display: none; }
      .w-ch-form {
        display: flex; gap: 4px; align-items: center; padding: 4px 0 6px;
        border-bottom: 1px solid var(--imp-hairline, var(--bd)); flex-shrink: 0;
      }
      .w-ch-form input { flex: 1; min-width: 0; font-size: 12px; font-family: ui-monospace, monospace; }
      .w-ch-form button { flex-shrink: 0; font-size: 12px; font-weight: 600; }
      .w-ch-list { flex: 1 1 auto; min-height: 0; overflow-y: auto; gap: 2px; }
      .w-ch-list .imp-row {
        border: 0; border-radius: 7px; padding: 0; background: transparent;
        transition: background-color var(--imp-dur-fast, 140ms) var(--imp-ease-out, ease);
      }
      .w-ch-list .imp-row-surface { padding: 4px 8px; border: 0; background: transparent; }
      .w-ch-list .imp-row.selected {
        background: var(--imp-state-selected, var(--imp-accent-container, var(--soft)));
        box-shadow: none;
      }
      .w-ch-list .imp-row-trigger {
        min-height: 22px; padding: 0; border: 0; background: transparent;
        font-size: 12px; color: var(--fg); flex: 1 1 auto; justify-content: flex-start;
      }
      .w-ch-list .imp-row-trigger:active:not(:disabled),
      .w-ch-list .imp-row:active { transform: none; }
      .w-ch-list .imp-row:not(.selected):active { background: var(--imp-state-press, var(--soft)); }
      .w-ch-list .imp-row-title {
        font-weight: 500; font-size: 12px; background: transparent; padding: 0;
        overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
      }
      .w-ch-list .imp-row.selected .imp-row-title { font-weight: 600; }
      .w-ch-list .imp-row.is-unread .imp-row-title { font-weight: 700; color: var(--fg); }
      .w-ch-count {
        font-size: var(--imp-fs-2xs, 11px); padding: 1px 6px; min-width: 22px; text-align: center;
        border-radius: 999px; color: var(--muted); flex-shrink: 0; font-family: ui-monospace, monospace;
        font-variant-numeric: tabular-nums; line-height: 1.3;
      }
      .w-ch-count.has-unread {
        background: var(--accent); color: var(--accent-fg); font-weight: 700;
      }

      .w-slack-feed-hdr, .w-slack-thread-hdr {
        display: flex; align-items: center; justify-content: space-between; gap: 8px;
        padding-bottom: 4px; border-bottom: 1px solid var(--imp-hairline, var(--bd));
        flex-shrink: 0; min-width: 0;
      }
      .w-slack-hdr-left { display: flex; align-items: center; gap: 6px; min-width: 0; flex: 1; }
      .w-ch-hdr-end { display: flex; align-items: center; gap: 6px; flex: 0 0 auto; }
      .w-slack-back {
        display: none; align-items: center; gap: 4px; font-size: 12px; font-weight: 600;
        padding: 2px 8px; min-height: 24px; flex-shrink: 0; touch-action: manipulation;
      }
      body.is-slack-mobile-nav .w-slack-back { display: inline-flex; }
      .w-ch-title {
        font-weight: 700; font-size: 13px; color: var(--fg); font-family: ui-monospace, monospace;
        overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0;
      }

      .w-ch-mf { container-type: inline-size; }
      .w-ch-mf .imp-feed-item { padding: 2px 8px; gap: 2px; }
      .w-ch-mf .imp-feed-item[data-feed-sig^="stub:"] { min-height: 64px; }
      .w-ch-mf .imp-feed-hdr { min-height: 20px; flex-wrap: wrap; row-gap: 2px; min-width: 0; }
      .w-ch-mf .imp-feed-author { min-width: 0; max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 0 1 auto; }
      .w-ch-mf .imp-feed-role, .w-ch-mf .imp-feed-time { flex: 0 0 auto; white-space: nowrap; }
      .w-ch-mf button.imp-feed-author { min-height: 0; padding: 0; }
      .w-ch-mf .imp-feed-avatar { width: 20px; height: 20px; font-size: 10px; }
      .w-ch-mf .imp-feed-reply-btn { min-height: 18px; padding: 0 6px; }
      .w-ch-mf .imp-feed-foot { margin-top: 0; min-height: 18px; }
      .w-ch-mf .imp-feed-item.is-grouped { padding-top: 1px; padding-bottom: 4px; padding-left: 31px; }
      .w-ch-mf .imp-feed-item.has-next-grouped { padding-bottom: 1px; border-bottom-color: transparent; }
      .w-ch-mf .imp-feed-item.is-newly-arrived { animation: w-ch-arrival 1.1s var(--imp-ease-out, ease); }
      .w-ch-mf .imp-feed-chips { flex-wrap: wrap; max-width: 100%; overflow: hidden; }
      .w-ch-mf .imp-feed-trailing { margin-left: auto; max-width: 100%; flex: 0 0 auto; }
      .w-ch-mf .imp-feed-body, .w-ch-mf .imp-md-body { font-size: 13px; line-height: 1.38; gap: 2px; }
      .w-ch-mf .imp-feed-reply-btn {
        min-height: 20px; padding: 1px 7px; line-height: 1.25;
        background: transparent; border-color: transparent; color: var(--accent);
      }
      .w-ch-mf .imp-feed-reply-btn.has-unread {
        border-color: color-mix(in oklch, var(--accent) 40%, transparent);
        background: var(--imp-accent-container, var(--soft));
        color: var(--imp-on-accent-container, var(--accent));
      }
      .w-ch-mf .imp-feed-reply-btn.is-empty { color: var(--muted); padding: 1px 5px; }
      .w-ch-hdr-trailing {
        display: inline-flex; align-items: center; justify-content: flex-end;
        gap: 5px; min-width: 0; max-width: 100%; flex: 0 1 auto;
      }
      .w-ch-post-live-slot {
        display: inline-flex; align-items: center; gap: 4px; min-width: 0; max-width: 190px;
        flex: 0 1 auto; overflow: hidden;
      }
      .w-ch-post-live-slot:empty { display: none; }
      .w-ch-reply-author {
        appearance: none; background: transparent; border: 0; padding: 0 3px; min-height: 0;
        border-radius: 4px; font: inherit; font-size: var(--imp-fs-xs); font-weight: 600;
        line-height: 1.25; color: var(--fg); cursor: pointer; touch-action: manipulation;
      }
      .w-ch-thread-root-feed { overflow: visible; }
      .w-ch-thread-root-feed .imp-feed-item {
        padding: 5px 8px; border-radius: 0;
        border-bottom: 1px solid var(--imp-hairline, var(--bd));
        background: var(--imp-surface-low, var(--soft));
      }
      .w-ch-thread-sep {
        display: flex; align-items: center; gap: 6px; font-size: 10px; font-weight: 600;
        color: var(--muted); text-transform: uppercase; letter-spacing: 0.04em; padding: 4px 8px 2px;
      }
      .w-ch-thread-sep::after { content: ''; flex: 1; height: 1px; background: var(--imp-hairline, var(--bd)); }
      .w-ch-seen-meta {
        font-size: 10px; color: var(--muted); font-family: ui-monospace, monospace;
      }

      .w-ch-composer-dock {
        container-type: inline-size;
        flex-shrink: 0;
        padding: 6px 2px var(--imp-composer-dock-bottom, max(12px, calc(env(safe-area-inset-bottom, 0px) + 8px)));
      }
      .w-ch-composer-dock .imp-composer-editor:empty::before {
        display: block;
        white-space: nowrap;
        overflow: hidden;
        text-overflow: ellipsis;
        max-width: 100%;
      }
      .w-ch-composer-dock .imp-composer-input:placeholder-shown {
        text-overflow: ellipsis;
      }
      @container (max-width: 340px) {
        .w-ch-composer-dock .imp-cmp-main-row { flex-wrap: wrap; }
        .w-ch-composer-dock .imp-composer-input { flex: 1 1 100%; width: 100%; order: 1; }
        .w-ch-composer-dock .imp-cmp-more-btn { order: 2; }
        .w-ch-composer-dock .imp-cmp-row-end { order: 2; margin-left: auto; }
      }
      @media (min-width: 769px) {
        .w-ch-composer-dock {
          padding: 8px 10px var(--imp-composer-dock-bottom, max(12px, calc(env(safe-area-inset-bottom, 0px) + 8px)));
        }
      }
      @media (hover: hover) and (pointer: fine) {
        .w-ch-list .imp-row:not(.selected):hover,
        .w-ch-add-btn:hover,
        .w-ch-mark-read-btn:hover,
        .w-ch-thread-close:hover,
        .w-ch-reply-author:hover,
        .w-ch-mf .imp-feed-reply-btn:hover {
          background: var(--imp-state-hover, var(--soft)); color: var(--fg);
        }
        .w-ch-reply-author:hover,
        .w-ch-mf .imp-feed-reply-btn:hover { color: var(--accent); }
      }
      @media (max-width: 768px) {
        .w-ch-form input { font-size: 16px; }
        .w-ch-feed, .w-ch-thread { padding: 0 4px; box-sizing: border-box; }
        .w-ch-mf .imp-feed-item { padding: 4px 6px; }
        .w-ch-thread-root-feed .imp-feed-item { padding: 5px 6px; }
        .w-ch-thread-sep { padding: 3px 6px 2px; }
      }
      @media (pointer: coarse) {
        .w-slack-back { min-width: 44px; min-height: 44px; padding: 6px 10px; }
        .w-ch-add-btn, .w-ch-thread-close, .w-ch-composer-dock .imp-cmp-fmt-btn {
          min-width: 44px; min-height: 44px;
        }
        .w-ch-list .imp-row-surface { min-height: 44px; display: flex; align-items: center; }
        .w-ch-list .imp-row-top { flex: 1 1 auto; }
      }
      @media (prefers-reduced-motion: reduce) {
        .w-ch-list .imp-row, .w-ch-add-btn, .w-ch-mark-read-btn, .w-ch-thread-close,
        .w-ch-mf .imp-feed-item.is-newly-arrived { transition: none; animation: none; }
      }
    }
    body.is-slack-mobile-nav .w-ch-mf .imp-feed-hdr button { min-height: 0; }
    body.is-slack-mobile-nav .w-ch-mf .imp-feed-foot button { min-height: 18px; }
    body:not(.is-slack-mobile-nav) #stage .split-child:has(> .pane[data-pane-kind="thread"] [data-thread-collapsed="1"]),
    body:not(.is-slack-mobile-nav) #stage .fold-child:has(> .pane[data-pane-kind="thread"] [data-thread-collapsed="1"]),
    body:not(.is-slack-mobile-nav) #stage .gutter:has(+ .split-child > .pane[data-pane-kind="thread"] [data-thread-collapsed="1"]),
    body:not(.is-slack-mobile-nav) #stage .gutter:has(+ .fold-child > .pane[data-pane-kind="thread"] [data-thread-collapsed="1"]),
    body:not(.is-slack-mobile-nav) #stage[data-viewport-mode="fold"] .fold-child:has(> .pane[data-pane-kind="thread"] [data-thread-empty="1"]),
    body:not(.is-slack-mobile-nav) #stage[data-viewport-mode="fold"] .gutter:has(+ .fold-child > .pane[data-pane-kind="thread"] [data-thread-empty="1"]) {
      display: none;
    }`;
  document.head.appendChild(css);
}

// --- Selection, URL/view-state hydration & navigation ---

interface ViewStateBridge {
  read?: () => {
    channelTag?: string | null;
    threadRootId?: string | null;
    desktopThreadCollapsed?: boolean;
  } | null;
  patch?: (patch: Record<string, unknown>) => void;
  urlParams?: () => { channel?: string; thread?: string };
}

function viewStateBridge(): ViewStateBridge | undefined {
  return (globalThis as unknown as { IMP_VIEW_STATE?: ViewStateBridge }).IMP_VIEW_STATE;
}

let activeChannelTag = 'general';
let activeThreadRootId: string | null = null;
let desktopThreadCollapsed = false;
let hydratedInitialViewState = false;
let pendingSelectionOps = 0;
const lastObservedSpecByPane = new Map<string, string>();

function hydrateInitialViewSelectionOnce(): void {
  if (hydratedInitialViewState) return;
  hydratedInitialViewState = true;
  const bridge = viewStateBridge();
  const urlParams = bridge?.urlParams?.();
  const persisted = bridge?.read?.();
  const ch =
    normalizeChannelName(urlParams?.channel || '') ||
    normalizeChannelName(persisted?.channelTag || '');
  if (ch) activeChannelTag = ch;
  const tr =
    (typeof urlParams?.thread === 'string' && urlParams.thread.trim()) ||
    (typeof persisted?.threadRootId === 'string' && persisted.threadRootId.trim()) ||
    null;
  if (tr) activeThreadRootId = tr;
  if (typeof persisted?.desktopThreadCollapsed === 'boolean') {
    desktopThreadCollapsed = persisted.desktopThreadCollapsed && !activeThreadRootId;
  }
}

function syncSelectionFromPane(
  pane: TmuxPane,
  st: StoreState,
  paneRole: 'channels' | 'channel-feed' | 'thread',
): void {
  hydrateInitialViewSelectionOnce();
  const specCh =
    pane.spec && typeof pane.spec.channel_tag === 'string'
      ? normalizeChannelName(pane.spec.channel_tag)
      : '';
  const rawSpecRoot =
    pane.spec && typeof pane.spec.thread_root_id === 'string' && pane.spec.thread_root_id.trim()
      ? pane.spec.thread_root_id.trim()
      : null;
  const specRoot = rawSpecRoot ? resolvePostId(rawSpecRoot) : null;
  const specKey = `${specCh}|${specRoot || ''}`;
  const prevKey = lastObservedSpecByPane.get(pane.id);
  if (pendingSelectionOps > 0) {
    if (specCh || specRoot !== null || prevKey === undefined) {
      lastObservedSpecByPane.set(pane.id, specKey);
    }
  } else if (specKey !== prevKey && (specCh || specRoot !== null)) {
    lastObservedSpecByPane.set(pane.id, specKey);
    const switchedChannel = Boolean(specCh && specCh !== activeChannelTag);
    const clearedThread = Boolean(paneRole === 'thread' && prevKey && !prevKey.endsWith('|'));
    if (specCh) activeChannelTag = specCh;
    if (specRoot !== null || switchedChannel || clearedThread) {
      activeThreadRootId = specRoot;
      if (specRoot !== null) desktopThreadCollapsed = false;
    }
  } else if (prevKey === undefined) {
    lastObservedSpecByPane.set(pane.id, specKey);
  }
  st.channel_tag = activeChannelTag;
  st.thread_root_id = activeThreadRootId;
}

let hasAnyChannelPrevFlex = false;

function syncDesktopThreadCollapseFlex(): void {
  if (typeof document === 'undefined') return;
  const mobileNav = document.body.classList.contains('is-slack-mobile-nav');
  if (mobileNav && !hasAnyChannelPrevFlex) return;
  const stage = document.getElementById('stage');
  if (!stage) return;
  const isFold = stage.dataset.viewportMode === 'fold';
  if (!hasAnyChannelPrevFlex && !desktopThreadCollapsed && !isFold) return;
  let nextHasPrevFlex = false;
  for (const feedPane of Array.from(
    stage.querySelectorAll<HTMLElement>('.pane[data-pane-kind="channel-feed"]'),
  )) {
    const feedSplit = feedPane.closest<HTMLElement>('.split-child, .fold-child');
    if (!feedSplit) continue;
    const gutter = feedSplit.nextElementSibling;
    const threadSplit = gutter?.classList.contains('gutter') ? gutter.nextElementSibling : null;
    const collapsed =
      !mobileNav &&
      Boolean(
        threadSplit?.querySelector(
          isFold
            ? ':scope > .pane[data-pane-kind="thread"] [data-thread-collapsed="1"], :scope > .pane[data-pane-kind="thread"] [data-thread-empty="1"]'
            : ':scope > .pane[data-pane-kind="thread"] [data-thread-collapsed="1"]',
        ),
      );
    if (collapsed) {
      if (!('channelPrevFlex' in feedSplit.dataset)) {
        feedSplit.dataset.channelPrevFlex = feedSplit.style.flex || '';
      }
      feedSplit.style.flex = '1 1 0%';
      nextHasPrevFlex = true;
    } else if ('channelPrevFlex' in feedSplit.dataset) {
      feedSplit.style.flex = feedSplit.dataset.channelPrevFlex || '';
      delete feedSplit.dataset.channelPrevFlex;
    }
  }
  hasAnyChannelPrevFlex = nextHasPrevFlex;
}

async function selectChannel(
  ctx: TmuxWidgetContext,
  paneId: string,
  channelTag: string,
): Promise<void> {
  const clean = normalizeChannelName(channelTag) || 'general';
  activeChannelTag = clean;
  activeThreadRootId = null;
  const st = I().state();
  st.channel_tag = clean;
  st.thread_root_id = null;
  I().rerender?.();
  pendingSelectionOps++;
  try {
    await ctx.emit(
      'pane.select',
      { window: ctx.win?.id, pane: paneId, channel_tag: clean, thread_root_id: null },
      10,
    );
  } finally {
    pendingSelectionOps = Math.max(0, pendingSelectionOps - 1);
  }
}

async function ensureThreadPaneVisible(
  ctx: TmuxWidgetContext,
  fromPaneId: string,
  channelTag: string,
  rootId: string,
): Promise<void> {
  const existing = document.querySelector<HTMLElement>('#stage .pane[data-pane-kind="thread"]');
  if (existing) {
    if (existing.classList.contains('is-collapsed')) {
      existing.querySelector<HTMLButtonElement>('[data-action="pane-collapse"]')?.click();
    }
    return;
  }
  const panes = I().extractPanes(ctx.win?.root as Record<string, unknown> | undefined);
  if (panes.some((p) => p.kind === 'thread')) return;
  const srcPane = panes.find((p) => p.id === fromPaneId);
  const rawChrome = srcPane?.spec?.chrome ?? ctx.win?.params?.chrome;
  const inheritedChrome: TmuxChromeMode | undefined =
    rawChrome === 'none' || rawChrome === 'window' || rawChrome === 'pane' ? rawChrome : undefined;
  const nextSpec: Record<string, unknown> = {
    channel_tag: channelTag,
    thread_root_id: rootId,
  };
  if (inheritedChrome) {
    nextSpec.chrome = inheritedChrome;
    if (inheritedChrome !== 'pane') nextSpec.surface = 'high';
  }
  await ctx.runCmd({
    cmd: 'split-window',
    target: fromPaneId,
    dir: 'horizontal',
    ratio: 0.6,
    pane_kind: 'thread',
    pane_title: 'Thread',
    pane_spec: nextSpec,
  });
}

async function selectThreadRoot(
  ctx: TmuxWidgetContext,
  paneId: string,
  channelTag: string,
  rootId: string | null,
  collapseDesktop = false,
): Promise<void> {
  const clean = normalizeChannelName(channelTag) || activeChannelTag;
  activeChannelTag = clean;
  activeThreadRootId = rootId;
  if (rootId) desktopThreadCollapsed = false;
  else if (collapseDesktop) desktopThreadCollapsed = true;
  viewStateBridge()?.patch?.({ desktopThreadCollapsed });
  const st = I().state();
  st.channel_tag = clean;
  st.thread_root_id = rootId;
  const isMobileNav =
    !ctx.closePopup &&
    typeof document !== 'undefined' &&
    document.body.classList.contains('is-slack-mobile-nav');
  const resolvedRoot = rootId ? resolvePostId(rootId) : null;
  if (resolvedRoot && isOptimisticId(resolvedRoot)) {
    I().rerender?.();
    return;
  }
  pendingSelectionOps++;
  try {
    const panes = I().extractPanes(ctx.win?.root as Record<string, unknown> | undefined);
    const threadPane = resolvedRoot ? panes.find((p) => p.kind === 'thread') : null;
    if (!isMobileNav) {
      I().rerender?.();
    }
    if (resolvedRoot && (!isMobileNav || !threadPane)) {
      await ensureThreadPaneVisible(ctx, paneId, clean, resolvedRoot);
    }
    await ctx.emit(
      'pane.select',
      { window: ctx.win?.id, pane: paneId, channel_tag: clean, thread_root_id: resolvedRoot },
      10,
    );
  } finally {
    pendingSelectionOps = Math.max(0, pendingSelectionOps - 1);
  }
}

async function navigateToChannels(
  ctx: TmuxWidgetContext,
  paneId: string,
  channelTag: string,
): Promise<void> {
  await ctx.emit(
    'pane.select',
    {
      window: ctx.win?.id,
      pane: paneId,
      slack_view: 'channels',
      channel_tag: normalizeChannelName(channelTag) || activeChannelTag,
      thread_root_id: null,
    },
    10,
  );
}

async function navigateBackFromThread(
  ctx: TmuxWidgetContext,
  paneId: string,
  channelTag: string,
): Promise<void> {
  const clean = normalizeChannelName(channelTag) || activeChannelTag;
  const trail = I().navTrail?.() || [];
  if (
    trail.length >= 2 &&
    trail[trail.length - 1]?.windowId === ctx.win?.id &&
    trail[trail.length - 1]?.focusThreadRootId &&
    trail[trail.length - 2]?.windowId === ctx.win?.id &&
    !trail[trail.length - 2]?.focusThreadRootId &&
    I().navBack
  ) {
    await I().navBack!();
    return;
  }
  await ctx.emit(
    'pane.select',
    {
      window: ctx.win?.id,
      pane: paneId,
      slack_view: 'channel-feed',
      channel_tag: clean,
      thread_root_id: null,
    },
    10,
  );
}

function resolveAuthorMeta(
  author: string,
  st: StoreState,
): { initials: string; avatarKind: 'agent' | 'human'; role?: string } {
  const clean = String(author || 'human').trim() || 'human';
  const agent = (st.agents || []).find((a) => a.id === clean || a.name === clean);
  const isAgent =
    Boolean(agent) ||
    (clean !== 'human' &&
      clean !== 'user' &&
      /^(lead|worker|reviewer|agent|system)/i.test(clean));
  const roleRaw = agent ? I().agentRole(agent) || 'agent' : isAgent ? 'agent' : '';
  const roleLower = roleRaw ? String(roleRaw).toLowerCase() : '';
  const parts = clean.split(/[-_.\s]+/).filter(Boolean);
  let initials = clean.slice(0, 1).toUpperCase();
  if (parts.length >= 2) {
    initials = `${parts[0][0]}${parts[1][0]}`.toUpperCase();
  } else {
    const numMatch = clean.match(/(\d+)$/);
    if (numMatch) initials = `${clean[0]}${numMatch[1].slice(-1)}`.toUpperCase();
  }
  return {
    initials,
    avatarKind: isAgent ? 'agent' : 'human',
    role: roleLower && roleLower !== clean.toLowerCase() ? roleLower : undefined,
  };
}

function resolveAgentLinkId(raw: string, st: StoreState): string {
  let clean = String(raw || '').trim().replace(/^@/, '').trim();
  const agents = st.agents || [];
  if (clean.startsWith('role:')) {
    const wantRole = clean.slice(5).trim().toLowerCase();
    const byRole = agents.find((a) => (I().agentRole(a) || '').toLowerCase() === wantRole);
    if (byRole?.id) return byRole.id;
    const byId = agents.find(
      (a) =>
        a.id.toLowerCase() === wantRole || String(a.name || '').toLowerCase() === wantRole,
    );
    return byId?.id || wantRole || 'lead';
  }
  if (clean.startsWith('agent:')) clean = clean.slice(6).trim();
  const exact = agents.find(
    (a) => a.id === clean || a.name === clean || (a.handles || []).includes(clean),
  );
  if (exact?.id) return exact.id;
  const roleMatch = agents.find(
    (a) => (I().agentRole(a) || '').toLowerCase() === clean.toLowerCase(),
  );
  if (roleMatch?.id && clean !== 'human' && clean !== 'user') return roleMatch.id;
  return clean || 'human';
}

async function selectAgentDetail(ctx: TmuxWidgetContext, rawAgent: string): Promise<void> {
  const agentId = resolveAgentLinkId(rawAgent, I().state());
  if (!agentId) return;
  const tmuxState = I().tmuxState?.()?.state;
  const activeSess =
    tmuxState?.sessions?.find((s) => s.id === tmuxState.active_session) ||
    ctx.sess ||
    tmuxState?.sessions?.[0];
  let target: { winId: string; paneId: string } | null = null;
  let fallback: { winId: string; paneId: string } | null = null;
  for (const w of activeSess?.windows || []) {
    const panes = I().extractPanes(w.root as Record<string, unknown> | undefined);
    const detail = panes.find((p) => p.kind === 'agent-detail');
    if (detail) {
      target = { winId: w.id, paneId: detail.id };
      break;
    }
    if (!fallback) {
      const mgr = panes.find((p) => p.kind === 'agent-manager' || p.kind === 'agents');
      if (mgr) fallback = { winId: w.id, paneId: mgr.id };
    }
  }
  const picked = target || fallback;
  if (picked) {
    if (ctx.win?.id !== picked.winId) {
      await ctx.runCmd({ cmd: 'select-window', target: picked.winId });
    }
    await ctx.runCmd({ cmd: 'select-pane', target: picked.paneId });
    await ctx.emit(
      'pane.select',
      { window: picked.winId, pane: picked.paneId, agent_id: agentId },
      10,
    );
    return;
  }
  if (typeof I().popup === 'function') {
    await I().popup?.('agent-detail', `@${agentId}`, { agent_id: agentId });
  }
}

function onSettledTempRoot(tempId: string, realId: string): void {
  if (activeThreadRootId === tempId) {
    activeThreadRootId = realId;
    I().state().thread_root_id = realId;
  }
}

function decorateContainingPane(body: HTMLElement, win?: TmuxWindowRef): void {
  const paneEl = body.closest<HTMLElement>('.pane[data-pane-id]');
  if (paneEl) I().decorateFeedbackPanes?.(paneEl, win);
}

function hashText(text: string): string {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return `${text.length}:${(h >>> 0).toString(36)}`;
}

function makeComposerConfig(opts: {
  placeholder: string;
  draftKey: string;
  onSubmit: (
    trimmed: string,
    raw: string,
    attachments?: ComposerPendingAttachment[],
  ) => Promise<boolean>;
}): ComposerConfig {
  return {
    rich: true,
    placeholder: opts.placeholder,
    submitLabel: 'Send',
    draftKey: opts.draftKey,
    getMentions: () => buildMentionCandidates(I().state()),
    getTags: () => {
      const cur = I().state();
      return buildTagCandidates(buildChannelIndex(cur, activeChannelTag), cur);
    },
    onSubmit: opts.onSubmit,
  };
}

// --- Shared Post -> `FeedItemConfig` mapper (serves channel-feed & thread) ---

interface PostFeedItemOptions {
  mode: 'channel-root' | 'thread-root' | 'thread-reply';
  node: StoreNode;
  channel: string;
  state: StoreState;
  idx: SlackIndexData;
  existingSig?: string;
  liveSlot?: HTMLElement;
  grouped?: boolean;
  hasNextGrouped?: boolean;
  stubOnly?: boolean;
  onSelectChannel: (tag: string) => void;
  onSelectAgent: (agent: string) => void;
  onOpenThread?: () => void;
}

function buildPostFeedItem(opts: PostFeedItemOptions): FeedItemConfig {
  const { node, channel, state, idx, mode, onSelectChannel, onSelectAgent, onOpenThread } = opts;
  const d = extractPostDisplay(node);
  const meta = resolveAuthorMeta(d.author, state);
  const isOpt = isOptimisticId(node.id);
  const isSelfUnread = !isOpt && !isNodeReadByHuman(idx, node.id, state);
  const otherReaders = opts.stubOnly ? [] : getOtherReaders(idx, node.id, state);
  const timeText = isOpt ? 'Sending…' : d.ts ? I().relTime(d.ts) : node.id;

  const isChannelRoot = mode === 'channel-root';
  const replies = isChannelRoot ? idx.repliesByRoot.get(node.id) || [] : [];
  const unreadReplies =
    isChannelRoot && !isOpt && !opts.stubOnly
      ? replies.filter((r) => !isNodeReadByHuman(idx, r.id, state)).length
      : 0;
  const isUnread = isChannelRoot
    ? isSelfUnread || unreadReplies > 0
    : mode === 'thread-reply' && isSelfUnread;
  const key = stablePostKey(node.id);
  const dataset: Record<string, string> =
    mode === 'channel-root'
      ? {
          postId: node.id,
          unread: isUnread ? '1' : '0',
          readByHuman: isSelfUnread ? '0' : '1',
        }
      : mode === 'thread-root'
        ? {
            rootPost: node.id,
            readByHuman: isSelfUnread ? '0' : '1',
          }
        : {
            replyId: node.id,
            readByHuman: isSelfUnread ? '0' : '1',
          };

  if (opts.stubOnly) {
    const stubSig = `stub:${mode}:${channel}:${node.id}:${isUnread ? '1' : '0'}:${opts.grouped ? '1' : '0'}:${replies.length}:${node.updated_at || node.created_at || 0}`;
    return {
      key,
      author: d.author,
      avatarText: meta.initials,
      avatarKind: meta.avatarKind,
      role: meta.role,
      timestampText: opts.grouped ? undefined : timeText,
      grouped: opts.grouped,
      hasNextGrouped: opts.hasNextGrouped,
      selected: isChannelRoot && activeThreadRootId === node.id,
      unread: isUnread,
      optimistic: isOpt,
      dataset,
      signature: stubSig,
      body: null,
      onClick:
        isChannelRoot && onOpenThread
          ? () => {
              const sel =
                typeof globalThis.getSelection === 'function' ? globalThis.getSelection() : null;
              if (sel && !sel.isCollapsed && sel.toString().trim().length > 0) return;
              onOpenThread();
            }
          : undefined,
    };
  }

  const lastReply = replies.length > 0 ? replies[replies.length - 1] : null;
  const lastReplyDisplay = lastReply ? extractPostDisplay(lastReply) : null;
  const lastReplyTime = lastReplyDisplay?.ts ? I().relTime(lastReplyDisplay.ts) : '';

  const ntags = isChannelRoot
    ? (idx.tagsByNode.get(node.id) || []).filter((t) => t !== channel).slice(0, 4)
    : [];
  const allMentions = isChannelRoot ? idx.mentionsByNode.get(node.id) || [] : [];
  const mentions = allMentions.slice(0, 4);
  const isMentioned = isChannelRoot && isHumanMentioned(allMentions, state);
  const attSig = d.attachments.map((a) => `${a.id}:${a.url}:${a.filename}`).join(',');
  const sig = [
    mode,
    channel,
    isOpt ? '1' : '0',
    isUnread ? '1' : '0',
    isMentioned ? '1' : '0',
    unreadReplies,
    opts.grouped ? '1' : '0',
    node.updated_at || node.created_at || 0,
    d.author,
    meta.role || '',
    d.title,
    hashText(d.text),
    attSig,
    replies.length,
    lastReply?.id || '',
    lastReplyDisplay?.author || '',
    ntags.join(','),
    mentions.join(','),
    otherReaders.join(','),
  ].join('\n');

  const baseItem: FeedItemConfig = {
    key,
    author: d.author,
    avatarText: meta.initials,
    avatarKind: meta.avatarKind,
    role: meta.role,
    timestampText: opts.grouped ? undefined : timeText,
    timestampTitle: d.ts ? new Date(d.ts).toLocaleString() : undefined,
    unreadReplyCount: isChannelRoot && replies.length > 0 ? unreadReplies : undefined,
    replyMeta: isChannelRoot && replies.length > 0 ? lastReplyTime || undefined : undefined,
    headerTitle:
      otherReaders.length > 0
        ? `Seen by ${otherReaders.map((r) => `@${r}`).join(', ')}`
        : undefined,
    onAuthorClick: () => onSelectAgent(d.author),
    grouped: opts.grouped,
    hasNextGrouped: opts.hasNextGrouped,
    selected: isChannelRoot && activeThreadRootId === node.id,
    unread: isUnread,
    unreadTitle:
      unreadReplies > 0
        ? `${unreadReplies} unread repl${unreadReplies === 1 ? 'y' : 'ies'}`
        : isUnread
          ? 'Unread'
          : undefined,
    mentioned: isMentioned,
    optimistic: isOpt,
    className: mode === 'thread-root' ? 'w-slack-thread-root' : undefined,
    dataset,
    signature: sig,
    onClick:
      isChannelRoot && onOpenThread
        ? () => {
            const sel =
              typeof globalThis.getSelection === 'function' ? globalThis.getSelection() : null;
            if (sel && !sel.isCollapsed && sel.toString().trim().length > 0) return;
            onOpenThread();
          }
        : undefined,
  };

  if (opts.existingSig === sig) {
    return baseItem;
  }

  const chips: FeedChip[] = [];
  for (const tg of ntags) {
    chips.push({
      label: displayChannel(tg),
      tone: 'neutral',
      ariaLabel: `Switch to ${displayChannel(tg)}`,
      onClick: () => onSelectChannel(tg),
    });
  }
  for (const mh of mentions) {
    const disp = mh.startsWith('agent:') ? `@${mh.slice(6)}` : `@${mh}`;
    chips.push({
      label: disp,
      tone: 'accent',
      ariaLabel: `Open agent detail for ${disp}`,
      onClick: () => onSelectAgent(mh),
    });
  }

  let trailing: Node | null = null;
  if (isChannelRoot) {
    const wrap = I().el('span', { class: 'w-ch-hdr-trailing' });
    if (opts.liveSlot) wrap.appendChild(opts.liveSlot);
    if (replies.length === 0 && onOpenThread) {
      const replyBtn = I().el(
        'button',
        {
          type: 'button',
          class: 'imp-feed-reply-btn is-empty',
          'data-feed-reply-btn': '1',
          'data-action': 'open-thread',
          'data-root-id': node.id,
        },
        'Reply',
      );
      replyBtn.onclick = (ev: MouseEvent) => {
        ev.stopPropagation();
        onOpenThread();
      };
      wrap.appendChild(replyBtn);
    }
    trailing = wrap;
  }

  let replyPreview: Node | null = null;
  if (isChannelRoot && lastReplyDisplay) {
    const previewTip = lastReplyDisplay.text
      ? `${lastReplyDisplay.author}: ${lastReplyDisplay.text.replace(/\s+/g, ' ').trim().slice(0, 240)}`
      : lastReplyDisplay.author;
    const authorBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-ch-reply-author',
        'data-agent-link': lastReplyDisplay.author,
        'aria-label': `Open agent detail for ${lastReplyDisplay.author}`,
        title: previewTip,
      },
      lastReplyDisplay.author,
    );
    authorBtn.onclick = (ev: MouseEvent) => {
      ev.stopPropagation();
      onSelectAgent(lastReplyDisplay.author);
    };
    replyPreview = authorBtn;
  }

  const footer =
    mode === 'thread-root' && otherReaders.length > 0
      ? I().el(
          'span',
          { class: 'w-ch-seen-meta' },
          `seen ${otherReaders.map((r) => `@${r}`).join(', ')}`,
        )
      : null;

  return {
    ...baseItem,
    chips: chips.length ? chips : undefined,
    title: d.title || undefined,
    body: d.text
      ? renderRichPostBody(d.text, normalizeChannelName, onSelectChannel, onSelectAgent)
      : null,
    attachments: renderPostAttachments(d.attachments),
    trailing,
    replyCount: isChannelRoot && replies.length > 0 ? replies.length : undefined,
    unreadReplyCount: isChannelRoot && replies.length > 0 ? unreadReplies : undefined,
    replyMeta: isChannelRoot && replies.length > 0 ? lastReplyTime || undefined : undefined,
    replyPreview,
    onReplyClick: isChannelRoot && replies.length > 0 ? () => onOpenThread?.() : undefined,
    footer,
  };
}

function readExistingFeedSigs(feedEl: ImpFeed): Map<string, string> {
  const out = new Map<string, string>();
  for (const el of Array.from(
    feedEl.querySelectorAll<HTMLElement>(':scope > article.imp-feed-item[data-feed-key]'),
  )) {
    const key = el.dataset.feedKey;
    const sig = el.dataset.feedSig;
    if (key && sig && el.firstElementChild) out.set(key, sig);
  }
  return out;
}

function findFirstUnreadTransitionKey(
  roots: readonly StoreNode[],
  idx: SlackIndexData,
  st: StoreState,
): string | null {
  let sawRead = false;
  for (const r of roots) {
    if (isOptimisticId(r.id)) continue;
    const read = isNodeReadByHuman(idx, r.id, st);
    if (read) sawRead = true;
    else if (sawRead) return stablePostKey(r.id);
  }
  return null;
}

// --- Left Pane: `channels` (`<imp-list>` + `createItemRow`) ---

interface ChannelRowData {
  name: string;
  rootCount: number;
  unread: number;
  selected: boolean;
}

interface ChannelsMount {
  wrap: HTMLElement;
  body: HTMLElement;
  markAllBtn: HTMLButtonElement;
  list: ImpList<ChannelRowData>;
  rowsByTag: Map<string, ImpRow>;
  storeKey: string;
  paneId: string;
  ctx: TmuxWidgetContext;
  lastListSig?: string;
}

function workingAgentsSig(st: StoreState): string {
  const agents = st.agents;
  if (!Array.isArray(agents) || !agents.length) return '';
  let sig = '';
  const workingIds = new Set<string>();
  for (const a of agents) {
    if (!a || a.offline || a.stale) continue;
    const ls = String(a.live_status || '').toLowerCase();
    const meta = a.meta && typeof a.meta === 'object' ? (a.meta as Record<string, unknown>) : null;
    if (ls === 'working' || meta?.active_turn === true || Boolean(a.working_on)) {
      const aid = String(a.id || '').trim();
      if (aid) workingIds.add(aid);
      sig += `${aid}:${a.working_on || ''}:${ls}:${meta?.active_turn ? 1 : 0}:${String(meta?.phase || '')}:${a.version || 0};`;
    }
  }
  if (!sig) return '';
  const evs = Array.isArray(st.events) ? st.events : [];
  let relCount = 0;
  let relTailSeq = 0;
  for (let i = 0; i < evs.length; i++) {
    const ev = evs[i];
    if (!ev) continue;
    const p = ev.payload && typeof ev.payload === 'object' ? (ev.payload as Record<string, unknown>) : null;
    const raw = String(p?.agent_id || p?.agent || ev.actor || '').trim();
    const actorId = raw.startsWith('agent:') ? raw.slice(6) : raw;
    if (actorId && workingIds.has(actorId)) {
      relCount++;
      relTailSeq = ev.seq || relTailSeq;
    }
  }
  return `${sig}|ev:${relCount}:${relTailSeq}`;
}

const channelsMounts = new WeakMap<HTMLElement, ChannelsMount>();
const warmChannelsMounts = new Map<string, ChannelsMount>();

/** Render the left-pane `channels` list widget (`<imp-list>` + `createItemRow`). */
export function renderChannelsWidget(
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const st = withOptimisticState(I().state());
  syncSelectionFromPane(pane, st, 'channels');
  const storeKey = (st.active_store_id || 'default').trim() || 'default';
  const idx = buildChannelIndex(st, activeChannelTag);
  const unreadMap = syncChannelUnreads(idx, st);
  let totalUnread = 0;
  for (const cnt of unreadMap.values()) totalUnread += cnt;

  let mount = channelsMounts.get(body);
  if (!mount || !body.contains(mount.wrap)) {
    body.dataset.preserveDom = 'channels';
    const warm = claimWarmMount(warmChannelsMounts, storeKey);
    if (warm && warm.storeKey === storeKey) {
      mount = warm;
      mount.body = body;
      mount.paneId = pane.id;
      mount.ctx = ctx;
      body.replaceChildren(mount.wrap);
      channelsMounts.set(body, mount);
    } else {
    const wrap = I().el('div', { class: 'w-ch-sidebar', 'data-widget': 'channels' });
    const hdr = I().el('div', { class: 'w-slack-ch-hdr' }, I().el('span', {}, 'Channels'));
    const actions = I().el('div', { class: 'w-ch-hdr-actions' });
    const markAllBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-ch-mark-read-btn hidden',
        'data-action': 'mark-all-read',
        'aria-label': 'Mark all channels read',
        title: 'Mark all channels read',
      },
      'Mark all read',
    );
    const toggleBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-ch-add-btn',
        'data-action': 'toggle-create-channel',
        'aria-expanded': 'false',
        'aria-label': 'New channel',
        title: 'New channel',
      },
      '+',
    );
    actions.append(markAllBtn, toggleBtn);
    hdr.appendChild(actions);

    const form = I().el('form', {
      class: 'w-ch-form hidden',
      'data-create-channel-form': '1',
    });
    const chIn = I().el('input', {
      type: 'text',
      placeholder: '#new_channel',
      'aria-label': 'New channel tag',
      'data-new-channel-input': '1',
    });
    const addBtn = I().el(
      'button',
      {
        type: 'submit',
        'data-action': 'create-channel',
        'aria-label': 'Create channel',
        title: 'Create channel',
      },
      '+',
    );
    const setCreateOpen = (open: boolean): void => {
      toggleBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
      if (form.isConnected) {
        void animateHeight(form, open, { durationMs: open ? 170 : 140, hiddenClass: 'hidden' });
      } else {
        form.classList.toggle('hidden', !open);
      }
      if (open) chIn.focus();
    };
    toggleBtn.onclick = () => setCreateOpen(toggleBtn.getAttribute('aria-expanded') !== 'true');
    chIn.onkeydown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') {
        ev.stopPropagation();
        setCreateOpen(false);
      }
    };
    let createdMount: ChannelsMount;
    form.onsubmit = async (ev: SubmitEvent) => {
      ev.preventDefault();
      const ch = normalizeChannelName(chIn.value);
      if (!isValidChannelName(ch)) {
        I().toast('Enter a valid #channel_name (letters, digits, -, _, .)', 'warn');
        return;
      }
      addBtn.disabled = true;
      let r: ApiResponse<{ error?: string }>;
      try {
        const outcome = await propose(CHANNEL_DOORS.createChannel, { tag: ch });
        if (!outcome.ok) return;
        r = outcome.value;
      } finally {
        addBtn.disabled = false;
      }
      if (!r.ok) {
        I().toast(r.data?.error || 'Failed to create channel', 'err');
        return;
      }
      const curSt = I().state();
      if (!Array.isArray(curSt.tags)) curSt.tags = [];
      if (!curSt.tags.some((t) => normalizeChannelName(t.name) === ch)) {
        curSt.tags.push({ name: ch, count: 0 });
      }
      chIn.value = '';
      setCreateOpen(false);
      await selectChannel(createdMount.ctx, createdMount.paneId, ch);
      void I().refresh();
    };
    form.append(chIn, addBtn);

    const rowsByTag = new Map<string, ImpRow>();
    const list = createList<ChannelRowData>({
      items: [],
      className: 'w-ch-list',
      ariaLabel: 'Channels',
      gap: 'none',
      getKey: (item) => item.name,
      renderItem: (item) => {
        const countStr =
          item.unread > 0
            ? String(item.unread)
            : item.rootCount > 0
              ? String(item.rootCount)
              : '';
        const countLabel =
          item.unread > 0 ? `${item.unread} unread` : `${item.rootCount} threads`;
        const badge = countStr
          ? I().el(
              'span',
              {
                class: `w-ch-count imp-num${item.unread > 0 ? ' has-unread' : ''}`,
                'aria-label': countLabel,
              },
              countStr,
            )
          : undefined;
        const rowCfg: ItemRowConfig = {
          title: displayChannel(item.name),
          monoTitle: true,
          selected: item.selected,
          pressed: item.selected,
          trailing: badge,
          onClick: () => {
            void selectChannel(createdMount.ctx, createdMount.paneId, item.name);
          },
        };
        const rowSig = `${item.name}|${item.rootCount}|${item.unread}|${item.selected ? '1' : '0'}`;
        let row = rowsByTag.get(item.name);
        if (!row) {
          row = createItemRow(rowCfg);
          rowsByTag.set(item.name, row);
        } else if (row.dataset.channelRowSig !== rowSig) {
          row.config = rowCfg;
        } else {
          return row;
        }
        row.dataset.channelRowSig = rowSig;
        if (row.dataset.channelTag !== item.name) row.dataset.channelTag = item.name;
        row.classList.toggle('is-unread', item.unread > 0);
        row.onclick = (ev: MouseEvent) => {
          if (ev.target instanceof Element && ev.target.closest('button, a, input')) return;
          void selectChannel(createdMount.ctx, createdMount.paneId, item.name);
        };
        if (item.selected) {
          if (row.getAttribute('aria-current') !== 'page') row.setAttribute('aria-current', 'page');
        } else if (row.hasAttribute('aria-current')) {
          row.removeAttribute('aria-current');
        }
        return row;
      },
    });
    list.dataset.channelList = '1';

    wrap.append(hdr, form, list);
    body.replaceChildren(wrap);
    mount = createdMount = { wrap, body, markAllBtn, list, rowsByTag, storeKey, paneId: pane.id, ctx };
    channelsMounts.set(body, mount);
    warmChannelsMounts.delete(storeKey);
    warmChannelsMounts.set(storeKey, mount);
    while (warmChannelsMounts.size > MAX_WARM_FEED_MOUNTS) {
      const oldest = warmChannelsMounts.keys().next().value;
      if (oldest === undefined) break;
      warmChannelsMounts.delete(oldest);
    }
    }
  }
  mount.body = body;
  mount.paneId = pane.id;
  mount.ctx = ctx;
  decorateContainingPane(body, ctx.win);

  mount.markAllBtn.classList.toggle('hidden', totalUnread === 0);
  mount.markAllBtn.onclick = () => {
    const allIds: string[] = [];
    for (const ch of idx.channels) allIds.push(...collectChannelPostIds(idx, ch.name));
    markNodesRead(idx, st, allIds);
  };

  const activeNames = new Set(idx.channels.map((c) => c.name));
  for (const cachedName of Array.from(mount.rowsByTag.keys())) {
    if (!activeNames.has(cachedName)) mount.rowsByTag.delete(cachedName);
  }
  const nextItems: ChannelRowData[] = idx.channels.map((ch) => ({
    name: ch.name,
    rootCount: ch.rootCount,
    unread: unreadMap.get(ch.name) || 0,
    selected: ch.name === activeChannelTag,
  }));
  const listSig = `${totalUnread}|${nextItems.map((it) => `${it.name}:${it.rootCount}:${it.unread}:${it.selected ? 1 : 0}`).join(',')}`;
  if (mount.lastListSig !== listSig) {
    mount.lastListSig = listSig;
    mount.list.items = nextItems;
  }
}

// --- Center Main Pane: `channel-feed` (`<imp-message-feed>` + `<imp-feed>`) ---

interface ChannelFeedMount {
  wrap: HTMLElement;
  body: HTMLElement;
  header: HTMLElement;
  backBtn: HTMLButtonElement;
  titleEl: HTMLElement;
  markReadBtn: HTMLButtonElement;
  countEl: HTMLElement;
  liveBanner: HTMLElement;
  liveSlots: Map<string, HTMLElement>;
  messageFeed: ImpMessageFeed;
  composerCfg: ComposerConfig;
  feedKey: string;
  pinCb: () => void;
  channelKey: string;
  channelTag: string;
  paneId: string;
  ctx: TmuxWidgetContext;
  hydratedTailCount: number;
  hydrateRaf: number;
  hydrateTimer: number;
  mountedAt: number;
  hasInitialRoots: boolean;
  lastRootCount?: number;
  syncFn?: () => void;
  lastFeedSig?: string;
  lastFeedLiveSig?: string;
}

function cancelFeedHydrate(m: { hydrateRaf: number; hydrateTimer: number }): void {
  if (m.hydrateRaf && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(m.hydrateRaf);
  }
  m.hydrateRaf = 0;
  if (m.hydrateTimer) {
    window.clearTimeout(m.hydrateTimer);
  }
  m.hydrateTimer = 0;
}

function scheduleNextHydrateChunk(
  m: { hydrateRaf: number; hydrateTimer: number },
  isAlive: () => boolean,
  onStep: () => void,
  delayFrames = 1,
): void {
  cancelFeedHydrate(m);
  const scheduleTimer = (): void => {
    m.hydrateTimer = window.setTimeout(() => {
      m.hydrateTimer = 0;
      if (!isAlive()) return;
      onStep();
    }, 0);
  };
  if (typeof requestAnimationFrame === 'function') {
    const stepFrame = (remaining: number): void => {
      m.hydrateRaf = requestAnimationFrame(() => {
        m.hydrateRaf = 0;
        if (!isAlive()) return;
        if (remaining > 1) {
          stepFrame(remaining - 1);
        } else {
          scheduleTimer();
        }
      });
    };
    stepFrame(Math.max(1, delayFrames));
  } else {
    scheduleTimer();
  }
}

const MAX_WARM_FEED_MOUNTS = 3;
const channelFeedMounts = new WeakMap<HTMLElement, ChannelFeedMount>();
const warmChannelFeedMounts = new Map<string, ChannelFeedMount>();

function rememberWarmMount<
  T extends { wrap: HTMLElement; feedKey: string; pinCb: () => void },
>(cache: Map<string, T>, key: string, mount: T): void {
  const prev = cache.get(key);
  if (prev && prev !== mount && !prev.wrap.isConnected) {
    unbindFeedPin(prev.feedKey, prev.pinCb);
  }
  cache.delete(key);
  cache.set(key, mount);
  while (cache.size > MAX_WARM_FEED_MOUNTS) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    const evicted = cache.get(oldest);
    cache.delete(oldest);
    if (evicted && !evicted.wrap.isConnected) {
      unbindFeedPin(evicted.feedKey, evicted.pinCb);
    }
  }
}

function claimWarmMount<T extends { wrap: HTMLElement }>(
  cache: Map<string, T>,
  key: string,
): T | undefined {
  const warm = cache.get(key);
  if (!warm || warm.wrap.isConnected) return undefined;
  cache.delete(key);
  cache.set(key, warm);
  return warm;
}

/** Render the center-pane `channel-feed` widget (`<imp-message-feed>` + `<imp-feed>`). */
export function renderChannelFeedWidget(
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const baseSt = I().state();
  syncSelectionFromPane(pane, baseSt, 'channel-feed');
  const ch = activeChannelTag || 'general';
  const storeId = baseSt.active_store_id || '';
  const draftStoreId = (storeId || 'default').trim() || 'default';
  const channelKey = `${draftStoreId}::${ch}`;
  const feedKey = channelFeedKey(storeId, ch);

  let mount = channelFeedMounts.get(body);
  const buildFeedComposerCfg = (targetCh: string): ComposerConfig =>
    makeComposerConfig({
      placeholder: `Message ${displayChannel(targetCh)}`,
      draftKey: `slack-feed:${draftStoreId}:${targetCh}`,
      onSubmit: async (trimmed, _raw, attachments) => {
        const cur = mount;
        const curCh = cur?.channelTag || activeChannelTag || targetCh;
        const curCtx = cur?.ctx || ctx;
        const curPaneId = cur?.paneId || pane.id;
        return submitChannelPost({
          channel: curCh,
          trimmed,
          attachments,
          onSettledTempRoot,
          onCreatedRoot: (rootId) =>
            activeChannelTag === curCh
              ? selectThreadRoot(curCtx, curPaneId, curCh, rootId)
              : undefined,
        });
      },
    });

  const syncChannelFeedMount = (curMount: ChannelFeedMount): void => {
    if (!curMount.body.contains(curMount.wrap) || curMount.channelKey !== channelKey) {
      return;
    }
    const mergedSt = mergeFeedState(feedKey, I().state());
    const idx = buildChannelIndex(mergedSt, ch);
    const unread = countChannelUnread(idx, ch, mergedSt);
    const allRoots = idx.rootsByChannel.get(ch) || [];
    const win = computeFeedWindow(feedKey, allRoots, CHANNEL_PAGE_SIZE);
    const roots = win.visible;
    rememberChannelRoots(feedKey, ch, roots);
    const page = getFeedPageState(feedKey);

    const onSelectChannel = (tag: string): void => {
      void selectChannel(curMount.ctx, curMount.paneId, tag);
    };
    const onSelectAgent = (agent: string): void => {
      void selectAgentDetail(curMount.ctx, agent);
    };

    curMount.backBtn.onclick = () => void navigateToChannels(curMount.ctx, curMount.paneId, ch);
    const nextTitle = displayChannel(ch);
    if (curMount.titleEl.textContent !== nextTitle) curMount.titleEl.textContent = nextTitle;
    const countText = `${allRoots.length}${win.hasMore ? '+' : ''} thread${allRoots.length === 1 && !win.hasMore ? '' : 's'}`;
    if (curMount.countEl.textContent !== countText) curMount.countEl.textContent = countText;

    curMount.markReadBtn.classList.toggle('hidden', unread === 0);
    const nextMarkAria = `Mark ${nextTitle} read${unread > 0 ? ` (${unread} unread)` : ''}`;
    if (curMount.markReadBtn.getAttribute('aria-label') !== nextMarkAria) {
      curMount.markReadBtn.setAttribute('aria-label', nextMarkAria);
    }
    const nextMarkTitle =
      unread > 0
        ? `Mark ${unread} unread message${unread === 1 ? '' : 's'} in ${nextTitle} read`
        : `Mark all messages in ${nextTitle} read`;
    if (curMount.markReadBtn.title !== nextMarkTitle) {
      curMount.markReadBtn.title = nextMarkTitle;
    }
    curMount.markReadBtn.onclick = () => {
      markNodesRead(idx, mergedSt, collectChannelPostIds(idx, ch));
    };

    const liveCtx = {
      normalizeChannelName,
      onSelectChannel,
      onSelectThread: (rid: string) =>
        void selectThreadRoot(curMount.ctx, curMount.paneId, ch, rid),
    };
    if (curMount.liveBanner.dataset.channelTag !== ch) {
      curMount.liveBanner.dataset.channelTag = ch;
    }

    const realIds = roots.filter((r) => !isOptimisticId(r.id)).map((r) => r.id);
    trackFeedArrivals(feedKey, realIds, page.loadingOlder);

    const existingSigs = readExistingFeedSigs(curMount.messageFeed.feed);
    const visibleIds = new Set(roots.map((r) => r.id));
    for (const cachedId of Array.from(curMount.liveSlots.keys())) {
      if (!visibleIds.has(cachedId)) curMount.liveSlots.delete(cachedId);
    }

    if (curMount.lastRootCount && roots.length > curMount.lastRootCount) {
      curMount.hydratedTailCount = Math.min(
        roots.length,
        Math.max(curMount.hydratedTailCount, INITIAL_SYNC_FEED_POSTS) +
          (roots.length - curMount.lastRootCount),
      );
    }
    curMount.lastRootCount = roots.length;

    const effTail = Math.min(roots.length, Math.max(curMount.hydratedTailCount, INITIAL_SYNC_FEED_POSTS));
    const hydrateStart = Math.max(0, roots.length - effTail);

    const items = roots.map((node, idxInRoots) => {
      const key = stablePostKey(node.id);
      const stubOnly = idxInRoots < hydrateStart;
      let liveSlot: HTMLElement | undefined;
      if (!stubOnly) {
        liveSlot = curMount.liveSlots.get(node.id);
        if (!liveSlot) {
          liveSlot = I().el('span', {
            class: 'w-ch-post-live-slot',
            'data-channel-post-live': node.id,
          });
          curMount.liveSlots.set(node.id, liveSlot);
        } else if (liveSlot.dataset.channelPostLive !== node.id) {
          liveSlot.dataset.channelPostLive = node.id;
        }
      }
      return buildPostFeedItem({
        mode: 'channel-root',
        node,
        channel: ch,
        state: mergedSt,
        idx,
        existingSig: existingSigs.get(key),
        liveSlot,
        stubOnly,
        onSelectChannel,
        onSelectAgent,
        onOpenThread: () => void selectThreadRoot(curMount.ctx, curMount.paneId, ch, node.id),
      });
    });

    curMount.hasInitialRoots = roots.length > 0;
    const isInitialLoading =
      roots.length === 0 &&
      Boolean(!page.hydratedInitial || page.loadingOlder || mergedSt.is_warm_snapshot);
    const unreadDividerKey = findFirstUnreadTransitionKey(roots, idx, mergedSt) || '';
    const liveSig = workingAgentsSig(mergedSt);
    const feedSig = [
      channelKey,
      unread,
      allRoots.length,
      win.hasMore ? 1 : 0,
      isInitialLoading ? 1 : 0,
      page.loadingOlder ? 1 : 0,
      page.hydratedInitial ? 1 : 0,
      activeThreadRootId || '',
      unreadDividerKey,
      hydrateStart,
      items.map((it) => `${it.key}:${it.selected ? 1 : 0}:${it.signature || ''}`).join('||'),
    ].join('\x1f');

    const scheduleAndLive = (): void => {
      const latestId = roots.length > 0 ? roots[roots.length - 1].id : '';
      const postEls = Array.from(
        curMount.messageFeed.feed.querySelectorAll<HTMLElement>(
          ':scope > article.imp-feed-item[data-post-id]',
        ),
      );
      for (let i = hydrateStart; i < postEls.length; i++) {
        const el = postEls[i];
        const pid = el.dataset.postId || '';
        if (!pid) continue;
        if (!isOptimisticId(pid)) consumeArrivalHighlight(el, pid);
        const slot = curMount.liveSlots.get(pid);
        if (slot) {
          renderPostLive(slot, pid, mergedSt, idx, liveCtx, {
            channel: ch,
            includeChannelFallback: pid === latestId,
          });
        }
      }
      if (hydrateStart > 0 && curMount.body.contains(curMount.wrap)) {
        scheduleNextHydrateChunk(
          curMount,
          () => curMount.body.contains(curMount.wrap) && curMount.channelKey === channelKey,
          () => {
            curMount.hydratedTailCount = Math.min(
              roots.length,
              effTail + FEED_HYDRATE_CHUNK_SIZE,
            );
            syncChannelFeedMount(curMount);
          },
          effTail <= INITIAL_SYNC_FEED_POSTS ? 2 : 1,
        );
      } else {
        cancelFeedHydrate(curMount);
      }
    };

    if (curMount.lastFeedSig === feedSig) {
      if (curMount.lastFeedLiveSig !== liveSig) {
        curMount.lastFeedLiveSig = liveSig;
        renderFeedBanner(curMount.liveBanner, ch, mergedSt, idx, liveCtx, roots.length > 0);
        scheduleAndLive();
      } else if (hydrateStart > 0) {
        scheduleAndLive();
      }
      return;
    }
    curMount.lastFeedSig = feedSig;
    curMount.lastFeedLiveSig = liveSig;

    renderFeedBanner(curMount.liveBanner, ch, mergedSt, idx, liveCtx, roots.length > 0);

    curMount.messageFeed.config = {
      items,
      header: curMount.header,
      banner: curMount.liveBanner,
      loading: isInitialLoading,
      loadingText: `Loading ${nextTitle}`,
      empty: {
        state: 'empty',
        title: `No threads in ${nextTitle} yet`,
        message: 'Write the first message below.',
      },
      unreadDividerBeforeKey: unreadDividerKey || undefined,
      hasMore: win.hasMore,
      loadingOlder: page.loadingOlder,
      onLoadOlder: () => {
        if (curMount.hydratedTailCount < roots.length) {
          curMount.hydratedTailCount = roots.length;
        }
        return loadOlderFeedPage({
          feedKey,
          storeId: storeId || undefined,
          channel: ch,
          pageSize: CHANNEL_PAGE_SIZE,
          totalCount: allRoots.length,
          oldestLoaded: allRoots[0] || null,
          onUpdated: () => curMount.syncFn?.(),
        });
      },
      historyLabels: {
        loading: 'Loading older messages',
        loadMore: 'Load older messages',
        beginning: `Beginning of ${nextTitle}`,
      },
      showBeginningLabel: Boolean(
        page.hydratedInitial ||
          (!mergedSt.is_warm_snapshot && roots.length > 0 && roots.length < CHANNEL_PAGE_SIZE),
      ),
      refreshKey: feedKey,
      pullToRefresh: {
        showStatus: false,
        onStatusChange: (status) => setFeedRefreshing(feedKey, status === 'refreshing'),
      },
      onRefresh: () =>
        refreshFeedLatest({
          feedKey,
          storeId: storeId || undefined,
          channel: ch,
          pageSize: CHANNEL_PAGE_SIZE,
          onUpdated: () => curMount.syncFn?.(),
        }),
      composer: curMount.composerCfg,
      className: 'w-ch-mf',
      dockClass: 'w-ch-composer-dock',
      dockAttrs: { 'data-channel-feed-composer': '1', 'data-channel-tag': ch },
      ariaLabel: `${nextTitle} messages`,
    };

    scheduleAndLive();
  };

  if (!mount || !body.contains(mount.wrap)) {
    body.dataset.preserveDom = 'channel-feed';
    const warm = claimWarmMount(warmChannelFeedMounts, channelKey);
    if (warm && warm.channelKey === channelKey) {
      cancelFeedHydrate(warm);
      mount = warm;
      mount.body = body;
      mount.paneId = pane.id;
      mount.ctx = ctx;
      mount.mountedAt = performance.now();
      body.replaceChildren(mount.wrap);
      channelFeedMounts.set(body, mount);
    } else {
    const wrap = I().el('div', {
      class: 'w-ch-feed',
      'data-widget': 'channel-feed',
      'data-channel-tag': ch,
      'data-channel-key': channelKey,
    });
    const header = I().el('div', { class: 'w-slack-feed-hdr', 'data-channel-feed-hdr': '1' });
    const left = I().el('div', { class: 'w-slack-hdr-left' });
    const backBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-slack-back',
        'data-action': 'channel-nav-channels',
        title: 'All channels',
      },
      createIcon('back', 13),
      I().el('span', {}, 'Channels'),
    );
    const titleEl = I().el(
      'span',
      { class: 'w-ch-title', 'data-channel-feed-title': '1' },
      displayChannel(ch),
    );
    left.append(backBtn, titleEl);

    const right = I().el('div', { class: 'w-ch-hdr-end' });
    const markReadBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-ch-mark-read-btn hidden',
        'data-action': 'mark-channel-read',
      },
      'Mark read',
    );
    const countEl = I().el(
      'span',
      { class: 'w-count imp-num', 'data-channel-feed-count': '1' },
      '0 threads',
    );
    right.append(markReadBtn, countEl);
    header.append(left, right);

    const liveBanner = I().el('div', {
      class: 'w-slack-live-banner hidden',
      'data-channel-live-feed': '1',
      'data-channel-tag': ch,
    });
    const composerCfg = buildFeedComposerCfg(ch);
    const messageFeed = createMessageFeed();
    wrap.appendChild(messageFeed);
    body.replaceChildren(wrap);
    mount = {
      wrap,
      body,
      header,
      backBtn,
      titleEl,
      markReadBtn,
      countEl,
      liveBanner,
      liveSlots: new Map(),
      messageFeed,
      composerCfg,
      feedKey,
      pinCb: () => messageFeed.pinToBottom(),
      channelKey,
      channelTag: ch,
      paneId: pane.id,
      ctx,
      hydratedTailCount: INITIAL_SYNC_FEED_POSTS,
      hydrateRaf: 0,
      hydrateTimer: 0,
      mountedAt: performance.now(),
      hasInitialRoots: false,
    };
    channelFeedMounts.set(body, mount);
    rememberWarmMount(warmChannelFeedMounts, channelKey, mount);
    }
  } else if (mount.channelKey !== channelKey) {
    cancelFeedHydrate(mount);
    if (warmChannelFeedMounts.get(mount.channelKey) === mount) {
      warmChannelFeedMounts.delete(mount.channelKey);
    }
    unbindFeedPin(mount.feedKey, mount.pinCb);
    mount.feedKey = feedKey;
    mount.channelKey = channelKey;
    mount.channelTag = ch;
    mount.hydratedTailCount = INITIAL_SYNC_FEED_POSTS;
    mount.mountedAt = performance.now();
    mount.hasInitialRoots = false;
    mount.lastRootCount = undefined;
    mount.lastFeedSig = undefined;
    mount.lastFeedLiveSig = undefined;
    if (mount.wrap.dataset.channelTag !== ch) mount.wrap.dataset.channelTag = ch;
    if (mount.wrap.dataset.channelKey !== channelKey) mount.wrap.dataset.channelKey = channelKey;
    mount.liveSlots.clear();
    mount.composerCfg = buildFeedComposerCfg(ch);
    mount.messageFeed.pinToBottom();
    rememberWarmMount(warmChannelFeedMounts, channelKey, mount);
  }
  mount.body = body;
  mount.paneId = pane.id;
  mount.ctx = ctx;
  decorateContainingPane(body, ctx.win);

  const curMount = mount;
  curMount.syncFn = () => syncChannelFeedMount(curMount);
  bindFeedPin(feedKey, curMount.pinCb);

  syncChannelFeedMount(curMount);
  const runHydrateLatest = (): void => {
    if (!curMount.body.contains(curMount.wrap) || curMount.channelKey !== channelKey) return;
    void hydrateFeedLatest({
      feedKey,
      storeId: storeId || undefined,
      channel: ch,
      pageSize: CHANNEL_PAGE_SIZE,
      notifyIfUnchanged: false,
      onUpdated: () => curMount.syncFn?.(),
    });
  };
  if (!curMount.hasInitialRoots || typeof requestAnimationFrame !== 'function') {
    runHydrateLatest();
  } else {
    const hydrateDelayMs = getFeedPageState(feedKey).hydratedInitial ? 150 : 0;
    requestAnimationFrame(() => window.setTimeout(runHydrateLatest, hydrateDelayMs));
  }
  syncDesktopThreadCollapseFlex();
}

// --- Right Pane: `thread` (`<imp-message-feed>` + `<imp-feed>`) ---

interface ThreadMount {
  wrap: HTMLElement;
  body: HTMLElement;
  header: HTMLElement;
  backBtn: HTMLButtonElement;
  backLbl: HTMLElement;
  countEl: HTMLElement;
  drawerBtn: HTMLButtonElement;
  forkBtn: HTMLButtonElement;
  closeBtn: HTMLButtonElement;
  leadingEl: HTMLElement;
  rootFeed: ImpFeed;
  sepEl: HTMLElement;
  liveSlot: HTMLElement;
  messageFeed: ImpMessageFeed;
  composerCfg: ComposerConfig;
  feedKey: string;
  pinCb: () => void;
  threadKey: string;
  rootId: string;
  channelTag: string;
  paneId: string;
  ctx: TmuxWidgetContext;
  hydratedTailCount: number;
  hydrateRaf: number;
  hydrateTimer: number;
  mountedAt: number;
  lastReplyCount?: number;
  syncFn?: () => void;
  lastThreadSig?: string;
  lastThreadLiveSig?: string;
}

const threadMounts = new WeakMap<HTMLElement, ThreadMount>();
const warmThreadMounts = new Map<string, ThreadMount>();
const warmThreadEmptyMounts = new Map<
  string,
  { wrap: HTMLElement; backBtn: HTMLButtonElement; closeBtn: HTMLButtonElement }
>();
const mobileEmptyThreadRedirectAt = new WeakMap<HTMLElement, number>();

function buildThreadHeaderControls(
  ch: string,
  onBack: () => void,
  onClose: () => void,
): { backBtn: HTMLButtonElement; backLbl: HTMLElement; closeBtn: HTMLButtonElement } {
  const backLbl = I().el('span', { 'data-channel-back-label': '1' }, displayChannel(ch));
  const backBtn = I().el(
    'button',
    {
      type: 'button',
      class: 'w-slack-back',
      'data-action': 'channel-nav-back',
      title: `Back to ${displayChannel(ch)}`,
    },
    createIcon('back', 13),
    backLbl,
  );
  backBtn.onclick = onBack;
  const closeBtn = I().el(
    'button',
    {
      type: 'button',
      class: 'w-ch-thread-close',
      'data-action': 'channel-close-thread',
      'aria-label': 'Close thread',
      title: 'Close thread',
    },
    '×',
  );
  closeBtn.onclick = onClose;
  return { backBtn, backLbl, closeBtn };
}

/** Render the right-pane `thread` widget (`<imp-message-feed>` + `<imp-feed>`). */
export function renderThreadWidget(
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const baseSt = I().state();
  const isOverlayHost = Boolean(ctx.closePopup);
  let ch: string;
  let rootId: string | null;
  if (isOverlayHost) {
    const rawCh = typeof pane.spec?.channel_tag === 'string' ? pane.spec.channel_tag : '';
    ch = rawCh ? normalizeChannelName(rawCh) : activeChannelTag || 'general';
    const rawRoot =
      typeof pane.spec?.thread_root_id === 'string' ? pane.spec.thread_root_id.trim() : '';
    rootId = rawRoot || activeThreadRootId;
  } else {
    syncSelectionFromPane(pane, baseSt, 'thread');
    ch = activeChannelTag || 'general';
    rootId = activeThreadRootId;
  }
  const storeId = baseSt.active_store_id || '';
  const draftStoreId = (storeId || 'default').trim() || 'default';

  const renderPlaceholder = (state: 'empty' | 'loading', title: string, message?: string): void => {
    const prev = threadMounts.get(body);
    if (prev) {
      cancelFeedHydrate(prev);
      unbindFeedPin(prev.feedKey, prev.pinCb);
    }
    threadMounts.delete(body);
    const nextPlaceholderSig = `${state}|${ch}|${desktopThreadCollapsed ? '1' : '0'}|${title}|${message || ''}`;
    if (
      body.dataset.threadPlaceholderSig === nextPlaceholderSig &&
      body.querySelector('[data-widget="thread"]')
    ) {
      decorateContainingPane(body, ctx.win);
      return;
    }
    body.dataset.threadPlaceholderSig = nextPlaceholderSig;
    if (body.dataset.preserveDom !== '') body.dataset.preserveDom = '';
    const onBack = (): void => void navigateBackFromThread(ctx, pane.id, ch);
    const onClose = (): void => void selectThreadRoot(ctx, pane.id, ch, null, true);
    let cached = warmThreadEmptyMounts.get(nextPlaceholderSig);
    if (!cached || cached.wrap.isConnected) {
      const wrap = I().el('div', {
        class: 'w-ch-thread',
        'data-widget': 'thread',
        ...(state === 'empty' ? { 'data-thread-empty': '1' } : {}),
        ...(state === 'empty' && desktopThreadCollapsed ? { 'data-thread-collapsed': '1' } : {}),
      });
      const hdr = I().el('div', { class: 'w-slack-thread-hdr', 'data-channel-thread-hdr': '1' });
      const { backBtn, closeBtn } = buildThreadHeaderControls(ch, onBack, onClose);
      hdr.append(
        I().el(
          'div',
          { class: 'w-slack-hdr-left' },
          backBtn,
          I().el('span', { class: 'w-ch-title' }, 'Thread'),
        ),
        I().el('div', { class: 'w-ch-hdr-end' }, closeBtn),
      );
      wrap.append(hdr, createStateCard({ state, title, message }));
      cached = { wrap, backBtn, closeBtn };
      warmThreadEmptyMounts.delete(nextPlaceholderSig);
      warmThreadEmptyMounts.set(nextPlaceholderSig, cached);
      while (warmThreadEmptyMounts.size > 4) {
        const oldest = warmThreadEmptyMounts.keys().next().value;
        if (oldest === undefined) break;
        warmThreadEmptyMounts.delete(oldest);
      }
    } else {
      cached.backBtn.onclick = onBack;
      cached.closeBtn.onclick = onClose;
    }
    body.replaceChildren(cached.wrap);
    decorateContainingPane(body, ctx.win);
    syncDesktopThreadCollapseFlex();
  };

  const isActiveMobileThreadPane =
    !isOverlayHost &&
    ctx.win?.active_pane === pane.id &&
    typeof document !== 'undefined' &&
    document.body.classList.contains('is-slack-mobile-nav');

  const redirectMobileEmptyThreadToFeed = (): void => {
    const now = Date.now();
    const prevAt = mobileEmptyThreadRedirectAt.get(body) || 0;
    if (now - prevAt > 600) {
      mobileEmptyThreadRedirectAt.set(body, now);
      window.setTimeout(() => {
        if (!body.isConnected || activeThreadRootId || pendingSelectionOps > 0) return;
        if (!document.body.classList.contains('is-slack-mobile-nav')) return;
        const paneEl = body.closest<HTMLElement>('.pane[data-pane-id]');
        if (!paneEl || paneEl.classList.contains('hidden')) return;
        const feedPane = I()
          .extractPanes(ctx.win?.root as Record<string, unknown> | undefined)
          .find((p) => p.kind === 'channel-feed');
        if (feedPane) {
          void ctx.runCmd({ cmd: 'select-pane', target: feedPane.id });
        } else {
          void ctx.emit(
            'pane.select',
            {
              window: ctx.win?.id,
              pane: pane.id,
              slack_view: 'channel-feed',
              channel_tag: activeChannelTag,
              thread_root_id: null,
            },
            10,
          );
        }
      }, 60);
    }
    renderPlaceholder('loading', 'Returning to channel');
  };

  if (!rootId) {
    if (isActiveMobileThreadPane) {
      redirectMobileEmptyThreadToFeed();
      return;
    }
    renderPlaceholder(
      'empty',
      'No thread selected',
      `Select a post in ${displayChannel(ch)} to view or reply in its thread.`,
    );
    return;
  }

  const feedKey = threadFeedKey(storeId, rootId);
  const initialMerged = mergeFeedState(feedKey, baseSt);
  const initialIdx = buildChannelIndex(initialMerged, ch);
  let rootNode = initialIdx.nodesById.get(rootId) || null;
  if (!rootNode) {
    const chMerged = mergeFeedState(channelFeedKey(storeId, ch), baseSt);
    const chIdx = buildChannelIndex(chMerged, ch);
    rootNode = chIdx.nodesById.get(rootId) || null;
  }

  if (!rootNode) {
    const page = getFeedPageState(feedKey);
    if (!page.hydratedInitial || page.hydrating || page.refreshing || baseSt.is_warm_snapshot) {
      renderPlaceholder('loading', 'Loading thread');
      void hydrateFeedLatest({
        feedKey,
        storeId: storeId || undefined,
        threadRootId: rootId,
        pageSize: THREAD_PAGE_SIZE,
        onUpdated: () => {
          if (body.isConnected) renderThreadWidget(body, pane, ctx);
        },
      });
    } else if (isActiveMobileThreadPane) {
      activeThreadRootId = null;
      redirectMobileEmptyThreadToFeed();
    } else {
      renderPlaceholder(
        'empty',
        'No thread selected',
        `Select a post in ${displayChannel(ch)} to view or reply in its thread.`,
      );
    }
    return;
  }

  const threadKey = `${draftStoreId}::${ch}:${rootNode.id}`;
  let mount = threadMounts.get(body);
  const buildThreadComposerCfg = (targetRootId: string, targetCh: string): ComposerConfig =>
    makeComposerConfig({
      placeholder: 'Reply in thread',
      draftKey: `slack-thread:${draftStoreId}:${targetRootId}`,
      onSubmit: async (trimmed, _raw, attachments) => {
        const cur = mount;
        return submitChannelPost({
          channel: cur?.channelTag || targetCh,
          trimmed,
          attachments,
          replyTo: resolvePostId(cur?.rootId || targetRootId),
          onSettledTempRoot,
        });
      },
    });

  const syncThreadMount = (curMount: ThreadMount): void => {
    if (!curMount.body.contains(curMount.wrap) || curMount.threadKey !== threadKey) {
      return;
    }
    const mergedSt = mergeFeedState(feedKey, I().state());
    const idx = buildChannelIndex(mergedSt, ch);
    const curRoot = idx.nodesById.get(rootId) || rootNode;
    const allReplies = idx.repliesByRoot.get(curRoot.id) || [];
    const win = computeFeedWindow(feedKey, allReplies, THREAD_PAGE_SIZE);
    const replies = win.visible;
    const page = getFeedPageState(feedKey);

    const onSelectChannel = (tag: string): void => {
      void selectChannel(curMount.ctx, curMount.paneId, tag);
    };
    const onSelectAgent = (agent: string): void => {
      void selectAgentDetail(curMount.ctx, agent);
    };

    const inOverlay = Boolean(curMount.ctx.closePopup);
    if (curMount.wrap.hasAttribute('data-thread-collapsed')) {
      curMount.wrap.removeAttribute('data-thread-collapsed');
    }
    if (!inOverlay) syncDesktopThreadCollapseFlex();
    const chLabel = displayChannel(ch);
    const nextBackTitle = inOverlay ? 'Close thread overlay' : `Back to ${chLabel}`;
    if (curMount.backBtn.title !== nextBackTitle) curMount.backBtn.title = nextBackTitle;
    curMount.backBtn.onclick = () => {
      if (curMount.ctx.closePopup) {
        curMount.ctx.closePopup();
        return;
      }
      void navigateBackFromThread(curMount.ctx, curMount.paneId, ch);
    };
    if (curMount.backLbl.textContent !== chLabel) curMount.backLbl.textContent = chLabel;
    const repLabel = `${allReplies.length}${win.hasMore ? '+' : ''} repl${allReplies.length === 1 && !win.hasMore ? 'y' : 'ies'}`;
    if (curMount.countEl.textContent !== repLabel) curMount.countEl.textContent = repLabel;
    if (curMount.drawerBtn.hidden !== inOverlay) curMount.drawerBtn.hidden = inOverlay;
    curMount.drawerBtn.onclick = () => {
      const resolvedRoot = resolvePostId(curRoot.id);
      window.dispatchEvent(
        new CustomEvent('imp:shell-overlay', {
          detail: {
            action: 'drawer',
            id: `thread:${resolvedRoot}`,
            kind: 'thread',
            title: `Thread · ${chLabel}`,
            spec: { channel_tag: ch, thread_root_id: resolvedRoot },
            sourcePaneId: curMount.paneId,
            focusTrigger: curMount.drawerBtn,
          },
        }),
      );
    };
    curMount.forkBtn.onclick = () => {
      window.dispatchEvent(
        new CustomEvent('imp:branch-open', {
          detail: { threadId: resolvePostId(curRoot.id), mode: 'fork' },
        }),
      );
    };
    if (curMount.closeBtn.hidden !== inOverlay) curMount.closeBtn.hidden = inOverlay;
    curMount.closeBtn.onclick = () => {
      if (curMount.ctx.closePopup) {
        curMount.ctx.closePopup();
        return;
      }
      void selectThreadRoot(curMount.ctx, curMount.paneId, ch, null, true);
    };

    const realReplyIds = replies.filter((r) => !isOptimisticId(r.id)).map((r) => r.id);
    trackFeedArrivals(feedKey, realReplyIds, page.loadingOlder);
    markNodesRead(idx, mergedSt, [curRoot.id, ...realReplyIds]);

    const rootSigs = readExistingFeedSigs(curMount.rootFeed);
    const rootFeedItem = buildPostFeedItem({
      mode: 'thread-root',
      node: curRoot,
      channel: ch,
      state: mergedSt,
      idx,
      existingSig: rootSigs.get(stablePostKey(curRoot.id)),
      onSelectChannel,
      onSelectAgent,
    });
    const sepText = allReplies.length
      ? `${allReplies.length}${win.hasMore ? '+' : ''} Repl${allReplies.length === 1 && !win.hasMore ? 'y' : 'ies'}`
      : 'No replies yet';
    if (curMount.sepEl.textContent !== sepText) curMount.sepEl.textContent = sepText;

    const replyDisplays = replies.map((r) => extractPostDisplay(r));
    const sameGroup = (aIdx: number, bIdx: number): boolean => {
      if (aIdx < 0 || bIdx >= replyDisplays.length) return false;
      const a = replyDisplays[aIdx];
      const b = replyDisplays[bIdx];
      if (!a.author || a.author !== b.author) return false;
      if (!a.ts || !b.ts) return true;
      return Math.abs(b.ts - a.ts) <= REPLY_GROUP_WINDOW_MS;
    };
    if (curMount.lastReplyCount && replies.length > curMount.lastReplyCount) {
      curMount.hydratedTailCount = Math.min(
        replies.length,
        Math.max(curMount.hydratedTailCount, INITIAL_SYNC_THREAD_POSTS) +
          (replies.length - curMount.lastReplyCount),
      );
    }
    curMount.lastReplyCount = replies.length;
    const effTail = Math.min(
      replies.length,
      Math.max(curMount.hydratedTailCount, INITIAL_SYNC_THREAD_POSTS),
    );
    const hydrateStart = Math.max(0, replies.length - effTail);
    const replySigs = readExistingFeedSigs(curMount.messageFeed.feed);
    const replyItems = replies.map((rep, i) =>
      buildPostFeedItem({
        mode: 'thread-reply',
        node: rep,
        channel: ch,
        state: mergedSt,
        idx,
        existingSig: replySigs.get(stablePostKey(rep.id)),
        grouped: sameGroup(i - 1, i),
        hasNextGrouped: sameGroup(i, i + 1),
        stubOnly: i < hydrateStart,
        onSelectChannel,
        onSelectAgent,
      }),
    );

    const liveCtx = {
      normalizeChannelName,
      onSelectChannel,
      onSelectThread: (rid: string) =>
        void selectThreadRoot(curMount.ctx, curMount.paneId, ch, rid),
    };
    if (curMount.liveSlot.dataset.rootId !== curRoot.id) {
      curMount.liveSlot.dataset.rootId = curRoot.id;
    }
    if (curMount.liveSlot.dataset.channelTag !== ch) {
      curMount.liveSlot.dataset.channelTag = ch;
    }
    const liveSig = workingAgentsSig(mergedSt);
    const threadSig = [
      threadKey,
      inOverlay ? 1 : 0,
      allReplies.length,
      win.hasMore ? 1 : 0,
      page.loadingOlder ? 1 : 0,
      hydrateStart,
      rootFeedItem.signature || '',
      replyItems.map((it) => `${it.key}:${it.signature || ''}`).join('||'),
    ].join('\x1f');

    const scheduleAndLive = (): void => {
      const replyEls = Array.from(
        curMount.messageFeed.feed.querySelectorAll<HTMLElement>(
          ':scope > article.imp-feed-item[data-reply-id]',
        ),
      );
      for (let i = hydrateStart; i < replyEls.length; i++) {
        const rid = replyEls[i].dataset.replyId || '';
        if (rid && !isOptimisticId(rid)) consumeArrivalHighlight(replyEls[i], rid);
      }
      if (hydrateStart > 0 && curMount.body.contains(curMount.wrap)) {
        scheduleNextHydrateChunk(
          curMount,
          () => curMount.body.contains(curMount.wrap) && curMount.threadKey === threadKey,
          () => {
            curMount.hydratedTailCount = Math.min(
              replies.length,
              effTail + FEED_HYDRATE_CHUNK_SIZE,
            );
            syncThreadMount(curMount);
          },
          effTail <= INITIAL_SYNC_THREAD_POSTS ? 2 : 1,
        );
      } else {
        cancelFeedHydrate(curMount);
      }
    };

    if (curMount.lastThreadSig === threadSig) {
      if (curMount.lastThreadLiveSig !== liveSig) {
        curMount.lastThreadLiveSig = liveSig;
        renderThreadLive(curMount.liveSlot, ch, curRoot.id, mergedSt, idx, liveCtx);
      }
      if (hydrateStart > 0) scheduleAndLive();
      return;
    }
    curMount.lastThreadSig = threadSig;
    curMount.lastThreadLiveSig = liveSig;

    curMount.rootFeed.items = [rootFeedItem];
    renderThreadLive(curMount.liveSlot, ch, curRoot.id, mergedSt, idx, liveCtx);

    curMount.messageFeed.config = {
      items: replyItems,
      header: curMount.header,
      leading: curMount.leadingEl,
      trailing: curMount.liveSlot,
      empty: null,
      hasMore: win.hasMore,
      loadingOlder: page.loadingOlder,
      onLoadOlder: () => {
        if (curMount.hydratedTailCount < replies.length) {
          curMount.hydratedTailCount = replies.length;
        }
        return loadOlderFeedPage({
          feedKey,
          storeId: storeId || undefined,
          threadRootId: curRoot.id,
          pageSize: THREAD_PAGE_SIZE,
          totalCount: allReplies.length,
          oldestLoaded: allReplies[0] || null,
          onUpdated: () => curMount.syncFn?.(),
        });
      },
      historyLabels: {
        loading: 'Loading older replies',
        loadMore: 'Load older replies',
      },
      refreshKey: feedKey,
      pullToRefresh: {
        showStatus: false,
        onStatusChange: (status) => setFeedRefreshing(feedKey, status === 'refreshing'),
      },
      onRefresh: () =>
        refreshFeedLatest({
          feedKey,
          storeId: storeId || undefined,
          threadRootId: curRoot.id,
          pageSize: THREAD_PAGE_SIZE,
          onUpdated: () => curMount.syncFn?.(),
        }),
      composer: curMount.composerCfg,
      className: 'w-ch-mf',
      dockClass: 'w-ch-composer-dock',
      dockAttrs: { 'data-channel-thread-composer': '1', 'data-thread-root-id': curRoot.id },
      ariaLabel: 'Thread replies',
    };

    scheduleAndLive();
  };

  if (!mount || !body.contains(mount.wrap)) {
    delete body.dataset.threadPlaceholderSig;
    body.dataset.preserveDom = 'thread';
    const warm = claimWarmMount(warmThreadMounts, threadKey);
    if (warm && warm.threadKey === threadKey) {
      cancelFeedHydrate(warm);
      mount = warm;
      mount.body = body;
      mount.paneId = pane.id;
      mount.ctx = ctx;
      mount.mountedAt = performance.now();
      body.replaceChildren(mount.wrap);
      threadMounts.set(body, mount);
    } else {
    const wrap = I().el('div', {
      class: 'w-ch-thread',
      'data-widget': 'thread',
      'data-thread-key': threadKey,
      'data-thread-root-id': rootNode.id,
    });
    const header = I().el('div', { class: 'w-slack-thread-hdr', 'data-channel-thread-hdr': '1' });
    const { backBtn, backLbl, closeBtn } = buildThreadHeaderControls(
      ch,
      () => void navigateBackFromThread(ctx, pane.id, ch),
      () => void selectThreadRoot(ctx, pane.id, ch, null, true),
    );
    const left = I().el(
      'div',
      { class: 'w-slack-hdr-left' },
      backBtn,
      I().el('span', { class: 'w-ch-title', 'data-channel-thread-title': '1' }, 'Thread'),
    );
    const countEl = I().el(
      'span',
      { class: 'w-count imp-num', 'data-channel-thread-count': '1' },
      '0 replies',
    );
    const drawerBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-icon-btn w-ch-fork-btn',
        'data-action': 'channel-drawer-thread',
        title: 'Open thread in slide-over drawer (bottom sheet on mobile)',
      },
      'Drawer',
    );
    const forkBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'w-icon-btn w-ch-fork-btn',
        'data-action': 'channel-fork-thread',
        title: 'Fork this thread into a lightweight branch',
      },
      'Fork',
    );
    const right = I().el('div', { class: 'w-ch-hdr-end' }, countEl, drawerBtn, forkBtn, closeBtn);
    header.append(left, right);

    const leadingEl = I().el('div', { class: 'w-ch-thread-leading' });
    const rootFeed = createFeed({
      items: [],
      empty: null,
      className: 'w-ch-thread-root-feed',
      ariaLabel: 'Thread starter',
      stickToBottom: false,
      externalScroller: true,
    });
    const sepEl = I().el('div', { class: 'w-ch-thread-sep' }, 'No replies yet');
    leadingEl.append(rootFeed, sepEl);

    const liveSlot = I().el('div', {
      class: 'w-slack-live-banner hidden',
      'data-channel-thread-live': '1',
      'data-root-id': rootNode.id,
      'data-channel-tag': ch,
    });

    const composerCfg = buildThreadComposerCfg(rootNode.id, ch);
    const messageFeed = createMessageFeed();

    wrap.appendChild(messageFeed);
    body.replaceChildren(wrap);
    if (typeof document === 'undefined' || !document.body.classList.contains('is-slack-mobile-nav')) {
      animateEnter(wrap, 'slide-forward', { distancePx: 8, durationMs: 45 });
    }
    mount = {
      wrap,
      body,
      header,
      backBtn,
      backLbl,
      countEl,
      drawerBtn,
      forkBtn,
      closeBtn,
      leadingEl,
      rootFeed,
      sepEl,
      liveSlot,
      messageFeed,
      composerCfg,
      feedKey,
      pinCb: () => messageFeed.pinToBottom(),
      threadKey,
      rootId: rootNode.id,
      channelTag: ch,
      paneId: pane.id,
      ctx,
      hydratedTailCount: INITIAL_SYNC_THREAD_POSTS,
      hydrateRaf: 0,
      hydrateTimer: 0,
      mountedAt: performance.now(),
    };
    threadMounts.set(body, mount);
    rememberWarmMount(warmThreadMounts, threadKey, mount);
    }
  } else if (mount.threadKey !== threadKey) {
    cancelFeedHydrate(mount);
    if (warmThreadMounts.get(mount.threadKey) === mount) {
      warmThreadMounts.delete(mount.threadKey);
    }
    unbindFeedPin(mount.feedKey, mount.pinCb);
    mount.feedKey = feedKey;
    const settledSame =
      resolvePostId(mount.rootId) === rootNode.id &&
      mount.threadKey === `${draftStoreId}::${ch}:${mount.rootId}`;
    mount.threadKey = threadKey;
    mount.rootId = rootNode.id;
    mount.channelTag = ch;
    mount.hydratedTailCount = INITIAL_SYNC_THREAD_POSTS;
    mount.mountedAt = performance.now();
    mount.lastReplyCount = undefined;
    mount.lastThreadSig = undefined;
    mount.lastThreadLiveSig = undefined;
    if (mount.wrap.dataset.threadKey !== threadKey) mount.wrap.dataset.threadKey = threadKey;
    if (mount.wrap.dataset.threadRootId !== rootNode.id) mount.wrap.dataset.threadRootId = rootNode.id;
    if (!settledSame) {
      mount.composerCfg = buildThreadComposerCfg(rootNode.id, ch);
      mount.messageFeed.pinToBottom();
      if (typeof document === 'undefined' || !document.body.classList.contains('is-slack-mobile-nav')) {
        animateEnter(mount.wrap, 'slide-forward', { distancePx: 8, durationMs: 45 });
      }
    }
    rememberWarmMount(warmThreadMounts, threadKey, mount);
  }
  mount.body = body;
  mount.paneId = pane.id;
  mount.ctx = ctx;
  decorateContainingPane(body, ctx.win);

  const curMount = mount;
  curMount.syncFn = () => syncThreadMount(curMount);
  bindFeedPin(feedKey, curMount.pinCb);

  syncThreadMount(curMount);
  const runThreadHydrateLatest = (): void => {
    if (!curMount.body.contains(curMount.wrap) || curMount.threadKey !== threadKey) return;
    void hydrateFeedLatest({
      feedKey,
      storeId: storeId || undefined,
      threadRootId: rootNode.id,
      pageSize: THREAD_PAGE_SIZE,
      notifyIfUnchanged: false,
      onUpdated: () => curMount.syncFn?.(),
    });
  };
  if (!getFeedPageState(feedKey).hydratedInitial || typeof requestAnimationFrame !== 'function') {
    runThreadHydrateLatest();
  } else {
    requestAnimationFrame(() => window.setTimeout(runThreadHydrateLatest, 150));
  }
}

/** Register the `channels`, `channel-feed`, and `thread` widget descriptors. */
export function registerChannelWidgets(): void {
  ensureChannelViewStyles();
  I().registerWidget({
    kind: 'channels',
    title: 'Channels',
    splitMenu: true,
    preserveDom: true,
    render: renderChannelsWidget,
  });
  I().registerWidget({
    kind: 'channel-feed',
    title: 'Channel',
    splitMenu: true,
    preserveDom: true,
    render: renderChannelFeedWidget,
  });
  I().registerWidget({
    kind: 'thread',
    title: 'Thread',
    splitMenu: true,
    preserveDom: true,
    render: renderThreadWidget,
  });
}
