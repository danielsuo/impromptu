// swarm.feed — Fenwick-virtualized single chronological Omni-Chat stream (0 channels) + swarm.omnibox.mentions (WORKBENCH.md §§2.3, 5.2-5.3).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { ensureFocusVisible } from '@imp/core/focus.js';
import { computed, effect, signal } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type ImpAvatar, defineAvatar } from '@imp/components/avatar.js';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type ImpFeed, defineFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { defineIcon } from '@imp/components/icon.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { showToast } from '@imp/components/toast.js';
import {
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_TAG,
  bindFeedFilterEscape,
  buildChatBreadcrumbSegments,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  createChannelListController,
  filterMessagesForChannel,
  projectPluginChannels,
  resolveActiveChannel,
  resolveHiddenChannelFallback,
  resolveSendChannel,
} from './channels.js';
import {
  type AgentState,
  type ClassifyAgentOptions,
  type GraphMessage,
  type KnowledgeDoc,
  type MentionCandidate,
  SWARM_MENTIONS_PROVIDER_ID,
  type StreamRow,
  buildOmniRows,
  filterOmniMessages,
  formatHumanPrincipal,
  normalizePrincipal,
  projectAgents,
  projectStoreGraph,
  rankMentionCandidates,
  resolveAuxRef,
  resolveViewerHandle,
} from './graph.js';
import {
  type AnyUiState,
  DIRECT_EDGE_SCAN_LIMIT,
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
  createSwarmRefreshCommand,
  enqueueSwarmMessage,
  focusOmniboxInput,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryNodes,
  readRouteParam,
  renderStreamRow,
  restoreFailedDraft,
  retrySwarmSend,
} from './message_body.js';
import {
  type NodeLookupRef,
  TAG_SWARM_WAKE,
  type ThreadActivity,
  applyEntryActivity,
  hasAnyActiveTurn,
  projectThreadActivity,
  syncMountedFeedActivity,
} from './message_status.js';
import { createSwarmReactionsController } from './reactions.js';

export const SWARM_FEED_KIND = 'swarm.feed' as const;

export const SWARM_FEED_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    channel: Object.freeze({ type: 'string', maxLength: 64 }),
    q: Object.freeze({ type: 'string', maxLength: 512 }),
    thread: Object.freeze({ type: 'string', maxLength: 128 }),
    focus: Object.freeze({ type: 'string', maxLength: 128 }),
    view: Object.freeze({ type: 'string', maxLength: 32 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
    lastReadSeq: Object.freeze({ type: 'number', minimum: 0 }),
  }),
});

export const SWARM_FEED_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_FEED_KIND,
  title: 'Chat',
  description: 'Single chronological Omni-Chat stream projected over the shared Store graph.',
  icon: 'message-circle',
  mode: 'module',
  entry: 'ui/dist/feed.js',
  slot: 'main',
  order: 10,
  paramsSchema: SWARM_FEED_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.select', 'ui.clipboard', 'state.read', 'state.write',
    ]),
    reads: Object.freeze(['*']),
    writes: Object.freeze(['message', 'reply_to', 'mentions', 'cites', 'about', 'message_reactions']),
  }),
});

export const SWARM_SEND_ARGS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: false,
  properties: Object.freeze({
    text: Object.freeze({ type: 'string', maxLength: 196_608 }),
    body: Object.freeze({ type: 'string', maxLength: 196_608 }),
    replyTo: Object.freeze({ type: 'string', maxLength: 128 }),
    channel: Object.freeze({ type: 'string', maxLength: 64 }),
    author: Object.freeze({ type: 'string', maxLength: 64 }),
    clientOpId: Object.freeze({ type: 'string', maxLength: 128 }),
    id: Object.freeze({ type: 'string', maxLength: 128 }),
    createdAt: Object.freeze({ type: 'number' }),
    mentions: Object.freeze({ type: 'array', maxItems: 64, items: Object.freeze({ type: 'string', maxLength: 64 }) }),
    about: Object.freeze({ type: 'array', maxItems: 16, items: Object.freeze({ type: 'string', maxLength: 128 }) }),
    tags: Object.freeze({ type: 'array', maxItems: 16, items: Object.freeze({ type: 'string', maxLength: 64 }) }),
    attachments: Object.freeze({
      type: 'array',
      maxItems: 16,
      items: Object.freeze({
        type: 'object',
        additionalProperties: false,
        required: Object.freeze(['blobId', 'name', 'mime']),
        properties: Object.freeze({
          blobId: Object.freeze({ type: 'string', maxLength: 128 }),
          name: Object.freeze({ type: 'string', maxLength: 160 }),
          mime: Object.freeze({ type: 'string', maxLength: 96 }),
          size: Object.freeze({ type: 'number', minimum: 0 }),
          width: Object.freeze({ type: 'number', minimum: 1 }),
          height: Object.freeze({ type: 'number', minimum: 1 }),
        }),
      }),
    }),
  }),
});

const STATE_TONE: Readonly<Record<AgentState | 'role', BadgeTone>> = {
  error: 'danger', throttled: 'danger', blocked: 'warn', stale: 'warn',
  working: 'ok', idle: 'neutral', offline: 'neutral', role: 'accent',
};

export interface SwarmMentionsProviderOptions extends ClassifyAgentOptions {
  readonly signal: AbortSignal;
  readonly now?: () => number;
  readonly extraRoles?: readonly string[];
  readonly getViewerUserName?: () => string;
}

export interface SwarmMentionsProvider extends OmniboxProvider {
  readonly id: typeof SWARM_MENTIONS_PROVIDER_ID;
  candidates(query: string): readonly MentionCandidate[];
  renderCandidate(doc: Document, candidate: MentionCandidate): HTMLElement;
}

/** Renders a rich `@mention` completion row: `<imp-avatar>`, `@id`, role, and live `<imp-badge variant="dot">` status. */
export function renderMentionCandidate(doc: Document, candidate: MentionCandidate): HTMLElement {
  defineAvatar(); defineBadge(); defineIcon();
  const row = doc.createElement('div');
  row.className = 'swarm-mention-option';
  row.dataset['mentionId'] = candidate.id;
  row.dataset['online'] = candidate.online ? 'true' : 'false';
  row.dataset['kind'] = candidate.isRole ? 'role' : (candidate.isHuman ? 'human' : 'agent');

  const av = doc.createElement('imp-avatar') as ImpAvatar;
  av.size = 'sm';
  av.name = candidate.isRole ? candidate.role : candidate.handle;
  if (candidate.avatar) av.src = candidate.avatar;
  if (!candidate.isRole && !candidate.isHuman) {
    av.status = candidate.state === 'offline' ? 'offline'
      : candidate.state === 'working' ? 'online'
      : candidate.state === 'idle' ? 'idle'
      : 'busy';
  }

  const label = Object.assign(doc.createElement('span'), { className: 'swarm-mention-option-id', textContent: candidate.label });
  const role = Object.assign(doc.createElement('span'), {
    className: 'swarm-mention-option-role',
    textContent: candidate.isRole ? 'role' : (candidate.role || 'agent'),
  });
  const dot = doc.createElement('imp-badge') as ImpBadge;
  dot.variant = 'dot';
  dot.size = 'sm';
  dot.tone = STATE_TONE[candidate.state];
  dot.textContent = candidate.isRole ? (candidate.online ? 'online' : 'offline') : (candidate.isHuman ? 'user' : candidate.state);

  row.append(av, label, role, dot);
  return row;
}

/** Creates the `swarm.omnibox.mentions` `@` completion provider (online agents -> offline agents -> `@role:<role>`). */
export function createSwarmMentionsProvider(state: AnyUiState, opts: SwarmMentionsProviderOptions): SwarmMentionsProvider {
  const actorsQ = queryNodes(state, undefined, opts.signal, ['actor', 'agent']);
  const now = opts.now ?? Date.now;
  const listCandidates = (query: string): readonly MentionCandidate[] => {
    const nodes = actorsQ.peek().items;
    const edges = collectGraphEdges(state, [], nodes);
    const classified = projectAgents(nodes, edges, now(), opts);
    const humans: string[] = [];
    const viewerRaw = opts.getViewerUserName?.() ?? '';
    if (viewerRaw.trim()) humans.push(viewerRaw);
    for (const n of nodes) {
      if (n.deleted) continue;
      if (n.id.startsWith('human:') || n.tags.includes('human')) {
        const b = n.body;
        const raw = (typeof b['user_name'] === 'string' && b['user_name'])
          || (typeof b['name'] === 'string' && b['name'])
          || n.id;
        const norm = normalizePrincipal(raw, viewerRaw);
        if (norm.kind === 'human') humans.push(norm.id);
      }
    }
    return rankMentionCandidates(classified, query, opts.extraRoles, humans);
  };
  return {
    id: SWARM_MENTIONS_PROVIDER_ID,
    triggers: ['@'],
    candidates: listCandidates,
    renderCandidate: renderMentionCandidate,
    query: ({ query, signal }): readonly OmniboxItem[] => (signal.aborted || opts.signal.aborted ? [] : listCandidates(query).map((c) => ({
      id: c.id,
      label: c.label,
      description: c.description,
      category: c.isRole ? 'Roles' : (c.isHuman ? 'People' : (c.online ? 'Online' : 'Offline')),
      icon: c.isRole ? 'inbox' : (c.isHuman ? 'user' : 'bot'),
      insertText: c.insertText,
      keywords: c.role ? [c.handle, c.role] : [c.handle],
      scoreBoost: c.rank,
    }))),
  };
}

export interface SwarmFeedMountOptions {
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: RestoreDraftHandler;
  readonly getViewerUserName?: () => string;
  readonly now?: () => number;
  readonly staleAfterSecs?: number;
  readonly pendingWakeTtlMs?: number;
}

const KNOWLEDGE_ANY_TAGS = Object.freeze([
  'knowledge', 'artifact', 'aux', 'doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note',
]);

export function createSwarmFeedFactory(mountOpts: SwarmFeedMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineFeed(); defineButton(); defineBadge(); defineIcon(); defineStateCard();
    const doc = root.ownerDocument;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);

    const wrap = doc.createElement('section');
    wrap.className = 'swarm-feed';
    wrap.dataset['surface'] = SWARM_FEED_KIND;
    wrap.setAttribute('aria-label', 'Chat');

    // In-flow strip for active filter/mark-read pills; hidden (0px) when idle.
    const feedBar = doc.createElement('div');
    feedBar.className = 'swarm-feed-bar';
    feedBar.hidden = true;

    const pillBar = doc.createElement('div');
    pillBar.className = 'swarm-feed-pills';
    pillBar.hidden = true;

    const filterPill = doc.createElement('imp-button') as ImpButton;
    filterPill.className = 'swarm-filter-pill';
    filterPill.variant = 'secondary';
    filterPill.size = 'sm';
    filterPill.dataset['action'] = 'clear-filter';
    filterPill.hidden = true;
    const filterLabel = Object.assign(doc.createElement('span'), { className: 'swarm-filter-pill-text' });
    filterPill.append(makeIconEl(doc, 'filter'), filterLabel, makeIconEl(doc, 'x-circle'));

    const markReadBtn = doc.createElement('imp-button') as ImpButton;
    markReadBtn.className = 'swarm-mark-read-btn';
    markReadBtn.variant = 'secondary';
    markReadBtn.size = 'sm';
    markReadBtn.iconOnly = true;
    markReadBtn.dataset['action'] = 'mark-read';
    markReadBtn.setAttribute('aria-label', 'Mark all as read');
    markReadBtn.hidden = true;
    markReadBtn.appendChild(makeIconEl(doc, 'check-circle'));
    const markReadTip = attachControlTooltip(doc, wrap, markReadBtn, 'Mark all as read');

    pillBar.append(filterPill, markReadBtn);
    feedBar.appendChild(pillBar);

    // Honest empty/offline state card (hidden while initial snapshot hydrates).
    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.className = 'swarm-feed-state';
    stateCard.hidden = true;
    const clearFilterAction = doc.createElement('imp-button') as ImpButton;
    clearFilterAction.variant = 'secondary';
    clearFilterAction.size = 'sm';
    clearFilterAction.dataset['action'] = 'reset-filter';
    clearFilterAction.textContent = 'Clear filter';
    clearFilterAction.hidden = true;
    stateCard.appendChild(clearFilterAction);

    const feed = doc.createElement('imp-feed') as ImpFeed<StreamRow>;
    feed.className = 'swarm-feed-stream';
    feed.pin = 'bottom';
    feed.itemKey = (row) => row.key;

    wrap.append(feedBar, stateCard, feed);
    root.replaceChildren(wrap);

    const lastReadPersisted = ctx.state.local<number>('persisted', 'swarm.feed.lastReadSeq', -1);
    const entryWatermark = signal<number | null>(null);
    let watermarkLocked = false;
    const expandedAudits = signal<ReadonlySet<string>>(new Set());

    const msgQuery = queryNodes(ctx.state, undefined, sig, ['message', 'post']);
    const knQuery = queryNodes(ctx.state, undefined, sig, KNOWLEDGE_ANY_TAGS);
    const actorsQuery = queryNodes(ctx.state, undefined, sig, ['actor', 'agent']);
    const wakesQuery = queryNodes(ctx.state, undefined, sig, [TAG_SWARM_WAKE]);
    const taskQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
    const activityTick = signal(0);
    const nowFn = mountOpts.now ?? Date.now;
    let latestActivityByThread: ReadonlyMap<string, ThreadActivity> = new Map();
    let activityExpiryTimer: ReturnType<typeof setTimeout> | null = null;
    const clearActivityTimer = (): void => {
      if (activityExpiryTimer !== null) {
        clearTimeout(activityExpiryTimer);
        activityExpiryTimer = null;
      }
    };
    sig.addEventListener('abort', clearActivityTimer, { once: true });
    const chQuery = queryNodes(ctx.state, undefined, sig, [PLUGIN_CHANNEL_TAG]);
    const taskQuery = queryNodes(ctx.state, undefined, sig, ['task']);
    const channelList = createChannelListController(doc, wrap, {
      signal: sig,
      onSelect: (nextId) => {
        navigateSwarm(doc, bus, ctx, {
          view: 'chat',
          channel: nextId === MAIN_CHANNEL ? '' : nextId,
          thread: '',
        });
      },
    });
    let latestKnowledge: ReadonlyMap<string, KnowledgeDoc> = new Map();
    let latestHeadSeq = 0;
    let latestMessagesById: ReadonlyMap<string, GraphMessage> = new Map();
    let lastFocusedParam = '';
    let savedScrollBeforeThread: number | null = null;

    const handleFrameChord = ({ chord }: FrameChordDetail): void => {
      if (chord === 'Mod+Shift+p') {
        void ctx.dispatch('workbench.omnibox.focus').then((r) => {
          if (!r.ok && r.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
        });
      } else if (chord === 'Mod+Shift+f') {
        void ctx.dispatch('workbench.feedback.open');
      } else if (chord === 'Escape') {
        overlays.close();
        const openTid = readRouteParam(paramsSig.peek(), bus.route.peek(), 'thread', '');
        if (openTid) void ctx.dispatch('swarm.thread.close');
      }
    };

    const overlays = createAuxOverlayController(wrap, sig, {
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
    });

    const setFilter = (q: string): void => {
      navigateSwarm(doc, bus, ctx, { view: 'chat', q });
    };

    const openThread = (messageId: string, intent: 'reply' | 'inspect'): void => {
      const clean = messageId.trim();
      if (!clean) return;
      const rootId = latestMessagesById.get(clean)?.rootId || clean;
      savedScrollBeforeThread = feed.scrollerElement?.scrollTop ?? null;
      const keep = savedScrollBeforeThread;
      const restoreScroll = (): void => {
        if (keep !== null && feed.scrollerElement && Math.abs(feed.scrollerElement.scrollTop - keep) > 1) {
          feed.scrollerElement.scrollTop = keep;
        }
      };
      bus.threadOpenIntent.value = intent;
      bus.restoreFocusTo.value = null;
      navigateSwarm(doc, bus, ctx, { view: 'chat', thread: rootId }, {
        ...(intent === 'reply'
          ? {
              onSettled: () => {
                if (sig.aborted) return;
                focusOmniboxInput(ctx, doc, sig);
                restoreScroll();
              },
            }
          : {}),
      });
      // Preserve exact Omni-Chat scrollTop (<= 1px drift) across pane/drawer/stack open.
      restoreScroll();
    };

    const toggleAudit = (clusterKey: string): void => {
      const next = new Set(expandedAudits.peek());
      if (next.has(clusterKey)) next.delete(clusterKey); else next.add(clusterKey);
      expandedAudits.value = next;
    };

    const hooks: MessageRenderHooks = {
      getKnowledge: () => latestKnowledge,
      onOpenThread: (mid, intent) => openThread(mid, intent),
      onFilter: (q) => setFilter(q),
      onToggleAudit: toggleAudit,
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

    feed.onLoadOlder = async () => {
      const qr = msgQuery.peek();
      if (qr.hasMore && qr.loadMore) await qr.loadMore();
    };
    feed.onRefresh = async () => {
      await ctx.dispatch('swarm.feed.refresh').catch(() => undefined);
    };

    const applyMarkRead = (): { readonly prevWatermark: number | null; readonly prevPersisted: number; readonly nextSeq: number } => {
      const prevPersisted = lastReadPersisted.peek();
      const prevWatermark = entryWatermark.peek() ?? bus.readOverride.peek() ?? (prevPersisted >= 0 ? prevPersisted : null);
      const nextSeq = Math.max(latestHeadSeq, prevPersisted, 0);
      watermarkLocked = true;
      entryWatermark.value = nextSeq;
      try { lastReadPersisted.value = nextSeq; } catch { /* tainted */ }
      bus.readOverride.value = nextSeq;
      return { prevWatermark, prevPersisted, nextSeq };
    };

    const runMarkReadWithToast = (): { readonly lastReadSeq: number; readonly undo: () => void; readonly redo: () => void } => {
      const { prevWatermark, prevPersisted, nextSeq } = applyMarkRead();
      const restore = (): void => {
        watermarkLocked = true;
        entryWatermark.value = prevWatermark;
        try { lastReadPersisted.value = prevPersisted; } catch { /* tainted */ }
        bus.readOverride.value = prevWatermark;
      };
      const reapply = (): void => {
        watermarkLocked = true;
        entryWatermark.value = nextSeq;
        try { lastReadPersisted.value = nextSeq; } catch { /* tainted */ }
        bus.readOverride.value = nextSeq;
      };
      showToast({
        message: 'Marked as read',
        tone: 'neutral',
        durationMs: 5_000,
        undoLabel: 'Undo',
        undo: restore,
        document: doc,
      });
      return { lastReadSeq: nextSeq, undo: restore, redo: reapply };
    };

    filterPill.addEventListener('click', () => setFilter(''), { signal: sig });
    clearFilterAction.addEventListener('click', () => setFilter(''), { signal: sig });
    markReadBtn.addEventListener('click', () => { void ctx.dispatch('swarm.feed.mark_read'); }, { signal: sig });
    bindFeedFilterEscape(doc, filterPill, {
      hasFilter: () => filterSig.peek().trim().length > 0,
      hasOpenThread: () => activeThreadSig.peek().trim().length > 0,
      onClear: () => setFilter(''),
      signal: sig,
    });

    // Narrow route selectors so unrelated view switches & thread open/close never re-project or churn mounted rows.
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
      const el = renderStreamRow(doc, row, hooks, { inThread: false, ...(prev ? { prev } : {}) });
      if (row.kind === 'message') {
        if (latestActivityByThread.size > 0) {
          const id = row.message.id;
          const act = latestActivityByThread.get(id);
          if (act && !applyEntryActivity(el, act)) {
            queueMicrotask(() => {
              if (!sig.aborted && el.isConnected) applyEntryActivity(el, latestActivityByThread.get(id));
            });
          }
        }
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
    const paramReadSig = computed(() => {
      const r = paramsSig.value['lastReadSeq'];
      return typeof r === 'number' && Number.isFinite(r) ? r : null;
    });
    const inChatSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'view', 'chat') === 'chat');
    const filterSig = computed(() => (inChatSig.value ? readRouteParam(paramsSig.value, bus.route.value, 'q', '') : ''));
    const activeThreadSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'thread', ''));
    const requestedChannelSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'channel', ''));
    const registeredChannelsSig = computed(() => projectPluginChannels(chQuery.value.items));
    const visibleChannelsSig = computed(() => buildVisibleChannels(registeredChannelsSig.value));
    const activeChannelSig = computed(() => resolveActiveChannel(requestedChannelSig.value, visibleChannelsSig.value));
    const routedAboutSig = computed(() => buildRoutedAboutIndex(taskQuery.value.items, registeredChannelsSig.value));
    const focusSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'focus', ''));
    const edgeFocusThreadSig = computed(() => (
      msgQuery.value.items.length > DIRECT_EDGE_SCAN_LIMIT ? activeThreadSig.value : ''
    ));

    // Reactive projection: Store message + knowledge nodes + typed edges + optimistic outbox -> Omni-Chat rows.
    const projection = computed(() => {
      const mq = msgQuery.value;
      const kq = knQuery.value;
      const selfId = selfIdSig.value;
      const edgeFocus = edgeFocusThreadSig.value;
      const mergedNodes: NodeRecord[] = kq.items.length === 0
        ? (mq.items as NodeRecord[])
        : [...mq.items, ...kq.items];
      const edges = collectGraphEdges(ctx.state, mq.items, [], edgeFocus || undefined, mountOpts.getEdges);
      const outbox = collectOutboxEntries(ctx.state, bus);
      return {
        graph: projectStoreGraph(mergedNodes, edges, { outbox, selfId }),
        completeness: mq.completeness,
        selfId,
      };
    });

    const rowStabilizer = createStreamRowStabilizer();

    const rowsModel = computed(() => {
      const { graph, completeness, selfId } = projection.value;
      const q = filterSig.value;

      // Freeze unread watermark on initial entry so new incoming arrivals never erase the user's reading place.
      const paramRead = paramReadSig.value;
      const persisted = lastReadPersisted.value;
      const override = bus.readOverride.value;
      let wm = entryWatermark.value;
      if (!watermarkLocked && graph.omniMessages.length > 0) {
        const seed = override ?? paramRead ?? (persisted >= 0 ? persisted : null);
        if (seed !== null) {
          watermarkLocked = true;
          wm = seed;
        }
      } else if (override !== null && override !== wm) {
        wm = override;
      }

      const activeChannel = activeChannelSig.value;
      const registered = registeredChannelsSig.value;
      const routedAbout = routedAboutSig.value;
      const channelMessages = filterMessagesForChannel(graph.omniMessages, activeChannel, registered, routedAbout);
      const filtered = filterOmniMessages(channelMessages, q, graph.repliesByRoot);
      const rawBuilt = buildOmniRows(filtered, {
        unreadWatermarkSeq: wm,
        selfId,
        expandedAuditKeys: expandedAudits.value,
      });
      const stableRows = rawBuilt.rows.length > 0
        ? rowStabilizer.stabilize(rawBuilt.rows, graph.knowledgeById)
        : rawBuilt.rows;
      const built = stableRows === rawBuilt.rows ? rawBuilt : { ...rawBuilt, rows: stableRows };
      const anyStreaming = filtered.length > 0 && filtered[filtered.length - 1]!.status === 'streaming';
      return { graph, completeness, q, wm, activeChannel, channelMessages, filtered, built, anyStreaming };
    });

    let lastRowsRef: readonly StreamRow[] | null = null;
    let lastRenderedChannel: string = MAIN_CHANNEL;
    let lastRenderedFilter = '';
    const isNewLocalSend = createLocalSendTracker(bus);
    let lastUnreadKey: string | null | undefined;
    let lastFallbackReq = '';
    let lastChannelCrumbSig = '';

    const drv = attachDrivable(wrap, {
      kind: SWARM_FEED_KIND,
      key: SWARM_FEED_KIND,
      label: 'Chat',
      state: () => {
        const vm = rowsModel.peek();
        const visible = visibleChannelsSig.peek();
        return {
          totalMessages: vm.channelMessages.length,
          visibleMessages: vm.filtered.length,
          mountedRows: feed.mountedCount,
          unreadCount: vm.built.unreadCount,
          unreadMentionCount: vm.built.unreadMentionCount,
          unseenBelow: feed.unreadCount.peek(),
          pinned: feed.pinned.peek(),
          filter: vm.q,
          activeThread: activeThreadSig.peek(),
          activeChannel: vm.activeChannel,
          visibleChannels: visible.map((c) => c.id),
          channels: visible.length > 1 ? visible.length : 0,
        };
      },
    }, { signal: sig });

    // Keep the channel drawer, shared activeChannel, hidden-channel fallback, and Chat breadcrumb in sync.
    effect(() => {
      const visible = visibleChannelsSig.value;
      const registered = registeredChannelsSig.value;
      const requested = requestedChannelSig.value;
      const activeChannel = activeChannelSig.value;
      const openThreadId = activeThreadSig.value.trim();
      const chComplete = chQuery.value.completeness === 'complete';

      if (bus.activeChannel.peek() !== activeChannel) {
        bus.activeChannel.value = activeChannel;
      }
      channelList.update(visible, activeChannel, inChatSig.value);

      // Return viewers on a hidden/disabled/unknown channel to `main` after initial hydration.
      const trackThread = Boolean(openThreadId && registered.length > 0);
      const fb = resolveHiddenChannelFallback(
        requested, activeChannel, openThreadId, visible, registered,
        trackThread ? projection.value.graph.messagesById : latestMessagesById,
        trackThread ? routedAboutSig.value : routedAboutSig.peek(),
      );
      if (chComplete && fb) {
        if (lastFallbackReq !== fb.key) {
          lastFallbackReq = fb.key;
          navigateSwarm(doc, bus, ctx, fb.patch, { replace: true });
        }
      } else if (!fb) {
        lastFallbackReq = '';
      }

      if (openThreadId) {
        lastChannelCrumbSig = '';
      } else {
        const activeLabel = visible.find((c) => c.id === activeChannel)?.label ?? activeChannel;
        const segs = buildChatBreadcrumbSegments(activeChannel, visible.length, null, activeLabel);
        const crumbSig = `${visible.length > 1 ? 1 : 0}\0${activeChannel}\0${activeLabel}`;
        if (crumbSig !== lastChannelCrumbSig) {
          lastChannelCrumbSig = crumbSig;
          wrap.dispatchEvent(new CustomEvent('imp-workbench-detail', {
            bubbles: true,
            detail: {
              view: 'chat',
              keys: [`channel:${activeChannel}`],
              segments: segs,
            },
          }));
        }
      }
    }, { signal: sig, owner: ctx.owner });

    effect(() => {
      const vm = rowsModel.value;
      const focusId = focusSig.value;
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      latestKnowledge = vm.graph.knowledgeById;
      latestHeadSeq = vm.graph.headSeq;
      latestMessagesById = vm.graph.messagesById;
      channelList.syncUnread(
        vm.graph, vm.completeness === 'complete', vm.wm, selfIdSig.peek(),
        registeredChannelsSig.peek(), routedAboutSig.peek(),
      );
      if (watermarkLocked && entryWatermark.peek() !== vm.wm) {
        entryWatermark.value = vm.wm;
      }

      // In-flow filter & mark-read controls docked in feedBar (hidden when idle).
      const hasFilter = vm.q.trim().length > 0;
      const hasUnread = vm.built.unreadCount > 0;
      filterPill.hidden = !hasFilter;
      if (hasFilter && filterLabel.textContent !== vm.q) {
        filterLabel.textContent = vm.q;
        filterPill.title = vm.q;
        filterPill.setAttribute('aria-label', `Clear filter ${vm.q}`);
      }
      markReadBtn.hidden = !hasUnread;
      if (hasUnread) {
        const lbl = `Mark ${vm.built.unreadCount} unread as read`;
        markReadBtn.setAttribute('aria-label', lbl);
        markReadTip.text = lbl;
      }
      pillBar.hidden = !hasFilter && !hasUnread;
      feedBar.hidden = pillBar.hidden;

      // Monotonic hydration / offline / empty / populated states:
      // - Never flash the empty state or skeleton while initial query is incomplete (`loading` | `partial-cache`).
      // - Never wipe already-rendered rows across a transient incomplete sync/resync gap.
      const total = vm.graph.omniMessages.length;
      const count = vm.built.rows.length;
      const isOffline = syncPhase === 'offline' || vm.completeness === 'stale-offline';
      const isHydrating = total === 0 && vm.completeness !== 'complete' && !isOffline;
      const retainRendered = isHydrating && !hasFilter && lastRenderedChannel === vm.activeChannel && lastRowsRef !== null && lastRowsRef.length > 0;
      const isOfflineEmpty = total === 0 && isOffline;
      const isEmpty = !isHydrating && !isOfflineEmpty && count === 0;

      stateCard.hidden = !isOfflineEmpty && !isEmpty;
      feed.hidden = (isHydrating && !retainRendered) || isOfflineEmpty || isEmpty;

      if (isOfflineEmpty || isEmpty) {
        lastRenderedChannel = vm.activeChannel;
        lastRenderedFilter = vm.q;
        if (lastRowsRef !== null) { lastRowsRef = null; feed.items = []; }
        if (lastUnreadKey !== null) { lastUnreadKey = null; feed.unreadAfterKey = null; }
        rowStabilizer.reset();
      }
      if (isOfflineEmpty) {
        stateCard.kind = 'offline';
        stateCard.setAttribute('title', 'Offline');
        stateCard.description = 'Messages you send queue locally and deliver in order on reconnect.';
        stateCard.icon = 'wifi-off';
        clearFilterAction.hidden = true;
      } else if (isEmpty) {
        stateCard.kind = 'empty';
        if (hasFilter) {
          stateCard.setAttribute('title', 'No matching messages');
          stateCard.description = `No messages matched "${vm.q}".`;
          stateCard.icon = 'search';
          clearFilterAction.hidden = false;
        } else if (vm.activeChannel !== MAIN_CHANNEL) {
          stateCard.setAttribute('title', `No messages in ${vm.activeChannel}`);
          stateCard.description = `Activity routed to ${vm.activeChannel} will appear here.`;
          stateCard.icon = 'message-circle';
          clearFilterAction.hidden = true;
        } else {
          stateCard.setAttribute('title', 'Start the conversation');
          stateCard.description = 'Send a message or mention @agent in the omnibox below.';
          stateCard.icon = 'message-circle';
          clearFilterAction.hidden = true;
        }
      } else if (!isHydrating) {
        const streamChanged = lastRenderedChannel !== vm.activeChannel || lastRenderedFilter !== vm.q;
        lastRenderedChannel = vm.activeChannel;
        lastRenderedFilter = vm.q;
        feed.streaming = vm.anyStreaming;
        if (lastUnreadKey !== vm.built.unreadAfterKey) {
          lastUnreadKey = vm.built.unreadAfterKey;
          feed.unreadAfterKey = vm.built.unreadAfterKey;
        }
        let followSend = false;
        if (lastRowsRef !== vm.built.rows) {
          followSend = isNewLocalSend(vm.built.rows);
          lastRowsRef = vm.built.rows;
          applyFeedItemsPreservingFocus(doc, feed, vm.built.rows);
        }
        if (focusId && focusId !== lastFocusedParam && vm.graph.messagesById.has(focusId)) {
          lastFocusedParam = focusId;
          const target = vm.graph.messagesById.get(focusId)!;
          if (streamChanged) feed.jumpToLatest();
          feed.scrollToItem(target.rootId ?? target.id, { align: 'center', focus: true });
        } else {
          if (streamChanged || followSend) feed.jumpToLatest();
          if (!focusId) lastFocusedParam = '';
        }
      }
      drv.bumpEpoch();
    }, { signal: sig, owner: ctx.owner });

    // Live pre-LLM per-thread agent activity: decoupled from `rowsModel` so wake/turn/heartbeat
    // deltas mutate only `.swarm-entry-status` in place (zero row churn, zero DOM flicker).
    let taskQueryStarted = false;
    effect(() => {
      const actors = actorsQuery.value.items;
      const wakeNodes = wakesQuery.value.items;
      const tq = taskQuerySig.value;
      const taskItems = tq ? tq.value.items : [];
      const tick = activityTick.value;
      clearActivityTimer();

      const anyActive = hasAnyActiveTurn(actors);
      if (actors.length === 0 || (!anyActive && wakeNodes.length === 0)) {
        if (latestActivityByThread.size > 0) {
          const prev = latestActivityByThread;
          latestActivityByThread = new Map();
          if (syncMountedFeedActivity(feed, prev, latestActivityByThread)) drv.bumpEpoch();
        }
        return;
      }

      const messagesById = projection.value.graph.messagesById;
      const edges = anyActive
        ? collectGraphEdges(ctx.state, [], actors, undefined, mountOpts.getEdges)
        : [];
      let taskById: Map<string, NodeRecord> | null = null;
      const stateNodeFn = typeof ctx.state.node === 'function' ? ctx.state.node.bind(ctx.state) : null;
      const lookupNode = (id: string): NodeLookupRef | undefined => {
        if (taskItems.length > 0) {
          if (!taskById) {
            taskById = new Map();
            for (const tn of taskItems) taskById.set(tn.id, tn);
          }
          const hit = taskById.get(id);
          if (hit) return hit;
        }
        return stateNodeFn ? stateNodeFn(id).value : undefined;
      };

      const nowMs = nowFn();
      const res = projectThreadActivity({
        actors,
        wakeNodes,
        messagesById,
        edges,
        lookupNode,
        nowMs,
        previousByThread: latestActivityByThread,
        ...(mountOpts.staleAfterSecs !== undefined ? { staleAfterSecs: mountOpts.staleAfterSecs } : {}),
        ...(mountOpts.pendingWakeTtlMs !== undefined ? { pendingWakeTtlMs: mountOpts.pendingWakeTtlMs } : {}),
      });

      const prev = latestActivityByThread;
      latestActivityByThread = res.byThread;
      if (syncMountedFeedActivity(feed, prev, res.byThread)) drv.bumpEpoch();

      if (res.unresolvedRefs.length > 0 && !taskQueryStarted && !sig.aborted) {
        taskQueryStarted = true;
        taskQuerySig.value = queryNodes(ctx.state, undefined, sig, ['task', 'review']);
      }

      if (res.nextExpiryMs !== null && !sig.aborted) {
        const delay = Math.max(25, Math.min(60_000, res.nextExpiryMs - nowMs + 25));
        activityExpiryTimer = setTimeout(() => {
          activityExpiryTimer = null;
          if (!sig.aborted) activityTick.value = tick + 1;
        }, delay);
      }
    }, { signal: sig, owner: ctx.owner });

    // Restore keyboard focus directly to the originating message when `swarm.thread` closes (`0px` scroll drift).
    effect(() => {
      const targetId = bus.restoreFocusTo.value;
      if (!targetId) return;
      bus.restoreFocusTo.value = null;
      const scroller = feed.scrollerElement;
      const preTop = savedScrollBeforeThread ?? scroller?.scrollTop ?? 0;
      savedScrollBeforeThread = null;
      const mountedArticle = feed.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${CSS.escape(targetId)}"]`);
      const mountedWrap = mountedArticle?.closest<HTMLElement>('[data-feed-key]') ?? mountedArticle;
      if (mountedWrap) {
        if (mountedWrap.tabIndex < 0) mountedWrap.tabIndex = 0;
        mountedWrap.focus({ preventScroll: true });
        ensureFocusVisible(mountedWrap);
        if (scroller && Math.abs(scroller.scrollTop - preTop) > 1) scroller.scrollTop = preTop;
      } else {
        feed.scrollToItem(targetId, { align: 'nearest', focus: true });
      }
    }, { signal: sig, owner: ctx.owner });

    // Register typed doors commands on WidgetContext.
    const sendCmd: CommandSpec = {
      id: 'swarm.message.send',
      title: 'Send message',
      description: 'Posts a message or thread reply to the shared Store graph with optimistic offline queueing.',
      category: 'Chat',
      icon: 'send',
      door: 'two-way',
      capabilities: ['state.write'],
      argsSchema: SWARM_SEND_ARGS_SCHEMA,
      expose: { omnibox: false, webmcp: 'direct' },
      run: async (args, cmdCtx) => {
        const text = typeof args['text'] === 'string'
          ? args['text']
          : (typeof args['body'] === 'string' ? args['body'] : '');
        const attachments = Array.isArray(args['attachments'])
          ? (args['attachments'] as { blobId: string; name: string; mime: string; size?: number; width?: number; height?: number }[])
          : [];
        if (!text.trim() && attachments.length === 0) {
          throw new Error('Message text or attachment required');
        }
        const replyTo = typeof args['replyTo'] === 'string' && args['replyTo'].trim() ? args['replyTo'].trim() : null;
        const createdAt = typeof args['createdAt'] === 'number' && Number.isFinite(args['createdAt']) ? args['createdAt'] : Date.now();
        const opId = typeof args['clientOpId'] === 'string' && args['clientOpId'].trim() ? args['clientOpId'].trim() : cmdCtx.clientOpId;
        const preSendHeadSeq = latestHeadSeq;
        const author = formatHumanPrincipal(
          typeof args['author'] === 'string' ? args['author'] : undefined,
          selfIdSig.peek(),
        );
        const targetChannel = resolveSendChannel({
          replyTo,
          explicitChannel: typeof args['channel'] === 'string' ? args['channel'] : null,
          activeChannel: activeChannelSig.peek(),
          registered: registeredChannelsSig.peek(),
          visible: visibleChannelsSig.peek(),
          lookupMessage: (id) => latestMessagesById.get(id),
          routedAboutIds: routedAboutSig.peek(),
        });
        const entry = await enqueueSwarmMessage(ctx.state, bus, {
          text,
          replyTo,
          ...(targetChannel !== MAIN_CHANNEL ? { channel: targetChannel } : {}),
          createdAt,
          clientOpId: opId,
          author,
          ...(typeof args['id'] === 'string' ? { id: args['id'] } : {}),
          ...(attachments.length ? { attachments } : {}),
          ...(Array.isArray(args['about']) ? { about: args['about'] as string[] } : {}),
          ...(Array.isArray(args['tags']) ? { tags: args['tags'] as string[] } : {}),
        });
        if (entry.status === 'failed' || entry.status === 'conflict') {
          const reason = entry.error?.message
            ?? entry.conflict?.reason
            ?? (entry.status === 'conflict' ? 'Message send conflicted' : 'Message send failed');
          throw new Error(reason);
        }
        // User send or thread reply advances the frozen unread watermark strictly in `seq` space
        // (never mixing epoch-ms `createdAt` into monotonic `body.seq` streams; self rows are excluded from unread).
        if (watermarkLocked && (entry.status === 'acked' || entry.status === 'queued' || entry.status === 'inflight')) {
          const prevPersisted = lastReadPersisted.peek();
          const nextWm = Math.max(preSendHeadSeq, prevPersisted);
          if (nextWm >= 0) {
            entryWatermark.value = nextWm;
            try { lastReadPersisted.value = nextWm; } catch { /* tainted */ }
            bus.readOverride.value = nextWm;
          }
        }
        const isPending = entry.status === 'queued' || entry.status === 'inflight';
        const isUnknown = entry.status === 'unknown';
        const activeView = readRouteParam(paramsSig.peek(), bus.route.peek(), 'view', 'chat');
        if (activeView !== 'chat' && !isUnknown) {
          const dest = isPending
            ? (replyTo ? 'Queued for Thread' : 'Queued for Chat')
            : (replyTo ? 'Sent to Thread' : 'Sent to Chat');
          showToast({
            message: dest,
            tone: 'neutral',
            durationMs: 2_500,
            action: { label: 'View', onAction: () => { navigateSwarm(doc, bus, ctx, { view: 'chat', ...(replyTo ? { thread: replyTo } : {}) }); } },
            document: doc,
          });
        }
        return {
          value: { clientOpId: entry.clientOpId, status: entry.status },
          outcome: isUnknown ? 'unknown' : isPending ? 'pending' : 'applied',
        };
      },
    };

    const retryCmd: CommandSpec = {
      id: 'swarm.message.retry',
      title: 'Retry failed message',
      description: 'Retries a failed optimistic message send with a fresh idempotency key.',
      category: 'Chat',
      icon: 'refresh-cw',
      door: 'two-way',
      capabilities: ['state.write'],
      argsSchema: { type: 'object', additionalProperties: false, required: ['clientOpId'], properties: { clientOpId: { type: 'string', maxLength: 128 } } },
      expose: { omnibox: false, webmcp: 'inspect' },
      run: async (args) => {
        const opId = String(args['clientOpId'] ?? '');
        let fb: GraphMessage | undefined;
        for (const m of latestMessagesById.values()) if (m.clientOpId === opId) { fb = m; break; }
        const res = await retrySwarmSend(ctx.state, bus, opId, fb);
        if (!res) return { retried: false, status: 'missing' };
        if (res.status === 'failed' || res.status === 'conflict') {
          throw new Error(res.error?.message ?? res.conflict?.reason ?? 'Message retry failed');
        }
        return {
          value: { retried: true, clientOpId: res.clientOpId, status: res.status },
          outcome: res.status === 'unknown'
            ? 'unknown'
            : (res.status === 'queued' || res.status === 'inflight')
            ? 'pending'
            : 'applied',
        };
      },
    };

    const markReadCmd: CommandSpec = {
      id: 'swarm.feed.mark_read',
      title: 'Mark chat as read',
      description: 'Advances the Omni-Chat read watermark to the latest message with one-tap Undo.',
      category: 'Chat',
      icon: 'check-circle',
      door: 'two-way',
      capabilities: ['state.write'],
      argsSchema: { type: 'object', additionalProperties: false },
      run: () => {
        const r = runMarkReadWithToast();
        return { value: { lastReadSeq: r.lastReadSeq }, undo: r.undo, redo: r.redo, undoToast: true };
      },
    };

    const filterCmd: CommandSpec = {
      id: 'swarm.feed.filter',
      title: 'Find in chat',
      description: 'Filters Omni-Chat by text, @agent, about:<node>, cites:<doc>, or tag.',
      category: 'Chat',
      icon: 'search',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: { type: 'object', additionalProperties: false, properties: { q: { type: 'string', maxLength: 512 } } },
      run: (args) => {
        const prev = readRouteParam(paramsSig.peek(), bus.route.peek(), 'q', '');
        const next = typeof args['q'] === 'string' ? args['q'] : '';
        setFilter(next);
        return { value: { q: next }, undo: () => setFilter(prev), redo: () => setFilter(next) };
      },
    };

    const openThreadCmd: CommandSpec = {
      id: 'swarm.thread.open',
      title: 'Open reply thread',
      description: 'Opens the collapsible reply thread for a message in Omni-Chat.',
      category: 'Chat',
      icon: 'message-circle',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        required: ['threadId'],
        properties: {
          threadId: { type: 'string', maxLength: 128 },
          intent: { type: 'string', enum: ['reply', 'inspect'] },
        },
      },
      expose: { omnibox: false, webmcp: 'direct' },
      run: (args) => {
        const tid = String(args['threadId'] ?? '');
        const intent = args['intent'] === 'inspect' ? 'inspect' : 'reply';
        openThread(tid, intent);
        return { threadId: tid };
      },
    };

    const openAuxCmd: CommandSpec = {
      id: 'swarm.aux.open',
      title: 'Open referenced document',
      description: 'Opens a Store knowledge or artifact document in the read-only dialog viewer.',
      category: 'Chat',
      icon: 'file',
      door: 'read',
      capabilities: ['ui.read', 'state.read'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        required: ['id'],
        properties: {
          id: { type: 'string', maxLength: 128 },
          scheme: { type: 'string', enum: ['aux', 'artifact'] },
        },
      },
      expose: { omnibox: false, webmcp: 'direct' },
      run: (args) => {
        const raw = String(args['id'] ?? '').trim();
        const scheme: 'aux' | 'artifact' = args['scheme'] === 'artifact' || raw.startsWith('artifact://') ? 'artifact' : 'aux';
        const ref = resolveAuxRef(scheme, raw, latestKnowledge);
        overlays.openAux(ref, null);
        return { uri: ref.uri, resolved: ref.resolved, title: ref.title };
      },
    };

    const getView = (): string => readRouteParam(paramsSig.peek(), bus.route.peek(), 'view', 'chat');
    const bumpActivity = (): void => { activityTick.value = activityTick.peek() + 1; };
    bindSwarmResumeSync(doc, ctx, bus, bumpActivity, getView);
    const refreshCmd = createSwarmRefreshCommand(ctx, getView, bumpActivity);

    for (const cmd of [sendCmd, retryCmd, markReadCmd, filterCmd, openThreadCmd, openAuxCmd, refreshCmd]) {
      ctx.registerCommand(cmd);
    }
  };
}

export const mountSwarmFeed: WidgetFactory = createSwarmFeedFactory();
