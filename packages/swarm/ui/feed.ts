// swarm.feed — virtualized Omni-Chat stream + swarm.omnibox.mentions.

import type { ImpClient } from '@imp/core/host/client.js';
import type { CommandSpec, JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, createScope, effect, signal, untrack } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import type { ImpAvatar } from '@imp/components/avatar.js';
import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import { FEED_UNREAD_START_KEY, type FeedScrollState, type ImpFeed, defineFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { attachMessageSelectScope } from '@imp/components/message_helpers.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { showToast } from '@imp/components/toast.js';
import type { ChannelsApiClient } from './channel_crud.js';
import {
  createDelayedLoader,
  getProvenanceParsers,
  hasWaitingActivityHint,
  isSwarmAuthBlocked,
  filterEnabledChannels,
  onWaitingActivityHint,
  readNodeWaiting,
  syncClearFilterAction,
} from './channel_mute.js';
import { MAIN_CHANNEL, bindFeedChannels, bindFeedFilterEscape } from './channels.js';
import {
  attachFeedChannelRead,
  canProbeReadHead,
  countFeedChannelMentions,
  countFeedChannelUnread,
  createFeedFilterController,
  createFeedReadMetaQueue,
  describeEmptyChatFilter,
  probeChannelReadHead,
  serializeChatFilter,
  syncMarkReadControl,
} from './feed_read.js';
import { ensureReactionTrigger } from './mention_mask.js';
import { bindFeedAudience, bindReadStoreReset, filterLiveOptimisticWakes } from './outbox.js';
import {
  type HistoryScope,
  type ReadSeedGate,
  type SwarmHistoryApiClient,
  bindHistoryScopeGuard,
  buildFeedThreadSeed,
  canShowWarmChannel,
  clearBusUnreadCache,
  clearHydratedThreads,
  createHistoryPager,
  getBusReadCache,
  lookupHydratedNode,
  mergeHistoryEdges,
  mergeHistoryNodes,
  pauseBusReadSeedGate,
  recordFeedThreadSeed,
  registerFeedSeedSource,
  resolveFeedHydration,
  resolveHistoryStoreId,
  resolveReadSeedGate,
  sameReadSeedGate,
  scopedHistory,
  selectHistoryData,
  setBusReadSeedGate,
  createOfflineOlderNote,
  loadOlderHistory,
  scheduleHistoryBackfill,
} from './history.js';
import {
  type AgentState,
  type ClassifyAgentOptions,
  type GraphMessage,
  type KnowledgeDoc,
  type MentionCandidate,
  SWARM_MENTIONS_PROVIDER_ID,
  type StoreGraphProjection,
  type StreamRow,
  buildOmniRows,
  normalizePrincipal,
  projectAgents,
  projectStoreGraph,
  rankMentionCandidates,
  resolveAuxRef,
  resolveProfileRoute,
  resolveViewerHandle,
} from './graph.js';
import {
  type AnyUiState,
  DIRECT_EDGE_SCAN_LIMIT,
  type FeedThreadUnreadHandle,
  type FrameChordDetail,
  type MessageRenderHooks,
  type RestoreDraftHandler,
  SWARM_CHAT_WRITES,
  SWARM_SEND_ARGS_SCHEMA,
  SWARM_SEND_CMD_META,
  acquireSwarmBus,
  applyFeedItemsPreservingFocus,
  attachControlTooltip,
  attachFeedThreadUnread,
  bindBusLocalReady,
  bindIosFeedFlush,
  bindSwarmResumeSync,
  clearAckedSends,
  collectGraphEdges,
  collectOutboxEntries,
  createAuxOverlayController,
  createLocalSendTracker,
  createStreamRowStabilizer,
  createSwarmRefreshCommand,
  ensureMessageComponents,
  focusOmniboxInput,
  makeIconEl,
  navigateSwarm,
  observeParams,
  openSurfaceQueries,
  parseSwarmSendArgs,
  pruneConfirmedAckedSends,
  queryActors,
  queryNodes,
  readRouteParam,
  createMessageOutboxHooks,
  renderStreamRow,
  retrySwarmSend,
  submitSwarmSend,
} from './message_body.js';
import {
  TAG_SWARM_WAKE,
  type ThreadActivity,
  type ThreadWaiting,
  hasAnyActiveTurn,
} from './message_status.js';
import {
  acquireActivityPreviewStore,
  applyRowActivityWhenConnected,
  preserveFeedBottom,
  projectLiveActivity,
  scheduleActivityExpiry,
  syncMountedFeedActivity,
} from './activity_preview.js';
import type { PaneProvenanceOptions } from './provenance.js';
import {
  applyEmbeddedReactionPage,
  bindLiveHistory,
  ensureProvenanceParsers,
  getEmbeddedReactionHub,
  isFin,
  readPendingMetaReserve,
} from './history_cache.js';
import type { SwarmReactionsController } from './reactions.js';
import type { WaitingFilterChipHandle } from './search_tags.js';

type ReactionsMod = typeof import('./reactions.js');
type FeedProv = ReturnType<typeof import('./provenance.js').bindFeedProvenance>;
type RxRowInfo = { readonly id: string; readonly createdAt: number; readonly compact: boolean; readonly canReact: boolean };
const EMPTY_MAP: ReadonlyMap<string, never> = new Map<string, never>();
const INACTIVE_PANE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';
const hasNodeWait = (n: NodeRecord): boolean => Boolean(readNodeWaiting(n)?.length);
let cachedRxMod: ReactionsMod | null = null;
let rxLoadP: Promise<ReactionsMod> | null = null;
const loadRxMod = (): Promise<ReactionsMod> => cachedRxMod
  ? Promise.resolve(cachedRxMod)
  : (rxLoadP ??= import('./reactions.js').then((m) => (cachedRxMod = m), (e) => { rxLoadP = null; throw e; }));

export const SWARM_FEED_KIND = 'swarm.feed' as const;

const sProp = (maxLength: number) => Object.freeze({ type: 'string', maxLength });
const SWARM_FEED_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    channel: sProp(64),
    q: sProp(512),
    filter: sProp(64),
    thread: sProp(128),
    focus: sProp(128),
    view: sProp(32),
    selfId: sProp(64),
    lastReadSeq: Object.freeze({ type: 'number', minimum: 0 }),
  }),
});

export const SWARM_FEED_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_FEED_KIND,
  title: 'Chat',
  description: 'Omni-Chat stream over Store graph.',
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
    writes: SWARM_CHAT_WRITES,
  }),
});

export { SWARM_SEND_ARGS_SCHEMA };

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
  ensureMessageComponents();
  const row = doc.createElement('div');
  row.className = 'swarm-mention-option';
  Object.assign(row.dataset, {
    mentionId: candidate.id,
    online: String(candidate.online),
    kind: candidate.isRole ? 'role' : (candidate.isHuman ? 'human' : 'agent'),
  });

  const av = Object.assign(doc.createElement('imp-avatar') as ImpAvatar, {
    size: 'sm',
    name: candidate.isRole ? candidate.role : candidate.handle,
    ...(candidate.avatar ? { src: candidate.avatar } : {}),
    ...(!candidate.isRole && !candidate.isHuman ? {
      status: candidate.state === 'offline' ? 'offline' : candidate.state === 'working' ? 'online' : candidate.state === 'idle' ? 'idle' : 'busy',
    } : {}),
  });

  const label = Object.assign(doc.createElement('span'), { className: 'swarm-mention-option-id', textContent: candidate.label });
  const role = Object.assign(doc.createElement('span'), {
    className: 'swarm-mention-option-role',
    textContent: candidate.isRole ? 'role' : (candidate.role || 'agent'),
  });
  const dot = Object.assign(doc.createElement('imp-badge') as ImpBadge, {
    variant: 'dot',
    size: 'sm',
    tone: STATE_TONE[candidate.state],
    textContent: candidate.isRole ? (candidate.online ? 'online' : 'offline') : (candidate.isHuman ? 'user' : candidate.state),
  });

  row.append(av, label, role, dot);
  return row;
}

/** Creates the `swarm.omnibox.mentions` `@` completion provider (online agents -> offline agents -> `@role:<role>`). */
export function createSwarmMentionsProvider(state: AnyUiState, opts: SwarmMentionsProviderOptions): SwarmMentionsProvider {
  const actorsQ = queryActors(state, opts.signal);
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
  readonly client?: ImpClient;
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: RestoreDraftHandler;
  readonly getViewerUserName?: () => string;
  readonly channelsApi?: ChannelsApiClient;
  readonly historyApi?: SwarmHistoryApiClient;
  readonly getStoreId?: () => string;
  readonly now?: () => number;
  readonly staleAfterSecs?: number;
  readonly pendingWakeTtlMs?: number;
}

const KNOWLEDGE_ANY_TAGS = Object.freeze([
  'knowledge', 'artifact', 'aux', 'doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note',
]);

export function createSwarmFeedFactory(mountOpts: SwarmFeedMountOptions = {}): WidgetFactory {
  const mount = (root: HTMLElement, ctx: WidgetContext): void => {
    defineFeed(); ensureMessageComponents(); defineStateCard();
    const doc = root.ownerDocument;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);

    const wrap = doc.createElement('section');
    wrap.className = 'swarm-feed';
    wrap.dataset['surface'] = SWARM_FEED_KIND;
    wrap.dataset['impSelectSurface'] = '';
    wrap.setAttribute('aria-label', 'Chat');
    attachMessageSelectScope(doc, sig);

    const mkEl = <K extends keyof HTMLElementTagNameMap>(tag: string, props?: Record<string, unknown>): HTMLElementTagNameMap[K] =>
      Object.assign(doc.createElement(tag), props) as HTMLElementTagNameMap[K];
    const feedBar = mkEl<'div'>('div', { className: 'swarm-feed-bar', hidden: true });
    const markReadBtn = mkEl<'button'>('imp-button', {
      className: 'swarm-mark-read-btn', variant: 'secondary', size: 'sm', iconOnly: true, hidden: true,
    }) as unknown as ImpButton;
    markReadBtn.dataset['action'] = 'mark-read';
    markReadBtn.setAttribute('aria-label', 'Mark all as read');
    markReadBtn.appendChild(makeIconEl(doc, 'check-circle'));
    const markReadTip = attachControlTooltip(doc, wrap, markReadBtn, 'Mark all as read');

    const stateCard = mkEl('imp-state-card', { className: 'swarm-feed-state', hidden: true }) as unknown as ImpStateCard;
    const clearFilterAction = mkEl('imp-button', {
      variant: 'secondary', size: 'sm', textContent: 'Clear filter', hidden: true,
    }) as unknown as ImpButton;
    clearFilterAction.dataset['action'] = 'reset-filter';

    const feed = mkEl('imp-feed', { className: 'swarm-feed-stream', pin: 'bottom' }) as unknown as ImpFeed<StreamRow>;
    feed.itemKey = (row) => row.key;

    let readActiveCh = (): string => '';
    let preFilterScroll: { readonly channel: string; readonly snap: FeedScrollState } | null = null;
    const capturePreFilterScroll = (next: boolean): void => {
      if (next && !fc.hasFilterSig.peek() && !feed.hidden) {
        const snap = feed.saveScroll();
        preFilterScroll = snap ? { channel: readActiveCh(), snap } : null;
      }
    };
    const paneScope = createScope({ signal: sig, ...(ctx.owner ? { owner: ctx.owner } : {}) });
    const wantWaitingChip = !root.closest?.('[data-widget="workbench.shell"]');
    let waitingChip: WaitingFilterChipHandle | null = null;
    let lastWaitSync: { readonly active: boolean; readonly count: number } | null = null;
    const syncWaitingChip = (st: { readonly active: boolean; readonly count: number }): void => {
      lastWaitSync = st;
      if (!waitingChip) return;
      const inShell = wrap.dataset['inShell'] === 'true';
      waitingChip.strip.hidden = inShell;
      if (!inShell) waitingChip.sync(st);
    };
    const offlineOlderEl = createOfflineOlderNote(doc);
    const loader = createDelayedLoader(doc, 4, true, sig, wrap);
    wrap.append(feedBar, offlineOlderEl, loader.el, stateCard, feed);
    const syncIosFlush = bindIosFeedFlush(doc, wrap, feed, sig);
    root.replaceChildren(wrap);
    if (wantWaitingChip) {
      void import('./search_tags.js').then((m) => {
        if (sig.aborted) return;
        waitingChip = m.createWaitingFilterChip(doc, { signal: sig, onToggle: (next) => { fc.toggleWaiting(next); } });
        if (lastWaitSync) syncWaitingChip(lastWaitSync);
        wrap.insertBefore(waitingChip.strip, loader.el);
      }, () => undefined);
    }

    const expandedAudits = signal<ReadonlySet<string>>(new Set());
    const multiCtlSig = signal<import('./multi_space.js').FeedMultiSpaceController | null>(null);
    if (mountOpts.client) {
      const client = mountOpts.client;
      effect(() => {
        const { spaces, activeSpaceId } = ctx.state as { readonly spaces?: { readonly value: readonly unknown[] }; readonly activeSpaceId?: { readonly value: string } };
        const g = (globalThis as { readonly __impDirectStoreConfig?: { readonly stores?: readonly unknown[] } }).__impDirectStoreConfig;
        if (!sig.aborted && (spaces?.value?.[1] || g?.stores?.[1] || activeSpaceId?.value || paramsSig.value['store'])) {
          void import('./multi_space.js').then((m) => m.bindFeedMultiSpace({
            doc, wrap, feed, client, state: ctx.state, paramsSig, signal: sig, ctlSig: multiCtlSig,
          }), () => undefined);
        }
      }, { signal: sig, owner: ctx.owner });
    }

    bindBusLocalReady(bus, ctx.state, sig);
    const gateOwner = {};
    sig.addEventListener('abort', () => setBusReadSeedGate(bus, gateOwner, null), { once: true });
    const live = Boolean((mountOpts.client || mountOpts.historyApi) && bus.liveStreamActive.peek());
    const { msgQuery, wakesQuery, taskQuery, taskLazy, resolveKn } = openSurfaceQueries(ctx.state, bus, sig, live, KNOWLEDGE_ANY_TAGS, TAG_SWARM_WAKE, true);
    const actorsQuery = queryActors(ctx.state, sig);
    const pendingRxSeeds: Array<readonly [Readonly<Record<string, unknown>> | undefined, readonly string[], number | undefined]> = [];
    let kickRx = (): void => {};
    const liveHist = bindLiveHistory(ctx.state, bus, live, sig, ctx.owner, (rx, ids, startSeq) => {
      if (cachedRxMod && !pendingRxSeeds.length) { cachedRxMod.seedEmbeddedReactions(bus, rx, ids, startSeq); return; }
      if (pendingRxSeeds.length || (rx && Object.values(rx).some((v) => Array.isArray(v) && v.length))) { pendingRxSeeds.push([rx, ids, startSeq]); kickRx(); }
      else applyEmbeddedReactionPage(bus, rx, ids, startSeq, () => {});
    });
    const taskQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
    const activityTick = signal(0);
    const previewStore = acquireActivityPreviewStore(doc, sig);
    const nowFn = mountOpts.now ?? Date.now;
    let latestActivityByThread: ReadonlyMap<string, ThreadActivity> = EMPTY_MAP;
    let latestQueueByThread: ReadonlyMap<string, ThreadWaiting> = EMPTY_MAP;
    let activityExpiryTimer: ReturnType<typeof setTimeout> | null = null;
    const clearActivityTimer = (): void => {
      if (activityExpiryTimer !== null) { clearTimeout(activityExpiryTimer); activityExpiryTimer = null; }
    };
    sig.addEventListener('abort', clearActivityTimer, { once: true });
    let latestKnowledge: ReadonlyMap<string, KnowledgeDoc> = EMPTY_MAP;
    let latestGraph: StoreGraphProjection | null = null;
    let latestComplete = false;
    let latestChannelMsgs: readonly GraphMessage[] = [];
    let latestMessagesById: ReadonlyMap<string, GraphMessage> = EMPTY_MAP;
    let lastFocusedParam = '';

    const handleFrameChord = ({ chord, event }: FrameChordDetail): void => {
      if (chord !== 'Escape') return;
      if (overlays.close() || provSig.peek()?.close()) { event?.preventDefault(); return; }
      if (activeThreadSig.peek()) { event?.preventDefault(); void ctx.dispatch('swarm.thread.close'); }
    };

    const agentLinks = {
      getProfileContext: () => ({ selfId: selfIdSig.peek(), messages: latestMessagesById.values(), actors: actorsQuery.peek().items }),
      onOpenProfile: (raw: string, kind?: 'human' | 'agent' | 'system'): void => {
        const r = resolveProfileRoute(raw, kind, selfIdSig.peek(), projection.peek().graph.messagesById.values(), actorsQuery.peek().items);
        if (!r) return;
        overlays.close();
        provSig.peek()?.close();
        feed.saveScroll();
        bus.restoreFocusTo.value = null;
        navigateSwarm(doc, bus, ctx, r);
      },
    };

    const clientOpt = mountOpts.client ? { client: mountOpts.client } : {};
    const paramStoreIdSig = computed(() => {
      const p = paramsSig.value['store_id'];
      return typeof p === 'string' ? p.trim() : '';
    });
    const readStoreId = (): string => mountOpts.getStoreId?.().trim() || paramStoreIdSig.value;
    const histSid = (p = paramsSig.peek()): string => resolveHistoryStoreId(mountOpts.getStoreId, p);
    const getView = (): string => readRouteParam(paramsSig.peek(), bus.route.peek(), 'view', 'chat');
    const overlays = createAuxOverlayController(wrap, sig, {
      onFrameChord: handleFrameChord,
      ...agentLinks,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      ...clientOpt,
    });
    const provOpts: PaneProvenanceOptions = {
      doc, host: wrap, feed, ctx, bus, getEdges: mountOpts.getEdges,
      client: mountOpts.client,
      getStoreId: readStoreId,
      getThread: () => activeThreadSig.peek().trim(),
      getSelf: () => selfIdSig.peek(),
      getMsgs: () => latestMessagesById,
      ...agentLinks,
      beforeNav: () => { feed.saveScroll(); },
      onActivateWait: (_rw, mid) => { if (mid) openThread(mid, 'reply'); },
      getWaitActionLabel: () => 'Needs you — open thread to reply',
    };
    const provSig = signal<FeedProv | null>(getProvenanceParsers()?.bindFeedProvenance(provOpts) ?? null);
    let provStartArgs: Parameters<FeedProv['start']> | null = null;
    let provReq = false;
    const attachProv = (api: NonNullable<ReturnType<typeof getProvenanceParsers>>): void => {
      if (sig.aborted || provSig.peek()) return;
      untrack(() => paneScope.run(() => {
        const p = api.bindFeedProvenance(provOpts);
        if (provStartArgs) { p.start(...provStartArgs); preserveFeedBottom(feed, () => p.resync()); }
        provSig.value = p;
      }));
    };
    const ensureProv = (): void => {
      if (provReq || provSig.peek() || sig.aborted) return;
      const ready = getProvenanceParsers();
      if (ready) { attachProv(ready); return; }
      provReq = true;
      void ensureProvenanceParsers().then(attachProv, () => { provReq = false; });
    };
    const clearSettledMetaReserve = (): boolean => {
      let ch = false;
      for (const el of feed.querySelectorAll<HTMLElement>('[data-meta-reserve]')) {
        const id = el.dataset['messageId'] ?? '';
        if (!id || !readPendingMetaReserve(id)) { delete el.dataset['metaReserve']; ch = true; }
      }
      return ch;
    };
    const provApply = (a: HTMLElement, id: string): void => {
      const p = provSig.peek();
      if (p) {
        p.applyRow(a, id);
        if (a.dataset['metaReserve'] && !readPendingMetaReserve(id)) delete a.dataset['metaReserve'];
        return;
      }
      const r = readPendingMetaReserve(id);
      if (r) a.dataset['metaReserve'] = String(r);
    };
    const provResync = (): boolean => {
      const p = provSig.peek();
      if (!p) return false;
      const ch = p.resync();
      return clearSettledMetaReserve() || ch;
    };
    const provStart = (...args: Parameters<FeedProv['start']>): void => {
      provStartArgs = args;
      const cur = provSig.peek();
      if (cur) { cur.start(...args); return; }
      onWaitingActivityHint(bus, ensureProv, sig);
      if (!live) { ensureProv(); return; }
      const [tq, mq, , hd] = args;
      const wakeAc = new AbortController();
      sig.addEventListener('abort', () => wakeAc.abort(), { once: true });
      effect(() => {
        if (provSig.value) { wakeAc.abort(); return; }
        if (
          hd.value.derivedGoals.size
          || tq.value.items.length
          || bus.liveGoals.value.items.length
          || (ctx.chromeSummary?.value?.waitingCount ?? 0) > 0
          || fc.hasFilterSig.value
          || mq.value.items.some(hasNodeWait)
          || hd.value.nodes?.some(hasNodeWait)
        ) {
          ensureProv();
        }
      }, { signal: wakeAc.signal, owner: ctx.owner });
      if (!ctx.chromeSummary && doc.querySelector?.('meta[name="imp-asset-manifest"]')) ensureProv();
    };

    const inChatSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'view', 'chat') === 'chat');
    const activeThreadSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'thread', ''));
    const fc = createFeedFilterController({
      doc, wrap, bar: feedBar, ctx, bus, paramsSig, inChatSig, activeThreadSig, taskQuery,
      getDerivedByThread: () => provSig.value?.byThread() ?? EMPTY_MAP,
      getWaitingByThread: () => provSig.value?.waitingByThread() ?? EMPTY_MAP,
      trackWaiting: true,
      onBeforeWaitingToggle: capturePreFilterScroll,
      ...(wantWaitingChip ? { onWaitingSync: syncWaitingChip } : {}),
      ...(mountOpts.getEdges ? { getEdges: mountOpts.getEdges } : {}),
    });
    feedBar.append(fc.box, markReadBtn);

    const openThread = (messageId: string, intent: 'reply' | 'inspect'): void => {
      const clean = messageId.trim();
      if (!clean) return;
      const rootId = latestMessagesById.get(clean)?.rootId || clean;
      const snap = feed.saveScroll();
      const restoreScroll = (): void => {
        if (snap && (feed.scrollerElement?.clientHeight ?? 0) > 0 && activeThreadSig.peek() === rootId) {
          feed.restoreScroll(snap);
        }
      };
      recordFeedThreadSeed(bus, rootId);
      bus.threadOpenIntent.value = intent;
      bus.restoreFocusTo.value = null;
      navigateSwarm(doc, bus, ctx, { view: 'chat', thread: rootId }, intent === 'reply' ? {
        onSettled: () => {
          if (!sig.aborted) { focusOmniboxInput(ctx, doc, sig); restoreScroll(); }
        },
      } : undefined);
    // Preserve Omni-Chat scrollTop (<= 1px) across pane open.
      restoreScroll();
    };

    const toggleAudit = (clusterKey: string): void => {
      const next = new Set(expandedAudits.peek());
      next[next.has(clusterKey) ? 'delete' : 'add'](clusterKey);
      expandedAudits.value = next;
    };

    let threadUnread: FeedThreadUnreadHandle | null = null;
    const hooks: MessageRenderHooks = {
      getKnowledge: () => latestKnowledge,
      getUnreadReplies: (mid) => threadUnread?.get(mid) ?? 0,
      getUnreadMentions: (mid) => threadUnread?.getMentions(mid) ?? 0,
      getWaitingCount: (mid) => threadUnread?.getWaiting(mid) ?? 0,
      includeRootUnread: true,
      isUnreadMention: (mid) => readCtrl.isUnreadMention(mid),
      onOpenThread: openThread,
      ...agentLinks,
      onFilter: (q) => fc.setQuery(q, true),
      onToggleAudit: toggleAudit,
      ...createMessageOutboxHooks(doc, ctx.state, bus, ctx.dispatch, mountOpts.onRestoreDraft),
      onOpenAux: overlays.openAux,
      onHoverAux: overlays.hoverAux,
      onZoomImage: overlays.zoomImage,
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      ...clientOpt,
      signal: sig,
    };

    const syncSnap = () => ctx.state.sync?.peek();
    const curStoreId = (): string => histSid() || syncSnap()?.storeId || 'default';
    const readMeta = createFeedReadMetaQueue({
      bus,
      getStoreId: curStoreId,
      isBlocked: () => isSwarmAuthBlocked(syncSnap()),
      onReset: () => { clearHydratedThreads(bus); },
      signal: sig,
    });
    const history = createHistoryPager({
      ...clientOpt,
      ...(mountOpts.historyApi ? { api: mountOpts.historyApi } : {}),
      getReadCache: () => getBusReadCache(bus),
      isOnline: () => (syncSnap()?.phase ?? 'live') === 'live' && !isSwarmAuthBlocked(syncSnap()),
      isAuthBlocked: () => isSwarmAuthBlocked(syncSnap()),
      getPartition: () => ({ storeId: curStoreId() }),
      getViewer: () => selfIdSig.peek(),
      getKnownNodes: () => msgQuery.peek().items,
      ...liveHist.rxHooks,
      onPageMeta: readMeta.onPageMeta,
      signal: sig,
    });
    liveHist.watchResync(() => { const s = history.state.peek(); if (s.fetched || s.error) void history.revalidate({ force: true }); });
    if (taskLazy) effect(() => { if (fc.hasFilterSig.value) taskLazy.ensure(); }, { signal: sig, owner: ctx.owner });
    feed.onLoadOlder = () => fc.hasFilterSig.peek() ? Promise.resolve() : loadOlderHistory(msgQuery.peek(), history, syncSnap()?.phase);
    feed.onRefresh = () => ctx.dispatch('swarm.feed.refresh').then(() => undefined, () => undefined);

    const feedUnread = (rootCount = readCtrl.unreadCount(), chId?: string): number =>
      countFeedChannelUnread(rootCount, latestChannelMsgs, threadUnread?.counts.peek(), bus, chId);
    const syncUnreadPill = (rootCount = readCtrl.unreadCount()): void => {
      preserveFeedBottom(feed, () => threadUnread?.syncRows() ?? false);
      const chId = readActiveCh();
      const u = feedUnread(rootCount, chId);
      const m = u > 0 ? countFeedChannelMentions(readCtrl.unreadMentionCount(), latestChannelMsgs, threadUnread?.counts.peek(), bus, chId) : 0;
      fc.setHasUnread(syncMarkReadControl(markReadBtn, markReadTip, u, m));
    };

    clearFilterAction.addEventListener('click', () => fc.clearAll(true), { signal: sig });
    markReadBtn.addEventListener('click', () => { void ctx.dispatch('swarm.feed.mark_read'); }, { signal: sig });
    bindFeedFilterEscape(doc, fc.box, {
      hasFilter: () => fc.hasFilterSig.peek(),
      hasOpenThread: () => activeThreadSig.peek().trim().length > 0,
      onClear: () => fc.clearAll(true),
      signal: sig,
    });

    // Narrow route selectors keep unrelated navigation off mounted rows.
    const selfIdSig = computed(() => {
      const s = paramsSig.value['selfId'];
      return resolveViewerHandle(typeof s === 'string' && s.trim() ? s : mountOpts.getViewerUserName?.());
    });
    const rxOpts = {
      host: feed, state: ctx.state, hubKey: bus,
      getSelfId: () => selfIdSig.peek(), selfIdSignal: selfIdSig,
      ...clientOpt, signal: sig,
    };
    let rxCtrl: SwarmReactionsController | null = cachedRxMod?.createSwarmReactionsController(rxOpts) ?? null;
    let rxCtrlP: Promise<SwarmReactionsController | null> | null = null;
    let rxTpl: HTMLButtonElement | null = null;
    let pendingRxRows = new WeakMap<HTMLElement, RxRowInfo>();
    const rxWakeAc = new AbortController();
    sig.addEventListener('abort', () => { rxWakeAc.abort(); pendingRxRows = new WeakMap(); pendingRxSeeds.length = 0; }, { once: true });
    const ensureRx = (): Promise<SwarmReactionsController | null> => {
      if (rxCtrl || sig.aborted) return Promise.resolve(rxCtrl);
      return rxCtrlP ??= loadRxMod().then((m) => {
        if (sig.aborted) return null;
        return paneScope.run(() => {
          for (const [rx, ids, sq] of pendingRxSeeds.splice(0)) m.seedEmbeddedReactions(bus, rx, ids, sq);
          rxCtrl = m.createSwarmReactionsController(rxOpts);
          rxWakeAc.abort();
          for (const el of feed.querySelectorAll<HTMLElement>('[data-rx-pending]')) {
            delete el.dataset['rxPending'];
            const info = pendingRxRows.get(el);
            if (info) rxCtrl.attachRow(el, info);
          }
          pendingRxRows = new WeakMap();
          return rxCtrl;
        });
      }, (e) => { rxCtrlP = null; throw e; });
    };
    kickRx = () => { void ensureRx().catch(() => undefined); };
    if (!rxCtrl) {
      for (const ev of ['pointerover', 'pointerdown', 'focusin', 'contextmenu', 'keydown'] as const) {
        feed.addEventListener(ev, kickRx, { passive: true, signal: rxWakeAc.signal });
      }
      feed.addEventListener('click', (ev) => {
        const trig = (ev.target as Element | null)?.closest?.<HTMLElement>('.swarm-rx-trigger');
        const art = trig?.closest<HTMLElement>('[data-rx-pending]');
        const info = art && pendingRxRows.get(art);
        if (trig && info) {
          ev.preventDefault();
          ev.stopPropagation();
          void ensureRx().then((c) => { if (c && !sig.aborted && trig.isConnected) c.openQuickBar(info.id, trig, { returnFocus: trig }); }, () => undefined);
        }
      }, { signal: rxWakeAc.signal });
      const rxHub = getEmbeddedReactionHub(bus) ?? getEmbeddedReactionHub(ctx.state);
      if (rxHub) {
        effect(() => { if (rxHub.rxSig.value.items.length > 0) kickRx(); }, { signal: rxWakeAc.signal, owner: ctx.owner });
      }
      if (pendingRxSeeds.length > 0) kickRx();
    }
    const attachRxRow = (el: HTMLElement, info: RxRowInfo): void => {
      if (rxCtrl) { rxCtrl.attachRow(el, info); return; }
      if (!info.canReact || !info.id || sig.aborted) return;
      ensureReactionTrigger(doc, el, info.compact, () => rxTpl, (b) => { rxTpl = b; });
      el.dataset['rxPending'] = '';
      pendingRxRows.set(el, info);
      if (!live) kickRx();
    };
    feed.renderItem = (row, _idx, prev) => {
      const el = renderStreamRow(doc, row, hooks, { inThread: false, ...(prev ? { prev } : {}) });
      if (row.kind === 'message') {
        applyRowActivityWhenConnected(el, row.message.id, () => latestActivityByThread, sig, agentLinks, () => latestQueueByThread);
        provApply(el, row.message.id);
        multiCtlSig.peek()?.applyRowBadge(doc, el, row.message.id);
        if (el !== prev) {
          attachRxRow(el, {
            id: row.message.id,
            createdAt: row.message.createdAt,
            compact: Boolean(row.compact),
            canReact: row.message.status !== 'failed',
          });
        }
      }
      return el;
    };
    const paramReadSig = computed(() => {
      const r = paramsSig.value['lastReadSeq'];
      return isFin(r) ? r : null;
    });
    let bumpDrv = (): void => {};
    const syncChannels = (): void => {
      if (!latestGraph || !inChatSig.peek()) return;
      ch.syncUnread(latestGraph, latestComplete, readCtrl.seedWatermark(), selfIdSig.peek());
      syncUnreadPill();
    };
    const readCtrl = attachFeedChannelRead({
      doc, wrap, feed, ctx, bus,
      startKey: FEED_UNREAD_START_KEY,
      paramReadSig,
      inChatSig,
      onUnreadUi: syncUnreadPill,
      onSyncChannels: syncChannels,
      onBump: () => bumpDrv(),
      probeReadHead: (channel, all, signal, onApplied) => {
        if (!canProbeReadHead(msgQuery.peek(), syncSnap()?.phase)) return;
        return probeChannelReadHead({
          bus, api: history.api, channel, signal, onApplied,
          ...(all ? { targets: ch.visible.peek().map((c) => c.id) } : {}),
          storeId: histSid(),
          getStoreId: readCtrl.storeId,
          refSeq: latestGraph?.headSeq ?? 0,
        });
      },
    });
    const ch = bindFeedChannels({
      doc, host: wrap, ctx, bus, paramsSig, inChatSig, activeThreadSig, taskQuery, filter: fc,
      ...clientOpt,
      ...(mountOpts.channelsApi ? { api: mountOpts.channelsApi } : {}),
      ...(mountOpts.getStoreId ? { getStoreId: mountOpts.getStoreId } : {}),
      multiChannels: computed(() => filterEnabledChannels(multiCtlSig.value?.channels ?? [], bus.disabledPlugins.value)),
      getActiveSpaceId: () => multiCtlSig.peek()?.activeSpaceId ?? '',
      getFeedUnread: (id) => (id === ch.active.peek() ? feedUnread() : 0),
      onChannelMarkedRead: (id, all) => readCtrl.onChannelMarkedRead(id, all),
      onChannelCreated: (channelId, rec) => {
        if ((rec.message_count ?? 0) !== 0) return;
        const sid = histSid();
        const scope: HistoryScope = { kind: 'channel', channel: channelId, ...(sid ? { storeId: sid } : {}) };
        history.seedEmpty(scope);
        if (ch.active.peek() === channelId) history.setScope(scope);
      },
    });
    readActiveCh = () => ch.active.peek();
    const focusSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'focus', ''));
    const edgeFocusThreadSig = computed(() => (
      msgQuery.value.items.length > DIRECT_EDGE_SCAN_LIMIT ? activeThreadSig.value : ''
    ));

    const historyScopeSig = computed<HistoryScope>(() => {
      const sid = histSid(paramsSig.value);
      return { kind: 'channel', channel: ch.active.value, ...(sid ? { storeId: sid } : {}) };
    });
    effect(() => { history.setScope(historyScopeSig.value); }, { signal: sig, owner: ctx.owner });
    const historyDataSig = selectHistoryData(history.state, historyScopeSig);
    const seedGateSig = computed<ReadSeedGate>(() => {
      const mq = msgQuery.value;
      const hSnap = scopedHistory(history.state.value, historyScopeSig.value);
      return resolveReadSeedGate({
        complete: mq.completeness === 'complete',
        live,
        hasMore: mq.hasMore,
        nextCursor: mq.nextCursor,
        itemCount: mq.items.length,
        historyFetched: Boolean(hSnap?.fetched && !hSnap.notFound),
        localReady: bus.localReady.value && !readMeta.pending.value,
        storeUid: bus.liveStoreUid.value,
      });
    }, { equals: sameReadSeedGate });
    setBusReadSeedGate(bus, gateOwner, seedGateSig.peek());

    const projection = computed(() => {
      const mq = msgQuery.value;
      const hd = historyDataSig.value;
      const selfId = selfIdSig.value;
      const edgeFocus = edgeFocusThreadSig.value;
      const msCtl = multiCtlSig.value;
      const baseNodes = msCtl ? msCtl.nodes : mq.items;
      const msgNodes = mergeHistoryNodes(hd.nodes, baseNodes);
      const knItems = resolveKn(msgNodes);
      const mergedNodes = knItems.length ? [...msgNodes, ...knItems] : (msgNodes as NodeRecord[]);
      const edges = mergeHistoryEdges(collectGraphEdges(ctx.state, baseNodes, [], edgeFocus || undefined, mountOpts.getEdges, live ? bus.liveEdges.value : undefined), hd.edges);
      const outbox = collectOutboxEntries(ctx.state, bus);
      const graph = projectStoreGraph(mergedNodes, edges, { outbox, selfId, replySummaries: hd.replySummaries });
      msCtl?.tagMessages(graph.omniMessages);
      return {
        graph,
        completeness: mq.completeness,
        queryHasMore: mq.hasMore,
        queryNextCursor: mq.nextCursor,
        selfId,
      };
    });

    registerFeedSeedSource(bus, (id) => {
      const hd = historyDataSig.peek();
      return buildFeedThreadSeed({
        id,
        messagesById: projection.peek().graph.messagesById,
        pagedNodes: hd.nodes,
        liveNodes: msgQuery.peek().items,
        pagedEdges: hd.edges,
        replySummaries: hd.replySummaries,
        derivedGoals: hd.derivedGoals,
        channel: hd.channel || ch.active.peek(),
        storeId: curStoreId(),
        viewer: selfIdSig.peek(),
        resyncGen: bus.liveResyncGen.peek(),
        blocked: isSwarmAuthBlocked(syncSnap()),
      });
    }, sig);

    const rowStabilizer = createStreamRowStabilizer();

    const rowsModel = computed(() => {
      const { graph, completeness, queryHasMore, queryNextCursor, selfId } = projection.value;
      const activeChannel = ch.active.value;
      const channelMessages = ch.filter(graph.omniMessages);
      const wm = fc.needsUnreadSig.value ? readCtrl.fallbackReadSeq(activeChannel) : null;
      const { q, shortcuts, hasFilter, filterKey, filtered } = fc.filterMessages({
        messages: channelMessages, graph, wm, selfId, activeChannel,
        ...(threadUnread ? { unreadReplies: threadUnread.counts } : {}),
      });
      const divCur = readCtrl.dividerFor(activeChannel, channelMessages, selfId);
      const rawBuilt = buildOmniRows(filtered, {
        isUnread: !hasFilter && divCur ? (m) => readCtrl.isUnread(m, divCur, selfId) : null,
        selfId,
        expandedAuditKeys: expandedAudits.value,
      });
      const stableRows = rawBuilt.rows.length > 0
        ? rowStabilizer.stabilize(rawBuilt.rows, graph.knowledgeById)
        : rawBuilt.rows;
      const built = stableRows === rawBuilt.rows ? rawBuilt : { ...rawBuilt, rows: stableRows };
      const anyStreaming = filtered.length > 0 && filtered[filtered.length - 1]!.status === 'streaming';
      return { graph, completeness, queryHasMore, queryNextCursor, selfId, q, shortcuts, hasFilter, filterKey, divCur, activeChannel, channelMessages, filtered, built, anyStreaming };
    });

    let lastRowsRef: readonly StreamRow[] | null = null;
    let lastRenderedChannel = '';
    let lastRenderedFilter = '\0';
    const clearFeedCaches = (clearSends = true): void => {
      readMeta.clear();
      pauseBusReadSeedGate(bus);
      clearBusUnreadCache(bus);
      clearHydratedThreads(bus);
      if (clearSends) clearAckedSends(bus);
    };
    const scopeRev = bindHistoryScopeGuard({
      history, ctx,
      getStoreId: () => histSid(paramsSig.value),
      getViewer: () => selfIdSig.value,
      onWipe: (reason) => {
        clearFeedCaches(reason !== 'reset');
        preFilterScroll = null;
        if (!inChatSig.peek()) fc.resetWaiting();
        lastRowsRef = null;
        lastRenderedChannel = '';
        lastRenderedFilter = '\0';
        feed.items = [];
        rowStabilizer.reset();
      },
    });
    bindReadStoreReset({
      bus,
      channelRead: readCtrl.channelRead,
      threadRead: readCtrl.threadRead,
      ...(ctx.state.sync ? { sync: ctx.state.sync } : {}),
      getViewer: () => selfIdSig.value,
      getPartition: () => { const s = histSid(paramsSig.value); return s ? { storeId: s } : undefined; },
      onReset: () => { clearFeedCaches(); if (live) history.wipe(false); },
      signal: sig,
    });
    const isNewLocalSend = createLocalSendTracker(bus);

    const resolveAudSend = bindFeedAudience(wrap, sig, () => ({
      selfId: selfIdSig.value,
      actors: actorsQuery.value.items,
      messages: projection.value.graph.omniMessages,
      channel: ch.active.value,
      threadId: activeThreadSig.value,
      nowMs: nowFn(),
    }), ctx.owner, undefined, bus);

    const drv = attachDrivable(wrap, {
      kind: SWARM_FEED_KIND,
      key: SWARM_FEED_KIND,
      label: 'Chat',
      state: () => {
        const vm = rowsModel.peek();
        const visible = ch.visible.peek();
        return {
          totalMessages: vm.channelMessages.length,
          visibleMessages: vm.filtered.length,
          mountedRows: feed.mountedCount,
          unreadCount: readCtrl.unreadCount(),
          unreadMentionCount: readCtrl.unreadMentionCount(),
          unseenBelow: feed.unreadCount.peek(),
          pinned: feed.pinned.peek(),
          filter: vm.q,
          filterShortcuts: serializeChatFilter(vm.shortcuts),
          activeThread: activeThreadSig.peek(),
          activeChannel: vm.activeChannel,
          visibleChannels: visible.map((c) => c.id),
          channels: visible.length > 1 ? visible.length : 0,
        };
      },
    }, { signal: sig });

    bumpDrv = () => drv.bumpEpoch();

    threadUnread = attachFeedThreadUnread({
      ctx,
      bus,
      feed,
      projection,
      activeChannel: ch.active,
      registered: ch.registered,
      seedGate: seedGateSig,
      getSeedWatermark: () => readCtrl.seedWatermark(),
      includeRoot: true,
      now: nowFn,
      onChange: bumpDrv,
      preserveBottom: (fn) => preserveFeedBottom(feed, fn),
    });
    const pfWakeAc = new AbortController();
    let pfStarted = false;
    let pfIdle = 0;
    let pfUsedRic = false;
    const win = doc.defaultView as (Window & { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number; cancelIdleCallback?: (id: number) => void }) | null;
    const cancelPfIdle = (): void => {
      if (!pfIdle) return;
      (pfUsedRic ? win?.cancelIdleCallback : clearTimeout)?.(pfIdle);
      pfIdle = 0;
    };
    sig.addEventListener('abort', () => { cancelPfIdle(); pfWakeAc.abort(); }, { once: true });
    let pendingPfTarget: EventTarget | null = null;
    const startPf = (ev?: Event): void => {
      const btn = (ev as Partial<PointerEvent> | undefined)?.button;
      if (ev?.type === 'pointerdown' && (btn === undefined || btn === 0)) pendingPfTarget = ev.target;
      if (pfStarted || sig.aborted || !inChatSig.peek() || wrap.hidden || wrap.closest?.(INACTIVE_PANE_SEL)) return;
      pfStarted = true;
      cancelPfIdle();
      void import('./embed_pool.js').then((m) => {
        pfWakeAc.abort();
        if (sig.aborted) return;
        const initTarget = pendingPfTarget;
        pendingPfTarget = null;
        paneScope.run(() => m.attachFeedThreadPrefetch({
          doc, wrap, feed, ctx, bus, history, inChatSig, activeThreadSig,
          activeChannelSig: ch.active,
          getStoreId: () => histSid(),
          getViewer: () => selfIdSig.value,
          getSnapshot: () => rowsModel.value,
          ...(initTarget ? { initialPointerDownTarget: initTarget } : {}),
        }));
      }, () => { pfStarted = false; });
    };
    doc.addEventListener?.('imp-domain-rev', (ev) => {
      const d = (ev as CustomEvent<{ readonly storeId?: string; readonly domains?: readonly string[]; readonly viewerDomains?: readonly string[]; readonly resync?: boolean }>).detail;
      const s = history.state.peek();
      if (!d || sig.aborted || !(s.fetched || s.error)) return;
      if (d.storeId && d.storeId !== curStoreId()) return;
      const want = `feed:${ch.active.peek()}`;
      const hit = (a?: readonly string[]) => a?.includes(want) || a?.includes('channels');
      if (d.resync || hit(d.domains) || hit(d.viewerDomains)) {
        void history.revalidate({ fromDomainRev: true });
      }
    }, { signal: sig });
    for (const ev of ['pointerover', 'pointerdown', 'focusin', 'imp-select'] as const) {
      feed.addEventListener(ev, startPf, { passive: true, signal: pfWakeAc.signal });
    }
    effect(() => {
      if (!inChatSig.value || pfStarted || pfIdle) return;
      if (!threadUnread!.counts.value.size && !rowsModel.value.channelMessages.some((m) => m.replyCount > 0)) return;
      const run = (): void => { pfIdle = 0; startPf(); };
      pfUsedRic = Boolean(win?.requestIdleCallback);
      pfIdle = win?.requestIdleCallback ? win.requestIdleCallback(run, { timeout: 1_500 }) : Number(setTimeout(run, 120));
    }, { signal: pfWakeAc.signal, owner: ctx.owner });
    effect(() => {
      void threadUnread?.counts.value;
      if (latestGraph) syncUnreadPill();
    }, { signal: sig, owner: ctx.owner });

    provStart(taskQuery, msgQuery, projection, historyDataSig, bumpDrv, (fn) => preserveFeedBottom(feed, () => { const c = fn(); return clearSettledMetaReserve() || c; }));
    ch.start(
      (track) => (track ? projection.value.graph.messagesById : latestMessagesById),
      () => {
        setBusReadSeedGate(bus, gateOwner, seedGateSig.value);
        const p = projection.value;
        return [p.graph, p.completeness === 'complete', readCtrl.seedWatermark(), p.selfId];
      },
    );
    fc.start((needUnread) => {
      const vm = rowsModel.value;
      return {
        messages: vm.channelMessages,
        graph: vm.graph,
        wm: needUnread ? readCtrl.fallbackReadSeq(vm.activeChannel) : null,
        selfId: vm.selfId,
        activeChannel: vm.activeChannel,
        ...(threadUnread ? { unreadReplies: threadUnread.counts } : {}),
      };
    });

    const syncPhaseSig = computed(() => {
      const s = ctx.state.sync?.value;
      return isSwarmAuthBlocked(s) ? 'paused_auth' : (s?.phase ?? 'live');
    });
    const syncFeedRender = (): void => {
      void scopeRev.value;
      const hScope = historyScopeSig.value;
      history.setScope(hScope);
      const vm = rowsModel.value;
      const { activeChannel, filterKey, hasFilter, built: { rows }, channelMessages, graph } = vm;
      const focusId = focusSig.value;
      const syncPhase = syncPhaseSig.value;
      const msgsById = graph.messagesById;
      latestKnowledge = graph.knowledgeById;
      latestGraph = graph;
      latestComplete = vm.completeness === 'complete';
      latestChannelMsgs = channelMessages;
      latestMessagesById = msgsById;

      const freshCh = lastRenderedChannel !== activeChannel;
      const hSnap = scopedHistory(history.state.value, hScope);
      if (hSnap?.nodes.length) pruneConfirmedAckedSends(bus, hSnap.nodes);
      const hasPendingLocal = channelMessages.some((m) => m.pending || Boolean(m.clientOpId && bus.sendCache.has(m.clientOpId)));
      const hyd = resolveFeedHydration({
        snap: hSnap,
        syncPhase,
        completeness: vm.completeness,
        channelResolving: ch.resolving.value
          && !canShowWarmChannel(hSnap, activeChannel, readRouteParam(paramsSig.peek(), bus.route.peek(), 'channel', '')),
        hasFilter,
        freshChannel: freshCh,
        totalCount: graph.omniMessages.length,
        channelCount: channelMessages.length,
        rowCount: rows.length,
        hasRenderedRows: Boolean(lastRowsRef?.length),
        queryHasMore: vm.queryHasMore,
        queryNextCursor: vm.queryNextCursor,
        hasCache: history.hasCache,
        hasPendingLocal,
      });
      const { isHydrating, isOfflineEmpty, isEmpty, showLoader } = hyd;
      if (hyd.wantBackfill) scheduleHistoryBackfill(history, hScope, hyd.isOffline, sig);
      offlineOlderEl.hidden = !hyd.offlineOlder;
      feed.hasMore = hyd.hasMore;

      syncClearFilterAction(stateCard, clearFilterAction, isEmpty && hasFilter);
      feed.hidden = showLoader || isOfflineEmpty || isEmpty;
      loader.sync(showLoader, feed);
      loader.setState({ hasContent: !feed.hidden, loading: showLoader, offlineEmpty: isOfflineEmpty, hasFilter });

      if (isOfflineEmpty || isEmpty || (showLoader && freshCh)) {
        if (!isHydrating) {
          lastRenderedChannel = activeChannel;
          lastRenderedFilter = filterKey;
        }
        if (lastRowsRef) { lastRowsRef = null; feed.items = []; }
        readCtrl.clearDivider();
        rowStabilizer.reset();
      }
      let streamChanged = false;
      let followSend = false;
      let focusKey: string | null = null;
      const setCard = (title: string, desc: string, icon: 'wifi-off' | 'search' | 'message-circle', kind: 'offline' | 'empty' = 'empty'): void => {
        stateCard.kind = kind; stateCard.setAttribute('title', title); stateCard.description = desc; stateCard.icon = icon;
      };
      if (isOfflineEmpty) setCard('Channel not cached yet', 'Messages you send queue locally and deliver in order on reconnect.', 'wifi-off', 'offline');
      else if (isEmpty) {
        if (hasFilter) setCard('No matching messages', describeEmptyChatFilter(vm.q, vm.shortcuts), 'search');
        else if (activeChannel !== MAIN_CHANNEL) setCard(`No messages in ${activeChannel}`, ch.emptyDescription(activeChannel), 'message-circle');
        else setCard('Start the conversation', 'Send a message or mention @agent in the omnibox below.', 'message-circle');
      } else if (!isHydrating) {
        streamChanged = lastRenderedChannel !== activeChannel || lastRenderedFilter !== filterKey;
        lastRenderedChannel = activeChannel;
        lastRenderedFilter = filterKey;
        feed.streaming = vm.anyStreaming;
        if (lastRowsRef !== rows) followSend = isNewLocalSend(rows);
        if (focusId && focusId !== lastFocusedParam && msgsById.has(focusId)) {
          lastFocusedParam = focusId;
          const target = msgsById.get(focusId)!;
          focusKey = target.rootId ?? target.id;
        } else if (!focusId) {
          lastFocusedParam = '';
        }
      }
      stateCard.hidden = !isOfflineEmpty && !isEmpty;
      if (preFilterScroll && preFilterScroll.channel !== activeChannel) preFilterScroll = null;
      const seedGate = seedGateSig.value;
      setBusReadSeedGate(bus, gateOwner, seedGate);
      readCtrl.syncRender({
        channel: activeChannel,
        channelMessages,
        rows,
        messagesById: msgsById,
        ...(graph.replySummaries ? { replySummaries: graph.replySummaries } : {}),
        headSeq: graph.headSeq,
        complete: latestComplete,
        seedGate,
        selfId: vm.selfId,
        hasFilter,
        isHydrating,
        isEmpty: isOfflineEmpty || isEmpty,
        streamChanged,
        followSend,
        focusKey,
        usedDivider: vm.divCur,
        applyItems: (ro) => {
          syncIosFlush();
          if (lastRowsRef === rows) return;
          lastRowsRef = rows;
          const anchored = applyFeedItemsPreservingFocus(doc, feed, vm.built.rows, ro);
          preserveFeedBottom(feed, () => {
            const a = Boolean(latestActivityByThread.size || latestQueueByThread.size)
              && syncMountedFeedActivity(feed, latestActivityByThread, latestActivityByThread, agentLinks, latestQueueByThread, latestQueueByThread);
            return provResync() || a;
          });
          return { appliedDivider: Boolean(ro && typeof feed.replaceItems === 'function'), anchored };
        },
        restoreScroll: () => {
          const s = preFilterScroll;
          preFilterScroll = null;
          return Boolean(s && s.channel === activeChannel && feed.restoreScroll(s.snap));
        },
      });
      if (!hasFilter && !isHydrating) preFilterScroll = null;
      syncChannels();
      bumpDrv();
    };
    effect(syncFeedRender, { signal: sig, owner: ctx.owner });
    // Flush frame-0 optimistic sends synchronously on P0 even when a prior P1 update already dirtied `rowsModel`.
    effect(() => {
      if (bus.pendingSends.value.length > 0) untrack(syncFeedRender);
    }, { signal: sig, owner: ctx.owner, lane: 'P0' });

    let taskQueryStarted = false;
    const applyAct = (nextBy: ReadonlyMap<string, ThreadActivity>, nextQ: ReadonlyMap<string, ThreadWaiting>): void => {
      const prev = latestActivityByThread, prevQ = latestQueueByThread;
      latestActivityByThread = nextBy;
      latestQueueByThread = nextQ;
      fc.setActiveThreads(nextBy);
      if (preserveFeedBottom(feed, () => syncMountedFeedActivity(feed, prev, nextBy, agentLinks, prevQ, nextQ))) drv.bumpEpoch();
    };
    effect(() => {
      const actors = actorsQuery.value.items;
      const wakeNodes = wakesQuery.value.items;
      const rawOptimistic = filterLiveOptimisticWakes(ctx.state, previewStore.optimisticWakes.value);
      const extraTaskItems = taskQuerySig.value?.value.items ?? [];
      const tick = activityTick.value;
      void inChatSig.value;
      void activeThreadSig.value;
      clearActivityTimer();

      const anyActive = hasAnyActiveTurn(actors);
      if (anyActive) void previewStore.version.value;
      if (!actors.length || (!anyActive && !wakeNodes.length && !rawOptimistic.length)) {
        if (latestActivityByThread.size || latestQueueByThread.size) applyAct(EMPTY_MAP, EMPTY_MAP);
        return;
      }

      const nowMs = nowFn();
      const { res, byThread, waitingByThread, nextExpiryMs } = projectLiveActivity(previewStore, {
        actors,
        wakeNodes,
        rawOptimistic,
        messagesById: projection.value.graph.messagesById,
        edges: anyActive
          ? collectGraphEdges(ctx.state, [], actors, undefined, mountOpts.getEdges, live ? bus.liveEdges.value : undefined)
          : [],
        nodeLists: [taskQuery.value.items, extraTaskItems],
        state: ctx.state,
        nowMs,
        previousByThread: latestActivityByThread,
        staleAfterSecs: mountOpts.staleAfterSecs,
        pendingWakeTtlMs: mountOpts.pendingWakeTtlMs,
      });

      applyAct(byThread, waitingByThread);

      if (!live && res.unresolvedRefs.length > 0 && !taskQueryStarted && !sig.aborted) {
        taskQueryStarted = true;
        taskQuerySig.value = queryNodes(ctx.state, undefined, sig, ['task', 'review']);
      }

      activityExpiryTimer = scheduleActivityExpiry(nextExpiryMs, nowMs, sig, () => {
        activityExpiryTimer = null;
        activityTick.value = tick + 1;
      });
    }, { signal: sig, owner: ctx.owner });

    effect(() => {
      const targetId = bus.restoreFocusTo.value;
      if (!targetId) return;
      bus.restoreFocusTo.value = null;
      queueMicrotask(() => {
        const scroller = feed.scrollerElement;
        if (sig.aborted || !scroller || scroller.clientHeight <= 0) return;
        const mountedArticle = feed.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${CSS.escape(targetId)}"]`);
        const mountedWrap = mountedArticle?.closest<HTMLElement>('[data-feed-key]') ?? mountedArticle;
        if (!mountedWrap) return;
        if (mountedWrap.tabIndex < 0) mountedWrap.tabIndex = 0;
        mountedWrap.focus({ preventScroll: true });
      });
    }, { signal: sig, owner: ctx.owner });

    const opOutcome = (s: string) => s === 'unknown' ? 'unknown' : (s === 'queued' || s === 'inflight') ? 'pending' : 'applied';
    const failIfBad = (r: { readonly status: string; readonly error?: { readonly message?: string }; readonly conflict?: { readonly reason?: string } }, label: string): void => {
      if (r.status === 'failed' || r.status === 'conflict') {
        throw new Error(r.error?.message ?? r.conflict?.reason ?? `${label} ${r.status === 'conflict' ? 'conflicted' : 'failed'}`);
      }
    };
    const objSchema = (properties?: Record<string, unknown>, required?: readonly string[]): JsonSchema =>
      ({ type: 'object', additionalProperties: false, ...(required ? { required } : {}), ...(properties ? { properties } : {}) }) as JsonSchema;
    const sendCmd: CommandSpec = {
      ...SWARM_SEND_CMD_META,
      run: async (args, cmdCtx) => {
        const p = parseSwarmSendArgs(args, cmdCtx, selfIdSig.peek());
        const { replyTo, sourceView } = p;
        const sendView = (sourceView ?? getView()).trim().toLowerCase();
        const curMsgs = replyTo && !latestMessagesById.size ? projection.peek().graph.messagesById : latestMessagesById;
        const parent = replyTo ? curMsgs.get(replyTo) : undefined;
        const rootId = replyTo ? (parent?.rootId ?? parent?.id ?? replyTo) : p.msgId;
        const repNode = replyTo ? (ctx.state.node?.(rootId).peek() ?? lookupHydratedNode(bus, rootId)) : null;
        const isBranch = Array.isArray(repNode?.tags) && repNode.tags.includes('branch');
        const targetChannel = isBranch ? MAIN_CHANNEL : ch.resolveSend(
          replyTo,
          p.rawChannel?.trim() || (!replyTo && sendView && sendView !== 'chat' ? MAIN_CHANNEL : null),
        );
        const ms = multiCtlSig.peek()?.resolveSend({ state: ctx.state, replyTo, ...(parent?.id ? { parentId: parent.id } : {}), targetChannel, visibleChannels: ch.visible.peek() });
        const effectiveChannel = ms ? ms.effectiveChannel : targetChannel;
        const targetStoreState = ms ? ms.targetStoreState : ctx.state;
        const preSendRoots = !replyTo && targetChannel === ch.active.peek() ? latestChannelMsgs : [];
        const actorsSnapshot = actorsQuery.peek().items;
        const audP = resolveAudSend(targetStoreState, args['audience'], p.text, actorsSnapshot, {
          channel: effectiveChannel, threadId: replyTo ? rootId : '', isBranch,
        });
        const peopleState = audP ? await audP : null;
        const entry = await submitSwarmSend(
          peopleState ?? targetStoreState, bus, peopleState ? null : previewStore, p, effectiveChannel, rootId, actorsSnapshot, nowFn(),
          { staleAfterSecs: mountOpts.staleAfterSecs, messagesById: curMsgs, ...(cmdCtx.prepare ? { prepare: cmdCtx.prepare } : {}) },
        );
        failIfBad(entry, 'Message send');
        const outcome = opOutcome(entry.status);
        if (!replyTo && outcome !== 'unknown') readCtrl.noteRootSend(targetChannel, preSendRoots, inChatSig.peek());
        if (getView() !== 'chat' && outcome !== 'unknown') {
          const lbl = replyTo ? 'Thread' : targetChannel !== MAIN_CHANNEL ? `> ${targetChannel}` : 'Chat';
          showToast({
            message: `${outcome === 'pending' ? 'Queued for' : 'Sent to'} ${lbl}`,
            tone: 'neutral',
            durationMs: 2_500,
            action: {
              label: 'View',
              onAction: () => {
                navigateSwarm(doc, bus, ctx, {
                  view: 'chat',
                  ...(replyTo ? { thread: replyTo } : { channel: targetChannel === MAIN_CHANNEL ? '' : targetChannel, thread: '' }),
                });
              },
            },
            document: doc,
          });
        }
        return { value: { clientOpId: entry.clientOpId, status: entry.status }, outcome };
      },
    };

    const chatCmd = (
      id: string, title: string, description: string, icon: string, door: 'read' | 'two-way',
      capabilities: readonly Capability[], run: CommandSpec['run'],
      extra?: { readonly argsSchema?: JsonSchema; readonly expose?: CommandSpec['expose'] },
    ): CommandSpec => ({ id, title, description, category: 'Chat', icon, door, capabilities, ...extra, run } as CommandSpec);

    const retryCmd = chatCmd(
      'swarm.message.retry', 'Retry failed message',
      'Retry a failed message send.',
      'refresh-cw', 'two-way', ['state.write'],
      async (args) => {
        const opId = String(args['clientOpId'] ?? '');
        let fb: GraphMessage | undefined;
        for (const m of latestMessagesById.values()) if (m.clientOpId === opId) { fb = m; break; }
        const res = await retrySwarmSend(ctx.state, bus, opId, fb);
        if (!res) return { retried: false, status: 'missing' };
        failIfBad(res, 'Message retry');
        return { value: { retried: true, clientOpId: res.clientOpId, status: res.status }, outcome: opOutcome(res.status) };
      },
      { argsSchema: objSchema({ clientOpId: sProp(128) }, ['clientOpId']), expose: { omnibox: false, webmcp: 'inspect' } },
    );

    const markReadCmd = chatCmd(
      'swarm.feed.mark_read', 'Mark chat as read',
      'Mark the active channel as read.',
      'check-circle', 'two-way', ['state.write'],
      () => {
        const r = readCtrl.markActiveRead();
        showToast({ message: 'Marked as read', tone: 'neutral', durationMs: 5_000, undoLabel: 'Undo', undo: r.undo, document: doc });
        return { value: { lastReadSeq: r.lastReadSeq }, undo: r.undo, redo: r.redo, undoToast: true };
      },
      { argsSchema: objSchema() },
    );

    const directExpose: CommandSpec['expose'] = { omnibox: false, webmcp: 'direct' };
    const openThreadCmd = chatCmd(
      'swarm.thread.open', 'Open reply thread',
      'Open a message reply thread.',
      'message-circle', 'two-way', ['ui.navigate'],
      (args) => {
        const tid = String(args['threadId'] ?? '');
        openThread(tid, args['intent'] === 'inspect' ? 'inspect' : 'reply');
        return { threadId: tid };
      },
      { argsSchema: objSchema({ threadId: sProp(128), intent: { type: 'string', enum: ['reply', 'inspect'] } }, ['threadId']), expose: directExpose },
    );

    const openAuxCmd = chatCmd(
      'swarm.aux.open', 'Open referenced document',
      'Open a knowledge or artifact document.',
      'file', 'read', ['ui.read', 'state.read'],
      (args) => {
        const raw = String(args['id'] ?? '').trim();
        const scheme: 'aux' | 'artifact' = args['scheme'] === 'artifact' || raw.startsWith('artifact://') ? 'artifact' : 'aux';
        const ref = resolveAuxRef(scheme, raw, latestKnowledge);
        overlays.openAux(ref, null);
        return { uri: ref.uri, resolved: ref.resolved, title: ref.title };
      },
      { argsSchema: objSchema({ id: sProp(128), scheme: { type: 'string', enum: ['aux', 'artifact'] } }, ['id']), expose: directExpose },
    );

    const bumpActivity = (): void => { activityTick.value = activityTick.peek() + 1; };
    bindSwarmResumeSync(doc, ctx, bus, bumpActivity, getView);
    const refreshCmd = createSwarmRefreshCommand(ctx, getView, bumpActivity);

    for (const cmd of [sendCmd, retryCmd, markReadCmd, fc.command, openThreadCmd, openAuxCmd, refreshCmd]) {
      ctx.registerCommand(cmd);
    }
  };
  return (root: HTMLElement, ctx: WidgetContext): void | Promise<void> => {
    const sig = ctx.signal;
    // Avoid post-paint CLS when waiting state is already active before first feed mount.
    if (!getProvenanceParsers() && hasWaitingActivityHint(acquireSwarmBus(root.ownerDocument, sig))) {
      const scope = createScope({ signal: sig, ...(ctx.owner ? { owner: ctx.owner } : {}) });
      const run = () => { if (!sig.aborted) scope.run(() => mount(root, ctx)); };
      return ensureProvenanceParsers().then(run, run);
    }
    mount(root, ctx);
  };
}

export const mountSwarmFeed: WidgetFactory = createSwarmFeedFactory();
