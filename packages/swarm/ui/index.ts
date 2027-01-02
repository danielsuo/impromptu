// packages/swarm/ui — Single chronological Omni-Chat (`swarm.feed`, 0 channels), collapsible reply thread
// (`swarm.thread`), passive top-right 4-mood animated cat pet (`swarm.agents_pet`), live agents roster
// (`swarm.agents`), and `@mention` completion provider (`swarm.omnibox.mentions`).

import type { ImpClient } from '@imp/core/host/client.js';
import type { CommandSpec } from '@imp/core/dispatch.js';
import { type ReadonlySignal, computed, createScope, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord, OutboxActionExecutor } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest, WidgetRegistry, WidgetTrust } from '@imp/core/widgets.js';
import '@imp/components/drawer.js';
import type { ImpDrawer } from '@imp/components/drawer.js';
import type { ImpFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { type ImpNavStack, defineNavStack } from '@imp/components/nav_stack.js';
import type { OmniboxProvider } from '@imp/components/omnibox.js';
import type { AgentsApiClient } from './agent_crud.js';
import type { SwarmAgentsMountOptions } from './agents.js';
import type { SwarmAgentsPetMountOptions } from './agents_pet.js';
import type { BriefChromeSummaryLike, BriefSyncLike, SwarmBriefMountOptions } from './brief.js';
import type { SwarmAuxRenderContext, SwarmChatAuxSource } from './swarm_aux.js';
import { acquireActivityPreviewStore } from './activity_preview.js';
import { type AnyUiState, acquireSwarmBus, collectGraphEdges, queryActors, queryNodes } from './bus.js';
import { SWARM_SEND_CMD_META, attachSwarmLiveStream, bindBusLocalReady, parseSwarmSendArgs, resolveBranchReturn, submitSwarmSend } from './bus.js';
import { bindEmbeddedReactionDelta } from './history_cache.js';
import type { ChannelsApiClient } from './channel_crud.js';
import { canProbeReadHead, notifyChannelMarkedRead, probeChannelReadHead } from './feed_read.js';
import {
  BRIEF_DECIDE_EVENT,
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENT_DETAIL_KIND,
  SWARM_AGENT_DETAIL_MANIFEST,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_BRIEF_DETAIL_KIND,
  SWARM_BRIEF_DETAIL_MANIFEST,
  SWARM_BRIEF_KIND,
  SWARM_BRIEF_MANIFEST,
  SWARM_THREAD_KIND,
  type ThreadLayoutMode,
  isBriefDecideItemId,
  resolveThreadLayout,
} from './mention_mask.js';
import { getUnreadMentions, getWaitingCounts } from './mentions.js';
import { SWARM_THREAD_MANIFEST } from './message_body.js';
import { acquireThreadReadStore } from './message_status.js';
import {
  ACTION_BTW_SEND,
  attachReadMarkerSync,
  bindReadStoreReset,
  bindSwarmOutboxState,
  createChannelsApiClient,
  isSwarmOutboxState,
  registerChannelOutboxExecutors,
  resolveSwarmAudienceSend,
} from './outbox.js';
import {
  FEED_LAST_READ_STORAGE_KEY,
  type SwarmHistoryApiClient,
  type SwarmReadCacheLike,
  acquireChannelReadStore,
  acquireFeedUnreadOwners,
  bindBusReadCache,
  clearBusUnreadCache,
  createHttpHistoryApi,
  lookupHydratedNode,
  lookupHydratedThreadChannel,
  pauseBusReadSeedGate,
  resolveReadSeedGate,
  setBusChannelUnread,
  setBusReadSeedGate,
} from './history.js';
import {
  CHANNEL_QUERY_TAGS,
  CHAT_MARK_READ_EVENT,
  CHAT_VIEW_UNREAD_EVENT,
  type ChannelActivitySnapshot,
  type ChatChannelItem,
  MAIN_CHANNEL,
  type UserChannelDescriptor,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  channelRecordToNode,
  createBusUnreadTracker,
  mergeChannelNodes,
  projectPluginChannels,
  projectUserChannels,
  resolveNodeChannel,
  resolveRenamedChannelTarget,
  resolveSendChannel,
} from './channels.js';
import {
  type WaitingSubscribeStoreDelta,
  acquireChannelMuteStore,
  bindBusDisabledPlugins,
  getSharedOfflineCache,
  isSwarmAuthBlocked,
  onWaitingActivityHint,
  readNodeWaiting,
  registerSwarmWipeHook,
  registerWaitingStoreDelta,
  resolveSwarmPartition,
  setBusIdleWarmHint,
  sumUnmutedUnread,
} from './channel_mute.js';
import {
  SWARM_FEED_KIND,
  SWARM_FEED_MANIFEST,
  type SwarmFeedMountOptions,
  type SwarmMentionsProvider,
  type SwarmMentionsProviderOptions,
  createSwarmFeedFactory,
  createSwarmMentionsProvider,
  mountSwarmFeed,
  renderMentionCandidate,
} from './feed.js';
import {
  type ClassifyMoodOptions,
  projectStoreGraph,
} from './graph.js';
import type { SwarmOmniboxConfig } from './search_tags.js';
import { resolveViewerHandle } from './tokens.js';
import type { SwarmThreadMountOptions, ThreadOmniboxContext } from './thread.js';

function memoImport<M>(loader: () => Promise<M>): { readonly get: () => M | null; readonly load: () => Promise<M> } {
  let cached: M | null = null;
  let pending: Promise<M> | null = null;
  return {
    get: () => cached,
    load: () => cached
      ? Promise.resolve(cached)
      : (pending ?? (pending = loader().then((m) => (cached = m), (e) => { pending = null; throw e; }))),
  };
}

function lazyWidget<M>(
  mod: { readonly get: () => M | null; readonly load: () => Promise<M> },
  make: (m: M) => WidgetFactory,
): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void | Promise<void> => {
    if (ctx.signal.aborted) return;
    const ready = mod.get();
    if (ready) return make(ready)(root, ctx);
    const scope = createScope({ signal: ctx.signal, ...(ctx.owner ? { owner: ctx.owner } : {}) });
    return mod.load().then((m) => {
      if (ctx.signal.aborted) return;
      return scope.run(() => make(m)(root, ctx));
    });
  };
}

const threadMod = memoImport(() => import('./thread.js'));
const agentsMod = memoImport(() => import('./agents.js'));
const agentsPetMod = memoImport(() => import('./agents_pet.js'));
const agentPaneMod = memoImport(() => import('./agent_pane.js'));
const briefMod = memoImport(() => import('./brief.js'));
const briefDetailMod = memoImport(() => import('./brief_detail.js'));
const searchTagsMod = memoImport(() => import('./search_tags.js'));
const waitingMod = memoImport(() => import('./waiting.js'));

function createSwarmThreadFactory(opts?: SwarmThreadMountOptions): WidgetFactory {
  return lazyWidget(threadMod, (m) => m.createSwarmThreadFactory(opts));
}
function createSwarmAgentsFactory(opts?: SwarmAgentsMountOptions): WidgetFactory {
  return lazyWidget(agentsMod, (m) => m.createSwarmAgentsFactory(opts));
}
function createSwarmAgentsPetFactory(opts?: SwarmAgentsPetMountOptions): WidgetFactory {
  return lazyWidget(agentsPetMod, (m) => m.createSwarmAgentsPetFactory(opts));
}
function createSwarmAgentDetailFactory(): WidgetFactory {
  return lazyWidget(agentPaneMod, (m) => m.createSwarmAgentDetailFactory());
}
function createSwarmBriefFactory(opts?: SwarmBriefMountOptions): WidgetFactory {
  return lazyWidget(briefMod, (m) => m.createSwarmBriefFactory(opts));
}
function createSwarmBriefDetailFactory(opts?: SwarmBriefMountOptions): WidgetFactory {
  return lazyWidget(briefDetailMod, (m) => m.createSwarmBriefDetailFactory(opts));
}
const mountSwarmThread: WidgetFactory = createSwarmThreadFactory();
const mountSwarmAgents: WidgetFactory = createSwarmAgentsFactory();
const mountSwarmAgentsPet: WidgetFactory = createSwarmAgentsPetFactory();
const mountSwarmAgentDetail: WidgetFactory = createSwarmAgentDetailFactory();
const mountSwarmBrief: WidgetFactory = createSwarmBriefFactory();
const mountSwarmBriefDetail: WidgetFactory = createSwarmBriefDetailFactory();

function lazySearchProvider(
  id: string,
  trigger: '>' | '?',
  opts: { readonly signal: AbortSignal; readonly omniboxConfig?: SwarmOmniboxConfig },
  make: (m: typeof import('./search_tags.js')) => OmniboxProvider,
): OmniboxProvider {
  const triggers = [trigger];
  if (opts.omniboxConfig?.enabled !== true) return { id, triggers, query: () => [] };
  const ready = searchTagsMod.get();
  if (ready) return make(ready);
  const scope = createScope({ signal: opts.signal });
  let inner: OmniboxProvider | null = null;
  return {
    id,
    triggers,
    query: (req) => {
      if (req.signal.aborted || opts.signal.aborted) return [];
      if (inner) return inner.query(req);
      return searchTagsMod.load().then((m) => {
        if (req.signal.aborted || opts.signal.aborted) return [];
        return (inner ??= scope.run(() => make(m))).query(req);
      });
    },
  };
}

export function createSwarmGoProvider(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly document?: Document | null;
    readonly view?: ReadonlySignal<string>;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
  },
): OmniboxProvider {
  return lazySearchProvider('swarm.omnibox.go', '>', opts, (m) => m.createSwarmGoProvider(state, opts));
}

export const SWARM_WIDGET_MANIFESTS: readonly WidgetManifest[] = Object.freeze([
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_MANIFEST,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENT_DETAIL_MANIFEST,
  SWARM_BRIEF_MANIFEST,
  SWARM_BRIEF_DETAIL_MANIFEST,
]);

export interface RegisterSwarmWidgetsOptions extends ClassifyMoodOptions {
  readonly client?: ImpClient;
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: import('./message_body.js').RestoreDraftHandler;
  readonly getViewerUserName?: () => string;
  readonly agentsApi?: AgentsApiClient;
  readonly channelsApi?: ChannelsApiClient;
  readonly historyApi?: SwarmHistoryApiClient;
  readonly fetchFn?: typeof fetch;
  readonly getStoreId?: () => string;
  readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta;
  readonly chromeSummary?: ReadonlySignal<BriefChromeSummaryLike | null>;
  readonly registerCommand?: (spec: CommandSpec, signal: AbortSignal) => void;
  readonly loadCatalog?: boolean;
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly pendingWakeTtlMs?: number;
  readonly trust?: WidgetTrust;
  readonly replace?: boolean;
  readonly signal?: AbortSignal;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`clients/web/core/widgets.ts`). */
export interface SwarmPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly disabledPlugins?: ReadonlySignal<readonly string[]>;
  readonly state?: AnyUiState;
  readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta;
  readonly chromeSummary?: ReadonlySignal<(BriefChromeSummaryLike & { readonly waitingCount?: number; readonly waitingForMeCount?: number }) | null>;
  readonly client?: ImpClient;
  readonly prefetch?: import('@imp/core/prefetch.js').PrefetchScheduler;
  readonly setIdleWarmHint?: (kind: 'unread_channel' | 'needs_you', value: string | null) => void;
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
  readonly omniboxConfig?: SwarmOmniboxConfig;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly registerCommand?: (spec: CommandSpec, signal: AbortSignal) => void;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, signal?: AbortSignal) => () => void;
  readonly registerChromeWidget?: (spec: {
    readonly id: 'agents';
    readonly widgetId: string;
    readonly slot?: string;
    readonly order: number;
    readonly icon: string;
    readonly ariaLabel: string;
    readonly viewId: string;
  }) => void;
}

export interface SwarmPageIndicator {
  readonly tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
  readonly count: number;
  readonly cap: number;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface SwarmWorkbenchPageHook {
  readonly id: 'chat' | 'brief' | 'agents';
  readonly indicator?: ReadonlySignal<SwarmPageIndicator | null>;
  readonly unread?: ReadonlySignal<{ readonly count: number; readonly mentions?: number; readonly waiting?: number }>;
  readonly renderAuxView?: (container: HTMLElement, ctx: SwarmAuxRenderContext) => void;
  readonly isDetailOpen?: (params: Readonly<Record<string, string>>) => boolean;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx?: { readonly state?: { readonly node?: (id: string) => { peek(): unknown } } },
  ) => Readonly<Record<string, string>> | null;
  readonly onRefresh?: () => Promise<void> | void;
  readonly getContextPrefill?: (params: Readonly<Record<string, string>>) => string;
  readonly detailReplyCommandId?: string;
  readonly canReplyDetail?: (params: Readonly<Record<string, string>>) => boolean;
  readonly onViewStateChange?: (state: 'active' | 'warm-frozen' | 'hibernated') => void;
}

export interface SwarmWorkbenchHost {
  readonly document?: Document;
  readonly client?: ImpClient;
  readonly chromeSummary?: ReadonlySignal<BriefChromeSummaryLike | null>;
  readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta;
  readonly state?: { readonly sync?: ReadonlySignal<BriefSyncLike> };
  readonly params?: ReadonlySignal<Readonly<Record<string, string>>>;
  readonly disabledPlugins?: ReadonlySignal<readonly string[]>;
  readonly readCache?: SwarmReadCacheLike | null;
  readonly navigateView: (view: string, extra?: Readonly<Record<string, string>>) => void;
  readonly openDetail?: (value: string, opts?: { readonly pageId?: string; readonly focusOmnibox?: boolean }) => boolean;
  readonly closeDetail?: (pageId?: string) => boolean;
  readonly openThread?: (threadId: string, opts?: { readonly focusOmnibox?: boolean }) => void;
  readonly closeThread?: () => boolean;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'swarm';
    readonly pageHooks: readonly SwarmWorkbenchPageHook[];
    readonly composer: {
      readonly commandId: 'swarm.message.send';
      readonly targetPageId: 'chat';
      readonly detailParam: 'thread';
      readonly scopeParam: 'channel';
      readonly supportsAttachments: true;
      readonly getChannels: () => readonly { readonly id: string; readonly label: string; readonly description?: string }[];
    };
    readonly commands: readonly CommandSpec[];
    readonly slashAliases: readonly {
      readonly slash: string;
      readonly title: string;
      readonly commandId: string;
      readonly description: string;
      readonly icon?: string;
      readonly compose?: boolean;
      readonly multiline?: boolean;
      readonly emptyHint?: string;
      readonly parseArgs?: (raw: string) => Readonly<Record<string, unknown>> | null;
    }[];
  }) => () => void;
}

const PREFILL_HANDLE_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
const docChatSrc = new WeakMap<Document, ReturnType<typeof signal<SwarmChatAuxSource | null>>>();
const docClient = new WeakMap<Document, ImpClient>();
function getDocChatSrc(doc: Document): ReturnType<typeof signal<SwarmChatAuxSource | null>> {
  let s = docChatSrc.get(doc);
  if (!s) docChatSrc.set(doc, (s = signal<SwarmChatAuxSource | null>(null)));
  return s;
}
const DEFAULT_COMPOSER_CHANNELS: readonly ChatChannelItem[] = buildVisibleChannels([]);

/** Computes the `@<agent> ` omnibox prefill for an `agents` detail route (empty on human profiles). */
function resolveSwarmAgentsPrefill(params: Readonly<Record<string, string>>): string {
  if (params['human']) return '';
  const raw = (params['agent'] || params['focus'] || '').trim().replace(/^@+/, '');
  if (!raw || /^(?:human|role):/i.test(raw)) return '';
  const stripped = raw.replace(/^agent:/i, '').trim().replace(/^@+/, '');
  if (!stripped || stripped.includes(':') || /^(?:system|store)$/i.test(stripped)) return '';
  return PREFILL_HANDLE_RE.test(stripped) ? `@${stripped} ` : '';
}

function recOf(v: unknown): Record<string, unknown> | null {
  return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function strOf(r: Record<string, unknown> | null, key: string): string {
  const v = r?.[key];
  return typeof v === 'string' ? v.trim() : '';
}

/**
 * Creates the opt-in `swarm.omnibox.store` provider (`?`), lazily loading the
 * curated Store node indexer on the first `?` query so cold Chat boot stays lean.
 */
export function createSwarmOmniboxProvider(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly document?: Document | null;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
    readonly getViewerUserName?: () => string;
  },
): OmniboxProvider {
  return lazySearchProvider('swarm.omnibox.store', '?', opts, (m) => m.createSwarmStoreOmnibox(state, opts));
}

function pickDef<T extends object, K extends keyof T>(src: T | undefined, keys: readonly K[]): Partial<Pick<T, K>> {
  const out: Partial<Pick<T, K>> = {};
  if (src) for (const k of keys) if (src[k] != null) out[k] = src[k];
  return out;
}

const floorNat = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.floor(v) : -1);
const hasCsWait = (cs: { readonly waitingCount?: number; readonly waitingForMeCount?: number; readonly openApprovals?: number } | null | undefined): boolean =>
  (cs?.waitingCount ?? 0) > 0 || (cs?.waitingForMeCount ?? 0) > 0 || (cs?.openApprovals ?? 0) > 0;
const emitChatUnread = (
  doc: Document,
  sig: AbortSignal,
  count: number | null,
  mentions: number | null = null,
  waiting: number | null = null,
): void => {
  doc.dispatchEvent?.(new CustomEvent(CHAT_VIEW_UNREAD_EVENT, {
    detail: { view: 'chat', count, mentions, waiting, signal: sig },
  }));
};

/**
 * Publishes the unified persisted Chat unread count while `swarm.feed` is unmounted (e.g. cold boot
 * on `Agents`, `Quota`, or `Settings`), yielding cleanly without flicker as soon as `swarm.feed` mounts.
 */
function attachBackgroundUnreadPublisher(opts: {
  readonly doc: Document;
  readonly state: AnyUiState;
  readonly signal: AbortSignal;
  readonly client?: ImpClient;
  readonly chromeSummary?: ReadonlySignal<{ readonly waitingCount?: number; readonly waitingForMeCount?: number } | null>;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
}): void {
  const { doc, state, signal: hostSig, client, chromeSummary, getEdges, getViewerUserName } = opts;
  if (
    hostSig.aborted
    || typeof doc.dispatchEvent !== 'function'
    || typeof doc.addEventListener !== 'function'
    || typeof state.query !== 'function'
    || typeof state.local !== 'function'
  ) return;
  const bus = acquireSwarmBus(doc, hostSig);
  bindBusLocalReady(bus, state, hostSig);
  const gateOwner = {};
  const owners = acquireFeedUnreadOwners(bus);
  const keyPrefix = `widget:${SWARM_FEED_KIND}:`;
  let runAc: AbortController | null = null;
  let lastPub = '';
  let lastSnap: ChannelActivitySnapshot | null = null;
  let lastVis: readonly ChatChannelItem[] = [];
  let lastTruncated = false;
  let probeAc: AbortController | null = null;
  let activeTracker: ReturnType<typeof createBusUnreadTracker> | null = null;
  let activeLastRead: ReturnType<typeof state.local<number>> | null = null;
  let activeRecompute: (() => void) | null = null;
  let activeWStore: { readonly state: ReadonlySignal<{ readonly snapshotLoaded: boolean }> } | null = null;
  let waitingBound = false;

  const isWaitingHydrating = (): boolean =>
    waitingBound && !activeWStore?.state.peek().snapshotLoaded
    && (state.sync?.peek().phase ?? 'live') === 'live'
    && (!activeWStore || hasCsWait(chromeSummary?.peek()));

  const ensureWaiting = (): void => {
    if (waitingBound || hostSig.aborted) return;
    waitingBound = true;
    void waitingMod.load().then((m) => {
      if (hostSig.aborted) return;
      const wStore = m.acquireWaitingStore(bus);
      activeWStore = wStore;
      wStore.configure({ client, getStoreId: () => state.sync?.peek().storeId?.trim() || 'default' });
      wStore.watch({
        doc,
        ctx: { state, signal: hostSig } as unknown as Parameters<typeof wStore.watch>[0]['ctx'],
        nodeQueries: bus.liveStreamActive.peek() ? [bus.liveMessages, bus.liveTasks, bus.liveGoals] : [],
      });
      activeRecompute?.();
    }, () => { waitingBound = false; activeRecompute?.(); });
  };
  onWaitingActivityHint(bus, ensureWaiting, hostSig);
  registerSwarmWipeHook(() => { lastPub = ''; }, () => null, hostSig);

  const stop = (): void => {
    setBusReadSeedGate(bus, gateOwner, null);
    if (runAc) {
      runAc.abort();
      runAc = null;
    }
    activeTracker = activeLastRead = activeRecompute = lastSnap = probeAc = null;
    lastVis = [];
    lastTruncated = false;
    lastPub = '';
  };

  const mutes = acquireChannelMuteStore(bus);
  const publish = (counts: ReadonlyMap<string, number>): void => {
    if (hostSig.aborted || owners.peek() > 0) return;
    setBusChannelUnread(bus, counts);
    const muted = mutes.muted.peek();
    const total = sumUnmutedUnread(counts, muted);
    const mentions = sumUnmutedUnread(getUnreadMentions(counts), muted);
    const waiting = sumUnmutedUnread(getWaitingCounts(counts), muted);
    if (!waiting && isWaitingHydrating()) return;
    const key = `${total},${mentions},${waiting}`;
    if (key === lastPub) return;
    lastPub = key;
    emitChatUnread(doc, hostSig, total, mentions, waiting);
  };

  const start = (): void => {
    if (runAc || hostSig.aborted || owners.peek() > 0) return;
    const ac = new AbortController();
    runAc = ac;
    const sig = ac.signal;
    const tracker = createBusUnreadTracker(bus, state, sig, { keyPrefix, claimOwner: false });
    activeTracker = tracker;
    const lastReadSig = state.local<number>('persisted', `${keyPrefix}${FEED_LAST_READ_STORAGE_KEY}`, -1);
    activeLastRead = lastReadSig;
    const live = bus.liveStreamActive.peek();
    const msgQ = live ? bus.liveMessages : queryNodes(state, undefined, sig, ['message', 'post']);
    const chQ = queryNodes(state, undefined, sig, CHANNEL_QUERY_TAGS);
    const taskQ = live ? bus.liveTasks : queryNodes(state, undefined, sig, ['task']);
    const goalQ = live ? bus.liveGoals : queryNodes(state, undefined, sig, ['goal']);

    const recompute = (): void => {
      if (sig.aborted || owners.peek() > 0 || !lastSnap) return;
      publish(tracker.update(lastSnap, lastVis, '', false));
    };
    activeRecompute = recompute;
    tracker.subscribe?.(recompute, sig);
    mutes.subscribe(recompute, sig);
    const hasWait = (n: NodeRecord): boolean => Boolean(readNodeWaiting(n)?.length);
    effect(() => {
      if (waitingBound || sig.aborted) return;
      if (hasCsWait(chromeSummary?.value) || [msgQ, taskQ, goalQ].some((q) => q.value.items.some(hasWait))) {
        ensureWaiting();
      }
    }, { signal: sig });
    if (!chromeSummary && doc.querySelector?.('meta[name="imp-asset-manifest"]')) ensureWaiting();
    let prevUsers: Map<string, UserChannelDescriptor> | undefined;

    effect(() => {
      const mq = msgQ.value;
      const cq = chQ.value;
      const tq = taskQ.value;
      const gq = goalQ.value;
      const overlay = bus.channelOverlay.value;
      const persistedWm = lastReadSig.value;
      const overrideWm = bus.readOverride.value;
      const localReady = bus.localReady.value;
      const storeUid = bus.liveStoreUid.value;
      if (sig.aborted || owners.peek() > 0) return;
      const complete = mq.completeness === 'complete' && cq.completeness === 'complete';
      const wm = overrideWm ?? (typeof persistedWm === 'number' && Number.isFinite(persistedWm) && persistedWm >= 0 ? persistedWm : null);
      if (!complete) return;
      setBusReadSeedGate(bus, gateOwner, resolveReadSeedGate({
        complete,
        live,
        hasMore: mq.hasMore,
        nextCursor: mq.nextCursor,
        itemCount: mq.items.length,
        historyFetched: false,
        localReady,
        storeUid,
      }));
      const selfId = resolveViewerHandle(getViewerUserName?.());
      const chNodes = mergeChannelNodes(cq.items, overlay);
      const registered = projectPluginChannels(chNodes, bus.disabledPlugins.value);
      const userChannels = projectUserChannels(chNodes);
      const visible = buildVisibleChannels(registered, userChannels);
      const routedAboutIds = buildRoutedAboutIndex(tq.items, registered, userChannels);
      const edges = collectGraphEdges(state, mq.items, [], undefined, getEdges, live ? bus.liveEdges.value : undefined);
      const graph = projectStoreGraph(mq.items, edges, { selfId });
      lastVis = visible;
      lastTruncated = canProbeReadHead(mq);
      lastSnap = {
        messagesById: graph.messagesById,
        headSeq: graph.headSeq,
        complete,
        watermark: wm,
        selfId,
        registered,
        userChannels,
        routedAboutIds,
        workNodes: gq.items.length ? [...tq.items, ...gq.items] : tq.items,
      };
      if (!cq.hasMore) mutes.reconcile(userChannels, (id) => resolveRenamedChannelTarget(id, prevUsers, userChannels), prevUsers);
      prevUsers = new Map(userChannels.map((u) => [u.id, u]));
      publish(tracker.update(lastSnap, visible, '', false));
    }, { signal: sig });
  };

  doc.addEventListener(CHAT_MARK_READ_EVENT, (ev) => {
    if (hostSig.aborted || owners.peek() > 0 || !activeTracker || !lastSnap) return;
    const d = (ev as CustomEvent<{ readonly view?: string } | null>).detail;
    if (d?.view && d.view !== 'chat') return;
    const counts = activeTracker.markAllRead ? activeTracker.markAllRead(lastSnap, lastVis) : new Map<string, number>();
    notifyChannelMarkedRead(bus, '');
    const prevWm = activeLastRead?.peek() ?? -1;
    if (activeLastRead && Number.isFinite(prevWm) && prevWm >= 0 && lastSnap.headSeq > prevWm) {
      try { activeLastRead.value = lastSnap.headSeq; } catch { /* tainted */ }
    }
    publish(counts);
    const phase = state.sync?.peek().phase ?? 'live';
    if (lastTruncated && phase !== 'offline' && lastVis.length > 0 && runAc) {
      probeAc?.abort();
      const ac = new AbortController();
      probeAc = ac;
      const curRun = runAc.signal;
      const onAbort = (): void => ac.abort();
      curRun.addEventListener('abort', onAbort, { once: true });
      const getSid = (): string => state.sync?.peek().storeId?.trim() || 'default';
      const sid = getSid();
      void probeChannelReadHead({
        bus,
        api: createHttpHistoryApi(client ? { client } : undefined),
        channel: lastVis[0]!.id,
        targets: lastVis.map((c) => c.id),
        ...(sid !== 'default' ? { storeId: sid } : {}),
        getStoreId: getSid,
        refSeq: lastSnap.headSeq,
        signal: ac.signal,
      }).finally(() => {
        curRun.removeEventListener('abort', onAbort);
        if (probeAc === ac) probeAc = null;
      });
    }
  }, { signal: hostSig });

  let initial = true;
  effect(() => {
    const n = owners.value;
    if (n > 0) {
      initial = false;
      stop();
      return;
    }
    if (initial) {
      initial = false;
      // Yield one microtask so an immediately mounting `swarm.feed` on Chat owns the queries without duplicate reads.
      queueMicrotask(() => { if (!hostSig.aborted && owners.peek() === 0) start(); });
      return;
    }
    start();
  }, { signal: hostSig });

  hostSig.addEventListener('abort', stop, { once: true });
}

/**
 * Standard domain-free v2 plugin UI entrypoint invoked by any `clients/web/core/widgets.ts` shell host
 * (zero cross-plugin imports; `specs/workbench.md` §§1.2, 2.2, 5).
 */
export function registerWidgets(registry: WidgetRegistry, host?: SwarmPluginWidgetHost): void {
  const bgDoc = host?.document ?? (typeof document !== 'undefined' ? document : null);
  if (host?.disabledPlugins && host.signal && bgDoc) {
    bindBusDisabledPlugins(acquireSwarmBus(bgDoc, host.signal), host.disabledPlugins, host.signal);
  }
  if (host?.setIdleWarmHint && host.signal && bgDoc) {
    setBusIdleWarmHint(acquireSwarmBus(bgDoc, host.signal), host.setIdleWarmHint, host.signal);
  }
  if (host?.state && host.signal && host.subscribeStoreDelta && bgDoc) {
    const wBus = acquireSwarmBus(bgDoc, host.signal);
    registerWaitingStoreDelta(wBus, host.subscribeStoreDelta, host.signal);
    attachSwarmLiveStream(wBus, host.subscribeStoreDelta, host.signal, host.client);
    bindEmbeddedReactionDelta(wBus, host.subscribeStoreDelta, host.signal);
  }
  if (bgDoc && host?.client) {
    const cl = host.client;
    docClient.set(bgDoc, cl);
    host.signal?.addEventListener('abort', () => { if (docClient.get(bgDoc) === cl) docClient.delete(bgDoc); }, { once: true });
  }
  registerSwarmWidgets(registry, {
    replace: true,
    ...pickDef(host, ['signal', 'client', 'frameBridge', 'getEdges', 'getViewerUserName', 'subscribeStoreDelta', 'chromeSummary', 'registerCommand']),
  });
  if (host?.state && host.signal) {
    const state = host.state;
    const signal = host.signal;
    const obBus = bgDoc ? acquireSwarmBus(bgDoc, signal) : null;
    const btwEnv = { state, bus: obBus, client: host.client };
    if (isSwarmOutboxState(state)) {
      if (obBus) {
        bindSwarmOutboxState(obBus, state, signal);
        attachReadMarkerSync({
          state,
          channelRead: acquireChannelReadStore(obBus),
          threadRead: acquireThreadReadStore(obBus),
          ...(host.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
          signal,
        });
      }
      registerChannelOutboxExecutors({
        state,
        api: createChannelsApiClient({
          ...(host.client ? { client: host.client } : {}),
          getStoreId: () => state.sync.peek().storeId,
        }),
        toNode: channelRecordToNode,
        ...(host.registerActionExecutor ? { registerActionExecutor: host.registerActionExecutor } : {}),
        ...(obBus ? {
          onCommitted: (rec) => {
            const node = channelRecordToNode(rec);
            if (!node) return;
            const cur = obBus.channelOverlay.peek();
            const upserts = new Map(cur.upserts);
            const deletes = new Map(cur.deletes);
            deletes.delete(node.id);
            upserts.set(node.id, node);
            obBus.channelOverlay.value = { upserts, deletes };
          },
        } : {}),
        signal,
      });
      (host.registerActionExecutor ?? state.registerActionExecutor?.bind(state))?.(
        ACTION_BTW_SEND,
        async (e, c) => (await searchTagsMod.load()).execBtwOutbox(e, c, btwEnv),
        signal,
      );
    }
    if (bgDoc && obBus) {
      bindBusLocalReady(obBus, state, signal);
      bindReadStoreReset({
        bus: obBus,
        ...(isSwarmOutboxState(state) ? { state } : {}),
        channelRead: acquireChannelReadStore(obBus),
        threadRead: acquireThreadReadStore(obBus),
        ...pickDef(state, ['sync']),
        ...(host.getViewerUserName ? { getViewer: host.getViewerUserName } : {}),
        onReset: () => {
          pauseBusReadSeedGate(obBus);
          clearBusUnreadCache(obBus);
          bgDoc.dispatchEvent?.(new CustomEvent(BRIEF_DECIDE_EVENT, { detail: { count: null, wipe: true } }));
          emitChatUnread(bgDoc, signal, null);
        },
        signal,
      });
      attachBackgroundUnreadPublisher({
        doc: bgDoc,
        state,
        signal,
        ...pickDef(host, ['client', 'chromeSummary', 'getEdges', 'getViewerUserName']),
      });
    }
    if (host.registerOmniboxProvider && host.omniboxConfig?.enabled === true) {
      for (const prov of [
        createSwarmMentionsProvider(state, { signal, ...pickDef(host, ['getViewerUserName']) }),
        createSwarmOmniboxProvider(state, { signal, document: bgDoc, ...pickDef(host, ['omniboxConfig', 'navigate', 'getViewerUserName']) }),
        createSwarmGoProvider(state, { signal, document: bgDoc, omniboxConfig: host.omniboxConfig, ...pickDef(host, ['view', 'navigate']) }),
      ]) host.registerOmniboxProvider(prov, signal);
    }
    if (host.registerCommand) {
      const doc = bgDoc;
      const bus = obBus;
      const previewStore = doc ? acquireActivityPreviewStore(doc, signal) : null;
      const sendChQuery = queryNodes(state, undefined, signal, CHANNEL_QUERY_TAGS);
      const readCh = () => {
        const items = bus ? mergeChannelNodes(sendChQuery.peek().items, bus.channelOverlay.peek()) : sendChQuery.peek().items;
        const registered = projectPluginChannels(items, bus?.disabledPlugins.peek());
        const userChannels = projectUserChannels(items);
        return { registered, userChannels, visible: buildVisibleChannels(registered, userChannels) };
      };
      const readVisibleChannels = (): readonly ChatChannelItem[] => readCh().visible;
      if (doc) {
        const srcSig = getDocChatSrc(doc);
        const entry: SwarmChatAuxSource = { chQuery: sendChQuery, state, read: readVisibleChannels };
        srcSig.value = entry;
        signal.addEventListener('abort', () => { if (srcSig.peek() === entry) srcSig.value = null; }, { once: true });
      }
      const sendActorsQuery = queryActors(state, signal);
      const sendSpec: CommandSpec = {
        ...SWARM_SEND_CMD_META,
        run: async (args, cmdCtx) => {
          const p = parseSwarmSendArgs(args, cmdCtx, host.getViewerUserName?.());
          if (!bus) throw new Error('Swarm message bus unavailable');
          const { replyTo, sourceView } = p;
          const { registered, userChannels, visible } = readCh();
          const readNode = (id: string): NodeRecord | null => {
            const raw = (typeof state.node === 'function' ? state.node(id).peek() : undefined)
              ?? lookupHydratedNode(bus, id);
            if (!raw || raw.deleted || !Array.isArray(raw.tags)) return null;
            return raw as NodeRecord;
          };
          let parentChannel: string | null = null;
          if (replyTo) {
            if (registered.length > 0 || userChannels.length > 0) {
              let curId: string | null = replyTo;
              let resolved: string | null = null;
              for (let hops = 0; curId && hops < 8; hops++) {
                const curNode = readNode(curId);
                if (!curNode) break;
                if (curNode.tags.includes('branch')) { resolved = MAIN_CHANNEL; break; }
                const pBody = recOf(curNode.body);
                resolved = resolveNodeChannel(curNode.tags, strOf(pBody, 'channel') || undefined, registered, userChannels);
                if (resolved) break;
                const aboutRef = (strOf(pBody, 'node_id') || strOf(pBody, 'task_id')).replace(/^node:/, '');
                if (aboutRef) {
                  const aboutNode = readNode(aboutRef);
                  if (aboutNode) {
                    const aboutBody = recOf(aboutNode.body);
                    const aboutExplicit = resolveNodeChannel(
                      aboutNode.tags,
                      strOf(aboutBody, 'channel') || undefined,
                      registered,
                      userChannels,
                    );
                    if (aboutExplicit) { resolved = aboutExplicit; break; }
                    const hit = registered.find((rc) => rc.enabled && rc.routeAboutTags.some((t) => aboutNode.tags.includes(t)));
                    if (hit) { resolved = hit.id; break; }
                  }
                }
                const nextId = (strOf(pBody, 'reply_to') || strOf(pBody, 'parent_id') || strOf(pBody, 'thread_id')).replace(/^node:/, '');
                curId = nextId && nextId !== curId ? nextId : null;
              }
              if (!resolved) {
                const hydratedCh = lookupHydratedThreadChannel(bus, replyTo);
                if (hydratedCh && (hydratedCh === MAIN_CHANNEL || visible.some((c) => c.id === hydratedCh) || registered.some((c) => c.id === hydratedCh) || userChannels.some((c) => c.id === hydratedCh))) {
                  resolved = hydratedCh;
                }
              }
              if (resolved) parentChannel = resolved;
              else if (readNode(replyTo)) parentChannel = MAIN_CHANNEL;
            } else if (readNode(replyTo) || lookupHydratedThreadChannel(bus, replyTo) === MAIN_CHANNEL) {
              parentChannel = MAIN_CHANNEL;
            }
          }
          const sendView = sourceView ?? (host.view?.peek() ?? bus.route.peek().view ?? 'chat').trim().toLowerCase();
          const effectiveActiveChannel = !sendView || sendView === 'chat' ? bus.activeChannel.peek() : MAIN_CHANNEL;
          const targetChannel = parentChannel ?? resolveSendChannel({
            replyTo,
            explicitChannel: p.rawChannel,
            activeChannel: effectiveActiveChannel,
            registered,
            userChannels,
            visible,
          });
          let rootId = p.msgId;
          if (replyTo) {
            rootId = replyTo;
            const seen = new Set<string>([replyTo]);
            for (let hops = 0; hops < 8; hops++) {
              const curNode = readNode(rootId);
              if (!curNode || curNode.tags.includes('branch')) break;
              const pBody = recOf(curNode.body);
              const nextId = (
                strOf(pBody, 'reply_to')
                || strOf(pBody, 'replyTo')
                || strOf(pBody, 'parent_id')
                || strOf(pBody, 'parentId')
                || strOf(pBody, 'thread_id')
                || strOf(pBody, 'threadId')
              ).replace(/^node:/, '');
              if (!nextId || seen.has(nextId)) break;
              seen.add(nextId);
              rootId = nextId;
            }
          }
          const actorsSnapshot = sendActorsQuery.peek().items;
          const audP = resolveSwarmAudienceSend(bus, state, args['audience'], p.text, actorsSnapshot, {
            channel: targetChannel,
            threadId: replyTo ? rootId : '',
            isBranch: Boolean(replyTo && readNode(rootId)?.tags.includes('branch')),
          });
          const peopleState = audP ? await audP : null;
          const entry = await submitSwarmSend(
            peopleState ?? state, bus, peopleState ? null : previewStore, p, targetChannel, rootId, actorsSnapshot, Date.now(),
            cmdCtx.prepare ? { prepare: cmdCtx.prepare } : undefined,
          );
          return { clientOpId: entry.clientOpId, status: entry.status };
        },
      };
      host.registerCommand(sendSpec, signal);
      host.registerCommand({
        id: 'swarm.message.btw',
        title: 'Ask side question',
        description: 'Fork an isolated, read-only side-question thread.',
        category: 'Chat',
        icon: 'message-circle',
        door: 'two-way',
        capabilities: ['state.write'],
        expose: { omnibox: false, webmcp: 'inspect' },
        run: async (args, cmdCtx) => (await searchTagsMod.load()).runBtwCommand(args, cmdCtx, btwEnv, host, readCh),
      }, signal);
    }
  }
}

/**
 * Standard Workbench plugin entrypoint wiring `swarm`'s `chat` & `agents` page hooks,
 * `composer` (`swarm.message.send`), and plugin-owned thread/chat commands (`specs/workbench.md` §7.3).
 */
export function registerWorkbenchPlugin(wb: SwarmWorkbenchHost): () => void {
  const ac = new AbortController();
  const doc = wb.document ?? (typeof document !== 'undefined' ? document : null);
  const wbBus = doc ? acquireSwarmBus(doc, ac.signal) : null;
  if (wbBus && wb.disabledPlugins) bindBusDisabledPlugins(wbBus, wb.disabledPlugins, ac.signal);
  if (wbBus && wb.readCache) bindBusReadCache(wbBus, wb.readCache, ac.signal);
  const unwindChat: NonNullable<SwarmWorkbenchPageHook['onUnwindDetail']> = (p, c) => {
    const tid = (p['thread'] ?? '').trim();
    if (!tid || !wbBus) return null;
    const n = (c?.state?.node?.(tid).peek() as NodeRecord | undefined) ?? lookupHydratedNode(wbBus, tid);
    return resolveBranchReturn(wbBus, tid, n);
  };
  const unreadSig = signal<{ readonly count: number; readonly mentions?: number; readonly waiting?: number }>({
    count: 0, mentions: 0, waiting: 0,
  });
  const unreadRevSig = signal(0);

  const setUnread = (count: number, mentions: number, waiting: number): void => {
    const cur = unreadSig.peek();
    if (cur.count !== count || (cur.mentions ?? 0) !== mentions || (cur.waiting ?? 0) !== waiting) {
      unreadSig.value = { count, mentions, waiting };
    }
  };
  const onUnread = (ev: Event): void => {
    const d = (ev as CustomEvent<Record<string, unknown> | null>).detail;
    if (!d || typeof d !== 'object' || d['view'] !== 'chat') return;
    const rawCount = d['count'];
    if (rawCount === null) {
      setUnread(0, 0, 0);
      if (unreadRevSig.peek() > 0) unreadRevSig.value = unreadRevSig.peek() + 1;
      return;
    }
    const count = floorNat(rawCount);
    if (count < 0) return;
    unreadRevSig.value = unreadRevSig.peek() + 1;
    setUnread(count, Math.min(count, Math.max(0, floorNat(d['mentions']))), Math.max(0, floorNat(d['waiting'])));
  };
  doc?.addEventListener(CHAT_VIEW_UNREAD_EVENT, onUnread, { signal: ac.signal });
  registerSwarmWipeHook(() => setUnread(0, 0, 0), () => null, ac.signal);

  const briefLive = signal<{ readonly count: number; readonly storeId: string } | null>(null);
  const briefWipedCs = signal<unknown>(undefined);
  const curSid = (): string => wb.state?.sync?.peek().storeId?.trim() || 'default';
  doc?.addEventListener(BRIEF_DECIDE_EVENT, (ev) => {
    const d = (ev as CustomEvent<Record<string, unknown> | null>).detail;
    if (!d || typeof d !== 'object') return;
    const raw = d['count'];
    if (raw === null) {
      if (briefLive.peek() !== null) briefLive.value = null;
      if (d['wipe'] === true) briefWipedCs.value = wb.chromeSummary?.peek() ?? null;
      return;
    }
    const count = floorNat(raw);
    if (count < 0) return;
    const storeId = typeof d['storeId'] === 'string' && d['storeId'].trim() ? d['storeId'].trim() : curSid();
    const prev = briefLive.peek();
    if (!prev || prev.count !== count || prev.storeId !== storeId) briefLive.value = { count, storeId };
  }, { signal: ac.signal });
  registerSwarmWipeHook(
    () => {
      briefLive.value = null;
      briefWipedCs.value = wb.chromeSummary?.peek() ?? null;
    },
    () => resolveSwarmPartition(getSharedOfflineCache(), curSid()),
    ac.signal,
  );
  const briefIndicator = computed<SwarmPageIndicator | null>(() => {
    const s = wb.state?.sync?.value;
    if (isSwarmAuthBlocked(s)) return null;
    const sid = s?.storeId?.trim() || 'default';
    const live = briefLive.value;
    let n = 0;
    if (live && live.storeId === sid) {
      n = live.count;
    } else {
      const cs = wb.chromeSummary?.value ?? null;
      const wiped = briefWipedCs.value;
      const raw = cs && cs !== wiped && (!cs.storeId || cs.storeId === sid) ? cs.extras?.['brief_decide'] : undefined;
      n = floorNat(raw);
    }
    if (n <= 0) return null;
    const lb = `Brief \u00b7 ${n} to decide`;
    return { tone: 'warn', count: n, cap: 99, tooltip: lb, ariaLabel: lb };
  });
  // After first paint settles, so the count never competes with the page being opened.
  doc && setTimeout(() => briefMod.load().then((m) => m.watchBriefCount(doc, wb, ac.signal), () => {}), 2e3);
  const getBriefClient = (): ImpClient | null => wb.client ?? (doc ? docClient.get(doc) ?? null : null);

  const commands: readonly CommandSpec[] = [
    {
      id: 'swarm.thread.open',
      title: 'Open reply thread',
      description: 'Open a message reply thread in the Chat split pane.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      expose: { omnibox: false, webmcp: 'inspect' },
      run: (args) => {
        const tid = typeof args['threadId'] === 'string' ? args['threadId'].trim() : '';
        if (!tid) return;
        const focusOmnibox = Boolean(args['focusOmnibox']);
        if (wb.openDetail) wb.openDetail(tid, { pageId: 'chat', focusOmnibox });
        else wb.openThread?.(tid, { focusOmnibox });
      },
    },
    {
      id: 'swarm.thread.close',
      title: 'Close thread',
      description: 'Close the active reply thread pane.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: () => {
        const ret = wb.params ? unwindChat(wb.params.peek()) : null;
        if (ret) {
          const { view = 'chat', ...rest } = ret;
          wb.navigateView(view, rest);
          return true;
        }
        return wb.closeDetail ? wb.closeDetail('chat') : (wb.closeThread?.() ?? false);
      },
    },
    {
      id: 'swarm.chat.find',
      title: 'Find in Chat',
      description: 'Filter Omni-Chat messages by text, @agent, or tag.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: (args) => {
        const q = typeof args['q'] === 'string' ? args['q'] : '';
        wb.navigateView('chat', { q });
      },
    },
    {
      id: 'swarm.chat.mark_read',
      title: 'Mark Chat as read',
      description: 'Clear unread Chat indicator.',
      category: 'Chat',
      door: 'two-way',
      capabilities: [],
      run: () => {
        unreadSig.value = { count: 0, mentions: 0, waiting: unreadSig.peek().waiting ?? 0 };
        unreadRevSig.value = unreadRevSig.peek() + 1;
        doc?.dispatchEvent(new CustomEvent(CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }));
      },
    },
    {
      id: 'swarm.brief.reply',
      title: 'Reply to Brief item',
      description: 'Reply directly to the selected Brief Decide item.',
      category: 'Brief',
      door: 'two-way',
      capabilities: ['state.write'],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args, cmdCtx) => (await briefMod.load()).runBriefReplyCommand(doc, args, cmdCtx, {
        client: getBriefClient(),
        ...(wb.state?.sync ? { sync: wb.state.sync } : {}),
      }),
    },
  ];

  const loadAux = (
    c: SwarmAuxRenderContext,
    title: string,
    fn: (m: typeof import('./swarm_aux.js')) => void,
  ): void => {
    import('./swarm_aux.js').then(fn, () => c.update({
      state: wb.state?.sync?.peek().phase === 'offline' ? 'offline' : 'error',
      title,
      actionLabel: `Open ${title}`,
    }));
  };

  const unregister = wb.registerPlugin({
    plugin: 'swarm',
    composer: {
      commandId: 'swarm.message.send',
      targetPageId: 'chat',
      detailParam: 'thread',
      scopeParam: 'channel',
      supportsAttachments: true,
      getChannels: () => (doc ? docChatSrc.get(doc)?.peek()?.read() : undefined) ?? DEFAULT_COMPOSER_CHANNELS,
    },
    pageHooks: [
      {
        id: 'chat',
        unread: unreadSig,
        onUnwindDetail: unwindChat,
        renderAuxView: (_, c) => loadAux(c, 'Chat', (m) => m.bindChatAux(doc, unreadSig, unreadRevSig, doc ? getDocChatSrc(doc) : null, wb.state?.sync, c)),
      },
      {
        id: 'brief',
        indicator: briefIndicator,
        detailReplyCommandId: 'swarm.brief.reply',
        canReplyDetail: (p) => isBriefDecideItemId(p['item'] ?? ''),
        onRefresh: async () => { await briefMod.get()?.getBriefController(doc)?.refresh({ invalidate: true }); },
        onViewStateChange: (st) => { briefMod.get()?.getBriefController(doc)?.setActive(st === 'active'); },
        renderAuxView: (_, c) => loadAux(c, 'Brief', (m) => m.bindBriefAux(doc, getBriefClient(), wb.state?.sync, c)),
      },
      {
        id: 'agents',
        renderAuxView: (_, c) => loadAux(c, 'Agents', (m) => m.bindAgentsAux(doc, wb.state?.sync, c)),
        isDetailOpen: (p) => Boolean((p['human'] ?? '') || (p['agent'] ?? '') || (p['view'] === 'agents' && (p['focus'] ?? ''))),
        onUnwindDetail: (p) => (p['human'] ? { view: 'chat', agent: '', human: '', focus: '' } : null),
        getContextPrefill: resolveSwarmAgentsPrefill,
      },
    ],
    commands,
    slashAliases: [
      {
        slash: 'btw',
        title: '/btw',
        commandId: 'swarm.message.btw',
        description: 'Ask a read-only side question',
        icon: 'message-circle',
        compose: true,
        multiline: true,
        emptyHint: 'Enter a question after /btw.',
      },
      {
        slash: 'find',
        title: '/find',
        commandId: 'swarm.chat.find',
        description: 'Filter Omni-Chat messages',
        icon: 'search',
        parseArgs: (raw: string) => ({ q: raw }),
      },
      {
        slash: 'mark-read',
        title: '/mark-read',
        commandId: 'swarm.chat.mark_read',
        description: 'Clear unread mention indicator',
        icon: 'check',
      },
    ],
  });

  return () => {
    ac.abort();
    unregister();
  };
}

/** Registers all 4 `packages/swarm/ui` v0 widgets (`swarm.feed`, `swarm.thread`, `swarm.agents_pet`, `swarm.agents`). */
export function registerSwarmWidgets(registry: WidgetRegistry, opts: RegisterSwarmWidgetsOptions = {}): void {
  const trust: WidgetTrust = opts.trust ?? 'first-party';
  const common = {
    trust,
    ...(trust === 'first-party' ? { allowFirstParty: true } : {}),
    ...pickDef(opts, ['replace', 'signal']),
  };
  const agentOpts: SwarmAgentsMountOptions = {
    ...pickDef(opts, ['staleAfterMs', 'offlineTtlMs', 'getEdges', 'getViewerUserName', 'client', 'getStoreId', 'loadCatalog', 'now', 'tickMs']),
    ...(opts.agentsApi ? { api: opts.agentsApi } : {}),
  };
  const threadOpts: SwarmThreadMountOptions = {
    ...pickDef(opts, ['client', 'frameBridge', 'getEdges', 'onRestoreDraft', 'getViewerUserName', 'historyApi', 'fetchFn', 'getStoreId', 'now', 'pendingWakeTtlMs']),
    ...(opts.staleAfterMs !== undefined ? { staleAfterSecs: Math.floor(opts.staleAfterMs / 1000) } : {}),
  };
  const briefOpts: SwarmBriefMountOptions = pickDef(opts, [
    'client', 'getStoreId', 'getViewerUserName', 'subscribeStoreDelta', 'chromeSummary', 'registerCommand', 'now',
  ]);
  for (const [manifest, factory] of [
    [SWARM_FEED_MANIFEST, createSwarmFeedFactory({ ...threadOpts, ...pickDef(opts, ['channelsApi']) })],
    [SWARM_THREAD_MANIFEST, createSwarmThreadFactory(threadOpts)],
    [SWARM_AGENTS_PET_MANIFEST, createSwarmAgentsPetFactory({ ...agentOpts, ...pickDef(opts, ['workingHoldMs']) })],
    [SWARM_AGENTS_MANIFEST, createSwarmAgentsFactory(agentOpts)],
    [SWARM_AGENT_DETAIL_MANIFEST, createSwarmAgentDetailFactory()],
    [SWARM_BRIEF_MANIFEST, createSwarmBriefFactory(briefOpts)],
    [SWARM_BRIEF_DETAIL_MANIFEST, createSwarmBriefDetailFactory(briefOpts)],
  ] as const) registry.register(manifest, { ...common, factory });
}

export {
  BRIEF_DECIDE_EVENT,
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_AGENT_DETAIL_KIND,
  SWARM_AGENT_DETAIL_MANIFEST,
  SWARM_BRIEF_DETAIL_KIND,
  SWARM_BRIEF_DETAIL_MANIFEST,
  SWARM_BRIEF_KIND,
  SWARM_BRIEF_MANIFEST,
  SWARM_FEED_KIND,
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_KIND,
  SWARM_THREAD_MANIFEST,
  createSwarmAgentDetailFactory,
  createSwarmAgentsFactory,
  createSwarmAgentsPetFactory,
  createSwarmBriefDetailFactory,
  createSwarmBriefFactory,
  createSwarmFeedFactory,
  createSwarmMentionsProvider,
  createSwarmThreadFactory,
  isBriefDecideItemId,
  mountSwarmAgentDetail,
  mountSwarmAgents,
  mountSwarmAgentsPet,
  mountSwarmBrief,
  mountSwarmBriefDetail,
  mountSwarmFeed,
  mountSwarmThread,
  renderMentionCandidate,
  resolveThreadLayout,
};
export type {
  SwarmAgentsMountOptions,
  SwarmAgentsPetMountOptions,
  SwarmBriefMountOptions,
  SwarmFeedMountOptions,
  SwarmMentionsProvider,
  SwarmMentionsProviderOptions,
  SwarmOmniboxConfig,
  SwarmThreadMountOptions,
  ThreadLayoutMode,
  ThreadOmniboxContext,
};
export * from './channel_mute.js';
export * from './outbox.js';
export * from './channels.js';
export type * from './channel_crud.js';
export * from './graph.js';
export type * from './provenance.js';
export {
  type MentionableMessage,
  collectUnreadReplyMentionIds,
  countUnreadThreadMentions,
  formatMentionCount,
  formatUnreadSummary,
  getUnreadMentions,
  isDirectSelfMention,
  syncChannelRowBadges,
  syncEntryMentionState,
  syncMountedUnreadMentions,
} from './mentions.js';
export * from './history.js';
export * from './feed_read.js';
export type * from './waiting.js';
export type * from './search_tags.js';
export type {
  AgentLifecycleAction,
  AgentLifecyclePayload,
  AgentLifecycleReason,
  AgentLifecycleState,
  LifecycleOverlay,
  LifecycleOverlayEntry,
} from './agent_lifecycle.js';
export type {
  AgentApiRecord,
  AgentCreateInput,
  AgentDeletePayload,
  AgentEditableFields,
  AgentMutationPayload,
  AgentTypeId,
  AgentUpdateInput,
  AgentsApiClient,
  AgentsApiResult,
  ModelCatalogSnapshot,
  ModelSelectBuild,
  RegisteredAgentType,
  RegisteredModelOption,
  RolePoolMutationPayload,
} from './agent_crud.js';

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

/** Adapts a `(swarm.feed, swarm.thread)` pair across split, drawer, and stack breakpoints without remounting. */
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
    const feedEl = feedSlot.querySelector<ImpFeed>('imp-feed');
    const prevScroll = feedEl?.saveScroll() ?? null;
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

      if (prevScroll) feedEl?.restoreScroll(prevScroll);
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
