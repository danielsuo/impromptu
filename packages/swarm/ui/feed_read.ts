// Per-channel root-message read gating, `New` divider anchoring, and explicit channel mark-read
// coordination for `swarm.feed`. Passive visits, switches, and scrolls only advance
// `swarm.channel.read` (keeping threads unread); explicit mark-read clears roots and threads.

import type { ImpFeed } from '@imp/components/feed.js';
import {
  type FilterBoxQueryDetail,
  type FilterBoxToggleDetail,
  type ImpFilterBox,
  createFilterBoxDisclosure,
  defineFilterBox,
} from '@imp/components/filter_box.js';
import { type PageSearchItem, registerPageSearch } from '@imp/components/omnibox_helpers.js';
import { isScrollGestureActive } from '@imp/components/scroll_helpers.js';
import type { CommandSpec } from '@imp/core/dispatch.js';
import { type ReadonlySignal, batch, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonObject, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type SwarmSharedBus, collectGraphEdges, navigateSwarm, queryNodes, readRouteParam } from './bus.js';
import {
  type ChatFilterShortcuts,
  EMPTY_CHAT_SHORTCUTS,
  describeEmptyChatFilter,
  isSwarmAuthBlocked,
  parseChatFilter,
  readBusWaiting,
  serializeChatFilter,
  waitingProjectionOf,
} from './channel_mute.js';
export { type ChatFilterShortcuts, EMPTY_CHAT_SHORTCUTS, describeEmptyChatFilter, parseChatFilter, serializeChatFilter };
import { type GraphMessage, type ReplySummary, type StoreGraphProjection, type StreamRow, filterOmniMessages, normalizeUserHandle } from './graph.js';
import type { DerivedWorkRef } from './provenance.js';
import type { RolledWait, WaitingProjection } from './waiting.js';
import {
  CHANNEL_READ_STORAGE_KEY,
  FEED_LAST_READ_STORAGE_KEY,
  type HistoryPageResult,
  type HistoryScope,
  type ReadSeedGate,
  type SwarmHistoryApiClient,
  acquireChannelReadStore,
  clearBusUnreadCache,
  collectSummarySeedMarkers,
  countThreadUnread,
  getBusChannelMentions,
  getBusChannelRawUnread,
  getBusChannelUnread,
  getBusReplySummary,
  isRootReadByThread,
  markBusChannelRead,
  markThreadReadWithSummary,
  pauseBusReadSeedGate,
} from './history.js';
import { CHAT_SEARCH_TAGS, buildChatFilterShortcuts, makeFeedTopbarSync, mergeServerReadMarkers } from './outbox.js';
export { CHAT_SEARCH_TAGS, buildChatFilterShortcuts };
export const createFeedTopbarSync = (opts: Parameters<typeof makeFeedTopbarSync>[0]) =>
  makeFeedTopbarSync(opts, createFilterBoxDisclosure);
import {
  type ChannelUnreadToggle,
  EMPTY_MENTION_IDS,
  addUnreadReplies,
  clampUnreadCount,
  classifyAttentionBucket,
  getRawUnreadCount,
  getUnreadMentions,
  hasCountData,
  isDirectSelfMention,
  sameIdSet,
  syncMarkReadControl,
  syncMountedUnreadMentions,
  syncThreadUnreadBadge,
} from './mentions.js';
export { syncMarkReadControl, syncThreadUnreadBadge };
import {
  type PersistedThreadReadState,
  type ThreadReadCursor,
  type ThreadReadMessage,
  type ThreadReadStore,
  type ThreadUnreadBoundary,
  acquireThreadReadStore,
  countUnreadThreadReplies,
  cursorEquals,
  isThreadReplyUnread,
} from './message_status.js';

const READ_MONOTONIC_SEQ_MAX = 1e11;
const EMPTY_MSG_MAP: ReadonlyMap<string, GraphMessage> = new Map();
const markReadListeners = new WeakMap<object, Set<(channelId: string) => void>>();

const sameReadSpace = (a: number, b: number): boolean =>
  a === 0 || b === 0 || (a >= READ_MONOTONIC_SEQ_MAX) === (b >= READ_MONOTONIC_SEQ_MAX);

const finSeq = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null;

function nodeReadSeq(node: NodeRecord): number | null {
  const b = node.body;
  return finSeq(b['seq'])
    ?? finSeq(b['created_at'] ?? b['createdAt'] ?? b['created_ms'] ?? b['createdMs'])
    ?? finSeq(node.updated_at);
}

function pageReadRefSeq(page: HistoryPageResult): number {
  let fb = 0;
  const scan = (n: NodeRecord): number => {
    const ex = finSeq(n.body['seq']);
    if (ex !== null && ex > 0 && ex < READ_MONOTONIC_SEQ_MAX) return ex;
    if (fb === 0) {
      const s = nodeReadSeq(n);
      if (s !== null && s > 0) fb = s;
    }
    return 0;
  };
  if (page.root) { const m = scan(page.root); if (m > 0) return m; }
  for (const n of page.items) { const m = scan(n); if (m > 0) return m; }
  if (fb === 0 && page.replySummaries) {
    for (const sum of page.replySummaries.values()) {
      const ts = finSeq(sum.lastReplyAt);
      if (ts !== null && ts > 0) return ts;
      if (sum.replies) for (const r of sum.replies) if (r.seq > 0 && Number.isFinite(r.seq)) return r.seq;
    }
  }
  return fb;
}

/** Queues `/api/feed` `read_markers` + `store_uid` until `localReady` settles, then merges before seeding. */
export function createFeedReadMetaQueue(opts: {
  readonly bus: {
    readonly localReady: ReadonlySignal<boolean>;
    readonly liveStoreUid: { peek(): string; value: string };
  };
  readonly getStoreId: () => string;
  readonly isBlocked: () => boolean;
  readonly onReset: () => void;
  readonly signal: AbortSignal;
}): {
  readonly pending: ReadonlySignal<boolean>;
  onPageMeta(page: HistoryPageResult, scope: HistoryScope, fromCache: boolean): void;
  clear(): void;
} {
  const { bus, signal: sig } = opts;
  const pending = signal(false);
  let queue: Array<{ readonly page: HistoryPageResult; readonly scope: HistoryScope; readonly fromCache: boolean }> = [];
  const apply = (page: HistoryPageResult, scope: HistoryScope, fromCache: boolean): void => {
    if (sig.aborted || opts.isBlocked()) return;
    const uid = page.storeUid?.trim() || undefined;
    const liveUid = bus.liveStoreUid.peek();
    if (fromCache && uid && liveUid && uid !== liveUid) return;
    if (!fromCache && uid && uid !== liveUid) bus.liveStoreUid.value = uid;
    const channel = scope.kind === 'channel' ? scope.channel : page.channel;
    mergeServerReadMarkers({
      bus,
      channelRead: acquireChannelReadStore(bus),
      threadRead: acquireThreadReadStore(bus),
      ...(page.readMarkers ? { markers: page.readMarkers } : {}),
      storeId: scope.storeId?.trim() || opts.getStoreId().trim() || 'default',
      ...(uid ? { storeUid: uid } : {}),
      ...(channel ? { channel } : {}),
      refSeq: pageReadRefSeq(page),
      fromCache,
      onReset: () => { pauseBusReadSeedGate(bus); clearBusUnreadCache(bus); opts.onReset(); },
    });
  };
  effect(() => {
    if (!bus.localReady.value || !pending.value || sig.aborted) return;
    untrack(() => batch(() => {
      const items = queue;
      queue = [];
      for (const it of items) apply(it.page, it.scope, it.fromCache);
      pending.value = false;
    }));
  }, { signal: sig, lane: 'P0' });
  return {
    pending,
    onPageMeta(page, scope, fromCache) {
      if (sig.aborted || opts.isBlocked()) return;
      if (!bus.localReady.peek() || pending.peek()) {
        queue.push({ page, scope, fromCache });
        if (!pending.peek()) pending.value = true;
        return;
      }
      apply(page, scope, fromCache);
    },
    clear() {
      queue = [];
      if (pending.peek()) pending.value = false;
    },
  };
}

/** Subscribes `onChange` (untracked) to `ThreadReadStore` state and pinned-thread changes on `bus`. */
export function watchBusThreadRead(bus: object, abortSignal: AbortSignal, onChange: () => void): void {
  const store = acquireThreadReadStore(bus);
  let init = false;
  effect(() => {
    void store.state.value;
    void store.pinnedThread.value;
    if (!init) { init = true; return; }
    untrack(onChange);
  }, { signal: abortSignal });
}

/** Sums genuinely unread thread replies (incl. unread waiting) for channel roots, floored by bus rollup. */
export function countFeedChannelUnread(
  rootCount: number,
  channelMsgs: readonly Pick<GraphMessage, 'id'>[],
  threadCounts: ReadonlyMap<string, number> | undefined,
  bus?: object,
  channelId?: string,
): number {
  let n = rootCount;
  if (threadCounts && hasCountData(threadCounts)) {
    for (const m of channelMsgs) n += getRawUnreadCount(threadCounts, m.id);
  }
  return bus && channelId ? Math.max(n, getBusChannelRawUnread(bus, channelId)) : n;
}

/** Sums unread direct mentions for the given channel roots + threads, floored by bus rollup. */
export function countFeedChannelMentions(
  rootMentions: number,
  channelMsgs: readonly Pick<GraphMessage, 'id'>[],
  threadCounts: ReadonlyMap<string, number> | undefined,
  bus?: object,
  channelId?: string,
): number {
  const n = countFeedChannelUnread(rootMentions, channelMsgs, getUnreadMentions(threadCounts));
  return bus && channelId ? Math.max(n, getBusChannelMentions(bus, channelId)) : n;
}

/** Returns true when a truncated live query is online and eligible for a `/api/feed` `head_ts` probe. */
export function canProbeReadHead(
  query: { readonly hasMore?: boolean; readonly nextCursor?: string | null; readonly completeness?: string },
  syncPhase?: string,
): boolean {
  return Boolean(query.hasMore) && query.nextCursor === null && syncPhase !== 'offline' && query.completeness !== 'stale-offline';
}

/** Notifies sibling swarm widgets of an explicit mark-read (`''` denotes all channels). */
export function notifyChannelMarkedRead(bus: object, channelId: string): void {
  const set = markReadListeners.get(bus);
  if (!set || set.size === 0) return;
  for (const fn of [...set]) fn(channelId);
}

/** Subscribes to explicit per-channel (`channelId`) or global (`''`) mark-read notifications on `bus`. */
export function watchChannelMarkedRead(
  bus: object,
  abortSignal: AbortSignal,
  onMark: (channelId: string) => void,
): void {
  if (abortSignal.aborted) return;
  let set = markReadListeners.get(bus);
  if (!set) { set = new Set(); markReadListeners.set(bus, set); }
  set.add(onMark);
  abortSignal.addEventListener('abort', () => { set!.delete(onMark); }, { once: true });
}

/** Marks an open thread's hydrated replies read only when still unread past its channel floor. */
export function markRemainingThreadReplies(
  bus: object,
  store: ThreadReadStore,
  rootId: string,
  channelId: string,
  replies: readonly ThreadReadMessage[],
  fallbackWm: number | null,
  selfId: string,
): boolean {
  if (!replies.length) return false;
  if (countUnreadThreadReplies(replies, store.cursorFor(rootId, fallbackWm, channelId), selfId) <= 0) return false;
  return markThreadReadWithSummary(bus, store, rootId, replies);
}

/** Binds an open `swarm.thread` pane to explicit channel/global mark-read notifications. */
export function bindThreadMarkRead(
  bus: object,
  store: ThreadReadStore,
  abortSignal: AbortSignal,
  getState: () => {
    readonly open: boolean;
    readonly missing: boolean;
    readonly hydrating: boolean;
    readonly rootId: string;
    readonly rootChannel: string;
    readonly replies: readonly ThreadReadMessage[];
    readonly selfId: string;
  },
  getFallbackWm: () => number | null,
  onClear: () => void,
): void {
  watchChannelMarkedRead(bus, abortSignal, (ch) => {
    const vm = getState();
    if (!vm.open || vm.missing || vm.hydrating || !vm.rootId || (ch && ch !== vm.rootChannel)) return;
    markRemainingThreadReplies(bus, store, vm.rootId, vm.rootChannel, vm.replies, getFallbackWm(), vm.selfId);
    onClear();
  });
}

/** Options for fetching the authoritative `/api/feed` `head_ts` floor on truncated explicit mark-read. */
export interface ChannelReadHeadProbeOpts {
  readonly bus: object;
  readonly api: SwarmHistoryApiClient;
  readonly channel: string;
  readonly targets?: readonly string[];
  readonly storeId?: string;
  readonly getStoreId?: () => string;
  readonly refSeq: number;
  readonly signal: AbortSignal;
  readonly onApplied?: () => void;
}

/**
 * Fetches one `limit=1` `/api/feed` page to advance explicit per-channel root and thread read
 * floors to the server's `head_ts` (covering unfetched/off-page replies without raising `b`).
 */
export async function probeChannelReadHead(opts: ChannelReadHeadProbeOpts): Promise<boolean> {
  const ch = opts.channel.trim();
  if (opts.signal.aborted || !ch) return false;
  const targets = (opts.targets?.length ? opts.targets : [ch]).map((c) => c.trim()).filter(Boolean);
  if (!targets.length) return false;
  const reqSid = opts.storeId?.trim() ?? '';
  const startSid = opts.getStoreId?.().trim() || reqSid || 'default';
  let page;
  try {
    page = await opts.api.fetchPage({
      scope: { kind: 'channel', channel: ch, ...(reqSid ? { storeId: reqSid } : {}) },
      cursor: null,
      limit: 1,
      signal: opts.signal,
      bypassCache: true,
    });
  } catch {
    return false;
  }
  if (opts.signal.aborted) return false;
  const curSid = opts.getStoreId?.().trim() || startSid;
  const thStore = acquireThreadReadStore(opts.bus);
  const thSid = thStore.state.peek()?.sid;
  if (curSid !== startSid || (thSid && thSid !== startSid)) return false;

  let ref = opts.refSeq > 0 ? opts.refSeq : (thStore.state.peek()?.b ?? 0);
  const markers: ThreadReadMessage[] = [];
  for (const n of page.items) {
    const seq = nodeReadSeq(n);
    if (seq === null) continue;
    if (ref === 0 && seq > 0) ref = seq;
    if (!sameReadSpace(ref, seq)) continue;
    const upd = finSeq(n.updated_at);
    const eff = seq >= READ_MONOTONIC_SEQ_MAX && upd !== null && upd > seq ? upd : seq;
    markers.push({ id: n.id, seq: eff, author: '', pending: false });
  }
  if (page.replySummaries) {
    for (const sum of page.replySummaries.values()) {
      const ts = finSeq(sum.lastReplyAt);
      if (ts === null) continue;
      if (ref === 0 && ts > 0) ref = ts;
      if (!sameReadSpace(ref, ts)) continue;
      markers.push({ id: sum.lastReplyId || '', seq: ts, author: '', pending: false });
    }
  }
  const rawHead = finSeq(page.headTs);
  if (rawHead !== null && sameReadSpace(ref, rawHead)) {
    markers.push({ id: '', seq: rawHead, author: '', pending: false });
  }
  if (markers.length === 0) return false;

  // Apply strictly the sampled server markers (without re-scanning live cache or re-firing
  // open-thread mark-read) so replies arriving after `head_ts` while in flight stay unread.
  const chStore = acquireChannelReadStore(opts.bus);
  let changed = false;
  batch(() => {
    for (const target of targets) {
      if (chStore.markThreadRead(target, markers)) changed = true;
      if (thStore.markChannelRead(target, markers)) changed = true;
    }
  });
  if (changed) opts.onApplied?.();
  return changed;
}

/** Boundary locating the `New` divider and first unread top-level row in a channel feed. */
export interface ChannelUnreadBoundary extends ThreadUnreadBoundary {
  readonly firstUnreadIndex: number;
}

const isChannelRootUnread = (
  m: GraphMessage,
  cur: ThreadReadCursor | null | undefined,
  selfId: string,
  threadRead?: ThreadReadStore | null,
): boolean => isThreadReplyUnread(m, cur, selfId) && !isRootReadByThread(m, threadRead);

function scanUnreadBoundary(
  rows: readonly StreamRow[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  skipRoot: boolean,
  startKey: string | null,
  threadRead?: ThreadReadStore | null,
): ChannelUnreadBoundary | null {
  if (!cursor || rows.length === 0) return null;
  const isUn = (m: GraphMessage): boolean =>
    skipRoot ? isThreadReplyUnread(m, cursor, selfId) : isChannelRootUnread(m, cursor, selfId, threadRead);
  let prevKey: string | null = null;
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i]!;
    const hit = row.kind === 'message'
      ? (!(skipRoot && row.isRoot) && isUn(row.message))
      : row.kind === 'audit'
      ? isUn(row.message)
      : row.kind === 'audit-cluster'
      ? row.messages.some(isUn)
      : false;
    if (hit) {
      const after = prevKey ?? startKey;
      return after !== null ? { unreadAfterKey: after, firstUnreadKey: row.key, firstUnreadIndex: i } : null;
    }
    prevKey = row.key;
  }
  return null;
}

/** Locates the row key preceding the first unread reply (for `<imp-feed>.unreadAfterKey`) and the first unread row key. */
export function findThreadUnreadBoundary(
  rows: readonly StreamRow[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
): ThreadUnreadBoundary | null {
  const b = scanUnreadBoundary(rows, cursor, selfId, true, null);
  return b ? { unreadAfterKey: b.unreadAfterKey, firstUnreadKey: b.firstUnreadKey } : null;
}

/** Locates the `New` divider placement for top-level channel rows (`startKey` when row 0 is unread). */
export function findChannelUnreadBoundary(
  rows: readonly StreamRow[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  startKey: string,
  threadRead?: ThreadReadStore | null,
): ChannelUnreadBoundary | null {
  return scanUnreadBoundary(rows, cursor, selfId, false, startKey, threadRead);
}

type ThreadRootLike = ThreadReadMessage & { readonly rootId?: string | null };

/** Thread snapshot consumed by `markThreadOpenRead` and `createThreadOpenRead`. */
export interface ThreadOpenReadView {
  readonly requestedId: string;
  readonly rootId: string;
  readonly rootChannel: string;
  readonly replies: readonly ThreadReadMessage[];
  readonly messagesById?: ReadonlyMap<string, ThreadRootLike>;
  readonly selfId: string;
  readonly hydrating: boolean;
}

/** Tracks per-visit pre-open cursor snapshotting and immediate mark-read-on-open for `swarm.thread`. */
export interface ThreadOpenReadTracker {
  reset(): void;
  entryCursor(view: ThreadOpenReadView, fallbackWm: number | null): ThreadReadCursor | null;
  sync(view: ThreadOpenReadView, fallbackWm: number | null, openVisible: boolean, atBottom: boolean): boolean;
}

const THREAD_DIVIDER_PEEK_PX = 36;
const EMPTY_FEED_UNREAD: ReadonlyMap<string, number> = new Map();
const EMPTY_READ_REPLIES: readonly ThreadReadMessage[] = Object.freeze([]);
const busFeedMsgs = new WeakMap<object, { readonly sid: string; readonly map: ReadonlyMap<string, GraphMessage> }>();
const isCommittedRead = (m: ThreadReadMessage): boolean =>
  !m.pending && m.status !== 'failed' && finSeq(m.seq) !== null;
const mkRead = (id: string, seq: number): ThreadReadMessage => ({ id, seq, author: '', pending: false });
const isUnresolvedReply = (m: ThreadRootLike | undefined, rootId: string): boolean =>
  Boolean(m?.rootId && m.rootId !== rootId);

function higherCursor(a: ThreadReadCursor, b: ThreadReadCursor | null): ThreadReadCursor {
  if (!b || b.s < a.s) return a;
  if (b.s > a.s) return b;
  if (a.f || b.f) return { s: a.s, f: true };
  if (!b.h?.length) return a;
  if (!a.h?.length) return b;
  const h = a.h.slice();
  for (const id of b.h) if (!h.includes(id)) h.push(id);
  return { s: a.s, h };
}

/** Advances `store` for `rootId` across loaded replies, `v=1` commit skew, unread root, and cached summary head. */
export function markThreadOpenRead(
  bus: object,
  store: ThreadReadStore,
  view: Omit<ThreadOpenReadView, 'requestedId' | 'hydrating'>,
  fallbackWm: number | null = null,
  includeUnloadedSummary = true,
): boolean {
  const { rootId, replies, selfId } = view;
  if (!rootId) return false;
  const st = store.state.peek();
  const cachedMsgs = busFeedMsgs.get(bus);
  const rootMsg = view.messagesById?.get(rootId)
    ?? (cachedMsgs && (!st?.sid || cachedMsgs.sid === st.sid) ? cachedMsgs.map.get(rootId) : undefined);
  if (isUnresolvedReply(rootMsg, rootId)) return false;
  const entry = getBusReplySummary(bus, rootId, st?.sid);
  const ch = view.messagesById?.has(rootId) ? view.rootChannel : (entry?.channel ?? view.rootChannel);
  const extra: ThreadReadMessage[] = [];
  let refSeq = 0;
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (!isCommittedRead(r)) continue;
    if (r.seq > refSeq) refSeq = r.seq;
    const upd = finSeq(r.updatedAt);
    if (r.version === 1 && r.seq >= READ_MONOTONIC_SEQ_MAX && upd !== null && upd > r.seq) {
      extra.push(mkRead(r.id, upd));
    }
  }
  const rootSeq = finSeq(entry?.rootSeq);
  const root = rootMsg ?? (rootSeq !== null ? mkRead(rootId, rootSeq) : null);
  const baseRef = st?.b ?? (finSeq(fallbackWm) ?? 0);
  if (root && isCommittedRead(root)) {
    const spaceRef = refSeq || baseRef;
    if (sameReadSpace(spaceRef, root.seq)) {
      if (refSeq === 0) refSeq = root.seq;
      const chCur = acquireChannelReadStore(bus).cursorFor(ch, fallbackWm);
      if (!chCur || isThreadReplyUnread(root, chCur, selfId)) extra.push(root);
    }
  }
  if (refSeq === 0) refSeq = baseRef;
  const sum = entry?.summary;
  const sTs = finSeq(sum?.lastReplyAt);
  if (sum && sTs !== null && sameReadSpace(refSeq, sTs)) {
    const sId = sum.lastReplyId;
    if (includeUnloadedSummary || (sId && replies.some((r) => isCommittedRead(r) && r.id === sId && sTs >= r.seq))) {
      extra.push(mkRead(sId || '', sTs));
    }
  }
  const items = extra.length > 0 ? (replies.length > 0 ? [...replies, ...extra] : extra) : replies;
  return items.length > 0 && store.markThreadRead(rootId, items);
}

/** Snapshots the pre-open thread cursor and marks a thread read once on open (incl. hydration settle) or at bottom. */
export function createThreadOpenRead(bus: object, store: ThreadReadStore): ThreadOpenReadTracker {
  let key = '';
  let sid = '';
  let preOpen: ThreadReadCursor | null = null;
  let settled = false;
  const ensure = (view: ThreadOpenReadView, fallbackWm: number | null): boolean => {
    const st = store.state.peek();
    const k = `${view.requestedId}\0${view.rootId}`;
    const nextSid = st?.sid ?? '';
    if (k !== key || (sid && nextSid && nextSid !== sid)) {
      key = k;
      sid = nextSid;
      preOpen = null;
      settled = false;
    } else if (nextSid) {
      sid = nextSid;
    }
    if (!view.rootId || (st === null && fallbackWm === null)) return false;
    // Omit channelId here so an unresolved pre-hydration activeChannel floor cannot leak in;
    // `entryCursor` merges the resolved `rootChannel` floor via `higherCursor`.
    if (preOpen === null) preOpen = store.cursorFor(view.rootId, fallbackWm);
    return true;
  };
  return {
    reset() { key = ''; sid = ''; preOpen = null; settled = false; },
    entryCursor(view, fallbackWm) {
      if (!ensure(view, fallbackWm) || !preOpen) return null;
      return higherCursor(preOpen, store.channelFloor(view.rootChannel));
    },
    sync(view, fallbackWm, openVisible, atBottom) {
      if (!ensure(view, fallbackWm) || !openVisible) return false;
      if (isUnresolvedReply(view.messagesById?.get(view.rootId), view.rootId)) return false;
      const onOpen = !settled;
      if (!onOpen && !atBottom) return false;
      if (!view.hydrating) settled = true;
      markThreadOpenRead(bus, store, view, fallbackWm, onOpen);
      return true;
    },
  };
}

/** Computes the per-root disjoint unread reply map for `swarm.feed` using the shared `countThreadUnread` rule. */
export function computeFeedThreadUnread(
  graph: Pick<StoreGraphProjection, 'messagesById' | 'repliesByRoot' | 'replySummaries'>,
  store: ThreadReadStore,
  seedWm: number | null,
  pinned: string,
  selfId: string,
  filterReplies: (replies: readonly GraphMessage[]) => readonly GraphMessage[],
  channelId?: string,
  waitingIds?: ReadonlySet<string>,
): ReadonlyMap<string, number> {
  const sums = graph.replySummaries;
  if (graph.repliesByRoot.size === 0 && (!sums || sums.size === 0)) return EMPTY_FEED_UNREAD;
  let next: Map<string, number> | null = null;
  const add = (rootId: string, replies: readonly ThreadReadMessage[], sum?: ReplySummary): void => {
    const cur = store.cursorFor(rootId, seedWm, channelId);
    const n = countThreadUnread(replies, cur, selfId, sum, graph.messagesById.get(rootId)?.seq);
    if (n > 0) addUnreadReplies(next ??= new Map(), rootId, n, replies, cur, selfId, sum, waitingIds);
  };
  for (const [rootId, raw] of graph.repliesByRoot) {
    const sum = sums?.get(rootId);
    if (rootId !== pinned && (raw.length > 0 || sum)) add(rootId, raw.length > 0 ? filterReplies(raw) : EMPTY_READ_REPLIES, sum);
  }
  if (sums) {
    for (const [rootId, sum] of sums) {
      if (rootId !== pinned && !graph.repliesByRoot.has(rootId)) add(rootId, EMPTY_READ_REPLIES, sum);
    }
  }
  return next ?? EMPTY_FEED_UNREAD;
}

const readReserveTop = (sc: HTMLElement, doc = sc.ownerDocument): number => {
  const cs = doc?.defaultView?.getComputedStyle?.(sc);
  const pt = Number.parseFloat(cs?.paddingTop ?? '');
  const sp = Number.parseFloat(cs?.scrollPaddingTop ?? '');
  return Math.max(0, Number.isFinite(pt) ? pt : 0, Number.isFinite(sp) ? sp : 0);
};

/** Scrolls an opened feed to bottom when the `New` divider fits, else to `firstUnreadKey`; `false` if unsized. */
export function positionThreadOnOpen(
  feed: Pick<FeedReadHost, 'scrollerElement' | 'scrollToItem' | 'jumpToLatest'> & Partial<Pick<FeedReadHost, 'pinned' | 'querySelector'>>,
  firstUnreadKey: string | null,
  bottomPx: number,
  peekPx = THREAD_DIVIDER_PEEK_PX,
  doc?: Document,
  preAnchored = false,
): boolean {
  const sc = feed.scrollerElement;
  if (!sc || sc.clientHeight <= 0 || sc.clientWidth <= 0) return false;
  if (!preAnchored) {
    feed.jumpToLatest();
    if (!firstUnreadKey || sc.scrollTop <= 0) return true;
  } else if (!firstUnreadKey) {
    return true;
  }
  const sr = sc.getBoundingClientRect();
  const topEdge = sr.top + readReserveTop(sc, doc);
  if (!preAnchored) {
    const divAtBot = feed.querySelector?.<HTMLElement>('.imp-feed-unread');
    if (divAtBot && sr.height > 0 && divAtBot.getBoundingClientRect().top >= topEdge + DIVIDER_TOP_PAD_PX) return true;
    if (!feed.scrollToItem(firstUnreadKey, { align: 'start' })) { feed.jumpToLatest(); return true; }
  }
  const div = feed.querySelector?.<HTMLElement>('.imp-feed-unread');
  const dist = distBottom(sc);
  const delta = div && sr.height > 0 ? (div.getBoundingClientRect().top - topEdge) - DIVIDER_TOP_PAD_PX : (dist > bottomPx ? -peekPx : 0);
  if (delta < -1 && sc.scrollTop > 0) {
    sc.scrollTop = Math.max(0, sc.scrollTop + delta);
    if (feed.pinned?.peek() && distBottom(sc) > bottomPx) {
      sc.dispatchEvent(new Event('scroll')); // Unpin `<imp-feed>` synchronously before ResizeObserver.
    }
  } else if (dist <= bottomPx) {
    feed.jumpToLatest();
  }
  return true;
}

const READ_BOTTOM_PX = 24;
const READ_EDGE_EPS_PX = 4;
const DIVIDER_TOP_PAD_PX = 12;
const DIVIDER_PEEK_PX = 40;
const TOUCH_OVERSCROLL_PX = 24;

const validWm = (v: number | null | undefined): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null;

const sameReadCur = (a: ThreadReadCursor | null, b: ThreadReadCursor | null): boolean =>
  a === b || Boolean(a && b && cursorEquals(a, b));

/** Vertical box bounds (viewport coordinates) for scroll-past-`New`-bar evaluation. */
export interface VerticalBounds {
  readonly top: number;
  readonly bottom: number;
}

/** Mounted feed row index paired with its viewport-relative vertical bounds. */
export interface MountedRowBounds extends VerticalBounds {
  readonly index: number;
}

/** Geometry snapshot evaluated when scrolling down in a channel with unread roots. */
export interface ScrollReadGeometry {
  readonly rows: readonly StreamRow[];
  readonly dividerIndex: number;
  readonly startIndex?: number;
  readonly viewportTop: number;
  readonly viewportBottom: number;
  readonly divider: VerticalBounds | null;
  readonly mounted: readonly MountedRowBounds[];
  readonly reachedBottom: boolean;
}

function collectRowMessages(rows: readonly StreamRow[], from: number, to: number): GraphMessage[] {
  const out: GraphMessage[] = [];
  for (let i = Math.max(0, from), hi = Math.min(rows.length - 1, to); i <= hi; i++) {
    const row = rows[i]!;
    if (row.kind === 'message' || row.kind === 'audit') out.push(row.message);
    else if (row.kind === 'audit-cluster' && !row.expanded) out.push(...row.messages);
  }
  return out;
}

/** Returns top-level messages read once the user reaches bottom or scrolls the `New` bar past `viewportTop`. */
export function resolveScrolledReadMessages(g: ScrollReadGeometry): readonly GraphMessage[] {
  if (!g.rows.length || g.dividerIndex < 0) return [];
  const from = Math.max(g.dividerIndex, g.startIndex ?? g.dividerIndex);
  if (g.reachedBottom) return collectRowMessages(g.rows, from, g.rows.length - 1);
  if (g.viewportBottom <= g.viewportTop) return [];
  let minVis = Infinity;
  let maxFull = -1;
  for (const m of g.mounted) {
    if (m.bottom > g.viewportTop && m.top < g.viewportBottom && m.index < minVis) minVis = m.index;
    if (m.index >= g.dividerIndex && m.bottom <= g.viewportBottom + READ_EDGE_EPS_PX && m.index > maxFull) maxFull = m.index;
  }
  const past = g.divider
    ? g.divider.bottom <= g.viewportTop + READ_EDGE_EPS_PX
    : (Number.isFinite(minVis) && minVis > g.dividerIndex);
  if (!past) return [];
  const maxRead = Number.isFinite(minVis) ? Math.max(maxFull, minVis - 1) : maxFull;
  return maxRead < from ? [] : collectRowMessages(g.rows, from, maxRead);
}

/** Minimal `<imp-feed>` surface required by `attachFeedChannelRead`. */
export interface FeedReadHost {
  readonly hidden: boolean | string;
  readonly pinned: ReadonlySignal<boolean>;
  readonly scrollerElement: HTMLElement | null;
  unreadAfterKey: string | null;
  jumpToLatest(): void;
  scrollToItem(
    keyOrIdx: string | number,
    opts?: { readonly align?: 'start' | 'center' | 'end' | 'nearest'; readonly focus?: boolean },
  ): boolean;
  querySelector<E extends Element = Element>(sel: string): E | null;
  querySelectorAll<E extends Element = Element>(sel: string): ArrayLike<E>;
  addEventListener(type: string, fn: (ev: Event) => void, opts?: AddEventListenerOptions): void;
}

/** Snapshot passed from `swarm.feed`'s render effect to `FeedChannelReadController.syncRender`. */
export interface FeedReadRenderInput {
  readonly channel: string;
  readonly channelMessages: readonly GraphMessage[];
  readonly rows: readonly StreamRow[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
  readonly headSeq: number;
  readonly complete: boolean;
  readonly seedGate?: ReadSeedGate;
  readonly selfId: string;
  readonly hasFilter: boolean;
  readonly isHydrating: boolean;
  readonly isEmpty: boolean;
  readonly streamChanged: boolean;
  readonly followSend: boolean;
  readonly focusKey: string | null;
  readonly usedDivider: ThreadReadCursor | null;
  readonly applyItems: (
    opts?: { readonly unreadAfterKey: string | null; readonly anchorKey: string | null; readonly followBottom?: boolean },
  ) => { readonly appliedDivider: boolean; readonly anchored: boolean } | void;
  readonly restoreScroll?: () => boolean;
}

/** Undoable result of an explicit active-channel `mark_read` (roots and threads). */
export interface FeedMarkReadResult {
  readonly lastReadSeq: number;
  readonly undo: () => void;
  readonly redo: () => void;
}

/** Controller managing per-channel root read watermarks, `New` divider anchoring, and scroll-past gating. */
export interface FeedChannelReadController {
  readonly channelRead: ThreadReadStore;
  readonly threadRead: ThreadReadStore;
  readonly storeId: () => string;
  seedWatermark(): number | null;
  /** Reactive pre-seed watermark (`null` once `channelRead` is seeded so `cursor.h` governs same-seq ties). */
  fallbackReadSeq(channel: string): number | null;
  dividerFor(channel: string, channelMessages: readonly GraphMessage[], selfId: string): ThreadReadCursor | null;
  isUnread(msg: GraphMessage, cursor: ThreadReadCursor | null, selfId: string): boolean;
  isUnreadMention(messageId: string): boolean;
  unreadCount(): number;
  unreadMentionCount(): number;
  syncRender(input: FeedReadRenderInput): void;
  markActiveRead(): FeedMarkReadResult;
  noteRootSend(targetChannel: string, preSendRoots: readonly GraphMessage[], inChat: boolean): void;
  onChannelMarkedRead(channelId: string, all?: boolean): void;
  clearDivider(): void;
}

const distBottom = (sc: HTMLElement): number => Math.max(0, sc.scrollHeight - sc.clientHeight - sc.scrollTop);

function unreadIn(list: readonly GraphMessage[], cur: ThreadReadCursor | null, selfId: string): GraphMessage[] {
  if (!cur || !list.length) return [];
  const out: GraphMessage[] = [];
  for (let i = 0; i < list.length; i++) {
    const m = list[i]!;
    if (isThreadReplyUnread(m, cur, selfId)) out.push(m);
  }
  return out;
}

function countRootUnreads(
  msgs: readonly GraphMessage[],
  cur: ThreadReadCursor | null,
  selfId: string,
  threadRead?: ThreadReadStore | null,
  waitingIds?: ReadonlySet<string>,
): [number, number, ReadonlySet<string>] {
  if (!cur || !msgs.length) return [0, 0, EMPTY_MENTION_IDS];
  let count = 0;
  let mentions = 0;
  let ids: Set<string> | null = null;
  let seen: Set<string> | null = null;
  for (let i = 0; i < msgs.length; i++) {
    const m = msgs[i]!;
    if (!isChannelRootUnread(m, cur, selfId, threadRead)) continue;
    if (msgs.length > 1 && m.id) {
      if (!seen) seen = new Set<string>();
      if (seen.has(m.id)) continue;
      seen.add(m.id);
    }
    count++;
    const isW = Boolean(m.id && waitingIds?.has(m.id));
    if (classifyAttentionBucket(isW, true, !isW && isDirectSelfMention(m, selfId)) === 'mention') {
      mentions++;
      if (m.id) (ids ??= new Set()).add(m.id);
    }
  }
  return [count, mentions, ids ?? EMPTY_MENTION_IDS];
}

/** Binds persisted per-channel root read gating (passive visits/scrolls keep threads unread; explicit mark-read clears both). */
export function attachFeedChannelRead(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: FeedReadHost;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly bus: object;
  readonly startKey: string;
  readonly paramReadSig: ReadonlySignal<number | null>;
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly onUnreadUi: (count: number) => void;
  /** Invoked when unseeded (`pendingReads` / fallback watermark) state changes without firing `channelRead.state`. */
  readonly onSyncChannels: () => void;
  readonly onBump: () => void;
  /** Optional async server-head probe invoked on explicit channel or global mark-read (aborted on Undo/dispose). */
  readonly probeReadHead?: (channelId: string, all: boolean, signal: AbortSignal, onApplied: () => void) => Promise<unknown> | void;
}): FeedChannelReadController {
  const { doc, wrap, feed, ctx, startKey, paramReadSig, inChatSig } = opts;
  const sig = ctx.signal;
  const channelRead = acquireChannelReadStore(opts.bus);
  const threadRead = acquireThreadReadStore(opts.bus);
  const legacyPersisted = ctx.state.local<number>('persisted', FEED_LAST_READ_STORAGE_KEY, -1);
  channelRead.bind(ctx.state.local<JsonValue>('persisted', CHANNEL_READ_STORAGE_KEY, null), sig);

  const dividerRev = signal(0);
  const storeId = (): string => ctx.state.sync?.peek().storeId?.trim() || 'default';
  const seedWatermark = (): number | null => validWm(paramReadSig.peek()) ?? validWm(legacyPersisted.peek());
  const curFor = (ch: string): ThreadReadCursor | null => channelRead.cursorFor(ch, seedWatermark());

  let visitCh = '';
  let selfId = 'user';
  let captured = false;
  let divRead = false;
  let pendingUnread = false;
  let pendingPos = false;
  let wasEmpty = false;
  let wasFilter = false;
  let hasFilter = false;
  let wasVis = false;
  let awaySinceRender = false;
  let inRender = false;
  let suppress = false;
  let wasInChat = inChatSig.peek();
  let wasHidden = doc.visibilityState === 'hidden';
  let divCur: ThreadReadCursor | null = null;
  let pendingKey: string | null = null;
  let lastKey: string | null | undefined;
  let cRows: readonly StreamRow[] | null = null;
  let cCur: ThreadReadCursor | null = null;
  let cSelf = '';
  let cB: ChannelUnreadBoundary | null = null;
  let msgs: readonly GraphMessage[] = [];
  let allMsgs: ReadonlyMap<string, GraphMessage> = EMPTY_MSG_MAP;
  let replySums: ReadonlyMap<string, ReplySummary> | undefined;
  let rows: readonly StreamRow[] = [];
  let headSeq = 0;
  let liveCount = 0;
  let liveMentions = 0;
  let liveMentionIds: ReadonlySet<string> = EMPTY_MENTION_IDS;
  let syncedMentionIds: ReadonlySet<string> = EMPTY_MENTION_IDS;
  let lastTop = 0;
  let lastCh = 0;
  let prevDist = 0;
  let progTop: number | null = null;
  let boundSc: HTMLElement | null = null;
  let scAc: AbortController | null = null;
  let tx = 0;
  let ty: number | null = null;
  let tBot = false;

  const withRender = <R>(fn: () => R): R => {
    const prev = inRender;
    inRender = true;
    try { return fn(); } finally { inRender = prev; }
  };
  const surfVis = (): boolean => !sig.aborted && !wrap.hidden && wrap.isConnected && doc.visibilityState !== 'hidden'
    && inChatSig.peek() && !wrap.closest('[hidden]') && wrap.clientHeight > 0 && wrap.clientWidth > 0;
  const feedVis = (): boolean => {
    const sc = feed.scrollerElement;
    return surfVis() && !feed.hidden && Boolean(sc && sc.clientHeight > 0 && sc.clientWidth > 0);
  };
  const reserveTop = (sc: HTMLElement): number => readReserveTop(sc, doc);
  const reserveBot = (): number => {
    const log = feed.querySelector<HTMLElement>('.imp-feed-log');
    const pb = log ? Number.parseFloat(doc.defaultView?.getComputedStyle?.(log).paddingBottom ?? '') : 0;
    return Number.isFinite(pb) && pb > 0 ? pb : 0;
  };
  const setDivKey = (key: string | null): void => {
    if (lastKey !== key) { lastKey = key; feed.unreadAfterKey = key; }
  };
  const resetDiv = (clearDom: boolean): void => {
    divCur = null;
    divRead = false;
    pendingUnread = false;
    pendingPos = false;
    pendingKey = null;
    if (clearDom) setDivKey(null);
  };
  const recScroll = (prog: boolean): void => {
    const sc = feed.scrollerElement;
    if (!sc || sc.clientHeight <= 0) return;
    lastTop = sc.scrollTop;
    lastCh = sc.clientHeight;
    prevDist = distBottom(sc);
    if (prog) progTop = sc.scrollTop;
  };
  const runProg = (fn: () => void): void => {
    const prev = suppress;
    suppress = true;
    try { fn(); } finally { recScroll(true); suppress = prev; }
  };
  let cTh: PersistedThreadReadState | null = null;
  const boundaryOf = (cur: ThreadReadCursor | null, rs = rows): ChannelUnreadBoundary | null => {
    if (!cur) return null;
    const thSt = threadRead.state.peek();
    if (thSt && rs === cRows && cur === cCur && selfId === cSelf && thSt === cTh) return cB;
    const b = findChannelUnreadBoundary(rs, cur, selfId, startKey, threadRead);
    if (rs === rows && cur === divCur) { cRows = rs; cCur = cur; cSelf = selfId; cTh = thSt; cB = b; }
    return b;
  };
  const bumpGrouping = (b: ChannelUnreadBoundary | null, cur: ThreadReadCursor | null, rs: readonly StreamRow[]): void => {
    const row = b && cur ? rs[b.firstUnreadIndex] : undefined;
    if (!row || !cur) return;
    if (
      (row.kind === 'message' && row.compact)
      || (row.kind === 'audit-cluster' && row.messages.some((m) => !isChannelRootUnread(m, cur, selfId, threadRead)))
    ) {
      dividerRev.value = dividerRev.peek() + 1;
    }
  };
  const applyDiv = (cur: ThreadReadCursor | null, rs = rows): ChannelUnreadBoundary | null => {
    const b = hasFilter ? null : boundaryOf(cur, rs);
    setDivKey(b?.unreadAfterKey ?? null);
    return b;
  };

  const positionOnEntry = (firstKey: string | null, preAnchored = false): void => {
    const sc = feed.scrollerElement;
    if (!feedVis() || !sc) { pendingPos = true; pendingKey = firstKey; return; }
    pendingPos = false;
    pendingKey = null;
    wasVis = true;
    runProg(() => {
      // Stay pinned at bottom when the `New` bar and unread tail fit; unreads remain scroll-gated.
      positionThreadOnOpen(feed, firstKey, READ_BOTTOM_PX, DIVIDER_PEEK_PX, doc, preAnchored);
    });
  };

  const recompute = (): void => {
    const vids = readBusWaiting(opts.bus, false)?.viewerIds;
    [liveCount, liveMentions, liveMentionIds] = countRootUnreads(msgs, visitCh ? curFor(visitCh) : null, selfId, threadRead, vids);
    pendingUnread = liveCount > 0;
    if (!pendingUnread && divCur) divRead = true;
  };
  const syncMentionRows = (): void => {
    syncMountedUnreadMentions(feed, syncedMentionIds, liveMentionIds, allMsgs);
    syncedMentionIds = liveMentionIds;
  };
  const syncUi = (channels: boolean): void => {
    syncMentionRows();
    opts.onUnreadUi(liveCount);
    if (channels) opts.onSyncChannels();
    opts.onBump();
  };
  const markUnreadRoots = (chId: string, list: readonly GraphMessage[]): boolean => {
    const toMark = unreadIn(list, curFor(chId), selfId);
    return toMark.length > 0 && channelRead.markThreadRead(chId, toMark);
  };
  const advanceRead = (list: readonly GraphMessage[]): void => {
    if (!visitCh || !list.length) return;
    const prevSt = channelRead.state.peek();
    const changed = withRender(() => {
      const ok = markUnreadRoots(visitCh, list);
      if (ok) recompute();
      return ok;
    });
    if (changed) syncUi(channelRead.state.peek() === prevSt);
  };
  const markBottom = (): void => {
    if (pendingUnread && !hasFilter && visitCh && feedVis()) advanceRead(msgs);
  };

  const onScroll = (): void => {
    if (sig.aborted || suppress) return;
    if (!pendingUnread) { progTop = null; return; }
    const sc = feed.scrollerElement;
    if (!sc || sc.clientHeight <= 0) { wasVis = false; return; }
    const top = sc.scrollTop;
    const ch = sc.clientHeight;
    const dist = distBottom(sc);
    if (!wasVis) {
      if (feedVis()) { wasVis = true; lastTop = top; lastCh = ch; prevDist = dist; progTop = null; }
      return;
    }
    if (progTop !== null) {
      const p = progTop;
      progTop = null;
      if (Math.abs(top - p) <= 1.5) { lastTop = top; lastCh = ch; prevDist = dist; return; }
    }
    // Ignore viewport-shrink keyboard scroll compensation where the bottom edge (top + ch) did not advance.
    const down = top > lastTop + 1 && (lastCh <= 0 || top + ch > lastTop + lastCh + 1);
    const wasAbove = prevDist > READ_BOTTOM_PX;
    lastTop = top;
    lastCh = ch;
    prevDist = dist;
    if (!down || hasFilter || pendingPos || !feedVis()) return;
    // Ignore auto-follow/ResizeObserver flushes that stay pinned at bottom; overscroll handles those.
    if (!wasAbove && dist <= READ_BOTTOM_PX) return;
    if (wasAbove && dist <= READ_BOTTOM_PX) { advanceRead(msgs); return; }
    const divB = boundaryOf(divCur ?? curFor(visitCh));
    if (!divB) return;
    const divEl = feed.querySelector<HTMLElement>('.imp-feed-unread');
    const items = feed.querySelectorAll<HTMLElement>('.imp-feed-item[data-index]');
    if (!divEl) {
      let maxIdx = -1;
      for (let i = 0; i < items.length; i++) {
        const idx = Number(items[i]!.dataset['index']);
        if (idx > maxIdx) maxIdx = idx;
      }
      if (maxIdx <= divB.firstUnreadIndex) return;
    }
    const sr = sc.getBoundingClientRect();
    const topEdge = sr.top + reserveTop(sc);
    const dr = divEl?.getBoundingClientRect() ?? null;
    if (dr && dr.bottom > topEdge + READ_EDGE_EPS_PX) return;
    const mounted: MountedRowBounds[] = [];
    for (let i = 0; i < items.length; i++) {
      const el = items[i]!;
      const idx = Number(el.dataset['index']);
      if (Number.isInteger(idx) && idx >= 0) {
        const r = el.getBoundingClientRect();
        mounted.push({ index: idx, top: r.top, bottom: r.bottom });
      }
    }
    advanceRead(resolveScrolledReadMessages({
      rows,
      dividerIndex: divB.firstUnreadIndex,
      viewportTop: topEdge,
      viewportBottom: sr.bottom - reserveBot(),
      divider: dr ? { top: dr.top, bottom: dr.bottom } : null,
      mounted,
      reachedBottom: false,
    }));
  };

  const bindScroller = (): void => {
    const sc = feed.scrollerElement;
    if (sc === boundSc) return;
    scAc?.abort();
    scAc = null;
    boundSc = sc;
    ty = null;
    if (!sc || sig.aborted) return;
    const ac = (scAc = new AbortController());
    const ls = { passive: true, signal: ac.signal } as const;
    sc.addEventListener('scroll', onScroll, ls);
    sc.addEventListener('wheel', (ev) => {
      const w = ev as WheelEvent;
      if (w.deltaY > 0 && !w.ctrlKey && pendingUnread && !pendingPos && distBottom(sc) <= READ_BOTTOM_PX) markBottom();
    }, ls);
    sc.addEventListener('touchstart', (ev) => {
      const t = (ev as TouchEvent).touches?.[0];
      if (!t || !pendingUnread || pendingPos) { ty = null; return; }
      tx = t.clientX;
      ty = t.clientY;
      tBot = distBottom(sc) <= READ_BOTTOM_PX;
    }, ls);
    sc.addEventListener('touchmove', (ev) => {
      const t = ty !== null && tBot && pendingUnread ? (ev as TouchEvent).touches?.[0] : undefined;
      if (!t || ty === null) return;
      const dy = ty - t.clientY;
      if (dy >= TOUCH_OVERSCROLL_PX && dy > Math.abs(tx - t.clientX) && distBottom(sc) <= READ_BOTTOM_PX) {
        ty = null;
        markBottom();
      }
    }, ls);
    const end = (): void => { ty = null; };
    sc.addEventListener('touchend', end, ls);
    sc.addEventListener('touchcancel', end, ls);
  };

  sig.addEventListener('abort', () => { scAc?.abort(); scAc = null; boundSc = null; }, { once: true });
  feed.addEventListener('imp-pin-change', (ev) => {
    bindScroller();
    if (!suppress && (ev as CustomEvent<{ readonly pinned?: boolean }>).detail?.pinned) onScroll();
  }, { signal: sig });
  feed.addEventListener('keydown', (ev) => {
    const k = ev as KeyboardEvent;
    const t = k.target as { isContentEditable?: boolean; tagName?: string; closest?: (s: string) => Element | null } | null;
    if (k.defaultPrevented || k.isComposing || k.ctrlKey || k.metaKey || k.altKey || !pendingUnread || pendingPos) return;
    if (t && (t.isContentEditable || t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT')) return;
    const sp = k.key === ' ' && !k.shiftKey;
    if (
      (k.key !== 'ArrowDown' && k.key !== 'PageDown' && k.key !== 'End' && !sp)
      || (sp && t?.closest?.('button,a[href],imp-button,[role="button"]'))
    ) return;
    const sc = feed.scrollerElement;
    if (sc && sc.clientHeight > 0 && distBottom(sc) <= READ_BOTTOM_PX) markBottom();
  }, { capture: true, signal: sig });

  const reenter = (clearRead: boolean): void => {
    if (!visitCh || !captured) return;
    bindScroller();
    recompute();
    if (pendingUnread && !hasFilter) {
      const sc = feed.scrollerElement;
      const cur = curFor(visitCh);
      // Preserve a saved mid-feed reading anchor when returning from another view or tab;
      // only reposition to the `New` bar when entry positioning is pending or the feed was pinned.
      const pos = pendingPos || feed.pinned.peek() || Boolean(sc && sc.clientHeight > 0 && distBottom(sc) <= READ_BOTTOM_PX);
      const moved = Boolean(cur && !sameReadCur(cur, divCur));
      if (moved) { divCur = cur; divRead = false; }
      const b = applyDiv(divCur);
      if (moved) bumpGrouping(b, divCur, rows);
      if (pos) positionOnEntry(b?.firstUnreadKey ?? null);
      else recScroll(false);
    } else if (clearRead && !pendingUnread && divRead) {
      resetDiv(true);
    }
    if (pendingPos) queueMicrotask(() => { if (!sig.aborted && pendingPos && feedVis()) positionOnEntry(pendingKey); });
    syncUi(false);
  };

  doc.addEventListener('visibilitychange', () => {
    const h = doc.visibilityState === 'hidden';
    if (wasHidden && !h) reenter(false);
    wasHidden = h;
  }, { signal: sig });

  if (typeof ResizeObserver === 'function') {
    const ro = new ResizeObserver(() => {
      bindScroller();
      const vis = feedVis();
      if (vis) {
        if (pendingPos) positionOnEntry(pendingKey);
        else if (!wasVis) recScroll(true);
      }
      wasVis = vis;
    });
    ro.observe(wrap);
    ro.observe(feed as unknown as Element);
    sig.addEventListener('abort', () => ro.disconnect(), { once: true });
  }

  effect(() => {
    const now = inChatSig.value;
    if (!now) {
      wasVis = false;
      awaySinceRender = true;
    } else if (!wasInChat) {
      untrack(() => reenter(true));
    }
    wasInChat = now;
  }, { signal: sig, owner: ctx.owner });

  // Sync root unread UI on late watermark hydration or cross-tab `channelRead` updates without re-projecting rows.
  // Channel drawer/breadcrumb/nav badges subscribe directly to `channelRead` and `threadRead` via `createBusUnreadTracker`.
  let init = false;
  effect(() => {
    const st = channelRead.state.value;
    void threadRead.state.value;
    void paramReadSig.value;
    void legacyPersisted.value;
    if (!init) { init = true; return; }
    if (inRender || !visitCh) return;
    untrack(() => {
      const cur = !captured && rows.length && !hasFilter ? curFor(visitCh) : null;
      if (cur) captured = true;
      const wasPend = pendingUnread;
      recompute();
      if (cur && pendingUnread) {
        divCur = cur;
        divRead = false;
        const b = applyDiv(cur);
        bumpGrouping(b, cur, rows);
        positionOnEntry(b?.firstUnreadKey ?? null);
      } else if (!wasPend && pendingUnread) {
        recScroll(false);
      } else if (wasPend && pendingUnread && divCur && !hasFilter) {
        bumpGrouping(applyDiv(divCur), divCur, rows);
      }
      syncUi(st === null);
    });
  }, { signal: sig, owner: ctx.owner });

  // Re-sync `onUnreadUi` once the sibling channel tracker publishes its updated bus rollup
  // (e.g. opening a 0-reply unread root where `threadUnread.counts` does not change).
  let initBus = false;
  let prevVids: ReadonlySet<string> = EMPTY_MENTION_IDS;
  effect(() => {
    getBusChannelUnread(opts.bus, visitCh, true);
    const vids = readBusWaiting(opts.bus, true)?.viewerIds ?? EMPTY_MENTION_IDS;
    const waitChanged = !sameIdSet(prevVids, vids);
    prevVids = vids;
    if (!initBus) { initBus = true; return; }
    if (!inRender && visitCh && !sig.aborted) {
      untrack(() => {
        if (waitChanged) { recompute(); syncMentionRows(); }
        opts.onUnreadUi(liveCount);
      });
    }
  }, { signal: sig, owner: ctx.owner });

  const probeAcs = new Map<string, AbortController>();
  sig.addEventListener('abort', () => {
    for (const ac of probeAcs.values()) ac.abort();
    probeAcs.clear();
  }, { once: true });
  const startProbe = (chId: string, all: boolean, onApplied: () => void): AbortController | null => {
    if (!opts.probeReadHead || sig.aborted) return null;
    const key = all ? '' : chId;
    probeAcs.get(key)?.abort();
    const ac = new AbortController();
    const drop = (): void => { if (probeAcs.get(key) === ac) probeAcs.delete(key); };
    probeAcs.set(key, ac);
    ac.signal.addEventListener('abort', drop, { once: true });
    const pending = opts.probeReadHead(chId, all, ac.signal, onApplied);
    if (pending) void pending.then(drop, drop);
    else drop();
    return ac;
  };
  const syncMarkedActive = (syncUnseeded: boolean): void => {
    recompute();
    if (!pendingUnread) resetDiv(true);
    syncUi(syncUnseeded);
  };

  return {
    channelRead,
    threadRead,
    storeId,
    seedWatermark,
    fallbackReadSeq(ch) {
      if (channelRead.state.value) return null;
      void paramReadSig.value;
      void legacyPersisted.value;
      void threadRead.state.value;
      const fb = curFor(ch)?.s ?? null;
      const fl = threadRead.channelFloor(ch)?.s ?? null;
      return fb === null ? null : (fl === null ? fb : Math.max(fb, fl));
    },
    isUnread: (m, c, s) => isChannelRootUnread(m, c, s, threadRead),
    isUnreadMention: (id) => liveMentionIds.has(id),
    unreadCount: () => liveCount,
    unreadMentionCount: () => liveMentions,
    clearDivider: () => setDivKey(null),
    dividerFor(ch, chMsgs, sid) {
      void dividerRev.value;
      if (ch === visitCh && captured) return divCur;
      const cur = curFor(ch);
      return cur && countRootUnreads(chMsgs, cur, sid, threadRead)[0] > 0 ? cur : null;
    },
    syncRender: (inp) => withRender(() => {
      bindScroller();
      const seedWm = seedWatermark();
      const sid = storeId();
      busFeedMsgs.set(opts.bus, { sid, map: inp.messagesById });
      const gate = inp.seedGate;
      const canSeed = inp.complete && (gate ? gate.canSeed : true);
      if (canSeed) {
        const partial = gate?.partial === true;
        const headMarkers = partial ? collectSummarySeedMarkers(inp.replySummaries, inp.headSeq) : undefined;
        channelRead.seed({
          storeId: sid,
          ...(gate?.storeUid ? { storeUid: gate.storeUid } : {}),
          messagesById: inp.messagesById,
          headSeq: inp.headSeq,
          complete: true,
          ...(partial ? { partial: true } : {}),
          ...(headMarkers ? { headMarkers } : {}),
          watermark: seedWm,
        });
      }
      const chChanged = visitCh !== inp.channel;
      const filterCleared = !chChanged && wasFilter && !inp.hasFilter;
      const sc = feed.scrollerElement;
      const wasAway = awaySinceRender;
      const pinnedClean = !chChanged && !wasAway && captured && !pendingUnread && !pendingPos && !wasFilter && !inp.hasFilter
        && (wasEmpty ? surfVis() : (feedVis() && Boolean(sc && (feed.pinned.peek() || (!isScrollGestureActive(sc) && distBottom(sc) <= READ_BOTTOM_PX)))));
      if (chChanged) {
        visitCh = inp.channel;
        captured = false;
        wasEmpty = false;
        progTop = null;
        resetDiv(false);
      }
      msgs = inp.channelMessages;
      allMsgs = inp.messagesById;
      replySums = inp.replySummaries;
      rows = inp.rows;
      selfId = inp.selfId;
      headSeq = inp.headSeq;
      hasFilter = wasFilter = inp.hasFilter;
      if (inp.isHydrating || inp.isEmpty) {
        if (inp.isEmpty && !inp.isHydrating) {
          if (canSeed && !captured && curFor(inp.channel)) captured = true;
          wasEmpty = canSeed && !inp.hasFilter && !msgs.length;
          wasVis = false;
        } else {
          wasVis = feedVis();
        }
        awaySinceRender = wasEmpty ? !surfVis() : !wasVis;
        recompute();
        syncMentionRows();
        opts.onUnreadUi(liveCount);
        return;
      }
      wasEmpty = false;
      if (pinnedClean) markUnreadRoots(inp.channel, msgs);
      const liveCur = curFor(inp.channel);
      recompute();
      let justUnread = false;
      if (!captured && liveCur && (canSeed || pendingUnread || !gate)) {
        captured = true;
        if (pendingUnread) { divCur = liveCur; divRead = false; justUnread = true; }
      } else if (!pinnedClean && pendingUnread && (!divCur || divRead) && liveCur) {
        divCur = liveCur;
        divRead = false;
        if ((wasAway || !feedVis()) && feed.pinned.peek()) justUnread = true;
      }
      opts.onUnreadUi(liveCount); // Settle feedBar height before measuring scroller.clientHeight.
      const atomic = inp.applyItems.length > 0;
      const b = atomic ? (hasFilter ? null : boundaryOf(divCur, rows)) : applyDiv(divCur, rows);
      const nextDivKey = b?.unreadAfterKey ?? null;
      const wantEntry = !inp.focusKey && !inp.followSend && (chChanged || justUnread || filterCleared);
      const entryKey = wantEntry && pendingUnread && !hasFilter ? (boundaryOf(liveCur, rows)?.firstUnreadKey ?? null) : null;
      if (!sameReadCur(divCur, inp.usedDivider)) bumpGrouping(b, divCur, rows);
      runProg(() => {
        const res = atomic
          ? inp.applyItems({
              unreadAfterKey: nextDivKey,
              anchorKey: filterCleared ? null : entryKey,
              followBottom: !inp.focusKey && inp.followSend,
            })
          : inp.applyItems();
        if (atomic) {
          if (res?.appliedDivider) lastKey = nextDivKey;
          else setDivKey(nextDivKey);
        }
        syncMentionRows();
        if (inp.focusKey) {
          pendingPos = false;
          pendingKey = null;
          if (inp.streamChanged) feed.jumpToLatest();
          feed.scrollToItem(inp.focusKey, { align: 'center', focus: true });
        } else if (inp.followSend) {
          pendingPos = false;
          pendingKey = null;
          if (!res?.appliedDivider) feed.jumpToLatest();
        } else if (filterCleared && inp.restoreScroll?.()) {
          pendingPos = false;
          pendingKey = null;
        } else if (wantEntry) {
          const sc = feed.scrollerElement;
          const alreadyAtBot = Boolean(!entryKey && res?.appliedDivider && feed.pinned.peek() && sc && sc.clientHeight > 0 && distBottom(sc) <= 1);
          positionOnEntry(entryKey, Boolean(res?.anchored) || alreadyAtBot);
        } else if (inp.streamChanged) {
          feed.jumpToLatest();
        } else if (pendingPos && pendingUnread && !hasFilter && !pendingKey && b) {
          pendingKey = b.firstUnreadKey;
        }
      });
      wasVis = feedVis();
      awaySinceRender = !wasVis;
    }),
    markActiveRead() {
      const chId = visitCh;
      const snap = { messagesById: allMsgs, headSeq, ...(replySums ? { replySummaries: replySums } : {}) };
      const prevCh: PersistedThreadReadState | null = channelRead.state.peek();
      const prevTh: PersistedThreadReadState | null = threadRead.state.peek();
      const prevDiv = divCur;
      const prevRead = divRead;
      const prevPend = pendingUnread;
      let afterCh: PersistedThreadReadState | null = null;
      let afterTh: PersistedThreadReadState | null = null;
      let myProbe: AbortController | null = null;
      const apply = (restore: boolean): void => {
        const beforeCh = channelRead.state.peek();
        const beforeTh = threadRead.state.peek();
        const changed = withRender(() => {
          let ok = false;
          if (restore) {
            batch(() => {
              channelRead.restore(afterCh);
              threadRead.restore(afterTh);
            });
          } else if (chId) {
            ok = markBusChannelRead(opts.bus, chId, snap, storeId());
          }
          if (chId) notifyChannelMarkedRead(opts.bus, chId);
          if (visitCh === chId) { resetDiv(true); recompute(); }
          return ok;
        });
        syncUi(changed && channelRead.state.peek() === beforeCh && threadRead.state.peek() === beforeTh);
      };
      apply(false);
      afterCh = channelRead.state.peek();
      afterTh = threadRead.state.peek();
      if (chId) {
        myProbe = startProbe(chId, false, () => {
          afterCh = channelRead.state.peek();
          afterTh = threadRead.state.peek();
          if (visitCh === chId) syncMarkedActive(afterCh === null && afterTh === null);
        });
      }
      const lastReadSeq = Math.max(
        headSeq,
        chId ? (curFor(chId)?.s ?? 0) : 0,
        chId ? (threadRead.channelFloor(chId)?.s ?? 0) : 0,
        0,
      );
      return {
        lastReadSeq,
        undo: () => {
          myProbe?.abort();
          const beforeCh = channelRead.state.peek();
          const beforeTh = threadRead.state.peek();
          withRender(() => {
            batch(() => {
              channelRead.restore(prevCh);
              threadRead.restore(prevTh);
            });
            if (visitCh === chId) {
              divCur = prevDiv;
              divRead = prevRead;
              pendingUnread = prevPend;
              applyDiv(divCur);
              recompute();
              recScroll(false);
            }
          });
          syncUi((beforeCh === null && prevCh === null) || (beforeTh === null && prevTh === null));
        },
        redo: () => apply(afterCh !== null && afterTh !== null),
      };
    },
    noteRootSend(targetCh, preRoots, inChat) {
      if (!inChat || !targetCh || targetCh !== visitCh || !surfVis()) return;
      const before = channelRead.state.peek();
      const changed = withRender(() => {
        const ok = preRoots.length > 0 && markUnreadRoots(targetCh, preRoots);
        pendingPos = false;
        pendingKey = null;
        recompute();
        divCur = pendingUnread ? curFor(targetCh) : null;
        divRead = false;
        applyDiv(divCur);
        return ok;
      });
      syncUi(changed && channelRead.state.peek() === before);
    },
    onChannelMarkedRead(chId, all = false) {
      const target = chId || visitCh;
      if (target) {
        startProbe(target, all, () => {
          if (all || target === visitCh) {
            syncMarkedActive(channelRead.state.peek() === null && threadRead.state.peek() === null);
          }
        });
      }
      if (!all && chId !== visitCh) return;
      syncMarkedActive(false);
    },
  };
}

// --- Eager chat-filter shell (heavy tag/waiting/working engine lazy-loads from search_tags.js) ---

export const HAS_UNREAD_TAG_RE = /(?:^|\s)#unread(?:\s|$)/i;
export const HAS_WORKING_TAG_RE = /(?:^|\s)#working(?:\s|$)/i;
export const HAS_WAITING_TAG_RE = /(?:^|\s)#waiting(?::\S*)?(?:\s|$)/i;
const HAS_WAITING_TOKEN_RE = /(?:^|\s)waiting:\S*/i;

const hasShortcut = (s: ChatFilterShortcuts): boolean => s.unread || s.mentions || s.working || s.waiting;

const IS_WORKING_TOKEN_RE = /(?:^|\s)is:working(?:\s|$)/i;

/** Returns true when a root message is unread itself or has unread thread replies. */
export function isRootMessageUnread(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
): boolean {
  if ((unreadReplies?.get(msg.id) ?? 0) > 0) return true;
  if (isRootReadByThread(msg, threadStore)) return false;
  if (channelCursor) {
    if (!isThreadReplyUnread(msg, channelCursor, selfId)) return false;
    return watermark === null || msg.seq > watermark;
  }
  if (watermark === null || msg.pending || msg.status === 'failed') return false;
  const selfLower = normalizeUserHandle(selfId) || 'user';
  return msg.author.toLowerCase() !== selfLower && msg.seq > watermark;
}

/** Disjoint `waiting > mention > unread` message counts for a root message and its thread. */
export interface RootAttentionCounts {
  readonly waiting: number;
  readonly mention: number;
  readonly unread: number;
}

/** Computes disjoint `waiting > mention > unread` message counts for one root and its thread replies. */
export function countRootAttention(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
  waiting?: Pick<WaitingProjection, 'viewerIds' | 'viewerByThread'> | null,
): RootAttentionCounts {
  const repTotal = clampUnreadCount(unreadReplies?.get(msg.id));
  let mention = clampUnreadCount(getUnreadMentions(unreadReplies).get(msg.id), repTotal);
  let unread = repTotal - mention;
  const rootW = Boolean(msg.id && waiting?.viewerIds.has(msg.id));
  const rootU = !rootW && isRootMessageUnread(msg, watermark, selfId, undefined, channelCursor, threadStore);
  const b = classifyAttentionBucket(rootW, rootU, rootU && isDirectSelfMention(msg, selfId));
  if (b === 'mention') mention++;
  else if (b === 'unread') unread++;
  return { waiting: waiting?.viewerByThread.get(msg.id)?.size ?? (rootW ? 1 : 0), mention, unread };
}

/** Returns true when a root message is an unread direct viewer mention or has unread mention replies. */
export function isRootMessageMentionUnread(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
  waiting?: Pick<WaitingProjection, 'viewerIds' | 'viewerByThread'> | null,
): boolean {
  return countRootAttention(msg, watermark, selfId, unreadReplies, channelCursor, threadStore, waiting).mention > 0;
}

let feedFilterSeq = 0;
const EMPTY_ID_SET: ReadonlySet<string> = new Set();
const EMPTY_WAITING_MAP: ReadonlyMap<string, readonly RolledWait[]> = new Map();

function countViewerWaiting(
  messages: readonly GraphMessage[],
  waitingByThread: ReadonlyMap<string, readonly RolledWait[]>,
): number {
  if (waitingByThread.size === 0 || messages.length === 0) return 0;
  const vbt = waitingProjectionOf(waitingByThread)?.viewerByThread;
  const seen = new Set<string>();
  let total = 0;
  for (const m of messages) {
    if (seen.has(m.id)) continue;
    seen.add(m.id);
    if (vbt) total += vbt.get(m.id)?.size ?? 0;
    else if (waitingByThread.get(m.id)?.some((r) => r.isMe)) total += 1;
  }
  return total;
}

export interface SwarmChatFilterEngine {
  readonly isActiveWorkNode: (node: NodeRecord) => boolean;
  readonly collectWorkingRootIds: typeof import('./search_tags.js').collectWorkingRootIds;
  readonly filterChatMessages: typeof import('./search_tags.js').filterChatMessages;
  readonly buildFeedSearchItems: (
    messages: readonly GraphMessage[],
    opts: Parameters<typeof import('./search_tags.js').buildFeedSearchItems>[1],
  ) => readonly PageSearchItem[];
  readonly projectWaitingByThread: (
    bus: object,
    messagesById: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId' | 'about'>>,
    workNodes: readonly NodeRecord[],
    edges: readonly EdgeRecord[] | undefined,
    derivedByThread: ReadonlyMap<string, readonly DerivedWorkRef[]> | undefined,
    selfId: string,
    replySummaries?: ReadonlyMap<string, ReplySummary>,
  ) => ReadonlyMap<string, readonly RolledWait[]>;
}
const chatFilterEngineSig = signal<SwarmChatFilterEngine | null>(null);
let chatFilterLoadP: Promise<unknown> | null = null;
export function registerChatFilterEngine(engine: SwarmChatFilterEngine): void {
  if (chatFilterEngineSig.peek() !== engine) chatFilterEngineSig.value = engine;
}
function requestChatFilterEngine(): void {
  if (chatFilterEngineSig.peek() || chatFilterLoadP) return;
  chatFilterLoadP = import('./search_tags.js').catch(() => { chatFilterLoadP = null; });
}

export function registerFeedPageSearch(opts: {
  readonly wrap: HTMLElement;
  readonly signal: AbortSignal;
  readonly filterActive: ReadonlySignal<boolean>;
  readonly getFilter: () => string;
  readonly applyFilter: (q: string) => void;
  readonly clearFilter: () => void;
  readonly readState: () => {
    readonly messages: readonly GraphMessage[];
    readonly selfId: string;
    readonly repliesByRoot: ReadonlyMap<string, readonly GraphMessage[]>;
    readonly unreadIds: ReadonlySet<string>;
    readonly workingIds: ReadonlySet<string>;
    readonly waitingByThread: ReadonlyMap<string, readonly RolledWait[]>;
  };
  readonly onOpen?: () => void;
}): () => void {
  const { wrap } = opts;
  let seq = 0;
  const version = computed(() => { opts.readState(); return ++seq; });
  const getFeed = (): ImpFeed<StreamRow> | null => wrap.querySelector?.<ImpFeed<StreamRow>>('imp-feed') ?? null;
  return registerPageSearch(wrap, {
    id: 'swarm.feed',
    label: 'Search Chat',
    placeholder: 'Search messages or #tag\u2026',
    version,
    filterActive: opts.filterActive,
    getTags: () => CHAT_SEARCH_TAGS,
    getFilter: opts.getFilter,
    applyFilter: opts.applyFilter,
    clearFilter: opts.clearFilter,
    getItems: () => {
      opts.onOpen?.();
      const st = untrack(opts.readState);
      const cat = getFeed()?.getAttribute('aria-label')?.trim() || 'Chat';
      const eng = chatFilterEngineSig.peek();
      if (!eng) { requestChatFilterEngine(); return []; }
      return eng.buildFeedSearchItems(st.messages, { ...st, category: cat, getFeed });
    },
  }, opts.signal);
}

/** Wires `<imp-filter-box>`, URL `?q=`/`?filter=` state, live `Unread`/`Working` projection & topbar trigger for `swarm.feed`. */
export function createFeedFilterController(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly ctx: WidgetContext;
  readonly bus: SwarmSharedBus;
  readonly paramsSig: ReadonlySignal<JsonObject>;
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly taskQuery: ReturnType<typeof queryNodes>;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getDerivedByThread?: () => ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly getWaitingByThread?: () => ReadonlyMap<string, readonly RolledWait[]>;
  readonly trackWaiting?: boolean;
  readonly onBeforeWaitingToggle?: (next: boolean) => void;
  readonly onWaitingSync?: (state: { readonly active: boolean; readonly count: number }) => void;
}) {
  defineFilterBox();
  const { doc, wrap, bar, ctx, bus, paramsSig, inChatSig, taskQuery } = opts;
  const sig = ctx.signal;

  const box = doc.createElement('imp-filter-box') as ImpFilterBox;
  box.id = `swarm-feed-filter-${++feedFilterSeq}`;
  box.className = 'swarm-feed-filter';
  box.size = 'sm';
  box.placeholder = 'Filter messages, @agent, waiting:me, tag';
  box.setAttribute('aria-label', 'Filter messages');
  box.shortcuts = buildChatFilterShortcuts(EMPTY_CHAT_SHORTCUTS);

  // Keep shared route aligned when Workbench clears omitted empty params (`q`, `filter`) or navigates Back.
  const unsub = ctx.params.subscribe((next) => {
    if (typeof next['view'] !== 'string') return;
    const nextQ = typeof next['q'] === 'string' ? next['q'] : '';
    const nextFilter = typeof next['filter'] === 'string' ? next['filter'] : '';
    const cur = bus.route.peek();
    if (cur.view !== next['view'] || cur.q !== nextQ || cur.filter !== nextFilter) {
      bus.route.value = { ...cur, view: next['view'], q: nextQ, filter: nextFilter };
    }
  });
  sig.addEventListener('abort', unsub, { once: true });

  const qSig = computed(() => (inChatSig.value ? readRouteParam(paramsSig.value, bus.route.value, 'q', '') : ''));
  const rawFilterSig = computed(() => (inChatSig.value ? readRouteParam(paramsSig.value, bus.route.value, 'filter', '') : ''));
  const shortcutsSig = computed(() => parseChatFilter(rawFilterSig.value));
  const needsUnreadSig = computed(() => shortcutsSig.value.unread || shortcutsSig.value.mentions || HAS_UNREAD_TAG_RE.test(qSig.value));
  const hasFilterSig = computed(() => qSig.value.trim().length > 0 || hasShortcut(shortcutsSig.value));

  const activeThreadsSig = signal<ReadonlySet<string>>(EMPTY_ID_SET);
  const goalQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
  const hasUnreadSig = signal(false);
  const channelStore = acquireChannelReadStore(bus);
  const threadStore = acquireThreadReadStore(bus);
  const readChannelCursor = (activeChannel: string, wm: number | null): ThreadReadCursor | null =>
    channelStore.state.value ? channelStore.cursorFor(activeChannel, wm) : null;

  let goalStarted = false;
  const ensureGoals = (): void => {
    if (goalStarted || sig.aborted) return;
    goalStarted = true;
    goalQuerySig.value = queryNodes(ctx.state, undefined, sig, ['goal']);
  };

  let lastRouteQ = '';
  let lastRouteFilter = '';
  let uiShortcuts: ChatFilterShortcuts = EMPTY_CHAT_SHORTCUTS;

  const topbar = createFeedTopbarSync({
    wrap,
    bar,
    filterBox: box,
    signal: sig,
    isActive: () => hasFilterSig.peek(),
  });

  const setQuery = (q: string, replace = true): void => {
    if (!box.open && q.trim().length > 0) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q }, { replace });
  };
  const setFilterState = (q: string, filter: string, replace = true): void => {
    uiShortcuts = parseChatFilter(filter);
    opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
    if (!box.open && q.trim().length > 0) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q, filter: serializeChatFilter(uiShortcuts) }, { replace });
  };
  const clearAll = (collapse = false): void => {
    uiShortcuts = EMPTY_CHAT_SHORTCUTS;
    opts.onWaitingSync?.({ active: false, count: waitingCountSig.peek() });
    if (box.value !== '') box.value = '';
    if (Array.isArray(box.shortcuts) && box.shortcuts.some((s) => s.active)) {
      box.shortcuts = box.shortcuts.map((s) => (s.active ? { ...s, active: false } : s));
    }
    if (collapse) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q: '', filter: '' }, { replace: true });
  };

  box.addEventListener('imp-input', (ev) => {
    const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
    setQuery(typeof d?.value === 'string' ? d.value : box.value, true);
  }, { signal: sig });
  box.addEventListener('imp-toggle', (ev) => {
    const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
    const ids = d?.activeShortcuts ?? box.activeShortcuts;
    const rawU = ids.includes('unread'), rawM = ids.includes('mentions');
    // Unread and direct-unread mentions switch cleanly while preserving working/waiting.
    const unread = d?.active && d.id === 'mentions' ? false : rawU;
    const mentions = d?.active && d.id === 'unread' ? false : rawM;
    uiShortcuts = Object.freeze({
      unread,
      mentions,
      working: ids.includes('working'),
      waiting: ids.includes('waiting'),
    });
    if (unread !== rawU || mentions !== rawM) {
      box.shortcuts = box.shortcuts.map((s) => (
        s.id === 'unread' ? { ...s, active: unread } : s.id === 'mentions' ? { ...s, active: mentions } : s
      ));
    }
    opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
    navigateSwarm(doc, bus, ctx, { view: 'chat', filter: serializeChatFilter(uiShortcuts) }, { replace: true });
  }, { signal: sig });
  box.addEventListener('imp-clear', () => {
    uiShortcuts = EMPTY_CHAT_SHORTCUTS;
    opts.onWaitingSync?.({ active: false, count: waitingCountSig.peek() });
    navigateSwarm(doc, bus, ctx, { view: 'chat', q: '', filter: '' }, { replace: true });
  }, { signal: sig });

  const readWorkNodes = (): readonly NodeRecord[] => {
    const tasks = taskQuery.value.items;
    const gq = goalQuerySig.value;
    const goals = gq ? gq.value.items : [];
    return goals.length === 0 ? tasks : [...tasks, ...goals];
  };

  const computeWorkingIds = (messages: readonly GraphMessage[], graph: StoreGraphProjection): ReadonlySet<string> => {
    const eng = chatFilterEngineSig.value;
    if (!eng) { requestChatFilterEngine(); return EMPTY_ID_SET; }
    const activeNodes = readWorkNodes().filter(eng.isActiveWorkNode);
    const edges = activeNodes.length > 0
      ? collectGraphEdges(ctx.state, activeNodes, [], undefined, opts.getEdges)
      : (opts.getEdges ? opts.getEdges() : undefined);
    const derivedByThread = opts.getDerivedByThread?.();
    return eng.collectWorkingRootIds({
      messages,
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
      activeThreadIds: activeThreadsSig.value,
      workNodes: activeNodes,
      ...(edges ? { edges } : {}),
      ...(derivedByThread ? { derivedByThread } : {}),
    });
  };

  const authBlockedSig = computed(() => isSwarmAuthBlocked(ctx.state.sync?.value));
  const waitingCountSig = signal(0);
  const waitingChannelSig = signal('');
  const setWaiting = (count: number, active: boolean, channel?: string): void => {
    const chChanged = channel !== undefined && waitingChannelSig.peek() !== channel;
    const nChanged = waitingCountSig.peek() !== count;
    if (chChanged || nChanged) {
      batch(() => {
        if (chChanged) waitingChannelSig.value = channel;
        if (nChanged) waitingCountSig.value = count;
      });
    }
    opts.onWaitingSync?.({ active, count });
  };

  const readWaitingByThread = (graph: StoreGraphProjection, selfId: string): ReadonlyMap<string, readonly RolledWait[]> => {
    if (authBlockedSig.value) return EMPTY_WAITING_MAP;
    if (opts.getWaitingByThread) return opts.getWaitingByThread();
    const derivedByThread = opts.getDerivedByThread?.();
    const edges = opts.getEdges?.();
    const eng = chatFilterEngineSig.value;
    if (!eng) { requestChatFilterEngine(); return EMPTY_WAITING_MAP; }
    return eng.projectWaitingByThread(bus, graph.messagesById, readWorkNodes(), edges, derivedByThread, selfId, graph.replySummaries);
  };

  const command: CommandSpec = {
    id: 'swarm.feed.filter',
    title: 'Find in chat',
    description: 'Filters Omni-Chat by text, @agent, waiting:<target>, about:<node>, cites:<doc>, or tag.',
    category: 'Chat',
    icon: 'search',
    door: 'two-way',
    capabilities: ['ui.navigate'],
    argsSchema: {
      type: 'object',
      additionalProperties: false,
      properties: { q: { type: 'string', maxLength: 512 }, filter: { type: 'string', maxLength: 64 } },
    },
    run: (args) => {
      const prevQ = readRouteParam(paramsSig.peek(), bus.route.peek(), 'q', '');
      const prevF = readRouteParam(paramsSig.peek(), bus.route.peek(), 'filter', '');
      const nextQ = typeof args['q'] === 'string' ? args['q'] : (typeof args['filter'] === 'string' ? prevQ : '');
      const nextF = typeof args['filter'] === 'string' ? args['filter'] : prevF;
      const apply = (q: string, f: string): void => { box.value = q; setFilterState(q, f, true); };
      apply(nextQ, nextF);
      return { value: { q: nextQ, filter: nextF }, undo: () => apply(prevQ, prevF), redo: () => apply(nextQ, nextF) };
    },
  };

  const collectUnreadSets = (input: {
    readonly messages: readonly GraphMessage[];
    readonly wm: number | null;
    readonly selfId: string;
    readonly activeChannel: string;
    readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
  }, waitingByThread?: ReadonlyMap<string, readonly RolledWait[]>) => {
    const replies = input.unreadReplies?.value;
    const chCursor = readChannelCursor(input.activeChannel, input.wm);
    void threadStore.state.value;
    const wp = waitingProjectionOf(waitingByThread);
    const unreadIds = new Set<string>(), mentionIds = new Set<string>(), seen = new Set<string>();
    let unreadCount = 0, mentionCount = 0;
    for (const m of input.messages) {
      if (seen.has(m.id)) continue;
      seen.add(m.id);
      const a = countRootAttention(m, input.wm, input.selfId, replies, chCursor, threadStore, wp);
      if (a.unread > 0) { unreadIds.add(m.id); unreadCount += a.unread; }
      if (a.mention > 0) { mentionIds.add(m.id); mentionCount += a.mention; }
    }
    return { unreadIds, mentionIds, unreadCount, mentionCount };
  };
  const toggleWaiting = (force?: boolean): boolean => {
    const next = typeof force === 'boolean' ? force : !shortcutsSig.peek().waiting;
    opts.onBeforeWaitingToggle?.(next);
    return box.toggleShortcut('waiting', force);
  };
  const unreadToggle: Required<ChannelUnreadToggle> = {
    isActive: () => shortcutsSig.peek().unread,
    onToggle: () => { box.toggleShortcut('unread'); },
    isMentionsActive: () => shortcutsSig.peek().mentions,
    onToggleMentions: () => { box.toggleShortcut('mentions'); },
    isWaitingActive: () => shortcutsSig.peek().waiting,
    onToggleWaiting: () => { toggleWaiting(); },
    getWaitingCount: (channelId: string) => (waitingChannelSig.peek() === channelId ? waitingCountSig.peek() : 0),
  };
  const needsWorkQ = (q: string): boolean => IS_WORKING_TOKEN_RE.test(q) || HAS_WORKING_TAG_RE.test(q);
  const needsWaitQ = (q: string): boolean => HAS_WAITING_TOKEN_RE.test(q) || HAS_WAITING_TAG_RE.test(q);

  return {
    box,
    command,
    qSig,
    shortcutsSig,
    unreadToggle,
    waitingCountSig: waitingCountSig as ReadonlySignal<number>,
    waitingChannelSig: waitingChannelSig as ReadonlySignal<string>,
    toggleWaiting,
    resetWaiting: (): void => setWaiting(0, uiShortcuts.waiting, ''),
    needsUnreadSig,
    hasFilterSig,
    setQuery,
    setFilterState,
    clearAll,
    setHasUnread(v: boolean): void {
      if (hasUnreadSig.peek() !== v) hasUnreadSig.value = v;
    },
    setActiveThreads(byThread: ReadonlyMap<string, unknown>): void {
      const prev = activeThreadsSig.peek();
      if (prev.size === byThread.size) {
        let same = true;
        for (const k of byThread.keys()) if (!prev.has(k)) { same = false; break; }
        if (same) return;
      }
      activeThreadsSig.value = byThread.size === 0 ? EMPTY_ID_SET : new Set(byThread.keys());
    },
    filterMessages(input: {
      readonly messages: readonly GraphMessage[];
      readonly graph: StoreGraphProjection;
      readonly wm: number | null;
      readonly selfId: string;
      readonly activeChannel: string;
      readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
    }) {
      const q = qSig.value;
      const shortcuts = shortcutsSig.value;
      const hasFilter = q.trim().length > 0 || hasShortcut(shortcuts);
      if (!hasFilter) return { q, shortcuts, hasFilter, filterKey: `${q}\0`, filtered: input.messages };
      const eng = chatFilterEngineSig.value;
      const filterKey = `${q}\0${serializeChatFilter(shortcuts)}`;
      const needUn = needsUnreadSig.value;
      const waitingByThread = needUn || shortcuts.waiting || (Boolean(eng) && needsWaitQ(q))
        ? readWaitingByThread(input.graph, input.selfId)
        : undefined;
      const unread = needUn ? collectUnreadSets(input, waitingByThread) : undefined;
      if (!eng) {
        const needEng = shortcuts.working || needsWorkQ(q) || needsWaitQ(q) || q.includes('#');
        if (needEng) requestChatFilterEngine();
        const base = hasShortcut(shortcuts) && !shortcuts.working
          ? input.messages.filter((m) =>
              (shortcuts.unread && Boolean(unread?.unreadIds.has(m.id)))
              || (shortcuts.mentions && Boolean(unread?.mentionIds.has(m.id)))
              || (shortcuts.waiting && Boolean(waitingByThread?.get(m.id)?.some((r) => r.isMe))))
          : input.messages;
        const filtered = needEng ? base : filterOmniMessages(base, q, input.graph.repliesByRoot);
        return { q, shortcuts, hasFilter, filterKey, filtered };
      }
      const workingIds = shortcuts.working || needsWorkQ(q) ? computeWorkingIds(input.messages, input.graph) : undefined;
      const filtered = eng.filterChatMessages(input.messages, q, shortcuts, {
        repliesByRoot: input.graph.repliesByRoot,
        ...(unread ? { unreadIds: unread.unreadIds, mentionIds: unread.mentionIds } : {}),
        ...(workingIds ? { workingIds } : {}),
        ...(waitingByThread ? { waitingByThread } : {}),
        selfId: input.selfId,
      });
      return { q, shortcuts, hasFilter, filterKey, filtered };
    },
    start(readSnapshot: (needUnread?: boolean) => {
      readonly messages: readonly GraphMessage[];
      readonly graph: StoreGraphProjection;
      readonly wm: number | null;
      readonly selfId: string;
      readonly activeChannel: string;
      readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
    }): void {
      registerFeedPageSearch({
        wrap,
        signal: sig,
        filterActive: hasFilterSig,
        getFilter: () => qSig.peek(),
        applyFilter: (q) => {
          topbar.dismiss(q.trim().length > 0 || hasShortcut(shortcutsSig.peek()));
          navigateSwarm(doc, bus, ctx, { view: 'chat', q }, { replace: true });
        },
        clearFilter: () => { topbar.dismiss(false); clearAll(false); },
        onOpen: () => { ensureGoals(); requestChatFilterEngine(); },
        readState: () => {
          const eng = chatFilterEngineSig.value;
          const snap = readSnapshot(true);
          if (!eng) {
            return { messages: snap.messages, selfId: snap.selfId, repliesByRoot: snap.graph.repliesByRoot, unreadIds: EMPTY_ID_SET, workingIds: EMPTY_ID_SET, waitingByThread: EMPTY_WAITING_MAP };
          }
          const waitingByThread = readWaitingByThread(snap.graph, snap.selfId);
          const { unreadIds, mentionIds } = collectUnreadSets(snap, waitingByThread);
          const workingIds = computeWorkingIds(snap.messages, snap.graph);
          const messages = eng.filterChatMessages(snap.messages, qSig.value, shortcutsSig.value, {
            repliesByRoot: snap.graph.repliesByRoot, unreadIds, mentionIds, workingIds, waitingByThread, selfId: snap.selfId,
          });
          return { messages, selfId: snap.selfId, repliesByRoot: snap.graph.repliesByRoot, unreadIds, workingIds, waitingByThread };
        },
      });
      effect(() => {
        const inChat = inChatSig.value;
        const q = qSig.value;
        const sc = shortcutsSig.value;
        const rawF = serializeChatFilter(sc);
        const hasFilter = hasFilterSig.value;
        const hasUnread = hasUnreadSig.value;
        if (q !== lastRouteQ) {
          lastRouteQ = q;
          untrack(() => {
            if (box.value !== q && (!inChat || doc.activeElement !== box.inputElement)) box.value = q;
          });
        }
        if (rawF !== lastRouteFilter) {
          lastRouteFilter = rawF;
          uiShortcuts = parseChatFilter(rawF);
        }
        const show = topbar.sync({ inChat, hasFilter, hasUnread });
        const needFull = show || (inChat && (hasFilter || box.observed));
        if (!needFull && !(inChat && (opts.onWaitingSync || opts.trackWaiting))) {
          if (!inChat && authBlockedSig.value) setWaiting(0, false, '');
          else opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
          box.shortcuts = buildChatFilterShortcuts(uiShortcuts);
          return;
        }
        if (needFull || !opts.getWaitingByThread) ensureGoals();
        const snap = readSnapshot(needFull);
        const waitingByThread = readWaitingByThread(snap.graph, snap.selfId);
        const waiting = countViewerWaiting(snap.messages, waitingByThread);
        setWaiting(waiting, uiShortcuts.waiting, snap.activeChannel);
        if (!needFull) {
          box.shortcuts = buildChatFilterShortcuts(uiShortcuts, { waiting });
          return;
        }
        const { unreadCount, mentionCount } = collectUnreadSets(snap, waitingByThread);
        const workingSet = computeWorkingIds(snap.messages, snap.graph);
        let working = 0;
        for (const m of snap.messages) if (workingSet.has(m.id)) working++;
        box.shortcuts = buildChatFilterShortcuts(uiShortcuts, { unread: unreadCount, mentions: mentionCount, working, waiting });
      }, { signal: sig, owner: ctx.owner });
    },
  };
}
