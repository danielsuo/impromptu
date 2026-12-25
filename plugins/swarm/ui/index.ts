// plugins/swarm/ui — Single chronological Omni-Chat (`swarm.feed`, 0 channels), collapsible reply thread
// (`swarm.thread`), passive top-right 4-mood animated cat pet (`swarm.agents_pet`), live agents roster
// (`swarm.agents`), and `@mention` completion provider (`swarm.omnibox.mentions`).

import type { ImpClient } from '@imp/core/host/client.js';
import { type CommandSpec, mintClientOpId } from '@imp/core/dispatch.js';
import { createOmniboxVersionedCache, parseOptionalSourceView } from '@imp/components/omnibox_helpers.js';
import { type ReadonlySignal, createScope, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord, OutboxActionExecutor } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest, WidgetRegistry, WidgetTrust } from '@imp/core/widgets.js';
import '@imp/components/drawer.js';
import type { ImpDrawer } from '@imp/components/drawer.js';
import type { ImpFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { type ImpNavStack, defineNavStack } from '@imp/components/nav_stack.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import type { AgentsApiClient } from './agent_crud.js';
import type { SwarmAgentsMountOptions } from './agents.js';
import type { SwarmAgentsPetMountOptions } from './agents_pet.js';
import { acquireActivityPreviewStore, recordLiveOptimisticSend } from './activity_preview.js';
import { type AnyUiState, acquireSwarmBus, collectGraphEdges, enqueueSwarmMessage, queryNodes } from './bus.js';
import type { QueryResult } from '@imp/core/mount.js';
import { attachSwarmLiveStream, bindBusLocalReady, lazyQueryNodes } from './bus.js';
import { bindEmbeddedReactionDelta } from './history_cache.js';
import type { ChannelsApiClient } from './channel_crud.js';
import { canProbeReadHead, notifyChannelMarkedRead, probeChannelReadHead } from './feed_read.js';
import {
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENT_DETAIL_KIND,
  SWARM_AGENT_DETAIL_MANIFEST,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_THREAD_KIND,
  type ThreadLayoutMode,
  resolveThreadLayout,
} from './mention_mask.js';
import { getUnreadMentions } from './mentions.js';
import { SWARM_THREAD_MANIFEST } from './message_body.js';
import { acquireThreadReadStore } from './message_status.js';
import {
  attachReadMarkerSync,
  bindReadStoreReset,
  bindSwarmOutboxState,
  canRecordOptimisticWake,
  createChannelsApiClient,
  isSwarmOutboxState,
  registerChannelOutboxExecutors,
} from './outbox.js';
import {
  FEED_LAST_READ_STORAGE_KEY,
  type SwarmHistoryApiClient,
  acquireChannelReadStore,
  acquireFeedUnreadOwners,
  clearBusUnreadCache,
  createHttpHistoryApi,
  lookupHydratedNode,
  lookupHydratedThreadChannel,
  pauseBusReadSeedGate,
  resolveReadSeedGate,
  setBusReadSeedGate,
} from './history.js';
import {
  CHANNEL_QUERY_TAGS,
  CHAT_MARK_READ_EVENT,
  CHAT_VIEW_UNREAD_EVENT,
  type ChannelActivitySnapshot,
  type ChatChannelItem,
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_TAG,
  type PluginChannelDescriptor,
  USER_CHANNEL_TAG,
  type UserChannelDescriptor,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  channelRecordToNode,
  createBusUnreadTracker,
  mergeChannelNodes,
  parsePluginChannelNode,
  parseUserChannelNode,
  projectPluginChannels,
  projectUserChannels,
  resolveNodeChannel,
  resolveRenamedChannelTarget,
  resolveSendChannel,
} from './channels.js';
import {
  type WaitingSubscribeStoreDelta,
  acquireChannelMuteStore,
  registerWaitingStoreDelta,
  sumUnmutedUnread,
} from './channel_mute.js';
import {
  SWARM_FEED_KIND,
  SWARM_FEED_MANIFEST,
  SWARM_SEND_ARGS_SCHEMA,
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
  formatHumanPrincipal,
  normalizePrincipal,
  projectStoreGraph,
  resolveWorkAssignee,
  stripAgentPrincipal,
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
const searchTagsMod = memoImport(() => import('./search_tags.js'));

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
const mountSwarmThread: WidgetFactory = createSwarmThreadFactory();
const mountSwarmAgents: WidgetFactory = createSwarmAgentsFactory();
const mountSwarmAgentsPet: WidgetFactory = createSwarmAgentsPetFactory();
const mountSwarmAgentDetail: WidgetFactory = createSwarmAgentDetailFactory();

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
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'swarm.omnibox.go', triggers: ['>'], query: () => [] };
  }
  const ready = searchTagsMod.get();
  if (ready) return ready.createSwarmGoProvider(state, opts);
  const scope = createScope({ signal: opts.signal });
  let inner: OmniboxProvider | null = null;
  return {
    id: 'swarm.omnibox.go',
    triggers: ['>'],
    query: (req) => {
      if (req.signal.aborted || opts.signal.aborted) return [];
      if (inner) return inner.query(req);
      return searchTagsMod.load().then((m) => {
        if (req.signal.aborted || opts.signal.aborted) return [];
        if (!inner) inner = scope.run(() => m.createSwarmGoProvider(state, opts));
        return inner.query(req);
      });
    },
  };
}

export const SWARM_WIDGET_MANIFESTS: readonly WidgetManifest[] = Object.freeze([
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_MANIFEST,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENT_DETAIL_MANIFEST,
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
  readonly loadCatalog?: boolean;
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly pendingWakeTtlMs?: number;
  readonly trust?: WidgetTrust;
  readonly replace?: boolean;
  readonly signal?: AbortSignal;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`ui/core/widgets.ts`). */
export interface SwarmPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly state?: AnyUiState;
  readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta;
  readonly client?: ImpClient;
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

export interface SwarmWorkbenchPageHook {
  readonly id: 'chat' | 'agents';
  readonly unread?: ReadonlySignal<{ readonly count: number; readonly mentions?: number }>;
  readonly isDetailOpen?: (params: Readonly<Record<string, string>>) => boolean;
  readonly onUnwindDetail?: (params: Readonly<Record<string, string>>) => Readonly<Record<string, string>> | null;
  readonly getContextPrefill?: (params: Readonly<Record<string, string>>) => string;
}

export interface SwarmWorkbenchHost {
  readonly document?: Document;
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
      readonly parseArgs?: (raw: string) => Readonly<Record<string, unknown>> | null;
    }[];
  }) => () => void;
}

const PREFILL_HANDLE_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
const docChannelReaders = new WeakMap<Document, () => readonly ChatChannelItem[]>();
const DEFAULT_COMPOSER_CHANNELS: readonly ChatChannelItem[] = buildVisibleChannels([]);

/** Computes the `@<agent> ` omnibox prefill for an `agents` detail route (empty on human profiles). */
export function resolveSwarmAgentsPrefill(params: Readonly<Record<string, string>>): string {
  if (params['human']) return '';
  const raw = (params['agent'] || params['focus'] || '').trim().replace(/^@+/, '');
  if (!raw || /^(?:human|role):/i.test(raw)) return '';
  const stripped = raw.replace(/^agent:/i, '').trim().replace(/^@+/, '');
  if (!stripped || stripped.includes(':') || /^(?:system|store)$/i.test(stripped)) return '';
  return PREFILL_HANDLE_RE.test(stripped) ? `@${stripped} ` : '';
}

const DEFAULT_STORE_INCLUDE_TAGS = ['channel', 'message', 'task', 'goal', 'agent'] as const;
const DEFAULT_STORE_EXCLUDE_TAGS = [
  'feedback', 'blob', 'blob_ref', 'artifact', 'artifact_version', 'hook', 'tape',
  'heartbeat', 'event', 'telemetry', 'metric', 'snapshot', 'telemetry_snapshot',
  'quota_snapshot', 'metric_snapshot', 'ephemeral', 'auto-audit', 'demo-audit', 'ui_state',
] as const;
const DEFAULT_STORE_EXCLUDE_PREFIXES = ['state:', 'artifact:', 'telemetry:', 'quota:', 'hook:'] as const;
const MAX_STORE_INDEX_ITEMS = 320;
const MAX_PER_KIND = 80;

function recOf(v: unknown): Record<string, unknown> | null {
  return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function strOf(r: Record<string, unknown> | null, key: string): string {
  const v = r?.[key];
  return typeof v === 'string' ? v.trim() : '';
}

function clipText(raw: string, max: number): string {
  const oneLine = raw.replace(/\s+/g, ' ').trim();
  return oneLine.length <= max ? oneLine : `${oneLine.slice(0, max - 1)}\u2026`;
}

function humanNodeRef(id: string): string {
  return /^(?:task-|goal-|post-|channel:)/.test(id) ? id.replace(/^channel:/, '> ') : '';
}

/**
 * Creates the opt-in `swarm.omnibox.store` provider (`?`), incrementally indexing
 * curated Store node kinds (`channel`, root `message` threads, `task`, `goal`, `agent`) and excluding
 * noisy/internal nodes declared in `[ui.omnibox]`.
 */
export function createSwarmOmniboxProvider(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
    readonly getViewerUserName?: () => string;
  },
): OmniboxProvider {
  const cfg = opts.omniboxConfig;
  if (cfg?.enabled !== true) {
    return { id: 'swarm.omnibox.store', triggers: ['?'], query: () => [] };
  }
  const includeTags = cfg.nodeTags?.length ? cfg.nodeTags : DEFAULT_STORE_INCLUDE_TAGS;
  const includeSet = new Set(includeTags);
  const excludeTags = new Set(cfg.excludeTags?.length ? cfg.excludeTags : DEFAULT_STORE_EXCLUDE_TAGS);
  const excludePrefixes = cfg.excludeTagPrefixes?.length ? cfg.excludeTagPrefixes : DEFAULT_STORE_EXCLUDE_PREFIXES;
  let storeVer = 0;
  const loader = createLazyOmniboxLoader<OmniboxItem>(
    state, includeTags, CHANNEL_QUERY_TAGS, MAX_STORE_INDEX_ITEMS, opts.signal, () => { storeVer += 1; },
  );

  const projectNode = (
    node: NodeRecord,
    registered: readonly PluginChannelDescriptor[],
    registeredById: ReadonlyMap<string, PluginChannelDescriptor>,
    userChannels: readonly UserChannelDescriptor[],
    userById: ReadonlyMap<string, UserChannelDescriptor>,
    routedAboutIds: ReadonlyMap<string, string>,
    hasVisibleExtraChannel: boolean,
  ): { readonly kind: string; readonly item: OmniboxItem } | null => {
    if (node.deleted) return null;
    const tags = Array.isArray(node.tags) ? node.tags : [];
    if (!tags.some((t) => includeSet.has(t))) return null;
    for (const t of tags) {
      if (excludeTags.has(t)) return null;
      for (const p of excludePrefixes) if (t.startsWith(p)) return null;
    }
    const body = recOf(node.body);
    const updatedMs = typeof node.updated_at === 'number' ? node.updated_at : 0;
    if (tags.includes('agent') && !tags.includes('human') && !node.id.startsWith('human:')) {
      const name = stripAgentPrincipal(node.id || strOf(body, 'name'));
      if (!name) return null;
      const spec = recOf(body?.['spec']);
      const roleTag = tags.find((t) => t.startsWith('role:'))?.slice(5) ?? '';
      const role = strOf(body, 'role') || strOf(spec, 'role') || roleTag;
      const status = strOf(body, 'status') || (tags.includes('stopped') ? 'offline' : 'online');
      return {
        kind: 'agent',
        item: {
          id: `swarm.store:${node.id}`,
          label: `@${name}`,
          description: [role, status].filter(Boolean).join(' \u00b7 ') || 'Agent',
          category: 'Agents',
          icon: 'bot',
          badge: status,
          keywords: [name, role, status, 'agent'],
          updatedMs,
          scoreBoost: status === 'online' || status === 'working' ? 40 : 15,
          onSelect: () => { opts.navigate?.({ view: 'agents', agent: name, human: '', focus: '' }); },
        },
      };
    }
    if (tags.includes('task')) {
      const title = strOf(body, 'title') || strOf(body, 'summary') || humanNodeRef(node.id) || 'Task';
      const status = strOf(body, 'status') || tags.find((t) => t.startsWith('status:'))?.slice(7).trim() || 'todo';
      const rawOwner = resolveWorkAssignee(body, status);
      const owner = rawOwner ? normalizePrincipal(rawOwner, opts.getViewerUserName?.()).id : '';
      const chId = resolveNodeChannel(tags, strOf(body, 'channel') || undefined, registered, userChannels)
        ?? routedAboutIds.get(node.id)
        ?? null;
      const pluginDesc = chId ? registeredById.get(chId) : undefined;
      const userDesc = !pluginDesc && chId ? userById.get(chId) : undefined;
      const detachedTid = pluginDesc?.visible ? strOf(body, `${pluginDesc.plugin}_thread_id`) : '';
      const tid = detachedTid || strOf(body, 'thread_id') || node.id;
      const navCh = pluginDesc?.visible ? pluginDesc.id : (userDesc?.id ?? '');
      const navTarget: Readonly<Record<string, unknown>> = navCh
        ? { view: 'chat', channel: navCh, thread: tid }
        : (hasVisibleExtraChannel ? { view: 'chat', channel: '', thread: tid } : { view: 'chat', thread: tid });
      return {
        kind: 'task',
        item: {
          id: `swarm.store:${node.id}`,
          label: clipText(title, 68),
          description: [humanNodeRef(node.id), status, owner ? `@${owner}` : ''].filter(Boolean).join(' \u00b7 '),
          category: 'Tasks',
          icon: 'check-circle',
          badge: status,
          keywords: [node.id, title, status, owner, 'task'],
          updatedMs,
          scoreBoost: status === 'in_progress' || status === 'in_review' ? 55 : 25,
          onSelect: () => { opts.navigate?.(navTarget); },
        },
      };
    }
    if (tags.includes('goal')) {
      const title = strOf(body, 'title') || strOf(body, 'summary') || humanNodeRef(node.id) || 'Goal';
      const status = strOf(body, 'status') || tags.find((t) => t.startsWith('status:'))?.slice(7).trim() || 'active';
      const rawOwner = resolveWorkAssignee(body, status);
      const owner = rawOwner ? normalizePrincipal(rawOwner, opts.getViewerUserName?.()).id : '';
      const chId = resolveNodeChannel(tags, strOf(body, 'channel') || undefined, registered, userChannels)
        ?? routedAboutIds.get(node.id)
        ?? null;
      const pluginDesc = chId ? registeredById.get(chId) : undefined;
      const userDesc = !pluginDesc && chId ? userById.get(chId) : undefined;
      const q = `about:${node.id}`;
      const navCh = pluginDesc?.visible ? pluginDesc.id : (userDesc?.id ?? '');
      const navTarget: Readonly<Record<string, unknown>> = navCh
        ? { view: 'chat', channel: navCh, q }
        : (hasVisibleExtraChannel ? { view: 'chat', channel: '', q } : { view: 'chat', q });
      return {
        kind: 'goal',
        item: {
          id: `swarm.store:${node.id}`,
          label: clipText(title, 68),
          description: [humanNodeRef(node.id), status, owner ? `@${owner}` : ''].filter(Boolean).join(' \u00b7 '),
          category: 'Goals',
          icon: 'folder',
          badge: status,
          keywords: [node.id, title, status, owner, 'goal'],
          updatedMs,
          scoreBoost: status === 'active' || status === 'waiting_on_human' ? 50 : 20,
          onSelect: () => { opts.navigate?.(navTarget); },
        },
      };
    }
    if (tags.includes('channel')) {
      const isPluginCh = tags.includes(PLUGIN_CHANNEL_TAG);
      if (isPluginCh) {
        const parsed = parsePluginChannelNode(node);
        if (!parsed || !parsed.visible) return null;
        return {
          kind: 'channel',
          item: {
            id: `swarm.store:${node.id}`,
            label: `> ${parsed.label}`,
            description: clipText(parsed.description || 'Plugin channel', 72),
            category: 'Channels',
            icon: 'inbox',
            badge: 'channel',
            keywords: [parsed.id, parsed.label, parsed.description, 'channel'],
            updatedMs,
            scoreBoost: 55,
            onSelect: () => { opts.navigate?.({ view: 'chat', channel: parsed.id, thread: '' }); },
          },
        };
      }
      if (tags.includes(USER_CHANNEL_TAG)) {
        const parsed = parseUserChannelNode(node);
        if (!parsed) return null;
        return {
          kind: 'channel',
          item: {
            id: `swarm.store:${node.id}`,
            label: `> ${parsed.label}`,
            description: clipText(parsed.description || 'Channel', 72),
            category: 'Channels',
            icon: 'inbox',
            badge: 'channel',
            keywords: [parsed.id, parsed.label, parsed.description, 'channel'],
            updatedMs,
            scoreBoost: 55,
            onSelect: () => { opts.navigate?.({ view: 'chat', channel: parsed.id, thread: '' }); },
          },
        };
      }
      const ch = strOf(body, 'name') || strOf(body, 'channel') || node.id.replace(/^channel:/, '');
      if (!ch) return null;
      const desc = strOf(body, 'description') || 'Channel filter';
      return {
        kind: 'channel',
        item: {
          id: `swarm.store:${node.id}`,
          label: `> ${ch}`,
          description: clipText(desc, 72),
          category: 'Channels',
          icon: 'inbox',
          badge: 'channel',
          keywords: [ch, desc, 'channel'],
          updatedMs,
          scoreBoost: 50,
          onSelect: () => { opts.navigate?.({ view: 'chat', q: `#${ch}` }); },
        },
      };
    }
    if (tags.includes('message')) {
      if (strOf(body, 'reply_to') || strOf(body, 'parent_id')) return null;
      const text = strOf(body, 'title') || strOf(body, 'body') || strOf(body, 'text') || strOf(body, 'content');
      if (!text) return null;
      const rawAuthor = strOf(body, 'from') || strOf(body, 'author') || node.owner || '';
      const author = rawAuthor ? normalizePrincipal(rawAuthor, opts.getViewerUserName?.()).id : '';
      const ch = strOf(body, 'channel');
      const aboutRef = (strOf(body, 'node_id') || strOf(body, 'task_id')).replace(/^node:/, '');
      const chId = resolveNodeChannel(tags, ch || undefined, registered, userChannels)
        ?? (aboutRef ? (routedAboutIds.get(aboutRef) ?? null) : null);
      const pluginDesc = chId ? registeredById.get(chId) : undefined;
      if (pluginDesc && !pluginDesc.visible) return null;
      const userDesc = !pluginDesc && chId ? userById.get(chId) : undefined;
      const displayCh = pluginDesc?.id ?? userDesc?.id ?? ch;
      const tid = strOf(body, 'thread_id') || node.id;
      const navCh = pluginDesc?.id ?? userDesc?.id ?? '';
      const navTarget: Readonly<Record<string, unknown>> = navCh
        ? { view: 'chat', channel: navCh, thread: tid }
        : (hasVisibleExtraChannel ? { view: 'chat', channel: '', thread: tid } : { view: 'chat', thread: tid });
      return {
        kind: 'message',
        item: {
          id: `swarm.store:${node.id}`,
          label: clipText(text, 64),
          description: [author ? `@${author}` : '', displayCh ? `> ${displayCh}` : '', humanNodeRef(node.id)].filter(Boolean).join(' \u00b7 ') || 'Conversation thread',
          category: 'Threads',
          icon: 'message-circle',
          badge: 'thread',
          keywords: [author, displayCh, node.id, 'thread'],
          updatedMs,
          scoreBoost: 20,
          onSelect: () => { opts.navigate?.(navTarget); },
        },
      };
    }
    return null;
  };

  const getCached = createOmniboxVersionedCache<OmniboxItem>(() => {
    const raw = [...loader.nodes.peek().items].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
    const chItems = loader.channels.peek().items;
    const registered = projectPluginChannels(chItems);
    const registeredById = new Map(registered.map((rc) => [rc.id, rc]));
    const userChannels = projectUserChannels(chItems);
    const userById = new Map(userChannels.map((uc) => [uc.id, uc]));
    const routedAboutIds = buildRoutedAboutIndex(raw, registered, userChannels);
    const hasVisibleExtraChannel = registered.some((rc) => rc.visible) || userChannels.length > 0;
    const items: OmniboxItem[] = [];
    const seen = new Set<string>();
    const perKind = new Map<string, number>();
    for (const n of raw) {
      if (items.length >= MAX_STORE_INDEX_ITEMS) break;
      const projected = projectNode(n, registered, registeredById, userChannels, userById, routedAboutIds, hasVisibleExtraChannel);
      if (!projected || seen.has(projected.item.id)) continue;
      const count = perKind.get(projected.kind) ?? 0;
      if (count >= MAX_PER_KIND) continue;
      perKind.set(projected.kind, count + 1);
      seen.add(projected.item.id);
      items.push(projected.item);
    }
    return items;
  }, () => storeVer);

  return {
    id: 'swarm.omnibox.store',
    triggers: ['?'],
    query: ({ signal }) => loader.run(signal, getCached),
  };
}

/**
 * Publishes the unified persisted Chat unread count while `swarm.feed` is unmounted (e.g. cold boot
 * on `Agents`, `Quota`, or `Settings`), yielding cleanly without flicker as soon as `swarm.feed` mounts.
 */
function attachBackgroundUnreadPublisher(opts: {
  readonly doc: Document;
  readonly state: AnyUiState;
  readonly signal: AbortSignal;
  readonly client?: ImpClient;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
}): void {
  const { doc, state, signal: hostSig, client, getEdges, getViewerUserName } = opts;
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
  let lastPublished = -1;
  let lastPublishedMentions = -1;
  let lastSnap: ChannelActivitySnapshot | null = null;
  let lastVis: readonly ChatChannelItem[] = [];
  let lastTruncated = false;
  let probeAc: AbortController | null = null;
  let activeTracker: ReturnType<typeof createBusUnreadTracker> | null = null;
  let activeLastRead: ReturnType<typeof state.local<number>> | null = null;

  const stop = (): void => {
    setBusReadSeedGate(bus, gateOwner, null);
    if (runAc) {
      runAc.abort();
      runAc = null;
    }
    activeTracker = null;
    activeLastRead = null;
    lastSnap = null;
    lastVis = [];
    lastTruncated = false;
    probeAc = null;
    lastPublished = -1;
    lastPublishedMentions = -1;
  };

  const mutes = acquireChannelMuteStore(bus);
  const publish = (counts: ReadonlyMap<string, number>): void => {
    if (hostSig.aborted || owners.peek() > 0) return;
    const muted = mutes.muted.peek();
    const total = sumUnmutedUnread(counts, muted);
    const mentions = sumUnmutedUnread(getUnreadMentions(counts), muted);
    if (total === lastPublished && mentions === lastPublishedMentions) return;
    lastPublished = total;
    lastPublishedMentions = mentions;
    doc.dispatchEvent(new CustomEvent(CHAT_VIEW_UNREAD_EVENT, {
      detail: { view: 'chat', count: total, mentions, signal: hostSig },
    }));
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

    const recompute = (): void => {
      if (sig.aborted || owners.peek() > 0 || !lastSnap) return;
      publish(tracker.update(lastSnap, lastVis, '', false));
    };
    tracker.subscribe?.(recompute, sig);
    mutes.subscribe(recompute, sig);
    let prevUsers: Map<string, UserChannelDescriptor> | undefined;

    effect(() => {
      const mq = msgQ.value;
      const cq = chQ.value;
      const tq = taskQ.value;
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
      const registered = projectPluginChannels(chNodes);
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
        workNodes: tq.items,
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
 * Standard domain-free v2 plugin UI entrypoint invoked by any `ui/core/widgets.ts` shell host
 * (zero cross-plugin imports; `specs/workbench.md` §§1.2, 2.2, 5).
 */
export function registerWidgets(registry: WidgetRegistry, host?: SwarmPluginWidgetHost): void {
  const bgDoc = host?.document ?? (typeof document !== 'undefined' ? document : null);
  if (host?.state && host.signal && host.subscribeStoreDelta && bgDoc) {
    const wBus = acquireSwarmBus(bgDoc, host.signal);
    registerWaitingStoreDelta(wBus, host.subscribeStoreDelta, host.signal);
    attachSwarmLiveStream(wBus, host.subscribeStoreDelta, host.signal, host.client);
    bindEmbeddedReactionDelta(wBus, host.subscribeStoreDelta, host.signal);
  }
  registerSwarmWidgets(registry, {
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    ...(host?.client ? { client: host.client } : {}),
    ...(host?.frameBridge ? { frameBridge: host.frameBridge } : {}),
    ...(host?.getEdges ? { getEdges: host.getEdges } : {}),
    ...(host?.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
  });
  if (host?.state && host.signal) {
    const state = host.state;
    const signal = host.signal;
    if (isSwarmOutboxState(state)) {
      const obBus = bgDoc ? acquireSwarmBus(bgDoc, signal) : null;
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
    }
    if (bgDoc) {
      const rBus = acquireSwarmBus(bgDoc, signal);
      bindBusLocalReady(rBus, state, signal);
      bindReadStoreReset({
        bus: rBus,
        ...(isSwarmOutboxState(state) ? { state } : {}),
        channelRead: acquireChannelReadStore(rBus),
        threadRead: acquireThreadReadStore(rBus),
        ...(state.sync ? { sync: state.sync } : {}),
        ...(host.getViewerUserName ? { getViewer: host.getViewerUserName } : {}),
        onReset: () => { pauseBusReadSeedGate(rBus); clearBusUnreadCache(rBus); },
        signal,
      });
      attachBackgroundUnreadPublisher({
        doc: bgDoc,
        state,
        signal,
        ...(host.client ? { client: host.client } : {}),
        ...(host.getEdges ? { getEdges: host.getEdges } : {}),
        ...(host.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
      });
    }
    if (host.registerOmniboxProvider && host.omniboxConfig?.enabled === true) {
      const mentions = createSwarmMentionsProvider(state, {
        signal,
        ...(host.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
      });
      host.registerOmniboxProvider(mentions, signal);
      const storeProv = createSwarmOmniboxProvider(state, {
        signal,
        ...(host.omniboxConfig ? { omniboxConfig: host.omniboxConfig } : {}),
        ...(host.navigate ? { navigate: host.navigate } : {}),
        ...(host.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
      });
      host.registerOmniboxProvider(storeProv, signal);
      host.registerOmniboxProvider(createSwarmGoProvider(state, {
        signal,
        document: bgDoc,
        ...(host.view ? { view: host.view } : {}),
        omniboxConfig: host.omniboxConfig,
        ...(host.navigate ? { navigate: host.navigate } : {}),
      }), signal);
    }
    if (host.registerCommand) {
      const doc = host.document ?? (typeof document !== 'undefined' ? document : null);
      const bus = doc ? acquireSwarmBus(doc, signal) : null;
      const previewStore = doc ? acquireActivityPreviewStore(doc, signal) : null;
      const sendChQuery = queryNodes(state, undefined, signal, CHANNEL_QUERY_TAGS);
      const readVisibleChannels = (): readonly ChatChannelItem[] => {
        const chItems = bus ? mergeChannelNodes(sendChQuery.peek().items, bus.channelOverlay.peek()) : sendChQuery.peek().items;
        return buildVisibleChannels(projectPluginChannels(chItems), projectUserChannels(chItems));
      };
      if (doc) {
        docChannelReaders.set(doc, readVisibleChannels);
        signal.addEventListener('abort', () => {
          if (docChannelReaders.get(doc) === readVisibleChannels) docChannelReaders.delete(doc);
        }, { once: true });
      }
      const sendActorsQuery = queryNodes(state, undefined, signal, ['actor', 'agent']);
      const sendSpec: CommandSpec = {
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
          const sourceView = parseOptionalSourceView(args['sourceView']);
          if (!bus) throw new Error('Swarm message bus unavailable');
          const replyTo = typeof args['replyTo'] === 'string' && args['replyTo'].trim() ? args['replyTo'].trim() : null;
          const createdAt = typeof args['createdAt'] === 'number' && Number.isFinite(args['createdAt']) ? args['createdAt'] : Date.now();
          const opId = typeof args['clientOpId'] === 'string' && args['clientOpId'].trim() ? args['clientOpId'].trim() : cmdCtx.clientOpId;
          const author = formatHumanPrincipal(
            typeof args['author'] === 'string' ? args['author'] : undefined,
            host.getViewerUserName?.(),
          );
          const chItems = mergeChannelNodes(sendChQuery.peek().items, bus.channelOverlay.peek());
          const registered = projectPluginChannels(chItems);
          const userChannels = projectUserChannels(chItems);
          const visible = buildVisibleChannels(registered, userChannels);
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
            explicitChannel: typeof args['channel'] === 'string' ? args['channel'] : null,
            activeChannel: effectiveActiveChannel,
            registered,
            userChannels,
            visible,
          });
          const clientOpId = opId?.trim() || mintClientOpId(createdAt);
          const msgId = typeof args['id'] === 'string' && args['id'].trim() ? args['id'].trim() : `msg-${clientOpId}`;
          let rootId = msgId;
          if (replyTo) {
            rootId = replyTo;
            const seen = new Set<string>([replyTo]);
            for (let hops = 0; hops < 8; hops++) {
              const curNode = readNode(rootId);
              if (!curNode) break;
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
          recordLiveOptimisticSend(previewStore, {
            isLive: canRecordOptimisticWake(state, author, { clientOpId, replyTo, channel: targetChannel, attachments }),
            actors: sendActorsQuery.peek().items,
            messageId: msgId,
            text,
            replyTo,
            rootId,
            sentAtMs: Date.now(),
          });
          let entry: Awaited<ReturnType<typeof enqueueSwarmMessage>>;
          try {
            entry = await enqueueSwarmMessage(state, bus, {
              text,
              replyTo,
              ...(targetChannel !== MAIN_CHANNEL ? { channel: targetChannel } : {}),
              ...(sourceView ? { sourceView } : {}),
              createdAt,
              clientOpId,
              author,
              id: msgId,
              ...(attachments.length ? { attachments } : {}),
              ...(Array.isArray(args['about']) ? { about: args['about'] as string[] } : {}),
              ...(Array.isArray(args['tags']) ? { tags: args['tags'] as string[] } : {}),
            });
          } catch (err) {
            previewStore?.clearOptimisticSend(msgId);
            throw err;
          }
          if (entry.status !== 'acked') {
            previewStore?.clearOptimisticSend(msgId);
          }
          return { clientOpId: entry.clientOpId, status: entry.status };
        },
      };
      host.registerCommand(sendSpec, signal);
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
  const unreadSig = signal<{ readonly count: number; readonly mentions?: number }>({ count: 0, mentions: 0 });

  const onUnread = (ev: Event): void => {
    const d = (ev as CustomEvent<Record<string, unknown> | null>).detail;
    if (!d || typeof d !== 'object' || d['view'] !== 'chat') return;
    const rawCount = d['count'];
    if (rawCount === null) {
      if (unreadSig.peek().count !== 0 || (unreadSig.peek().mentions ?? 0) !== 0) {
        unreadSig.value = { count: 0, mentions: 0 };
      }
      return;
    }
    if (typeof rawCount !== 'number' || !Number.isFinite(rawCount) || rawCount < 0) return;
    const count = Math.floor(rawCount);
    const rawMentions = d['mentions'];
    const mentions =
      typeof rawMentions === 'number' && Number.isFinite(rawMentions) && rawMentions >= 1
        ? Math.min(count, Math.floor(rawMentions))
        : 0;
    const cur = unreadSig.peek();
    if (cur.count !== count || (cur.mentions ?? 0) !== mentions) {
      unreadSig.value = { count, mentions };
    }
  };
  doc?.addEventListener(CHAT_VIEW_UNREAD_EVENT, onUnread, { signal: ac.signal });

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
      run: () => (wb.closeDetail ? wb.closeDetail('chat') : (wb.closeThread?.() ?? false)),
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
        unreadSig.value = { count: 0, mentions: 0 };
        doc?.dispatchEvent(new CustomEvent(CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }));
      },
    },
  ];

  const unregister = wb.registerPlugin({
    plugin: 'swarm',
    composer: {
      commandId: 'swarm.message.send',
      targetPageId: 'chat',
      detailParam: 'thread',
      scopeParam: 'channel',
      supportsAttachments: true,
      getChannels: () => (doc ? docChannelReaders.get(doc)?.() : undefined) ?? DEFAULT_COMPOSER_CHANNELS,
    },
    pageHooks: [
      { id: 'chat', unread: unreadSig },
      {
        id: 'agents',
        isDetailOpen: (p) => Boolean((p['human'] ?? '') || (p['agent'] ?? '') || (p['view'] === 'agents' && (p['focus'] ?? ''))),
        onUnwindDetail: (p) => (p['human'] ? { view: 'chat', agent: '', human: '', focus: '' } : null),
        getContextPrefill: resolveSwarmAgentsPrefill,
      },
    ],
    commands,
    slashAliases: [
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

/** Registers all 4 `plugins/swarm/ui` v0 widgets (`swarm.feed`, `swarm.thread`, `swarm.agents_pet`, `swarm.agents`). */
export function registerSwarmWidgets(registry: WidgetRegistry, opts: RegisterSwarmWidgetsOptions = {}): void {
  const trust: WidgetTrust = opts.trust ?? 'first-party';
  const common = {
    trust,
    ...(trust === 'first-party' ? { allowFirstParty: true } : {}),
    ...(opts.replace !== undefined ? { replace: opts.replace } : {}),
    ...(opts.signal ? { signal: opts.signal } : {}),
  };
  const frameOpts: SwarmFeedMountOptions = {
    ...(opts.client ? { client: opts.client } : {}),
    ...(opts.frameBridge ? { frameBridge: opts.frameBridge } : {}),
    ...(opts.getEdges ? { getEdges: opts.getEdges } : {}),
    ...(opts.onRestoreDraft ? { onRestoreDraft: opts.onRestoreDraft } : {}),
    ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
  };
  const agentOpts: SwarmAgentsMountOptions = {
    ...(opts.staleAfterMs !== undefined ? { staleAfterMs: opts.staleAfterMs } : {}),
    ...(opts.offlineTtlMs !== undefined ? { offlineTtlMs: opts.offlineTtlMs } : {}),
    ...(opts.getEdges ? { getEdges: opts.getEdges } : {}),
    ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
    ...(opts.client ? { client: opts.client } : {}),
    ...(opts.agentsApi ? { api: opts.agentsApi } : {}),
    ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
    ...(opts.loadCatalog !== undefined ? { loadCatalog: opts.loadCatalog } : {}),
    ...(opts.now ? { now: opts.now } : {}),
    ...(opts.tickMs !== undefined ? { tickMs: opts.tickMs } : {}),
  };
  const petOpts: SwarmAgentsPetMountOptions = {
    ...agentOpts,
    ...(opts.workingHoldMs !== undefined ? { workingHoldMs: opts.workingHoldMs } : {}),
  };
  const threadOpts: SwarmThreadMountOptions = {
    ...frameOpts,
    ...(opts.historyApi ? { historyApi: opts.historyApi } : {}),
    ...(opts.fetchFn ? { fetchFn: opts.fetchFn } : {}),
    ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
    ...(opts.now ? { now: opts.now } : {}),
    ...(opts.staleAfterMs !== undefined ? { staleAfterSecs: Math.floor(opts.staleAfterMs / 1000) } : {}),
    ...(opts.pendingWakeTtlMs !== undefined ? { pendingWakeTtlMs: opts.pendingWakeTtlMs } : {}),
  };
  const feedOpts: SwarmFeedMountOptions = {
    ...threadOpts,
    ...(opts.channelsApi ? { channelsApi: opts.channelsApi } : {}),
  };
  registry.register(SWARM_FEED_MANIFEST, { ...common, factory: createSwarmFeedFactory(feedOpts) });
  registry.register(SWARM_THREAD_MANIFEST, { ...common, factory: createSwarmThreadFactory(threadOpts) });
  registry.register(SWARM_AGENTS_PET_MANIFEST, { ...common, factory: createSwarmAgentsPetFactory(petOpts) });
  registry.register(SWARM_AGENTS_MANIFEST, { ...common, factory: createSwarmAgentsFactory(agentOpts) });
  registry.register(SWARM_AGENT_DETAIL_MANIFEST, { ...common, factory: createSwarmAgentDetailFactory() });
}

export {
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_AGENT_DETAIL_KIND,
  SWARM_AGENT_DETAIL_MANIFEST,
  SWARM_FEED_KIND,
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_KIND,
  SWARM_THREAD_MANIFEST,
  createSwarmAgentDetailFactory,
  createSwarmAgentsFactory,
  createSwarmAgentsPetFactory,
  createSwarmFeedFactory,
  createSwarmMentionsProvider,
  createSwarmThreadFactory,
  mountSwarmAgentDetail,
  mountSwarmAgents,
  mountSwarmAgentsPet,
  mountSwarmFeed,
  mountSwarmThread,
  renderMentionCandidate,
  resolveThreadLayout,
};
export type {
  SwarmAgentsMountOptions,
  SwarmAgentsPetMountOptions,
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

export function createLazyOmniboxLoader<T>(
  state: AnyUiState,
  includeTags: readonly string[],
  channelTags: readonly string[],
  limit: number,
  sig: AbortSignal,
  invalidate: () => void,
): {
  readonly nodes: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly channels: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly run: (reqSig: AbortSignal, compute: () => readonly T[]) => readonly T[] | Promise<readonly T[]>;
} {
  const nodesLazy = lazyQueryNodes(state, undefined, sig, includeTags, {
    limit,
    orderBy: { field: 'updated_at', dir: 'desc' },
  });
  const chLazy = lazyQueryNodes(state, undefined, sig, channelTags);
  let bound = false;
  const isDone = (q: QueryResult<NodeRecord>): boolean =>
    q.completeness === 'complete' || q.completeness === 'stale-offline';
  return {
    nodes: nodesLazy.query,
    channels: chLazy.query,
    run(reqSig, compute) {
      if (reqSig.aborted || sig.aborted) return [];
      const ns = nodesLazy.ensure();
      const cs = chLazy.ensure();
      if (!bound && !sig.aborted) {
        bound = true;
        effect(() => { void ns.value; void cs.value; invalidate(); }, { signal: sig });
      }
      if ((isDone(ns.peek()) && isDone(cs.peek())) || ns.peek().items.length > 0 || state.sync?.peek().phase === 'offline') {
        return compute();
      }
      return new Promise<readonly T[]>((resolve) => {
        const ac = new AbortController();
        let done = false;
        const finish = (empty: boolean): void => {
          if (done) return;
          done = true;
          clearTimeout(tm);
          ac.abort();
          resolve(empty || reqSig.aborted || sig.aborted ? [] : compute());
        };
        const tm = setTimeout(() => finish(false), 1500);
        reqSig.addEventListener('abort', () => finish(true), { once: true, signal: ac.signal });
        sig.addEventListener('abort', () => finish(true), { once: true, signal: ac.signal });
        effect(() => {
        if (isDone(ns.value) && isDone(cs.value)) finish(false);
        }, { signal: ac.signal });
      });
    },
  };
}
