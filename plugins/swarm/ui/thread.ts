// swarm.thread — Collapsible reply thread over `reply_to` edges (zero chrome when idle; zero second composer; WORKBENCH.md §5.3).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, effect, signal } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import '@imp/components/drawer.js';
import type { ImpDrawer } from '@imp/components/drawer.js';
import { type ImpFeed, defineFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { defineIcon } from '@imp/components/icon.js';
import { type ImpNavStack, defineNavStack } from '@imp/components/nav_stack.js';
import { BOTTOM_THRESHOLD_PX } from '@imp/components/scroll.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { showToast } from '@imp/components/toast.js';
import { mergeChannelNodes } from './channel_crud.js';
import {
  type HistoryScope,
  type SwarmHistoryApiClient,
  createHistoryPager,
  createHttpHistoryApi,
  historyScopeKey,
  mergeHistoryEdges,
  mergeHistoryNodes,
  recordHydratedThread,
  resolveHistoryHasMore,
  resolveHistoryStoreId,
  scopedHistory,
  shouldAutoFetchHistory,
} from './history.js';
import {
  CHANNEL_QUERY_TAGS,
  MAIN_CHANNEL,
  buildChatBreadcrumbSegments,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  filterRepliesForRoot,
  formatUnreadCount,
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
  buildThreadRows,
  projectStoreGraph,
  resolveViewerHandle,
} from './graph.js';
import {
  type FrameChordDetail,
  type MessageRenderHooks,
  type RestoreDraftHandler,
  acquireSwarmBus,
  applyFeedItemsPreservingFocus,
  attachControlTooltip,
  bindSwarmResumeSync,
  collectGraphEdges,
  collectOutboxEntries,
  createAuxOverlayController,
  createLocalSendTracker,
  createStreamRowStabilizer,
  focusOmniboxInput,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryNodes,
  readRouteParam,
  refreshSwarmState,
  renderStreamRow,
  restoreFailedDraft,
  retrySwarmSend,
} from './message_body.js';
import {
  TAG_SWARM_WAKE,
  type ThreadActivity,
  type ThreadReadCursor,
  acquireThreadReadStore,
  countUnreadThreadReplies,
  findThreadUnreadBoundary,
  hasAnyActiveTurn,
} from './message_status.js';
import {
  acquireActivityPreviewStore,
  applyRowActivityWhenConnected,
  createThreadActivityBar,
  projectLiveActivity,
  resolveThreadPreview,
  scheduleActivityExpiry,
  syncMountedFeedActivity,
} from './activity_preview.js';
import { createSwarmReactionsController } from './reactions.js';

export const SWARM_THREAD_KIND = 'swarm.thread' as const;

export type ThreadLayoutMode = 'split' | 'drawer' | 'stack';

export function resolveThreadLayout(viewportWidth: number): ThreadLayoutMode {
  if (viewportWidth < 768) return 'stack';
  if (viewportWidth < 1024) return 'drawer';
  return 'split';
}

export interface ThreadOmniboxContext {
  readonly active: boolean;
  readonly threadId: string;
  readonly label: string;
  readonly clearCommand: 'swarm.thread.close';
}

/** Returns a concise human thread title when explicitly provided on the root node, else `'Thread'`. */
export function resolveThreadHeaderTitle(rootNode: NodeRecord | null | undefined): string {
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
  if (!clean) {
    return Object.freeze({ active: false, threadId: '', label: '', clearCommand: 'swarm.thread.close' });
  }
  return Object.freeze({
    active: true,
    threadId: clean,
    label: 'Replying in thread',
    clearCommand: 'swarm.thread.close',
  });
}

export const SWARM_THREAD_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    thread: Object.freeze({ type: 'string', maxLength: 128 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
  }),
});

export const SWARM_THREAD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_THREAD_KIND,
  title: 'Thread',
  description: 'Collapsible reply thread view over Store reply_to edges.',
  icon: 'message-circle',
  mode: 'module',
  entry: 'ui/dist/thread.js',
  slot: 'aside',
  order: 20,
  paramsSchema: SWARM_THREAD_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.clipboard', 'state.read', 'state.write',
    ]),
    reads: Object.freeze(['*']),
    writes: Object.freeze(['message', 'reply_to', 'mentions', 'cites', 'about', 'message_reactions']),
  }),
});

const KNOWLEDGE_ANY_TAGS = Object.freeze([
  'knowledge', 'artifact', 'aux', 'doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note',
]);

const EMPTY_MESSAGES: ReadonlyMap<string, GraphMessage> = new Map();
const EMPTY_REPLIES: readonly GraphMessage[] = [];
const UNREAD_DIVIDER_PEEK_PX = 36;

export interface SwarmThreadMountOptions {
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: RestoreDraftHandler;
  readonly getViewerUserName?: () => string;
  readonly historyApi?: SwarmHistoryApiClient;
  readonly fetchFn?: typeof fetch;
  readonly getStoreId?: () => string;
  readonly now?: () => number;
  readonly staleAfterSecs?: number;
  readonly pendingWakeTtlMs?: number;
}

export function createSwarmThreadFactory(mountOpts: SwarmThreadMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineFeed(); defineBadge(); defineButton(); defineIcon(); defineStateCard();
    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const readStore = acquireThreadReadStore(bus);
    const pinOwner = {};
    sig.addEventListener('abort', () => readStore.setPinnedOpen(pinOwner, ''), { once: true });
    const paramsSig = observeParams(ctx);

    const wrap = doc.createElement('aside');
    wrap.className = 'swarm-thread';
    wrap.tabIndex = -1;
    wrap.setAttribute('autofocus', '');
    wrap.dataset['surface'] = SWARM_THREAD_KIND;
    wrap.dataset['open'] = 'false';
    wrap.hidden = true;
    wrap.setAttribute('aria-hidden', 'true');
    wrap.setAttribute('aria-label', 'Thread');

    const updateLayoutAttr = (): void => {
      const w = win?.innerWidth ?? 1280;
      const layout = resolveThreadLayout(w);
      const inShell = Boolean(root.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['layout'] = layout;
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      if (header) header.hidden = inShell && layout === 'stack';
    };

    // Minimal 36px single-row header — Thread caption + subtle reply count + trailing icon-only x close (WORKBENCH.md §5.4).
    const header = doc.createElement('header');
    header.className = 'swarm-thread-header';

    updateLayoutAttr();
    win?.addEventListener('resize', updateLayoutAttr, { passive: true, signal: sig });

    const titleEl = Object.assign(doc.createElement('h2'), { className: 'swarm-thread-title', textContent: 'Thread' });
    const countEl = Object.assign(doc.createElement('span'), { className: 'swarm-thread-count' });
    const unreadBadge = doc.createElement('imp-badge') as ImpBadge;
    unreadBadge.className = 'swarm-thread-unread';
    unreadBadge.tone = 'accent';
    unreadBadge.variant = 'solid';
    unreadBadge.size = 'sm';
    unreadBadge.dataset['part'] = 'thread-unread';
    unreadBadge.hidden = true;

    const closeBtn = doc.createElement('imp-button') as ImpButton;
    closeBtn.className = 'swarm-thread-close';
    closeBtn.variant = 'ghost';
    closeBtn.size = 'sm';
    closeBtn.iconOnly = true;
    closeBtn.dataset['action'] = 'close-thread';
    closeBtn.setAttribute('aria-label', 'Close thread');
    closeBtn.appendChild(makeIconEl(doc, 'x'));
    attachControlTooltip(doc, wrap, closeBtn, 'Close thread', 'Escape');

    header.append(titleEl, countEl, unreadBadge, closeBtn);

    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.className = 'swarm-thread-state';
    stateCard.kind = 'empty';
    stateCard.icon = 'message-circle';
    stateCard.setAttribute('title', 'Thread not found');
    stateCard.description = 'This message is unavailable or has not synced yet.';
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
    const activityBar = createThreadActivityBar(doc, {
      signal: sig,
      now: nowFn,
      onLayoutToggle: (apply) => {
        preserveBottomOnBarChange(() => { apply(); return true; });
      },
    });

    wrap.append(header, stateCard, feed, activityBar.el);
    root.replaceChildren(wrap);

    const msgQuery = queryNodes(ctx.state, undefined, sig, ['message', 'post']);
    const knQuery = queryNodes(ctx.state, undefined, sig, KNOWLEDGE_ANY_TAGS);
    const chQuery = queryNodes(ctx.state, undefined, sig, CHANNEL_QUERY_TAGS);
    const taskQuery = queryNodes(ctx.state, undefined, sig, ['task']);
    const actorsQuery = queryNodes(ctx.state, undefined, sig, ['actor', 'agent']);
    const wakesQuery = queryNodes(ctx.state, undefined, sig, [TAG_SWARM_WAKE]);
    const reviewQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
    const activityTick = signal(0);
    let latestActivityByMessage: ReadonlyMap<string, ThreadActivity> = new Map();
    let latestActivityByThread: ReadonlyMap<string, ThreadActivity> = new Map();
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
    const historyApi = mountOpts.historyApi
      ?? (mountOpts.fetchFn ? createHttpHistoryApi({ fetchFn: mountOpts.fetchFn }) : undefined);
    const history = createHistoryPager({
      ...(historyApi ? { api: historyApi } : {}),
      getKnownNodes: () => msgQuery.peek().items,
      signal: sig,
    });
    feed.onLoadOlder = async () => {
      const qr = msgQuery.peek();
      if (qr.hasMore && qr.nextCursor !== null && qr.loadMore) { await qr.loadMore(); return; }
      await history.loadMore();
    };
    feed.onRefresh = async () => {
      bumpActivity();
      await refreshSwarmState(ctx.state, ctx.dispatch, { forceResync: true, activeView: getView() });
    };
    let latestKnowledge: ReadonlyMap<string, KnowledgeDoc> = new Map();
    let currentRootId = '';
    let currentRequestedId = '';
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
    const isNewLocalSend = createLocalSendTracker(bus);

    const isPaneVisible = (): boolean => {
      if (wrap.hidden || !wrap.isConnected) return false;
      if (doc.visibilityState === 'hidden') return false;
      if (getView() !== 'chat') return false;
      if (wrap.closest('[hidden]')) return false;
      const sc = feed.scrollerElement;
      return Boolean(sc && sc.clientHeight > 0 && sc.clientWidth > 0);
    };

    const isScrollerAtBottom = (): boolean => {
      const sc = feed.scrollerElement;
      if (!sc || sc.clientHeight <= 0) return false;
      return sc.scrollHeight - sc.clientHeight - sc.scrollTop <= BOTTOM_THRESHOLD_PX;
    };

    preserveBottomOnBarChange = (mutate: () => boolean): void => {
      const wasAtBottom = !pendingInitialPosition && isPaneVisible() && isScrollerAtBottom();
      const layoutChanged = mutate();
      if (wasAtBottom && layoutChanged) {
        feed.jumpToLatest();
      }
    };

    const setUnreadDivider = (key: string | null): void => {
      if (lastUnreadKey === key) return;
      lastUnreadKey = key;
      feed.unreadAfterKey = key;
    };

    const syncHeaderUnread = (count: number): void => {
      const n = Number.isFinite(count) && count > 0 ? Math.floor(count) : 0;
      if (n > 0) {
        const text = `${formatUnreadCount(n)} new`;
        const aria = n === 1 ? '1 unread reply' : `${n} unread replies`;
        if (unreadBadge.textContent !== text) unreadBadge.textContent = text;
        if (unreadBadge.getAttribute('aria-label') !== aria) unreadBadge.setAttribute('aria-label', aria);
        if (unreadBadge.hidden) unreadBadge.hidden = false;
        wrap.dataset['unreadCount'] = String(n);
      } else {
        if (!unreadBadge.hidden) unreadBadge.hidden = true;
        if (unreadBadge.textContent !== '') unreadBadge.textContent = '';
        unreadBadge.removeAttribute('aria-label');
        wrap.dataset['unreadCount'] = '0';
      }
    };

    const positionOnOpen = (firstUnreadKey: string | null): boolean => {
      const sc = feed.scrollerElement;
      if (!sc || sc.clientHeight <= 0 || sc.clientWidth <= 0) {
        pendingInitialPosition = true;
        pendingFirstUnreadKey = firstUnreadKey;
        return false;
      }
      pendingInitialPosition = false;
      pendingFirstUnreadKey = null;
      if (firstUnreadKey && feed.scrollToItem(firstUnreadKey, { align: 'start' })) {
        const dist = sc.scrollHeight - sc.clientHeight - sc.scrollTop;
        if (dist > BOTTOM_THRESHOLD_PX && sc.scrollTop > 0) {
          sc.scrollTop = Math.max(0, sc.scrollTop - UNREAD_DIVIDER_PEEK_PX);
        } else if (dist <= BOTTOM_THRESHOLD_PX) {
          feed.jumpToLatest();
        }
      } else {
        feed.jumpToLatest();
      }
      return true;
    };

    const closeThread = (restoreFocus = true): string => {
      const closing = currentRootId || currentRequestedId;
      if (!closing) return '';
      if (restoreFocus) bus.restoreFocusTo.value = closing;
      navigateSwarm(doc, bus, ctx, { view: 'chat', thread: '' });
      return closing;
    };

    const handleFrameChord = ({ chord }: FrameChordDetail): void => {
      if (chord === 'Mod+Shift+p') {
        void ctx.dispatch('workbench.omnibox.focus').then((r) => {
          if (!r.ok && r.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
        });
      } else if (chord === 'Mod+Shift+f') {
        void ctx.dispatch('workbench.feedback.open');
      } else if (chord === 'Escape') {
        overlays.close();
        closeThread(true);
      }
    };

    const overlays = createAuxOverlayController(wrap, sig, {
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
    });

    closeBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });
    backBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });

    // `Escape` or `ArrowLeft` (outside editable controls) dismisses the thread and restores focus to the root message.
    wrap.addEventListener('keydown', (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      const t = e.target as HTMLElement | null;
      const editable = t !== null && (t.isContentEditable || t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT');
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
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
      onOpenThread: () => {
        focusOmniboxInput(ctx, doc, sig);
      },
      onFilter: (q) => navigateSwarm(doc, bus, ctx, { view: 'chat', q }),
      onToggleAudit: () => { /* thread rows show replies chronologically */ },
      onRetry: (m) => { if (m.clientOpId) void retrySwarmSend(ctx.state, bus, m.clientOpId, m); },
      onRestoreDraft: (m) => {
        void restoreFailedDraft(ctx.state, bus, m, {
          dispatch: ctx.dispatch,
          ...(mountOpts.onRestoreDraft ? { onRestoreDraft: mountOpts.onRestoreDraft } : {}),
        }).then(({ restored }) => {
          showToast({
            message: restored ? 'Draft restored' : 'Omnibox unavailable — failed message kept',
            tone: restored ? 'neutral' : 'warn',
            durationMs: 2_500,
            document: doc,
          });
        });
      },
      onOpenAux: (ref, el) => overlays.openAux(ref, el),
      onHoverAux: (ref, el, entering) => overlays.hoverAux(ref, el, entering),
      onZoomImage: (att, el) => overlays.zoomImage(att, el),
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      signal: sig,
    };

    const rowStabilizer = createStreamRowStabilizer();
    let lastRenderedThreadId = '';

    const threadIdSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'thread', '').trim());
    const inChatSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'view', 'chat') === 'chat');
    const requestedChannelSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'channel', ''));
    const channelNodesSig = computed(() => mergeChannelNodes(chQuery.value.items, bus.channelOverlay.value));
    const registeredChannelsSig = computed(() => projectPluginChannels(channelNodesSig.value));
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
      getSelfId: () => selfIdSig.peek(),
      selfIdSignal: selfIdSig,
      signal: sig,
    });
    feed.renderItem = (row, _idx, prev) => {
      const el = renderStreamRow(doc, row, hooks, { inThread: true, ...(prev ? { prev } : {}) });
      if (row.kind === 'message') {
        applyRowActivityWhenConnected(el, row.message.id, () => latestActivityByMessage, sig);
        if (el !== prev) {
          reactions.attachRow(el, {
            id: row.message.id,
            createdAt: row.message.createdAt,
            compact: Boolean(row.compact),
            canReact: !row.message.pending && row.message.status !== 'failed',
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
    effect(() => {
      const hs = scopedHistory(history.state.value, historyScopeSig.value);
      const tid = threadIdSig.value;
      if (tid && hs && hs.fetched && !hs.notFound && hs.nodes.length > 0) {
        recordHydratedThread(bus, tid, hs.rootId ?? tid, hs.channel || MAIN_CHANNEL, hs.nodes);
      }
    }, { signal: sig, owner: ctx.owner });

    const viewModel = computed(() => {
      const threadId = threadIdSig.value;
      const registered = registeredChannelsSig.value;
      const userChannels = userChannelsSig.value;
      const visible = visibleChannelsSig.value;
      const activeChannel = resolveActiveChannel(requestedChannelSig.value, visible);
      if (!threadId) {
        return {
          open: false,
          requestedId: '',
          rootId: '',
          rootChannel: activeChannel,
          activeChannel,
          visibleCount: visible.length,
          title: 'Thread',
          rows: [] as readonly StreamRow[],
          replies: EMPTY_REPLIES,
          replyCount: 0,
          selfId: '',
          hydrating: false,
          missing: false,
          streaming: false,
          hasMore: false,
          wantBackfill: false,
          knowledge: latestKnowledge,
          messagesById: EMPTY_MESSAGES,
        };
      }
      const mq = msgQuery.value;
      const kq = knQuery.value;
      const hs = scopedHistory(history.state.value, historyScopeSig.value);
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      const selfId = selfIdSig.value;
      const msgNodes = hs ? mergeHistoryNodes(hs.nodes, mq.items) : mq.items;
      const nodes: NodeRecord[] = kq.items.length === 0 ? (msgNodes as NodeRecord[]) : [...msgNodes, ...kq.items];
      const edgeFocus = hs?.rootId || threadId;
      let liveEdges = collectGraphEdges(ctx.state, msgNodes, [], edgeFocus, mountOpts.getEdges);
      if (edgeFocus !== threadId) {
        liveEdges = mergeHistoryEdges(liveEdges, collectGraphEdges(ctx.state, msgNodes, [], threadId, mountOpts.getEdges));
      }
      const edges = hs ? mergeHistoryEdges(liveEdges, hs.edges) : liveEdges;
      const outbox = collectOutboxEntries(ctx.state, bus);
      const graph = projectStoreGraph(nodes, edges, { outbox, selfId });
      const target = graph.messagesById.get(threadId) ?? null;
      const hydratedRoot = hs?.rootId ? (graph.messagesById.get(hs.rootId) ?? null) : null;
      const rootMsg = target
        ? (target.rootId ? (graph.messagesById.get(target.rootId) ?? hydratedRoot ?? target) : target)
        : hydratedRoot;
      const unresolvedReplyRoot = Boolean(target && target.rootId && !graph.messagesById.has(target.rootId) && !hydratedRoot);
      const routedAbout = buildRoutedAboutIndex(taskQuery.value.items, registered, userChannels);
      const resolvedChannel = rootMsg
        ? resolveMessageChannel(rootMsg, registered, routedAbout, userChannels)
        : (activeChannel || MAIN_CHANNEL);
      const rootChannel = rootMsg && resolvedChannel === MAIN_CHANNEL && hs?.channel && hs.channel !== MAIN_CHANNEL
        ? hs.channel
        : resolvedChannel;
      const isOffline = syncPhase === 'offline' || mq.completeness === 'stale-offline';
      const rootId = rootMsg?.id ?? threadId;
      const rootNode = rootMsg ? msgNodes.find((n) => n.id === rootMsg.id) : undefined;
      const title = resolveThreadHeaderTitle(rootNode);
      const rawReplies = graph.repliesByRoot.get(rootId) ?? [];
      const replies = filterRepliesForRoot(rootChannel, rawReplies, registered);
      const canAutoFetch = shouldAutoFetchHistory(hs, mq.hasMore, mq.nextCursor, mq.completeness === 'complete', isOffline);
      const wantBackfill = canAutoFetch && (rootMsg === null || unresolvedReplyRoot || replies.length === 0);
      const hydrating = (rootMsg === null || unresolvedReplyRoot)
        && ((mq.completeness !== 'complete' && !isOffline) || wantBackfill || Boolean(hs?.loading));
      const missing = rootMsg === null && !hydrating;
      const hasMore = !missing && resolveHistoryHasMore(hs, mq.hasMore, mq.nextCursor);
      const rows = rootMsg
        ? rowStabilizer.stabilize(buildThreadRows(rootMsg, replies), graph.knowledgeById)
        : ([] as readonly StreamRow[]);
      const streaming = replies.length > 0 && replies[replies.length - 1]!.status === 'streaming';
      return {
        open: true,
        requestedId: threadId,
        rootId,
        rootChannel,
        activeChannel,
        visibleCount: visible.length,
        title,
        rows,
        replies,
        replyCount: replies.length,
        selfId,
        hydrating,
        missing,
        streaming,
        hasMore,
        wantBackfill,
        knowledge: graph.knowledgeById,
        messagesById: graph.messagesById,
      };
    });

    const drv = attachDrivable(wrap, {
      kind: SWARM_THREAD_KIND,
      key: SWARM_THREAD_KIND,
      label: 'Thread',
      state: () => {
        const vm = viewModel.peek();
        const unreadCount = vm.open && !vm.hydrating && !vm.missing
          ? countUnreadThreadReplies(vm.replies, readStore.cursorFor(vm.rootId, bus.readOverride.peek()), vm.selfId)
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

    let lastThreadCrumbSig = '';
    const emitThreadCrumb = (
      keys: readonly string[],
      channel: string,
      visibleCount: number,
      label: string,
      meta: string,
    ): void => {
      if (!label && !lastThreadCrumbSig) return;
      const chLabel = visibleChannelsSig.peek().find((c) => c.id === channel)?.label ?? channel;
      const sigKey = label ? `${keys.join('\0')}\x01${channel}\x01${chLabel}\x01${visibleCount > 1 ? 1 : 0}\x01${label}\x01${meta}` : '';
      if (sigKey === lastThreadCrumbSig) return;
      lastThreadCrumbSig = sigKey;
      const segments = buildChatBreadcrumbSegments(
        channel,
        visibleCount,
        label ? { label, ...(meta ? { meta } : {}) } : null,
        chLabel,
      );
      wrap.dispatchEvent(new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: {
          view: 'chat',
          keys: label ? keys : [`channel:${channel}`],
          segments,
        },
      }));
    };

    const syncThreadCrumb = (vm: ReturnType<typeof viewModel.peek>, unread: number): void => {
      if (!vm.open) return;
      const base = countEl.hidden ? '' : (countEl.textContent ?? '');
      const meta = base && unread > 0 ? `${base} · ${formatUnreadCount(unread)} new` : base;
      const crumbKeys = [vm.requestedId, vm.rootId].filter((k, idx, arr) => k.length > 0 && arr.indexOf(k) === idx);
      emitThreadCrumb(crumbKeys, vm.rootChannel, vm.visibleCount, vm.title, meta);
    };

    const syncThreadReadState = (): void => {
      if (sig.aborted || suppressPinSync) return;
      const vm = viewModel.peek();
      if (!vm.open || vm.missing || vm.hydrating || !vm.rootId) {
        readStore.setPinnedOpen(pinOwner, '');
        syncHeaderUnread(0);
        return;
      }
      const visible = isPaneVisible();
      if (visible && pendingInitialPosition) {
        suppressPinSync = true;
        try { positionOnOpen(pendingFirstUnreadKey); } finally { suppressPinSync = false; }
      }
      const atBottom = visible && (feed.pinned.peek() || isScrollerAtBottom());
      readStore.setPinnedOpen(pinOwner, atBottom ? vm.rootId : '');
      if (atBottom) {
        if (readStore.state.peek() !== null || bus.readOverride.peek() !== null) {
          readStore.markThreadRead(vm.rootId, vm.replies);
          if (dividerCursor !== null) dividerWasRead = true;
        }
        syncHeaderUnread(0);
        syncThreadCrumb(vm, 0);
      } else {
        const cur = readStore.cursorFor(vm.rootId, bus.readOverride.peek());
        const unread = countUnreadThreadReplies(vm.replies, cur, vm.selfId);
        if (unread > 0 && (dividerCursor === null || dividerWasRead) && cur !== null) {
          dividerCursor = cur;
          dividerWasRead = false;
          setUnreadDivider(findThreadUnreadBoundary(vm.rows, dividerCursor, vm.selfId)?.unreadAfterKey ?? null);
        } else if (unread === 0 && dividerCursor !== null) {
          dividerWasRead = true;
        }
        syncHeaderUnread(unread);
        syncThreadCrumb(vm, unread);
      }
    };

    feed.addEventListener('imp-pin-change', syncThreadReadState, { signal: sig });
    doc.addEventListener('visibilitychange', syncThreadReadState, { signal: sig });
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

    effect(() => {
      const vm = viewModel.value;
      const _inChat = inChatSig.value;
      void _inChat;
      latestKnowledge = vm.knowledge;
      currentRootId = vm.rootId;
      currentRequestedId = vm.requestedId;

      const ctxKey = vm.open ? vm.rootId : '';
      if (ctxKey !== lastContextKey) {
        lastContextKey = ctxKey;
        doc.dispatchEvent(new CustomEvent<ThreadOmniboxContext>('swarm:thread-context', {
          detail: buildThreadOmniboxContext(ctxKey),
        }));
      }

      if (!vm.open) {
        emitThreadCrumb([], vm.activeChannel, vm.visibleCount, '', '');
        readStore.setPinnedOpen(pinOwner, '');
        syncHeaderUnread(0);
        setUnreadDivider(null);
        dividerCursor = null;
        dividerWasRead = false;
        dividerRootId = '';
        entryCursorCaptured = false;
        pendingInitialPosition = false;
        pendingFirstUnreadKey = null;
        wrap.hidden = true;
        wrap.dataset['open'] = 'false';
        wrap.setAttribute('aria-hidden', 'true');
        lastOpenedThread = '';
        lastRenderedThreadId = '';
        feed.hasMore = false;
        if (lastRowsRef !== null) { lastRowsRef = null; feed.items = []; }
        activityBar.clear();
        rowStabilizer.reset();
        drv.bumpEpoch();
        return;
      }

      if (vm.wantBackfill) {
        const wantKey = historyScopeKey(historyScopeSig.peek());
        queueMicrotask(() => {
          if (!sig.aborted && history.state.peek().scopeKey === wantKey) void history.loadMore().catch(() => undefined);
        });
      }
      feed.hasMore = !vm.missing && !vm.hydrating && vm.hasMore;

      const inShell = Boolean(root.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      header.hidden = inShell && wrap.dataset['layout'] === 'stack';
      wrap.hidden = false;
      wrap.dataset['open'] = 'true';
      wrap.removeAttribute('aria-hidden');
      titleEl.textContent = vm.title;
      const retainThreadRows = vm.hydrating
        && lastRenderedThreadId === vm.requestedId
        && lastRowsRef !== null
        && lastRowsRef.length > 0;
      if (!vm.hydrating && !vm.missing) {
        countEl.textContent = vm.replyCount > 0
          ? (vm.replyCount === 1 ? '1 reply' : `${vm.replyCount} replies`)
          : '';
        countEl.hidden = vm.replyCount === 0;
      } else if (!retainThreadRows) {
        countEl.textContent = '';
        countEl.hidden = true;
        syncHeaderUnread(0);
      }
      if (vm.missing || vm.hydrating) syncThreadCrumb(vm, 0);
      stateCard.hidden = !vm.missing;
      feed.hidden = vm.missing || (vm.hydrating && !retainThreadRows);

      if (vm.missing) {
        readStore.setPinnedOpen(pinOwner, '');
        syncHeaderUnread(0);
        setUnreadDivider(null);
        dividerCursor = null;
        dividerWasRead = false;
        dividerRootId = '';
        entryCursorCaptured = false;
        pendingInitialPosition = false;
        pendingFirstUnreadKey = null;
        lastRenderedThreadId = '';
        if (lastRowsRef !== null) { lastRowsRef = null; feed.items = []; }
        activityBar.clear();
        rowStabilizer.reset();
      } else if (!vm.hydrating) {
        const threadChanged = lastRenderedThreadId !== vm.requestedId;
        const rootChanged = dividerRootId !== vm.rootId;
        if (threadChanged || rootChanged) {
          dividerRootId = vm.rootId;
          dividerCursor = null;
          dividerWasRead = false;
          entryCursorCaptured = false;
          pendingInitialPosition = false;
          pendingFirstUnreadKey = null;
        }
        const liveCursor = readStore.cursorFor(vm.rootId, bus.readOverride.peek());
        const wasPinnedVisible = !threadChanged && !rootChanged && isPaneVisible() && (feed.pinned.peek() || isScrollerAtBottom());
        if (!entryCursorCaptured && liveCursor !== null) {
          entryCursorCaptured = true;
          if (countUnreadThreadReplies(vm.replies, liveCursor, vm.selfId) > 0) {
            dividerCursor = liveCursor;
            dividerWasRead = false;
          }
        } else if (!wasPinnedVisible && (dividerCursor === null || dividerWasRead) && liveCursor !== null) {
          if (countUnreadThreadReplies(vm.replies, liveCursor, vm.selfId) > 0) {
            dividerCursor = liveCursor;
            dividerWasRead = false;
          }
        }
        lastRenderedThreadId = vm.requestedId;
        feed.streaming = vm.streaming;
        const followSend = lastRowsRef !== vm.rows ? isNewLocalSend(vm.rows) : false;
        if (followSend) { dividerCursor = null; dividerWasRead = false; }
        const boundary = dividerCursor ? findThreadUnreadBoundary(vm.rows, dividerCursor, vm.selfId) : null;
        setUnreadDivider(boundary?.unreadAfterKey ?? null);
        suppressPinSync = true;
        try {
          if (lastRowsRef !== vm.rows) {
            lastRowsRef = vm.rows;
            applyFeedItemsPreservingFocus(doc, feed, vm.rows);
            if (latestActivityByMessage.size > 0) {
              syncMountedFeedActivity(feed, latestActivityByMessage, latestActivityByMessage);
            }
          }
          if (threadChanged) {
            positionOnOpen(boundary?.firstUnreadKey ?? null);
          } else if (followSend) {
            pendingInitialPosition = false;
            pendingFirstUnreadKey = null;
            feed.jumpToLatest();
          } else if (pendingInitialPosition && !pendingFirstUnreadKey && boundary) {
            pendingFirstUnreadKey = boundary.firstUnreadKey;
          }
        } finally {
          suppressPinSync = false;
        }
        syncThreadReadState();
      }

      if (vm.requestedId !== lastOpenedThread) {
        lastOpenedThread = vm.requestedId;
        // Anchor keyboard focus on the thread container (not closeBtn, which would pop its tooltip uninvited and block mobile swipe-back)
        // whenever focus isn't already in the omnibox composer, so Escape / ArrowLeft / Tab work immediately.
        const intent = bus.threadOpenIntent.peek();
        const active = doc.activeElement as HTMLElement | null;
        const inOmnibox = active !== null && (active.isContentEditable || active.tagName === 'TEXTAREA' || active.tagName === 'INPUT' || active.closest('imp-omnibox') !== null);
        if (intent === 'inspect' || !inOmnibox) {
          if (wrap.tabIndex < 0) wrap.tabIndex = -1;
          wrap.focus({ preventScroll: true });
        }
      }
      drv.bumpEpoch();
    }, { signal: sig, owner: ctx.owner });

    // React to late persisted-watermark hydration, cross-tab sync, and `swarm.feed.mark_read` without re-projecting rows.
    effect(() => {
      const st = readStore.state.value;
      const override = bus.readOverride.value;
      const vm = viewModel.peek();
      if (!vm.open || vm.missing || vm.hydrating || !vm.rootId || (st === null && override === null)) return;
      if (!entryCursorCaptured) {
        const cur = readStore.cursorFor(vm.rootId, override);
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

    // Live per-message + bottom-of-thread agent activity: decoupled from `viewModel` so wake/turn/
    // heartbeat/trace SSE deltas mutate only `.swarm-entry-status` and `.swarm-thread-activity` in
    // place (preserving row DOM, scroll position when scrolled up, and omnibox/composer focus).
    let reviewQueryStarted = false;
    effect(() => {
      const tick = activityTick.value;
      clearActivityTimer();
      const clearMounted = (): void => {
        let changed = false;
        if (latestActivityByMessage.size > 0) {
          const prev = latestActivityByMessage;
          latestActivityByMessage = new Map();
          if (syncMountedFeedActivity(feed, prev, latestActivityByMessage)) changed = true;
        }
        latestActivityByThread = new Map();
        if (!activityBar.el.hidden) {
          preserveBottomOnBarChange(() => {
            if (activityBar.clear()) changed = true;
            return true;
          });
        } else if (activityBar.clear()) {
          changed = true;
        }
        if (changed) drv.bumpEpoch();
      };
      if (!threadIdSig.value) {
        clearMounted();
        return;
      }
      const actors = actorsQuery.value.items;
      const wakeNodes = wakesQuery.value.items;
      const rawOptimistic = previewStore.optimisticWakes.value;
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
      const { res, optimistic, byThread, byMessage, lookupNode, nextExpiryMs } = projectLiveActivity(previewStore, {
        actors,
        wakeNodes,
        rawOptimistic,
        messagesById: vm.messagesById,
        edges: anyActive ? collectGraphEdges(ctx.state, [], actors, undefined, mountOpts.getEdges) : [],
        nodeLists: [taskQuery.value.items, rq ? rq.value.items : []],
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

      const prev = latestActivityByMessage;
      latestActivityByMessage = byMessage;
      latestActivityByThread = byThread;
      let changed = syncMountedFeedActivity(feed, prev, byMessage);

      const previewModel = feed.hidden
        ? null
        : resolveThreadPreview({
            rootId: vm.rootId,
            activity: byThread.get(vm.rootId),
            turns: res.activeTurnsByThread.get(vm.rootId),
            startedMs: res.startedMsByThread.get(vm.rootId),
            optimistic,
            getTrace: previewStore.getTrace,
            lookupTaskActiveForm,
          });
      preserveBottomOnBarChange(() => {
        const upd = activityBar.update(vm.rootId, previewModel, nowMs);
        if (upd.changed) changed = true;
        return upd.layoutChanged;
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

    const closeCmd: CommandSpec = {
      id: 'swarm.thread.close',
      title: 'Close reply thread',
      description: 'Closes the active reply thread and restores focus to the originating message.',
      category: 'Chat',
      icon: 'x-circle',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: { restoreFocus: { type: 'boolean' } },
      },
      run: (args) => {
        const restore = args['restoreFocus'] !== false;
        const closed = closeThread(restore);
        return { closed };
      },
    };
    ctx.registerCommand(closeCmd);
  };
}

export const mountSwarmThread: WidgetFactory = createSwarmThreadFactory();

export interface ResponsiveChatStageOptions {
  readonly container: HTMLElement;
  readonly feedSlot: HTMLElement;
  readonly threadSlot: HTMLElement;
  readonly signal: AbortSignal;
  readonly onRequestCloseThread: () => void;
}

export interface ResponsiveChatStage {
  readonly layout: () => ThreadLayoutMode;
  sync(threadId: string, viewportWidth?: number): void;
}

/**
 * Adapts a `(swarm.feed, swarm.thread)` pair across the 3 WORKBENCH.md §5.3 breakpoints without remounting:
 * - `>= 1024px`: inline `360px` split pane
 * - `768..1023px`: `<imp-drawer side="end">` overlay sheet
 * - `< 768px`: `<imp-nav-stack>` full-screen push with RTL-aware inline-start edge swipe-back
 */
export function attachResponsiveChatStage(opts: ResponsiveChatStageOptions): ResponsiveChatStage {
  defineNavStack();
  const { container, feedSlot, threadSlot, signal: sig } = opts;
  const doc = container.ownerDocument;
  const win = doc.defaultView;

  container.classList.add('swarm-chat-stage');
  feedSlot.classList.add('swarm-chat-feed-slot');
  threadSlot.classList.add('swarm-chat-thread-slot');

  let drawer: ImpDrawer | null = null;
  let stack: ImpNavStack | null = null;
  let currentMode: ThreadLayoutMode | null = null;
  let currentThread = '';
  let syncing = false;

  const ensureDrawer = (): ImpDrawer => {
    if (drawer) return drawer;
    drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.className = 'swarm-chat-drawer';
    drawer.side = 'end';
    drawer.modal = false;
    drawer.setAttribute('aria-label', 'Thread');
    drawer.addEventListener('imp-close', () => {
      if (!syncing && currentMode === 'drawer' && currentThread) opts.onRequestCloseThread();
    }, { signal: sig });
    return drawer;
  };

  const ensureStack = (): ImpNavStack => {
    if (stack) return stack;
    stack = doc.createElement('imp-nav-stack') as ImpNavStack;
    stack.className = 'swarm-chat-nav-stack';
    stack.keepAlive = true;
    stack.addEventListener('imp-pop', () => {
      if (!syncing && currentMode === 'stack' && currentThread) opts.onRequestCloseThread();
    }, { signal: sig });
    return stack;
  };

  const sync = (threadId: string, viewportWidth = win?.innerWidth ?? 1280): void => {
    const mode = resolveThreadLayout(viewportWidth);
    const open = threadId.trim().length > 0;
    const prevScroll = feedSlot.querySelector<HTMLElement>('.imp-feed-viewport')?.scrollTop ?? null;
    syncing = true;
    try {
      currentThread = threadId.trim();
      container.dataset['layout'] = mode;
      container.dataset['threadOpen'] = open ? 'true' : 'false';

      if (mode !== currentMode) {
        currentMode = mode;
        if (drawer) drawer.open = false;
        if (mode === 'split') {
          container.replaceChildren(feedSlot, threadSlot);
        } else if (mode === 'drawer') {
          const d = ensureDrawer();
          d.replaceChildren(threadSlot);
          container.replaceChildren(feedSlot, d);
        } else {
          const s = ensureStack();
          container.replaceChildren(s);
          s.stack = [{ id: 'chat', title: 'Chat', view: feedSlot }];
        }
      }

      if (mode === 'split') {
        threadSlot.hidden = !open;
      } else if (mode === 'drawer') {
        threadSlot.hidden = false;
        const d = ensureDrawer();
        if (d.open !== open) d.open = open;
      } else {
        threadSlot.hidden = false;
        const s = ensureStack();
        if (open) {
          const id = `thread:${currentThread}`;
          if (s.activeId !== id) {
            s.stack = [
              { id: 'chat', title: 'Chat', view: feedSlot },
              { id, title: 'Thread', view: threadSlot },
            ];
          }
        } else if (s.canPop) {
          s.pop();
        }
      }

      if (prevScroll !== null) {
        const vp = feedSlot.querySelector<HTMLElement>('.imp-feed-viewport');
        if (vp && Math.abs(vp.scrollTop - prevScroll) > 1) vp.scrollTop = prevScroll;
      }
    } finally {
      syncing = false;
    }
  };

  win?.addEventListener('resize', () => sync(currentThread), { passive: true, signal: sig });
  sync('', win?.innerWidth ?? 1280);

  return {
    layout: () => currentMode ?? 'split',
    sync,
  };
}
