// Direct viewer @mention detection, paired unread-mention rollups, and preserveDom badge sync.
// Zero DOM globals at module evaluation time so pure Node tests can import safely.

import type { BadgeTone, BadgeVariant, ImpBadge } from '@imp/components/badge.js';
import type { IconName } from '@imp/components/icon.js';
import { formatRelativeTime } from '@imp/core/format.js';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client.js';
import type { NodeRecord } from '@imp/core/state.js';
import {
  SWARM_DETAIL_LRU_MAX,
  type ScopedLru,
  type SwarmCachePartition,
  createScopedLru,
  getSharedOfflineCache,
  normalizeChannelParam,
  wipeSwarmAuth,
} from './channel_mute.js';
import type { GraphMessage, ReplySummary } from './graph.js';
import type { HistoryPageResult, HistoryScope } from './history_cache.js';
import {
  type ThreadReadCursor,
  type ThreadReadMessage,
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

export const EMPTY_MENTION_COUNTS: ReadonlyMap<string, number> = new Map();
export const EMPTY_MENTION_IDS: ReadonlySet<string> = new Set();

const mentionsByCounts = new WeakMap<ReadonlyMap<string, number>, Map<string, number>>();
const companionBadge = new WeakMap<HTMLElement, ImpBadge>();
const rowMentionState = new WeakMap<HTMLElement, number>();
const UNREAD_MENTION_ARIA_PREFIX = 'Unread mention from ';

/** Minimal message fields inspected for direct viewer `@mention` detection. */
export type MentionableMessage = Pick<
  ThreadReadMessage,
  'author' | 'authorKind' | 'pending' | 'status' | 'mentions' | 'body' | 'isAudit'
>;

/** Clamps a raw numeric count to a non-negative integer bounded by `max`. */
export function clampUnreadCount(raw: number | undefined, max = Infinity): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 1 || max <= 0) return 0;
  return Math.min(max, Math.floor(raw));
}

function capCount(count: number): string {
  const n = clampUnreadCount(count);
  return n <= 0 ? '' : n > 99 ? '99+' : String(n);
}

/** Formats a compact `@`-prefixed mention badge count (`''` when `< 1`, `@99+` cap). */
export function formatMentionCount(count: number): string {
  const s = capCount(count);
  return s ? `@${s}` : '';
}

/** Formats distinct accessible copy for total unread vs. direct unread mentions (no double-counting). */
export function formatUnreadSummary(unread: number, mentions = 0): string {
  const u = clampUnreadCount(unread);
  if (u <= 0) return '';
  const m = clampUnreadCount(mentions, u);
  if (m <= 0) return `${u} unread`;
  const mp = `${m} unread ${m === 1 ? 'mention' : 'mentions'}`;
  const other = u - m;
  return other > 0 ? `${mp}, ${other} other unread` : mp;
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

/** Counts unique unread replies directly mentioning `selfId` (at most 1 per message). */
export function countUnreadThreadMentions(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
): number {
  if (!cursor || replies.length === 0) return 0;
  let count = 0;
  let seen: Set<string> | null = null;
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (!isThreadReplyUnread(r, cursor, selfId) || !isDirectSelfMention(r, selfId)) continue;
    if (replies.length > 1 && r.id) {
      if (!seen) seen = new Set<string>();
      if (seen.has(r.id)) continue;
      seen.add(r.id);
    }
    count++;
  }
  return count;
}

/** Collects IDs of unique unread replies directly mentioning `selfId`. */
export function collectUnreadReplyMentionIds(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
): ReadonlySet<string> {
  if (!cursor || replies.length === 0) return EMPTY_MENTION_IDS;
  let out: Set<string> | null = null;
  for (let i = 0; i < replies.length; i++) {
    const r = replies[i]!;
    if (r.id && isThreadReplyUnread(r, cursor, selfId) && isDirectSelfMention(r, selfId)) {
      (out ??= new Set()).add(r.id);
    }
  }
  return out ?? EMPTY_MENTION_IDS;
}

/** Adds `delta` direct unread mentions to the sidecar map paired with `counts`. */
export function addUnreadMention(counts: Map<string, number>, key: string, delta: number): void {
  if (delta <= 0) return;
  let m = mentionsByCounts.get(counts);
  if (!m) {
    m = new Map();
    mentionsByCounts.set(counts, m);
  }
  m.set(key, (m.get(key) ?? 0) + delta);
}

/** Increments `counts[key]` for an unread message and records its direct mention when applicable. */
export function addUnreadMessage(
  counts: Map<string, number>,
  key: string,
  msg: ThreadReadMessage,
  selfId: string,
): void {
  counts.set(key, (counts.get(key) ?? 0) + 1);
  if (isDirectSelfMention(msg, selfId)) addUnreadMention(counts, key, 1);
}

const SUMMARY_MONOTONIC_SEQ_MAX = 1e11;
const ZERO_SUMMARY_UNREAD = Object.freeze({ unread: 0, mentions: 0 });

const sameSummarySeqSpace = (a: number, b: number): boolean =>
  a === 0 || b === 0 || (a >= SUMMARY_MONOTONIC_SEQ_MAX) === (b >= SUMMARY_MONOTONIC_SEQ_MAX);

const cursorCovers = (c: ThreadReadCursor, seq: number, id?: string): boolean =>
  seq < c.s || (seq === c.s && Boolean(c.f || (id ? c.h?.includes(id) : true)));

/** Counts unread & direct-mention entries in `summary.replies` not already present in committed live `replies`. */
export function countUnreadSummaryEntries(
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  summary: ReplySummary | undefined,
): { readonly unread: number; readonly mentions: number } {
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
    if (!r.pending && r.status !== 'failed' && typeof r.seq === 'number' && Number.isFinite(r.seq) && r.seq >= 0 && r.id) {
      seen.add(r.id);
    }
  }
  let unread = 0;
  let mentions = 0;
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i]!;
    if (!e.id || seen.has(e.id)) continue;
    if (typeof e.seq !== 'number' || !Number.isFinite(e.seq) || e.seq < 0) continue;
    if (!sameSummarySeqSpace(cursor.s, e.seq) || cursor.h?.includes(e.id)) continue;
    const msg: ThreadReadMessage = { id: e.id, seq: e.seq, author: e.author, pending: false, ...(e.mentions ? { mentions: e.mentions } : {}) };
    if (!isThreadReplyUnread(msg, cursor, selfId)) continue;
    seen.add(e.id);
    unread++;
    if (e.mentions && e.mentions.length > 0 && isDirectSelfMention(msg, selfId)) mentions++;
  }
  return unread === 0 ? ZERO_SUMMARY_UNREAD : { unread, mentions };
}

/** Adds a thread's unread reply count and paired direct-mention count (clamped to `unread`). */
export function addUnreadReplies(
  counts: Map<string, number>,
  key: string,
  unread: number,
  replies: readonly ThreadReadMessage[],
  cursor: ThreadReadCursor | null | undefined,
  selfId: string,
  summary?: ReplySummary,
): void {
  if (unread <= 0) return;
  counts.set(key, (counts.get(key) ?? 0) + unread);
  let mentions = replies.length > 0 ? countUnreadThreadMentions(replies, cursor, selfId) : 0;
  if (summary?.replies?.length) {
    mentions += countUnreadSummaryEntries(replies, cursor, selfId, summary).mentions;
  }
  if (mentions > 0) addUnreadMention(counts, key, Math.min(unread, mentions));
}

/** Returns the paired per-key unread direct-mention map for an unread `counts` map. */
export function getUnreadMentions(counts: ReadonlyMap<string, number> | null | undefined): ReadonlyMap<string, number> {
  return (counts && counts.size > 0 ? mentionsByCounts.get(counts) : undefined) ?? EMPTY_MENTION_COUNTS;
}

/** Returns `true` when two count maps hold identical key/value pairs. */
export function sameCountMap(a: ReadonlyMap<string, number>, b: ReadonlyMap<string, number>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [k, v] of a) if (b.get(k) !== v) return false;
  return true;
}

function setDataFlag(el: HTMLElement, key: string, on: boolean): boolean {
  if (on) {
    if (el.dataset[key] === 'true') return false;
    el.dataset[key] = 'true';
    return true;
  }
  if (!(key in el.dataset)) return false;
  delete el.dataset[key];
  return true;
}

export const MENTION_BADGE_ICON = 'at-sign' as const;
export const UNREAD_BADGE_ICON = 'mail' as const;
const BADGE_ICON_SIZE = '12';

function makeBadge(
  doc: Document,
  cls: string,
  part: string,
  tone: BadgeTone,
  variant: BadgeVariant,
  ariaHidden: boolean,
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.className = cls;
  b.tone = tone;
  b.variant = variant;
  b.size = 'sm';
  b.dataset['part'] = part;
  if (ariaHidden) b.setAttribute('aria-hidden', 'true');
  return b;
}

function placeBadge(parent: HTMLElement, badge: HTMLElement, before: Element | null): boolean {
  if ((badge.parentElement ?? badge.parentNode) === parent) {
    if (!before || !parent.children || typeof parent.insertBefore !== 'function') return false;
    const beforeIdx = Array.prototype.indexOf.call(parent.children, before);
    if (beforeIdx < 0 || Array.prototype.indexOf.call(parent.children, badge) < beforeIdx) return false;
    parent.insertBefore(badge, before);
    return true;
  }
  if (before && typeof parent.insertBefore === 'function') parent.insertBefore(badge, before);
  else parent.appendChild(badge);
  return true;
}

function syncBadgeContent(badge: HTMLElement, text: string, iconName?: IconName): boolean {
  const kids = badge.children;
  let changed = false;
  if (iconName) {
    let ic = kids[0] as HTMLElement | undefined;
    let cnt = kids[1] as HTMLElement | undefined;
    if (!ic || ic.tagName !== 'IMP-ICON' || !cnt || cnt.tagName !== 'SPAN' || kids.length !== 2) {
      if (!text) {
        if (kids.length > 0) { badge.replaceChildren(); changed = true; }
        if (badge.textContent !== '') { badge.textContent = ''; changed = true; }
        return changed;
      }
      const doc = badge.ownerDocument;
      ic = doc.createElement('imp-icon');
      ic.setAttribute('name', iconName);
      ic.setAttribute('size', BADGE_ICON_SIZE);
      ic.setAttribute('aria-hidden', 'true');
      cnt = doc.createElement('span');
      badge.replaceChildren(ic, cnt);
      changed = true;
    } else if (ic.getAttribute('name') !== iconName) {
      ic.setAttribute('name', iconName);
      changed = true;
    }
    if (badge.getAttribute('dir') !== 'ltr') { badge.setAttribute('dir', 'ltr'); changed = true; }
    if (cnt.textContent !== text) { cnt.textContent = text; changed = true; }
    return changed;
  }
  if (kids.length > 0) { badge.replaceChildren(); changed = true; }
  if (badge.textContent !== text) { badge.textContent = text; changed = true; }
  return changed;
}

function syncBadgeText(badge: ImpBadge | null, text: string, aria?: string, iconName?: IconName): boolean {
  if (!badge) return false;
  let changed = syncBadgeContent(badge, text, iconName);
  if (text) {
    if (aria !== undefined && badge.getAttribute('aria-label') !== aria) {
      badge.setAttribute('aria-label', aria);
      changed = true;
    }
    if (badge.hidden) { badge.hidden = false; changed = true; }
  } else {
    if (!badge.hidden) { badge.hidden = true; changed = true; }
    if (aria !== undefined && badge.getAttribute('aria-label') !== null) {
      badge.removeAttribute('aria-label');
      changed = true;
    }
  }
  return changed;
}

/** Formatted display & accessibility copy for a feed message's inline thread reply pill. */
export interface FormattedReplyBar {
  readonly count: number;
  readonly unread: number;
  readonly mentions: number;
  readonly otherUnread: number;
  readonly countLabel: string;
  readonly badgeText: string;
  readonly mentionBadgeText: string;
  readonly ariaLabel: string;
  readonly title: string;
}

/** Formats total, unread, and direct-mention reply counts for `.swarm-reply-bar`. */
export function formatReplyBarMeta(
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
  mentionCount = 0,
): FormattedReplyBar {
  const count = clampUnreadCount(msg.replyCount);
  const unread = clampUnreadCount(unreadCount, count);
  const mentions = clampUnreadCount(mentionCount, unread);
  const otherUnread = unread - mentions;
  const countLabel = count === 1 ? '1 reply' : `${count} replies`;
  const mentionBadgeText = capCount(mentions);
  const badgeText = capCount(otherUnread);
  const summary = formatUnreadSummary(unread, mentions);
  const lastRel = msg.lastReplyAt !== null
    ? formatRelativeTime(msg.lastReplyAt, { now: nowMs, style: 'short' })
    : '';
  const metaParts = [
    ...(summary ? [summary] : []),
    ...(msg.replyAuthors.length > 0 ? [`from ${msg.replyAuthors.slice(0, 3).join(', ')}`] : []),
    ...(lastRel ? [`last reply ${lastRel}`] : []),
  ];
  return {
    count,
    unread,
    mentions,
    otherUnread,
    countLabel,
    badgeText,
    mentionBadgeText,
    ariaLabel: metaParts.length > 0 ? `Open thread, ${countLabel}, ${metaParts.join(', ')}` : `Open thread, ${countLabel}`,
    title: metaParts.length > 0 ? `${countLabel} · ${metaParts.join(' · ')}` : '',
  };
}

/** Updates a `.swarm-reply-bar` pill's `[mention, unread, count]` icon badges in place. */
export function updateReplyBarEl(
  article: HTMLElement,
  bar: HTMLElement,
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
  mentionCount = 0,
): boolean {
  const fmt = formatReplyBarMeta(msg, unreadCount, nowMs, mentionCount);
  let changed = false;
  const countStr = String(fmt.count);
  const unreadStr = String(fmt.unread);
  const mentionStr = String(fmt.mentions);
  if (bar.dataset['replyCount'] !== countStr) { bar.dataset['replyCount'] = countStr; changed = true; }
  if (bar.dataset['unreadCount'] !== unreadStr) { bar.dataset['unreadCount'] = unreadStr; changed = true; }
  if (bar.dataset['mentionCount'] !== mentionStr) { bar.dataset['mentionCount'] = mentionStr; changed = true; }
  changed = setDataFlag(article, 'hasUnread', fmt.unread > 0) || changed;
  changed = setDataFlag(bar, 'hasUnread', fmt.unread > 0) || changed;
  changed = setDataFlag(article, 'hasMention', fmt.mentions > 0) || changed;
  changed = setDataFlag(bar, 'hasMention', fmt.mentions > 0) || changed;
  const countSpan = bar.querySelector<HTMLElement>(':scope > .swarm-reply-count');
  if (countSpan && countSpan.textContent !== fmt.countLabel) {
    countSpan.textContent = fmt.countLabel;
    changed = true;
  }
  let mBadge = bar.querySelector<ImpBadge>(':scope > .swarm-reply-mention');
  let uBadge = bar.querySelector<ImpBadge>(':scope > .swarm-reply-unread');
  if (fmt.badgeText && !uBadge) {
    uBadge = makeBadge(bar.ownerDocument, 'swarm-reply-unread', 'reply-unread', 'accent', 'soft', true);
  }
  if (uBadge) changed = placeBadge(bar, uBadge, countSpan) || changed;
  if (fmt.mentionBadgeText && !mBadge) {
    mBadge = makeBadge(bar.ownerDocument, 'swarm-reply-mention', 'reply-mention', 'warn', 'solid', true);
  }
  if (mBadge) changed = placeBadge(bar, mBadge, uBadge ?? countSpan) || changed;
  changed = syncBadgeText(mBadge, fmt.mentionBadgeText, undefined, MENTION_BADGE_ICON) || changed;
  changed = syncBadgeText(uBadge, fmt.badgeText, undefined, UNREAD_BADGE_ICON) || changed;
  if (bar.getAttribute('aria-label') !== fmt.ariaLabel) {
    bar.setAttribute('aria-label', fmt.ariaLabel);
    changed = true;
  }
  if (fmt.title) {
    if (bar.title !== fmt.title) { bar.title = fmt.title; changed = true; }
  } else if (bar.title || bar.hasAttribute('title')) {
    bar.title = '';
    bar.removeAttribute('title');
    changed = true;
  }
  return changed;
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

/** Syncs `swarm.thread` header mention and unread icon badges plus `data-*-count` in place. */
export function syncThreadUnreadBadge(
  badge: HTMLElement,
  wrap: HTMLElement,
  count: number,
  format: (n: number) => string,
  mentions = 0,
): void {
  const n = clampUnreadCount(count);
  const m = clampUnreadCount(mentions, n);
  const other = n - m;
  let mBadge = companionBadge.get(badge) ?? null;
  if (m > 0 && !mBadge) {
    const parent = (badge.parentElement ?? badge.parentNode) as HTMLElement | null;
    if (parent && badge.ownerDocument) {
      mBadge = makeBadge(badge.ownerDocument, 'swarm-thread-mention', 'thread-mention', 'warn', 'solid', false);
      placeBadge(parent, mBadge, badge);
      companionBadge.set(badge, mBadge);
    }
  }
  syncBadgeText(mBadge, m > 0 ? format(m) : '', m === 1 ? '1 unread mention' : `${m} unread mentions`, MENTION_BADGE_ICON);
  const uAria = other > 0
    ? `${other}${m > 0 ? ' other' : ''} unread ${other === 1 ? 'reply' : 'replies'}`
    : '';
  syncBadgeText(badge as ImpBadge, other > 0 ? format(other) : '', uAria, UNREAD_BADGE_ICON);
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
): ReadonlySet<string> {
  const nextIds = count > 0 && replies ? collectUnreadReplyMentionIds(replies, cursor, selfId) : EMPTY_MENTION_IDS;
  syncThreadUnreadBadge(badge, wrap, count, capCount, nextIds.size);
  syncMountedUnreadMentions(feed, prevIds, nextIds, msgs);
  return nextIds;
}

/** Syncs a channel drawer row's mute icon, mention/unread icon badges, and accessible label in place. */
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
): void {
  const u = clampUnreadCount(unread);
  const m = clampUnreadCount(mentions, u);
  const prevM = rowMentionState.get(entry.row) ?? -1;
  if (entry.unread !== u || prevM !== m || entry.muted !== muted) {
    entry.unread = u;
    entry.muted = muted;
    rowMentionState.set(entry.row, m);
    entry.row.dataset['unread'] = String(u);
    entry.row.dataset['mentions'] = String(m);
    entry.row.toggleAttribute('data-has-unread', u > 0);
    entry.row.toggleAttribute('data-has-mention', m > 0);
    entry.row.toggleAttribute('data-muted', muted);
    entry.muteIcon.hidden = !muted;
    let mBadge = companionBadge.get(entry.trailing) ?? null;
    if (m > 0 && !mBadge) {
      mBadge = makeBadge(entry.trailing.ownerDocument, 'swarm-channel-mention', 'channel-mention', 'warn', 'solid', true);
      placeBadge(entry.trailing, mBadge, entry.badge);
      companionBadge.set(entry.trailing, mBadge);
    }
    if (mBadge) {
      mBadge.tone = 'warn';
      mBadge.variant = muted ? 'soft' : 'solid';
    }
    syncBadgeText(mBadge, m > 0 ? format(m) : '', undefined, MENTION_BADGE_ICON);
    entry.badge.tone = muted ? 'neutral' : 'accent';
    entry.badge.variant = 'soft';
    const other = u - m;
    syncBadgeText(entry.badge, other > 0 ? format(other) : '', undefined, UNREAD_BADGE_ICON);
    entry.trailing.hidden = u <= 0 && !muted && !pendingLabel;
  }
  const prevPend = entry.row.dataset['pendingLabel'] ?? '';
  if (prevPend !== pendingLabel) {
    if (pendingLabel) entry.row.dataset['pendingLabel'] = pendingLabel;
    else delete entry.row.dataset['pendingLabel'];
    let pBadge = entry.trailing.querySelector<ImpBadge>('[data-part="channel-pending"]');
    if (pendingLabel && !pBadge) {
      pBadge = makeBadge(entry.trailing.ownerDocument, 'swarm-channel-pending', 'channel-pending', 'neutral', 'soft', true);
      placeBadge(entry.trailing, pBadge, entry.muteIcon);
    }
    if (pBadge) {
      pBadge.tone = pendingLabel === 'Needs review' ? 'warn' : pendingLabel === 'Failed' ? 'danger' : 'neutral';
      syncBadgeText(pBadge, pendingLabel);
    }
    entry.trailing.hidden = u <= 0 && !muted && !pendingLabel;
  }
  const summary = formatUnreadSummary(u, m);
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
  const u = clampUnreadCount(unread);
  const m = clampUnreadCount(mentions, u);
  const other = u - m;
  const uPressed = toggle.isActive();
  const uCount = m > 0 ? `${other} other unread (${u} total)` : `${u} unread`;
  const badgeAction: ChatBreadcrumbBadgeAction = Object.freeze({
    onActivate: toggle.onToggle,
    pressed: uPressed,
    ariaLabel: `${uCount}, filter unread`,
    title: uPressed ? `${label} · Unread filter on` : `${label} · Filter unread`,
    focusKey: 'swarm-channel-unread-badge',
  });
  const mPressed = toggle.isMentionsActive && toggle.onToggleMentions ? toggle.isMentionsActive() : false;
  const mentionBadgeAction: ChatBreadcrumbBadgeAction | undefined = toggle.isMentionsActive && toggle.onToggleMentions
    ? Object.freeze({
        onActivate: toggle.onToggleMentions,
        pressed: mPressed,
        ariaLabel: `${m} unread ${m === 1 ? 'mention' : 'mentions'}, filter mentions`,
        title: mPressed ? `${label} · Mentions filter on` : `${label} · Filter unread mentions`,
        focusKey: 'swarm-channel-mentions-badge',
      })
    : undefined;
  const w = clampUnreadCount(waiting);
  const wPressed = toggle.isWaitingActive && toggle.onToggleWaiting ? toggle.isWaitingActive() : false;
  const waitingBadgeAction: ChatBreadcrumbBadgeAction | undefined = toggle.isWaitingActive && toggle.onToggleWaiting
    ? Object.freeze({
        onActivate: toggle.onToggleWaiting,
        pressed: wPressed,
        ariaLabel: `${w} waiting on you, filter waiting on you`,
        title: wPressed ? `${label} · Waiting on you filter on` : `${label} · Filter waiting on you`,
        focusKey: 'swarm-channel-waiting-badge',
      })
    : undefined;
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

/** Clears remotely hydrated thread nodes/channels and warm prefetched threads cached on `bus`. */
export function clearHydratedThreads(bus: object): void {
  hydratedByBus.delete(bus);
  warmThreadsByBus.get(bus)?.lru.clear();
}

// Shared prefetch constants & pure thread-target ranking/resolution helpers.

export const SWARM_PREFETCH_DWELL_MS = 80;
export const SWARM_PREFETCH_MAX_CONCURRENCY = 2;
export const SWARM_PREFETCH_IDLE_TOP_N = 5;
export const SWARM_PREFETCH_FRESH_MS = 15_000;
export const SWARM_PREFETCH_NAV_YIELD_MS = 200;
export type SwarmPrefetchDwellSource = 'pointer' | 'focus';

const THREAD_TRIGGER_SEL = '.swarm-reply-bar,.swarm-reply-action,[data-action="open-replies"],[data-action="reply"],[data-action="open-thread"]';

/** Ranks up to `limit` (default 5) unread thread root IDs in the active channel (mentions first, then newest). */
export function pickTopUnreadThreads(
  messages: readonly GraphMessage[],
  counts: ReadonlyMap<string, number>,
  activeThread = '',
  limit = SWARM_PREFETCH_IDLE_TOP_N,
): string[] {
  const cap = Math.max(0, Math.trunc(limit));
  if (cap === 0 || counts.size === 0 || messages.length === 0) return [];
  const mentions = getUnreadMentions(counts);
  const open = activeThread.trim();
  const cands: GraphMessage[] = [];
  for (const m of messages) {
    if (m.pending || m.status === 'failed' || m.id === open) continue;
    if ((counts.get(m.id) ?? 0) > 0) cands.push(m);
  }
  if (cands.length === 0) return [];
  cands.sort((a, b) => {
    const am = (mentions.get(a.id) ?? 0) > 0 ? 1 : 0;
    const bm = (mentions.get(b.id) ?? 0) > 0 ? 1 : 0;
    if (am !== bm) return bm - am;
    const at = a.lastReplyAt ?? a.updatedAt ?? a.createdAt;
    const bt = b.lastReplyAt ?? b.updatedAt ?? b.createdAt;
    if (at !== bt) return bt - at;
    if (a.seq !== b.seq) return b.seq - a.seq;
    return a.id.localeCompare(b.id);
  });
  return cands.slice(0, cap).map((m) => m.id);
}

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
