// plugins/swarm/ui — Single chronological Omni-Chat (`swarm.feed`, 0 channels), collapsible reply thread
// (`swarm.thread`), passive top-right 4-mood animated cat pet (`swarm.agents_pet`), live agents roster
// (`swarm.agents`), and `@mention` completion provider (`swarm.omnibox.mentions`) (WORKBENCH.md §§1.2, 2.3, 5.1-5.6).

import type { CommandSpec } from '@imp/core/dispatch.js';
import { createOmniboxVersionedCache } from '@imp/components/omnibox_helpers.js';
import { effect } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { WidgetManifest, WidgetRegistry, WidgetTrust } from '@imp/core/widgets.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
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
import { type AnyUiState, acquireSwarmBus, enqueueSwarmMessage, queryNodes } from './bus.js';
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
import type { ClassifyMoodOptions } from './graph.js';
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
  readonly now?: () => number;
  readonly tickMs?: number;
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

const DEFAULT_STORE_INCLUDE_TAGS = ['channel', 'message', 'task', 'agent'] as const;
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
  return /^(?:task-|post-|channel:)/.test(id) ? id.replace(/^channel:/, '#') : '';
}

/**
 * Creates the opt-in `swarm.omnibox.store` provider (`#`, `:`, `''`), incrementally indexing
 * curated Store node kinds (`channel`, root `message` threads, `task`, `agent`) and excluding
 * noisy/internal nodes declared in `[ui.omnibox]`.
 */
export function createSwarmOmniboxProvider(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
  },
): OmniboxProvider {
  const cfg = opts.omniboxConfig;
  if (cfg?.enabled !== true) {
    return { id: 'swarm.omnibox.store', triggers: ['#', ':'], query: () => [] };
  }
  const includeTags = cfg.nodeTags?.length ? cfg.nodeTags : DEFAULT_STORE_INCLUDE_TAGS;
  const includeSet = new Set(includeTags);
  const excludeTags = new Set(cfg.excludeTags?.length ? cfg.excludeTags : DEFAULT_STORE_EXCLUDE_TAGS);
  const excludePrefixes = cfg.excludeTagPrefixes?.length ? cfg.excludeTagPrefixes : DEFAULT_STORE_EXCLUDE_PREFIXES;
  const nodesSig = queryNodes(state, undefined, opts.signal, includeTags);
  let storeVer = 0;
  effect(() => {
    nodesSig.value;
    storeVer += 1;
  }, { signal: opts.signal });

  const projectNode = (node: NodeRecord): { readonly kind: string; readonly item: OmniboxItem } | null => {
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
          onSelect: () => { opts.navigate?.({ view: 'agents', focus: name }); },
        },
      };
    }
    if (tags.includes('task')) {
      const title = strOf(body, 'title') || strOf(body, 'summary') || humanNodeRef(node.id) || 'Task';
      const status = strOf(body, 'status') || 'todo';
      const owner = strOf(body, 'owner').replace(/^(?:agent|human):/, '');
      const tid = strOf(body, 'thread_id') || node.id;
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
          onSelect: () => { opts.navigate?.({ view: 'chat', thread: tid }); },
        },
      };
    }
    if (tags.includes('channel')) {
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
      const author = (strOf(body, 'from') || strOf(body, 'author') || node.owner || '').replace(/^(?:human|agent):/, '');
      const ch = strOf(body, 'channel');
      const tid = strOf(body, 'thread_id') || node.id;
      return {
        kind: 'message',
        item: {
          id: `swarm.store:${node.id}`,
          label: clipText(text, 64),
          description: [author ? `@${author}` : '', ch ? `#${ch}` : '', humanNodeRef(node.id)].filter(Boolean).join(' \u00b7 ') || 'Conversation thread',
          category: 'Threads',
          icon: 'message-circle',
          badge: 'thread',
          keywords: [author, ch, node.id, 'thread'],
          updatedMs,
          scoreBoost: 20,
          onSelect: () => { opts.navigate?.({ view: 'chat', thread: tid }); },
        },
      };
    }
    return null;
  };

  const getCached = createOmniboxVersionedCache<OmniboxItem>(() => {
    const raw = [...nodesSig.peek().items].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
    const items: OmniboxItem[] = [];
    const seen = new Set<string>();
    const perKind = new Map<string, number>();
    for (const n of raw) {
      if (items.length >= MAX_STORE_INDEX_ITEMS) break;
      const projected = projectNode(n);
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
    triggers: ['#', '>', ':', ''],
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
      const mentions = createSwarmMentionsProvider(state, { signal });
      host.registerOmniboxProvider(mentions, signal);
      const storeProv = createSwarmOmniboxProvider(state, {
        signal,
        ...(host.omniboxConfig ? { omniboxConfig: host.omniboxConfig } : {}),
        ...(host.navigate ? { navigate: host.navigate } : {}),
      });
      host.registerOmniboxProvider(storeProv, signal);
    }
    if (host.registerCommand) {
      const doc = host.document ?? (typeof document !== 'undefined' ? document : null);
      const bus = doc ? acquireSwarmBus(doc, signal) : null;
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
          const entry = await enqueueSwarmMessage(state, bus, {
            text,
            replyTo,
            createdAt,
            clientOpId: opId,
            ...(typeof args['id'] === 'string' ? { id: args['id'] } : {}),
            ...(typeof args['author'] === 'string' ? { author: args['author'] } : {}),
            ...(attachments.length ? { attachments } : {}),
            ...(Array.isArray(args['about']) ? { about: args['about'] as string[] } : {}),
            ...(Array.isArray(args['tags']) ? { tags: args['tags'] as string[] } : {}),
          });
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
  };
  const agentOpts: SwarmAgentsMountOptions = {
    ...(opts.staleAfterMs !== undefined ? { staleAfterMs: opts.staleAfterMs } : {}),
    ...(opts.offlineTtlMs !== undefined ? { offlineTtlMs: opts.offlineTtlMs } : {}),
    ...(opts.getEdges ? { getEdges: opts.getEdges } : {}),
    ...(opts.now ? { now: opts.now } : {}),
    ...(opts.tickMs !== undefined ? { tickMs: opts.tickMs } : {}),
  };
  const petOpts: SwarmAgentsPetMountOptions = {
    ...agentOpts,
    ...(opts.workingHoldMs !== undefined ? { workingHoldMs: opts.workingHoldMs } : {}),
  };
  registry.register(SWARM_FEED_MANIFEST, { ...common, factory: createSwarmFeedFactory(frameOpts) });
  registry.register(SWARM_THREAD_MANIFEST, { ...common, factory: createSwarmThreadFactory(frameOpts) });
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
export * from './graph.js';
