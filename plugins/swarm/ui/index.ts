// plugins/swarm/ui — Single chronological Omni-Chat (`swarm.feed`, 0 channels), collapsible reply thread
// (`swarm.thread`), passive top-right 4-mood animated cat pet (`swarm.agents_pet`), live agents roster
// (`swarm.agents`), and `@mention` completion provider (`swarm.omnibox.mentions`) (WORKBENCH.md §§1.2, 2.3, 5.1-5.6).

import { type CommandSpec, mintClientOpId } from '@imp/core/dispatch.js';
import { createOmniboxVersionedCache } from '@imp/components/omnibox_helpers.js';
import { effect } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { WidgetManifest, WidgetRegistry, WidgetTrust } from '@imp/core/widgets.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import type { AgentsApiClient } from './agent_crud.js';
import {
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  type SwarmAgentsMountOptions,
  createSwarmAgentsFactory,
  mountSwarmAgents,
} from './agents.js';
import {
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  type SwarmAgentsPetMountOptions,
  createSwarmAgentsPetFactory,
  mountSwarmAgentsPet,
} from './agents_pet.js';
import { acquireActivityPreviewStore, recordLiveOptimisticSend } from './activity_preview.js';
import { type AnyUiState, acquireSwarmBus, enqueueSwarmMessage, queryNodes } from './bus.js';
import { type ChannelsApiClient, mergeChannelNodes } from './channel_crud.js';
import {
  type SwarmHistoryApiClient,
  lookupHydratedNode,
  lookupHydratedThreadChannel,
} from './history.js';
import {
  CHANNEL_QUERY_TAGS,
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_TAG,
  type PluginChannelDescriptor,
  USER_CHANNEL_TAG,
  type UserChannelDescriptor,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  parsePluginChannelNode,
  parseUserChannelNode,
  projectPluginChannels,
  projectUserChannels,
  resolveNodeChannel,
  resolveSendChannel,
} from './channels.js';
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
import { type ClassifyMoodOptions, formatHumanPrincipal, normalizePrincipal } from './graph.js';
import {
  type ResponsiveChatStage,
  type ResponsiveChatStageOptions,
  SWARM_THREAD_KIND,
  SWARM_THREAD_MANIFEST,
  type SwarmThreadMountOptions,
  type ThreadLayoutMode,
  type ThreadOmniboxContext,
  attachResponsiveChatStage,
  buildThreadOmniboxContext,
  createSwarmThreadFactory,
  mountSwarmThread,
  resolveThreadHeaderTitle,
  resolveThreadLayout,
} from './thread.js';

export const SWARM_WIDGET_MANIFESTS: readonly WidgetManifest[] = Object.freeze([
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_MANIFEST,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_AGENTS_MANIFEST,
]);

export interface RegisterSwarmWidgetsOptions extends ClassifyMoodOptions {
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

export interface SwarmOmniboxConfig {
  readonly enabled?: boolean;
  readonly nodeTags?: readonly string[];
  readonly excludeTags?: readonly string[];
  readonly excludeTagPrefixes?: readonly string[];
}

/** Domain-free plugin widget host interface passed by any v2 shell (`ui/core/widgets.ts`). */
export interface SwarmPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly document?: Document;
  readonly state?: AnyUiState;
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
  readonly omniboxConfig?: SwarmOmniboxConfig;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly registerCommand?: (spec: CommandSpec, signal: AbortSignal) => void;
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
  return /^(?:task-|goal-|post-|channel:)/.test(id) ? id.replace(/^channel:/, '#') : '';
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
  const nodesSig = queryNodes(state, undefined, opts.signal, includeTags);
  const pluginChSig = queryNodes(state, undefined, opts.signal, CHANNEL_QUERY_TAGS);
  let storeVer = 0;
  effect(() => {
    nodesSig.value;
    void pluginChSig.value;
    storeVer += 1;
  }, { signal: opts.signal });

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
      const name = (strOf(body, 'name') || node.id).replace(/^(?:agent|human):/, '');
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
          onSelect: () => { opts.navigate?.({ view: 'agents', agent: name }); },
        },
      };
    }
    if (tags.includes('task')) {
      const title = strOf(body, 'title') || strOf(body, 'summary') || humanNodeRef(node.id) || 'Task';
      const status = strOf(body, 'status') || tags.find((t) => t.startsWith('status:'))?.slice(7).trim() || 'todo';
      const rawOwner = strOf(body, 'owner');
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
      const rawOwner = strOf(body, 'owner');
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
            label: `#${parsed.label}`,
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
            label: `#${parsed.label}`,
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
          label: `#${ch}`,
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
          description: [author ? `@${author}` : '', displayCh ? `#${displayCh}` : '', humanNodeRef(node.id)].filter(Boolean).join(' \u00b7 ') || 'Conversation thread',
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
    const raw = [...nodesSig.peek().items].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
    const chItems = pluginChSig.peek().items;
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
    query: ({ signal }) => (signal.aborted || opts.signal.aborted ? [] : getCached()),
  };
}

/**
 * Standard domain-free v2 plugin UI entrypoint invoked by any `ui/core/widgets.ts` shell host
 * (zero cross-plugin imports; `todo/WORKBENCH.md` §§1.2, 2.2, 5).
 */
export function registerWidgets(registry: WidgetRegistry, host?: SwarmPluginWidgetHost): void {
  registerSwarmWidgets(registry, {
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    ...(host?.frameBridge ? { frameBridge: host.frameBridge } : {}),
    ...(host?.getEdges ? { getEdges: host.getEdges } : {}),
    ...(host?.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
  });
  host?.registerChromeWidget?.({
    id: 'agents',
    widgetId: SWARM_AGENTS_PET_KIND,
    slot: 'bottom-nav',
    order: 20,
    icon: 'cat',
    ariaLabel: 'Agents',
    viewId: 'agents',
  });
  if (host?.state && host.signal) {
    const state = host.state;
    const signal = host.signal;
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
    }
    if (host.registerCommand) {
      const doc = host.document ?? (typeof document !== 'undefined' ? document : null);
      const bus = doc ? acquireSwarmBus(doc, signal) : null;
      const previewStore = doc ? acquireActivityPreviewStore(doc, signal) : null;
      const sendChQuery = queryNodes(state, undefined, signal, CHANNEL_QUERY_TAGS);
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
          let targetChannel = resolveSendChannel({
            replyTo,
            explicitChannel: typeof args['channel'] === 'string' ? args['channel'] : null,
            activeChannel: bus.activeChannel.peek(),
            registered,
            userChannels,
            visible,
          });
          const readNode = (id: string): NodeRecord | null => {
            const raw = (typeof state.node === 'function' ? state.node(id).peek() : undefined)
              ?? lookupHydratedNode(bus, id);
            if (!raw || raw.deleted || !Array.isArray(raw.tags)) return null;
            return raw as NodeRecord;
          };
          if (replyTo && (registered.length > 0 || userChannels.length > 0)) {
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
            if (resolved) targetChannel = resolved;
            else if (readNode(replyTo)) targetChannel = MAIN_CHANNEL;
          }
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
            isLive: (state.sync?.peek().phase ?? 'live') === 'live' && !author.startsWith('agent:'),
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
          if (entry.status === 'failed' || entry.status === 'conflict') {
            previewStore?.clearOptimisticSend(msgId);
          }
          return { clientOpId: entry.clientOpId, status: entry.status };
        },
      };
      host.registerCommand(sendSpec, signal);
    }
  }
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
}

export {
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENTS_PET_MANIFEST,
  SWARM_FEED_KIND,
  SWARM_FEED_MANIFEST,
  SWARM_THREAD_KIND,
  SWARM_THREAD_MANIFEST,
  attachResponsiveChatStage,
  buildThreadOmniboxContext,
  createSwarmAgentsFactory,
  createSwarmAgentsPetFactory,
  createSwarmFeedFactory,
  createSwarmMentionsProvider,
  createSwarmThreadFactory,
  mountSwarmAgents,
  mountSwarmAgentsPet,
  mountSwarmFeed,
  mountSwarmThread,
  renderMentionCandidate,
  resolveThreadHeaderTitle,
  resolveThreadLayout,
};
export type {
  ResponsiveChatStage,
  ResponsiveChatStageOptions,
  SwarmAgentsMountOptions,
  SwarmAgentsPetMountOptions,
  SwarmFeedMountOptions,
  SwarmMentionsProvider,
  SwarmMentionsProviderOptions,
  SwarmThreadMountOptions,
  ThreadLayoutMode,
  ThreadOmniboxContext,
};
export * from './channels.js';
export * from './channel_crud.js';
export * from './graph.js';
export * from './history.js';
export {
  AGENT_ROLES,
  EMPTY_MODEL_CATALOG,
  RESERVED_AGENT_IDS,
  agentRecordToNode,
  buildModelSelectEntries,
  clampModelSelection,
  createHttpAgentsApi,
  dedupeModelOptions,
  extractCustomTags,
  isAgentActive,
  isAgentRole,
  isManagedAgentTag,
  parseCustomTags,
  readAgentEditableFields,
  validateAgentId,
} from './agent_crud.js';
export {
  agentHandleKey,
  createCatalogRefresher,
  isDeletedAgentEdge,
  mergeActorNodes,
  reconcileActorOverlay,
  tableRowsDigest,
} from './agent_sync.js';
export type {
  AgentApiRecord,
  AgentCreateInput,
  AgentDeletePayload,
  AgentEditableFields,
  AgentMutationPayload,
  AgentRole,
  AgentUpdateInput,
  AgentsApiClient,
  AgentsApiResult,
  ModelCatalogSnapshot,
  ModelSelectBuild,
  RegisteredModelOption,
  RolePoolMutationPayload,
} from './agent_crud.js';
