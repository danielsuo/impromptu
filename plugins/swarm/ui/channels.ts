// Generic plugin-contributed channel projection & slide-over `<imp-drawer>` channel panel.
// Renders strictly when > 1 channel is visible (zero DOM chrome in single-channel `main` mode).
// Zero hardcoded plugin names, zero I/O, zero `split(':')` on `imp::<plugin>` identifiers.

import {type ImpBadge, defineBadge} from '@imp/components/badge.js';
import '@imp/components/drawer.js';
import type {DrawerCloseReason, ImpDrawer} from '@imp/components/drawer.js';
import {type ImpRow, defineRow} from '@imp/components/row.js';
import {attachRovingFocus, getTopFocusLayer, isElementVisible} from '@imp/core/focus.js';
import {attachDrag, projectSnap} from '@imp/core/gesture.js';
import {getMotionScale} from '@imp/core/motion.js';
import type {NodeRecord} from '@imp/core/state.js';

import type {GraphMessage} from './graph.js';

/** Canonical default channel containing direct and legacy-folded chat conversations. */
export const MAIN_CHANNEL = 'main' as const;
/** Store tag marking declarative plugin-contributed `channel:imp::<plugin>` nodes. */
export const PLUGIN_CHANNEL_TAG = 'plugin_channel' as const;
/** Reserved namespace prefix for plugin-contributed channels (`imp::<plugin>`). */
export const PLUGIN_CHANNEL_PREFIX = 'imp::' as const;
/** Store tag prefix binding a node or message to a channel name. */
export const CHANNEL_TAG_PREFIX = 'channel:' as const;
/** Generic bubbling CustomEvent binding the host shell's root Chat title control to the channel drawer. */
export const CHAT_VIEW_ACTION_EVENT = 'imp-workbench-view-action' as const;

const PLUGIN_SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,58}$/;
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

/** Visible channel entry rendered by the collapsible Chat channel list. */
export interface ChatChannelItem {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly source: 'builtin' | 'plugin';
  readonly plugin?: string;
  readonly order: number;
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

/** Parses a Store `channel:imp::<plugin>` node tagged `plugin_channel` (fail-closed on non-bool flags). */
export function parsePluginChannelNode(node: NodeRecord): PluginChannelDescriptor | null {
  if (node.deleted || !node.tags.includes(PLUGIN_CHANNEL_TAG)) return null;
  const b = node.body;
  if (!b || typeof b !== 'object' || Array.isArray(b)) return null;
  const rawName = typeof b['name'] === 'string' && b['name'].trim() ? b['name'] : node.id;
  const id = normalizeChannelParam(rawName);
  if (!isValidPluginChannelId(id)) return null;
  const expectedSlug = id.slice(PLUGIN_CHANNEL_PREFIX.length);
  const plugin = typeof b['plugin'] === 'string' ? b['plugin'].trim().toLowerCase() : '';
  if (!plugin || plugin !== expectedSlug) return null;
  if (b['source'] !== undefined && b['source'] !== 'plugin') return null;

  // Fail closed when visibility/enablement fields are present with non-boolean values.
  const enabled = b['enabled'] === true;
  const showInChat = b['show_in_chat'] === undefined ? true : b['show_in_chat'] === true;
  const visible = b['visible'] === undefined
    ? (enabled && showInChat)
    : (b['visible'] === true && enabled && showInChat);

  const label = typeof b['label'] === 'string' && b['label'].trim() ? b['label'].trim() : id;
  const description = typeof b['description'] === 'string' ? b['description'].trim() : '';
  const routeAboutTags: string[] = [];
  if (Array.isArray(b['route_about_tags'])) {
    for (const item of b['route_about_tags']) {
      if (typeof item !== 'string') continue;
      const clean = item.trim().toLowerCase();
      if (clean && !routeAboutTags.includes(clean)) routeAboutTags.push(clean);
    }
  }
  const order = typeof b['order'] === 'number' && Number.isFinite(b['order']) ? b['order'] : 100;
  return Object.freeze({
    id,
    label,
    description,
    plugin,
    enabled,
    showInChat,
    visible,
    routeAboutTags: Object.freeze(routeAboutTags),
    order,
  });
}

/** Projects all registered plugin channels (including hidden ones for `main` isolation). */
export function projectPluginChannels(nodes: readonly NodeRecord[]): readonly PluginChannelDescriptor[] {
  if (nodes.length === 0) return [];
  const byId = new Map<string, PluginChannelDescriptor>();
  for (const node of nodes) {
    const parsed = parsePluginChannelNode(node);
    if (parsed) byId.set(parsed.id, parsed);
  }
  if (byId.size === 0) return [];
  return Object.freeze(
    [...byId.values()].sort((a, b) => (a.order - b.order) || a.id.localeCompare(b.id)),
  );
}

/** Returns `['main', ...visible plugin channels]`; legacy/unregistered names never create channels. */
export function buildVisibleChannels(
  registered: readonly PluginChannelDescriptor[],
): readonly ChatChannelItem[] {
  const extras: ChatChannelItem[] = [];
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
): ReadonlyMap<string, string> {
  const out = new Map<string, string>();
  if (nodes.length === 0 || !registered.some((rc) => rc.routeAboutTags.length > 0)) return out;
  for (const node of nodes) {
    if (node.deleted) continue;
    const matchesAnyRoute = registered.some((rc) => rc.routeAboutTags.some((tag) => node.tags.includes(tag)));
    if (!matchesAnyRoute) continue;
    const body = node.body && typeof node.body === 'object' && !Array.isArray(node.body)
      ? node.body
      : null;
    const bodyCh = typeof body?.['channel'] === 'string' ? body['channel'] : undefined;
    const explicit = resolveNodePluginChannel(node.tags, bodyCh, registered);
    if (explicit) {
      out.set(node.id, explicit);
      continue;
    }
    for (const rc of registered) {
      if (rc.enabled && rc.routeAboutTags.some((tag) => node.tags.includes(tag))) {
        out.set(node.id, rc.id);
        break;
      }
    }
  }
  return out;
}

/**
 * Resolves an explicit registered plugin channel from `channel:*` tags or `body.channel`,
 * including currently hidden channels so hidden plugin-channel traffic never leaks into `main`.
 */
export function resolveNodePluginChannel(
  tags: readonly string[],
  bodyChannel: string | undefined,
  registered: readonly PluginChannelDescriptor[],
): string | null {
  if (registered.length === 0) return null;
  for (const raw of tags) {
    if (!raw.startsWith(CHANNEL_TAG_PREFIX)) continue;
    const name = normalizeChannelParam(raw);
    if (registered.some((rc) => rc.id === name)) return name;
  }
  if (bodyChannel) {
    const name = normalizeChannelParam(bodyChannel);
    if (registered.some((rc) => rc.id === name)) return name;
  }
  return null;
}

/** Resolves a projected message's owning channel (`imp::<plugin>` or `main`). */
export function resolveMessageChannel(
  msg: Pick<GraphMessage, 'tags' | 'channel' | 'about'>,
  registered: readonly PluginChannelDescriptor[],
  routedAboutIds?: ReadonlyMap<string, string>,
): string {
  if (registered.length === 0) return MAIN_CHANNEL;
  const direct = resolveNodePluginChannel(msg.tags, msg.channel, registered);
  if (direct) return direct;
  if (routedAboutIds && routedAboutIds.size > 0) {
    for (const ref of msg.about) {
      const hit = routedAboutIds.get(ref);
      if (hit) return hit;
    }
  }
  return MAIN_CHANNEL;
}

/** Filters root messages to `activeChannel` (zero-copy fast path when no plugin channel is registered). */
export function filterMessagesForChannel(
  messages: readonly GraphMessage[],
  activeChannel: string,
  registered: readonly PluginChannelDescriptor[],
  routedAboutIds?: ReadonlyMap<string, string>,
): readonly GraphMessage[] {
  if (registered.length === 0) return messages;
  return messages.filter((m) => resolveMessageChannel(m, registered, routedAboutIds) === activeChannel);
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
  readonly visible: readonly ChatChannelItem[];
  readonly lookupMessage?: (id: string) => Pick<GraphMessage, 'tags' | 'channel' | 'about' | 'rootId'> | undefined;
  readonly routedAboutIds?: ReadonlyMap<string, string>;
}): string {
  if (opts.replyTo && opts.lookupMessage) {
    const parent = opts.lookupMessage(opts.replyTo);
    const anchor = parent?.rootId ? (opts.lookupMessage(parent.rootId) ?? parent) : parent;
    if (anchor) {
      return resolveMessageChannel(anchor, opts.registered, opts.routedAboutIds);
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
  let lastWatermark: number | null = null;
  const seenByChannel = new Map<string, number>();

  return {
    update(snapshot, visible, activeChannel, inChat) {
      if (visible.length <= 1) return EMPTY_UNREAD;
      const wm = typeof snapshot.watermark === 'number' && Number.isFinite(snapshot.watermark)
        ? snapshot.watermark
        : null;
      if (!hydrated) {
        if (!snapshot.complete && wm === null) return EMPTY_UNREAD;
        hydrated = true;
        baselineSeq = wm ?? snapshot.headSeq;
        lastWatermark = wm;
      } else if (wm !== null) {
        if (lastWatermark === null || wm > lastWatermark) {
          if (wm > baselineSeq) baselineSeq = wm;
          for (const [id, seq] of seenByChannel) {
            if (seq < wm) seenByChannel.set(id, wm);
          }
        }
        lastWatermark = wm;
      }

      const visibleIds = new Set<string>();
      for (const c of visible) visibleIds.add(c.id);
      if (seenByChannel.size > MAX_SEEN_CHANNELS) {
        for (const id of seenByChannel.keys()) {
          if (!visibleIds.has(id)) seenByChannel.delete(id);
        }
      }

      const counts = new Map<string, number>();
      const selfLower = snapshot.selfId.trim().toLowerCase();
      const trackActive = inChat && visibleIds.has(activeChannel);
      let activeMax = seenByChannel.get(activeChannel) ?? baselineSeq;
      for (const msg of snapshot.messagesById.values()) {
        if (msg.pending || msg.status === 'failed') continue;
        let ch = resolveNodePluginChannel(msg.tags, msg.channel, snapshot.registered);
        if (!ch) {
          const anchor = msg.rootId && msg.rootId !== msg.id
            ? (snapshot.messagesById.get(msg.rootId) ?? msg)
            : msg;
          ch = resolveMessageChannel(anchor, snapshot.registered, snapshot.routedAboutIds);
        }
        if (!visibleIds.has(ch)) continue;
        if (trackActive && ch === activeChannel) {
          if (msg.seq > activeMax) activeMax = msg.seq;
          continue;
        }
        if (selfLower && msg.author.toLowerCase() === selfLower) continue;
        const seen = seenByChannel.get(ch) ?? baselineSeq;
        if (msg.seq > seen) counts.set(ch, (counts.get(ch) ?? 0) + 1);
      }
      if (trackActive) seenByChannel.set(activeChannel, activeMax);
      return counts.size > 0 ? counts : EMPTY_UNREAD;
    },
  };
}

/** Resolves a route fallback patch when the requested channel or open thread belongs to a hidden channel. */
export function resolveHiddenChannelFallback(
  requested: string,
  activeChannel: string,
  openThreadId: string,
  visible: readonly ChatChannelItem[],
  registered: readonly PluginChannelDescriptor[],
  messagesById: ReadonlyMap<string, Pick<GraphMessage, 'tags' | 'channel' | 'about' | 'rootId'>>,
  routedAboutIds?: ReadonlyMap<string, string>,
): { readonly key: string; readonly patch: { readonly channel?: ''; readonly thread?: '' } } | null {
  const reqNorm = normalizeChannelParam(requested);
  const openMsg = openThreadId ? messagesById.get(openThreadId) : undefined;
  const openRoot = openMsg?.rootId ? (messagesById.get(openMsg.rootId) ?? openMsg) : openMsg;
  const openRootChannel = openRoot
    ? resolveMessageChannel(openRoot, registered, routedAboutIds)
    : MAIN_CHANNEL;
  const openThreadHidden = Boolean(
    openThreadId
    && openRoot
    && openRootChannel !== MAIN_CHANNEL
    && !visible.some((c) => c.id === openRootChannel),
  );
  const reqHidden = Boolean(reqNorm && reqNorm !== activeChannel);
  if (!reqHidden && !openThreadHidden) return null;
  const closeThread = Boolean(
    openThreadHidden || (reqHidden && openThreadId && (!openRoot || openRootChannel !== MAIN_CHANNEL)),
  );
  return {
    key: `${reqNorm}\0${openThreadId}`,
    patch: { ...(reqHidden ? { channel: '' as const } : {}), ...(closeThread ? { thread: '' as const } : {}) },
  };
}

/** Generic metadata published via `imp-workbench-view-action` for the top-left Chat trigger. */
export interface ChannelViewActionMeta {
  readonly hasPopup: 'dialog';
  readonly expanded: boolean;
  readonly controls: string;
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
    controls: drawerId,
    ariaLabel,
    title,
    indicator: unread > 0 && !isOpen,
    indicatorCount: unread,
    focusKey: 'swarm-channel-trigger' as const,
  });
}

/** Handle for updating or inspecting the slide-over `<imp-drawer>` channel panel and its host trigger. */
export interface ChannelListController {
  update(channels: readonly ChatChannelItem[], activeChannel: string, inChat?: boolean): void;
  syncUnread(
    graph: { readonly messagesById: ReadonlyMap<string, ChannelActivityMessage>; readonly headSeq: number },
    complete: boolean,
    watermark: number | null,
    selfId: string,
    registered: readonly PluginChannelDescriptor[],
    routedAboutIds?: ReadonlyMap<string, string>,
  ): void;
  open(trigger?: HTMLElement): void;
  close(reason?: DrawerCloseReason): void;
  toggle(trigger?: HTMLElement): void;
  readonly isOpen: boolean;
  readonly element: HTMLElement | null;
  readonly drawerElement: HTMLElement | null;
}

interface ChannelRowEntry {
  readonly row: ImpRow;
  readonly trailing: HTMLSpanElement;
  readonly badge: ImpBadge;
  label: string;
  description: string;
  active: boolean;
  unread: number;
  ariaLabel: string;
}

interface ChannelGroupEntry {
  readonly wrap: HTMLDivElement;
  readonly items: HTMLDivElement;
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

/**
 * Mounts a leading-edge modal `<imp-drawer side="start" size="sm">` channel panel strictly when
 * `channels.length > 1` and binds the host shell's top-left `Chat` control via the generic bubbling
 * `imp-workbench-view-action` event (zero inline feed row, zero cross-plugin imports). Detaches the
 * drawer and clears the host action cleanly (releasing scrim, focus scope, and scroll lock) when
 * collapsed back to single-channel `main`. Reconciles channel rows in place by ID so live SSE
 * updates preserve open state, DOM identity, focus, and scroll position.
 */
export function createChannelListController(
  doc: Document,
  host: HTMLElement,
  opts: {
    readonly onSelect: (channelId: string) => void;
    readonly signal: AbortSignal;
    readonly drawerHost?: HTMLElement;
  },
): ChannelListController {
  let externalTrigger: HTMLElement | null = null;
  let drawer: ImpDrawer | null = null;
  let nav: HTMLElement | null = null;
  let builtinGroup: ChannelGroupEntry | null = null;
  let pluginGroup: ChannelGroupEntry | null = null;
  const rowsById = new Map<string, ChannelRowEntry>();
  const unreadTracker = createChannelUnreadTracker();

  let lastChannels: readonly ChatChannelItem[] = MAIN_ONLY_LIST;
  let lastActive: string = MAIN_CHANNEL;
  let lastInChat = true;
  let lastActivity: ChannelActivitySnapshot | null = null;
  let lastUnread: ReadonlyMap<string, number> = EMPTY_UNREAD;
  let lastActionSig = '';
  let actionPublished = false;
  let restoreFocusOnClose = true;
  let suppressSelect = false;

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

  const focusActiveRow = (): void => {
    if (!drawer?.open) return;
    const target = rowsById.get(lastActive)?.row
      ?? (lastChannels[0] ? rowsById.get(lastChannels[0].id)?.row : undefined);
    if (!target) return;
    for (const entry of rowsById.values()) {
      const want = entry.row === target ? '0' : '-1';
      if (entry.row.getAttribute('tabindex') !== want) entry.row.setAttribute('tabindex', want);
    }
    target.focus({ preventScroll: true });
    target.scrollIntoView?.({ block: 'nearest' });
  };

  const openDrawer = (triggerEl?: HTMLElement): void => {
    if (opts.signal.aborted || !drawer || !drawer.isConnected || !lastInChat) return;
    if (drawer.open) return;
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
    if (!drawer || opts.signal.aborted) return;
    const activeItem = lastChannels.find((c) => c.id === lastActive) ?? lastChannels[0] ?? MAIN_CHANNEL_ITEM;
    const meta = buildChannelViewActionMeta(activeItem, drawer.id, Boolean(drawer.open), countOtherUnread());
    const sig = `${meta.controls}\0${meta.expanded ? 1 : 0}\0${meta.indicator ? 1 : 0}\0${meta.indicatorCount}\0${meta.ariaLabel}\0${meta.title}`;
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
    const wrap = doc.createElement('div');
    wrap.className = 'swarm-channel-group';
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
    const items = doc.createElement('div');
    items.className = 'swarm-channel-group';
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

    return { row, trailing, badge, label: '', description: '', active: false, unread: -1, ariaLabel: '' };
  };

  const syncRowEntry = (entry: ChannelRowEntry, item: ChatChannelItem, isActive: boolean, unread: number): void => {
    const metaChanged = entry.label !== item.label || entry.description !== item.description;
    if (entry.label !== item.label) {
      entry.label = item.label;
      entry.row.title = item.label;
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
      if (cur !== entry.row) {
        group.items.insertBefore(entry.row, cur);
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
      if (ae && (ae === entry.row || entry.row.contains(ae))) removedFocused = true;
      entry.row.remove();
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
      defineBadge(); defineRow();
      const idNum = ++channelPanelSeq;
      const drwId = `swarm-ch-drawer-${idNum}`;

      const d = doc.createElement('imp-drawer') as ImpDrawer;
      d.id = drwId;
      d.className = 'swarm-channel-drawer';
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
        syncTrigger();
        if (isOpen) {
          clearTranslate();
          focusActiveRow();
          return;
        }
        const anims = typeof d.getAnimations === 'function' ? d.getAnimations() : [];
        if (anims.length === 0) {
          clearTranslate();
        } else {
          void Promise.allSettled(anims.map((a) => a.finished)).then(() => {
            if (!d.open) clearTranslate();
          });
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
    }
  };

  const detach = (): void => {
    if (drawer) {
      restoreFocusOnClose = false;
      if (drawer.open) drawer.open = false;
      clearTranslate();
      drawer.hidden = true;
      drawer.removeAttribute('data-anchor-owner');
      if (drawer.parentNode) drawer.remove();
      restoreFocusOnClose = true;
    }
    externalTrigger = null;
    lastActionSig = '';
    if (actionPublished) {
      actionPublished = false;
      host.dispatchEvent(new CustomEvent(CHAT_VIEW_ACTION_EVENT, {
        bubbles: true,
        detail: { view: 'chat', signal: opts.signal, action: null },
      }));
    }
    lastChannels = MAIN_ONLY_LIST;
    lastActive = MAIN_CHANNEL;
    lastUnread = EMPTY_UNREAD;
  };

  const refreshUnread = (): void => {
    if (!lastActivity) return;
    if (lastChannels.length > 1 && lastActivity.registered.length === 0) return;
    lastUnread = unreadTracker.update(lastActivity, lastChannels, lastActive, lastInChat);
  };

  opts.signal.addEventListener('abort', detach, { once: true });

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
    update(channels, activeChannel, inChat = true) {
      lastInChat = inChat;
      if (opts.signal.aborted || channels.length <= 1) {
        detach();
        return;
      }
      if (!inChat && drawer?.open) {
        closeDrawer('programmatic', undefined, false);
      }
      ensureMounted();
      lastChannels = channels;
      lastActive = resolveActiveChannel(activeChannel, channels);
      refreshUnread();
      reconcileRows();
      syncTrigger();
    },
    syncUnread(graph, complete, watermark, selfId, registered, routedAboutIds) {
      if (opts.signal.aborted) return;
      lastActivity = {
        messagesById: graph.messagesById,
        headSeq: graph.headSeq,
        complete,
        watermark,
        selfId,
        registered,
        ...(routedAboutIds ? { routedAboutIds } : {}),
      };
      if (lastChannels.length <= 1 || !drawer?.parentNode) return;
      refreshUnread();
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
