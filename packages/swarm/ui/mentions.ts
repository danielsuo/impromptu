// Direct viewer @mention detection, paired unread-mention rollups, and preserveDom badge sync.
// Zero DOM globals at module evaluation time so pure Node tests can import safely.

import type { ImpBadge } from '@imp/components/badge.js';
import {
  ATTENTION_SIGILS,
  addAttentionSidecar,
  capAttentionCount as capCount,
  clampAttentionCount as clampUnreadCount,
  classifyAttentionBucket,
  formatAttentionSummary as formatUnreadSummary,
  getAttentionSidecar,
  getRawAttentionCount as getRawUnreadCount,
  hasAttentionCountData as hasCountData,
  makeSmallBadge,
  placeElementBefore,
  sameAttentionCounts,
  sameCountMap,
  sameIdSet,
  setDataFlag,
  syncAttentionBadge,
  syncAttentionBar,
  syncAttentionPair,
} from '@imp/components/message_helpers.js';
import { formatRelativeTime } from '@imp/core/format.js';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import {
  SWARM_DETAIL_LRU_MAX,
  type ScopedLru,
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  createScopedLru,
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  normalizeChannelParam,
  resolveSwarmPartition,
  wipeSwarmAuth,
} from './channel_mute.js';
import type { GraphMessage, ReplySummary } from './graph.js';
import type { HistoryPageResult, HistoryScope } from './history_cache.js';
import type { DerivedWorkRef } from './provenance.js';
import {
  type ThreadReadCursor,
  type ThreadReadMessage,
  countUnreadThreadReplies,
  isSelfReplyAuthor,
  isThreadReplyUnread,
} from './message_status.js';
import {
  type AttachmentThumbWidth,
  extractMentions,
  isRasterThumbMime,
  isSelfMentionTarget,
  normalizeUserHandle,
  parseBlobThumbWidth,
} from './tokens.js';

export {
  clampUnreadCount,
  classifyAttentionBucket,
  formatUnreadSummary,
  getRawUnreadCount,
  hasCountData,
  sameAttentionCounts,
  sameCountMap,
  sameIdSet,
};
export const EMPTY_MENTION_IDS: ReadonlySet<string> = new Set();

const frz = Object.freeze;
const rowSigState = new WeakMap<HTMLElement, string>();
const UNREAD_MENTION_ARIA_PREFIX = 'Unread mention from ';

/** Minimal message fields inspected for direct viewer `@mention` detection. */
export type MentionableMessage = Pick<
  ThreadReadMessage,
  'author' | 'authorKind' | 'pending' | 'status' | 'mentions' | 'body' | 'isAudit'
>;

/** Formats a compact `@`-prefixed mention badge count (`''` when `< 1`, `@99+` cap). */
export function formatMentionCount(count: number): string {
  const s = capCount(count);
  return s ? `@${s}` : '';
}

/** Returns `true` when a committed, non-audit, non-self message directly mentions `selfId`. */
export function isDirectSelfMention(msg: MentionableMessage, selfId: string): boolean {
  if (msg.isAudit || msg.pending || msg.status === 'failed') return false;
  const self = normalizeUserHandle(selfId) || 'user';
  if (isSelfReplyAuthor(msg, self)) return false;
  const list = msg.mentions ?? (msg.body ? extractMentions(msg.body) : undefined);
  if (!list || list.length === 0) return false;
  for (let i = 0; i < list.length; i++) {
    if (isSelfMentionTarget(list[i]!, self)) return true;
  }
  return false;
}

/** Counts (and optionally collects IDs of) unique unread replies matching `bucket`. */
function countUnreadReplyBucket(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  bucket: 'waiting' | 'mention',
  waitingIds?: ReadonlySet<string>,
  out?: Set<string>,
): number {
  if (!cursor || !replies.length || (bucket === 'waiting' && !waitingIds?.size)) return 0;
  let count = 0, seen: Set<string> | undefined = out;
  for (const r of replies) {
    if ((out && !r.id) || !isThreadReplyUnread(r, cursor, selfId)) continue;
    const isW = Boolean(r.id && waitingIds?.has(r.id));
    if (classifyAttentionBucket(isW, true, bucket === 'mention' && !isW && isDirectSelfMention(r, selfId)) !== bucket) continue;
    if (r.id && (out || replies.length > 1)) {
      if ((seen ??= new Set()).has(r.id)) continue;
      seen.add(r.id);
    }
    count++;
  }
  return count;
}

/** Counts unique non-waiting unread replies directly mentioning `selfId` (at most 1 per message). */
export const countUnreadThreadMentions = (
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  waitingIds?: ReadonlySet<string>,
): number => countUnreadReplyBucket(replies, cursor, selfId, 'mention', waitingIds);

/** Collects IDs of unique non-waiting unread replies directly mentioning `selfId`. */
export function collectUnreadReplyMentionIds(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  waitingIds?: ReadonlySet<string>,
): ReadonlySet<string> {
  if (!cursor || !replies.length) return EMPTY_MENTION_IDS;
  const out = new Set<string>();
  return countUnreadReplyBucket(replies, cursor, selfId, 'mention', waitingIds, out) ? out : EMPTY_MENTION_IDS;
}

/** Adds `delta` direct unread mentions to the sidecar map paired with `counts`. */
export const addUnreadMention = (counts: Map<string, number>, key: string, delta: number): void =>
  addAttentionSidecar(counts, 0, key, delta);

/** Adds `delta` active viewer-waiting message counts to the sidecar map paired with `counts`. */
export const addWaitingCount = (counts: Map<string, number>, key: string, delta: number): void =>
  addAttentionSidecar(counts, 1, key, delta);

const addWaitingUnread = (counts: Map<string, number>, key: string, delta: number): void =>
  addAttentionSidecar(counts, 2, key, delta);

/** Records an unread message into its disjoint bucket (`waiting > mention > unread`) on `counts`. */
export function addUnreadMessage(
  counts: Map<string, number>,
  key: string,
  msg: ThreadReadMessage,
  selfId: string,
  waitingIds?: ReadonlySet<string>,
): void {
  const isW = Boolean(msg.id && waitingIds?.has(msg.id));
  const b = classifyAttentionBucket(isW, true, !isW && isDirectSelfMention(msg, selfId));
  if (b === 'waiting') { addWaitingUnread(counts, key, 1); return; }
  counts.set(key, (counts.get(key) ?? 0) + 1);
  if (b === 'mention') addUnreadMention(counts, key, 1);
}

const SUMMARY_MONOTONIC_SEQ_MAX = 1e11;
const ZERO_SUMMARY_UNREAD = Object.freeze({ unread: 0, mentions: 0, waitingUnread: 0 });

const sameSummarySeqSpace = (a: number, b: number): boolean =>
  a === 0 || b === 0 || (a >= SUMMARY_MONOTONIC_SEQ_MAX) === (b >= SUMMARY_MONOTONIC_SEQ_MAX);

export const cursorCovers = (c: ThreadReadCursor, seq: number, id?: string): boolean =>
  seq < c.s || (seq === c.s && Boolean(c.f || (id ? c.h?.includes(id) : true)));

export const isCommittedMsg = (r: ThreadReadMessage): boolean =>
  !r.pending && r.status !== 'failed' && typeof r.seq === 'number' && Number.isFinite(r.seq) && r.seq >= 0;

/** Counts unread, mention & waiting-unread entries in `summary.replies` absent from committed live `replies`. */
export function countUnreadSummaryEntries(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  summary: ReplySummary | undefined,
  waitingIds?: ReadonlySet<string>,
): { readonly unread: number; readonly mentions: number; readonly waitingUnread: number } {
  const entries = summary?.replies;
  if (!cursor || !summary || summary.count <= 0 || !entries || entries.length === 0) {
    return ZERO_SUMMARY_UNREAD;
  }
  const sTs = summary.lastReplyAt;
  const sId = summary.lastReplyId;
  if (sTs !== null && Number.isFinite(sTs) && sTs >= 0 && sameSummarySeqSpace(cursor.s, sTs) && cursorCovers(cursor, sTs, sId)) {
    return ZERO_SUMMARY_UNREAD;
  }
  const seen = new Set<string>();
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (isCommittedMsg(r) && r.id) seen.add(r.id);
  }
  let unread = 0;
  let mentions = 0;
  let waitingUnread = 0;
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i]!;
    if (!e.id || seen.has(e.id)) continue;
    if (typeof e.seq !== 'number' || !Number.isFinite(e.seq) || e.seq < 0) continue;
    if (!sameSummarySeqSpace(cursor.s, e.seq) || cursor.h?.includes(e.id)) continue;
    const msg: ThreadReadMessage = { id: e.id, seq: e.seq, author: e.author, pending: false, ...(e.mentions ? { mentions: e.mentions } : {}) };
    if (!isThreadReplyUnread(msg, cursor, selfId)) continue;
    seen.add(e.id);
    const isW = Boolean(waitingIds?.has(e.id));
    const b = classifyAttentionBucket(isW, true, !isW && Boolean(e.mentions?.length) && isDirectSelfMention(msg, selfId));
    if (b === 'waiting') waitingUnread++;
    else { unread++; if (b === 'mention') mentions++; }
  }
  return unread === 0 && waitingUnread === 0 ? ZERO_SUMMARY_UNREAD : { unread, mentions, waitingUnread };
}

/** Adds a thread's disjoint non-waiting unread/mention counts and records suppressed waiting-unread replies. */
export function addUnreadReplies(
  counts: Map<string, number>,
  key: string,
  unread: number,
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  summary?: ReplySummary,
  waitingIds?: ReadonlySet<string>,
): void {
  if (unread <= 0) return;
  const se = summary?.replies?.length ? countUnreadSummaryEntries(replies, cursor, selfId, summary, waitingIds) : ZERO_SUMMARY_UNREAD;
  let wu = 0;
  if (waitingIds?.size && cursor) {
    wu = countUnreadReplyBucket(replies, cursor, selfId, 'waiting', waitingIds) + se.waitingUnread;
    const lastId = !summary?.replies ? summary?.lastReplyId : undefined;
    if (
      lastId && waitingIds.has(lastId)
      && !replies.some((r) => r.id === lastId && isCommittedMsg(r))
      && unread > countUnreadThreadReplies(replies, cursor, selfId)
    ) {
      wu++;
    }
    wu = Math.min(unread, wu);
    if (wu > 0) addWaitingUnread(counts, key, wu);
  }
  const rem = unread - wu;
  if (rem <= 0) return;
  counts.set(key, (counts.get(key) ?? 0) + rem);
  const mentions = (replies.length > 0 ? countUnreadThreadMentions(replies, cursor, selfId, waitingIds) : 0) + se.mentions;
  if (mentions > 0) addUnreadMention(counts, key, Math.min(rem, mentions));
}

/** Returns the paired per-key unread direct-mention map for an unread `counts` map. */
export const getUnreadMentions = (counts: ReadonlyMap<string, number> | null | undefined): ReadonlyMap<string, number> =>
  getAttentionSidecar(counts, 0);

/** Returns the paired per-key active viewer-waiting count map (retained even when `counts.size === 0`). */
export const getWaitingCounts = (counts: ReadonlyMap<string, number> | null | undefined): ReadonlyMap<string, number> =>
  getAttentionSidecar(counts, 1);

/** Returns the paired per-key unread viewer-waiting count map (retained even when `counts.size === 0`). */
export const getWaitingUnread = (counts: ReadonlyMap<string, number> | null | undefined): ReadonlyMap<string, number> =>
  getAttentionSidecar(counts, 2);

export const WAITING_BADGE_ICON = ATTENTION_SIGILS.waiting.icon;
export const MENTION_BADGE_ICON = ATTENTION_SIGILS.mention.icon;
export const UNREAD_BADGE_ICON = ATTENTION_SIGILS.unread.icon;

/** Formatted display & accessibility copy for a feed message's inline thread reply/sigil pill. */
export interface FormattedReplyBar {
  readonly count: number;
  readonly waiting: number;
  readonly unread: number;
  readonly mentions: number;
  readonly otherUnread: number;
  readonly countLabel: string;
  readonly waitingBadgeText: string;
  readonly badgeText: string;
  readonly mentionBadgeText: string;
  readonly ariaLabel: string;
  readonly title: string;
}

/** Formats reply count and disjoint waiting/mention/unread counts for `.swarm-reply-bar`. */
export function formatReplyBarMeta(
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
  mentionCount = 0,
  waitingCount = 0,
  includeRoot = false,
): FormattedReplyBar {
  const count = clampUnreadCount(msg.replyCount);
  const waiting = clampUnreadCount(waitingCount);
  const unread = clampUnreadCount(unreadCount, count + (includeRoot ? 1 : 0));
  const mentions = clampUnreadCount(mentionCount, unread);
  const otherUnread = unread - mentions;
  const countLabel = count === 0 ? '' : (count === 1 ? '1 reply' : `${count} replies`);
  const waitingBadgeText = capCount(waiting);
  const mentionBadgeText = capCount(mentions);
  const badgeText = capCount(otherUnread);
  const summary = formatUnreadSummary(unread, mentions, waiting);
  const lastRel = count > 0 && msg.lastReplyAt !== null
    ? formatRelativeTime(msg.lastReplyAt, { now: nowMs, style: 'short' })
    : '';
  const metaParts = [
    ...(summary ? [summary] : []),
    ...(count > 0 && msg.replyAuthors.length > 0 ? [`from ${msg.replyAuthors.slice(0, 3).join(', ')}`] : []),
    ...(lastRel ? [`last reply ${lastRel}`] : []),
  ];
  const ariaParts = [...(countLabel ? [countLabel] : []), ...metaParts];
  return {
    count,
    waiting,
    unread,
    mentions,
    otherUnread,
    countLabel,
    waitingBadgeText,
    badgeText,
    mentionBadgeText,
    ariaLabel: ariaParts.length > 0 ? `Open thread, ${ariaParts.join(', ')}` : 'Open thread',
    title: metaParts.length > 0 ? ariaParts.join(' · ') : '',
  };
}

/** Updates a `.swarm-reply-bar` pill's `[waiting, mention, unread, count]` icon badges in place. */
export function updateReplyBarEl(
  article: HTMLElement,
  bar: HTMLElement,
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
  mentionCount = 0,
  waitingCount = 0,
  includeRoot = false,
): boolean {
  const fmt = formatReplyBarMeta(msg, unreadCount, nowMs, mentionCount, waitingCount, includeRoot);
  return syncAttentionBar(
    article, bar, bar.querySelector<HTMLElement>(':scope > .swarm-reply-count'), 'swarm-reply', 'reply',
    [fmt.count, fmt.waiting, fmt.unread, fmt.mentions], fmt.countLabel,
    [fmt.waitingBadgeText, fmt.mentionBadgeText, fmt.badgeText], fmt.ariaLabel, fmt.title,
  );
}

/** Syncs `data-mentions-self` and `data-unread-mention` (plus unread mention `aria-label`) on a message row. */
export function syncEntryMentionState(
  article: HTMLElement,
  mentionsSelf: boolean,
  unreadMention: boolean,
  author: string,
): boolean {
  const activeUnread = mentionsSelf && unreadMention;
  let changed = setDataFlag(article, 'mentionsSelf', mentionsSelf);
  changed = setDataFlag(article, 'unreadMention', activeUnread) || changed;
  const curAria = article.getAttribute('aria-label');
  if (activeUnread) {
    const want = `${UNREAD_MENTION_ARIA_PREFIX}${author || 'sender'}`;
    if (curAria !== want) { article.setAttribute('aria-label', want); changed = true; }
  } else if (curAria?.startsWith(UNREAD_MENTION_ARIA_PREFIX)) {
    article.removeAttribute('aria-label');
    changed = true;
  }
  return changed;
}

/** Escapes a message ID for `article.swarm-entry[data-message-id="..."]` lookup. */
export function escapeMessageAttr(raw: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
    ? CSS.escape(raw)
    : raw.replace(/["\\]/g, '\\$&');
}

/** Patches `data-unread-mention` on mounted rows in `prev` or `next` while keeping read `data-mentions-self`. */
export function syncMountedUnreadMentions(
  container: { querySelector<E extends Element = Element>(sel: string): E | null },
  prev: ReadonlySet<string>,
  next: ReadonlySet<string>,
  messagesById?: ReadonlyMap<string, { readonly author: string }>,
): boolean {
  if (prev.size === 0 && next.size === 0) return false;
  let changed = false;
  const find = (id: string) =>
    container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeMessageAttr(id)}"]`);
  for (const id of next) {
    const el = find(id);
    if (!el) continue;
    const author = messagesById?.get(id)?.author ?? el.dataset['author'] ?? '';
    if (syncEntryMentionState(el, true, true, author)) changed = true;
  }
  for (const id of prev) {
    if (next.has(id)) continue;
    const el = find(id);
    if (!el) continue;
    if (syncEntryMentionState(el, el.dataset['mentionsSelf'] === 'true', false, '')) changed = true;
  }
  return changed;
}

/** Syncs `swarm.thread` header `[waiting, mention, unread]` icon badges plus `data-*-count` in place. */
export function syncThreadUnreadBadge(
  badge: HTMLElement,
  wrap: HTMLElement,
  count: number,
  format: (n: number) => string,
  mentions = 0,
  waiting = 0,
): void {
  const w = clampUnreadCount(waiting), n = clampUnreadCount(count), m = clampUnreadCount(mentions, n), other = n - m;
  const f = (x: number): string => (x > 0 ? format(x) : '');
  syncAttentionPair(
    badge, (badge.parentElement ?? badge.parentNode) as HTMLElement | null, badge,
    'swarm-thread', 'thread', 'thread-waiting-badge', [f(w), f(m), f(other)], false,
    [
      w > 0 ? `${w} waiting on you` : '',
      m === 1 ? '1 unread mention' : `${m} unread mentions`,
      other > 0 ? `${other}${m > 0 ? ' other' : ''} unread ${other === 1 ? 'reply' : 'replies'}` : '',
    ],
  );
  wrap.dataset['waitingCount'] = String(w);
  wrap.dataset['unreadCount'] = String(n);
  wrap.dataset['mentionCount'] = String(m);
}

/** Syncs `swarm.thread` header badges and mounted reply `data-unread-mention` rows in one pass. */
export function syncThreadUnreadView(
  badge: HTMLElement,
  wrap: HTMLElement,
  feed: { querySelector<E extends Element = Element>(sel: string): E | null },
  count: number,
  prevIds: ReadonlySet<string>,
  replies?: readonly ThreadReadMessage[],
  cursor?: ThreadReadCursor | null,
  selfId = '',
  msgs?: ReadonlyMap<string, { readonly author: string }>,
  waitingIds?: ReadonlySet<string>,
  waiting = 0,
): ReadonlySet<string> {
  const wu = count > 0 && replies && waitingIds?.size ? countUnreadReplyBucket(replies, cursor, selfId, 'waiting', waitingIds) : 0;
  const rem = Math.max(0, clampUnreadCount(count) - wu);
  const nextIds = rem > 0 && replies ? collectUnreadReplyMentionIds(replies, cursor, selfId, waitingIds) : EMPTY_MENTION_IDS;
  syncThreadUnreadBadge(badge, wrap, rem, capCount, nextIds.size, waiting);
  syncMountedUnreadMentions(feed, prevIds, nextIds, msgs);
  return nextIds;
}

/** Syncs a channel drawer row's mute icon, `[waiting, mention, unread]` icon badges, and accessible label in place. */
export function syncChannelRowBadges(
  entry: {
    readonly row: HTMLElement;
    readonly trailing: HTMLElement;
    readonly muteIcon: HTMLElement;
    readonly badge: ImpBadge;
    unread: number;
    muted: boolean;
    ariaLabel: string;
  },
  label: string,
  description: string,
  unread: number,
  mentions: number,
  format: (n: number) => string,
  muted = false,
  pendingLabel = '',
  waiting = 0,
): void {
  const w = clampUnreadCount(waiting), u = clampUnreadCount(unread), m = clampUnreadCount(mentions, u);
  const sig = `${m}:${w}`, r = entry.row, tr = entry.trailing;
  const cntCh = entry.unread !== u || rowSigState.get(r) !== sig || entry.muted !== muted;
  if (cntCh) {
    entry.unread = u;
    entry.muted = muted;
    rowSigState.set(r, sig);
    r.dataset['waiting'] = String(w);
    r.dataset['unread'] = String(u);
    r.dataset['mentions'] = String(m);
    r.toggleAttribute('data-has-waiting', w > 0);
    r.toggleAttribute('data-has-unread', u > 0);
    r.toggleAttribute('data-has-mention', m > 0);
    r.toggleAttribute('data-muted', muted);
    entry.muteIcon.hidden = !muted;
    const f = (x: number): string => (x > 0 ? format(x) : '');
    syncAttentionPair(tr, tr, entry.badge, 'swarm-channel', 'channel', 'channel-waiting', [f(w), f(m), f(u - m)], true, undefined, muted);
  }
  const pendCh = (r.dataset['pendingLabel'] ?? '') !== pendingLabel;
  if (pendCh) {
    if (pendingLabel) r.dataset['pendingLabel'] = pendingLabel;
    else delete r.dataset['pendingLabel'];
    let pBadge = tr.querySelector<ImpBadge>('[data-part="channel-pending"]');
    if (pendingLabel && !pBadge) {
      pBadge = makeSmallBadge(tr.ownerDocument, 'swarm-channel-pending', 'channel-pending', 'neutral', 'soft', true) as ImpBadge;
      placeElementBefore(tr, pBadge, entry.muteIcon);
    }
    if (pBadge) {
      const isRev = pendingLabel === 'Needs review' || pendingLabel === 'Failed';
      pBadge.tone = pendingLabel === 'Failed' ? 'danger' : isRev ? 'warn' : 'neutral';
      if (pendingLabel) {
        pBadge.dataset['commitState'] = isRev ? 'review' : pendingLabel === 'Queued' ? 'queued' : 'pending';
      } else {
        delete pBadge.dataset['commitState'];
      }
      syncAttentionBadge(pBadge, pendingLabel);
    }
  }
  if (cntCh || pendCh) tr.hidden = u <= 0 && w <= 0 && !muted && !pendingLabel;
  const summary = formatUnreadSummary(u, m, w);
  // Keep label first (no leading `>`) so `attachRovingFocus` typeahead matches channel names.
  const aria = `${label}${pendingLabel ? `, ${pendingLabel}` : ''}${muted ? ', muted' : ''}${summary ? `, ${summary}` : ''}${description ? ` — ${description}` : ''}`;
  if (entry.ariaLabel !== aria) {
    entry.ariaLabel = aria;
    entry.row.setAttribute('aria-label', aria);
  }
}

/** Syncs the feed `Mark as read` icon button visibility, `aria-label`, and tooltip copy. */
export function syncMarkReadControl(
  btn: HTMLElement,
  tip: { text: string },
  unread: number,
  mentions: number,
): boolean {
  const summary = formatUnreadSummary(unread, mentions);
  const hasUnread = summary.length > 0;
  if (btn.hidden !== !hasUnread) btn.hidden = !hasUnread;
  if (hasUnread) {
    const lbl = `Mark ${summary} as read`;
    if (btn.getAttribute('aria-label') !== lbl) btn.setAttribute('aria-label', lbl);
    if (tip.text !== lbl) tip.text = lbl;
  }
  return hasUnread;
}

/** Metadata published on `imp-workbench-view-action` for the top-left Chat channel drawer trigger. */
export interface ChannelViewActionMeta {
  readonly hasPopup: 'dialog';
  readonly expanded: boolean;
  readonly controls?: string;
  readonly ariaLabel: string;
  readonly title: string;
  readonly indicator: boolean;
  readonly indicatorCount: number;
  readonly indicatorMentions?: number;
  readonly badgeCount?: number;
  readonly badgeIcon?: string;
  readonly mentionBadgeCount?: number;
  readonly waitingBadgeCount?: number;
  readonly badgeAction?: ChatBreadcrumbBadgeAction;
  readonly mentionBadgeAction?: ChatBreadcrumbBadgeAction;
  readonly waitingBadgeAction?: ChatBreadcrumbBadgeAction;
  readonly focusKey: 'swarm-channel-trigger';
}

/** Builds top-left Chat trigger metadata, omitting mention/waiting/toggle fields when absent for clean parity. */
export function buildChannelViewActionMeta(
  activeItem: { readonly label: string; readonly description: string },
  drawerId: string,
  isOpen: boolean,
  otherUnread: number,
  activeBadge = 0,
  otherMentions = 0,
  activeMentions = 0,
  toggle?: ChannelUnreadToggle,
  activeWaiting = 0,
): ChannelViewActionMeta {
  const unread = clampUnreadCount(otherUnread);
  const mentions = clampUnreadCount(otherMentions, unread);
  const badge = clampUnreadCount(activeBadge);
  const mentionBadge = clampUnreadCount(activeMentions, badge);
  const waitingBadge = clampUnreadCount(activeWaiting);
  const verb = isOpen ? 'close channels' : 'open channels';
  const summary = formatUnreadSummary(unread, mentions);
  const ariaLabel = summary
    ? `Chat, channel ${activeItem.label}, ${summary} in other channels, ${verb}`
    : `Chat, channel ${activeItem.label}, ${verb}`;
  const title = activeItem.description
    ? `Channels · > ${activeItem.label} — ${activeItem.description}`
    : `Channels · > ${activeItem.label}`;
  return Object.freeze({
    hasPopup: 'dialog' as const,
    expanded: isOpen,
    ...(drawerId ? { controls: drawerId } : {}),
    ariaLabel,
    title,
    indicator: unread > 0 && !isOpen,
    indicatorCount: unread,
    ...(mentions > 0 ? { indicatorMentions: mentions } : {}),
    ...(badge > 0 ? { badgeCount: badge, badgeIcon: UNREAD_BADGE_ICON } : {}),
    ...(mentionBadge > 0 ? { mentionBadgeCount: mentionBadge } : {}),
    ...(waitingBadge > 0 ? { waitingBadgeCount: waitingBadge } : {}),
    ...buildChannelBadgeActions(activeItem.label, toggle, badge, mentionBadge, waitingBadge),
    focusKey: 'swarm-channel-trigger' as const,
  });
}

/** Interactive toggle payload bound to a Chat breadcrumb count, mention, or waiting badge pill. */
export interface ChatBreadcrumbBadgeAction {
  readonly onActivate: () => void;
  readonly pressed?: boolean;
  readonly ariaLabel?: string;
  readonly title?: string;
  readonly focusKey?: string;
  readonly filterKey?: string;
}

/** Interactive action payload published on a Chat channel-view leaf breadcrumb segment. */
export interface ChatBreadcrumbAction extends ChatBreadcrumbBadgeAction {
  readonly badgeIcon?: string;
  readonly badgeAction?: ChatBreadcrumbBadgeAction;
  readonly mentionBadgeAction?: ChatBreadcrumbBadgeAction;
  readonly waitingBadgeAction?: ChatBreadcrumbBadgeAction;
}

/** Live unread/mentions/waiting filter toggle binding shared between `swarm.feed` and `swarm.thread` on one bus. */
export interface ChannelUnreadToggle {
  readonly isActive: () => boolean;
  readonly onToggle: () => void;
  readonly isMentionsActive?: () => boolean;
  readonly onToggleMentions?: () => void;
  readonly isWaitingActive?: () => boolean;
  readonly onToggleWaiting?: () => void;
  readonly getWaitingCount?: (channelId: string) => number;
}

/** Wraps a `ChannelUnreadToggle` so stale callbacks become no-ops after `signal` aborts. */
export function guardChannelUnreadToggle(
  toggle: ChannelUnreadToggle | undefined,
  signal: AbortSignal,
): ChannelUnreadToggle | undefined {
  if (!toggle) return undefined;
  const isMent = toggle.isMentionsActive;
  const onMent = toggle.onToggleMentions;
  const isWait = toggle.isWaitingActive;
  const onWait = toggle.onToggleWaiting;
  const getWait = toggle.getWaitingCount;
  return {
    isActive: toggle.isActive,
    onToggle: () => { if (!signal.aborted) toggle.onToggle(); },
    ...(isMent && onMent
      ? { isMentionsActive: isMent, onToggleMentions: () => { if (!signal.aborted) onMent(); } }
      : {}),
    ...(isWait && onWait
      ? { isWaitingActive: isWait, onToggleWaiting: () => { if (!signal.aborted) onWait(); } }
      : {}),
    ...(getWait ? { getWaitingCount: (ch: string) => (signal.aborted ? 0 : getWait(ch)) } : {}),
  };
}

interface ChannelBadgeActions {
  readonly badgeIcon?: string;
  readonly badgeAction?: ChatBreadcrumbBadgeAction;
  readonly mentionBadgeAction?: ChatBreadcrumbBadgeAction;
  readonly waitingBadgeAction?: ChatBreadcrumbBadgeAction;
}

function buildChannelBadgeActions(
  label: string,
  toggle: ChannelUnreadToggle | undefined,
  unread = 0,
  mentions = 0,
  waiting = 0,
): ChannelBadgeActions {
  if (!toggle) return {};
  const u = clampUnreadCount(unread), m = clampUnreadCount(mentions, u), w = clampUnreadCount(waiting);
  const mk = (
    isOn: (() => boolean) | undefined,
    on: (() => void) | undefined,
    ariaLabel: string,
    onTip: string,
    offTip: string,
    key: string,
  ): ChatBreadcrumbBadgeAction | undefined => {
    if (!isOn || !on) return undefined;
    const pressed = isOn();
    return frz({
      onActivate: on, pressed, ariaLabel,
      title: `${label} · ${pressed ? `${onTip} filter on` : `Filter ${offTip}`}`,
      focusKey: `swarm-channel-${key}-badge`,
      filterKey: key,
    });
  };
  const badgeAction = mk(toggle.isActive, toggle.onToggle, `${m > 0 ? `${u - m} other unread (${u} total)` : `${u} unread`}, filter unread`, 'Unread', 'unread', 'unread')!;
  const mentionBadgeAction = mk(toggle.isMentionsActive, toggle.onToggleMentions, `${m} unread ${m === 1 ? 'mention' : 'mentions'}, filter mentions`, 'Mentions', 'unread mentions', 'mentions');
  const waitingBadgeAction = mk(toggle.isWaitingActive, toggle.onToggleWaiting, `${w} ${w === 1 ? 'needs' : 'need'} you, filter needs you`, 'Needs you', 'needs you', 'waiting');
  return {
    badgeIcon: UNREAD_BADGE_ICON,
    badgeAction,
    ...(mentionBadgeAction ? { mentionBadgeAction } : {}),
    ...(waitingBadgeAction ? { waitingBadgeAction } : {}),
  };
}

/** Compact deduplication key capturing presence and `pressed` state of paired badge toggle actions. */
export function channelBadgeActionSig(a?: ChannelBadgeActions): string {
  const bit = (x?: ChatBreadcrumbBadgeAction): string => (x ? (x.pressed ? '1' : '0') : '');
  return `${bit(a?.badgeAction)}:${bit(a?.mentionBadgeAction)}:${bit(a?.waitingBadgeAction)}`;
}

const unreadToggleByBus = new WeakMap<object, ChannelUnreadToggle>();

/** Registers or clears the active feed's unread-filter toggle for a shared Swarm bus. */
export function setBusChannelUnreadToggle(
  bus: object,
  toggle: ChannelUnreadToggle | null,
  expected?: ChannelUnreadToggle,
): void {
  if (toggle) unreadToggleByBus.set(bus, toggle);
  else if (!expected || unreadToggleByBus.get(bus) === expected) unreadToggleByBus.delete(bus);
}

/** Builds the leaf-breadcrumb unread-filter toggle action plus paired badge toggle actions. */
export function buildChannelUnreadAction(
  label: string,
  toggle: ChannelUnreadToggle | undefined,
  unread = 0,
  mentions = 0,
  waiting = 0,
): ChatBreadcrumbAction | undefined {
  if (!toggle) return undefined;
  const badges = buildChannelBadgeActions(label, toggle, unread, mentions, waiting);
  const pressed = Boolean(badges.badgeAction?.pressed);
  return Object.freeze({
    onActivate: toggle.onToggle,
    pressed,
    ariaLabel: `${label}, filter unread`,
    title: pressed ? `${label} · Unread filter on` : `${label} · Filter unread`,
    focusKey: 'swarm-channel-unread',
    ...badges,
  });
}

/** Reads the bus-registered channel unread-filter toggle action (if a feed is mounted). */
export function getBusChannelUnreadAction(
  bus: object,
  label: string,
  unread = 0,
  mentions = 0,
  waiting = 0,
): ChatBreadcrumbAction | undefined {
  return buildChannelUnreadAction(label, unreadToggleByBus.get(bus), unread, mentions, waiting);
}

/** Reads the bus-registered viewer waiting-on count for `channelId` (0 if unmounted or another channel). */
export function getBusChannelWaiting(bus: object, channelId: string): number {
  return clampUnreadCount(unreadToggleByBus.get(bus)?.getWaitingCount?.(channelId));
}

/** Single Chat breadcrumb tail segment published via `imp-workbench-detail`. */
export interface ChatBreadcrumbSegment {
  readonly label: string;
  readonly badge?: number;
  readonly badgeIcon?: string;
  readonly mentionBadge?: number;
  readonly waitingBadge?: number;
  readonly patch?: Readonly<{ readonly channel?: string; readonly thread?: string }>;
  readonly action?: ChatBreadcrumbAction;
}

/** Builds `imp-workbench-detail` breadcrumb tail segments for Chat (channel + optional thread). */
export function buildChatBreadcrumbSegments(
  activeChannel: string,
  visibleCount: number,
  thread?: { readonly label: string; readonly mentionBadge?: number } | null,
  channelLabel?: string,
  channelUnread?: number,
  channelMentions?: number,
  channelAction?: ChatBreadcrumbAction,
  channelWaiting?: number,
): readonly ChatBreadcrumbSegment[] {
  const ch = normalizeChannelParam(activeChannel) || 'main';
  const chLabel = (channelLabel ?? '').trim() || ch;
  const tMent = clampUnreadCount(thread?.mentionBadge);
  const threadSeg: ChatBreadcrumbSegment | null = thread && thread.label.trim()
    ? { label: thread.label.trim(), ...(tMent > 0 ? { mentionBadge: tMent } : {}) }
    : null;
  if (visibleCount > 1) {
    if (!threadSeg) {
      const badge = clampUnreadCount(channelUnread);
      const mentionBadge = clampUnreadCount(channelMentions, badge);
      const waitingBadge = clampUnreadCount(channelWaiting);
      return Object.freeze([{
        label: chLabel,
        ...(badge > 0 ? { badge, badgeIcon: UNREAD_BADGE_ICON } : {}),
        ...(mentionBadge > 0 ? { mentionBadge } : {}),
        ...(waitingBadge > 0 ? { waitingBadge } : {}),
        ...(channelAction ? { action: channelAction } : {}),
      }]);
    }
    return Object.freeze([
      { label: chLabel, patch: { channel: ch === 'main' ? '' : ch, thread: '' } },
      threadSeg,
    ]);
  }
  return threadSeg ? Object.freeze([threadSeg]) : Object.freeze([]);
}

/** Dispatches a bubbling `imp-workbench-detail` breadcrumb update for the Chat view. */
export function dispatchChatCrumb(host: HTMLElement, keys: readonly string[], segments: readonly ChatBreadcrumbSegment[]): void {
  host.dispatchEvent(new CustomEvent('imp-workbench-detail', { bubbles: true, detail: { view: 'chat', keys, segments } }));
}

// Inline blob image binding (near-viewport IntersectionObserver, raster thumbnails & full-res fallback).

/** Bounded `IntersectionObserver` margin for deferring inline attachment blob fetches until near-viewport. */
export const SWARM_BLOB_IO_ROOT_MARGIN = '200px' as const;

const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
const BLOB_ID_RE = /^[a-z0-9][a-z0-9_-]{0,127}$/i;

/** Optional thumbnail tier, MIME guard, and near-viewport deferral flags for `bindClientImage`. */
export interface BindClientImageOptions {
  readonly thumbWidth?: AttachmentThumbWidth;
  readonly thumbUrl?: string;
  readonly mime?: string;
  readonly defer?: boolean;
}

interface BlobIoBucket {
  readonly io: IntersectionObserver;
  readonly pending: Map<Element, () => void>;
}

const blobIoBySig = new WeakMap<AbortSignal, Map<typeof IntersectionObserver, BlobIoBucket>>();

function deferNearViewport(img: HTMLImageElement, sig: AbortSignal | undefined, start: () => void): void {
  if (sig?.aborted) return;
  const win = img.ownerDocument?.defaultView as { readonly IntersectionObserver?: unknown } | null | undefined;
  const rawCtor = win?.IntersectionObserver ?? (globalThis as { readonly IntersectionObserver?: unknown }).IntersectionObserver;
  if (typeof rawCtor !== 'function') { start(); return; }
  const Ctor = rawCtor as typeof IntersectionObserver;
  if (!sig) {
    let io: IntersectionObserver | null = null;
    try {
      io = new Ctor((entries) => {
        for (const e of entries) {
          if (e.isIntersecting || e.intersectionRatio > 0) {
            try { io?.disconnect(); } catch { /* ignore */ }
            start();
            return;
          }
        }
      }, { rootMargin: SWARM_BLOB_IO_ROOT_MARGIN });
      io.observe(img);
    } catch {
      try { io?.disconnect(); } catch { /* ignore */ }
      start();
    }
    return;
  }
  let byCtor = blobIoBySig.get(sig);
  if (!byCtor) {
    const created = new Map<typeof IntersectionObserver, BlobIoBucket>();
    blobIoBySig.set(sig, created);
    sig.addEventListener('abort', () => {
      blobIoBySig.delete(sig);
      for (const b of created.values()) {
        b.pending.clear();
        try { b.io.disconnect(); } catch { /* ignore */ }
      }
      created.clear();
    }, { once: true });
    byCtor = created;
  }
  const map = byCtor;
  let bucket = map.get(Ctor);
  if (!bucket) {
    const pending = new Map<Element, () => void>();
    let io: IntersectionObserver | null = null;
    try {
      io = new Ctor((entries) => {
        for (const e of entries) {
          if (!e.isIntersecting && !(e.intersectionRatio > 0)) continue;
          const cb = pending.get(e.target);
          if (!cb) continue;
          pending.delete(e.target);
          try { io?.unobserve(e.target); } catch { /* ignore */ }
          if (!sig.aborted) cb();
        }
        if (pending.size > 64) {
          for (const el of [...pending.keys()]) {
            if (el.isConnected === false) {
              pending.delete(el);
              try { io?.unobserve(el); } catch { /* ignore */ }
            }
          }
        }
        if (pending.size === 0) {
          map.delete(Ctor);
          try { io?.disconnect(); } catch { /* ignore */ }
        }
      }, { rootMargin: SWARM_BLOB_IO_ROOT_MARGIN });
    } catch {
      start();
      return;
    }
    bucket = { io, pending };
    map.set(Ctor, bucket);
  }
  bucket.pending.set(img, start);
  try {
    bucket.io.observe(img);
  } catch {
    bucket.pending.delete(img);
    if (bucket.pending.size === 0) {
      map.delete(Ctor);
      try { bucket.io.disconnect(); } catch { /* ignore */ }
    }
    start();
  }
}

function shouldFallbackThumb(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const e = err as { readonly status?: unknown; readonly code?: unknown; readonly name?: unknown };
  return e.name !== 'AbortError' && (e.status === 422 || e.code === 'E_OFFLINE_UNCACHED');
}

/** Marks an image attachment thumbnail button as unavailable offline (idempotent). */
export function markAttachmentOffline(
  doc: Document,
  btn: HTMLButtonElement,
  img: HTMLImageElement,
  name: string,
): void {
  if (btn.dataset['offline'] === '1') return;
  btn.dataset['offline'] = '1';
  btn.disabled = true;
  btn.setAttribute('aria-label', `${name} — Unavailable offline`);
  img.hidden = true;
  const chip = doc.createElement('span');
  chip.className = 'swarm-att-offline';
  chip.textContent = 'Unavailable offline';
  btn.appendChild(chip);
}

/** Binds a blob/root-relative image URL via `ImpClient`, with optional lazy raster thumbnail & full-res fallback. */
export function bindClientImage(
  img: HTMLImageElement,
  path: string,
  client?: ImpClient,
  sig?: AbortSignal,
  blobId?: string,
  onError?: () => void,
  opts?: BindClientImageOptions,
): boolean {
  const cl = client ?? getDefaultImpClient();
  const initCache = sig ? getSharedOfflineCache() : null;
  const rawTw = opts?.thumbWidth === 320 || opts?.thumbWidth === 640 ? opts.thumbWidth : null;
  const wantThumb = rawTw !== null || Boolean(opts?.thumbUrl);
  let id = blobId ?? '';
  if (!id && path.startsWith('/api/blobs/') && (((cl.authKind === 'bearer' || initCache) && sig) || wantThumb)) {
    const raw = path.slice('/api/blobs/'.length);
    if (raw && !/[/?#]/.test(raw)) {
      try { id = decodeURIComponent(raw); } catch { return false; }
      if (!id) return false;
    }
  }
  const mimeOk = opts?.mime === undefined || isRasterThumbMime(opts.mime);
  const tw = mimeOk && id && BLOB_ID_RE.test(id)
    ? (rawTw ?? parseBlobThumbWidth(opts?.thumbUrl, id, path))
    : null;
  const fullPath = path || `/api/blobs/${encodeURIComponent(id)}`;
  const thumbPath = tw ? `/api/blobs/${encodeURIComponent(id)}?w=${tw}` : fullPath;

  const start = (): void => {
    if (sig?.aborted) return;
    const cache = sig ? getSharedOfflineCache() : null;
    if (cache && sig && SHA256_HEX_RE.test(id)) {
      const base = { signal: sig, element: img, target: img };
      const applyLease = (lease: { readonly url: string; readonly safeInline: boolean; release(): void }): void => {
        if (sig.aborted || !lease.safeInline) {
          lease.release();
          if (!sig.aborted) onError?.();
          return;
        }
        img.src = lease.url;
      };
      const req = tw
        ? cache.acquireBlobUrl(id, { ...base, thumbWidth: tw }).catch((err: unknown) => {
            if (sig.aborted || !shouldFallbackThumb(err)) throw err;
            return cache.acquireBlobUrl(id, base);
          })
        : cache.acquireBlobUrl(id, base);
      void req.then(applyLease, () => { if (!sig.aborted) onError?.(); });
      return;
    }
    if (cl.authKind === 'bearer' && id && sig) {
      const applyUrl = (u: string): void => {
        const rev = (): void => URL.revokeObjectURL(u);
        if (sig.aborted) rev();
        else { img.src = u; sig.addEventListener('abort', rev, { once: true }); }
      };
      const load = async (): Promise<void> => {
        if (tw) {
          const doFetch = cl.fetch.bind(cl);
          const res = await doFetch(thumbPath, { method: 'GET', signal: sig });
          if (sig.aborted) return;
          if (res.status === 422) {
            applyUrl(await cl.fetchBlobObjectUrl(id, sig));
            return;
          }
          if (!res.ok) {
            if (res.status === 401) wipeSwarmAuth(cache);
            onError?.();
            return;
          }
          const ct = res.headers?.get?.('content-type') ?? '';
          if (ct && !isRasterThumbMime(ct)) { onError?.(); return; }
          const blob = await res.blob();
          if (sig.aborted) return;
          applyUrl(URL.createObjectURL(blob));
          return;
        }
        applyUrl(await cl.fetchBlobObjectUrl(id, sig));
      };
      void load().catch(() => { if (!sig.aborted) onError?.(); });
      return;
    }
    const resolve = (p: string): string => (p.startsWith('/') ? cl.resolveUrl(p) : p);
    const fullSrc = resolve(fullPath);
    const thumbSrc = resolve(thumbPath);
    if (thumbSrc !== fullSrc && typeof img.addEventListener === 'function') {
      img.addEventListener('error', () => {
        if (sig?.aborted) return;
        if (onError) img.addEventListener('error', () => { if (!sig?.aborted) onError(); }, { once: true });
        img.src = fullSrc;
      }, { once: true });
    }
    img.src = thumbSrc;
  };

  if (opts?.defer) deferNearViewport(img, sig, start);
  else start();
  return true;
}

// Bus-scoped hydrated thread lookup + 8-item partitioned warm-thread L1 LRU.

interface HydratedThreadCache {
  readonly nodes: Map<string, NodeRecord>;
  readonly channels: Map<string, string>;
}

const MAX_HYDRATED_NODES = 512;
const MAX_HYDRATED_CHANNELS = 128;
const hydratedByBus = new WeakMap<object, HydratedThreadCache>();

/** Prefetched thread head-page entry retained in the bus-scoped 8-item partitioned L1 LRU. */
export interface WarmThreadEntry {
  readonly page: HistoryPageResult;
  readonly at: number;
  readonly seq: number;
  readonly rev: string;
  readonly cacheKey?: string;
  readonly payloadRef?: object;
  skipReval: boolean;
}

type WarmThreadSeeder = (scope: HistoryScope, page: HistoryPageResult) => void;

interface WarmThreadSlot {
  readonly lru: ScopedLru<WarmThreadEntry>;
  readonly seeders: Set<WarmThreadSeeder>;
  refs: number;
}

const warmThreadsByBus = new WeakMap<object, WarmThreadSlot>();

/** Retains a ref-counted 8-item partitioned warm-thread L1 LRU on `bus` (auto-disposed when last owner aborts). */
export function retainWarmThreadLru(bus: object, sig: AbortSignal, seeder?: WarmThreadSeeder): void {
  if (sig.aborted) return;
  let slot = warmThreadsByBus.get(bus);
  if (!slot) {
    slot = { lru: createScopedLru<WarmThreadEntry>({ max: SWARM_DETAIL_LRU_MAX }), seeders: new Set(), refs: 0 };
    warmThreadsByBus.set(bus, slot);
  }
  const s = slot;
  s.refs += 1;
  if (seeder) s.seeders.add(seeder);
  sig.addEventListener('abort', () => {
    if (seeder) s.seeders.delete(seeder);
    s.refs = Math.max(0, s.refs - 1);
    if (s.refs === 0) {
      s.lru.dispose();
      if (warmThreadsByBus.get(bus) === s) warmThreadsByBus.delete(bus);
    }
  }, { once: true });
}

/** Reads a partition-fenced warm-thread entry from `bus`, dropping entries evicted from host L1. */
export function peekWarmThread(
  bus: object | undefined,
  key: string,
  part: SwarmCachePartition,
  viewer: string,
  cacheRef: object | null,
  hostHit?: { readonly payloadRef: object } | null,
): WarmThreadEntry | null {
  if (!bus) return null;
  const slot = warmThreadsByBus.get(bus);
  if (!slot) return null;
  const ent = slot.lru.get(key, part, viewer, cacheRef);
  if (!ent) return null;
  if (ent.cacheKey && (!hostHit || (ent.payloadRef && hostHit.payloadRef !== ent.payloadRef))) {
    slot.lru.delete(key);
    return null;
  }
  return ent;
}

/** Stores a prefetched thread head page in `bus`'s 8-item L1 LRU and seeds mounted thread pagers. */
export function recordWarmThread(
  bus: object,
  inp: {
    readonly key: string;
    readonly scope: HistoryScope;
    readonly part: SwarmCachePartition;
    readonly viewer: string;
    readonly cacheRef: object | null;
    readonly entry: WarmThreadEntry;
  },
): void {
  const slot = warmThreadsByBus.get(bus);
  if (!slot) return;
  if (slot.seeders.size === 0) inp.entry.skipReval = true;
  slot.lru.set(inp.key, inp.entry, inp.part, inp.viewer, inp.cacheRef);
  for (const seed of [...slot.seeders]) seed(inp.scope, inp.entry.page);
}

/** Consumes a one-shot skip-revalidation token when a just-prefetched thread is still fresh at `seq`. */
export function consumeFreshWarmThread(
  bus: object | undefined,
  key: string,
  part: SwarmCachePartition,
  viewer: string,
  cacheRef: object | null,
  seq: number | undefined,
  hostHit?: { readonly payloadRef: object } | null,
  nowMs = Date.now(),
): boolean {
  const ent = peekWarmThread(bus, key, part, viewer, cacheRef, hostHit);
  if (!ent || !ent.skipReval) return false;
  ent.skipReval = false;
  const age = nowMs - ent.at;
  if (age < 0 || age >= SWARM_PREFETCH_FRESH_MS) return false;
  return seq === undefined || seq === ent.seq;
}

/** Returns the current size of `bus`'s 8-item warm-thread L1 LRU (0 when absent). */
export function warmThreadLruSize(bus: object): number {
  return warmThreadsByBus.get(bus)?.lru.size ?? 0;
}

/** Caches remotely hydrated thread nodes and resolved channel on the shared swarm bus. */
export function recordHydratedThread(
  bus: object,
  requestedId: string,
  rootId: string,
  channel: string,
  nodes: readonly NodeRecord[],
): void {
  let cache = hydratedByBus.get(bus);
  if (!cache) {
    cache = { nodes: new Map(), channels: new Map() };
    hydratedByBus.set(bus, cache);
  }
  if (cache.nodes.size > MAX_HYDRATED_NODES) cache.nodes.clear();
  for (const n of nodes) cache.nodes.set(n.id, n);
  if (cache.channels.size > MAX_HYDRATED_CHANNELS) cache.channels.clear();
  if (rootId) cache.channels.set(rootId, channel);
  if (requestedId && requestedId !== rootId) cache.channels.set(requestedId, channel);
}

/** Looks up a previously hydrated thread node outside the default Store query window. */
export function lookupHydratedNode(bus: object, id: string): NodeRecord | undefined {
  return hydratedByBus.get(bus)?.nodes.get(id);
}

/** Looks up the owning channel for a previously hydrated thread ID. */
export function lookupHydratedThreadChannel(bus: object, id: string): string | undefined {
  return hydratedByBus.get(bus)?.channels.get(id);
}

/** Minimal synchronous L1 peek result from a host domain-revision read cache. */
export interface SwarmReadCachePeek {
  readonly data: unknown;
  readonly etag?: string;
  readonly fresh: boolean;
  readonly domain?: string;
  readonly domainRev?: number;
  readonly storeUid?: string;
}

/** Structural host read-cache contract used for L1 thread peeks and domain-rev freshness checks. */
export interface SwarmReadCacheLike {
  request?(url: string, init?: RequestInit): Promise<Response>;
  peek?(url: string): SwarmReadCachePeek | null;
  getReadCache?(url: string): Promise<SwarmReadCachePeek | null>;
  domainRev?(domain: string, storeId?: string): number | undefined;
  stats?(storeId?: string): { readonly revConfirmed?: boolean; readonly sseConnected?: boolean };
}

/** Partition-fenced root-message snapshot shared from an already-loaded channel feed to a thread pane. */
export interface FeedThreadSeed {
  readonly node: NodeRecord;
  readonly edges: readonly EdgeRecord[];
  readonly channel: string;
  readonly replyCount: number;
  readonly hasReplySummaries: boolean;
  readonly bodyTruncated: boolean;
  readonly storeId: string;
  readonly partKey: string;
  readonly resyncGen: number;
  readonly domain?: string;
  readonly domainRev?: number;
  readonly threadRev?: number;
  readonly storeUid?: string;
  readonly feedUrl?: string;
  readonly derivedGoals?: readonly DerivedWorkRef[];
}

type FeedSeedSource = (id: string) => FeedThreadSeed | null;

const readCacheByBus = new WeakMap<object, SwarmReadCacheLike>();
const feedSeedSourcesByBus = new WeakMap<object, Set<FeedSeedSource>>();
const feedSeedsByBus = new WeakMap<object, Map<string, FeedThreadSeed>>();

/** Binds a host read cache onto `bus` for the lifetime of `sig`. */
export function bindBusReadCache(bus: object, rc: SwarmReadCacheLike, sig: AbortSignal): void {
  if (sig.aborted) return;
  readCacheByBus.set(bus, rc);
  sig.addEventListener('abort', () => {
    if (readCacheByBus.get(bus) === rc) readCacheByBus.delete(bus);
  }, { once: true });
}

/** Returns the host read cache currently bound to `bus`, if any. */
export function getBusReadCache(bus: object): SwarmReadCacheLike | null {
  return readCacheByBus.get(bus) ?? null;
}

/** Computes the `(instance, principal, store, viewer)` fence key for feed-root thread seeds. */
export function resolveFeedSeedPartKey(
  storeId: string,
  viewer: string,
  cache?: SwarmOfflineCacheLike | null,
): string {
  const c = cache === undefined ? getSharedOfflineCache() : cache;
  return formatSwarmPartitionKey(resolveSwarmPartition(c, storeId.trim() || 'default'), viewer);
}

/** Registers a lazy feed-root seed resolver on `bus` (invoked only when opening a thread). */
export function registerFeedSeedSource(bus: object, fn: FeedSeedSource, sig: AbortSignal): void {
  if (sig.aborted) return;
  let set = feedSeedSourcesByBus.get(bus);
  if (!set) { set = new Set(); feedSeedSourcesByBus.set(bus, set); }
  set.add(fn);
  sig.addEventListener('abort', () => {
    set.delete(fn);
    if (set.size === 0 && feedSeedSourcesByBus.get(bus) === set) feedSeedSourcesByBus.delete(bus);
  }, { once: true });
}

/** Snapshots a feed-root seed (or resolves `id` from a mounted feed) into `bus`'s bounded LRU. */
export function recordFeedThreadSeed(bus: object, seedOrId: FeedThreadSeed | string): FeedThreadSeed | null {
  let seed: FeedThreadSeed | null = null;
  if (typeof seedOrId === 'string') {
    const clean = seedOrId.trim();
    const srcs = clean ? feedSeedSourcesByBus.get(bus) : undefined;
    if (srcs) {
      for (const fn of srcs) {
        const hit = fn(clean);
        if (hit && !hit.node.deleted) { seed = hit; break; }
      }
    }
  } else if (!seedOrId.node.deleted) {
    seed = seedOrId;
  }
  if (!seed) return null;
  let map = feedSeedsByBus.get(bus);
  if (!map) { map = new Map(); feedSeedsByBus.set(bus, map); }
  const k = `${seed.partKey}\0${seed.node.id}`;
  map.delete(k);
  map.set(k, seed);
  while (map.size > SWARM_DETAIL_LRU_MAX) map.delete(map.keys().next().value!);
  return seed;
}

/** Looks up a partition-matching feed-root seed from mounted feeds or the bounded tap-time LRU. */
export function lookupFeedThreadSeed(bus: object, id: string, partKey: string): FeedThreadSeed | null {
  const clean = id.trim();
  if (!clean) return null;
  const srcs = feedSeedSourcesByBus.get(bus);
  if (srcs) {
    for (const fn of srcs) {
      const hit = fn(clean);
      if (hit && hit.partKey === partKey && !hit.node.deleted) return hit;
    }
  }
  const cached = feedSeedsByBus.get(bus)?.get(`${partKey}\0${clean}`);
  return cached && !cached.node.deleted ? cached : null;
}

const WORK_ORIGIN_KEYS = ['node_id', 'nodeId', 'task_id', 'taskId', 'goal_id', 'goalId', 'about'] as const;

const storeUidTag = (u: string): string => u.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
const storeUidMatches = (a: string, b: string): boolean =>
  a === b
  || (a.length === 12 && b.length > 12 && storeUidTag(b) === a)
  || (b.length === 12 && a.length > 12 && storeUidTag(a) === b);

// Mirrors clients/web/src/api_feed.rs resolve_thread_origin_messages so work-linked roots
// still paint on frame 0 while quietly background-revalidating thread_origins.
function mayHaveThreadOrigin(node: NodeRecord): boolean {
  if (node.tags.includes('task') || node.tags.includes('goal')) return true;
  const b = node.body;
  for (const k of WORK_ORIGIN_KEYS) {
    const raw = b[k];
    if (typeof raw !== 'string') continue;
    const t = raw.trim();
    const id = (t.startsWith('node:') ? t.slice(5) : t).trim();
    if (id && id !== node.id) return true;
  }
  return false;
}

/** True when a 0-reply, non-truncated feed seed is confirmed fresh against live SSE domain revisions. */
export function isFeedThreadSeedFresh(
  seed: FeedThreadSeed | null | undefined,
  rc: SwarmReadCacheLike | null | undefined,
  opts: {
    readonly storeId: string;
    readonly syncPhase: string;
    readonly resyncGen: number;
    readonly storeUid?: string;
    readonly hasCommittedReplies?: boolean;
    readonly bodyTruncated?: boolean;
  },
): boolean {
  if (!seed || !rc || opts.syncPhase !== 'live') return false;
  if (!seed.hasReplySummaries || seed.replyCount !== 0 || opts.hasCommittedReplies) return false;
  if (seed.bodyTruncated || opts.bodyTruncated || seed.node.deleted || seed.node.tags.includes('branch')) return false;
  if (mayHaveThreadOrigin(seed.node)) return false;
  if (seed.resyncGen !== opts.resyncGen) return false;
  if (seed.storeUid && opts.storeUid && !storeUidMatches(seed.storeUid, opts.storeUid)) return false;
  if (!seed.domain || seed.domainRev === undefined || !Number.isSafeInteger(seed.domainRev) || seed.domainRev < 0) return false;
  const sid = opts.storeId.trim() || 'default';
  if (seed.storeId !== sid) return false;
  const st = rc.stats?.(sid);
  if (!st || st.revConfirmed !== true || st.sseConnected === false) return false;
  if (rc.domainRev?.(seed.domain, sid) !== seed.domainRev) return false;
  if (seed.feedUrl && rc.peek) {
    const p = rc.peek(seed.feedUrl);
    if (!p || p.fresh !== true || p.domain !== seed.domain || p.domainRev !== seed.domainRev) return false;
    if ((seed.storeUid || p.storeUid) && (!seed.storeUid || !p.storeUid || !storeUidMatches(seed.storeUid, p.storeUid))) {
      return false;
    }
  }
  return rc.domainRev?.(`thread:${seed.node.id}`, sid) === seed.threadRev;
}

const inflightWarmByBus = new WeakMap<object, Map<string, { readonly p: Promise<HistoryPageResult>; readonly consume: () => void }>>();

/** Registers an in-flight thread head prefetch so a mid-flight `swarm.thread` open joins it (0 dup GET). */
export function trackInflightWarmThread(
  bus: object,
  partKey: string,
  scopeKey: string,
  p: Promise<HistoryPageResult>,
  consume: () => void,
): void {
  let m = inflightWarmByBus.get(bus);
  if (!m) { m = new Map(); inflightWarmByBus.set(bus, m); }
  const k = `${partKey}\0${scopeKey}`;
  const ent = { p, consume };
  m.set(k, ent);
  void p.then(() => undefined, () => undefined).finally(() => { if (m.get(k) === ent) m.delete(k); });
}

/** Joins and consumes a matching in-flight thread head prefetch on `bus`, if any. */
export function joinInflightWarmThread(
  bus: object | undefined,
  scopeKey: string,
  part: SwarmCachePartition,
  viewer: string,
): Promise<HistoryPageResult> | null {
  if (!bus) return null;
  const ent = inflightWarmByBus.get(bus)?.get(`${formatSwarmPartitionKey(part, viewer)}\0${scopeKey}`);
  if (!ent) return null;
  ent.consume();
  return ent.p;
}

/** Clears remotely hydrated thread nodes/channels, feed-root seeds, and warm prefetched threads cached on `bus`. */
export function clearHydratedThreads(bus: object): void {
  hydratedByBus.delete(bus);
  feedSeedsByBus.delete(bus);
  inflightWarmByBus.delete(bus);
  warmThreadsByBus.get(bus)?.lru.clear();
}

// Shared prefetch constants & pure thread-target resolution helper.

export const SWARM_PREFETCH_THREAD_LIMIT = 75;
export const SWARM_PREFETCH_FRESH_MS = 15_000;
export type SwarmPrefetchDwellSource = 'pointer' | 'focus';

const THREAD_TRIGGER_SEL = '.swarm-reply-bar,.swarm-reply-action,[data-action="open-replies"],[data-action="reply"],[data-action="open-thread"]';

/** Resolves a Chat thread root ID from a hovered/pressed reply affordance or focused (`j`/`k`) thread row. */
export function resolveThreadPrefetchTarget(
  target: EventTarget | null,
  kind: SwarmPrefetchDwellSource,
  messagesById?: ReadonlyMap<string, GraphMessage>,
): string {
  if (!target || typeof target !== 'object') return '';
  const el = target as Partial<HTMLElement>;
  if (typeof el.closest !== 'function') return '';
  const trig = el.closest<HTMLElement>(THREAD_TRIGGER_SEL);
  let art: HTMLElement | null = null;
  if (trig) {
    art = trig.closest<HTMLElement>('article.swarm-entry[data-message-id]');
  } else if (kind === 'focus') {
    art = el.matches?.('article.swarm-entry[data-message-id]')
      ? (el as HTMLElement)
      : (el.matches?.('[data-key],[data-feed-key]')
        ? (el.querySelector?.<HTMLElement>('article.swarm-entry[data-message-id]') ?? null)
        : null);
  }
  if (!art || art.dataset['pending'] === 'true' || art.dataset['status'] === 'failed') return '';
  const raw = art.dataset['messageId']?.trim() ?? '';
  if (!raw) return '';
  const msg = messagesById?.get(raw);
  if (msg && (msg.pending || msg.status === 'failed')) return '';
  const rootId = msg?.rootId || raw;
  if (!trig) {
    const root = messagesById?.get(rootId) ?? msg;
    if (art.dataset['hasReplies'] !== 'true' && !(root && root.replyCount > 0)) return '';
  }
  return rootId;
}
