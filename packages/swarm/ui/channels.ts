// Channel projection (builtin, user, plugin) & slide-over `<imp-drawer>` panel.
// Zero hardcoded plugin names, zero I/O, zero `split(':')` on `imp::<plugin>` IDs.

import {type ImpBadge, defineBadge} from '@imp/components/badge.js';
import {type ImpButton, defineButton} from '@imp/components/button.js';
import '@imp/components/drawer.js';
import type {DrawerCloseReason, ImpDrawer} from '@imp/components/drawer.js';
import {type ImpIcon, defineIcon} from '@imp/components/icon.js';
import {hasPageSearchHost, isPlainEscape} from '@imp/components/omnibox_search.js';
import {type ImpRow, defineRow} from '@imp/components/row.js';
import {attachKeyboardScrollAnchor} from '@imp/components/scroll_helpers.js';
import {type ImpStack, defineStack} from '@imp/components/stack.js';
import {attachRovingFocus, getTopFocusLayer, hasOpenOverlay, isElementVisible} from '@imp/core/focus.js';
import {attachDrag, projectSnap} from '@imp/core/gesture.js';
import {getMotionScale} from '@imp/core/motion.js';
import {type ImpClient, getDefaultImpClient} from '@imp/core/host/client.js';
import type {JsonObject, QueryResult} from '@imp/core/mount.js';
import {type BoundaryOwner, type ReadonlySignal, type Signal, batch, computed, createScope, effect, untrack} from '@imp/core/reactive.js';
import type {JsonValue, NodeRecord} from '@imp/core/state.js';
import type {WidgetContext} from '@imp/core/widgets.js';

import {type SwarmSharedBus, focusOmniboxInput, navigateSwarm, queryNodes, readRouteParam} from './bus.js';
import type {ChannelApiRecord, ChannelCrudController, ChannelsApiClient} from './channel_crud.js';

import {
  type ChannelMuteStore,
  acquireChannelMuteStore,
  formatUnreadCount,
  isolateChannelMenuTrigger,
  emitBusIdleWarmHint,
  getSharedPrefetch,
  normalizeChannelParam,
  sumUnmutedUnread,
  swarmFetch,
} from './channel_mute.js';
export {formatUnreadCount, normalizeChannelParam};
import type {GraphMessage, ReplySummary} from './graph.js';
import {
  type UnreadActivityMessage,
  type UnreadMessageClass,
  type UnreadTrackerLike,
  createChannelUnreadTrackerCore,
  createPersistedUnreadTracker,
  getBusChannelMentions,
  getBusChannelUnread,
  setBusChannelUnread,
} from './history.js';
import {notifyChannelMarkedRead, watchBusThreadRead} from './feed_read.js';
import {
  type ChannelUnreadToggle,
  type ChannelViewActionMeta,
  type ChatBreadcrumbSegment,
  buildChannelUnreadAction,
  buildChannelViewActionMeta,
  buildChatBreadcrumbSegments,
  channelBadgeActionSig,
  dispatchChatCrumb,
  getBusChannelUnreadAction,
  getBusChannelWaiting,
  getRawUnreadCount,
  getUnreadMentions,
  getWaitingCounts,
  guardChannelUnreadToggle,
  setBusChannelUnreadToggle,
  syncChannelRowBadges,
} from './mentions.js';
import {
  createChannelsApiClient,
  getChannelPendingLabel,
  getSwarmOutboxState,
  isSwarmSyncOffline,
  isUnsentQueuedChannel,
  wrapChannelsApiWithOutbox,
} from './outbox.js';
import type {ThreadReadStore} from './message_status.js';
export {type ChannelViewActionMeta, type ChatBreadcrumbSegment, buildChannelViewActionMeta, buildChatBreadcrumbSegments};

export const MAIN_CHANNEL = 'main' as const;
export const PLUGIN_CHANNEL_TAG = 'plugin_channel' as const;
export const USER_CHANNEL_TAG = 'user_channel' as const;
export const CHANNEL_QUERY_TAGS: readonly string[] = Object.freeze([PLUGIN_CHANNEL_TAG, USER_CHANNEL_TAG]);
export const PLUGIN_CHANNEL_PREFIX = 'imp::' as const;
export const CHANNEL_TAG_PREFIX = 'channel:' as const;
export const CHAT_VIEW_ACTION_EVENT = 'imp-workbench-view-action' as const;
export const CHAT_VIEW_UNREAD_EVENT = 'imp-workbench-view-unread' as const;
export const CHAT_MARK_READ_EVENT = 'imp-workbench-mark-read' as const;

const PLUGIN_SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,58}$/;
const USER_CHANNEL_RE = /^[a-z0-9](?:[a-z0-9_-]*[a-z0-9])?$/;
const MAX_CHANNEL_LEN = 64;

export interface PluginChannelDescriptor {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly plugin: string;
  readonly enabled: boolean;
  readonly showInChat: boolean;
  readonly visible: boolean;
  readonly routeAboutTags: readonly string[];
  readonly order: number;
}

export interface UserChannelDescriptor {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly version: number;
  readonly createdAt: number;
  readonly updatedAt: number;
  readonly createdBy?: string;
  readonly renamedFrom?: string;
  readonly renamedAt?: number;
}

export interface ChatChannelItem {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly source: 'builtin' | 'user' | 'plugin';
  readonly plugin?: string;
  readonly order: number;
  readonly version?: number;
  readonly updatedAt?: number;
  readonly renamedFrom?: string;
  readonly renamedAt?: number;
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly rawChannelId?: string;
  readonly cached?: boolean;
}

const MAIN_CHANNEL_ITEM: ChatChannelItem = Object.freeze({
  id: MAIN_CHANNEL,
  label: MAIN_CHANNEL,
  description: 'Direct and team conversations.',
  source: 'builtin',
  order: 0,
});

const MAIN_ONLY_LIST: readonly ChatChannelItem[] = Object.freeze([MAIN_CHANNEL_ITEM]);

/** Validates reserved plugin-namespaced channel IDs (`imp::<plugin>`). */
export function isValidPluginChannelId(id: string): boolean {
  if (!id || id.length > MAX_CHANNEL_LEN || !id.startsWith(PLUGIN_CHANNEL_PREFIX)) return false;
  return PLUGIN_SLUG_RE.test(id.slice(PLUGIN_CHANNEL_PREFIX.length));
}

const trimStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const finNum = (v: unknown, fb: number): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
const isObj = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));

function projectBy<T extends { readonly id: string }>(
  nodes: readonly NodeRecord[],
  parse: (n: NodeRecord) => T | null,
  cmp: (a: T, b: T) => number,
): readonly T[] {
  if (!nodes.length) return [];
  const byId = new Map<string, T>();
  for (const n of nodes) {
    const p = parse(n);
    if (p) byId.set(p.id, p);
  }
  return byId.size ? Object.freeze([...byId.values()].sort(cmp)) : [];
}

/** Validates canonical user-created channel IDs. */
export function isValidUserChannelId(id: string): boolean {
  return Boolean(id) && id.length <= MAX_CHANNEL_LEN && id !== MAIN_CHANNEL
    && !id.startsWith(PLUGIN_CHANNEL_PREFIX) && USER_CHANNEL_RE.test(id);
}

/** Parses a `channel:<name>` user channel node. */
export function parseUserChannelNode(node: NodeRecord): UserChannelDescriptor | null {
  if (
    node.deleted || !node.tags.includes('channel') || !node.tags.includes(USER_CHANNEL_TAG)
    || node.tags.includes(PLUGIN_CHANNEL_TAG) || !node.id.startsWith(CHANNEL_TAG_PREFIX)
  ) return null;
  const id = node.id.slice(CHANNEL_TAG_PREFIX.length);
  const b = node.body;
  if (!isValidUserChannelId(id) || !isObj(b) || b['source'] !== 'user') return null;
  const nodeUpdated = finNum(node.updated_at, 0);
  const createdBy = trimStr(b['created_by']);
  const rawFrom = trimStr(b['renamed_from']);
  const renamedAt = typeof b['renamed_at'] === 'number' && Number.isFinite(b['renamed_at']) ? b['renamed_at'] : undefined;
  return Object.freeze({
    id,
    label: trimStr(b['label']) || trimStr(b['name']) || id,
    description: trimStr(b['description']),
    version: finNum(node.version, 1),
    createdAt: finNum(b['created_at'], nodeUpdated),
    updatedAt: Math.max(nodeUpdated, finNum(b['updated_at'], nodeUpdated)),
    ...(createdBy ? { createdBy } : {}),
    ...(isValidUserChannelId(rawFrom) ? { renamedFrom: rawFrom } : {}),
    ...(renamedAt !== undefined ? { renamedAt } : {}),
  });
}

/** Projects valid user channels sorted by ID. */
export function projectUserChannels(nodes: readonly NodeRecord[]): readonly UserChannelDescriptor[] {
  return projectBy(nodes, parseUserChannelNode, (a, b) => (a.id < b.id ? -1 : (a.id > b.id ? 1 : 0)));
}

/** Parses a `channel:imp::<plugin>` node (fail-closed on non-boolean flags and host-disabled plugins). */
export function parsePluginChannelNode(
  node: NodeRecord,
  disabledPlugins?: ReadonlySet<string>,
): PluginChannelDescriptor | null {
  const b = node.body;
  if (node.deleted || !node.tags.includes(PLUGIN_CHANNEL_TAG) || !isObj(b)) return null;
  const id = normalizeChannelParam(trimStr(b['name']) || node.id);
  if (!isValidPluginChannelId(id)) return null;
  const plugin = trimStr(b['plugin']).toLowerCase();
  if (!plugin || plugin !== id.slice(PLUGIN_CHANNEL_PREFIX.length)) return null;
  if (b['source'] !== undefined && b['source'] !== 'plugin') return null;
  const enabled = b['enabled'] === true && !disabledPlugins?.has(plugin);
  const showInChat = b['show_in_chat'] === undefined ? true : b['show_in_chat'] === true;
  const visible = (b['visible'] === undefined || b['visible'] === true) && enabled && showInChat;
  const routeAboutTags: string[] = [];
  if (Array.isArray(b['route_about_tags'])) {
    for (const item of b['route_about_tags']) {
      const clean = trimStr(item).toLowerCase();
      if (clean && !routeAboutTags.includes(clean)) routeAboutTags.push(clean);
    }
  }
  return Object.freeze({
    id,
    label: trimStr(b['label']) || id,
    description: trimStr(b['description']),
    plugin,
    enabled,
    showInChat,
    visible,
    routeAboutTags: Object.freeze(routeAboutTags),
    order: finNum(b['order'], 100),
  });
}

/** Projects registered plugin channels (including hidden ones). */
export function projectPluginChannels(
  nodes: readonly NodeRecord[],
  disabledPlugins?: ReadonlySet<string>,
): readonly PluginChannelDescriptor[] {
  return projectBy(
    nodes,
    (n) => parsePluginChannelNode(n, disabledPlugins),
    (a, b) => (a.order - b.order) || a.id.localeCompare(b.id),
  );
}

/** Returns `['main', ...user channels, ...visible plugin channels]`; legacy/unregistered names never create channels. */
export function buildVisibleChannels(
  registered: readonly PluginChannelDescriptor[],
  userChannels: readonly UserChannelDescriptor[] = [],
): readonly ChatChannelItem[] {
  const extras: ChatChannelItem[] = [];
  for (const uc of userChannels) {
    extras.push(Object.freeze({
      id: uc.id,
      label: uc.label,
      description: uc.description,
      source: 'user',
      order: 50,
      version: uc.version,
      updatedAt: uc.updatedAt,
      ...(uc.renamedFrom ? { renamedFrom: uc.renamedFrom } : {}),
      ...(uc.renamedAt !== undefined ? { renamedAt: uc.renamedAt } : {}),
    }));
  }
  for (const rc of registered) {
    if (!rc.visible) continue;
    extras.push(Object.freeze({
      id: rc.id,
      label: rc.label,
      description: rc.description,
      source: 'plugin',
      plugin: rc.plugin,
      order: rc.order,
    }));
  }
  if (extras.length === 0) return MAIN_ONLY_LIST;
  return Object.freeze([MAIN_CHANNEL_ITEM, ...extras]);
}

/** Resolves a requested channel param against currently visible channels, folding everything else to `main`. */
export function resolveActiveChannel(
  requested: string | null | undefined,
  visible: readonly ChatChannelItem[],
): string {
  const norm = normalizeChannelParam(requested);
  if (!norm || norm === MAIN_CHANNEL) return MAIN_CHANNEL;
  return visible.some((c) => c.id === norm) ? norm : MAIN_CHANNEL;
}

/** Maps non-deleted subject node IDs matching `routeAboutTags` to their owning plugin channel. */
export function buildRoutedAboutIndex(
  nodes: readonly NodeRecord[],
  registered: readonly PluginChannelDescriptor[],
  userChannels: readonly UserChannelDescriptor[] = [],
): ReadonlyMap<string, string> {
  const out = new Map<string, string>();
  const hasRoutes = registered.some((rc) => rc.routeAboutTags.length > 0);
  if (nodes.length === 0 || (!hasRoutes && userChannels.length === 0)) return out;
  for (const node of nodes) {
    if (node.deleted) continue;
    const matchesAnyRoute = hasRoutes && registered.some((rc) => rc.routeAboutTags.some((tag) => node.tags.includes(tag)));
    if (!matchesAnyRoute && userChannels.length === 0) continue;
    const body = isObj(node.body) ? node.body : null;
    const bodyCh = typeof body?.['channel'] === 'string' ? body['channel'] : undefined;
    const explicit = resolveNodeChannel(node.tags, bodyCh, matchesAnyRoute ? registered : [], userChannels);
    if (explicit) {
      out.set(node.id, explicit);
      continue;
    }
    if (!matchesAnyRoute) continue;
    for (const rc of registered) {
      if (rc.enabled && rc.routeAboutTags.some((tag) => node.tags.includes(tag))) {
        out.set(node.id, rc.id);
        break;
      }
    }
  }
  return out;
}

function matchChannelId(
  tags: readonly string[],
  bodyChannel: string | undefined,
  list: readonly { readonly id: string }[],
): string | null {
  if (!list.length) return null;
  for (const raw of tags) {
    if (!raw.startsWith(CHANNEL_TAG_PREFIX)) continue;
    const name = normalizeChannelParam(raw);
    if (list.some((c) => c.id === name)) return name;
  }
  if (bodyChannel) {
    const name = normalizeChannelParam(bodyChannel);
    if (list.some((c) => c.id === name)) return name;
  }
  return null;
}

/** Resolves an explicit registered plugin channel (including hidden ones). */
export function resolveNodePluginChannel(
  tags: readonly string[],
  bodyChannel: string | undefined,
  registered: readonly PluginChannelDescriptor[],
): string | null {
  return matchChannelId(tags, bodyChannel, registered);
}

/** Resolves an explicit plugin (preferred) or user channel from tags or `body.channel`. */
export function resolveNodeChannel(
  tags: readonly string[],
  bodyChannel: string | undefined,
  registered: readonly PluginChannelDescriptor[],
  userChannels: readonly UserChannelDescriptor[] = [],
): string | null {
  return matchChannelId(tags, bodyChannel, registered) ?? matchChannelId(tags, bodyChannel, userChannels);
}

/** Resolves a projected message's owning channel (`imp::<plugin>`, user channel, or `main`). */
export function resolveMessageChannel(
  msg: Pick<GraphMessage, 'tags' | 'channel' | 'about'>,
  registered: readonly PluginChannelDescriptor[],
  routedAboutIds?: ReadonlyMap<string, string>,
  userChannels: readonly UserChannelDescriptor[] = [],
): string {
  if (registered.length === 0 && userChannels.length === 0) return MAIN_CHANNEL;
  const direct = resolveNodeChannel(msg.tags, msg.channel, registered, userChannels);
  if (direct) return direct;
  if (routedAboutIds && routedAboutIds.size > 0) {
    for (const ref of msg.about) {
      const hit = routedAboutIds.get(ref);
      if (hit) return hit;
    }
  }
  return MAIN_CHANNEL;
}

/** Filters root messages to `activeChannel` (zero-copy fast path when no extra channel is registered). */
export function filterMessagesForChannel(
  messages: readonly GraphMessage[],
  activeChannel: string,
  registered: readonly PluginChannelDescriptor[],
  routedAboutIds?: ReadonlyMap<string, string>,
  userChannels: readonly UserChannelDescriptor[] = [],
): readonly GraphMessage[] {
  if (registered.length === 0 && userChannels.length === 0) return messages;
  return messages.filter((m) => resolveMessageChannel(m, registered, routedAboutIds, userChannels) === activeChannel);
}

/** Keeps plugin-channel replies out of `main` root threads when a plugin channel is registered. */
export function filterRepliesForRoot(
  rootChannel: string,
  replies: readonly GraphMessage[],
  registered: readonly PluginChannelDescriptor[],
): readonly GraphMessage[] {
  if (rootChannel !== MAIN_CHANNEL || registered.length === 0 || replies.length === 0) return replies;
  return replies.filter((r) => resolveNodePluginChannel(r.tags, r.channel, registered) === null);
}

const threadCrumbOpen = new WeakSet<object>();

/** Emits deduplicated Chat thread breadcrumbs, restoring the channel leaf (and its unread toggle) on close. */
export function createThreadCrumbEmitter(host: HTMLElement, bus: object, getVisible: () => readonly ChatChannelItem[]) {
  let lastSig = '';
  return (keys: readonly string[], channel: string, visibleCount: number, label: string, mentions = 0): void => {
    if (!label && !lastSig) return;
    const chLabel = getVisible().find((c) => c.id === channel)?.label ?? channel;
    const sig = label ? `${keys.join('\0')}\x01${channel}\x01${chLabel}\x01${visibleCount > 1 ? 1 : 0}\x01${label}\x01${mentions}` : '';
    if (sig === lastSig) return;
    lastSig = sig;
    if (label) threadCrumbOpen.add(bus);
    else threadCrumbOpen.delete(bus);
    const u = label ? 0 : getBusChannelUnread(bus, channel);
    const m = label ? 0 : getBusChannelMentions(bus, channel);
    const w = label ? 0 : getBusChannelWaiting(bus, channel);
    dispatchChatCrumb(
      host,
      label ? keys : [`channel:${channel}`],
      buildChatBreadcrumbSegments(
        channel,
        visibleCount,
        label ? { label, ...(mentions > 0 ? { mentionBadge: mentions } : {}) } : null,
        chLabel,
        u,
        m,
        label ? undefined : getBusChannelUnreadAction(bus, chLabel, u, m, w),
        w,
      ),
    );
  };
}

/** Resolves an explicit outbound channel against `main` and visible channels (`null` when unknown). */
export function resolveExplicitChannel(
  requested: string | null | undefined,
  visible: readonly ChatChannelItem[],
): string | null {
  const norm = normalizeChannelParam(requested);
  if (!norm) return null;
  if (norm === MAIN_CHANNEL) return MAIN_CHANNEL;
  if (norm === '__proto__' || norm === 'constructor' || norm === 'prototype') return null;
  return visible.some((c) => c.id === norm) ? norm : null;
}

/** Resolves the outbound channel for `swarm.message.send` (thread parent wins; unknown explicit channel throws). */
export function resolveSendChannel(opts: {
  readonly replyTo: string | null;
  readonly explicitChannel?: string | null;
  readonly activeChannel: string;
  readonly registered: readonly PluginChannelDescriptor[];
  readonly userChannels?: readonly UserChannelDescriptor[];
  readonly visible: readonly ChatChannelItem[];
  readonly lookupMessage?: (id: string) => Pick<GraphMessage, 'tags' | 'channel' | 'about' | 'rootId'> | undefined;
  readonly routedAboutIds?: ReadonlyMap<string, string>;
}): string {
  if (opts.replyTo && opts.lookupMessage) {
    const parent = opts.lookupMessage(opts.replyTo);
    const anchor = parent?.rootId ? (opts.lookupMessage(parent.rootId) ?? parent) : parent;
    if (anchor) {
      return resolveMessageChannel(anchor, opts.registered, opts.routedAboutIds, opts.userChannels);
    }
  }
  if (typeof opts.explicitChannel === 'string' && opts.explicitChannel.trim()) {
    const resolved = resolveExplicitChannel(opts.explicitChannel, opts.visible);
    if (!resolved) {
      throw new Error(`Unknown channel "${opts.explicitChannel.trim().slice(0, MAX_CHANNEL_LEN)}"`);
    }
    return resolved;
  }
  return resolveActiveChannel(opts.activeChannel, opts.visible);
}

export type ChannelActivityMessage = UnreadActivityMessage;

export interface ChannelActivitySnapshot {
  readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
  readonly headSeq: number;
  readonly complete: boolean;
  readonly watermark: number | null;
  readonly selfId: string;
  readonly registered: readonly PluginChannelDescriptor[];
  readonly userChannels?: readonly UserChannelDescriptor[];
  readonly routedAboutIds?: ReadonlyMap<string, string>;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly workNodes?: readonly NodeRecord[];
}

export type ChannelUnreadTracker = UnreadTrackerLike<ChannelActivitySnapshot, ChatChannelItem>;

const EMPTY_UNREAD: ReadonlyMap<string, number> = new Map();
// Caps drawer spring settle time below 300ms while honoring reduced motion.
const DRAWER_MOTION_SCALE_CAP = 0.8;
const SWIPE_DISMISS_PX = 48;
let channelPanelSeq = 0;

function classifyActivityChannel(
  msg: ChannelActivityMessage,
  snap: ChannelActivitySnapshot,
  fallbackRootChannel?: string,
): string {
  const direct = resolveNodeChannel(msg.tags, msg.channel, snap.registered, snap.userChannels);
  if (direct) return direct;
  if (msg.rootId && msg.rootId !== msg.id) {
    const root = snap.messagesById.get(msg.rootId);
    if (root) return resolveMessageChannel(root, snap.registered, snap.routedAboutIds, snap.userChannels);
    if (fallbackRootChannel) return fallbackRootChannel;
  }
  return resolveMessageChannel(msg, snap.registered, snap.routedAboutIds, snap.userChannels);
}

function classifyActivityMessage(
  msg: ChannelActivityMessage,
  snap: ChannelActivitySnapshot,
  fallbackRootChannel?: string,
): UnreadMessageClass | null {
  if (msg.pending || msg.status === 'failed') return null;
  const rootId = msg.rootId && msg.rootId !== msg.id ? msg.rootId : '';
  const root = rootId ? snap.messagesById.get(rootId) : undefined;
  const direct = resolveNodeChannel(msg.tags, msg.channel, snap.registered, snap.userChannels);
  const ch = direct
    ?? (root ? resolveMessageChannel(root, snap.registered, snap.routedAboutIds, snap.userChannels) : fallbackRootChannel)
    ?? resolveMessageChannel(msg, snap.registered, snap.routedAboutIds, snap.userChannels);
  // Plugin-channel replies attached to a `main` root are hidden by `filterRepliesForRoot`, so track them at channel level.
  const detached = Boolean(
    root && direct && direct !== MAIN_CHANNEL
    && resolveMessageChannel(root, snap.registered, snap.routedAboutIds, snap.userChannels) === MAIN_CHANNEL
    && resolveNodePluginChannel(msg.tags, msg.channel, snap.registered) !== null,
  );
  return { ch, threadRootId: detached ? '' : rootId };
}

/** Tracks per-channel unread counts (in-memory by default, or `ThreadReadStore`-backed when `opts` supplies `threadRead`/`bus`). */
export function createChannelUnreadTracker(opts?: {
  readonly threadRead?: ThreadReadStore;
  readonly bus?: object;
}): ChannelUnreadTracker {
  return createChannelUnreadTrackerCore<ChannelActivitySnapshot>({
    classify: classifyActivityChannel,
    ...(opts?.threadRead ? { threadRead: opts.threadRead } : {}),
    ...(opts?.bus ? { bus: opts.bus } : {}),
  });
}

/** Creates a persisted, bus-shared unread tracker combining channel roots and `ThreadReadStore` replies. */
export function createBusUnreadTracker(
  bus: object,
  state: {
    readonly sync?: { readonly value: { readonly storeId?: string }; peek(): { readonly storeId?: string } };
    local<T extends JsonValue>(scope: 'persisted', key: string, fallback: T): Signal<T>;
  },
  signal: AbortSignal,
  opts?: { readonly keyPrefix?: string; readonly claimOwner?: boolean },
): ChannelUnreadTracker {
  acquireChannelMuteStore(bus).bind(state, signal, opts?.keyPrefix);
  return createPersistedUnreadTracker({
    bus, state, signal, classify: classifyActivityMessage,
    ...(opts?.keyPrefix ? { keyPrefix: opts.keyPrefix } : {}),
    ...(opts?.claimOwner !== undefined ? { claimOwner: opts.claimOwner } : {}),
  });
}

/** Detects when a previously visible user channel was just renamed to another user channel via live SSE. */
export function resolveRenamedChannelTarget(
  missingId: string,
  prevUsers: ReadonlyMap<string, UserChannelDescriptor> | undefined,
  nextUsers: readonly UserChannelDescriptor[],
): string | null {
  const prevMissing = missingId ? prevUsers?.get(missingId) : undefined;
  if (!prevMissing || nextUsers.length === 0) return null;
  let best: UserChannelDescriptor | null = null;
  for (const uc of nextUsers) {
    if (uc.renamedFrom !== missingId || uc.id === missingId) continue;
    const renamedAt = uc.renamedAt ?? uc.updatedAt;
    if (renamedAt < prevMissing.createdAt || renamedAt < prevMissing.updatedAt) continue;
    if (!best || renamedAt >= (best.renamedAt ?? best.updatedAt)) best = uc;
  }
  return best?.id ?? null;
}

/** Resolves a route fallback patch when the requested channel or open thread is hidden, deleted, or renamed. */
export function resolveHiddenChannelFallback(
  requested: string,
  activeChannel: string,
  openThreadId: string,
  visible: readonly ChatChannelItem[],
  registered: readonly PluginChannelDescriptor[],
  messagesById: ReadonlyMap<string, Pick<GraphMessage, 'tags' | 'channel' | 'about' | 'rootId'>>,
  routedAboutIds?: ReadonlyMap<string, string>,
  userChannels: readonly UserChannelDescriptor[] = [],
  prevUserChannels?: ReadonlyMap<string, UserChannelDescriptor>,
): { readonly key: string; readonly patch: { readonly channel?: string; readonly thread?: '' } } | null {
  const reqNorm = normalizeChannelParam(requested);
  const reqHidden = Boolean(reqNorm && reqNorm !== activeChannel);
  if (reqHidden) {
    const renamedTo = resolveRenamedChannelTarget(reqNorm, prevUserChannels, userChannels);
    if (renamedTo && visible.some((c) => c.id === renamedTo)) {
      return { key: `${reqNorm}->${renamedTo}\0${openThreadId}`, patch: { channel: renamedTo } };
    }
  }
  const openMsg = openThreadId ? messagesById.get(openThreadId) : undefined;
  const openRoot = openMsg?.rootId ? (messagesById.get(openMsg.rootId) ?? openMsg) : openMsg;
  const openRootChannel = openRoot
    ? resolveMessageChannel(openRoot, registered, routedAboutIds, userChannels)
    : MAIN_CHANNEL;
  const openThreadHidden = Boolean(
    openThreadId
    && openRoot
    && openRootChannel !== MAIN_CHANNEL
    && !visible.some((c) => c.id === openRootChannel),
  );
  if (!reqHidden && !openThreadHidden) return null;
  const closeThread = Boolean(
    openThreadHidden || (reqHidden && openThreadId && (!openRoot || openRootChannel !== MAIN_CHANNEL)),
  );
  return {
    key: `${reqNorm}\0${openThreadId}`,
    patch: { ...(reqHidden ? { channel: '' } : {}), ...(closeThread ? { thread: '' as const } : {}) },
  };
}

/** Canonical channel head-page URL shared with Workbench nav/idleWarm prefetch keys. */
export function channelHeadPrefetchUrl(channel: string, storeId?: string): string {
  const ch = channel.trim() || MAIN_CHANNEL;
  const sid = storeId?.trim() || 'default';
  return `/api/feed?channel=${encodeURIComponent(ch)}&limit=75${sid === 'default' ? '' : `&store_id=${encodeURIComponent(sid)}`}`;
}

/** Picks the single highest-priority unread non-active, unmuted channel (mentions first, then count). */
export function pickTopUnreadChannel(
  channels: readonly Pick<ChatChannelItem, 'id'>[],
  unread: ReadonlyMap<string, number>,
  activeChannel: string,
  muted?: ReadonlySet<string>,
): string {
  const mentions = getUnreadMentions(unread);
  let best = '', bestM = -1, bestU = 0;
  for (const c of channels) {
    if (!c.id || c.id === activeChannel || muted?.has(c.id)) continue;
    const u = unread.get(c.id) ?? 0;
    if (u <= 0) continue;
    const m = mentions.get(c.id) ?? 0;
    if (m > bestM || (m === bestM && u > bestU)) { best = c.id; bestM = m; bestU = u; }
  }
  return best;
}

/** Handle for updating or inspecting the slide-over `<imp-drawer>` channel panel and its host trigger. */
export interface ChannelListController {
  update(
    channels: readonly ChatChannelItem[],
    activeChannel: string,
    inChat?: boolean,
    atBottom?: boolean,
    hasOpenThread?: boolean,
    channelsReady?: boolean,
    deferUnread?: boolean,
  ): void;
  syncUnread(
    graph: {
      readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
      readonly headSeq: number;
      readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
    },
    complete: boolean,
    watermark: number | null,
    selfId: string,
    registered: readonly PluginChannelDescriptor[],
    routedAboutIds?: ReadonlyMap<string, string>,
    atBottom?: boolean,
    userChannels?: readonly UserChannelDescriptor[],
  ): void;
  syncCrumb(activeChannel: string | null, channels?: readonly ChatChannelItem[]): void;
  open(trigger?: HTMLElement): void;
  close(reason?: DrawerCloseReason, restoreFocus?: boolean): void;
  toggle(trigger?: HTMLElement): void;
  focusChannel(channelId: string): void;
  markRead(channelId: string): void;
  getUnread(channelId: string): number;
  getRawUnread(channelId: string): number;
  getMentions(channelId: string): number;
  getWaiting(channelId: string): number;
  readonly isOpen: boolean;
  readonly element: HTMLElement | null;
  readonly drawerElement: HTMLElement | null;
}

interface ChannelRowEntry {
  readonly container: HTMLElement;
  readonly row: ImpRow;
  readonly trailing: HTMLSpanElement;
  readonly muteIcon: ImpIcon;
  readonly badge: ImpBadge;
  readonly moreBtn: ImpButton | null;
  item: ChatChannelItem;
  label: string;
  description: string;
  active: boolean;
  unread: number;
  muted: boolean;
  ariaLabel: string;
}

interface ChannelGroupEntry {
  readonly wrap: ImpStack;
  readonly items: ImpStack;
}

function isRtlEl(doc: Document, el: HTMLElement): boolean {
  const dir = el.closest('[dir]')?.getAttribute('dir')?.toLowerCase()
    ?? doc.defaultView?.getComputedStyle?.(el).direction;
  return dir === 'rtl';
}

function syncDrawerMotionCap(doc: Document, drawer: HTMLElement): void {
  const rootScale = getMotionScale(doc.documentElement);
  if (rootScale > 0 && rootScale > DRAWER_MOTION_SCALE_CAP && rootScale <= 1) {
    drawer.style.setProperty('--imp-motion-scale', String(DRAWER_MOTION_SCALE_CAP));
  } else {
    drawer.style.removeProperty('--imp-motion-scale');
  }
}

/** Mounts the slide-over `<imp-drawer>` channel panel and binds the host Chat trigger. */
export function createChannelListController(
  doc: Document,
  host: HTMLElement,
  opts: {
    readonly onSelect: (channelId: string) => void;
    readonly onCreate?: (trigger: HTMLElement) => void;
    readonly onRowMenu?: (anchor: HTMLElement, channel: ChatChannelItem) => void;
    readonly onClose?: () => void;
    readonly signal: AbortSignal;
    readonly drawerHost?: HTMLElement;
    readonly onBeforeMarkRead?: () => void;
    readonly onMarkRead?: (channelId: string, all?: boolean) => void;
    readonly unreadTracker?: ChannelUnreadTracker;
    readonly muteStore?: ChannelMuteStore;
    readonly bus?: object;
    readonly unreadToggle?: ChannelUnreadToggle;
    readonly getPendingLabel?: (channelId: string) => string;
    readonly client?: Pick<ImpClient, 'fetch'>;
    readonly getActiveSpaceId?: () => string;
  },
): ChannelListController {
  let externalTrigger: HTMLElement | null = null;
  let drawer: ImpDrawer | null = null;
  let addBtn: ImpButton | null = null;
  let nav: HTMLElement | null = null;
  let builtinGroup: ChannelGroupEntry | null = null;
  let pluginGroup: ChannelGroupEntry | null = null;
  const rowsById = new Map<string, ChannelRowEntry>();
  const unreadTracker = opts.unreadTracker ?? createChannelUnreadTracker(opts.bus ? { bus: opts.bus } : undefined);
  const mutes = opts.muteStore ?? (opts.bus ? acquireChannelMuteStore(opts.bus) : null);
  const unreadToggle = guardChannelUnreadToggle(opts.unreadToggle, opts.signal);
  if (opts.bus && unreadToggle && !opts.signal.aborted) setBusChannelUnreadToggle(opts.bus, unreadToggle);

  let lastChannels: readonly ChatChannelItem[] = MAIN_ONLY_LIST;
  let lastActive: string = MAIN_CHANNEL;
  let lastInChat = true;
  let lastHasOpenThread = false;
  let lastChannelsReady = true;
  let lastActivity: ChannelActivitySnapshot | null = null;
  let lastUnread: ReadonlyMap<string, number> = EMPTY_UNREAD;
  let unreadPublished = '';
  let lastActionSig = '';
  let lastCrumbSig = '';
  let crumbEnabled = false;
  let actionPublished = false;
  let restoreFocusOnClose = true;
  let suppressSelect = false;
  const canCreate = typeof opts.onCreate === 'function';
  const wantsTrigger = (): boolean =>
    lastChannels.length > 1 || (canCreate && !lastHasOpenThread);

  const clearTranslate = (): void => {
    if (drawer && drawer.style.translate) drawer.style.translate = '';
  };

  const sumUnread = (excludeId?: string): number => sumUnmutedUnread(lastUnread, mutes?.muted.peek(), excludeId);
  const sumMentions = (excludeId?: string): number => sumUnmutedUnread(getUnreadMentions(lastUnread), mutes?.muted.peek(), excludeId);
  const waitingFor = (id: string): number =>
    getWaitingCounts(lastUnread).get(id) || (opts.bus && unreadPublished ? 0 : (unreadToggle?.getWaitingCount?.(id) ?? 0));
  const sumWaiting = (): number => {
    const muted = mutes?.muted.peek(), byCh = getWaitingCounts(lastUnread), fn = unreadToggle?.getWaitingCount;
    if (byCh.size || (opts.bus && unreadPublished)) return sumUnmutedUnread(byCh, muted);
    if (!fn) return 0;
    let total = 0;
    for (const c of lastChannels) {
      const w = muted?.has(c.id) ? 0 : fn(c.id);
      if (Number.isFinite(w) && w > 0) total += Math.floor(w);
    }
    return total;
  };

  const syncAnchorOwner = (el: HTMLElement | null): void => {
    if (!drawer) return;
    if (el?.id) {
      if (drawer.getAttribute('data-anchor-owner') !== el.id) {
        drawer.setAttribute('data-anchor-owner', el.id);
      }
    } else if (drawer.hasAttribute('data-anchor-owner')) {
      drawer.removeAttribute('data-anchor-owner');
    }
  };

  const handleTriggerChange = (el: HTMLElement | null): void => {
    externalTrigger = el;
    syncAnchorOwner(el);
  };

  const focusRow = (channelId: string): void => {
    if (!drawer?.open) return;
    const target = rowsById.get(channelId)?.row
      ?? rowsById.get(lastActive)?.row
      ?? (lastChannels[0] ? rowsById.get(lastChannels[0].id)?.row : undefined);
    if (!target) return;
    for (const entry of rowsById.values()) {
      const want = entry.row === target ? '0' : '-1';
      if (entry.row.getAttribute('tabindex') !== want) entry.row.setAttribute('tabindex', want);
    }
    target.focus({ preventScroll: true });
    target.scrollIntoView?.({ block: 'nearest' });
  };

  const focusActiveRow = (): void => focusRow(lastActive);

  const openDrawer = (triggerEl?: HTMLElement): void => {
    if (opts.signal.aborted || !lastInChat || !wantsTrigger()) return;
    if (!drawer || !drawer.isConnected) {
      ensureMounted();
      reconcileRows();
      syncTrigger();
    }
    if (!drawer || !drawer.isConnected || drawer.open) return;
    const trig = (triggerEl && isElementVisible(triggerEl) ? triggerEl : null)
      ?? (externalTrigger && isElementVisible(externalTrigger) ? externalTrigger : null);
    if (trig) {
      externalTrigger = trig;
      syncAnchorOwner(trig);
      if (doc.activeElement !== trig) {
        trig.focus({ preventScroll: true });
      }
    }
    restoreFocusOnClose = true;
    suppressSelect = false;
    clearTranslate();
    syncDrawerMotionCap(doc, drawer);
    drawer.show();
  };

  const closeDrawer = (reason: DrawerCloseReason = 'programmatic', vel?: number, restoreFocus = true): void => {
    if (!drawer || !drawer.open) return;
    restoreFocusOnClose = restoreFocus;
    syncDrawerMotionCap(doc, drawer);
    drawer.close(reason, vel, { restoreFocus });
  };

  const toggleDrawer = (triggerEl?: HTMLElement): void => {
    if (triggerEl) {
      externalTrigger = triggerEl;
      syncAnchorOwner(triggerEl);
    }
    if (drawer?.open) closeDrawer();
    else openDrawer(triggerEl);
  };

  const syncTrigger = (): void => {
    if (opts.signal.aborted || !wantsTrigger()) return;
    const activeItem = lastChannels.find((c) => c.id === lastActive) ?? lastChannels[0] ?? MAIN_CHANNEL_ITEM;
    const mountedId = drawer?.isConnected ? drawer.id : '';
    const isOpen = Boolean(drawer?.isConnected && drawer.open);
    const solo = lastChannels.length <= 1 && !lastHasOpenThread;
    const activeBadge = solo ? (lastUnread.get(lastActive) ?? 0) : 0;
    const activeMentions = solo ? (getUnreadMentions(lastUnread).get(lastActive) ?? 0) : 0;
    const activeWaiting = solo ? waitingFor(lastActive) : 0;
    const meta = buildChannelViewActionMeta(
      activeItem, mountedId, isOpen, sumUnread(lastActive), activeBadge, sumMentions(lastActive), activeMentions,
      solo ? unreadToggle : undefined, activeWaiting,
    );
    const sig = `${meta.controls ?? ''}\0${meta.expanded ? 1 : 0}\0${meta.indicator ? 1 : 0}\0${meta.indicatorCount}\0${meta.indicatorMentions ?? 0}\0${meta.badgeCount ?? 0}\0${meta.mentionBadgeCount ?? 0}\0${meta.waitingBadgeCount ?? 0}\0${channelBadgeActionSig(meta)}\0${meta.ariaLabel}\0${meta.title}`;
    if (sig === lastActionSig) return;
    lastActionSig = sig;
    actionPublished = true;
    host.dispatchEvent(new CustomEvent(CHAT_VIEW_ACTION_EVENT, {
      bubbles: true,
      detail: {
        view: 'chat',
        signal: opts.signal,
        action: {
          ...meta,
          onActivate: toggleDrawer,
          onTriggerChange: handleTriggerChange,
        },
      },
    }));
  };

  const makeGroup = (kind: 'builtin' | 'plugin', heading: string | null, idPrefix: string): ChannelGroupEntry => {
    const wrap = doc.createElement('imp-stack') as ImpStack;
    wrap.className = 'swarm-channel-group';
    wrap.gap = '0h';
    wrap.dataset['group'] = kind;
    wrap.setAttribute('role', 'group');
    if (heading) {
      const lbl = doc.createElement('div');
      lbl.className = 'swarm-channel-group-label';
      lbl.id = `${idPrefix}-${kind}`;
      lbl.textContent = heading;
      wrap.setAttribute('aria-labelledby', lbl.id);
      wrap.appendChild(lbl);
    } else {
      wrap.setAttribute('aria-label', 'Primary channels');
    }
    const items = doc.createElement('imp-stack') as ImpStack;
    items.className = 'swarm-channel-group';
    items.gap = '0h';
    wrap.appendChild(items);
    return { wrap, items };
  };

  const mkIcon = (icon: string): ImpIcon => {
    const ico = doc.createElement('imp-icon') as ImpIcon;
    ico.name = icon;
    ico.size = 'sm';
    ico.setAttribute('aria-hidden', 'true');
    return ico;
  };

  const mkIconBtn = (cls: string, action: string, icon: string): ImpButton => {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.className = cls;
    btn.variant = 'ghost';
    btn.size = 'sm';
    btn.iconOnly = true;
    btn.dataset['action'] = action;
    btn.appendChild(mkIcon(icon));
    return btn;
  };

  const createRowEntry = (item: ChatChannelItem): ChannelRowEntry => {
    const row = doc.createElement('imp-row') as ImpRow;
    row.className = 'swarm-channel-row';
    row.interactive = true;
    // Set tabindex before connect so ImpRow does not claim ownership and clobber roving focus.
    row.setAttribute('tabindex', '-1');
    row.dataset['channel'] = item.id;
    row.dataset['key'] = item.id;
    row.dataset['source'] = item.source;
    row.dataset['unread'] = '0';

    const sigil = doc.createElement('span');
    sigil.className = 'swarm-channel-sigil';
    sigil.dataset['slot'] = 'leading';
    sigil.setAttribute('aria-hidden', 'true');
    sigil.textContent = '>';

    const trailing = doc.createElement('span');
    trailing.dataset['slot'] = 'trailing';
    trailing.hidden = true;
    const muteIcon = mkIcon('bell-off');
    muteIcon.className = 'swarm-channel-muted';
    muteIcon.hidden = true;
    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.className = 'swarm-channel-badge';
    badge.size = 'sm';
    badge.setAttribute('aria-hidden', 'true');
    trailing.append(muteIcon, badge);

    row.append(sigil, trailing);
    row.addEventListener('imp-action', () => {
      if (suppressSelect || opts.signal.aborted) return;
      const next = row.dataset['channel'] ?? '';
      if (!next) return;
      if (next !== lastActive) {
        const pf = getSharedPrefetch();
        if (pf) void pf.consume(channelHeadPrefetchUrl(next, pf.scope.storeId));
      }
      if (next !== lastActive) {
        lastActive = next;
        opts.onSelect(next);
      }
      closeDrawer();
    }, { signal: opts.signal });

    const container = doc.createElement('imp-stack') as ImpStack;
    container.className = 'swarm-channel-item';
    container.direction = 'row';
    container.align = 'center';
    container.gap = '0';
    container.appendChild(row);
    const moreBtn = opts.onRowMenu ? mkIconBtn('swarm-channel-more', 'channel-menu', 'more-horizontal') : null;
    const entry: ChannelRowEntry = {
      container, row, trailing, muteIcon, badge, moreBtn, item,
      label: '', description: '', active: false, unread: -1, muted: false, ariaLabel: '',
    };
    if (moreBtn) {
      moreBtn.dataset['channelMenu'] = item.id;
      moreBtn.setAttribute('aria-haspopup', 'menu');
      moreBtn.setAttribute('aria-expanded', 'false');
      isolateChannelMenuTrigger(moreBtn, opts.signal);
      moreBtn.addEventListener('imp-action', (e) => {
        e.stopPropagation();
        if (!suppressSelect && !opts.signal.aborted) opts.onRowMenu?.(moreBtn, entry.item);
      }, { signal: opts.signal });
      moreBtn.addEventListener('keydown', (e) => {
        if (
          (e.key === 'ArrowDown' || e.key === 'ArrowUp')
          && !e.defaultPrevented
          && !e.isComposing
          && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey
          && moreBtn.getAttribute('aria-expanded') !== 'true'
          && !moreBtn.hasAttribute('disabled')
          && moreBtn.getAttribute('aria-disabled') !== 'true'
        ) {
          e.preventDefault();
          e.stopPropagation();
          if (!suppressSelect && !opts.signal.aborted) opts.onRowMenu?.(moreBtn, entry.item);
        }
      }, { signal: opts.signal });
      container.appendChild(moreBtn);
    }
    return entry;
  };

  const syncRowEntry = (entry: ChannelRowEntry, item: ChatChannelItem, isActive: boolean, unread: number, muted: boolean): void => {
    entry.item = item;
    const metaChanged = entry.label !== item.label || entry.description !== item.description;
    if (entry.label !== item.label) {
      entry.label = item.label;
      entry.row.title = item.label;
      if (entry.moreBtn) {
        const lbl = `Channel options for > ${item.label}`;
        entry.moreBtn.setAttribute('aria-label', lbl);
        entry.moreBtn.title = lbl;
      }
    }
    if (metaChanged) {
      entry.description = item.description;
      const titlePart = entry.row.querySelector<HTMLElement>('[data-part="title"]');
      if (titlePart) {
        titlePart.title = item.description ? `> ${item.label} — ${item.description}` : `> ${item.label}`;
      }
    }
    if (entry.active !== isActive) {
      entry.active = isActive;
      entry.row.selected = isActive;
      entry.container.toggleAttribute('data-selected', isActive);
      entry.row.toggleAttribute('data-initial-focus', isActive);
      if (isActive) entry.row.setAttribute('aria-current', 'page');
      else entry.row.removeAttribute('aria-current');
    }
    syncChannelRowBadges(
      entry, item.label, item.description, unread, getUnreadMentions(lastUnread).get(item.id) ?? 0, formatUnreadCount, muted,
      opts.getPendingLabel?.(item.id) ?? '',
      waitingFor(item.id),
    );
    if (item.isShared && item.storeId) {
      const snapItem = item;
      void import('./multi_space.js').then((m) => {
        if (!opts.signal.aborted && entry.item === snapItem) {
          m.syncChannelRowSpaceBadge(doc, entry.row, snapItem, opts.getActiveSpaceId?.());
        }
      }, () => undefined);
    } else {
      entry.row.querySelector('[data-space-badge="true"]')?.remove();
      delete entry.row.dataset['storeId'];
    }
  };

  const reconcileGroup = (group: ChannelGroupEntry, list: readonly ChatChannelItem[]): void => {
    group.wrap.hidden = list.length === 0;
    for (let i = 0; i < list.length; i++) {
      const item = list[i]!;
      let entry = rowsById.get(item.id);
      if (!entry) {
        entry = createRowEntry(item);
        rowsById.set(item.id, entry);
      }
      const cur = group.items.children[i] ?? null;
      if (cur !== entry.container) {
        group.items.insertBefore(entry.container, cur);
      }
      syncRowEntry(entry, item, item.id === lastActive, lastUnread.get(item.id) ?? 0, Boolean(mutes?.muted.peek().has(item.id)));
    }
  };

  const reconcileRows = (): void => {
    if (!builtinGroup || !pluginGroup) return;
    const nextIds = new Set<string>();
    const builtins: ChatChannelItem[] = [];
    const plugins: ChatChannelItem[] = [];
    for (const c of lastChannels) {
      nextIds.add(c.id);
      if (c.source === 'plugin') plugins.push(c);
      else builtins.push(c);
    }
    let removedFocused = false;
    const ae = doc.activeElement;
    for (const [id, entry] of rowsById) {
      if (nextIds.has(id)) continue;
      if (ae && (ae === entry.container || entry.container.contains(ae))) removedFocused = true;
      entry.container.remove();
      rowsById.delete(id);
    }
    reconcileGroup(builtinGroup, builtins);
    reconcileGroup(pluginGroup, plugins);

    // Keep exactly one tabbable roving stop without disturbing user focus while open.
    const isOpen = Boolean(drawer?.open);
    if (!isOpen) {
      for (const [id, entry] of rowsById) {
        const want = id === lastActive ? '0' : '-1';
        if (entry.row.getAttribute('tabindex') !== want) entry.row.setAttribute('tabindex', want);
      }
    } else if (removedFocused) {
      focusActiveRow();
    } else {
      let hasStop = false;
      for (const entry of rowsById.values()) {
        if (entry.row.getAttribute('tabindex') === '0') { hasStop = true; break; }
      }
      if (!hasStop) {
        const fallback = rowsById.get(lastActive)?.row ?? rowsById.values().next().value?.row;
        fallback?.setAttribute('tabindex', '0');
      }
    }
  };

  const ensureMounted = (): void => {
    if (!drawer || !nav) {
      defineBadge(); defineButton(); defineIcon(); defineRow(); defineStack();
      const idNum = ++channelPanelSeq;
      const drwId = `swarm-ch-drawer-${idNum}`;

      const d = doc.createElement('imp-drawer') as ImpDrawer;
      d.id = drwId;
      d.className = 'swarm-channel-drawer swarm-channel-ui';
      d.side = 'start';
      d.size = 'sm';
      d.modal = true;
      d.dismissible = true;
      d.title = 'Channels';
      d.hidden = true;

      const listNav = doc.createElement('nav');
      listNav.className = 'swarm-channel-list';
      listNav.setAttribute('aria-label', 'Channels');
      const bg = makeGroup('builtin', null, drwId);
      const pg = makeGroup('plugin', 'Plugins', drwId);
      listNav.append(bg.wrap, pg.wrap);
      attachKeyboardScrollAnchor(listNav, { signal: opts.signal });
      d.appendChild(listNav);

      attachRovingFocus(listNav, {
        selector: '.swarm-channel-row',
        orientation: 'vertical',
        loop: true,
        typeahead: true,
        signal: opts.signal,
      });

      let chPfKey = '', chPfPromoted = '';
      const chPfCancel = (force = false): void => {
        const pf = getSharedPrefetch();
        if (pf && chPfKey && (force || chPfKey !== chPfPromoted)) pf.cancel(chPfKey);
        chPfKey = '';
        if (force && chPfPromoted) { pf?.cancel(chPfPromoted); chPfPromoted = ''; }
      };
      const chIdOf = (t: EventTarget | null): string =>
        (t as Partial<Element> | null)?.closest?.<HTMLElement>('.swarm-channel-row')?.dataset['channel']?.trim() ?? '';
      const chPfArm = (id: string, source: 'hover' | 'keyboard' | 'pointerdown'): void => {
        if (!id || id === lastActive) { chPfCancel(); return; }
        const pf = getSharedPrefetch();
        if (!pf) return;
        const key = channelHeadPrefetchUrl(id, pf.scope.storeId);
        if (source === 'pointerdown') {
          if (chPfKey && chPfKey !== key) chPfCancel();
          chPfPromoted = key; chPfKey = '';
        } else {
          if (chPfKey === key) return;
          chPfCancel();
        }
        if (pf.intent(key, (pCtx) => swarmFetch(opts.client ?? getDefaultImpClient(), key, { signal: pCtx.signal }, pCtx.fetch), { source, domain: `feed:${id}` }) && source !== 'pointerdown') chPfKey = key;
      };
      const pfLo = { passive: true, signal: opts.signal };
      listNav.addEventListener('pointerover', (ev) => {
        if ((ev as Partial<PointerEvent>).pointerType !== 'touch') chPfArm(chIdOf(ev.target), 'hover');
      }, pfLo);
      listNav.addEventListener('pointerout', (ev) => {
        const id = chIdOf(ev.target);
        if (id && chIdOf((ev as PointerEvent).relatedTarget) !== id) chPfCancel();
      }, pfLo);
      listNav.addEventListener('pointerleave', () => chPfCancel(), pfLo);
      listNav.addEventListener('focusin', (ev) => chPfArm(chIdOf(ev.target), 'keyboard'), pfLo);
      listNav.addEventListener('focusout', (ev) => {
        const id = chIdOf(ev.target);
        if (id && chIdOf((ev as FocusEvent).relatedTarget) !== id) chPfCancel();
      }, pfLo);
      listNav.addEventListener('pointerdown', (ev) => {
        const btn = (ev as Partial<PointerEvent>).button;
        if (btn === undefined || btn === 0) chPfArm(chIdOf(ev.target), 'pointerdown');
      }, pfLo);
      opts.signal.addEventListener('abort', () => chPfCancel(true), { once: true });

      d.addEventListener('imp-open-change', (ev: Event) => {
        const isOpen = Boolean((ev as CustomEvent<{ open?: boolean }>).detail?.open);
        if (!isOpen) { chPfCancel(true); opts.onClose?.(); }
        syncTrigger();
        if (isOpen) {
          clearTranslate();
          focusActiveRow();
          return;
        }
        const finishClose = (): void => {
          queueMicrotask(() => {
            if (d.open) return;
            clearTranslate();
            if (lastChannels.length <= 1 && d.parentNode) {
              d.removeAttribute('data-anchor-owner');
              d.remove();
              syncTrigger();
            }
          });
        };
        const anims = typeof d.getAnimations === 'function' ? d.getAnimations() : [];
        if (anims.length === 0) {
          finishClose();
        } else {
          void Promise.allSettled(anims.map((a) => a.finished)).then(finishClose);
        }
      }, { signal: opts.signal });

      d.addEventListener('imp-close', () => {
        const shouldRestore = restoreFocusOnClose;
        restoreFocusOnClose = true;
        const trig = externalTrigger;
        if (!shouldRestore || !trig || !isElementVisible(trig)) return;
        const ae = doc.activeElement;
        if (ae !== trig && (!ae || ae === doc.body || d.contains(ae))) {
          trig.focus({ preventScroll: true });
        }
      }, { signal: opts.signal });

      // Support horizontal touch/pen swipe-to-dismiss anywhere on the drawer body in addition to
      // `<imp-drawer>`'s built-in trailing `.imp-drawer-edge` drag handle.
      d.addEventListener('pointerdown', () => { suppressSelect = false; }, { capture: true, passive: true, signal: opts.signal });
      d.addEventListener('keydown', () => { suppressSelect = false; }, { capture: true, signal: opts.signal });
      let dragW = 272;
      attachDrag(d, {
        signal: opts.signal,
        role: 'sheet',
        axis: 'x',
        canStart: (ev) => {
          if (!d.open || ev.pointerType === 'mouse') return false;
          const target = ev.target as { closest?: (s: string) => Element | null } | null;
          return !target?.closest?.('.imp-drawer-edge');
        },
        onFrame: (f) => {
          if (!d.open) { clearTranslate(); return; }
          const rtl = isRtlEl(doc, d);
          const off = Math.max(0, -f.inlineDx);
          const vel = -(rtl ? -f.vx : f.vx);
          if (f.phase === 'start') {
            dragW = Math.max(180, d.offsetWidth || 272);
            suppressSelect = true;
            return;
          }
          if (f.phase === 'move') {
            d.style.translate = off > 0 ? `${(rtl ? 1 : -1) * Math.round(off)}px 0` : '';
            return;
          }
          if (f.phase === 'cancel') {
            clearTranslate();
            return;
          }
          if (off >= SWIPE_DISMISS_PX || projectSnap(off, vel, [0, dragW]) === dragW) {
            closeDrawer('swipe', Math.max(0, vel), true);
          } else {
            clearTranslate();
          }
        },
      });

      doc.defaultView?.addEventListener('popstate', () => {
        closeDrawer('programmatic', undefined, false);
      }, { signal: opts.signal });

      drawer = d;
      nav = listNav;
      builtinGroup = bg;
      pluginGroup = pg;
      syncAnchorOwner(externalTrigger);
    }

    const portal = opts.drawerHost ?? doc.body ?? host;
    if (drawer.parentNode !== portal) {
      drawer.hidden = true;
      portal.appendChild(drawer);
      syncAnchorOwner(externalTrigger);
    }
    if (canCreate && !addBtn) {
      const btn = mkIconBtn('swarm-channel-add', 'new-channel', 'plus');
      btn.setAttribute('aria-label', 'New channel');
      btn.title = 'New channel';
      btn.addEventListener('imp-action', () => {
        if (!opts.signal.aborted) opts.onCreate?.(btn);
      }, { signal: opts.signal });
      addBtn = btn;
    }
    if (addBtn && !drawer.contains(addBtn)) {
      const head = drawer.querySelector<HTMLElement>(':scope > .imp-drawer-head');
      const closeEl = head?.querySelector<HTMLElement>(':scope > .imp-drawer-close') ?? null;
      if (head) head.insertBefore(addBtn, closeEl);
      else drawer.insertBefore(addBtn, nav);
    }
  };

  const unmountDrawer = (restoreFocus: boolean): void => {
    if (!drawer) return;
    const wasOpen = Boolean(drawer.open);
    if (wasOpen) opts.onClose?.();
    restoreFocusOnClose = false;
    if (drawer.open) drawer.open = false;
    clearTranslate();
    drawer.hidden = true;
    drawer.removeAttribute('data-anchor-owner');
    if (drawer.parentNode) drawer.remove();
    restoreFocusOnClose = true;
    if (wasOpen && restoreFocus && externalTrigger && isElementVisible(externalTrigger)) {
      const ae = doc.activeElement;
      if (!ae || ae === doc.body || drawer.contains(ae)) {
        externalTrigger.focus({ preventScroll: true });
      }
    }
  };

  const clearTrigger = (): void => {
    externalTrigger = null;
    lastActionSig = '';
    if (actionPublished) {
      actionPublished = false;
      host.dispatchEvent(new CustomEvent(CHAT_VIEW_ACTION_EVENT, {
        bubbles: true,
        detail: { view: 'chat', signal: opts.signal, action: null },
      }));
    }
  };

  const detach = (): void => {
    unmountDrawer(false);
    clearTrigger();
    lastChannels = MAIN_ONLY_LIST;
    lastActive = MAIN_CHANNEL;
    lastUnread = EMPTY_UNREAD;
  };

  const missingChannelMeta = (): boolean => {
    if (!lastActivity || lastChannels.length <= 1) return false;
    const { registered, userChannels } = lastActivity;
    return lastChannels.some((c) => c.id !== MAIN_CHANNEL
      && !registered.some((r) => r.id === c.id)
      && !userChannels?.some((u) => u.id === c.id));
  };

  const canComputeUnread = (): boolean => Boolean(lastActivity && (lastChannelsReady || unreadPublished) && !missingChannelMeta());

  // Visiting or switching channels never advances root or thread read cursors;
  // `feed_read.ts` advances channel roots on scroll past the `New` bar.
  const refreshUnread = (): void => {
    if (!canComputeUnread()) return;
    lastUnread = unreadTracker.update(lastActivity!, lastChannels, lastActive, false);
  };

  const syncCrumb = (act: string | null, vis: readonly ChatChannelItem[] = lastChannels): void => {
    if (!act || opts.signal.aborted) {
      crumbEnabled = false;
      lastCrumbSig = '';
      return;
    }
    crumbEnabled = true;
    if (opts.bus) threadCrumbOpen.delete(opts.bus);
    const label = vis.find((c) => c.id === act)?.label ?? act;
    const unread = lastUnread.get(act) ?? 0;
    const mentions = getUnreadMentions(lastUnread).get(act) ?? 0;
    const waiting = waitingFor(act);
    const action = buildChannelUnreadAction(label, unreadToggle, unread, mentions, waiting);
    if (vis.length <= 1 && wantsTrigger()) syncTrigger();
    const sig = `${vis.length > 1 ? 1 : 0}\0${act}\0${label}\0${unread}\0${mentions}\0${waiting}\0${channelBadgeActionSig(action)}`;
    if (sig === lastCrumbSig) return;
    lastCrumbSig = sig;
    dispatchChatCrumb(host, [`channel:${act}`], buildChatBreadcrumbSegments(act, vis.length, null, label, unread, mentions, action, waiting));
  };

  const publishUnread = (): void => {
    if (opts.signal.aborted || !canComputeUnread()) return;
    const act = lastActivity!;
    const hasWm = typeof act.watermark === 'number' && Number.isFinite(act.watermark);
    if (!act.complete && !hasWm && !unreadPublished) return;
    if (opts.bus) {
      setBusChannelUnread(opts.bus, lastUnread);
      if (lastInChat) emitBusIdleWarmHint(opts.bus, 'unread_channel', pickTopUnreadChannel(lastChannels, lastUnread, lastActive, mutes?.muted.peek()) || null);
    }
    if (lastInChat && crumbEnabled && !lastHasOpenThread && !(opts.bus && threadCrumbOpen.has(opts.bus))) syncCrumb(lastActive, lastChannels);
    const count = sumUnread(), mentions = sumMentions(), waiting = sumWaiting();
    const sig = `${count},${mentions},${waiting}`;
    if (sig === unreadPublished) return;
    unreadPublished = sig;
    emitUnread(count, mentions, waiting);
  };
  const emitUnread = (count: number | null, mentions: number | null, waiting: number | null): void => {
    host.dispatchEvent(new CustomEvent(CHAT_VIEW_UNREAD_EVENT, {
      bubbles: true,
      detail: { view: 'chat', count, mentions, waiting, signal: opts.signal },
    }));
  };

  const syncUnreadChrome = (): void => {
    publishUnread();
    if (!lastInChat) return;
    if (drawer?.parentNode) reconcileRows();
    if (wantsTrigger()) syncTrigger();
  };

  const markRead = (channelId: string): void => {
    if (opts.signal.aborted || !lastActivity) return;
    const ready = canComputeUnread();
    if (!unreadTracker.markChannelRead && !ready) return;
    const next = unreadTracker.markChannelRead
      ? unreadTracker.markChannelRead(lastActivity, lastChannels, channelId)
      : unreadTracker.update(lastActivity, lastChannels, channelId, true);
    if (ready) lastUnread = next;
    if (opts.bus) notifyChannelMarkedRead(opts.bus, channelId);
    syncUnreadChrome();
    opts.onMarkRead?.(channelId);
  };

  const onExternalUnread = (): void => {
    if (opts.signal.aborted || !canComputeUnread()) return;
    refreshUnread();
    syncUnreadChrome();
  };

  unreadTracker.subscribe?.(onExternalUnread, opts.signal);
  mutes?.subscribe(() => { if (!opts.signal.aborted) syncUnreadChrome(); }, opts.signal);
  if (opts.bus && !unreadTracker.subscribe) {
    watchBusThreadRead(opts.bus, opts.signal, onExternalUnread);
  }

  doc.addEventListener(CHAT_MARK_READ_EVENT, (ev) => {
    const d = (ev as CustomEvent<{ readonly view?: string } | null>).detail;
    if ((d?.view && d.view !== 'chat') || opts.signal.aborted) return;
    opts.onBeforeMarkRead?.();
    if (!lastActivity) return;
    if (unreadTracker.markAllRead) {
      const next = unreadTracker.markAllRead(lastActivity, lastChannels);
      if (canComputeUnread()) lastUnread = next;
      if (opts.bus) notifyChannelMarkedRead(opts.bus, '');
      syncUnreadChrome();
      opts.onMarkRead?.(lastActive, true);
    } else {
      for (const c of lastChannels) markRead(c.id);
    }
  }, { signal: opts.signal });

  opts.signal.addEventListener('abort', () => {
    detach();
    if (opts.bus) {
      setBusChannelUnread(opts.bus, EMPTY_UNREAD);
      if (unreadToggle) setBusChannelUnreadToggle(opts.bus, null, unreadToggle);
    }
    if (unreadPublished) {
      unreadPublished = '';
      emitUnread(null, null, null);
    }
  }, { once: true });

  return {
    get isOpen() {
      return Boolean(drawer?.open);
    },
    get element() {
      return externalTrigger && externalTrigger.isConnected ? externalTrigger : null;
    },
    get drawerElement() {
      return drawer && drawer.parentNode ? drawer : null;
    },
    open: openDrawer,
    close: (reason, restoreFocus) => closeDrawer(reason, undefined, restoreFocus),
    toggle: toggleDrawer,
    focusChannel: focusRow,
    markRead,
    syncCrumb,
    getUnread: (id) => lastUnread.get(id) ?? 0,
    getRawUnread: (id) => getRawUnreadCount(lastUnread, id),
    getMentions: (id) => getUnreadMentions(lastUnread).get(id) ?? 0,
    getWaiting: (id) => waitingFor(id),
    update(channels, activeChannel, inChat = true, _atBottom, hasOpenThread = false, channelsReady = true, deferUnread = false) {
      const prevCount = lastChannels.length;
      lastInChat = inChat;
      lastHasOpenThread = hasOpenThread;
      lastChannelsReady = channelsReady;
      if (opts.signal.aborted) {
        detach();
        return;
      }
      lastChannels = channels.length > 0 ? channels : MAIN_ONLY_LIST;
      lastActive = resolveActiveChannel(activeChannel, lastChannels);
      if (!inChat) {
        if (drawer?.open) {
          if (lastChannels.length <= 1) unmountDrawer(false);
          else closeDrawer('programmatic', undefined, false);
        }
        if (!deferUnread) {
          refreshUnread();
          publishUnread();
        }
        return;
      }
      if (lastChannels.length <= 1) {
        if (!wantsTrigger()) {
          detach();
          refreshUnread();
          publishUnread();
          return;
        }
        refreshUnread();
        publishUnread();
        // Collapse an open multi-channel drawer cleanly when shrinking back to `main`, and keep
        // single-channel DOM free of `[data-channel]` rows until the user explicitly opens it.
        if (prevCount > 1 || !drawer?.open) {
          unmountDrawer(prevCount > 1);
        } else {
          reconcileRows();
        }
        syncTrigger();
        return;
      }
      ensureMounted();
      refreshUnread();
      publishUnread();
      reconcileRows();
      syncTrigger();
    },
    syncUnread(graph, complete, watermark, selfId, registered, routedAboutIds, _atBottom, userChannels) {
      if (opts.signal.aborted) return;
      lastActivity = {
        messagesById: graph.messagesById,
        headSeq: graph.headSeq,
        complete,
        watermark,
        selfId,
        registered,
        ...(userChannels ? { userChannels } : {}),
        ...(routedAboutIds ? { routedAboutIds } : {}),
        ...(graph.replySummaries ? { replySummaries: graph.replySummaries } : {}),
      };
      refreshUnread();
      syncUnreadChrome();
    },
  };
}

/** Binds plain `Escape` to clear the active chat feed filter when no overlay is open. */
export function bindFeedFilterEscape(
  doc: Document,
  filterPill: HTMLElement,
  opts: {
    readonly hasFilter: () => boolean;
    readonly hasOpenThread: () => boolean;
    readonly onClear: () => void;
    readonly signal: AbortSignal;
  },
): void {
  const onKeyDown = (ev: KeyboardEvent): void => {
    if (!isPlainEscape(ev) || hasOpenOverlay(doc)) return;
    if (ev.currentTarget !== filterPill && hasPageSearchHost(filterPill)) return;
    const layer = getTopFocusLayer(doc);
    if (!opts.hasFilter() || (layer !== 'base' && layer !== 'pane')) return;
    if (ev.currentTarget !== filterPill && opts.hasOpenThread()) return;
    ev.preventDefault();
    opts.onClear();
  };
  filterPill.addEventListener('keydown', onKeyDown, { signal: opts.signal });
  doc.addEventListener('keydown', onKeyDown, { signal: opts.signal });
}

/** Converts a server-acknowledged user channel record into a `NodeRecord` for pre-SSE overlay sync. */
export function channelRecordToNode(rec: ChannelApiRecord): NodeRecord | null {
  if (rec.source !== 'user') return null;
  const id = normalizeChannelParam(rec.id);
  if (!isValidUserChannelId(id)) return null;
  const nodeId = `${CHANNEL_TAG_PREFIX}${id}`;
  const now = Date.now();
  const createdAt = rec.created_at ?? now;
  const updatedAt = rec.updated_at ?? now;
  const body: Record<string, JsonValue> = {
    name: id,
    label: rec.label || id,
    description: rec.description,
    source: 'user',
    created_at: createdAt,
    updated_at: updatedAt,
  };
  if (rec.created_by) body['created_by'] = rec.created_by;
  if (rec.renamed_from) body['renamed_from'] = rec.renamed_from;
  if (rec.renamed_at !== undefined) body['renamed_at'] = rec.renamed_at;
  return {
    id: nodeId,
    tags: ['channel', nodeId, USER_CHANNEL_TAG],
    owner: rec.created_by || 'human:owner',
    body,
    version: rec.version ?? 1,
    updated_at: updatedAt,
  };
}

/** Tombstone metadata kept until the live Store query reflects a deleted user channel. */
export interface ChannelDeleteMark {
  readonly version: number;
  readonly updatedAt: number;
}

/** Shared pre-SSE overlay state for server-confirmed user-channel mutations. */
export interface ChannelOverlayState {
  readonly upserts: ReadonlyMap<string, NodeRecord>;
  readonly deletes: ReadonlyMap<string, ChannelDeleteMark>;
}

/** Empty immutable channel overlay. */
export const EMPTY_CHANNEL_OVERLAY: ChannelOverlayState = Object.freeze({
  upserts: new Map<string, NodeRecord>(),
  deletes: new Map<string, ChannelDeleteMark>(),
});

function nodeUpdatedAt(n: NodeRecord): number {
  const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body) ? n.body['updated_at'] : undefined;
  return typeof b === 'number' && Number.isFinite(b) ? Math.max(n.updated_at, b) : n.updated_at;
}

/** Prunes confirmed user-channel overlay entries once the live Store query catches up. */
export function reconcileChannelOverlay(
  items: readonly NodeRecord[],
  overlay: ChannelOverlayState,
  complete: boolean,
): ChannelOverlayState {
  if (overlay.upserts.size === 0 && overlay.deletes.size === 0) return overlay;
  const byId = new Map<string, NodeRecord>();
  const renamedFromAt = new Map<string, number>();
  for (const n of items) {
    if (n.deleted) continue;
    byId.set(n.id, n);
    const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body) ? n.body : null;
    const from = typeof b?.['renamed_from'] === 'string' ? b['renamed_from'].trim() : '';
    if (from) {
      const at = typeof b?.['renamed_at'] === 'number' && Number.isFinite(b['renamed_at'])
        ? b['renamed_at']
        : nodeUpdatedAt(n);
      const key = `${CHANNEL_TAG_PREFIX}${from}`;
      if (at > (renamedFromAt.get(key) ?? -Infinity)) renamedFromAt.set(key, at);
    }
  }
  let nextUp: Map<string, NodeRecord> | null = null;
  for (const [id, up] of overlay.upserts) {
    const cur = byId.get(id);
    const upAt = nodeUpdatedAt(up);
    const curValid = Boolean(cur && parseUserChannelNode(cur));
    const caughtUp = Boolean(complete && cur && curValid && (cur.version > up.version || (cur.version === up.version && nodeUpdatedAt(cur) >= upAt)));
    const renamedAway = !cur && (renamedFromAt.get(id) ?? -Infinity) >= upAt;
    if (caughtUp || renamedAway) {
      if (!nextUp) nextUp = new Map(overlay.upserts);
      nextUp.delete(id);
    }
  }
  let nextDel: Map<string, ChannelDeleteMark> | null = null;
  for (const [id, mark] of overlay.deletes) {
    const cur = byId.get(id);
    const recreated = Boolean(cur && (cur.version > mark.version || nodeUpdatedAt(cur) > mark.updatedAt));
    if (recreated || (!cur && complete)) {
      if (!nextDel) nextDel = new Map(overlay.deletes);
      nextDel.delete(id);
    }
  }
  if (!nextUp && !nextDel) return overlay;
  const upserts = nextUp ?? overlay.upserts;
  const deletes = nextDel ?? overlay.deletes;
  return upserts.size === 0 && deletes.size === 0 ? EMPTY_CHANNEL_OVERLAY : { upserts, deletes };
}

/** Merges server-confirmed channel overlay upserts/deletes onto live Store channel nodes. */
export function mergeChannelNodes(
  items: readonly NodeRecord[],
  overlay: ChannelOverlayState,
): readonly NodeRecord[] {
  if (overlay.upserts.size === 0 && overlay.deletes.size === 0) return items;
  const out: NodeRecord[] = [];
  const seen = new Set<string>();
  for (const n of items) {
    const nAt = nodeUpdatedAt(n);
    const del = overlay.deletes.get(n.id);
    if (del && n.version <= del.version && nAt <= del.updatedAt) continue;
    const up = overlay.upserts.get(n.id);
    if (up && (!parseUserChannelNode(n) || up.version > n.version || (up.version === n.version && nodeUpdatedAt(up) > nAt))) {
      out.push(up);
      seen.add(n.id);
      continue;
    }
    out.push(n);
    seen.add(n.id);
  }
  for (const [id, up] of overlay.upserts) {
    if (!seen.has(id)) out.push(up);
  }
  return out;
}

export interface BindFeedChannelsOpts {
  readonly doc: Document;
  readonly host: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'dispatch' | 'signal' | 'owner'>;
  readonly bus: SwarmSharedBus;
  readonly paramsSig: ReadonlySignal<JsonObject>;
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly taskQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly client?: ImpClient;
  readonly api?: ChannelsApiClient;
  readonly getStoreId?: () => string;
  /** Invoked inside the creation `batch()` right after overlay + navigation so callers can seed empty history. */
  readonly onChannelCreated?: (channelId: string, record: ChannelApiRecord) => void;
  /** Optional extra visible unread count for the row menu's Mark as read. */
  readonly getFeedUnread?: (channelId: string) => number;
  /** Invoked right after an explicit per-channel or chat-wide Mark as read. */
  readonly onChannelMarkedRead?: (channelId: string, all?: boolean) => void;
  /** Optional feed filter handle binding the channel breadcrumb and badges to unread/mentions/waiting shortcuts. */
  readonly filter?: {
    readonly shortcutsSig: ReadonlySignal<unknown>;
    readonly waitingCountSig?: ReadonlySignal<number>;
    readonly waitingChannelSig?: ReadonlySignal<string>;
    readonly unreadToggle: ChannelUnreadToggle;
  };
  /** Optional multi-space channel list signal with disjoint `(storeId, channel)` keys. */
  readonly multiChannels?: ReadonlySignal<readonly ChatChannelItem[]>;
  /** Optional active space filter reader (`''` for All spaces). */
  readonly getActiveSpaceId?: () => string;
}

/** Reactive channel state, drawer, CRUD overlays, and URL/breadcrumb sync bound to `swarm.feed`. */
export interface FeedChannelsBinding {
  readonly registered: ReadonlySignal<readonly PluginChannelDescriptor[]>;
  readonly userChannels: ReadonlySignal<readonly UserChannelDescriptor[]>;
  readonly visible: ReadonlySignal<readonly ChatChannelItem[]>;
  readonly active: ReadonlySignal<string>;
  /** True while `main` (before first channel snapshot/cache) or a requested channel awaits Store channel hydration. */
  readonly resolving: ReadonlySignal<boolean>;
  readonly routedAbout: ReadonlySignal<ReadonlyMap<string, string>>;
  filter(messages: readonly GraphMessage[]): readonly GraphMessage[];
  emptyDescription(channelId: string): string;
  resolveSend(replyTo: string | null, explicitChannel: string | null): string;
  syncUnread(
    graph: {
      readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
      readonly headSeq: number;
      readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
    },
    complete: boolean,
    watermark: number | null,
    selfId: string,
    atBottom?: boolean,
  ): void;
  start(
    getMessagesById: (track: boolean) => ReadonlyMap<string, GraphMessage>,
    readBgUnread?: () => readonly [
      {
        readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
        readonly headSeq: number;
        readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
      },
      boolean,
      number | null,
      string,
    ],
  ): void;
}

/** Wires channel query, overlay sync, drawer, CRUD, URL fallback, and breadcrumb for `swarm.feed`. */
export function bindFeedChannels(opts: BindFeedChannelsOpts): FeedChannelsBinding {
  const { doc, host, ctx, bus, paramsSig, inChatSig, activeThreadSig, taskQuery } = opts;
  const sig = ctx.signal;
  const chQuery = queryNodes(ctx.state, undefined, sig, CHANNEL_QUERY_TAGS);
  const requested = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'channel', ''));
  const nodes = computed(() => mergeChannelNodes(chQuery.value.items, bus.channelOverlay.value));
  const registered = computed(() => projectPluginChannels(nodes.value, bus.disabledPlugins.value));
  const userChannels = computed(() => projectUserChannels(nodes.value));
  const visible = computed(() => {
    const mc = opts.multiChannels?.value;
    return mc && mc.length > 0 ? mc : buildVisibleChannels(registered.value, userChannels.value);
  });
  const active = computed(() => {
    const req = requested.value;
    const vis = visible.value;
    const norm = normalizeChannelParam(req);
    if (norm && vis.some((c) => c.id === norm)) return norm;
    if (opts.multiChannels?.value.length && !norm) return '';
    return resolveActiveChannel(req, vis);
  });
  let chSeen = false;
  const resolving = computed(() => {
    const comp = chQuery.value.completeness;
    const done = comp === 'complete' || comp === 'stale-offline';
    if (done) chSeen = true;
    const reqNorm = normalizeChannelParam(requested.value);
    const isMain = !reqNorm || reqNorm === MAIN_CHANNEL;
    if (isMain ? (chSeen || nodes.value.length > 0) : active.value === reqNorm) return false;
    return !done;
  });
  const routedAbout = computed(() => buildRoutedAboutIndex(taskQuery.value.items, registered.value, userChannels.value));

  const obState = getSwarmOutboxState(bus);
  const api = opts.api ?? wrapChannelsApiWithOutbox(
    createChannelsApiClient({
      ...(opts.client && { client: opts.client }),
      getStoreId: () => { const s = paramsSig.peek()['store_id']; return opts.getStoreId?.().trim() || (typeof s === 'string' ? s.trim() : ''); },
    }),
    obState,
    channelRecordToNode,
  );

  const emptyMsgs: ReadonlyMap<string, GraphMessage> = new Map();
  let readMessages: (track: boolean) => ReadonlyMap<string, GraphMessage> = () => emptyMsgs;
  let prevUserChannels: Map<string, UserChannelDescriptor> | undefined;
  let prevMuteUsers: Map<string, UserChannelDescriptor> | undefined;
  let pendingRename: { readonly from: string; readonly to: string } | null = null;
  let menuActiveId = '';
  let openMenuId = '';
  let lastFallbackReq = '';

  const applyOverlay = (
    upsert: ChannelApiRecord | null,
    remove?: { readonly id: string; readonly version?: number; readonly updatedAt?: number },
  ): void => {
    const cur = bus.channelOverlay.peek();
    const upserts = new Map(cur.upserts);
    const deletes = new Map(cur.deletes);
    if (remove) {
      const nid = `${CHANNEL_TAG_PREFIX}${remove.id}`;
      upserts.delete(nid);
      deletes.set(nid, { version: remove.version ?? 1, updatedAt: remove.updatedAt ?? 0 });
    }
    if (upsert) {
      const node = channelRecordToNode(upsert);
      if (node) {
        deletes.delete(node.id);
        upserts.set(node.id, node);
      }
    }
    const cq = chQuery.peek();
    const nextOverlay = reconcileChannelOverlay(
      cq.items,
      { upserts, deletes },
      cq.completeness === 'complete',
    );
    if (nextOverlay !== cur) bus.channelOverlay.value = nextOverlay;
  };

  const mutes = acquireChannelMuteStore(bus);
  const syncMutes = (cq: QueryResult<NodeRecord>, users: readonly UserChannelDescriptor[]): void => {
    if (cq.completeness !== 'complete') return;
    if (!cq.hasMore) mutes.reconcile(users, (id) => resolveRenamedChannelTarget(id, prevMuteUsers, users), prevMuteUsers);
    prevMuteUsers = new Map(users.map((uc) => [uc.id, uc]));
  };
  const bgOwner: BoundaryOwner = {
    id: `swarm-unread:${ctx.owner?.id ?? 'feed'}`,
    onError: (err) => { if (ctx.owner) ctx.owner.onError(err); else throw err; },
  };
  const bgScope = createScope({ signal: sig, owner: bgOwner });
  const crudScope = createScope({ signal: sig, ...(ctx.owner ? { owner: ctx.owner } : {}) });
  let crud: ChannelCrudController | null = null;
  let crudP: Promise<ChannelCrudController | null> | null = null;
  let crudGen = 0;
  const makeCrud = (create: typeof import('./channel_crud.js').createChannelCrudController): ChannelCrudController => create(doc, sig, {
    api,
    getExistingIds: () => visible.peek().map((c) => c.id),
    getUnread: (channelId) => Math.max(list.getRawUnread(channelId), opts.getFeedUnread?.(channelId) ?? 0),
    isMuted: (channelId) => mutes.isMuted(channelId),
    isOffline: () => isSwarmSyncOffline(ctx.state.sync?.peek()),
    canRenameOffline: (channelId) => isUnsentQueuedChannel(obState, channelId),
    onMarkRead: (channel) => list.markRead(channel.id),
    onSetMuted: (channel, muted) => { mutes.setMuted(channel.id, muted); },
    getLocalCounts: (channelId) => {
      const reg = registered.peek();
      const users = userChannels.peek();
      const routed = routedAbout.peek();
      let messageCount = 0;
      for (const msg of readMessages(false).values()) {
        if (msg.pending || msg.status === 'failed') continue;
        if (resolveMessageChannel(msg, reg, routed, users) === channelId) messageCount += 1;
      }
      let taskCount = 0;
      for (const t of taskQuery.peek().items) {
        if (t.deleted) continue;
        const b = t.body && typeof t.body === 'object' && !Array.isArray(t.body) ? t.body : null;
        const bch = typeof b?.['channel'] === 'string' ? b['channel'] : undefined;
        if (resolveNodeChannel(t.tags, bch, reg, users) === channelId) taskCount += 1;
      }
      return { messageCount, taskCount, subscriptionCount: 0 };
    },
    onCreated: (rec) => {
      const targetId = normalizeChannelParam(rec.id) || rec.id.trim();
      batch(() => {
        applyOverlay(rec);
        const vis = visible.peek();
        if (bus.activeChannel.peek() !== targetId) bus.activeChannel.value = targetId;
        list.syncCrumb(targetId, vis);
        navigateSwarm(doc, bus, ctx, { view: 'chat', channel: targetId === MAIN_CHANNEL ? '' : targetId, thread: '' });
        opts.onChannelCreated?.(targetId, rec);
        list.update(vis, targetId, inChatSig.peek(), undefined, false);
        list.close('programmatic', false);
      });
      return () => {
        if (sig.aborted || !inChatSig.peek() || list.isOpen || active.peek() !== targetId) return;
        focusOmniboxInput(ctx, doc, sig);
      };
    },
    onUpdated: (payload, prev) => {
      const nextId = payload.channel.id;
      const renamed = nextId !== prev.id;
      const wasViewing = renamed && (
        active.peek() === prev.id || normalizeChannelParam(requested.peek()) === prev.id
      );
      if (wasViewing) pendingRename = { from: prev.id, to: nextId };
      batch(() => {
        if (renamed) mutes.rename(prev.id, nextId);
        applyOverlay(payload.channel, renamed ? prev : undefined);
      });
      if (wasViewing && bus.route.peek().channel !== nextId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', channel: nextId }, { replace: true });
      }
      if (renamed && list.isOpen) {
        queueMicrotask(() => { if (!sig.aborted) list.focusChannel(nextId); });
      }
    },
    onDeleted: (_payload, prev) => {
      const wasViewing = active.peek() === prev.id
        || normalizeChannelParam(requested.peek()) === prev.id;
      const sseAlreadyReset = !wasViewing && menuActiveId === prev.id && active.peek() === MAIN_CHANNEL;
      if (menuActiveId === prev.id) menuActiveId = '';
      if (pendingRename?.from === prev.id || pendingRename?.to === prev.id) pendingRename = null;
      prevUserChannels?.delete(prev.id);
      prevMuteUsers?.delete(prev.id);
      batch(() => {
        mutes.setMuted(prev.id, false);
        applyOverlay(null, prev);
      });
      if (wasViewing || sseAlreadyReset) {
        list.close('programmatic');
        if (wasViewing) {
          navigateSwarm(doc, bus, ctx, { view: 'chat', channel: '', thread: '' }, { replace: true });
        }
      } else if (list.isOpen) {
        queueMicrotask(() => { if (!sig.aborted) list.focusChannel(active.peek()); });
      }
    },
  });

  const ensureCrud = (): Promise<ChannelCrudController | null> => {
    if (crud) return Promise.resolve(crud);
    if (sig.aborted) return Promise.resolve(null);
    return crudP ?? (crudP = import('./channel_crud.js').then((m) => {
      if (sig.aborted) return null;
      crud = crudScope.run(() => makeCrud(m.createChannelCrudController));
      crud?.syncOffline();
      return crud;
    }, (err) => { crudP = null; throw err; }));
  };

  const flt = opts.filter;
  let flushBg: (() => void) | null = null;
  const makeList = (): ChannelListController => createChannelListController(doc, host, {
    signal: sig,
    bus,
    unreadTracker: createBusUnreadTracker(bus, ctx.state, sig),
    onBeforeMarkRead: () => flushBg?.(),
    ...(opts.getActiveSpaceId ? { getActiveSpaceId: opts.getActiveSpaceId } : {}),
    ...(opts.onChannelMarkedRead ? { onMarkRead: opts.onChannelMarkedRead } : {}),
    ...(opts.client ? { client: opts.client } : {}),
    ...(flt ? { unreadToggle: flt.unreadToggle } : {}),
    ...(obState ? { getPendingLabel: (id) => getChannelPendingLabel(obState, id) } : {}),
    onSelect: (nextId) => {
      batch(() => {
        list.syncCrumb(nextId, visible.peek());
        navigateSwarm(doc, bus, ctx, {
          view: 'chat',
          channel: nextId === MAIN_CHANNEL ? '' : nextId,
          thread: '',
        });
      });
    },
    onCreate: (trigger) => {
      const g = ++crudGen;
      if (crud) { crud.openCreate(trigger); return; }
      void ensureCrud().then((c) => { if (c && !sig.aborted && g === crudGen && inChatSig.peek()) c.openCreate(trigger); }, () => undefined);
    },
    onRowMenu: (anchor, channel) => {
      menuActiveId = active.peek() === channel.id ? channel.id : '';
      openMenuId = channel.id;
      const g = ++crudGen;
      if (crud) { crud.openRowMenu(anchor, channel); return; }
      void ensureCrud().then((c) => { if (c && !sig.aborted && g === crudGen && openMenuId === channel.id && inChatSig.peek()) c.openRowMenu(anchor, channel); }, () => undefined);
    },
    onClose: () => { openMenuId = ''; crudGen++; crud?.closeMenu(); },
  });
  const list = sig.aborted ? makeList() : bgScope.run(makeList);

  return {
    registered,
    userChannels,
    visible,
    active,
    resolving,
    routedAbout,
    filter: (messages) => {
      const act = active.value;
      const mc = opts.multiChannels?.value;
      if (mc && mc.length > 0) {
        if (!act) return messages;
        const item = mc.find((c) => c.id === act);
        const wantStore = item?.storeId ?? '';
        const wantRaw = item?.rawChannelId ?? act;
        return messages.filter((m) => {
          const mStore = (m as GraphMessage & { readonly storeId?: string }).storeId ?? '';
          if (wantStore && mStore && mStore !== wantStore) return false;
          return resolveMessageChannel(m, registered.value, routedAbout.value, userChannels.value) === wantRaw;
        });
      }
      return filterMessagesForChannel(
        messages, act, registered.value, routedAbout.value, userChannels.value,
      );
    },
    emptyDescription: (channelId) => {
      const item = visible.value.find((c) => c.id === channelId);
      return item?.source === 'user'
        ? (item.description || 'Send a message in the omnibox below to start the conversation.')
        : `Activity routed to ${channelId} will appear here.`;
    },
    resolveSend: (replyTo, explicitChannel) => resolveSendChannel({
      replyTo,
      explicitChannel,
      activeChannel: active.peek(),
      registered: registered.peek(),
      userChannels: userChannels.peek(),
      visible: visible.peek(),
      lookupMessage: (id) => readMessages(false).get(id),
      routedAboutIds: routedAbout.peek(),
    }),
    syncUnread: (graph, complete, watermark, selfId, atBottom) => {
      list.syncUnread(
        graph, complete, watermark, selfId, registered.peek(), routedAbout.peek(), atBottom, userChannels.peek(),
      );
    },
    start(getMessagesById, readBgUnread) {
      readMessages = getMessagesById;
      effect(() => {
        const cq = chQuery.value;
        const cur = bus.channelOverlay.peek();
        const next = reconcileChannelOverlay(cq.items, cur, cq.completeness === 'complete');
        if (next !== cur) bus.channelOverlay.value = next;
      }, { signal: sig, owner: bgOwner });

      if (readBgUnread) {
        const runBg = (): void => {
          if (inChatSig.value) return;
          const vis = visible.value;
          const reg = registered.value;
          const users = userChannels.value;
          const routed = routedAbout.value;
          const act = active.value;
          const openThread = Boolean(activeThreadSig.value.trim());
          const cq = chQuery.value;
          const ready = cq.completeness === 'complete' && !resolving.value;
          void flt?.waitingCountSig?.value;
          void flt?.waitingChannelSig?.value;
          const [graph, complete, wm, selfId] = readBgUnread();
          batch(() => {
            syncMutes(cq, users);
            list.update(vis, act, false, undefined, openThread, ready, true);
            list.syncUnread(graph, complete, wm, selfId, reg, routed, undefined, users);
          });
        };
        flushBg = () => untrack(runBg);
        effect(runBg, { signal: sig, owner: bgOwner });
      }

      effect(() => {
        void ctx.state.sync?.value.phase;
        crud?.syncOffline();
      }, { signal: sig, owner: ctx.owner });

      effect(() => {
        const vis = visible.value;
        if (obState && obState.outbox.value.length > 0) void isSwarmSyncOffline(obState.sync.value);
        const reg = registered.value;
        const users = userChannels.value;
        const req = requested.value;
        const reqNorm = normalizeChannelParam(req);
        const act = active.value;
        const openThreadId = activeThreadSig.value.trim();
        const cq = chQuery.value;
        const chComplete = cq.completeness === 'complete';

        const isResolving = resolving.value;
        if (!isResolving && bus.activeChannel.peek() !== act) bus.activeChannel.value = act;
        const inChat = inChatSig.value;
        if (!inChat) { crudGen++; crud?.closeAll(); }
        batch(() => {
          syncMutes(cq, users);
          list.update(vis, act, inChat, undefined, Boolean(openThreadId), chComplete && !isResolving);
        });
        if (openMenuId && !vis.some((c) => c.id === openMenuId)) {
          openMenuId = '';
          crud?.closeMenu();
        }

        if (pendingRename && (reqNorm !== pendingRename.from || !vis.some((c) => c.id === pendingRename!.to))) {
          pendingRename = null;
        }
        const trackThread = Boolean(openThreadId && (reg.length > 0 || users.length > 0));
        const fb = pendingRename
          ? { key: `${pendingRename.from}->${pendingRename.to}\0${openThreadId}`, patch: { channel: pendingRename.to } }
          : resolveHiddenChannelFallback(
            req, act, openThreadId, vis, reg,
            readMessages(trackThread),
            trackThread ? routedAbout.value : routedAbout.peek(),
            users,
            prevUserChannels,
          );
        if (chComplete) prevUserChannels = new Map(users.map((uc) => [uc.id, uc]));
        if (chComplete && fb) {
          if (fb.patch.channel) pendingRename = { from: reqNorm, to: fb.patch.channel };
          if (lastFallbackReq !== fb.key) {
            lastFallbackReq = fb.key;
            navigateSwarm(doc, bus, ctx, fb.patch, { replace: true });
          }
        } else if (!fb) {
          lastFallbackReq = '';
        }

        if (openThreadId || isResolving) {
          list.syncCrumb(null);
        } else if (inChat) {
          void flt?.shortcutsSig.value;
          void flt?.waitingCountSig?.value;
          void flt?.waitingChannelSig?.value;
          list.syncCrumb(act, vis);
        }
      }, { signal: sig, owner: ctx.owner });
    },
  };
}
