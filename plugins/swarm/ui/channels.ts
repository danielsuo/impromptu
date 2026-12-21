// Channel projection (builtin, user, plugin) & slide-over `<imp-drawer>` panel.
// Zero hardcoded plugin names, zero I/O, zero `split(':')` on `imp::<plugin>` IDs.

import {type ImpBadge, defineBadge} from '@imp/components/badge.js';
import {type ImpButton, defineButton} from '@imp/components/button.js';
import '@imp/components/drawer.js';
import type {DrawerCloseReason, ImpDrawer} from '@imp/components/drawer.js';
import {type ImpIcon, defineIcon} from '@imp/components/icon.js';
import {type ImpRow, defineRow} from '@imp/components/row.js';
import {type ImpStack, defineStack} from '@imp/components/stack.js';
import {attachRovingFocus, getTopFocusLayer, isElementVisible} from '@imp/core/focus.js';
import {attachDrag, projectSnap} from '@imp/core/gesture.js';
import {getMotionScale} from '@imp/core/motion.js';
import type {NodeRecord} from '@imp/core/state.js';

import type {GraphMessage} from './graph.js';

/** Default channel. */
export const MAIN_CHANNEL = 'main' as const;
/** Tag for plugin-contributed channel nodes. */
export const PLUGIN_CHANNEL_TAG = 'plugin_channel' as const;
/** Tag for user-created channel nodes. */
export const USER_CHANNEL_TAG = 'user_channel' as const;
/** Shared `anyTags` filter for channel directory nodes. */
export const CHANNEL_QUERY_TAGS: readonly string[] = Object.freeze([PLUGIN_CHANNEL_TAG, USER_CHANNEL_TAG]);
/** Reserved prefix for plugin channels. */
export const PLUGIN_CHANNEL_PREFIX = 'imp::' as const;
/** Tag prefix binding a node to a channel. */
export const CHANNEL_TAG_PREFIX = 'channel:' as const;
/** Event binding the host Chat title control to the drawer. */
export const CHAT_VIEW_ACTION_EVENT = 'imp-workbench-view-action' as const;
/** Event publishing active Chat unread count to the host. */
export const CHAT_VIEW_UNREAD_EVENT = 'imp-workbench-view-unread' as const;
/** Event emitted by the host to mark the active Chat channel read. */
export const CHAT_MARK_READ_EVENT = 'imp-workbench-mark-read' as const;

const PLUGIN_SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,58}$/;
const USER_CHANNEL_RE = /^[a-z0-9](?:[a-z0-9_-]*[a-z0-9])?$/;
const MAX_CHANNEL_LEN = 64;

/** Validated Store projection of a plugin-contributed `imp::<plugin>` channel. */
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

/** Validated Store projection of a user-created `channel:<name>` node. */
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

/** Visible channel entry rendered by the collapsible Chat channel list. */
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
}

/** Breadcrumb tail segment emitted via `imp-workbench-detail` for Chat routes. */
export interface ChatBreadcrumbSegment {
  readonly label: string;
  readonly meta?: string;
  readonly patch?: Readonly<{ readonly channel?: string; readonly thread?: string }>;
}

const MAIN_CHANNEL_ITEM: ChatChannelItem = Object.freeze({
  id: MAIN_CHANNEL,
  label: MAIN_CHANNEL,
  description: 'Direct and team conversations.',
  source: 'builtin',
  order: 0,
});

const MAIN_ONLY_LIST: readonly ChatChannelItem[] = Object.freeze([MAIN_CHANNEL_ITEM]);

/** Strips a single leading `channel:` or `#` prefix without splitting on `::` namespaces. */
export function normalizeChannelParam(raw: string | null | undefined): string {
  if (typeof raw !== 'string') return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const lower = trimmed.toLowerCase();
  if (lower.startsWith(CHANNEL_TAG_PREFIX)) {
    return lower.slice(CHANNEL_TAG_PREFIX.length).trim();
  }
  if (lower.startsWith('#')) {
    return lower.slice(1).trim();
  }
  return lower;
}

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

/** Parses a `channel:imp::<plugin>` node (fail-closed on non-boolean flags). */
export function parsePluginChannelNode(node: NodeRecord): PluginChannelDescriptor | null {
  const b = node.body;
  if (node.deleted || !node.tags.includes(PLUGIN_CHANNEL_TAG) || !isObj(b)) return null;
  const id = normalizeChannelParam(trimStr(b['name']) || node.id);
  if (!isValidPluginChannelId(id)) return null;
  const plugin = trimStr(b['plugin']).toLowerCase();
  if (!plugin || plugin !== id.slice(PLUGIN_CHANNEL_PREFIX.length)) return null;
  if (b['source'] !== undefined && b['source'] !== 'plugin') return null;
  const enabled = b['enabled'] === true;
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
export function projectPluginChannels(nodes: readonly NodeRecord[]): readonly PluginChannelDescriptor[] {
  return projectBy(nodes, parsePluginChannelNode, (a, b) => (a.order - b.order) || a.id.localeCompare(b.id));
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

/**
 * Maps non-deleted subject node IDs (e.g. tasks) matching `routeAboutTags` to their owning plugin
 * channel. Already-tagged subjects stay mapped even while the plugin is disabled (isolating
 * historical traffic from `main`), while untagged/`main` subjects only route when `rc.enabled`.
 */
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
    const body = node.body && typeof node.body === 'object' && !Array.isArray(node.body)
      ? node.body
      : null;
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

/** Builds `imp-workbench-detail` breadcrumb tail segments for Chat (channel + optional thread). */
export function buildChatBreadcrumbSegments(
  activeChannel: string,
  visibleCount: number,
  thread?: { readonly label: string; readonly meta?: string } | null,
  channelLabel?: string,
): readonly ChatBreadcrumbSegment[] {
  const ch = normalizeChannelParam(activeChannel) || MAIN_CHANNEL;
  const chLabel = (channelLabel ?? '').trim() || ch;
  const threadSeg: ChatBreadcrumbSegment | null = thread && thread.label.trim()
    ? { label: thread.label.trim(), ...(thread.meta ? { meta: thread.meta } : {}) }
    : null;
  if (visibleCount > 1) {
    if (!threadSeg) return Object.freeze([{ label: chLabel }]);
    return Object.freeze([
      { label: chLabel, patch: { channel: ch === MAIN_CHANNEL ? '' : ch, thread: '' } },
      threadSeg,
    ]);
  }
  return threadSeg ? Object.freeze([threadSeg]) : Object.freeze([]);
}

/** Resolves the outbound channel for `swarm.message.send` (thread parent wins, else explicit/active visible channel). */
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
    return resolveActiveChannel(opts.explicitChannel, opts.visible);
  }
  return resolveActiveChannel(opts.activeChannel, opts.visible);
}

/** Minimal message shape required for per-channel unread activity tracking. */
export type ChannelActivityMessage = Pick<
  GraphMessage,
  'id' | 'seq' | 'author' | 'pending' | 'tags' | 'channel' | 'about' | 'rootId'
> & { readonly status?: GraphMessage['status'] };

/** Snapshot passed to `ChannelUnreadTracker` / `ChannelListController.syncUnread`. */
export interface ChannelActivitySnapshot {
  readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>;
  readonly headSeq: number;
  readonly complete: boolean;
  readonly watermark: number | null;
  readonly selfId: string;
  readonly registered: readonly PluginChannelDescriptor[];
  readonly userChannels?: readonly UserChannelDescriptor[];
  readonly routedAboutIds?: ReadonlyMap<string, string>;
}

/** Stateful per-channel unread counter seeded from `lastReadSeq` or initial hydrated `headSeq`. */
export interface ChannelUnreadTracker {
  update(
    snapshot: ChannelActivitySnapshot,
    visible: readonly ChatChannelItem[],
    activeChannel: string,
    inChat: boolean,
  ): ReadonlyMap<string, number>;
}

const EMPTY_UNREAD: ReadonlyMap<string, number> = new Map();
const MAX_SEEN_CHANNELS = 256;
// Caps `<imp-drawer>`'s 230ms `spatial` spring (1.5x settle cap = 345ms) to <= 276ms (< 300ms)
// while preserving reduced-motion (`0`) and any lower user `--imp-motion-scale`.
const DRAWER_MOTION_SCALE_CAP = 0.8;
const SWIPE_DISMISS_PX = 48;
let channelPanelSeq = 0;

/** Formats an unread count for compact badges (`99+` cap). */
export function formatUnreadCount(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return '';
  return count > 99 ? '99+' : String(Math.floor(count));
}

/**
 * Tracks per-channel unread message counts (roots + thread replies, excluding pending, failed, & self).
 * Seeds its baseline from `watermark` when present, otherwise from `headSeq` on the first complete
 * snapshot so historical messages never flash as unread on first visit while live SSE arrivals do.
 */
export function createChannelUnreadTracker(): ChannelUnreadTracker {
  let hydrated = false;
  let baselineSeq = 0;
  let baselineHeadIds = new Set<string>();
  let wmFloor = -Infinity;
  let lastWatermark: number | null = null;
  const seenByChannel = new Map<string, number>();
  const seenHeadIdsByChannel = new Map<string, Set<string>>();

  return {
    update(snapshot, visible, activeChannel, inChat) {
      if (visible.length === 0) return EMPTY_UNREAD;
      const wm = typeof snapshot.watermark === 'number' && Number.isFinite(snapshot.watermark)
        ? snapshot.watermark
        : null;
      if (!hydrated) {
        if (!snapshot.complete && wm === null) return EMPTY_UNREAD;
        hydrated = true;
        baselineSeq = wm ?? snapshot.headSeq;
        lastWatermark = wm;
        if (wm !== null) {
          wmFloor = wm;
        } else {
          baselineHeadIds = new Set<string>();
          for (const msg of snapshot.messagesById.values()) {
            if (!msg.pending && msg.status !== 'failed' && msg.seq === baselineSeq) {
              baselineHeadIds.add(msg.id);
            }
          }
        }
      } else if (wm !== null) {
        if (lastWatermark === null || wm > lastWatermark) {
          if (wm > wmFloor) wmFloor = wm;
          if (wm > baselineSeq) {
            baselineSeq = wm;
            baselineHeadIds = new Set<string>();
          }
          for (const [id, seq] of seenByChannel) {
            if (seq < wm) {
              seenByChannel.set(id, wm);
              seenHeadIdsByChannel.delete(id);
            }
          }
        }
        lastWatermark = wm;
      }

      const visibleIds = new Set<string>();
      for (const c of visible) visibleIds.add(c.id);
      if (seenByChannel.size > MAX_SEEN_CHANNELS) {
        for (const id of seenByChannel.keys()) {
          if (!visibleIds.has(id)) {
            seenByChannel.delete(id);
            seenHeadIdsByChannel.delete(id);
          }
        }
      }

      const counts = new Map<string, number>();
      const selfLower = snapshot.selfId.trim().toLowerCase();
      const trackActive = inChat && visibleIds.has(activeChannel);
      let activeMax = seenByChannel.get(activeChannel) ?? baselineSeq;
      let activeHeadIds = trackActive
        ? (seenHeadIdsByChannel.get(activeChannel) ?? new Set<string>(activeMax === baselineSeq ? baselineHeadIds : []))
        : null;
      for (const msg of snapshot.messagesById.values()) {
        if (msg.pending || msg.status === 'failed') continue;
        let ch = resolveNodeChannel(msg.tags, msg.channel, snapshot.registered, snapshot.userChannels);
        if (!ch) {
          const anchor = msg.rootId && msg.rootId !== msg.id
            ? (snapshot.messagesById.get(msg.rootId) ?? msg)
            : msg;
          ch = resolveMessageChannel(anchor, snapshot.registered, snapshot.routedAboutIds, snapshot.userChannels);
        }
        if (!visibleIds.has(ch)) continue;
        if (trackActive && ch === activeChannel) {
          if (msg.seq > activeMax) {
            activeMax = msg.seq;
            activeHeadIds = new Set<string>([msg.id]);
          } else if (msg.seq === activeMax && activeHeadIds) {
            activeHeadIds.add(msg.id);
          }
          continue;
        }
        if (selfLower && msg.author.toLowerCase() === selfLower) continue;
        const seen = seenByChannel.get(ch) ?? baselineSeq;
        if (msg.seq > seen) {
          counts.set(ch, (counts.get(ch) ?? 0) + 1);
        } else if (msg.seq === seen && seen > wmFloor) {
          const headIds = seenHeadIdsByChannel.get(ch) ?? (seen === baselineSeq ? baselineHeadIds : undefined);
          if (!headIds?.has(msg.id)) counts.set(ch, (counts.get(ch) ?? 0) + 1);
        }
      }
      if (trackActive) {
        seenByChannel.set(activeChannel, activeMax);
        if (activeHeadIds) seenHeadIdsByChannel.set(activeChannel, activeHeadIds);
      }
      return counts.size > 0 ? counts : EMPTY_UNREAD;
    },
  };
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

/** Generic metadata published via `imp-workbench-view-action` for the top-left Chat trigger. */
export interface ChannelViewActionMeta {
  readonly hasPopup: 'dialog';
  readonly expanded: boolean;
  readonly controls?: string;
  readonly ariaLabel: string;
  readonly title: string;
  readonly indicator: boolean;
  readonly indicatorCount: number;
  readonly focusKey: 'swarm-channel-trigger';
}

/** Computes accessible label, tooltip, and unread indicator state for the top-left Chat drawer trigger. */
export function buildChannelViewActionMeta(
  activeItem: Pick<ChatChannelItem, 'label' | 'description'>,
  drawerId: string,
  isOpen: boolean,
  otherUnread: number,
): ChannelViewActionMeta {
  const unread = Number.isFinite(otherUnread) && otherUnread > 0 ? Math.floor(otherUnread) : 0;
  const verb = isOpen ? 'close channels' : 'open channels';
  const ariaLabel = unread > 0
    ? `Chat, channel ${activeItem.label}, ${unread} unread in other channels, ${verb}`
    : `Chat, channel ${activeItem.label}, ${verb}`;
  const title = activeItem.description
    ? `Channels · #${activeItem.label} — ${activeItem.description}`
    : `Channels · #${activeItem.label}`;
  return Object.freeze({
    hasPopup: 'dialog' as const,
    expanded: isOpen,
    ...(drawerId ? { controls: drawerId } : {}),
    ariaLabel,
    title,
    indicator: unread > 0 && !isOpen,
    indicatorCount: unread,
    focusKey: 'swarm-channel-trigger' as const,
  });
}

/** Handle for updating or inspecting the slide-over `<imp-drawer>` channel panel and its host trigger. */
export interface ChannelListController {
  update(
    channels: readonly ChatChannelItem[],
    activeChannel: string,
    inChat?: boolean,
    atBottom?: boolean,
    hasOpenThread?: boolean,
  ): void;
  syncUnread(
    graph: { readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>; readonly headSeq: number },
    complete: boolean,
    watermark: number | null,
    selfId: string,
    registered: readonly PluginChannelDescriptor[],
    routedAboutIds?: ReadonlyMap<string, string>,
    atBottom?: boolean,
    userChannels?: readonly UserChannelDescriptor[],
  ): void;
  open(trigger?: HTMLElement): void;
  close(reason?: DrawerCloseReason): void;
  toggle(trigger?: HTMLElement): void;
  focusChannel(channelId: string): void;
  readonly isOpen: boolean;
  readonly element: HTMLElement | null;
  readonly drawerElement: HTMLElement | null;
}

interface ChannelRowEntry {
  readonly container: HTMLElement;
  readonly row: ImpRow;
  readonly trailing: HTMLSpanElement;
  readonly badge: ImpBadge;
  readonly moreBtn: ImpButton | null;
  item: ChatChannelItem;
  label: string;
  description: string;
  active: boolean;
  unread: number;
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
    readonly getScroller?: () => HTMLElement | null;
  },
): ChannelListController {
  let externalTrigger: HTMLElement | null = null;
  let drawer: ImpDrawer | null = null;
  let addBtn: ImpButton | null = null;
  let nav: HTMLElement | null = null;
  let builtinGroup: ChannelGroupEntry | null = null;
  let pluginGroup: ChannelGroupEntry | null = null;
  const rowsById = new Map<string, ChannelRowEntry>();
  const unreadTracker = createChannelUnreadTracker();

  let lastChannels: readonly ChatChannelItem[] = MAIN_ONLY_LIST;
  let lastActive: string = MAIN_CHANNEL;
  let lastInChat = true;
  let lastAtBottom = true;
  let lastHasOpenThread = false;
  let lastActivity: ChannelActivitySnapshot | null = null;
  let lastUnread: ReadonlyMap<string, number> = EMPTY_UNREAD;
  let lastPublishedUnread = -1;
  let unreadPublished = false;
  let lastActionSig = '';
  let actionPublished = false;
  let restoreFocusOnClose = true;
  let suppressSelect = false;
  const canCreate = typeof opts.onCreate === 'function';
  const wantsTrigger = (): boolean =>
    lastChannels.length > 1 || (canCreate && !lastHasOpenThread);

  const clearTranslate = (): void => {
    if (drawer && drawer.style.translate) drawer.style.translate = '';
  };

  const countOtherUnread = (): number => {
    let total = 0;
    for (const [id, n] of lastUnread) {
      if (id !== lastActive && n > 0) total += n;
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
    drawer.close(reason, vel);
  };

  const toggleDrawer = (triggerEl?: HTMLElement): void => {
    if (triggerEl) {
      externalTrigger = triggerEl;
      syncAnchorOwner(triggerEl);
    }
    if (drawer?.open) closeDrawer('programmatic', undefined, true);
    else openDrawer(triggerEl);
  };

  const syncTrigger = (): void => {
    if (opts.signal.aborted || !wantsTrigger()) return;
    const activeItem = lastChannels.find((c) => c.id === lastActive) ?? lastChannels[0] ?? MAIN_CHANNEL_ITEM;
    const mountedId = drawer?.isConnected ? drawer.id : '';
    const isOpen = Boolean(drawer?.isConnected && drawer.open);
    const meta = buildChannelViewActionMeta(activeItem, mountedId, isOpen, countOtherUnread());
    const sig = `${meta.controls ?? ''}\0${meta.expanded ? 1 : 0}\0${meta.indicator ? 1 : 0}\0${meta.indicatorCount}\0${meta.ariaLabel}\0${meta.title}`;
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

    const hash = doc.createElement('span');
    hash.className = 'swarm-channel-hash';
    hash.dataset['slot'] = 'leading';
    hash.setAttribute('aria-hidden', 'true');
    hash.textContent = '#';

    const trailing = doc.createElement('span');
    trailing.dataset['slot'] = 'trailing';
    trailing.hidden = true;
    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.className = 'swarm-channel-badge';
    badge.tone = 'accent';
    badge.variant = 'solid';
    badge.size = 'sm';
    badge.setAttribute('aria-hidden', 'true');
    trailing.appendChild(badge);

    row.append(hash, trailing);
    row.addEventListener('imp-action', () => {
      if (suppressSelect || opts.signal.aborted) return;
      const next = row.dataset['channel'] ?? '';
      if (!next) return;
      closeDrawer('programmatic', undefined, true);
      if (next === lastActive) return;
      lastActive = next;
      opts.onSelect(next);
    }, { signal: opts.signal });

    let container: HTMLElement = row;
    let moreBtn: ImpButton | null = null;
    const entry: ChannelRowEntry = {
      container,
      row,
      trailing,
      badge,
      moreBtn,
      item,
      label: '',
      description: '',
      active: false,
      unread: -1,
      ariaLabel: '',
    };
    if (item.source === 'user' && opts.onRowMenu) {
      const wrap = doc.createElement('imp-stack') as ImpStack;
      wrap.className = 'swarm-channel-item';
      wrap.direction = 'row';
      wrap.align = 'center';
      wrap.gap = '0';
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.className = 'swarm-channel-more';
      btn.variant = 'ghost';
      btn.size = 'sm';
      btn.iconOnly = true;
      btn.dataset['action'] = 'channel-menu';
      btn.dataset['channelMenu'] = item.id;
      btn.setAttribute('aria-haspopup', 'menu');
      btn.setAttribute('aria-expanded', 'false');
      btn.setAttribute('aria-label', `Channel options for #${item.label}`);
      btn.title = `Channel options for #${item.label}`;
      const ico = doc.createElement('imp-icon') as ImpIcon;
      ico.name = 'more-horizontal';
      ico.size = 'sm';
      ico.setAttribute('aria-hidden', 'true');
      btn.appendChild(ico);
      btn.addEventListener('imp-action', () => {
        if (suppressSelect || opts.signal.aborted) return;
        opts.onRowMenu?.(btn, entry.item);
      }, { signal: opts.signal });
      wrap.append(row, btn);
      container = wrap;
      moreBtn = btn;
      (entry as { container: HTMLElement; moreBtn: ImpButton | null }).container = container;
      (entry as { container: HTMLElement; moreBtn: ImpButton | null }).moreBtn = moreBtn;
    }

    return entry;
  };

  const syncRowEntry = (entry: ChannelRowEntry, item: ChatChannelItem, isActive: boolean, unread: number): void => {
    entry.item = item;
    const metaChanged = entry.label !== item.label || entry.description !== item.description;
    if (entry.label !== item.label) {
      entry.label = item.label;
      entry.row.title = item.label;
      if (entry.moreBtn) {
        const lbl = `Channel options for #${item.label}`;
        entry.moreBtn.setAttribute('aria-label', lbl);
        entry.moreBtn.title = lbl;
      }
    }
    if (metaChanged) {
      entry.description = item.description;
      const titlePart = entry.row.querySelector<HTMLElement>('[data-part="title"]');
      if (titlePart) {
        titlePart.title = item.description ? `#${item.label} — ${item.description}` : `#${item.label}`;
      }
    }
    if (entry.active !== isActive) {
      entry.active = isActive;
      entry.row.selected = isActive;
      if (isActive) entry.row.setAttribute('aria-current', 'page');
      else entry.row.removeAttribute('aria-current');
    }
    if (entry.unread !== unread) {
      entry.unread = unread;
      entry.row.dataset['unread'] = String(unread);
      entry.row.toggleAttribute('data-has-unread', unread > 0);
      const text = formatUnreadCount(unread);
      if (entry.badge.textContent !== text) entry.badge.textContent = text;
      entry.trailing.hidden = unread <= 0;
    }
    // Keep label first (no leading `#`) so `attachRovingFocus` typeahead matches channel names.
    const aria = `${item.label}${unread > 0 ? `, ${unread} unread` : ''}${item.description ? ` — ${item.description}` : ''}`;
    if (entry.ariaLabel !== aria) {
      entry.ariaLabel = aria;
      entry.row.setAttribute('aria-label', aria);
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
      const isActive = item.id === lastActive;
      const unread = isActive ? 0 : (lastUnread.get(item.id) ?? 0);
      syncRowEntry(entry, item, isActive, unread);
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
      d.appendChild(listNav);

      attachRovingFocus(listNav, {
        selector: '.swarm-channel-row',
        orientation: 'vertical',
        loop: true,
        typeahead: true,
        signal: opts.signal,
      });

      d.addEventListener('imp-open-change', (ev: Event) => {
        const isOpen = Boolean((ev as CustomEvent<{ open?: boolean }>).detail?.open);
        if (!isOpen) opts.onClose?.();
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
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.className = 'swarm-channel-add';
      btn.variant = 'ghost';
      btn.size = 'sm';
      btn.iconOnly = true;
      btn.dataset['action'] = 'new-channel';
      btn.setAttribute('aria-label', 'New channel');
      btn.title = 'New channel';
      const ico = doc.createElement('imp-icon') as ImpIcon;
      ico.name = 'plus';
      ico.size = 'sm';
      ico.setAttribute('aria-hidden', 'true');
      btn.appendChild(ico);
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

  const isActiveRead = (): boolean => {
    if (!lastInChat) return false;
    if (lastAtBottom) return true;
    const sc = opts.getScroller?.();
    return Boolean(sc && sc.clientHeight > 0 && sc.scrollHeight - sc.clientHeight - sc.scrollTop <= 24);
  };

  const missingChannelMeta = (): boolean => (
    lastChannels.length > 1
    && lastActivity !== null
    && lastActivity.registered.length === 0
    && (lastActivity.userChannels?.length ?? 0) === 0
  );

  const refreshUnread = (): void => {
    if (!lastActivity || missingChannelMeta()) return;
    lastUnread = unreadTracker.update(lastActivity, lastChannels, lastActive, isActiveRead());
  };

  const publishUnread = (): void => {
    if (opts.signal.aborted || !lastActivity) return;
    const hasWm = typeof lastActivity.watermark === 'number' && Number.isFinite(lastActivity.watermark);
    if (!lastActivity.complete && !hasWm && !unreadPublished) return;
    const count = lastUnread.get(lastActive) ?? 0;
    if (count === lastPublishedUnread) return;
    lastPublishedUnread = count;
    unreadPublished = true;
    host.dispatchEvent(new CustomEvent(CHAT_VIEW_UNREAD_EVENT, {
      bubbles: true,
      detail: { view: 'chat', count, signal: opts.signal },
    }));
  };

  doc.addEventListener(CHAT_MARK_READ_EVENT, (ev) => {
    const d = (ev as CustomEvent<{ readonly view?: string } | null>).detail;
    if (opts.signal.aborted || !lastActivity || (d?.view && d.view !== 'chat')) return;
    if (missingChannelMeta()) return;
    lastUnread = unreadTracker.update(lastActivity, lastChannels, lastActive, true);
    publishUnread();
    if (lastChannels.length > 1 && drawer?.parentNode) {
      reconcileRows();
      syncTrigger();
    }
  }, { signal: opts.signal });

  opts.signal.addEventListener('abort', () => {
    detach();
    if (unreadPublished) {
      unreadPublished = false;
      lastPublishedUnread = -1;
      host.dispatchEvent(new CustomEvent(CHAT_VIEW_UNREAD_EVENT, {
        bubbles: true,
        detail: { view: 'chat', count: null, signal: opts.signal },
      }));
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
    close: (reason = 'programmatic') => closeDrawer(reason, undefined, true),
    toggle: toggleDrawer,
    focusChannel: focusRow,
    update(channels, activeChannel, inChat = true, atBottom, hasOpenThread = false) {
      const prevCount = lastChannels.length;
      lastInChat = inChat;
      if (atBottom !== undefined) lastAtBottom = atBottom;
      lastHasOpenThread = hasOpenThread;
      if (opts.signal.aborted) {
        detach();
        return;
      }
      lastChannels = channels.length > 0 ? channels : MAIN_ONLY_LIST;
      lastActive = resolveActiveChannel(activeChannel, lastChannels);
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
        if (prevCount > 1 || !inChat || !drawer?.open) {
          unmountDrawer(prevCount > 1 && inChat);
        } else {
          reconcileRows();
        }
        syncTrigger();
        return;
      }
      if (!inChat && drawer?.open) {
        closeDrawer('programmatic', undefined, false);
      }
      ensureMounted();
      refreshUnread();
      publishUnread();
      reconcileRows();
      syncTrigger();
    },
    syncUnread(graph, complete, watermark, selfId, registered, routedAboutIds, atBottom, userChannels) {
      if (opts.signal.aborted) return;
      if (atBottom !== undefined) lastAtBottom = atBottom;
      lastActivity = {
        messagesById: graph.messagesById,
        headSeq: graph.headSeq,
        complete,
        watermark,
        selfId,
        registered,
        ...(userChannels ? { userChannels } : {}),
        ...(routedAboutIds ? { routedAboutIds } : {}),
      };
      refreshUnread();
      publishUnread();
      if (lastChannels.length <= 1 || !drawer?.parentNode) return;
      reconcileRows();
      syncTrigger();
    },
  };
}

/**
 * Binds plain `Escape` to clear the active chat feed filter when no overlay layer is open.
 * Pressing `Escape` directly on `filterPill` clears the filter while keeping an open thread open;
 * otherwise an open thread takes precedence.
 */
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
    if (
      ev.key !== 'Escape' ||
      ev.defaultPrevented ||
      ev.isComposing ||
      ev.metaKey ||
      ev.ctrlKey ||
      ev.altKey ||
      ev.shiftKey
    ) {
      return;
    }
    const layer = getTopFocusLayer(doc);
    if (!opts.hasFilter() || (layer !== 'base' && layer !== 'pane')) return;
    if (ev.currentTarget !== filterPill && opts.hasOpenThread()) return;
    ev.preventDefault();
    opts.onClear();
  };
  filterPill.addEventListener('keydown', onKeyDown, { signal: opts.signal });
  doc.addEventListener('keydown', onKeyDown, { signal: opts.signal });
}
