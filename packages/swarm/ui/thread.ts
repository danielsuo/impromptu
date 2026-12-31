// swarm.thread — Reply thread pane over `replies_to` edges.

import type { ImpClient } from '@imp/core/host/client.js';
import { recoverFilterFocus, shouldSuppressAutoFocus } from '@imp/components/omnibox_helpers.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { hasOpenOverlay, isEditableElement } from '@imp/core/focus.js';
import { movePaneElement } from '@imp/core/layout.js';
import { computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory } from '@imp/core/widgets.js';
import type { ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import { type FeedScrollState, type ImpFeed, defineFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { attachMessageSelectScope } from '@imp/components/message_helpers.js';
import {
  NODE_KIND_QUEUED_INPUT,
  NODE_KIND_TURN_CHECKPOINT,
  deliverRestoredReturnedDraft,
  extractAbortedPartialMessages,
  reconcileScopeReturnedDrafts,
  resolveSenderDeviceId,
  shouldSuppressTracePartial,
} from './draft_return.js';
import { filterLiveOptimisticWakes } from './outbox.js';
import { formatHumanPrincipal } from './tokens.js';
import { BOTTOM_THRESHOLD_PX } from '@imp/components/scroll.js';
import { isScrollGestureActive } from '@imp/components/scroll_helpers.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { mergeChannelNodes } from './channels.js';
import { createDelayedLoader, isSwarmAuthBlocked } from './channel_mute.js';
import {
  DEFAULT_HISTORY_PAGE_SIZE,
  type FeedThreadSeed,
  type HistoryScope,
  type HydratedNodeBody,
  type SwarmHistoryApiClient,
  type SwarmReadCacheLike,
  applyHydratedNodeBody,
  bindHistoryScopeGuard,
  clearHydratedThreads,
  createHistoryPager,
  createHttpHistoryApi,
  getBusReadCache,
  historyScopeKey,
  isFeedThreadSeedFresh,
  isNodeBodyTruncated,
  lookupFeedThreadSeed,
  lookupHydratedNode,
  mergeHistoryEdges,
  mergeHistoryNodes,
  recordHydratedThread,
  resolveFeedSeedPartKey,
  resolveHistoryHasMore,
  resolveHistoryStoreId,
  scopedHistory,
  selectHistoryData,
  createOfflineOlderNote,
  loadOlderHistory,
  scheduleHistoryBackfill,
  setThreadMissingCard,
  shouldAutoFetchHistory,
  shouldAutoReadCachedHistory,
} from './history.js';
import {
  CHANNEL_QUERY_TAGS,
  MAIN_CHANNEL,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  createThreadCrumbEmitter,
  filterRepliesForRoot,
  projectPluginChannels,
  projectUserChannels,
  resolveActiveChannel,
  resolveMessageChannel,
} from './channels.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  RAW_INTERNAL_ID_RE,
  type StreamRow,
  buildOmniRows,
  buildThreadRows,
  projectStoreGraph,
  resolveProfileRoute,
  resolveViewerHandle,
} from './graph.js';
import {
  type FrameChordDetail,
  type MessageRenderHooks,
  type RestoreDraftHandler,
  SWARM_THREAD_MANIFEST,
  acquireSwarmBus,
  applyFeedItemsPreservingFocus,
  bindIosFeedFlush,
  attachControlTooltip,
  bindSwarmResumeSync,
  collectGraphEdges,
  collectOutboxEntries,
  createAuxOverlayController,
  createLocalSendTracker,
  createStreamRowStabilizer,
  ensureMessageComponents,
  focusOmniboxInput,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryActors,
  queryNodes,
  readRouteParam,
  refreshSwarmState,
  createMessageOutboxHooks,
  renderStreamRow,
} from './message_body.js';
import {
  bindThreadMarkRead,
  createThreadOpenRead,
  findThreadUnreadBoundary,
  positionThreadOnOpen,
} from './feed_read.js';
import { EMPTY_MENTION_IDS, syncThreadUnreadView } from './mentions.js';
import { readThreadWaitingProj } from './waiting.js';
import {
  TAG_SWARM_WAKE,
  type ThreadActivity,
  type ThreadReadCursor,
  type ThreadWaiting,
  acquireThreadReadStore,
  countUnreadThreadReplies,
  hasAnyActiveTurn,
  readForkParentHandle,
} from './message_status.js';
import {
  acquireActivityPreviewStore,
  applyRowActivityWhenConnected,
  createThreadActivityBar,
  preserveFeedBottom,
  projectLiveActivity,
  resolveThreadPreview,
  scheduleActivityExpiry,
  syncMountedFeedActivity,
} from './activity_preview.js';
import { bindThreadProvenance } from './provenance.js';
import {
  clearAckedSends,
  isSideQuestionNode,
  openSurfaceQueries,
  pruneConfirmedAckedSends,
  resolveBranchReturn,
} from './bus.js';
import { bindLiveHistory, isAbortError } from './history_cache.js';
import { createSwarmReactionsController, seedEmbeddedReactions } from './reactions.js';
import { createThreadSearch, resolveFeedMessageTarget } from './search_tags.js';
import { bindThreadPrompts } from './thread_prompts.js';

import {
  SWARM_THREAD_KIND,
  SWARM_THREAD_PARAMS_SCHEMA,
  type ThreadLayoutMode,
  resolveThreadLayout,
} from './mention_mask.js';
export { SWARM_THREAD_KIND, SWARM_THREAD_MANIFEST, SWARM_THREAD_PARAMS_SCHEMA, type ThreadLayoutMode, resolveThreadLayout };

export interface ThreadProvenanceSlotOptions {
  readonly layout: ThreadLayoutMode;
  readonly headerHidden: boolean;
  readonly header: HTMLElement;
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly inlineBefore: Node;
  readonly stackBefore: Node;
}

/** Places the thread provenance bar inline in non-stack headers, preserving DOM identity and focus. */
export function syncThreadProvenanceSlot(opts: ThreadProvenanceSlotOptions): boolean {
  const { layout, headerHidden, header, wrap, bar, inlineBefore, stackBefore } = opts;
  const inline = !headerHidden && layout !== 'stack';
  const parent = inline ? header : wrap;
  const before = inline ? inlineBefore : stackBefore;
  if (!headerHidden && header.hidden) header.hidden = false;
  let moved = false;
  if (bar.parentElement !== parent || bar.nextSibling !== before) {
    const doc = bar.ownerDocument;
    const active = doc?.activeElement as HTMLElement | null;
    const keepFocus = active && bar.contains(active) ? active : null;
    movePaneElement(parent, bar, before);
    if (keepFocus && doc.activeElement !== keepFocus) keepFocus.focus?.({ preventScroll: true });
    moved = true;
  }
  if (header.hidden !== headerHidden) header.hidden = headerHidden;
  return moved;
}

export interface ThreadOmniboxContext {
  readonly active: boolean;
  readonly threadId: string;
  readonly label: string;
  readonly clearCommand: 'swarm.thread.close';
}

/** Returns a concise human thread title when explicitly provided on the root node, else `'Thread'`. */
export function resolveThreadHeaderTitle(rootNode: NodeRecord | null | undefined): string {
  if (isSideQuestionNode(rootNode)) return 'Side question';
  const body = rootNode?.body;
  if (body && typeof body === 'object' && !Array.isArray(body)) {
    const rec = body as Readonly<Record<string, unknown>>;
    const raw = typeof rec['subject'] === 'string'
      ? rec['subject']
      : (typeof rec['title'] === 'string' ? rec['title'] : '');
    const clean = raw.replace(/\s+/g, ' ').trim();
    if (clean.length > 0 && !RAW_INTERNAL_ID_RE.test(clean) && !/^#\d+(?:-\d+)?$/.test(clean)) {
      return clean;
    }
  }
  return 'Thread';
}

export function buildThreadOmniboxContext(threadId: string): ThreadOmniboxContext {
  const clean = threadId.trim();
  return Object.freeze({
    active: Boolean(clean),
    threadId: clean,
    label: clean ? 'Replying in thread' : '',
    clearCommand: 'swarm.thread.close',
  });
}

const KNOWLEDGE_ANY_TAGS = Object.freeze(
  'knowledge artifact aux doc report plot dataset snapshot decision runbook note'.split(' '),
);

const EMPTY_MESSAGES: ReadonlyMap<string, GraphMessage> = new Map();
const EMPTY_REPLIES: readonly GraphMessage[] = [];

export interface SwarmThreadMountOptions {
  readonly client?: ImpClient;
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: RestoreDraftHandler;
  readonly getViewerUserName?: () => string;
  readonly deviceId?: string;
  readonly historyApi?: SwarmHistoryApiClient;
  readonly readCache?: SwarmReadCacheLike;
  readonly fetchFn?: typeof fetch;
  readonly getStoreId?: () => string;
  readonly now?: () => number;
  readonly staleAfterSecs?: number;
  readonly pendingWakeTtlMs?: number;
}

export function createSwarmThreadFactory(mountOpts: SwarmThreadMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineFeed(); ensureMessageComponents(); defineStateCard();
    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const readStore = acquireThreadReadStore(bus);
    const openRead = createThreadOpenRead(bus, readStore);
    const pinOwner = {};
    sig.addEventListener('abort', () => readStore.setPinnedOpen(pinOwner, ''), { once: true });
    const paramsSig = observeParams(ctx);

    const wrap = doc.createElement('aside');
    wrap.className = 'swarm-thread';
    wrap.tabIndex = -1;
    wrap.setAttribute('autofocus', '');
    wrap.dataset['surface'] = SWARM_THREAD_KIND;
    wrap.dataset['impSelectSurface'] = '';
    wrap.dataset['open'] = 'false';
    attachMessageSelectScope(doc, sig);
    wrap.hidden = true;
    wrap.setAttribute('aria-hidden', 'true');
    wrap.setAttribute('aria-label', 'Thread');

    const header = doc.createElement('header');
    header.className = 'swarm-thread-header';

    const titleEl = Object.assign(doc.createElement('h2'), { className: 'swarm-thread-title', textContent: 'Thread' });
    const countEl = Object.assign(doc.createElement('span'), { className: 'swarm-thread-count' });
    const unreadBadge = doc.createElement('imp-badge') as ImpBadge;
    unreadBadge.className = 'swarm-thread-unread';
    unreadBadge.tone = 'accent';
    unreadBadge.variant = 'soft';
    unreadBadge.size = 'sm';
    unreadBadge.dataset['part'] = 'thread-unread';
    unreadBadge.hidden = true;

    const closeBtn = Object.assign(doc.createElement('imp-button') as ImpButton, { className: 'swarm-thread-close', variant: 'ghost' as const, size: 'sm' as const, iconOnly: true });
    closeBtn.dataset['action'] = 'close-thread';
    closeBtn.setAttribute('aria-label', 'Close thread');
    closeBtn.appendChild(makeIconEl(doc, 'x'));
    attachControlTooltip(doc, wrap, closeBtn, 'Close thread', 'Escape');

    header.append(titleEl, countEl, unreadBadge, closeBtn);

    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.className = 'swarm-thread-state';
    setThreadMissingCard(stateCard, false);
    stateCard.hidden = true;
    const backBtn = doc.createElement('imp-button') as ImpButton;
    backBtn.variant = 'secondary';
    backBtn.size = 'sm';
    backBtn.dataset['action'] = 'back-to-chat';
    backBtn.textContent = 'Back to chat';
    stateCard.appendChild(backBtn);

    const feed = doc.createElement('imp-feed') as ImpFeed<StreamRow>;
    feed.className = 'swarm-thread-stream';
    feed.pin = 'bottom';
    feed.itemKey = (row) => row.key;

    const nowFn = mountOpts.now ?? Date.now;
    const previewStore = acquireActivityPreviewStore(doc, sig);
    let preserveBottomOnBarChange = (mutate: () => boolean): void => { mutate(); };
    const getSelf = (): string => selfIdSig.peek();
    const getMsgs = () => viewModel.peek().messagesById;
    const agentLinks = {
      getProfileContext: () => ({ selfId: getSelf(), messages: getMsgs().values(), actors: actorsQuery.peek().items }),
      onOpenProfile: (raw: string, kind?: 'human' | 'agent' | 'system'): void => {
        const r = resolveProfileRoute(raw, kind, getSelf(), getMsgs().values(), actorsQuery.peek().items);
        if (!r) return;
        overlays.close();
        prov.close();
        bus.restoreFocusTo.value = null;
        navigateSwarm(doc, bus, ctx, r);
      },
    };
    const activityBar = createThreadActivityBar(doc, {
      signal: sig,
      now: nowFn,
      ...agentLinks,
      onLayoutToggle: (apply) => {
        preserveBottomOnBarChange(() => { apply(); return true; });
      },
    });

    let waitHlEl: HTMLElement | null = null;
    let waitHlTimer: ReturnType<typeof setTimeout> | null = null;
    const clearWaitHl = (): void => {
      if (waitHlTimer !== null) { clearTimeout(waitHlTimer); waitHlTimer = null; }
      if (waitHlEl) { delete waitHlEl.dataset['waitHighlight']; waitHlEl = null; }
    };
    sig.addEventListener('abort', clearWaitHl, { once: true });

    const prov: ReturnType<typeof bindThreadProvenance> = bindThreadProvenance({
      doc, host: wrap, feed, ctx, bus, getEdges: mountOpts.getEdges,
      client: mountOpts.client,
      getStoreId: () => resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.peek()),
      getThread: () => currentRootId,
      getSelf,
      getMsgs,
      ...agentLinks,
      getWaitActionLabel: (rw, mid) => {
        const t = prov.resolveWaitTarget(rw, mid);
        return t?.kind === 'task' && prov.canOpenTask()
          ? `Needs you — open ${t.taskId}`
          : 'Needs you — jump to message and reply';
      },
      onActivateWait: (rw, mid) => {
        const t = prov.resolveWaitTarget(rw, mid);
        if (t?.kind === 'task' && prov.canOpenTask()) {
          overlays.close();
          prov.close();
          prov.openTask(t.taskId);
          return;
        }
        const targetId = t?.kind === 'message' ? t.messageId : (mid || currentRootId);
        const rootAtClick = currentRootId;
        if (targetId) {
          void resolveFeedMessageTarget(feed, targetId).then((el) => {
            if (sig.aborted || currentRootId !== rootAtClick || !el) return;
            clearWaitHl();
            el.dataset['waitHighlight'] = 'true';
            waitHlEl = el;
            waitHlTimer = setTimeout(clearWaitHl, 2200);
          });
        }
        focusOmniboxInput(ctx, doc, sig);
      },
    });
    const offlineOlderEl = createOfflineOlderNote(doc);
    const repliesTailEl = createOfflineOlderNote(doc);
    repliesTailEl.dataset['part'] = 'thread-loading-replies';
    repliesTailEl.setAttribute('aria-live', 'polite');
    repliesTailEl.textContent = 'Loading replies…';
    const loader = createDelayedLoader(doc, 3, true, sig, wrap);
    wrap.append(header, prov.bar, offlineOlderEl, loader.el, stateCard, feed, repliesTailEl, activityBar.el);
    bindIosFeedFlush(doc, wrap, feed, sig);
    const updateLayoutAttr = (): void => {
      const layout = resolveThreadLayout(win?.innerWidth ?? 1280);
      const inShell = Boolean(root.closest('[data-widget="workbench.shell"]'));
      const inShellAttr = inShell ? 'true' : 'false';
      if (wrap.dataset['layout'] !== layout) wrap.dataset['layout'] = layout;
      if (wrap.dataset['inShell'] !== inShellAttr) wrap.dataset['inShell'] = inShellAttr;
      syncThreadProvenanceSlot({
        layout,
        headerHidden: inShell && layout === 'stack',
        header,
        wrap,
        bar: prov.bar,
        inlineBefore: countEl,
        stackBefore: offlineOlderEl,
      });
    };
    updateLayoutAttr();
    win?.addEventListener('resize', updateLayoutAttr, { passive: true, signal: sig });
    root.replaceChildren(wrap);

    const live = Boolean((mountOpts.client || mountOpts.historyApi) && bus.liveStreamActive.peek());
    const { msgQuery, taskQuery, wakesQuery, resolveKn } = openSurfaceQueries(ctx.state, bus, sig, live, KNOWLEDGE_ANY_TAGS, TAG_SWARM_WAKE, false);
    const queuedInputsQuery = queryNodes(ctx.state, undefined, sig, [NODE_KIND_QUEUED_INPUT, NODE_KIND_TURN_CHECKPOINT]);
    const chQuery = queryNodes(ctx.state, undefined, sig, CHANNEL_QUERY_TAGS);
    const actorsQuery = queryActors(ctx.state, sig);
    const liveHist = bindLiveHistory(ctx.state, bus, live, sig, ctx.owner, (rx, ids, startSeq) => seedEmbeddedReactions(bus, rx, ids, startSeq));
    const reviewQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
    const activityTick = signal(0);
    let latestActivityByMessage: ReadonlyMap<string, ThreadActivity> = new Map();
    let latestActivityByThread: ReadonlyMap<string, ThreadActivity> = new Map();
    let latestQueueByMessage: ReadonlyMap<string, ThreadWaiting> = new Map();
    let activityExpiryTimer: ReturnType<typeof setTimeout> | null = null;
    const clearActivityTimer = (): void => {
      if (activityExpiryTimer !== null) {
        clearTimeout(activityExpiryTimer);
        activityExpiryTimer = null;
      }
    };
    sig.addEventListener('abort', clearActivityTimer, { once: true });
    const getView = (): string => readRouteParam(paramsSig.peek(), bus.route.peek(), 'view', 'chat');
    const bumpActivity = (): void => { activityTick.value = activityTick.peek() + 1; };
    bindSwarmResumeSync(doc, ctx, bus, bumpActivity, getView);
    const getReadCache = (): SwarmReadCacheLike | null => mountOpts.readCache ?? getBusReadCache(bus);
    const historyApi = mountOpts.historyApi
      ?? (mountOpts.fetchFn ? createHttpHistoryApi({ fetchFn: mountOpts.fetchFn, getReadCache }) : undefined);
    const getStoreId = (): string => resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.peek());
    const history = createHistoryPager({
      ...(mountOpts.client ? { client: mountOpts.client } : {}),
      ...(historyApi ? { api: historyApi } : {}),
      getReadCache,
      isOnline: () => (ctx.state.sync?.peek().phase ?? 'live') === 'live' && !isSwarmAuthBlocked(ctx.state.sync?.peek()),
      isAuthBlocked: () => isSwarmAuthBlocked(ctx.state.sync?.peek()),
      getPartition: () => ({ storeId: getStoreId() || ctx.state.sync?.peek().storeId || 'default' }),
      getViewer: () => selfIdSig.peek(),
      getSeq: () => ctx.state.sync?.peek().storeEpoch ?? 0,
      warmBus: bus,
      getKnownNodes: () => msgQuery.peek().items,
      ...liveHist.rxHooks,
      signal: sig,
    });
    liveHist.watchResync(() => { const s = history.state.peek(); if (s.fetched || s.error) void history.revalidate({ force: true }); });
    doc.addEventListener?.('imp-domain-rev', (ev) => {
      const d = (ev as CustomEvent<{ readonly storeId?: string; readonly domains?: readonly string[]; readonly viewerDomains?: readonly string[]; readonly resync?: boolean }>).detail;
      const rid = currentRootId || threadIdSig.peek();
      const s = history.state.peek();
      if (!d || !rid || sig.aborted || !(s.fetched || s.error)) return;
      const curSid = getStoreId() || ctx.state.sync?.peek().storeId || 'default';
      if (d.storeId && d.storeId !== curSid) return;
      const want = `thread:${rid}`;
      if (d.resync || d.domains?.includes(want) || d.viewerDomains?.includes(want)) {
        void history.revalidate({ fromDomainRev: true });
      }
    }, { signal: sig });
    feed.onLoadOlder = () => loadOlderHistory(msgQuery.peek(), history, ctx.state.sync?.peek().phase);
    feed.onRefresh = async () => {
      bumpActivity();
      await refreshSwarmState(ctx.state, ctx.dispatch, { forceResync: true, activeView: getView() });
    };
    let latestKnowledge: ReadonlyMap<string, KnowledgeDoc> = new Map();
    let currentRootId = '';
    let currentRequestedId = '';
    let currentIsSq = false;
    let pendingScroll: FeedScrollState | null = null;
    const savedScrolls = new Map<string, FeedScrollState>();
    let lastOpenedThread = '';
    let lastContextKey = '';
    let lastRowsRef: readonly StreamRow[] | null = null;
    let lastUnreadKey: string | null = null;
    let dividerCursor: ThreadReadCursor | null = null;
    let dividerWasRead = false;
    let dividerRootId = '';
    let entryCursorCaptured = false;
    let pendingInitialPosition = false;
    let pendingFirstUnreadKey: string | null = null;
    let suppressPinSync = false;
    let hydrateScroll: number | null = null;
    const isNewLocalSend = createLocalSendTracker(bus);

    const isOpenVisible = (): boolean =>
      !wrap.hidden && wrap.isConnected && doc.visibilityState !== 'hidden'
      && getView() === 'chat' && !wrap.closest('[hidden]')
      && wrap.clientHeight > 0 && wrap.clientWidth > 0;
    const isPaneVisible = (): boolean => {
      const sc = feed.scrollerElement;
      return isOpenVisible() && Boolean(sc && sc.clientHeight > 0 && sc.clientWidth > 0);
    };

    const isScrollerAtBottom = (): boolean => {
      const sc = feed.scrollerElement;
      if (!sc || sc.clientHeight <= 0) return false;
      return sc.scrollHeight - sc.clientHeight - sc.scrollTop <= BOTTOM_THRESHOLD_PX;
    };

    const syncHydrateBase = (): void => {
      hydrateScroll = feed.pinned.peek() ? -2 : (feed.scrollerElement?.scrollTop ?? 0);
    };
    const checkHydrateScroll = (): boolean => {
      if (hydrateScroll === -1) return true;
      const sc = feed.scrollerElement;
      if (suppressPinSync || hydrateScroll === null || !sc) return false;
      const p = feed.pinned.peek();
      const moved = isScrollGestureActive(sc) || (hydrateScroll === -2 ? !p : (p || Math.abs(sc.scrollTop - hydrateScroll) > 2));
      if (moved) hydrateScroll = -1;
      return moved;
    };

    preserveBottomOnBarChange = (mutate: () => boolean): void => {
      suppressPinSync = true;
      try {
        preserveFeedBottom(feed, mutate, { visible: !pendingInitialPosition && isPaneVisible(), rebase: true, bottomPx: BOTTOM_THRESHOLD_PX });
        if (hydrateScroll !== null && hydrateScroll !== -1) syncHydrateBase();
      } finally { suppressPinSync = false; }
    };

    const setUnreadDivider = (key: string | null): void => {
      if (lastUnreadKey === key) return;
      lastUnreadKey = key;
      feed.unreadAfterKey = key;
    };

    let unreadMentionIds: ReadonlySet<string> = EMPTY_MENTION_IDS;
    const syncHeaderUnread = (
      count: number,
      replies?: readonly GraphMessage[],
      cur?: ThreadReadCursor | null,
      selfId?: string,
      msgs?: ReadonlyMap<string, GraphMessage>,
      rootId = '',
    ): number => {
      const wp = rootId ? untrack(() => readThreadWaitingProj(feed)) : undefined;
      const waiting = rootId && wp ? (wp.viewerByThread.get(rootId)?.size ?? 0) : 0;
      unreadMentionIds = syncThreadUnreadView(
        unreadBadge, wrap, feed, count, unreadMentionIds, replies, cur, selfId, msgs, wp?.viewerIds, waiting,
      );
      return unreadMentionIds.size;
    };

    const positionOnOpen = (firstUnreadKey: string | null): boolean => {
      const ok = pendingScroll
        ? (isPaneVisible() && (feed.restoreScroll(pendingScroll) || positionThreadOnOpen(feed, firstUnreadKey, BOTTOM_THRESHOLD_PX)))
        : positionThreadOnOpen(feed, firstUnreadKey, BOTTOM_THRESHOLD_PX);
      if (ok) pendingScroll = null;
      pendingInitialPosition = !ok;
      pendingFirstUnreadKey = ok ? null : firstUnreadKey;
      if (hydrateScroll !== null && hydrateScroll !== -1) syncHydrateBase();
      return ok;
    };

    const canRestoreFocus = (): boolean => {
      const ae = doc.activeElement;
      return !bus.restoreFocusTo.peek() && (!ae || ae === doc.body || wrap.contains(ae));
    };

    let skipAbortRestore = false;
    const closeThread = (restoreFocus = true): string => {
      const closing = currentRootId || currentRequestedId;
      if (!closing) return '';
      skipAbortRestore = true;
      const ret = resolveBranchReturn(bus, closing, threadProjection.peek()?.rootNode);
      if (ret) {
        bus.restoreFocusTo.value = null;
        if (ret['view'] && ret['view'] !== 'chat') {
          void Promise.resolve(ctx.dispatch('workbench.navigate', ret)).catch(() => {});
        } else {
          navigateSwarm(doc, bus, ctx, ret);
        }
        return closing;
      }
      if (restoreFocus) bus.restoreFocusTo.value = closing;
      navigateSwarm(doc, bus, ctx, { view: 'chat', thread: '' });
      return closing;
    };
    sig.addEventListener('abort', () => {
      const closing = currentRootId || currentRequestedId;
      if (!skipAbortRestore && closing && canRestoreFocus()) bus.restoreFocusTo.value = closing;
    }, { once: true });

    const hasBlockingEsc = (): boolean =>
      hasOpenOverlay(doc)
      || Boolean(doc.querySelector?.(
        'imp-dialog[open],imp-confirm-gate[open],imp-popover[open],imp-menu[open],imp-select[open],imp-sheet[open],imp-drawer[open]:not([pin="docked"]),dialog[open],imp-omnibox[open],imp-omnibox[data-page-search],imp-omnibox [data-part="input"][aria-expanded="true"],[data-construct-mode="tab"]',
      ));

    let clearThreadFilter: () => boolean = () => false;
    const handleFrameChord = ({ chord, event }: FrameChordDetail): void => {
      if (chord === 'Escape') {
        if (overlays.close()) { event?.preventDefault(); return; }
        if (prov.close()) { event?.preventDefault(); return; }
        if (hasBlockingEsc()) return;
        event?.preventDefault();
        if (clearThreadFilter()) return;
        closeThread(true);
      }
    };

    const overlays = createAuxOverlayController(wrap, sig, {
      onFrameChord: handleFrameChord,
      ...agentLinks,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      ...(mountOpts.client ? { client: mountOpts.client } : {}),
    });

    const expandedAudits = signal<ReadonlySet<string>>(new Set());
    const searchVersion = signal(0);
    let lastSearchMetaSig = '';
    const bumpSearchVersion = (): void => { searchVersion.value = searchVersion.peek() + 1; };

    closeBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });
    backBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });

    wrap.addEventListener('keydown', (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      const editable = isEditableElement(e.target as Element | null);
      if (e.key === 'Escape') {
        if (hasBlockingEsc() || editable) return;
        e.preventDefault();
        e.stopPropagation();
        if (prov.close()) return;
        const prev = doc.activeElement;
        if (clearThreadFilter()) {
          recoverFilterFocus(doc, prev, wrap);
          return;
        }
        closeThread(true);
      } else if (e.key === 'ArrowLeft' && !editable) {
        const rtl = getComputedStyle(wrap).direction === 'rtl';
        if (!rtl) {
          e.preventDefault();
          e.stopPropagation();
          closeThread(true);
        }
      } else if (e.key === 'ArrowRight' && !editable && getComputedStyle(wrap).direction === 'rtl') {
        e.preventDefault();
        e.stopPropagation();
        closeThread(true);
      }
    }, { signal: sig });

    const hooks: MessageRenderHooks = {
      getKnowledge: () => latestKnowledge,
      isUnreadMention: (mid) => unreadMentionIds.has(mid),
      onOpenThread: () => {
        focusOmniboxInput(ctx, doc, sig);
      },
      ...agentLinks,
      onFilter: (q) => navigateSwarm(doc, bus, ctx, { view: 'chat', q }),
      onToggleAudit: (clusterKey) => {
        const next = new Set(expandedAudits.peek());
        if (next.has(clusterKey)) next.delete(clusterKey);
        else next.add(clusterKey);
        expandedAudits.value = next;
      },
      ...createMessageOutboxHooks(doc, ctx.state, bus, ctx.dispatch, mountOpts.onRestoreDraft),
      onOpenAux: (ref, el) => overlays.openAux(ref, el),
      onHoverAux: (ref, el, entering) => overlays.hoverAux(ref, el, entering),
      onZoomImage: (att, el) => overlays.zoomImage(att, el),
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      ...(mountOpts.client ? { client: mountOpts.client } : {}),
      signal: sig,
    };

    const rowStabilizer = createStreamRowStabilizer();
    let lastRenderedThreadId = '';
    let lastRepliesHydrating = false;

    const origJump = feed.jumpToLatest?.bind(feed);
    if (origJump) {
      feed.jumpToLatest = (): void => {
        if (!suppressPinSync && hydrateScroll !== null) hydrateScroll = -1;
        origJump();
      };
    }
    feed.addEventListener('scroll', checkHydrateScroll, { capture: true, passive: true, signal: sig });
    feed.addEventListener('imp-pin-change', checkHydrateScroll, { signal: sig });

    const threadIdSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'thread', '').trim());
    const inChatSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'view', 'chat') === 'chat');
    const requestedChannelSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'channel', ''));
    const channelNodesSig = computed(() => mergeChannelNodes(chQuery.value.items, bus.channelOverlay.value));
    const registeredChannelsSig = computed(() => projectPluginChannels(channelNodesSig.value, bus.disabledPlugins.value));
    const userChannelsSig = computed(() => projectUserChannels(channelNodesSig.value));
    const visibleChannelsSig = computed(() => buildVisibleChannels(registeredChannelsSig.value, userChannelsSig.value));
    const selfIdSig = computed(() => {
      const s = paramsSig.value['selfId'];
      if (typeof s === 'string' && s.trim()) return resolveViewerHandle(s);
      return resolveViewerHandle(mountOpts.getViewerUserName?.());
    });
    const reactions = createSwarmReactionsController({
      host: feed,
      state: ctx.state,
      hubKey: bus,
      getSelfId: () => selfIdSig.peek(),
      selfIdSignal: selfIdSig,
      ...(mountOpts.client ? { client: mountOpts.client } : {}),
      signal: sig,
    });
    feed.renderItem = (row, _idx, prev) => {
      const el = renderStreamRow(doc, row, hooks, { inThread: true, ...(prev ? { prev } : {}) });
      if (row.kind === 'message') {
        applyRowActivityWhenConnected(el, row.message.id, () => latestActivityByMessage, sig, agentLinks, () => latestQueueByMessage);
        prov.applyRow(el, row.message.id);
        if (el !== prev) {
          reactions.attachRow(el, {
            id: row.message.id,
            createdAt: row.message.createdAt,
            compact: Boolean(row.compact),
            canReact: row.message.status !== 'failed',
          });
        }
      }
      return el;
    };

    const historyScopeSig = computed<HistoryScope | null>(() => {
      const tid = threadIdSig.value;
      if (!tid) return null;
      const sid = resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.value);
      return { kind: 'thread', threadRootId: tid, ...(sid ? { storeId: sid } : {}) };
    });
    effect(() => { history.setScope(historyScopeSig.value); }, { signal: sig, owner: ctx.owner });
    const fullBodySig = signal<{ readonly key: string; readonly body: HydratedNodeBody } | null>(null);
    let activeSeedKey = '';
    let activeSeed: FeedThreadSeed | null = null;
    let zeroReplyLatch: { readonly key: string; readonly resyncGen: number } | null = null;
    let bodyAc: AbortController | null = null;
    let bodyGen = 0;
    let bodyInflightKey = '';
    const failedBodyKeys = new Set<string>();
    const cancelBodyFetch = (): void => {
      bodyGen += 1;
      bodyInflightKey = '';
      if (bodyAc) { const prev = bodyAc; bodyAc = null; prev.abort(); }
    };
    sig.addEventListener('abort', cancelBodyFetch, { once: true });
    const scopeRev = bindHistoryScopeGuard({
      history, ctx,
      getStoreId: () => resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.value),
      getViewer: () => selfIdSig.value,
      onWipe: (reason) => {
        clearHydratedThreads(bus);
        if (reason !== 'reset') clearAckedSends(bus);
        cancelBodyFetch();
        failedBodyKeys.clear();
        if (fullBodySig.peek() !== null) fullBodySig.value = null;
        activeSeedKey = '';
        activeSeed = null;
        zeroReplyLatch = null;
        lastRowsRef = null;
        lastRenderedThreadId = '';
        lastRepliesHydrating = false;
        feed.items = [];
        clearWaitHl();
        prov.clear();
        rowStabilizer.reset();
      },
    });

    const historyDataSig = selectHistoryData(history.state, historyScopeSig);
    const notFoundSig = computed(() => Boolean(scopedHistory(history.state.value, historyScopeSig.value)?.notFound));

    const threadProjection = computed(() => {
      void scopeRev.value;
      const threadId = threadIdSig.value;
      const hScope = historyScopeSig.value;
      if (!threadId || !hScope) {
        activeSeedKey = '';
        activeSeed = null;
        return null;
      }
      const mq = msgQuery.value;
      const hd = historyDataSig.value;
      const notFound = notFoundSig.value;
      const selfId = selfIdSig.value;
      const fb = fullBodySig.value;
      const syncSnap = ctx.state.sync?.peek();
      const sid = hScope.storeId || syncSnap?.storeId || 'default';
      const partKey = resolveFeedSeedPartKey(sid, selfId);
      const seedKey = `${partKey}\0${historyScopeKey(hScope)}`;
      if (isSwarmAuthBlocked(syncSnap)) {
        activeSeedKey = '';
        activeSeed = null;
      } else if (notFound) {
        activeSeedKey = seedKey;
        activeSeed = null;
      } else if (activeSeedKey !== seedKey) {
        activeSeedKey = seedKey;
        activeSeed = lookupFeedThreadSeed(bus, threadId, partKey);
      }
      const seed = activeSeed;
      let baseNodes = mergeHistoryNodes(hd.nodes, mq.items);
      let usedSeed = false;
      if (seed && !baseNodes.some((n) => n.id === seed.node.id)) {
        baseNodes = baseNodes.length === 0 ? [seed.node] : [seed.node, ...baseNodes];
        usedSeed = true;
      }
      const msgNodes = fb && fb.key === seedKey
        ? baseNodes.map((n) => (n.id === fb.body.id ? applyHydratedNodeBody(n, fb.body) : n))
        : baseNodes;
      const knItems = resolveKn(msgNodes);
      const nodes: NodeRecord[] = knItems.length === 0 ? (msgNodes as NodeRecord[]) : [...msgNodes, ...knItems];
      const seedRootId = seed?.node.id ?? '';
      const edgeFocus = hd.rootId || seedRootId || threadId;
      const streamEdges = live ? bus.liveEdges.value : undefined;
      let liveEdges = collectGraphEdges(ctx.state, mq.items, [], edgeFocus, mountOpts.getEdges, streamEdges);
      if (edgeFocus !== threadId) {
        liveEdges = mergeHistoryEdges(liveEdges, collectGraphEdges(ctx.state, mq.items, [], threadId, mountOpts.getEdges, streamEdges));
      }
      const pagedEdges = usedSeed && seed && seed.edges.length > 0 ? mergeHistoryEdges(hd.edges, seed.edges) : hd.edges;
      const edges = mergeHistoryEdges(liveEdges, pagedEdges);
      const outbox = collectOutboxEntries(ctx.state, bus);
      const graph = projectStoreGraph(nodes, edges, { outbox, selfId });
      const target = graph.messagesById.get(threadId) ?? null;
      const hydratedRootId = hd.rootId || seedRootId;
      const hydratedRoot = hydratedRootId ? (graph.messagesById.get(hydratedRootId) ?? null) : null;
      const cid = target?.rootId || hydratedRootId || threadId;
      const cn = msgNodes.find((n) => n.id === cid) ?? (ctx.state.node?.(cid).value as NodeRecord | undefined) ?? lookupHydratedNode(bus, cid);
      const brNode = cn && !cn.deleted && cn.tags.includes('branch') ? cn : undefined;
      const rootMsg = brNode
        ? (graph.repliesByRoot.get(brNode.id)?.[0] ?? null)
        : (target ? (target.rootId ? (graph.messagesById.get(target.rootId) ?? hydratedRoot ?? target) : target) : hydratedRoot);
      const unresolvedReplyRoot = !brNode && Boolean(target && target.rootId && !graph.messagesById.has(target.rootId) && !hydratedRoot);
      const rootNode = brNode ?? (rootMsg ? msgNodes.find((n) => n.id === rootMsg.id) : undefined);
      return {
        threadId,
        graph,
        rootMsg,
        rootNode,
        msgNodes,
        unresolvedReplyRoot,
        seed,
        seedKey,
        storeId: sid,
        hydratedChannel: hd.channel || (seed?.channel ?? ''),
        completeness: mq.completeness,
        queryHasMore: mq.hasMore,
        queryNextCursor: mq.nextCursor,
        selfId,
      };
    });

    effect(() => {
      const hs = scopedHistory(history.state.value, historyScopeSig.value);
      const tid = threadIdSig.value;
      if (tid && hs && hs.fetched && !hs.notFound && hs.nodes.length > 0) {
        pruneConfirmedAckedSends(bus, hs.nodes);
        recordHydratedThread(bus, tid, hs.rootId ?? tid, hs.channel || MAIN_CHANNEL, hs.nodes);
      } else if (tid && !hs?.notFound) {
        const s = threadProjection.value?.seed;
        if (s && s.channel) recordHydratedThread(bus, tid, s.node.id, s.channel, [s.node]);
      }
    }, { signal: sig, owner: ctx.owner });

    const syncPhaseSig = computed(() => {
      const s = ctx.state.sync?.value;
      return isSwarmAuthBlocked(s) ? 'paused_auth' : (s?.phase ?? 'live');
    });
    const viewModel = computed(() => {
      const proj = threadProjection.value;
      const registered = registeredChannelsSig.value;
      const userChannels = userChannelsSig.value;
      const visible = visibleChannelsSig.value;
      const activeChannel = resolveActiveChannel(requestedChannelSig.value, visible);
      if (!proj) {
        zeroReplyLatch = null;
        return {
          open: false,
          isSq: false,
          requestedId: '',
          rootId: '',
          rootChannel: activeChannel,
          activeChannel,
          visibleCount: visible.length,
          title: 'Thread',
          rows: [] as readonly StreamRow[],
          replies: EMPTY_REPLIES,
          replyCount: 0,
          displayReplyCount: 0,
          selfId: '',
          hydrating: false,
          repliesHydrating: false,
          missing: false,
          offlineMissing: false,
          offlineOlder: false,
          isOffline: false,
          streaming: false,
          hasMore: false,
          wantBackfill: false,
          knowledge: latestKnowledge,
          messagesById: EMPTY_MESSAGES,
        };
      }
      const {
        threadId, graph, rootMsg, rootNode, unresolvedReplyRoot, seed, seedKey, storeId,
        hydratedChannel, completeness, queryHasMore, queryNextCursor, selfId,
      } = proj;
      const hs = scopedHistory(history.state.value, historyScopeSig.value);
      const syncPhase = syncPhaseSig.value;
      const routedAbout = buildRoutedAboutIndex(taskQuery.value.items, registered, userChannels);
      const resolvedChannel = rootMsg
        ? resolveMessageChannel(rootMsg, registered, routedAbout, userChannels)
        : (activeChannel || MAIN_CHANNEL);
      const isBranch = Boolean(rootNode?.tags.includes('branch'));
      const isSq = isSideQuestionNode(rootNode);
      const oc = isBranch && typeof rootNode!.body['origin_channel'] === 'string' ? rootNode!.body['origin_channel'] : '';
      const rootChannel = oc || (rootMsg && resolvedChannel === MAIN_CHANNEL && hydratedChannel && hydratedChannel !== MAIN_CHANNEL
        ? hydratedChannel
        : resolvedChannel);
      const isOffline = syncPhase === 'offline' || completeness === 'stale-offline';
      const rootId = isBranch ? rootNode!.id : (rootMsg?.id ?? threadId);
      const title = resolveThreadHeaderTitle(rootNode);
      const rawReplies = graph.repliesByRoot.get(rootId) ?? [];
      const baseReplies = isBranch ? rawReplies.slice(1) : filterRepliesForRoot(rootChannel, rawReplies, registered);
      const fold = (m: GraphMessage): GraphMessage => {
        if (m.authorKind !== 'agent') return m;
        const a = actorsQuery.value.items.find((n) => n.id === `agent:${m.author}` || n.id === m.author);
        const p = (a && readForkParentHandle(a)) || /^(?:agent:)?([a-z0-9][a-z0-9_-]*)-f-[0-9a-f]+$/i.exec(m.author)?.[1];
        return p ? { ...m, author: p } : m;
      };
      const replies = isSq ? baseReplies.map(fold) : baseReplies;
      const resyncGen = bus.liveResyncGen.value;
      const stalled = isOffline || syncPhase === 'error' || syncPhase === 'paused_auth';
      const netPaused = !stalled && syncPhase !== 'live' && Boolean(hs?.offlineUncached);
      const canAuto = !netPaused && (
        shouldAutoFetchHistory(hs, queryHasMore, queryNextCursor, completeness === 'complete', stalled)
        || shouldAutoReadCachedHistory(hs, isOffline, history.hasCache)
      );
      const short = replies.length < DEFAULT_HISTORY_PAGE_SIZE;
      const hasResolvedRoot = rootMsg !== null && !unresolvedReplyRoot;
      const hasCommittedReplies = replies.some((r) => !r.pending);
      const bodyTruncated = isNodeBodyTruncated(rootNode);
      const knownZeroSeed = Boolean(
        seed && !isBranch && hasResolvedRoot
        && seed.hasReplySummaries && seed.replyCount === 0 && !hasCommittedReplies,
      );
      const freshZeroNow = knownZeroSeed && !bodyTruncated && isFeedThreadSeedFresh(seed, getReadCache(), {
        storeId,
        syncPhase,
        resyncGen,
        hasCommittedReplies,
        bodyTruncated,
      });
      if (freshZeroNow) {
        zeroReplyLatch = { key: seedKey, resyncGen };
      } else if (
        zeroReplyLatch
        && (zeroReplyLatch.key !== seedKey || zeroReplyLatch.resyncGen !== resyncGen || syncPhase !== 'live')
      ) {
        zeroReplyLatch = null;
      }
      const skipZeroReply = Boolean(
        !isBranch && hasResolvedRoot && zeroReplyLatch
        && zeroReplyLatch.key === seedKey && zeroReplyLatch.resyncGen === resyncGen
        && syncPhase === 'live',
      );
      const wantBackfill = canAuto && !skipZeroReply && (!hasResolvedRoot || short);
      const paging = wantBackfill || Boolean(hs?.loading);
      const hasPendingReply = replies.some((r) => r.pending || Boolean(r.clientOpId && bus.sendCache.has(r.clientOpId)));
      const hydrating = !hasResolvedRoot && !hasPendingReply && (((completeness !== 'complete' || netPaused) && !stalled) || paging);
      const repliesHydrating = hasResolvedRoot && !stalled && short && !hs?.fetched && !hs?.nodes.length && (paging || netPaused);
      const missing = rootMsg === null && !hasPendingReply && !hydrating;
      const offlineMissing = missing && isOffline && !hs?.notFound;
      const offlineOlder = isOffline && Boolean(hs?.offlineUncached) && !missing && !hydrating && !knownZeroSeed;
      const hasMore = !missing && !offlineOlder && !repliesHydrating && !skipZeroReply
        && !(isOffline && knownZeroSeed)
        && resolveHistoryHasMore(hs, queryHasMore, queryNextCursor);
      const displayReplyCount = repliesHydrating && seed && seed.replyCount > replies.length
        ? seed.replyCount
        : replies.length;
      const rawRows = rootMsg
        ? buildThreadRows(rootMsg, replies, undefined, expandedAudits.value)
        : (hasPendingReply ? buildOmniRows(replies, { expandedAuditKeys: expandedAudits.value }).rows : null);
      const rows = rawRows
        ? rowStabilizer.stabilize(
          displayReplyCount !== replies.length
            ? rawRows.map((r) => (r.kind === 'replies-divider' ? { ...r, count: displayReplyCount } : r))
            : rawRows,
          graph.knowledgeById,
        )
        : ([] as readonly StreamRow[]);
      const streaming = replies.length > 0 && replies[replies.length - 1]!.status === 'streaming';
      return {
        open: true,
        isSq,
        requestedId: threadId,
        rootId,
        rootChannel,
        activeChannel,
        visibleCount: visible.length,
        title,
        rows,
        replies,
        replyCount: replies.length,
        displayReplyCount,
        selfId,
        hydrating,
        repliesHydrating,
        missing,
        offlineMissing,
        offlineOlder,
        isOffline,
        streaming,
        hasMore,
        wantBackfill,
        knowledge: graph.knowledgeById,
        messagesById: graph.messagesById,
      };
    });

    const ts = createThreadSearch({
      doc, wrap, feed, ctx, bus, readStore, viewModel, expandedAudits, searchVersion,
      getRenderedRows: (vm) => (lastRenderedThreadId === vm.requestedId && lastRowsRef ? lastRowsRef : (vm.hydrating ? [] : vm.rows)),
      getDivider: () => dividerCursor,
      getActivity: () => latestActivityByMessage,
    });
    clearThreadFilter = () => ts.clearIfActive();

    const drv = attachDrivable(wrap, {
      kind: SWARM_THREAD_KIND,
      key: SWARM_THREAD_KIND,
      label: 'Thread',
      state: () => {
        const vm = viewModel.peek();
        const unreadCount = vm.open && !vm.hydrating && !vm.missing
          ? countUnreadThreadReplies(vm.replies, readStore.cursorFor(vm.rootId, bus.readOverride.peek(), vm.rootChannel), vm.selfId)
          : 0;
        return {
          open: vm.open,
          threadId: vm.rootId,
          replyCount: vm.replyCount,
          unreadCount,
          missing: vm.missing,
          layout: wrap.dataset['layout'] ?? 'split',
          hasSecondComposer: false,
        };
      },
    }, { signal: sig });

    const emitThreadCrumb = createThreadCrumbEmitter(wrap, bus, () => visibleChannelsSig.peek());

    const syncThreadCrumb = (vm: ReturnType<typeof viewModel.peek>, mentions = 0): void => {
      if (!vm.open) return;
      const crumbKeys = [...new Set([vm.requestedId, vm.rootId])].filter(Boolean);
      emitThreadCrumb(crumbKeys, vm.rootChannel, vm.visibleCount, vm.title, mentions);
    };

    const syncThreadReadState = (): void => {
      if (sig.aborted || suppressPinSync) return;
      const vm = viewModel.peek();
      const openVis = vm.open && !vm.missing && Boolean(vm.rootId) && isOpenVisible();
      const override = bus.readOverride.peek();
      if (!vm.open || vm.missing || vm.hydrating || !vm.rootId) {
        readStore.setPinnedOpen(pinOwner, '');
        if (vm.hydrating && openVis) openRead.sync(vm, override, true, false);
        syncHeaderUnread(0);
        return;
      }
      if (vm.repliesHydrating) {
        readStore.setPinnedOpen(pinOwner, '');
        if (openVis) openRead.sync({ ...vm, hydrating: true }, override, true, false);
        syncHeaderUnread(0, undefined, undefined, undefined, undefined, vm.rootId);
        syncThreadCrumb(vm);
        return;
      }
      const sc = feed.scrollerElement;
      const visible = openVis && Boolean(sc && sc.clientHeight > 0 && sc.clientWidth > 0);
      if (visible && pendingInitialPosition) {
        suppressPinSync = true;
        try { positionOnOpen(pendingFirstUnreadKey); } finally { suppressPinSync = false; }
      }
      const atBottom = visible && (feed.pinned.peek() || (!isScrollGestureActive(sc) && isScrollerAtBottom()));
      readStore.setPinnedOpen(pinOwner, atBottom ? vm.rootId : '');
      if (openRead.sync(vm, override, openVis, atBottom) || atBottom) {
        if (atBottom && dividerCursor !== null) dividerWasRead = true;
        syncHeaderUnread(0, undefined, undefined, undefined, undefined, vm.rootId);
        syncThreadCrumb(vm);
      } else {
        const cur = readStore.cursorFor(vm.rootId, override, vm.rootChannel);
        const unread = countUnreadThreadReplies(vm.replies, cur, vm.selfId);
        if (unread > 0 && (dividerCursor === null || dividerWasRead) && cur !== null) {
          dividerCursor = cur;
          dividerWasRead = false;
          setUnreadDivider(findThreadUnreadBoundary(vm.rows, dividerCursor, vm.selfId)?.unreadAfterKey ?? null);
        }
        syncThreadCrumb(vm, syncHeaderUnread(unread, vm.replies, cur, vm.selfId, vm.messagesById, vm.rootId));
      }
    };

    feed.addEventListener('imp-pin-change', syncThreadReadState, { signal: sig });
    doc.addEventListener('visibilitychange', syncThreadReadState, { signal: sig });
    effect(() => {
      if (readRouteParam(paramsSig.value, bus.route.value, 'view', 'chat') !== 'chat') {
        readStore.setPinnedOpen(pinOwner, '');
      } else if (currentRootId) {
        queueMicrotask(syncThreadReadState);
      }
    }, { signal: sig, owner: ctx.owner });
    if (typeof ResizeObserver === 'function') {
      const visRo = new ResizeObserver(() => {
        if (pendingInitialPosition || (currentRootId && !readStore.isPinnedOpen(currentRootId))) {
          syncThreadReadState();
        } else if (currentRootId && !isPaneVisible()) {
          readStore.setPinnedOpen(pinOwner, '');
        }
      });
      visRo.observe(wrap);
      visRo.observe(feed);
      sig.addEventListener('abort', () => visRo.disconnect(), { once: true });
    }

    const clearDivider = (resetRoot?: string): void => {
      dividerCursor = null;
      dividerWasRead = false;
      pendingFirstUnreadKey = null;
      if (resetRoot !== undefined) {
        dividerRootId = resetRoot;
        entryCursorCaptured = false;
        pendingInitialPosition = false;
      }
    };

    effect(() => {
      const proj = threadProjection.value;
      const phase = syncPhaseSig.value;
      const rn = proj?.rootNode;
      const fetchBody = history.api.fetchNodeBody;
      if (phase !== 'live') failedBodyKeys.clear();
      if (!proj || !rn || !fetchBody || !isNodeBodyTruncated(rn) || phase !== 'live') {
        cancelBodyFetch();
        return;
      }
      const reqKey = `${proj.seedKey}\0${rn.id}\0${rn.version}`;
      if (bodyInflightKey === reqKey) return;
      const cur = fullBodySig.peek();
      if (failedBodyKeys.has(reqKey) || (cur && cur.key === proj.seedKey && cur.body.id === rn.id && cur.body.version >= rn.version)) {
        cancelBodyFetch();
        return;
      }
      cancelBodyFetch();
      const ac = new AbortController();
      bodyAc = ac;
      bodyInflightKey = reqKey;
      const myGen = bodyGen;
      const targetKey = proj.seedKey;
      const targetId = rn.id;
      const targetVer = rn.version;
      const targetSid = proj.storeId !== 'default' ? proj.storeId : undefined;
      const markFailed = (): void => {
        if (failedBodyKeys.size >= 64) failedBodyKeys.clear();
        failedBodyKeys.add(reqKey);
      };
      void Promise.resolve().then(() => {
        if (sig.aborted || ac.signal.aborted || myGen !== bodyGen) return null;
        return fetchBody({ id: targetId, ...(targetSid ? { storeId: targetSid } : {}), signal: ac.signal });
      }).then((full) => {
        if (sig.aborted || ac.signal.aborted || myGen !== bodyGen) return;
        bodyAc = null;
        bodyInflightKey = '';
        if (full && full.id === targetId && full.version >= targetVer) {
          fullBodySig.value = { key: targetKey, body: full };
        } else {
          markFailed();
        }
      }, (err: unknown) => {
        if (sig.aborted || ac.signal.aborted || myGen !== bodyGen) return;
        bodyAc = null;
        bodyInflightKey = '';
        if (!isAbortError(err)) markFailed();
      });
    }, { signal: sig, owner: ctx.owner });

    const provHistorySig = computed(() => {
      const hd = historyDataSig.value;
      const s = threadProjection.value?.seed;
      const dg = s?.derivedGoals;
      if (!s || !dg?.length || hd.derivedGoals.has(s.node.id)) return hd;
      const hs = scopedHistory(history.state.value, historyScopeSig.value);
      if (hs?.fetched && !hs.notFound && !hs.error) return hd;
      const derivedGoals = new Map(hd.derivedGoals);
      derivedGoals.set(s.node.id, dg);
      return { nodes: hd.nodes, derivedGoals, threadOrigins: hd.threadOrigins };
    });
    prov.start(taskQuery, viewModel, threadProjection, provHistorySig, preserveBottomOnBarChange, () => drv.bumpEpoch());

    const syncThreadRender = (): void => {
      void scopeRev.value;
      const hScope = historyScopeSig.value;
      history.setScope(hScope);
      const vm = viewModel.value;
      if (!inChatSig.value) readStore.setPinnedOpen(pinOwner, '');
      if (currentRootId && currentRootId !== vm.rootId && vm.open) {
        const s = !feed.hidden ? feed.saveScroll() : null;
        if (s) {
          savedScrolls.set(currentRootId, s);
          if (savedScrolls.size > 32) savedScrolls.delete(savedScrolls.keys().next().value!);
        }
        pendingScroll = currentIsSq ? (savedScrolls.get(vm.rootId) ?? null) : null;
        if (currentIsSq) savedScrolls.delete(vm.rootId);
      } else if (!vm.open) {
        pendingScroll = null;
      }
      latestKnowledge = vm.knowledge;
      const closingFromRoute = !vm.open ? (currentRootId || currentRequestedId) : '';
      const suppressCloseRestore = skipAbortRestore;
      if (closingFromRoute || (vm.open && vm.requestedId !== currentRequestedId)) {
        skipAbortRestore = false;
      }
      currentRootId = vm.rootId;
      currentRequestedId = vm.requestedId;
      currentIsSq = vm.isSq;

      const ctxKey = vm.open ? vm.rootId : '';
      if (ctxKey !== lastContextKey) {
        lastContextKey = ctxKey;
        doc.dispatchEvent(new CustomEvent<ThreadOmniboxContext>('swarm:thread-context', {
          detail: buildThreadOmniboxContext(ctxKey),
        }));
      }

      if (!vm.open) {
        openRead.reset();
        emitThreadCrumb([], vm.activeChannel, vm.visibleCount, '');
        readStore.setPinnedOpen(pinOwner, '');
        syncHeaderUnread(0);
        setUnreadDivider(null);
        clearDivider('');
        wrap.hidden = true;
        wrap.dataset['open'] = 'false';
        wrap.setAttribute('aria-hidden', 'true');
        lastOpenedThread = '';
        lastRenderedThreadId = '';
        lastRepliesHydrating = false;
        hydrateScroll = null;
        feed.hasMore = false;
        let searchDirty = false;
        if (lastRowsRef !== null) { lastRowsRef = null; feed.items = []; searchDirty = true; }
        if (lastSearchMetaSig !== '') { lastSearchMetaSig = ''; searchDirty = true; }
        if (expandedAudits.peek().size > 0) expandedAudits.value = new Set();
        activityBar.clear();
        clearWaitHl();
        prov.clear();
        ts.hideEmpty();
        repliesTailEl.hidden = true;
        loader.sync(false, feed);
        if (wrap.dataset['loadState'] !== undefined) delete wrap.dataset['loadState'];
        rowStabilizer.reset();
        if (searchDirty) bumpSearchVersion();
        drv.bumpEpoch();
        if (!suppressCloseRestore && closingFromRoute && inChatSig.peek()) {
          queueMicrotask(() => queueMicrotask(() => {
            if (!sig.aborted && !currentRootId && !currentRequestedId && inChatSig.peek() && canRestoreFocus()) {
              bus.restoreFocusTo.value = closingFromRoute;
            }
          }));
        }
        return;
      }

      if (vm.wantBackfill) scheduleHistoryBackfill(history, hScope, vm.isOffline, sig);
      offlineOlderEl.hidden = !vm.offlineOlder;
      updateLayoutAttr();
      wrap.hidden = false;
      wrap.dataset['open'] = 'true';
      wrap.removeAttribute('aria-hidden');
      if (titleEl.textContent !== vm.title) titleEl.textContent = vm.title;
      const retainThreadRows = vm.hydrating
        && lastRenderedThreadId === vm.requestedId
        && lastRowsRef !== null
        && lastRowsRef.length > 0;
      if (!vm.hydrating && !vm.missing) {
        countEl.textContent = vm.displayReplyCount > 0
          ? (vm.displayReplyCount === 1 ? '1 reply' : `${vm.displayReplyCount} replies`)
          : '';
        countEl.hidden = vm.displayReplyCount === 0;
      } else if (!retainThreadRows) {
        countEl.textContent = '';
        countEl.hidden = true;
        syncHeaderUnread(0);
      }
      if (vm.missing || vm.hydrating) syncThreadCrumb(vm);
      const showLoader = vm.hydrating && !retainThreadRows;
      feed.hasMore = !vm.missing && !showLoader && vm.hasMore;
      if (vm.missing) setThreadMissingCard(stateCard, vm.offlineMissing);
      stateCard.hidden = !vm.missing;
      feed.hidden = vm.missing || showLoader;
      repliesTailEl.hidden = feed.hidden || !vm.repliesHydrating || vm.displayReplyCount <= vm.replyCount;
      loader.sync(showLoader, feed);
      if (vm.missing || showLoader) ts.hideEmpty();

      let searchDirty = false;
      const nextSearchMetaSig = `${vm.requestedId}\0${vm.rootId}\0${vm.title}\0${feed.hidden ? 1 : 0}\0${vm.missing ? 1 : 0}`;
      if (nextSearchMetaSig !== lastSearchMetaSig) {
        lastSearchMetaSig = nextSearchMetaSig;
        searchDirty = true;
      }
      if (vm.missing) {
        readStore.setPinnedOpen(pinOwner, '');
        syncHeaderUnread(0);
        setUnreadDivider(null);
        clearDivider('');
        lastRenderedThreadId = '';
        lastRepliesHydrating = false;
        hydrateScroll = null;
        if (lastRowsRef !== null) { lastRowsRef = null; feed.items = []; searchDirty = true; }
        activityBar.clear();
        clearWaitHl();
        prov.clear();
        openRead.reset();
        rowStabilizer.reset();
      } else if (!vm.hydrating) {
        const threadChanged = lastRenderedThreadId !== vm.requestedId;
        const rootChanged = dividerRootId !== vm.rootId;
        const repliesSettled = !threadChanged && !rootChanged && lastRepliesHydrating && !vm.repliesHydrating;
        if (threadChanged || rootChanged) { clearDivider(vm.rootId); clearWaitHl(); hydrateScroll = null; }
        const skipSettledPos = repliesSettled && checkHydrateScroll();
        const override = bus.readOverride.peek();
        const liveCursor = readStore.cursorFor(vm.rootId, override, vm.rootChannel);
        const wasPinnedVisible = !threadChanged && !rootChanged && (!repliesSettled || skipSettledPos) && isPaneVisible() && (feed.pinned.peek() || (!isScrollGestureActive(feed.scrollerElement) && isScrollerAtBottom()));
        if (!entryCursorCaptured) {
          if (!vm.repliesHydrating) {
            const entryCur = openRead.entryCursor(vm, override);
            if (entryCur !== null) {
              entryCursorCaptured = true;
              if (countUnreadThreadReplies(vm.replies, entryCur, vm.selfId) > 0) {
                dividerCursor = entryCur;
                dividerWasRead = false;
              }
            }
          }
        } else if (!wasPinnedVisible && (dividerCursor === null || dividerWasRead) && liveCursor !== null) {
          if (countUnreadThreadReplies(vm.replies, liveCursor, vm.selfId) > 0) {
            dividerCursor = liveCursor;
            dividerWasRead = false;
          }
        }
        lastRenderedThreadId = vm.requestedId;
        lastRepliesHydrating = vm.repliesHydrating;
        feed.streaming = vm.streaming;
        const rows = ts.filterRows(vm);
        const followSend = lastRowsRef !== rows ? isNewLocalSend(rows) : false;
        if (followSend) { dividerCursor = null; dividerWasRead = false; }
        const boundary = dividerCursor ? findThreadUnreadBoundary(rows, dividerCursor, vm.selfId) : null;
        setUnreadDivider(boundary?.unreadAfterKey ?? null);
        suppressPinSync = true;
        try {
          if (lastRowsRef !== rows) {
            lastRowsRef = rows;
            searchDirty = true;
            applyFeedItemsPreservingFocus(doc, feed, rows);
            preserveFeedBottom(feed, () => {
              const a = (latestActivityByMessage.size > 0 || latestQueueByMessage.size > 0)
                && syncMountedFeedActivity(feed, latestActivityByMessage, latestActivityByMessage, agentLinks, latestQueueByMessage, latestQueueByMessage);
              return prov.resync() || a;
            }, { visible: !threadChanged && (!repliesSettled || skipSettledPos) && !pendingInitialPosition && isPaneVisible() });
          }
          if (threadChanged) {
            if (!vm.repliesHydrating || !pendingScroll) positionOnOpen(boundary?.firstUnreadKey ?? null);
          } else if (followSend) {
            pendingInitialPosition = false;
            pendingFirstUnreadKey = null;
            feed.jumpToLatest();
          } else if (skipSettledPos) {
            pendingInitialPosition = false;
            pendingFirstUnreadKey = null;
            if (wasPinnedVisible) feed.jumpToLatest();
          } else if (repliesSettled && (boundary?.firstUnreadKey || pendingScroll || vm.replies.length > 0)) {
            positionOnOpen(boundary?.firstUnreadKey ?? null);
          } else if (pendingInitialPosition && !pendingFirstUnreadKey && boundary) {
            pendingFirstUnreadKey = boundary.firstUnreadKey;
          }
          if (vm.repliesHydrating && vm.replies.length > 0) {
            if (hydrateScroll !== -1) syncHydrateBase();
          } else if (!vm.repliesHydrating) {
            hydrateScroll = null;
          }
        } finally {
          suppressPinSync = false;
        }
        syncThreadReadState();
        if ((threadChanged || rootChanged) && expandedAudits.peek().size > 0) {
          expandedAudits.value = new Set();
        }
      } else {
        if (!retainThreadRows) { lastRepliesHydrating = false; hydrateScroll = null; }
        syncThreadReadState();
      }
      loader.setState({
        hasContent: !feed.hidden,
        loading: showLoader,
        offlineEmpty: vm.offlineMissing,
        hasFilter: !vm.missing && wrap.dataset['filterActive'] === 'true',
      });

      if (vm.requestedId !== lastOpenedThread) {
        lastOpenedThread = vm.requestedId;
        const intent = bus.threadOpenIntent.peek();
        const active = doc.activeElement as HTMLElement | null;
        const inComposer = Boolean(active?.closest?.('imp-omnibox, imp-composer'));
        const inOmnibox = active !== null && (inComposer || isEditableElement(active));
        const suppress = shouldSuppressAutoFocus(doc.defaultView);
        if (intent === 'inspect' || !inOmnibox || (suppress && inComposer)) {
          if (suppress && inComposer) active?.blur();
          if (wrap.tabIndex < 0) wrap.tabIndex = -1;
          wrap.focus({ preventScroll: true });
        }
      }
      if (searchDirty) bumpSearchVersion();
      drv.bumpEpoch();
    };
    effect(syncThreadRender, { signal: sig, owner: ctx.owner });
    // Flush frame-0 optimistic replies synchronously on P0 even when a prior P1 update already dirtied `viewModel`.
    effect(() => {
      if (bus.pendingSends.value.length > 0) untrack(syncThreadRender);
    }, { signal: sig, owner: ctx.owner, lane: 'P0' });

    // React to watermark changes without re-projecting rows.
    effect(() => {
      const st = readStore.state.value;
      const override = bus.readOverride.value;
      void readThreadWaitingProj(feed);
      const vm = viewModel.peek();
      if (!vm.open || vm.missing || !vm.rootId) return;
      if (st === null && override === null) {
        if (!vm.hydrating) syncHeaderUnread(0, undefined, undefined, undefined, undefined, vm.rootId);
        return;
      }
      if (!vm.hydrating && !vm.repliesHydrating && !entryCursorCaptured) {
        const cur = openRead.entryCursor(vm, override);
        if (cur !== null) {
          entryCursorCaptured = true;
          if (countUnreadThreadReplies(vm.replies, cur, vm.selfId) > 0) {
            dividerCursor = cur;
            dividerWasRead = false;
            const boundary = findThreadUnreadBoundary(vm.rows, cur, vm.selfId);
            setUnreadDivider(boundary?.unreadAfterKey ?? null);
            suppressPinSync = true;
            try { positionOnOpen(boundary?.firstUnreadKey ?? null); } finally { suppressPinSync = false; }
          }
        }
      }
      syncThreadReadState();
    }, { signal: sig, owner: ctx.owner });

    bindThreadMarkRead(bus, readStore, sig, () => viewModel.peek(), () => bus.readOverride.peek(), () => {
      clearDivider();
      setUnreadDivider(null);
      syncThreadReadState();
    });

    const prompts = bindThreadPrompts({
      doc, ctx, bus, feed, client: mountOpts.client, fetchFn: mountOpts.fetchFn, getStoreId, now: nowFn,
      previewStore, actorsQuery, taskQuery, threadIdSig, viewModel,
      preserveBottom: (fn) => preserveBottomOnBarChange(fn), onChange: () => drv.bumpEpoch(),
    });
    wrap.appendChild(prompts.el);

    let reviewQueryStarted = false;
    effect(() => {
      const tick = activityTick.value;
      clearActivityTimer();
      const clearMounted = (): void => {
        let changed = false;
        const hasAct = latestActivityByMessage.size > 0 || latestQueueByMessage.size > 0;
        const wasBar = !activityBar.el.hidden;
        if (hasAct || wasBar) {
          preserveBottomOnBarChange(() => {
            let layout = wasBar;
            if (hasAct) {
              const prev = latestActivityByMessage, prevQ = latestQueueByMessage;
              latestActivityByMessage = new Map();
              latestQueueByMessage = new Map();
              if (syncMountedFeedActivity(feed, prev, latestActivityByMessage, agentLinks, prevQ, latestQueueByMessage)) { changed = true; layout = true; }
            }
            if (activityBar.clear()) changed = true;
            return layout;
          });
        } else if (activityBar.clear()) {
          changed = true;
        }
        latestActivityByThread = new Map();
        prompts.setActivity(null);
        if (changed) drv.bumpEpoch();
      };
      if (!threadIdSig.value) {
        clearMounted();
        return;
      }
      const actors = actorsQuery.value.items;
      const wakeNodes = wakesQuery.value.items;
      const rawOptimistic = filterLiveOptimisticWakes(ctx.state, previewStore.optimisticWakes.value);
      const anyActive = hasAnyActiveTurn(actors);
      if (anyActive) void previewStore.version.value;
      if (actors.length === 0 || (!anyActive && wakeNodes.length === 0 && rawOptimistic.length === 0)) {
        clearMounted();
        return;
      }
      const vm = viewModel.value;
      if (vm.hydrating && lastRowsRef !== null && lastRowsRef.length > 0 && vm.messagesById.size === 0) {
        return;
      }
      if (!vm.open || vm.missing || vm.messagesById.size === 0) {
        clearMounted();
        return;
      }
      const rq = reviewQuerySig.value;
      const nowMs = nowFn();
      const { res, optimistic, byThread, byMessage, waitingByThread, waitingByMessage, lookupNode, nextExpiryMs } = projectLiveActivity(previewStore, {
        actors,
        wakeNodes,
        rawOptimistic,
        messagesById: vm.messagesById,
        edges: anyActive
          ? collectGraphEdges(ctx.state, [], actors, undefined, mountOpts.getEdges, live ? bus.liveEdges.value : undefined)
          : [],
        nodeLists: [taskQuery.value.items, rq ? rq.value.items : [], ...(threadProjection.peek()?.rootNode ? [([threadProjection.peek()!.rootNode!])] : [])],
        state: ctx.state,
        nowMs,
        previousByThread: latestActivityByThread,
        previousByMessage: latestActivityByMessage,
        threadRootId: vm.rootId,
        staleAfterSecs: mountOpts.staleAfterSecs,
        pendingWakeTtlMs: mountOpts.pendingWakeTtlMs,
      });
      const lookupTaskActiveForm = (taskId: string): string | null => {
        const n = lookupNode(taskId);
        const b = n && typeof n.body === 'object' && n.body !== null && !Array.isArray(n.body)
          ? (n.body as Record<string, unknown>)
          : null;
        const af = b?.['active_form'];
        return typeof af === 'string' && af.trim() ? af.trim() : null;
      };

      const prev = latestActivityByMessage, prevQ = latestQueueByMessage;
      latestActivityByMessage = byMessage;
      latestQueueByMessage = waitingByMessage;
      latestActivityByThread = byThread;
      const aborted = extractAbortedPartialMessages(msgQuery.peek().items);
      const previewModel = feed.hidden
        ? null
        : resolveThreadPreview({
            rootId: vm.rootId,
            activity: byThread.get(vm.rootId),
            turns: res.activeTurnsByThread.get(vm.rootId),
            startedMs: res.startedMsByThread.get(vm.rootId),
            optimistic,
            getTrace: (id) => { const tr = previewStore.getTrace(id); return tr && shouldSuppressTracePartial({ seq: tr.lastSeq, text: tr.thought }, aborted) ? undefined : tr; },
            lookupTaskActiveForm,
          });
      let changed = false;
      preserveBottomOnBarChange(() => {
        const rowChanged = syncMountedFeedActivity(feed, prev, byMessage, agentLinks, prevQ, waitingByMessage);
        const upd = activityBar.update(vm.rootId, previewModel, nowMs);
        changed = rowChanged || upd.changed;
        return rowChanged || upd.layoutChanged;
      });
      prompts.setActivity({
        rootId: vm.rootId, activity: byThread.get(vm.rootId), turns: res.activeTurnsByThread.get(vm.rootId),
        waiting: waitingByThread.get(vm.rootId), waitingByMessage, optimistic,
      });
      if (changed) drv.bumpEpoch();

      if (res.unresolvedRefs.length > 0 && !reviewQueryStarted && !sig.aborted) {
        reviewQueryStarted = true;
        reviewQuerySig.value = queryNodes(ctx.state, undefined, sig, ['review']);
      }

      activityExpiryTimer = scheduleActivityExpiry(nextExpiryMs, nowMs, sig, () => {
        activityExpiryTimer = null;
        activityTick.value = tick + 1;
      });
    }, { signal: sig, owner: ctx.owner });

    const claimedKeys = new Set<string>();
    const devId = resolveSenderDeviceId(doc.defaultView, mountOpts.deviceId);
    effect(() => {
      const vm = viewModel.value, qItems = queuedInputsQuery.value.items;
      if (!vm.open || vm.missing || !vm.rootId || qItems.length === 0 || sig.aborted) return;
      const callerPrincipal = formatHumanPrincipal(vm.selfId, vm.selfId);
      if (!callerPrincipal) return;
      void reconcileScopeReturnedDrafts({
        nodes: qItems, activeScopeId: `thread:${vm.rootId}`, callerPrincipal, deviceId: devId,
        transport: ctx.state, attemptedKeys: claimedKeys, signal: sig,
        onRestore: (d) => deliverRestoredReturnedDraft(d, { signal: sig, onRestoreDraft: mountOpts.onRestoreDraft, dispatch: ctx.dispatch }),
      });
    }, { signal: sig, owner: ctx.owner });

    ctx.registerCommand({
      id: 'swarm.thread.close',
      title: 'Close reply thread',
      description: 'Closes the active reply thread and restores focus to the originating message.',
      category: 'Chat',
      icon: 'x-circle',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: { type: 'object', additionalProperties: false, properties: { restoreFocus: { type: 'boolean' } } },
      run: (args) => ({ closed: closeThread(args['restoreFocus'] !== false) }),
    });
  };
}

export const mountSwarmThread: WidgetFactory = createSwarmThreadFactory();
