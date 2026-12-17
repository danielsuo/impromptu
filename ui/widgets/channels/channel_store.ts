/**
 * @fileoverview Shared Store, SSE merge, `/api/feed` cursor pagination, optimistic
 * post/reply, and per-actor `read:<user>` adapter powering `channels`, `channel-feed`,
 * and `thread` widgets (zero DOM/scroll manipulation — pairs with `<imp-message-feed>`).
 */

import {propose, TwoWay} from '@imp/doors';
import {parseMentionsAndTags} from './channel_markdown';
import {
  displayChannel,
  isValidChannelName,
  normalizeChannelName,
  uploadPendingAttachments,
} from './channels_index';
import {channelsHost} from './types';

function I() {
  return channelsHost();
}

/** Default page size for paginated channel feeds. */
export const CHANNEL_PAGE_SIZE = 30;
/** Default page size for paginated thread reply feeds. */
export const THREAD_PAGE_SIZE = 50;
const FEED_API_TIMEOUT_MS = 8_000;
const MAX_READ_TAG_BATCH = 200;
const STRUCTURAL_REPLY_TAGS = new Set(['replies_to', 'parent']);

/** Construction Mode door registry for channel feed mutations. */
export const CHANNEL_DOORS = {
  createChannel: TwoWay<{ tag: string }, ApiResponse<{ error?: string }>>({
    id: 'channels.createChannel',
    label: 'Create channel',
    capabilities: ['store.write'],
    run: ({ tag }) =>
      I().api<{ error?: string }>('/api/tags', {
        skipStateRefresh: true,
        body: { tag },
      }),
  }),
  postMessage: TwoWay<
    { body: Record<string, unknown> },
    ApiResponse<{ node?: StoreNode; error?: string }>
  >({
    id: 'channels.postMessage',
    label: 'Post channel message',
    capabilities: ['store.write'],
    run: ({ body }) =>
      I().api<{ node?: StoreNode; error?: string }>('/api/node', {
        skipStateRefresh: true,
        body: { tags: ['post'], body },
      }),
  }),
  replyThread: TwoWay<
    { body: Record<string, unknown>; rootId: string },
    ApiResponse<{ node?: StoreNode; error?: string }>
  >({
    id: 'channels.replyThread',
    label: 'Reply in channel thread',
    capabilities: ['store.write'],
    run: ({ body, rootId }) =>
      I().api<{ node?: StoreNode; error?: string }>('/api/node', {
        skipStateRefresh: true,
        body: { tags: ['post'], body, edges: [`node:${rootId}`] },
      }),
  }),
  markRead: TwoWay<
    { nodeIds: string[]; tag: string; source?: string; storeId?: string },
    ApiResponse<{ ok?: boolean; updated_nodes?: number; error?: string }>
  >({
    id: 'channels.markRead',
    label: 'Mark channel posts read',
    capabilities: ['store.write'],
    run: ({ nodeIds, tag, storeId }) =>
      I().api<{ ok?: boolean; updated_nodes?: number; error?: string }>(
        storeId ? `/api/tags/apply?store_id=${encodeURIComponent(storeId)}` : '/api/tags/apply',
        {
          skipStateRefresh: true,
          body: { node_ids: nodeIds, add: [tag] },
        },
      ),
  }),
};

/** Keyset pagination cursor for upward feed history queries. */
export interface FeedCursor {
  before_ts: number;
  before_id: string;
}

/** Per-feed pagination, cursor, and in-flight refresh state. */
export interface FeedPageState {
  hasMore: boolean;
  nextCursor: FeedCursor | null;
  loadingOlder: boolean;
  hydrating: boolean;
  hydratedInitial: boolean;
  pagedOlder: boolean;
  hasRefreshGap: boolean;
  refreshing: boolean;
  windowCount: number;
  lastTotalCount: number;
  olderNodes: Map<string, StoreNode>;
  olderReplies: Map<string, StoreNode>;
  olderEdges: StoreEdge[];
  olderNodeTags: NodeTagLink[];
}

/** Parameters identifying a paginated channel or thread feed query. */
export interface FeedQueryTarget {
  feedKey: string;
  storeId?: string;
  channel?: string;
  threadRootId?: string;
  pageSize: number;
  onUpdated: () => void;
}

interface OptimisticPostEntry {
  tempId: string;
  storeId: string;
  node: StoreNode;
  channel: string;
  replyTo?: string;
  tags: string[];
  mentions: string[];
}

const pageStates = new Map<string, FeedPageState>();
const pinCallbacks = new Map<string, () => void>();

const optimisticEntries = new Map<string, OptimisticPostEntry>();
const optimisticInFlight = new Map<string, Promise<string | null>>();
const resolvedIdByTempId = new Map<string, string>();
const originTempIdByRealId = new Map<string, string>();
const optimisticAckedIds = new Set<string>();
let optimisticSeq = 0;

const hydratedArrivalKeys = new Set<string>();
const seenIdsByFeed = new Map<string, Set<string>>();
const newlyArrivedIds = new Set<string>();

const optimisticReadIdsByScope = new Map<string, Set<string>>();
const inFlightReadIdsByScope = new Map<string, Set<string>>();

/** Build the stable cache key for a channel feed. */
export function channelFeedKey(storeId: string | undefined, channel: string): string {
  return `${(storeId || 'default').trim() || 'default'}::channel:${channel}`;
}

/** Build the stable cache key for a thread reply feed. */
export function threadFeedKey(storeId: string | undefined, rootId: string): string {
  return `${(storeId || 'default').trim() || 'default'}::thread:${rootId}`;
}

/** Return or initialize pagination state for a feed key. */
export function getFeedPageState(feedKey: string): FeedPageState {
  let s = pageStates.get(feedKey);
  if (!s) {
    s = {
      hasMore: true,
      nextCursor: null,
      loadingOlder: false,
      hydrating: false,
      hydratedInitial: false,
      pagedOlder: false,
      hasRefreshGap: false,
      refreshing: false,
      windowCount: 0,
      lastTotalCount: 0,
      olderNodes: new Map(),
      olderReplies: new Map(),
      olderEdges: [],
      olderNodeTags: [],
    };
    pageStates.set(feedKey, s);
  }
  return s;
}

/** Update the pull-to-refresh in-flight flag for a feed key. */
export function setFeedRefreshing(feedKey: string, refreshing: boolean): void {
  getFeedPageState(feedKey).refreshing = refreshing;
}

/** Register a callback invoked when a feed is pinned to bottom. */
export function bindFeedPin(feedKey: string, onPin: () => void): void {
  pinCallbacks.set(feedKey, onPin);
}

/** Remove a previously registered feed pin-to-bottom callback. */
export function unbindFeedPin(feedKey: string, onPin: () => void): void {
  if (pinCallbacks.get(feedKey) === onPin) pinCallbacks.delete(feedKey);
}

function pinMountedFeed(feedKey: string): void {
  pinCallbacks.get(feedKey)?.();
}

function mergeNodeArrays(primary: StoreNode[], cached: Map<string, StoreNode>): StoreNode[] {
  const byId = new Map<string, StoreNode>(cached);
  for (const n of primary) {
    if (n && n.id) byId.set(n.id, n);
  }
  return Array.from(byId.values());
}

function mergeEdges(primary: StoreEdge[], cached: StoreEdge[]): StoreEdge[] {
  const map = new Map<string, StoreEdge>();
  for (const e of cached) {
    if (e?.src && e?.dst) map.set(`${e.src}->${e.dst}::${e.kind || ''}`, e);
  }
  for (const e of primary) {
    if (e?.src && e?.dst) map.set(`${e.src}->${e.dst}::${e.kind || ''}`, e);
  }
  return Array.from(map.values());
}

function mergeNodeTags(primary: NodeTagLink[], cached: NodeTagLink[]): NodeTagLink[] {
  const map = new Map<string, NodeTagLink>();
  for (const nt of cached) {
    if (nt?.node_id && nt?.tag) map.set(`${nt.node_id}::${nt.tag}`, nt);
  }
  for (const nt of primary) {
    if (nt?.node_id && nt?.tag) map.set(`${nt.node_id}::${nt.tag}`, nt);
  }
  return Array.from(map.values());
}

/** Merge live SSE + optimistic `StoreState` with paginated `/api/feed` history for `feedKey`. */
export function mergeFeedState(feedKey: string, baseState: StoreState): StoreState {
  const st = withOptimisticState(baseState);
  const fs = pageStates.get(feedKey);
  if (!fs || (!fs.olderNodes.size && !fs.olderReplies.size)) return st;
  const mergedCached = new Map<string, StoreNode>(fs.olderNodes);
  for (const [id, n] of fs.olderReplies) {
    if (!mergedCached.has(id)) mergedCached.set(id, n);
  }
  return {
    ...st,
    nodes: mergeNodeArrays(st.nodes || [], mergedCached),
    edges: mergeEdges(st.edges || [], fs.olderEdges),
    node_tags: mergeNodeTags(st.node_tags || [], fs.olderNodeTags),
  };
}

function ingestFeedPayload(
  feedKey: string,
  payload: FeedPagePayload,
  opts?: { updateCursor?: boolean },
): number {
  const fs = getFeedPageState(feedKey);
  let added = 0;
  if (payload.root?.id) {
    fs.olderNodes.set(payload.root.id, payload.root);
  }
  for (const p of payload.posts || []) {
    if (p?.id) {
      if (!fs.olderNodes.has(p.id)) added++;
      fs.olderNodes.set(p.id, p);
    }
  }
  for (const r of payload.replies || []) {
    if (r?.id) {
      if (!fs.olderReplies.has(r.id)) added++;
      fs.olderReplies.set(r.id, r);
    }
  }
  if (payload.edges?.length) fs.olderEdges = mergeEdges(payload.edges, fs.olderEdges);
  if (payload.node_tags?.length) {
    fs.olderNodeTags = mergeNodeTags(payload.node_tags, fs.olderNodeTags);
  }
  if (opts?.updateCursor !== false) {
    fs.hasMore = Boolean(payload.has_more);
    fs.nextCursor = payload.next_cursor || null;
    fs.hydratedInitial = true;
  }
  return added;
}

function buildFeedUrl(opts: {
  storeId?: string;
  channel?: string;
  threadRootId?: string;
  limit: number;
  cursor?: FeedCursor | null;
}): string {
  const q = new URLSearchParams();
  if (opts.storeId) q.set('store_id', opts.storeId);
  if (opts.threadRootId) q.set('thread_root_id', opts.threadRootId);
  else if (opts.channel) q.set('channel', opts.channel);
  q.set('limit', String(opts.limit));
  if (opts.cursor) {
    q.set('before_ts', String(opts.cursor.before_ts));
    q.set('before_id', opts.cursor.before_id);
  }
  return `/api/feed?${q.toString()}`;
}

function pickOlderCursor(a: FeedCursor | null, oldestLoaded: StoreNode | null): FeedCursor | null {
  if (!oldestLoaded) return a;
  if (a && a.before_id === oldestLoaded.id) return a;
  const b: FeedCursor = {
    before_ts: Number(oldestLoaded.created_at || oldestLoaded.updated_at || 0),
    before_id: oldestLoaded.id,
  };
  if (!a) return b;
  if (b.before_ts < a.before_ts || (b.before_ts === a.before_ts && b.before_id < a.before_id)) {
    return b;
  }
  return a;
}

/** Slice tail-anchored visible items for `feedKey`, preserving window across live SSE arrivals. */
export function computeFeedWindow<T>(
  feedKey: string,
  allItems: readonly T[],
  pageSize: number,
): { visible: T[]; hasMore: boolean; hasBufferedOlder: boolean } {
  const fs = getFeedPageState(feedKey);
  if (fs.windowCount <= 0) fs.windowCount = pageSize;
  if (fs.lastTotalCount > 0 && allItems.length > fs.lastTotalCount && !fs.loadingOlder) {
    fs.windowCount += allItems.length - fs.lastTotalCount;
  }
  fs.lastTotalCount = allItems.length;
  const sliceStart = Math.max(0, allItems.length - fs.windowCount);
  return {
    visible: allItems.slice(sliceStart),
    hasMore: sliceStart > 0 || fs.hasMore,
    hasBufferedOlder: sliceStart > 0,
  };
}

function storeNodeDiffers(prev: StoreNode | undefined, next: StoreNode): boolean {
  if (!prev) return true;
  if (
    prev.updated_at !== next.updated_at ||
    prev.created_at !== next.created_at ||
    Boolean(prev.deleted) !== Boolean(next.deleted) ||
    prev.title !== next.title ||
    prev.owner !== next.owner
  ) {
    return true;
  }
  const prevTags = prev.tags || [];
  const nextTags = next.tags || [];
  if (prevTags.length !== nextTags.length) return true;
  for (let i = 0; i < nextTags.length; i++) {
    if (prevTags[i] !== nextTags[i]) return true;
  }
  if (prev.body === next.body) return false;
  return JSON.stringify(prev.body ?? null) !== JSON.stringify(next.body ?? null);
}

function feedPayloadDiffersFromState(st: StoreState, payload: FeedPagePayload): boolean {
  const byId = new Map<string, StoreNode>();
  for (const n of st.nodes || []) {
    if (n?.id) byId.set(n.id, n);
  }
  if (payload.root?.id && storeNodeDiffers(byId.get(payload.root.id), payload.root)) return true;
  for (const p of payload.posts || []) {
    if (p?.id && storeNodeDiffers(byId.get(p.id), p)) return true;
  }
  for (const r of payload.replies || []) {
    if (r?.id && storeNodeDiffers(byId.get(r.id), r)) return true;
  }
  if (payload.edges?.length) {
    const edgeKeys = new Set<string>();
    for (const e of st.edges || []) {
      if (e?.src && e?.dst) edgeKeys.add(`${e.src}->${e.dst}::${e.kind || ''}`);
    }
    for (const e of payload.edges) {
      if (e?.src && e?.dst && !edgeKeys.has(`${e.src}->${e.dst}::${e.kind || ''}`)) return true;
    }
  }
  if (payload.node_tags?.length) {
    const tagKeys = new Set<string>();
    for (const nt of st.node_tags || []) {
      if (nt?.node_id && nt?.tag) tagKeys.add(`${nt.node_id}::${nt.tag}`);
    }
    for (const nt of payload.node_tags) {
      if (nt?.node_id && nt?.tag && !tagKeys.has(`${nt.node_id}::${nt.tag}`)) return true;
    }
  }
  return false;
}

/** Perform one-shot initial `/api/feed` hydration for a channel or thread `feedKey`. */
export async function hydrateFeedLatest(
  opts: FeedQueryTarget & { notifyIfUnchanged?: boolean },
): Promise<void> {
  const fs = getFeedPageState(opts.feedKey);
  if (fs.hydratedInitial || fs.hydrating || fs.loadingOlder) return;
  fs.hydrating = true;
  const url = buildFeedUrl({
    storeId: opts.storeId,
    channel: opts.channel,
    threadRootId: opts.threadRootId,
    limit: opts.pageSize,
  });
  let updated = false;
  try {
    const res = await I().api<FeedPagePayload>(url);
    if (res.ok && res.data) {
      const prevHasMore = fs.hasMore;
      const checkDiff = opts.notifyIfUnchanged === false;
      const dataChanged = checkDiff
        ? feedPayloadDiffersFromState(mergeFeedState(opts.feedKey, I().state()), res.data)
        : true;
      ingestFeedPayload(opts.feedKey, res.data, { updateCursor: !fs.pagedOlder });
      fs.hydratedInitial = true;
      updated = dataChanged || fs.hasMore !== prevHasMore;
    } else if (res.status === 404) {
      fs.hydratedInitial = true;
      fs.hasMore = false;
      updated = true;
    }
  } catch {
    // Allow subsequent render to retry initial hydration.
  } finally {
    fs.hydrating = false;
  }
  if (updated) opts.onUpdated();
}

/** Pull-to-refresh latest `/api/feed` window with bounded timeout. */
export async function refreshFeedLatest(opts: FeedQueryTarget): Promise<void> {
  const fs = getFeedPageState(opts.feedKey);
  const url = buildFeedUrl({
    storeId: opts.storeId,
    channel: opts.channel,
    threadRootId: opts.threadRootId,
    limit: opts.pageSize,
  });
  const res = await I().api<FeedPagePayload>(url, { timeoutMs: FEED_API_TIMEOUT_MS });
  if (res.ok && res.data) {
    const pageItems = opts.threadRootId ? res.data.replies || [] : res.data.posts || [];
    const cachedMap = opts.threadRootId ? fs.olderReplies : fs.olderNodes;
    const overlapsCache =
      cachedMap.size > 0 && pageItems.some((item) => Boolean(item?.id && cachedMap.has(item.id)));
    const hasPageGap = Boolean(res.data.has_more) && cachedMap.size > 0 && !overlapsCache;
    if (hasPageGap) {
      fs.olderNodes.clear();
      fs.olderReplies.clear();
      fs.olderEdges = [];
      fs.olderNodeTags = [];
      fs.pagedOlder = false;
      fs.hasRefreshGap = true;
      fs.windowCount = opts.pageSize;
      fs.lastTotalCount = 0;
    }
    const alreadyComplete = fs.hydratedInitial && !fs.hasMore && overlapsCache;
    const updateCursor =
      hasPageGap ||
      (!alreadyComplete && (!fs.pagedOlder || (!fs.hasMore && Boolean(res.data.has_more))));
    ingestFeedPayload(opts.feedKey, res.data, { updateCursor });
    fs.hydratedInitial = true;
    opts.onUpdated();
  }
}

/** Preserve already-seen channel roots across `/api/state` tag-window churn (e.g. read receipts). */
export function rememberChannelRoots(
  feedKey: string,
  channel: string,
  roots: readonly StoreNode[],
): void {
  if (!roots.length) return;
  const fs = getFeedPageState(feedKey);
  const newTags: NodeTagLink[] = [];
  for (const r of roots) {
    if (!r?.id || isOptimisticId(r.id)) continue;
    if (!fs.olderNodes.has(r.id)) {
      fs.olderNodes.set(r.id, r);
      newTags.push({ node_id: r.id, tag: channel });
    }
  }
  if (newTags.length) fs.olderNodeTags = mergeNodeTags(fs.olderNodeTags, newTags);
}

/** Reveal buffered older items or fetch the previous `/api/feed` cursor page. */
export async function loadOlderFeedPage(
  opts: FeedQueryTarget & { totalCount: number; oldestLoaded: StoreNode | null },
): Promise<boolean> {
  const fs = getFeedPageState(opts.feedKey);
  if (fs.loadingOlder) return false;
  if (fs.windowCount <= 0) fs.windowCount = opts.pageSize;
  const buffered = opts.totalCount - fs.windowCount;
  if (!fs.hasRefreshGap && buffered > 0) {
    fs.windowCount += opts.pageSize;
    fs.lastTotalCount = opts.totalCount;
    opts.onUpdated();
    if (buffered >= opts.pageSize || !fs.hasMore) return true;
  }
  if (!fs.hasMore) return buffered > 0;
  const cursor =
    fs.hasRefreshGap && fs.nextCursor
      ? fs.nextCursor
      : pickOlderCursor(fs.nextCursor, opts.oldestLoaded);
  fs.loadingOlder = true;
  opts.onUpdated();
  const url = buildFeedUrl({
    storeId: opts.storeId,
    channel: opts.channel,
    threadRootId: opts.threadRootId,
    limit: opts.pageSize,
    cursor,
  });
  try {
    const res = await I().api<FeedPagePayload>(url);
    if (!res.ok || !res.data) return false;
    const prevGap = fs.hasRefreshGap;
    const added = ingestFeedPayload(opts.feedKey, res.data, { updateCursor: true });
    fs.pagedOlder = true;
    fs.hasRefreshGap = prevGap && fs.hasMore;
    fs.windowCount += Math.max(opts.pageSize, added);
    if (fs.lastTotalCount > 0) fs.lastTotalCount += added;
    return added > 0 || buffered > 0;
  } finally {
    fs.loadingOlder = false;
    opts.onUpdated();
  }
}

// --- Per-actor `read:<user>` state ---

/** Resolve the active human actor ID from store state. */
export function resolveHumanUser(st: StoreState): string {
  const clean = String(st.human_user || '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]/g, '');
  return clean || 'human';
}

function humanReadTag(st: StoreState): string {
  return `read:${resolveHumanUser(st)}`;
}

function readScopeKey(st: StoreState): string {
  return `${st.active_store_id || 'default'}\0${resolveHumanUser(st)}`;
}

function getScopedSet(map: Map<string, Set<string>>, scope: string): Set<string> {
  let set = map.get(scope);
  if (!set) {
    set = new Set<string>();
    map.set(scope, set);
  }
  return set;
}

/** Return true when the active human actor has read the node. */
export function isNodeReadByHuman(idx: SlackIndexData, nodeId: string, st: StoreState): boolean {
  if (!nodeId || optimisticEntries.has(nodeId)) return true;
  if (optimisticReadIdsByScope.get(readScopeKey(st))?.has(nodeId)) return true;
  return (idx.readersByNode.get(nodeId) || []).includes(resolveHumanUser(st));
}

/** Return non-human reader actor IDs for the node. */
export function getOtherReaders(idx: SlackIndexData, nodeId: string, st: StoreState): string[] {
  const human = resolveHumanUser(st);
  return (idx.readersByNode.get(nodeId) || []).filter((a) => Boolean(a && a !== human));
}

/** Return true when mentions targets the active human actor. */
export function isHumanMentioned(mentions: readonly string[], st: StoreState): boolean {
  if (!mentions.length) return false;
  const human = resolveHumanUser(st);
  return mentions.some((m) => m === `agent:${human}` || m === human || m === 'agent:human');
}

/** Return all post and reply node IDs in the channel. */
export function collectChannelPostIds(idx: SlackIndexData, chName: string): string[] {
  const ids: string[] = [];
  for (const r of idx.rootsByChannel.get(chName) || []) {
    ids.push(r.id);
    for (const rep of idx.repliesByRoot.get(r.id) || []) ids.push(rep.id);
  }
  return ids;
}

/** Count unread posts and replies in the channel for the active human actor. */
export function countChannelUnread(idx: SlackIndexData, chName: string, st: StoreState): number {
  let unread = 0;
  for (const id of collectChannelPostIds(idx, chName)) {
    if (!isNodeReadByHuman(idx, id, st)) unread++;
  }
  return unread;
}

/** Recompute unread counts across all indexed channels. */
export function syncChannelUnreads(idx: SlackIndexData, st: StoreState): Map<string, number> {
  const out = new Map<string, number>();
  for (const ch of idx.channels) out.set(ch.name, countChannelUnread(idx, ch.name, st));
  return out;
}

let readRerenderQueued = false;

function scheduleOptimisticReadRerender(): void {
  if (readRerenderQueued) return;
  readRerenderQueued = true;
  queueMicrotask(() => {
    readRerenderQueued = false;
    I().rerender?.();
  });
}

/** Batch-record read receipts for node IDs in the active store. */
export function markNodesRead(
  idx: SlackIndexData,
  st: StoreState,
  candidateIds: readonly string[],
): void {
  const scope = readScopeKey(st);
  const optSet = getScopedSet(optimisticReadIdsByScope, scope);
  const inFlight = getScopedSet(inFlightReadIdsByScope, scope);
  const human = resolveHumanUser(st);
  const readTag = humanReadTag(st);
  const toMark: string[] = [];
  const seen = new Set<string>();
  for (const rawId of candidateIds) {
    const id = String(rawId || '').trim();
    if (!id || seen.has(id) || optimisticEntries.has(id)) continue;
    seen.add(id);
    if (optSet.has(id) || inFlight.has(id)) continue;
    if ((idx.readersByNode.get(id) || []).includes(human)) continue;
    toMark.push(id);
  }
  if (!toMark.length) return;

  for (const id of toMark) {
    optSet.add(id);
    inFlight.add(id);
  }
  scheduleOptimisticReadRerender();

  const targetStoreId = st.active_store_id || '';
  const storeId = targetStoreId || undefined;
  for (let i = 0; i < toMark.length; i += MAX_READ_TAG_BATCH) {
    const chunk = toMark.slice(i, i + MAX_READ_TAG_BATCH);
    void (async () => {
      try {
        const outcome = await propose(CHANNEL_DOORS.markRead, {
          nodeIds: chunk,
          tag: readTag,
          source: human,
          storeId,
        });
        if (!outcome.ok || !outcome.value.ok || outcome.value.data?.ok === false) {
          for (const id of chunk) optSet.delete(id);
          I().rerender?.();
          return;
        }
        const liveState = I().state();
        if ((liveState.active_store_id || '') === targetStoreId) {
          if (!Array.isArray(liveState.node_tags)) liveState.node_tags = [];
          for (const id of chunk) {
            if (!liveState.node_tags.some((nt) => nt.node_id === id && nt.tag === readTag)) {
              liveState.node_tags.push({ node_id: id, tag: readTag });
            }
          }
        }
      } catch {
        for (const id of chunk) optSet.delete(id);
        I().rerender?.();
      } finally {
        for (const id of chunk) inFlight.delete(id);
      }
    })();
  }
}

// --- Optimistic post/reply & live arrival highlight tracking ---

/** Return true when the ID is a local optimistic placeholder. */
export function isOptimisticId(id: string): boolean {
  return optimisticEntries.has(id);
}

/** Map an optimistic post ID to its confirmed server node ID if settled. */
export function resolvePostId(id: string): string {
  return resolvedIdByTempId.get(id) || id;
}

/** Stable reconciliation key that stays constant when `optimistic-N` settles to a real Store ID. */
export function stablePostKey(id: string): string {
  return originTempIdByRealId.get(id) || id;
}

/** Record newly arrived live post IDs for arrival highlighting. */
export function trackFeedArrivals(feedKey: string, ids: readonly string[], loadingOlder = false): void {
  let seen = seenIdsByFeed.get(feedKey);
  if (!seen) {
    seen = new Set<string>();
    seenIdsByFeed.set(feedKey, seen);
  }
  if (!hydratedArrivalKeys.has(feedKey)) {
    if (ids.length > 0) {
      for (const id of ids) seen.add(id);
      hydratedArrivalKeys.add(feedKey);
    }
    return;
  }
  for (const id of ids) {
    if (!seen.has(id)) {
      seen.add(id);
      if (!loadingOlder && !optimisticAckedIds.has(id)) {
        newlyArrivedIds.add(id);
      }
    }
  }
}

/** Apply and clear a pending arrival highlight animation on an element. */
export function consumeArrivalHighlight(el: HTMLElement, id: string): void {
  if (!newlyArrivedIds.has(id)) return;
  newlyArrivedIds.delete(id);
  el.classList.add('is-newly-arrived');
  el.addEventListener('animationend', () => el.classList.remove('is-newly-arrived'), {
    once: true,
  });
}

/** Overlay pending optimistic channel posts and replies onto store state. */
export function withOptimisticState(st: StoreState): StoreState {
  if (!optimisticEntries.size) return st;
  const activeStore = st.active_store_id || '';
  const nodes = st.nodes || [];
  const realIds = new Set(nodes.map((n) => n.id));
  const claimedRealIds = new Set<string>(originTempIdByRealId.keys());
  const extraNodes: StoreNode[] = [];
  const extraTags: NodeTagLink[] = [];
  const extraEdges: StoreEdge[] = [];
  for (const entry of optimisticEntries.values()) {
    if (entry.storeId !== activeStore) continue;
    const resolved = resolvedIdByTempId.get(entry.tempId);
    if (resolved && realIds.has(resolved)) continue;
    // If SSE / /api/feed delivers the newly created node before the POST HTTP response resolves,
    // suppress the duplicate optimistic echo 1-to-1 so feeds never render two copies of one post.
    if (!resolved) {
      const optBody =
        entry.node.body && typeof entry.node.body === 'object' ? entry.node.body : {};
      const optText = typeof optBody.text === 'string' ? optBody.text : '';
      const optOwner = entry.node.owner || 'human';
      const optCreated = entry.node.created_at || 0;
      const optReply = entry.replyTo || '';
      const matchedReal = nodes.find((n) => {
        if (claimedRealIds.has(n.id) || n.kind !== 'post') return false;
        const nb = n.body && typeof n.body === 'object' ? n.body : {};
        const nText = typeof nb.text === 'string' ? nb.text : '';
        const nCh = typeof nb.channel === 'string' ? nb.channel : '';
        const nReply = typeof nb.reply_to === 'string' ? nb.reply_to : '';
        const nOwner = n.owner || 'human';
        const nCreated = n.created_at || 0;
        return (
          nOwner === optOwner &&
          nText === optText &&
          nCh === entry.channel &&
          nReply === optReply &&
          Math.abs(nCreated - optCreated) <= 30_000
        );
      });
      if (matchedReal) {
        claimedRealIds.add(matchedReal.id);
        continue;
      }
    }
    extraNodes.push(entry.node);
    for (const tag of entry.tags) extraTags.push({ node_id: entry.tempId, tag });
    if (entry.replyTo) {
      const dst = resolvePostId(entry.replyTo);
      extraEdges.push({ src: entry.tempId, dst: `node:${dst}`, kind: 'replies_to' });
    }
    for (const handle of entry.mentions) {
      extraEdges.push({ src: entry.tempId, dst: handle, kind: 'mentions' });
    }
  }
  if (!extraNodes.length) return st;
  return {
    ...st,
    nodes: [...(st.nodes || []), ...extraNodes],
    node_tags: [...(st.node_tags || []), ...extraTags],
    edges: [...(st.edges || []), ...extraEdges],
  };
}

function spliceCreatedPostIntoState(
  st: StoreState,
  created: StoreNode,
  tags: readonly string[],
  replyTo: string | undefined,
  mentions: readonly string[],
): void {
  if (!Array.isArray(st.nodes)) st.nodes = [];
  if (!st.nodes.some((n) => n.id === created.id)) st.nodes.push(created);
  if (!Array.isArray(st.node_tags)) st.node_tags = [];
  for (const tag of tags) {
    if (!st.node_tags.some((nt) => nt.node_id === created.id && nt.tag === tag)) {
      st.node_tags.push({ node_id: created.id, tag });
    }
  }
  if (!Array.isArray(st.edges)) st.edges = [];
  if (replyTo) {
    const dst = `node:${replyTo}`;
    if (!st.edges.some((e) => e.src === created.id && e.dst === dst)) {
      st.edges.push({ src: created.id, dst, kind: 'replies_to' });
    }
  }
  for (const handle of mentions) {
    if (!st.edges.some((e) => e.src === created.id && e.dst === handle)) {
      st.edges.push({ src: created.id, dst: handle, kind: 'mentions' });
    }
  }
}

/** Submit a channel post or thread reply with optimistic echo and blob upload. */
export async function submitChannelPost(opts: {
  channel: string;
  trimmed: string;
  attachments?: ComposerPendingAttachment[];
  replyTo?: string;
  onSettledTempRoot?: (tempId: string, realId: string) => void;
  onCreatedRoot?: (rootId: string) => Promise<void> | void;
}): Promise<boolean> {
  const pending = opts.attachments || [];
  const st = I().state();
  const parsed = parseMentionsAndTags(
    opts.trimmed,
    opts.channel,
    st,
    normalizeChannelName,
    isValidChannelName,
    STRUCTURAL_REPLY_TAGS,
  );
  const tempId = `optimistic-${++optimisticSeq}`;
  let resolveInFlight!: (realId: string | null) => void;
  optimisticInFlight.set(
    tempId,
    new Promise<string | null>((res) => {
      resolveInFlight = res;
    }),
  );
  const nowMs = Date.now();
  const storeId = st.active_store_id || '';
  const submitReadScope = readScopeKey(st);
  const submitReadTag = humanReadTag(st);
  const initialReplyTo = opts.replyTo ? resolvePostId(opts.replyTo) : undefined;
  const feedKey = initialReplyTo
    ? threadFeedKey(storeId, initialReplyTo)
    : channelFeedKey(storeId, opts.channel);
  const optAttachments: SlackAttachment[] = pending.map((att, idx) => ({
    id: `pending-att-${idx}`,
    url:
      att.previewUrl && att.previewUrl.startsWith('blob:')
        ? att.previewUrl
        : `/api/blobs/pending-${idx}`,
    filename: att.file.name,
    mime_type: att.file.type,
    is_image: att.file.type.startsWith('image/') && Boolean(att.previewUrl),
  }));
  const optBody: Record<string, unknown> = {
    text: opts.trimmed,
    author: 'human',
    channel: opts.channel,
  };
  if (initialReplyTo) optBody.reply_to = initialReplyTo;
  if (optAttachments.length) optBody.attachments = optAttachments;
  optimisticEntries.set(tempId, {
    tempId,
    storeId,
    node: {
      id: tempId,
      kind: 'post',
      owner: 'human',
      created_at: nowMs,
      updated_at: nowMs,
      body: optBody,
    },
    channel: opts.channel,
    replyTo: initialReplyTo,
    tags: parsed.tags,
    mentions: parsed.mentions,
  });
  pinMountedFeed(feedKey);
  I().rerender?.();

  const abortOptimistic = (toastMsg?: string): false => {
    optimisticEntries.delete(tempId);
    optimisticInFlight.delete(tempId);
    resolveInFlight(null);
    I().rerender?.();
    if (toastMsg) I().toast(toastMsg, 'err');
    return false;
  };

  let resolvedReplyTo = initialReplyTo;
  if (
    opts.replyTo &&
    !resolvedIdByTempId.has(opts.replyTo) &&
    optimisticInFlight.has(opts.replyTo)
  ) {
    const awaitedParent = await optimisticInFlight.get(opts.replyTo);
    if (!awaitedParent) return abortOptimistic('Parent post failed to send');
    resolvedReplyTo = awaitedParent;
  }

  let uploaded: SlackAttachment[] = [];
  if (pending.length) {
    const up = await uploadPendingAttachments(pending);
    if (!up.ok) return abortOptimistic(up.error);
    uploaded = up.items;
  }

  const body: Record<string, unknown> = {
    text: opts.trimmed,
    author: 'human',
    channel: opts.channel,
  };
  if (resolvedReplyTo) body.reply_to = resolvedReplyTo;
  if (uploaded.length) body.attachments = uploaded;

  const outcome = resolvedReplyTo
    ? await propose(CHANNEL_DOORS.replyThread, { body, rootId: resolvedReplyTo })
    : await propose(CHANNEL_DOORS.postMessage, { body });
  if (!outcome.ok) return abortOptimistic();
  const nr = outcome.value;
  const created = nr.data?.node;
  if (!nr.ok || !created?.id) {
    return abortOptimistic(nr.data?.error || 'Failed to post message');
  }

  resolvedIdByTempId.set(tempId, created.id);
  originTempIdByRealId.set(created.id, tempId);
  optimisticEntries.delete(tempId);
  optimisticInFlight.delete(tempId);
  resolveInFlight(created.id);
  optimisticAckedIds.add(created.id);
  seenIdsByFeed.get(feedKey)?.add(created.id);
  opts.onSettledTempRoot?.(tempId, created.id);

  getScopedSet(optimisticReadIdsByScope, submitReadScope).add(created.id);
  const tagsWithRead = parsed.tags.includes(submitReadTag)
    ? parsed.tags
    : [...parsed.tags, submitReadTag];
  const liveSt = I().state();
  if ((liveSt.active_store_id || '') === storeId) {
    spliceCreatedPostIntoState(liveSt, created, tagsWithRead, resolvedReplyTo, parsed.mentions);
    pinMountedFeed(feedKey);
  }
  I().rerender?.();

  const secondaryOps: Array<Promise<void>> = [
    I()
      .api<{ error?: string }>('/api/tags/apply', {
        skipStateRefresh: true,
        body: { node_id: created.id, add: tagsWithRead },
      })
      .then((tr) => {
        if (!tr.ok) {
          I().toast(
            tr.data?.error || `Posted, but failed to tag ${displayChannel(opts.channel)}`,
            'warn',
          );
        }
      }),
  ];
  if (resolvedReplyTo) {
    secondaryOps.push(
      I()
        .api<{ error?: string }>('/api/edge', {
          skipStateRefresh: true,
          body: { src: created.id, dst: `node:${resolvedReplyTo}`, kind: 'replies_to' },
        })
        .then((er) => {
          if (!er.ok) {
            I().toast(er.data?.error || 'Reply created, but replies_to edge failed', 'warn');
          }
        }),
    );
  }
  for (const handle of parsed.mentions) {
    secondaryOps.push(
      I()
        .api<{ error?: string }>('/api/edge', {
          skipStateRefresh: true,
          body: { src: created.id, dst: handle, kind: 'mentions' },
        })
        .then((mr) => {
          if (!mr.ok) {
            I().toast(mr.data?.error || `Posted, but mention edge ${handle} failed`, 'warn');
          }
        }),
    );
  }
  await Promise.all(secondaryOps);

  if (!opts.replyTo && opts.onCreatedRoot) {
    await opts.onCreatedRoot(created.id);
  }
  void I().refresh();
  return true;
}
