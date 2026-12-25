// Per-channel root-message read gating, `New` divider anchoring, and explicit channel mark-read
// coordination for `swarm.feed`. Passive visits, switches, and scrolls only advance
// `swarm.channel.read` (keeping threads unread); explicit mark-read clears roots and threads.

import { type ReadonlySignal, batch, effect, signal, untrack } from '@imp/core/reactive.js';
import type { JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import type { GraphMessage, ReplySummary, StoreGraphProjection, StreamRow } from './graph.js';
import {
  CHANNEL_READ_STORAGE_KEY,
  FEED_LAST_READ_STORAGE_KEY,
  type SwarmHistoryApiClient,
  acquireChannelReadStore,
  countThreadUnread,
  getBusChannelMentions,
  getBusChannelRawUnread,
  getBusChannelUnread,
  getBusReplySummary,
  isRootReadByThread,
  markBusChannelRead,
  markThreadReadWithSummary,
} from './history.js';
import {
  EMPTY_MENTION_IDS,
  addUnreadReplies,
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
import { readBusWaiting } from './waiting.js';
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

/** Scrolls an opened `swarm.thread` feed to `firstUnreadKey` (with divider peek) or bottom; returns `false` if unsized. */
export function positionThreadOnOpen(
  feed: Pick<FeedReadHost, 'scrollerElement' | 'scrollToItem' | 'jumpToLatest'>,
  firstUnreadKey: string | null,
  bottomPx: number,
): boolean {
  const sc = feed.scrollerElement;
  if (!sc || sc.clientHeight <= 0 || sc.clientWidth <= 0) return false;
  if (firstUnreadKey && feed.scrollToItem(firstUnreadKey, { align: 'start' })) {
    const dist = sc.scrollHeight - sc.clientHeight - sc.scrollTop;
    if (dist > bottomPx && sc.scrollTop > 0) sc.scrollTop = Math.max(0, sc.scrollTop - THREAD_DIVIDER_PEEK_PX);
    else if (dist <= bottomPx) feed.jumpToLatest();
  } else {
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
  readonly selfId: string;
  readonly hasFilter: boolean;
  readonly isHydrating: boolean;
  readonly isEmpty: boolean;
  readonly streamChanged: boolean;
  readonly followSend: boolean;
  readonly focusKey: string | null;
  readonly usedDivider: ThreadReadCursor | null;
  readonly applyItems: () => void;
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
  const reserveTop = (sc: HTMLElement): number => {
    const pt = Number.parseFloat(doc.defaultView?.getComputedStyle?.(sc).paddingTop ?? '');
    return Number.isFinite(pt) && pt > 0 ? pt : 0;
  };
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

  const positionOnEntry = (firstKey: string | null): void => {
    const sc = feed.scrollerElement;
    if (!feedVis() || !sc) { pendingPos = true; pendingKey = firstKey; return; }
    pendingPos = false;
    pendingKey = null;
    wasVis = true;
    runProg(() => {
      // Flush to bottom first (clearing any stale stream jump pill). When the `New` bar and
      // entire unread tail already fit inside the bottom viewport, stay pinned without clipping
      // the latest message; unreads remain gated until a downward scroll/overscroll or mark-read.
      feed.jumpToLatest();
      if (!firstKey || sc.scrollTop <= 0) return;
      const sr = sc.getBoundingClientRect();
      const topEdge = sr.top + reserveTop(sc);
      const divAtBot = feed.querySelector<HTMLElement>('.imp-feed-unread');
      if (divAtBot && sr.height > 0 && divAtBot.getBoundingClientRect().top >= topEdge + DIVIDER_TOP_PAD_PX) return;
      if (!feed.scrollToItem(firstKey, { align: 'start' })) { feed.jumpToLatest(); return; }
      const div = feed.querySelector<HTMLElement>('.imp-feed-unread');
      const delta = div && sr.height > 0 ? (div.getBoundingClientRect().top - topEdge) - DIVIDER_TOP_PAD_PX : -DIVIDER_PEEK_PX;
      if (delta < -1 && sc.scrollTop > 0) {
        sc.scrollTop = Math.max(0, sc.scrollTop + delta);
        if (feed.pinned.peek() && distBottom(sc) > READ_BOTTOM_PX) {
          sc.dispatchEvent(new Event('scroll')); // Unpin `<imp-feed>` synchronously before ResizeObserver.
        }
      }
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
    if (!now) wasVis = false;
    else if (!wasInChat) untrack(() => reenter(true));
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
      if (inp.complete) {
        channelRead.seed({
          storeId: sid,
          messagesById: inp.messagesById,
          headSeq: inp.headSeq,
          complete: true,
          watermark: seedWm,
        });
      }
      const chChanged = visitCh !== inp.channel;
      const filterCleared = !chChanged && wasFilter && !inp.hasFilter;
      const sc = feed.scrollerElement;
      const pinnedClean = !chChanged && captured && !pendingUnread && !pendingPos && !wasFilter && !inp.hasFilter
        && (wasEmpty ? surfVis() : (feedVis() && Boolean(sc && (feed.pinned.peek() || distBottom(sc) <= READ_BOTTOM_PX))));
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
          if (inp.complete && !captured && curFor(inp.channel)) captured = true;
          wasEmpty = inp.complete && !inp.hasFilter && !msgs.length;
          wasVis = false;
        } else {
          wasVis = feedVis();
        }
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
      if (!captured && liveCur) {
        captured = true;
        if (pendingUnread) { divCur = liveCur; divRead = false; justUnread = true; }
      } else if (!pinnedClean && pendingUnread && (!divCur || divRead) && liveCur) {
        divCur = liveCur;
        divRead = false;
        if (!feedVis() && feed.pinned.peek()) justUnread = true;
      }
      opts.onUnreadUi(liveCount); // Settle feedBar height before measuring scroller.clientHeight.
      const b = applyDiv(divCur, rows);
      if (!sameReadCur(divCur, inp.usedDivider)) bumpGrouping(b, divCur, rows);
      runProg(() => {
        inp.applyItems();
        syncMentionRows();
        if (inp.focusKey) {
          pendingPos = false;
          pendingKey = null;
          if (inp.streamChanged) feed.jumpToLatest();
          feed.scrollToItem(inp.focusKey, { align: 'center', focus: true });
        } else if (inp.followSend) {
          pendingPos = false;
          pendingKey = null;
          feed.jumpToLatest();
        } else if (filterCleared && inp.restoreScroll?.()) {
          pendingPos = false;
          pendingKey = null;
        } else if (chChanged || justUnread || filterCleared) {
          positionOnEntry((pendingUnread && !hasFilter ? boundaryOf(liveCur, rows) : null)?.firstUnreadKey ?? null);
        } else if (inp.streamChanged) {
          feed.jumpToLatest();
        } else if (pendingPos && pendingUnread && !hasFilter && !pendingKey && b) {
          pendingKey = b.firstUnreadKey;
        }
      });
      wasVis = feedVis();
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
