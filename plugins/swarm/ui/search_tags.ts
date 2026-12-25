// Page-scoped `#` tag projection, filtering, and PageSearchSource wiring for swarm.feed and swarm.thread.
// Consumes typed RolledWait/WaitTargetView only (zero raw waiting:* tag parsing, zero cross-plugin imports).

import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import { type ImpChip, defineChip } from '@imp/components/chip.js';
import type { ImpFeed } from '@imp/components/feed.js';
import { type ImpIcon, defineIcon } from '@imp/components/icon.js';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  isSearchTagBody,
  registerPageSearch,
  sanitizeNodeSearchTag,
  VIEW_TAG_PREFIX,
  isValidSourceView,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import type { ImpStateCard } from '@imp/components/state_card.js';
import { type ReadonlySignal, type Signal, computed, signal, untrack } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type AnyUiState, type SwarmSharedBus, acquireSwarmBus, queryNodes } from './bus.js';
import { syncClearFilterAction } from './channel_mute.js';
import {
  CHANNEL_QUERY_TAGS,
  MAIN_CHANNEL,
  buildVisibleChannels,
  mergeChannelNodes,
  projectPluginChannels,
  projectUserChannels,
} from './channels.js';
import {
  CHAT_SEARCH_TAGS,
  type ChatFilterShortcuts,
  EMPTY_CHAT_SHORTCUTS,
  HAS_UNREAD_TAG_RE,
  HAS_WAITING_TAG_RE,
  HAS_WORKING_TAG_RE,
  type RootAttentionCounts,
  buildChatFilterShortcuts,
  countRootAttention,
  createFeedFilterController,
  createFeedTopbarSync,
  describeEmptyChatFilter,
  isRootMessageMentionUnread,
  isRootMessageUnread,
  parseChatFilter,
  registerChatFilterEngine,
  registerFeedPageSearch,
  serializeChatFilter,
} from './feed_read.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  type StreamRow,
  buildThreadRows,
  filterOmniMessages,
  stripAgentPrincipal,
} from './graph.js';
import { MENTION_BADGE_ICON, UNREAD_BADGE_ICON, isDirectSelfMention } from './mentions.js';
import { createStreamRowStabilizer } from './message_body.js';
import {
  TAG_SWARM_WAKE,
  type ThreadReadCursor,
  type ThreadReadStore,
  isThreadReplyUnread,
} from './message_status.js';
import { type DerivedWorkRef, hasActiveDerivedWork } from './provenance.js';
import {
  type RolledWait,
  WORK_LINK_EDGE_KINDS,
  WORK_LINK_KEYS,
  acquireWaitingStore,
  hasViewerWait,
  isActiveWorkNode,
  matchesWaitingToken,
  projectWaiting,
  readThreadWaiting,
  splitWaitingQuery,
} from './waiting.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';

export {
  CHAT_SEARCH_TAGS,
  type ChatFilterShortcuts,
  EMPTY_CHAT_SHORTCUTS,
  HAS_UNREAD_TAG_RE,
  HAS_WAITING_TAG_RE,
  HAS_WORKING_TAG_RE,
  type RootAttentionCounts,
  buildChatFilterShortcuts,
  countRootAttention,
  createFeedFilterController,
  createFeedTopbarSync,
  describeEmptyChatFilter,
  isRootMessageMentionUnread,
  isRootMessageUnread,
  parseChatFilter,
  registerFeedPageSearch,
  serializeChatFilter,
};

export const THREAD_FILTER_STORAGE_KEY = 'swarm.thread.filters.v1' as const;
const MAX_THREAD_FILTERS = 32;
const MAX_SEARCH_ITEMS = 500;
const BAD_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

const MSG_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['message', 'post', 'event', 'waiting', TAG_SWARM_WAKE]),
  prefixes: ['waiting:', 'channel:', VIEW_TAG_PREFIX, 'swarm:', `${TAG_SWARM_WAKE}:`],
};

export const THREAD_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'unread', description: 'Unread replies in this thread', icon: UNREAD_BADGE_ICON, alwaysShow: true },
  { tag: 'working', description: 'Active agent turn', icon: 'bot', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'hourglass', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'hourglass' },
  { tag: 'mention', description: 'Mentions you', icon: MENTION_BADGE_ICON, alwaysShow: true },
  { tag: 'attachment', description: 'Has attachment', icon: 'paperclip', alwaysShow: true },
  { tag: 'root', description: 'Thread root message', icon: 'message-circle' },
]);

const collapse = (s: string): string => s.replace(/\s+/g, ' ').trim();
const clip = (s: string, max: number): string => (s.length <= max ? s : `${s.slice(0, max - 1).trimEnd()}\u2026`);
const cssEsc = (v: string): string =>
  typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
const uniq = (xs: readonly string[]): string[] => {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of xs) {
    const s = raw.trim();
    if (!s || seen.has(s)) continue;
    seen.add(s);
    out.push(s);
  }
  return out;
};
const tick = (): Promise<void> => new Promise((r) => queueMicrotask(r));

const mentionsViewer = (msg: GraphMessage, selfId?: string): boolean =>
  Boolean(selfId?.trim()) && isDirectSelfMention(msg, selfId!);

function collectRealMessageTags(msg: GraphMessage, replies?: readonly GraphMessage[]): string[] {
  const out = new Set<string>();
  for (const raw of msg.tags) {
    const t = sanitizeNodeSearchTag(raw, MSG_TAG_EXCLUDE);
    if (t) out.add(t);
  }
  if (replies) {
    for (const r of replies) {
      for (const raw of r.tags) {
        const t = sanitizeNodeSearchTag(raw, MSG_TAG_EXCLUDE);
        if (t) out.add(t);
      }
    }
  }
  return [...out];
}

export interface MessageSearchTagContext {
  readonly unread?: boolean;
  readonly working?: boolean;
  readonly waits?: readonly RolledWait[];
  readonly selfId?: string;
  readonly replies?: readonly GraphMessage[];
  readonly isRoot?: boolean;
}

/** Collects canonical lowercase `#` tags (derived states + typed waits + sanitized node tags) for a message. */
export function collectMessageSearchTags(msg: GraphMessage, ctx: MessageSearchTagContext = {}): readonly string[] {
  const out = new Set<string>();
  if (ctx.unread) out.add('unread');
  if (ctx.working) out.add('working');
  if (ctx.waits && ctx.waits.length > 0) {
    out.add('waiting');
    for (const rw of ctx.waits) {
      if (rw.isMe) out.add('waiting:me');
      for (const wt of rw.targets) {
        const tok = `waiting:${wt.wait_target}`.toLowerCase();
        if (isSearchTagBody(tok)) out.add(tok);
      }
    }
  }
  if (mentionsViewer(msg, ctx.selfId) || ctx.replies?.some((r) => mentionsViewer(r, ctx.selfId))) {
    out.add('mention');
  }
  if (msg.attachments.length > 0 || ctx.replies?.some((r) => r.attachments.length > 0)) {
    out.add('attachment');
  }
  if (ctx.isRoot) out.add('root');
  if (msg.isAudit) out.add('audit');
  if (isValidSourceView(msg.sourceView)) out.add(`${VIEW_TAG_PREFIX}${msg.sourceView}`);
  if (ctx.replies) {
    for (const r of ctx.replies) {
      if (isValidSourceView(r.sourceView)) out.add(`${VIEW_TAG_PREFIX}${r.sourceView}`);
    }
  }
  for (const t of collectRealMessageTags(msg, ctx.replies)) out.add(t);
  return [...out];
}

/** Returns true when `msg` satisfies every committed `#<tag>` token (`AND`), routing `waiting:*` via typed waits. */
export function matchesMessageSearchTags(
  msg: GraphMessage,
  required: readonly string[],
  ctx: MessageSearchTagContext = {},
): boolean {
  if (required.length === 0) return true;
  let cached: readonly string[] | null = null;
  for (const tag of required) {
    if (tag.startsWith('waiting:')) {
      if (!matchesWaitingToken(ctx.waits, tag, ctx.selfId)) return false;
      continue;
    }
    if (cached === null) cached = collectMessageSearchTags(msg, ctx);
    if (!cached.includes(tag)) return false;
  }
  return true;
}

/** Scrolls an `<imp-feed>` to `msgId` (expanding a collapsed audit cluster if needed) and returns its row element. */
export async function resolveFeedMessageTarget(
  feed: ImpFeed<StreamRow> | null,
  msgId: string,
  rowKey = msgId,
): Promise<HTMLElement | null> {
  if (!feed) return null;
  const find = (k: string): HTMLElement | null => {
    const wrap = feed.querySelector<HTMLElement>(`[data-key="${cssEsc(k)}"]`);
    return wrap?.querySelector<HTMLElement>('article, imp-message') ?? wrap;
  };
  const items: readonly StreamRow[] = Array.isArray(feed.items) ? feed.items : [];
  if (!items.some((r) => r.key === rowKey)) {
    const cluster = items.find((r) => r.kind === 'audit-cluster' && r.messages.some((m) => m.id === msgId));
    if (cluster && cluster.kind === 'audit-cluster') {
      feed.scrollToItem?.(cluster.key, { align: 'center', focus: false });
      let cEl = find(cluster.key);
      if (!cEl) { await tick(); cEl = find(cluster.key); }
      if (cEl && !cluster.expanded) {
        (cEl.querySelector<HTMLElement>('[data-audit-cluster]') ?? cEl).click();
        await tick();
      }
      feed.scrollToItem?.(msgId, { align: 'center', focus: false });
      const hit = find(msgId);
      if (hit) return hit;
      await tick();
      return find(msgId) ?? cEl;
    }
  }
  feed.scrollToItem?.(rowKey, { align: 'center', focus: false });
  const direct = find(rowKey);
  if (direct) return direct;
  await tick();
  return find(rowKey);
}

function buildMessageItem(
  msg: GraphMessage,
  opts: {
    readonly id: string;
    readonly category: string;
    readonly ctx: MessageSearchTagContext;
    readonly badge?: string;
    readonly resolveTarget?: () => Promise<HTMLElement | null>;
  },
): PageSearchItem | null {
  const body = collapse(msg.body);
  const attNames = msg.attachments.map((a) => a.name).filter(Boolean);
  const primary = body || attNames.join(', ');
  if (!primary) return null;
  const label = clip(primary, 120);
  const rc = !opts.ctx.isRoot && msg.replyCount > 0
    ? `${msg.replyCount} ${msg.replyCount === 1 ? 'reply' : 'replies'}`
    : '';
  const desc = [msg.author, rc, body.length > 120 ? clip(body, 280) : ''].filter(Boolean).join(' \u00b7 ');
  const realTags = collectRealMessageTags(msg, opts.ctx.replies);
  const kws: string[] = [
    msg.id, msg.shortId, msg.author, `@${msg.author}`,
    ...realTags,
    ...msg.mentions,
    ...msg.mentions.map((m) => `@${m}`),
    ...msg.about,
    ...msg.cites,
    ...attNames,
    ...msg.attachments.map((a) => a.mime),
  ];
  if (body.length > 120) kws.push(body.slice(0, 2000));
  const tags = collectMessageSearchTags(msg, opts.ctx);
  return {
    id: opts.id,
    label,
    ...(desc ? { description: desc } : {}),
    category: opts.category,
    ...(opts.badge ? { badge: clip(opts.badge, 24) } : {}),
    icon: !body && attNames.length > 0 ? 'paperclip' : 'message-circle',
    keywords: uniq(kws),
    ...(tags.length > 0 ? { tags } : {}),
    ...(opts.resolveTarget ? { resolveTarget: opts.resolveTarget } : {}),
  };
}

/** Builds newest-first page-search items for `swarm.feed` with unified `#` tags (derived states kept out of keywords). */
export function buildFeedSearchItems(
  messages: readonly GraphMessage[],
  opts: {
    readonly category?: string;
    readonly selfId?: string;
    readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
    readonly unreadIds?: ReadonlySet<string>;
    readonly workingIds?: ReadonlySet<string>;
    readonly waitingByThread?: ReadonlyMap<string, readonly RolledWait[]>;
    readonly getFeed?: () => ImpFeed<StreamRow> | null;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const category = opts.category?.trim() || 'Chat';
  for (let i = messages.length - 1; i >= 0 && out.length < MAX_SEARCH_ITEMS; i--) {
    const m = messages[i]!;
    const replies = opts.repliesByRoot?.get(m.id);
    const waits = opts.waitingByThread?.get(m.id);
    const item = buildMessageItem(m, {
      id: `feed:0:${m.id}`,
      category,
      ...(m.author ? { badge: m.author } : {}),
      ctx: {
        unread: Boolean(opts.unreadIds?.has(m.id)),
        working: Boolean(opts.workingIds?.has(m.id)),
        ...(waits ? { waits } : {}),
        ...(opts.selfId ? { selfId: opts.selfId } : {}),
        ...(replies ? { replies } : {}),
      },
      ...(opts.getFeed ? { resolveTarget: () => resolveFeedMessageTarget(opts.getFeed!(), m.id) } : {}),
    });
    if (item) out.push(item);
  }
  return out;
}

/** Registers the `swarm.feed` `PageSearchSource` on `wrap`. */
/** Filters thread messages by `#` tags (`AND`), typed `waiting:*` tokens, and plain/structured text. */
export function filterThreadMessages(
  messages: readonly GraphMessage[],
  q: string,
  ctxFor: (msg: GraphMessage) => MessageSearchTagContext,
  selfId?: string,
): readonly GraphMessage[] {
  if (!q.trim()) return messages;
  const { tags, rest: afterTags } = splitSearchTagTokens(q);
  let base = tags.length > 0
    ? messages.filter((m) => matchesMessageSearchTags(m, tags, ctxFor(m)))
    : messages;
  const { tokens: waitTokens, rest } = splitWaitingQuery(afterTags);
  if (waitTokens.length > 0) {
    base = base.filter((m) => {
      const ws = ctxFor(m).waits;
      return waitTokens.every((t) => matchesWaitingToken(ws, t, selfId));
    });
  }
  return filterOmniMessages(base, rest, undefined, { isWorking: (m) => Boolean(ctxFor(m).working) });
}

/** Options for {@link buildThreadSearchItems}. */
export interface BuildThreadSearchItemsOptions {
  readonly rootTitle?: string;
  readonly knowledge?: ReadonlyMap<string, KnowledgeDoc>;
  readonly ctxFor?: (msg: GraphMessage, isRoot: boolean) => MessageSearchTagContext;
  readonly resolveTarget?: (
    rowKey: string,
    messageId: string,
    clusterKey?: string,
  ) => HTMLElement | null | Promise<HTMLElement | null>;
}

function toThreadSearchItem(
  m: GraphMessage,
  rowKey: string,
  isRoot: boolean,
  clusterKey: string | undefined,
  opts: BuildThreadSearchItemsOptions,
): PageSearchItem | null {
  const body = collapse(m.body);
  const names: string[] = [];
  const mimes: string[] = [];
  const kws = new Set<string>();
  const add = (v?: string): void => { const t = v?.trim(); if (t) kws.add(t); };
  for (const a of m.attachments) {
    const nm = collapse(a.name);
    if (nm) { names.push(nm); add(nm); }
    const mm = a.mime.trim();
    if (mm) { mimes.push(mm); add(mm); }
    add(a.blobId);
  }
  const att = names.join(', ');
  const raw = body || att;
  if (!raw) return null;
  const author = m.author.trim();
  const bare = author.replace(/^(?:human|agent|system|role):/i, '').trim();
  add(m.id); add(m.shortId); add(author);
  if (bare) { add(bare); add(`@${bare}`); }
  if (isRoot && opts.rootTitle && opts.rootTitle !== 'Thread') add(opts.rootTitle);
  const st = m.status !== 'sent' ? m.status : '';
  add(st);
  if (m.errorMessage) add(collapse(m.errorMessage));
  for (const t of collectRealMessageTags(m)) add(t);
  for (const u of m.mentions) { const c = u.trim(); if (c) { add(c); add(c.startsWith('@') ? c : `@${c}`); } }
  for (const r of [...m.about, ...m.cites]) {
    const c = r.trim();
    if (!c) continue;
    add(c);
    const title = opts.knowledge?.get(c)?.title;
    if (title) add(collapse(title));
  }
  if (body.length > 120) add(body.slice(0, 16_000));
  const attMeta = body ? att : mimes.join(', ');
  const desc = [
    author,
    attMeta ? clip(attMeta, 80) : '',
    st,
    body.length > 120 ? clip(body, 280) : '',
  ].filter(Boolean).join(' \u00b7 ');
  const tags = collectMessageSearchTags(m, opts.ctxFor ? opts.ctxFor(m, isRoot) : { isRoot });
  const res = opts.resolveTarget;
  return {
    id: `thread:${m.id}`,
    label: clip(raw, 120),
    ...(desc ? { description: desc } : {}),
    category: 'Thread',
    badge: isRoot ? 'Root' : (m.isAudit ? 'System' : ''),
    icon: !body && m.attachments.length ? 'paperclip' : 'message-circle',
    ...(kws.size ? { keywords: [...kws] } : {}),
    ...(tags.length > 0 ? { tags } : {}),
    ...(res ? { resolveTarget: () => res(rowKey, m.id, clusterKey) } : {}),
  };
}

/** Indexes strictly the open thread's root + replies (newest-first, incl. attachments, `#` tags & collapsed audit clusters). */
export function buildThreadSearchItems(
  rows: readonly StreamRow[],
  opts: BuildThreadSearchItemsOptions = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const seen = new Set<string>();
  const rootRow = rows.find((r): r is Extract<StreamRow, { readonly kind: 'message' }> => r.kind === 'message' && Boolean(r.isRoot));
  const rootItem = rootRow ? toThreadSearchItem(rootRow.message, rootRow.key, true, undefined, opts) : null;
  if (rootRow) seen.add(rootRow.message.id);
  const cap = rootItem ? 999 : 1_000;
  const push = (m: GraphMessage, key: string, cluster?: string): void => {
    if (out.length >= cap || seen.has(m.id)) return;
    const it = toThreadSearchItem(m, key, false, cluster, opts);
    if (it) { seen.add(m.id); out.push(it); }
  };
  for (let i = rows.length - 1; i >= 0 && out.length < cap; i--) {
    const r = rows[i]!;
    if (r.kind === 'message' || r.kind === 'audit') push(r.message, r.key);
    else if (r.kind === 'audit-cluster' && !r.expanded) {
      for (let j = r.messages.length - 1; j >= 0 && out.length < cap; j--) push(r.messages[j]!, r.messages[j]!.id, r.key);
    }
  }
  if (rootItem) out.push(rootItem);
  return out;
}

export interface ThreadSearchView {
  readonly open: boolean;
  readonly missing: boolean;
  readonly hydrating: boolean;
  readonly requestedId?: string;
  readonly title?: string;
  readonly rootId: string;
  readonly rootChannel: string;
  readonly rows: readonly StreamRow[];
  readonly replies: readonly GraphMessage[];
  readonly selfId: string;
  readonly knowledge: ReadonlyMap<string, KnowledgeDoc>;
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
}

/** Registers reactive `#` tag search + persisted per-thread filter state on `swarm.thread`. */
export function createThreadSearch(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: ImpFeed<StreamRow>;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal'>;
  readonly bus: SwarmSharedBus;
  readonly readStore: ThreadReadStore;
  readonly viewModel: ReadonlySignal<ThreadSearchView>;
  readonly expandedAudits?: Signal<ReadonlySet<string>>;
  readonly searchVersion?: ReadonlySignal<number>;
  readonly getRenderedRows?: (vm: ThreadSearchView) => readonly StreamRow[];
  readonly getDivider: () => ThreadReadCursor | null;
  readonly getActivity: () => ReadonlyMap<string, unknown>;
}): {
  readonly filterRows: (vm: ThreadSearchView) => readonly StreamRow[];
  readonly hideEmpty: () => void;
  readonly clearIfActive: () => boolean;
} {
  const { doc, wrap, feed, ctx, bus, readStore, viewModel } = opts;
  const persisted = typeof ctx.state.local === 'function'
    ? ctx.state.local<JsonValue>('persisted', THREAD_FILTER_STORAGE_KEY, {})
    : signal<JsonValue>({});
  const readMap = (v: JsonValue): Record<string, string> => {
    if (!v || typeof v !== 'object' || Array.isArray(v)) return {};
    const out: Record<string, string> = {};
    for (const [k, val] of Object.entries(v)) {
      if (!BAD_KEYS.has(k) && typeof val === 'string' && val.trim()) out[k] = val.trim();
    }
    return out;
  };
  const queryFor = (rootId: string, track: boolean): string => {
    if (!rootId || BAD_KEYS.has(rootId)) return '';
    const m = readMap(track ? persisted.value : persisted.peek());
    return Object.hasOwn(m, rootId) ? m[rootId]! : '';
  };
  const setFilter = (q: string): void => {
    const rootId = viewModel.peek().rootId;
    if (!rootId || BAD_KEYS.has(rootId)) return;
    const next = readMap(persisted.peek());
    delete next[rootId];
    const clean = q.trim();
    if (clean) next[rootId] = clean;
    const keys = Object.keys(next);
    const trimmed: Record<string, string> = {};
    for (const k of keys.slice(Math.max(0, keys.length - MAX_THREAD_FILTERS))) trimmed[k] = next[k]!;
    persisted.value = trimmed;
  };

  let emptyCard: ImpStateCard | null = null;
  let clearBtn: ImpButton | null = null;
  const dismissEmpty = (): void => {
    if (!emptyCard) return;
    emptyCard.hidden = true;
    if (clearBtn) syncClearFilterAction(emptyCard, clearBtn, false);
  };
  const hideEmpty = (): void => {
    dismissEmpty();
    delete wrap.dataset['filterActive'];
    delete wrap.dataset['filterQuery'];
  };
  const showEmpty = (q: string): void => {
    const clean = q.trim();
    if (!clean) { dismissEmpty(); return; }
    if (!emptyCard) {
      emptyCard = doc.createElement('imp-state-card') as ImpStateCard;
      emptyCard.className = 'swarm-thread-state';
      emptyCard.dataset['part'] = 'thread-filter-empty';
      emptyCard.kind = 'empty';
      emptyCard.icon = 'search';
      emptyCard.setAttribute('title', 'No matching messages');
      clearBtn = doc.createElement('imp-button') as ImpButton;
      clearBtn.variant = 'secondary';
      clearBtn.size = 'sm';
      clearBtn.dataset['action'] = 'clear-thread-filter';
      clearBtn.textContent = 'Clear filter';
      clearBtn.addEventListener('click', () => setFilter(''), { signal: ctx.signal });
      feed.parentNode?.insertBefore(emptyCard, feed);
    }
    if (clearBtn) syncClearFilterAction(emptyCard, clearBtn, true);
    emptyCard.description = `No messages in this thread matched "${clean}".`;
    emptyCard.hidden = false;
    feed.hidden = true;
  };

  const makeCtxFor = (vm: ThreadSearchView, waitsByMsg: ReadonlyMap<string, readonly RolledWait[]>, liveCur: ThreadReadCursor | null) => {
    const divCur = opts.getDivider();
    const act = opts.getActivity();
    return (msg: GraphMessage, isRoot = msg.id === vm.rootId): MessageSearchTagContext => {
      const unread = !isRoot && (
        (liveCur !== null && isThreadReplyUnread(msg, liveCur, vm.selfId))
        || (divCur !== null && isThreadReplyUnread(msg, divCur, vm.selfId))
      );
      const waits = waitsByMsg.get(msg.id);
      return {
        unread,
        working: act.has(msg.id),
        ...(waits ? { waits } : {}),
        selfId: vm.selfId,
        isRoot,
      };
    };
  };

  const stab = createStreamRowStabilizer();
  const filterActive = computed(() => {
    const vm = viewModel.value;
    return vm.open && Boolean(queryFor(vm.rootId, true));
  });
  const findRow = (key: string, id: string): HTMLElement | null => {
    const mSel = `[data-message-id="${cssEsc(id)}"]`;
    const h = feed.querySelector<HTMLElement>(`[data-key="${cssEsc(key)}"]`);
    return h ? (h.querySelector<HTMLElement>(`article, imp-message, ${mSel}`) ?? h) : feed.querySelector<HTMLElement>(mSel);
  };
  const jumpRow = (key: string, id: string, ck?: string): HTMLElement | null | Promise<HTMLElement | null> => {
    if (!feed.scrollToItem(key, { align: 'center', focus: false }) && ck) {
      feed.scrollToItem(ck, { align: 'center', focus: false });
    }
    return findRow(key, id) ?? Promise.resolve().then(() => findRow(key, id) ?? (ck ? findRow(ck, id) : null));
  };

  let seq = 0;
  const version = computed(() => {
    if (opts.searchVersion) void opts.searchVersion.value;
    const vm = viewModel.value;
    void queryFor(vm.rootId, true);
    void readStore.state.value;
    void bus.readOverride.value;
    void readThreadWaiting(feed);
    return ++seq;
  });

  registerPageSearch(wrap, {
    id: 'swarm.thread',
    get label() {
      const t = viewModel.peek().title;
      return t && t !== 'Thread' ? `Search thread: ${t}` : 'Search thread';
    },
    placeholder: 'Search this thread or #tag\u2026',
    get emptyText() {
      const vm = viewModel.peek();
      if (!vm.open || vm.missing || (feed.hidden && !queryFor(vm.rootId, false))) {
        return 'Nothing to search in this thread';
      }
      return 'No matches in this thread';
    },
    version,
    filterActive,
    getTags: () => THREAD_SEARCH_TAGS,
    getFilter: () => queryFor(viewModel.peek().rootId, false),
    applyFilter: setFilter,
    clearFilter: () => setFilter(''),
    getItems: () => untrack(() => {
      const vm = viewModel.peek();
      if (!vm.open || vm.missing || feed.hidden) return [];
      const liveCur = readStore.cursorFor(vm.rootId, bus.readOverride.peek(), vm.rootChannel);
      const ctxFor = makeCtxFor(vm, readThreadWaiting(feed), liveCur);
      const q = queryFor(vm.rootId, false);
      let rows = opts.getRenderedRows ? opts.getRenderedRows(vm) : (vm.hydrating ? [] : vm.rows);
      if (q && rows.length > 0) {
        const rootMsg = vm.messagesById.get(vm.rootId) ?? null;
        if (!opts.getRenderedRows && rootMsg) {
          const matched = filterThreadMessages(vm.replies, q, ctxFor, vm.selfId);
          rows = buildThreadRows(rootMsg, matched, undefined, opts.expandedAudits?.peek());
        }
        if (rootMsg && filterThreadMessages([rootMsg], q, ctxFor, vm.selfId).length === 0) {
          rows = rows.filter((r) => !(r.kind === 'message' && r.isRoot));
        }
      }
      return buildThreadSearchItems(rows, {
        knowledge: vm.knowledge,
        ...(vm.title !== undefined ? { rootTitle: vm.title } : {}),
        ctxFor,
        resolveTarget: (key, id, ck) => {
          if (ctx.signal.aborted || !wrap.isConnected || wrap.hidden || feed.hidden) return null;
          if (ck && opts.expandedAudits && !opts.expandedAudits.peek().has(ck)) {
            opts.expandedAudits.value = new Set([...opts.expandedAudits.peek(), ck]);
            return Promise.resolve().then(() => jumpRow(key, id, ck));
          }
          return jumpRow(key, id, ck);
        },
      });
    }),
  }, ctx.signal);

  return {
    hideEmpty,
    clearIfActive(): boolean {
      if (!filterActive.peek()) return false;
      setFilter('');
      return true;
    },
    filterRows(vm): readonly StreamRow[] {
      const q = queryFor(vm.rootId, true);
      if (!q) { hideEmpty(); return vm.rows; }
      wrap.dataset['filterActive'] = 'true';
      wrap.dataset['filterQuery'] = q;
      const rootMsg = vm.messagesById.get(vm.rootId) ?? null;
      if (!rootMsg) { dismissEmpty(); return vm.rows; }
      void readStore.state.value;
      const liveCur = readStore.cursorFor(vm.rootId, bus.readOverride.value, vm.rootChannel);
      const ctxFor = makeCtxFor(vm, readThreadWaiting(feed), liveCur);
      const matchedReplies = filterThreadMessages(vm.replies, q, ctxFor, vm.selfId);
      const rootMatches = filterThreadMessages([rootMsg], q, ctxFor, vm.selfId).length > 0;
      if (!rootMatches && matchedReplies.length === 0) {
        showEmpty(q);
        return [];
      }
      dismissEmpty();
      const built = buildThreadRows(rootMsg, matchedReplies, undefined, opts.expandedAudits?.value);
      const raw = matchedReplies.length === 0 ? built.slice(0, 1) : built;
      return stab.stabilize(raw, vm.knowledge);
    },
  };
}

export interface SwarmOmniboxConfig {
  readonly enabled?: boolean;
  readonly nodeTags?: readonly string[];
  readonly excludeTags?: readonly string[];
  readonly excludeTagPrefixes?: readonly string[];
}

const AGENT_GO_FILTERS: readonly (readonly [string, string, string])[] = [
  ['all', 'All agents', 'Show the full agent roster'],
  ['attention', 'Needs attention', 'Agents waiting on input or stalled'],
  ['working', 'Working', 'Agents running an active turn'],
  ['idle', 'Idle', 'Online agents ready for work'],
  ['offline', 'Offline', 'Stopped or disconnected agents'],
];

/**
 * Creates the opt-in `swarm.omnibox.go` provider (`>`) exposing visible Chat channels
 * (`main`, user, and plugin channels) plus Agents status filters and live agents.
 */
export function createSwarmGoProvider(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly document?: Document | null;
    readonly view?: ReadonlySignal<string>;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
  },
): OmniboxProvider {
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'swarm.omnibox.go', triggers: ['>'], query: () => [] };
  }
  const bus = opts.document ? acquireSwarmBus(opts.document, opts.signal) : null;
  const chSig = queryNodes(state, undefined, opts.signal, CHANNEL_QUERY_TAGS);
  const actorSig = queryNodes(state, undefined, opts.signal, ['actor', 'agent']);
  const rec = (v: unknown): Record<string, unknown> | null =>
    typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  const str = (r: Record<string, unknown> | null, k: string): string =>
    typeof r?.[k] === 'string' ? (r[k] as string).trim() : '';
  const clip = (s: string, max: number): string => {
    const one = s.replace(/\s+/g, ' ').trim();
    return one.length <= max ? one : `${one.slice(0, max - 1)}\u2026`;
  };
  return {
    id: 'swarm.omnibox.go',
    triggers: ['>'],
    query: ({ query, signal }) => {
      if (signal.aborted || opts.signal.aborted) return [];
      const activeView = (opts.view?.peek() ?? bus?.route.peek().view ?? '').trim().toLowerCase();
      const inChat = activeView === 'chat';
      const inAgents = activeView === 'agents';
      const normQ = query.trim().toLowerCase();
      const hasQuery = normQ.length > 0;
      const chNodes = bus ? mergeChannelNodes(chSig.peek().items, bus.channelOverlay.peek()) : chSig.peek().items;
      const visible = buildVisibleChannels(projectPluginChannels(chNodes), projectUserChannels(chNodes));
      const activeCh = inChat && bus ? (bus.activeChannel.peek() || MAIN_CHANNEL) : '';
      const out: OmniboxItem[] = visible.map((ch, idx) => ({
        id: `swarm.go:channel:${ch.id}`,
        label: `> ${ch.label}`,
        description: clip(ch.description || (ch.source === 'plugin' ? 'Plugin channel' : 'Channel'), 72),
        category: 'Channels',
        icon: 'inbox',
        badge: activeCh === ch.id ? 'Current' : 'channel',
        insertText: `>${ch.id} `,
        keywords: [ch.id, ch.label, ...(ch.plugin ? [ch.plugin] : []), 'channel'],
        scoreBoost: (inChat ? 560 : 260) + (normQ && normQ === ch.id ? 240 : 0) - Math.min(40, idx),
        onSelect: () => { opts.navigate?.({ view: 'chat', channel: ch.id === MAIN_CHANNEL ? '' : ch.id, thread: '' }); },
      }));
      if (inAgents || hasQuery) {
        AGENT_GO_FILTERS.forEach(([status, label, description], idx) => {
          out.push({
            id: `swarm.go:agents:${status}`,
            label,
            description,
            category: 'Agent filters',
            icon: 'filter',
            badge: 'Filter',
            keywords: [status, label, 'agent', 'agents', 'filter'],
            scoreBoost: (inAgents ? 560 : 120) - idx,
            onSelect: () => { opts.navigate?.({ view: 'agents', status, q: '', agent: '', human: '', focus: '' }); },
          });
        });
        const seen = new Set<string>();
        for (const node of actorSig.peek().items) {
          if (seen.size >= 60) break;
          const tags = Array.isArray(node.tags) ? node.tags : [];
          if (node.deleted || !tags.includes('agent') || tags.includes('human') || node.id.startsWith('human:')) continue;
          const body = rec(node.body);
          const name = stripAgentPrincipal(node.id || str(body, 'name'));
          if (!name || seen.has(name)) continue;
          seen.add(name);
          const role = str(body, 'role') || str(rec(body?.['spec']), 'role') || tags.find((t) => t.startsWith('role:'))?.slice(5) || '';
          const status = str(body, 'status') || str(rec(body?.['meta']), 'status') || (tags.includes('stopped') ? 'offline' : 'online');
          const live = status === 'online' || status === 'working';
          out.push({
            id: `swarm.go:agent:${name}`,
            label: `@${name}`,
            description: [role, status].filter(Boolean).join(' \u00b7 ') || 'Agent',
            category: 'Agents',
            icon: 'bot',
            badge: status,
            keywords: [name, role, status, 'agent'],
            scoreBoost: (inAgents ? 480 : 110) + (live ? 15 : 0),
            onSelect: () => { opts.navigate?.({ view: 'agents', agent: name, human: '', focus: '' }); },
          });
        }
      }
      return out;
    },
  };
}


const hasShortcut = (s: ChatFilterShortcuts): boolean => s.unread || s.mentions || s.working || s.waiting;
const stripNodeRef = (raw: string): string => raw.trim().replace(/^node:/i, '');

/** Collects root message IDs with active in-flight work (live turns, streaming, or active linked tasks/goals). */
export function collectWorkingRootIds(opts: {
  readonly messages: readonly GraphMessage[];
  readonly messagesById: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId'>>;
  readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
  readonly activeThreadIds?: ReadonlySet<string>;
  readonly workNodes?: readonly NodeRecord[];
  readonly edges?: readonly EdgeRecord[];
  readonly derivedByThread?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
}): ReadonlySet<string> {
  const out = new Set<string>();
  const isCovered = (rootId: string, wid: string): boolean =>
    Boolean(opts.derivedByThread?.get(rootId)?.some((it) => it.id === wid));
  const addRef = (raw: unknown, workId?: string): void => {
    if (typeof raw !== 'string') return;
    const id = stripNodeRef(raw);
    const m = id ? opts.messagesById.get(id) : undefined;
    if (!m) return;
    const rootId = m.rootId || m.id;
    if (workId && isCovered(rootId, workId)) return;
    out.add(rootId);
  };
  if (opts.activeThreadIds) for (const id of opts.activeThreadIds) addRef(id);
  if (opts.derivedByThread) {
    for (const [tid, items] of opts.derivedByThread) {
      if (hasActiveDerivedWork(items)) addRef(tid);
    }
  }
  const activeWork = new Set<string>();
  for (const n of opts.workNodes ?? []) {
    if (!isActiveWorkNode(n)) continue;
    const wid = stripNodeRef(n.id);
    activeWork.add(wid);
    const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body)
      ? (n.body as Record<string, unknown>)
      : null;
    if (!b) continue;
    for (const k of WORK_LINK_KEYS) addRef(b[k], wid);
    for (const ak of ['origin_message_ids', 'origins'] as const) {
      const arr = b[ak];
      if (Array.isArray(arr)) for (const v of arr) addRef(v, wid);
    }
  }
  if (activeWork.size > 0 && opts.edges) {
    for (const e of opts.edges) {
      if (!WORK_LINK_EDGE_KINDS.has(e.kind)) continue;
      const src = stripNodeRef(e.src), dst = stripNodeRef(e.dst);
      if (activeWork.has(src)) addRef(dst, src);
      if (activeWork.has(dst)) addRef(src, dst);
    }
  }
  const hasWorkAbout = (m: GraphMessage, rootId: string): boolean =>
    m.status === 'streaming' || (activeWork.size > 0 && m.about.some((a) => {
      const wid = stripNodeRef(a);
      return activeWork.has(wid) && !isCovered(rootId, wid);
    }));
  for (const m of opts.messages) {
    if (out.has(m.id)) continue;
    if (hasWorkAbout(m, m.id) || opts.repliesByRoot?.get(m.id)?.some((r) => hasWorkAbout(r, m.id))) out.add(m.id);
  }
  return out;
}

/** Composes Chat shortcut toggles (OR) AND `waiting:*` + text query over channel root messages. */
export function filterChatMessages(
  messages: readonly GraphMessage[],
  q: string,
  shortcuts: ChatFilterShortcuts,
  opts: {
    readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
    readonly unreadIds?: ReadonlySet<string>;
    readonly mentionIds?: ReadonlySet<string>;
    readonly workingIds?: ReadonlySet<string>;
    readonly waitingByThread?: ReadonlyMap<string, readonly RolledWait[]>;
    readonly selfId?: string;
  } = {},
): readonly GraphMessage[] {
  let base = hasShortcut(shortcuts)
    ? messages.filter((m) =>
        (shortcuts.unread && Boolean(opts.unreadIds?.has(m.id)))
        || (shortcuts.mentions && Boolean(opts.mentionIds?.has(m.id)))
        || (shortcuts.working && Boolean(opts.workingIds?.has(m.id)))
        || (shortcuts.waiting && hasViewerWait(opts.waitingByThread?.get(m.id))))
    : messages;
  const { tags, rest: afterTags } = splitSearchTagTokens(q);
  if (tags.length > 0) {
    base = base.filter((m) => {
      const waits = opts.waitingByThread?.get(m.id);
      const replies = opts.repliesByRoot?.get(m.id);
      return matchesMessageSearchTags(m, tags, {
        unread: Boolean(opts.unreadIds?.has(m.id)),
        working: Boolean(opts.workingIds?.has(m.id)),
        ...(waits ? { waits } : {}),
        ...(opts.selfId ? { selfId: opts.selfId } : {}),
        ...(replies ? { replies } : {}),
      });
    });
  }
  const { tokens: waitTokens, rest } = splitWaitingQuery(afterTags);
  if (waitTokens.length > 0) {
    base = base.filter((m) => {
      const ws = opts.waitingByThread?.get(m.id);
      return waitTokens.every((t) => matchesWaitingToken(ws, t, opts.selfId));
    });
  }
  return filterOmniMessages(
    base,
    rest,
    opts.repliesByRoot,
    opts.workingIds ? { isWorking: (m) => opts.workingIds!.has(m.id) } : undefined,
  );
}

export interface WaitingFilterChipHandle {
  readonly strip: HTMLDivElement;
  readonly chip: ImpChip;
  sync(state: { readonly active: boolean; readonly count: number }): void;
}

/** Creates the compact single-row `Waiting on me` `<imp-chip>` strip synced to `?filter=waiting`. */
export function createWaitingFilterChip(
  doc: Document,
  opts: { readonly signal: AbortSignal; readonly onToggle: (next: boolean) => void },
): WaitingFilterChipHandle {
  defineChip();
  defineBadge();
  defineIcon();
  const strip = doc.createElement('div');
  strip.className = 'swarm-feed-strip';
  strip.dataset['part'] = 'feed-strip';
  const chip = doc.createElement('imp-chip') as ImpChip;
  chip.className = 'swarm-waiting-chip';
  chip.size = 'sm';
  chip.tone = 'neutral';
  chip.value = 'waiting';
  chip.dataset['quiet'] = '';
  chip.dataset['part'] = 'waiting-chip';
  chip.dataset['action'] = 'toggle-waiting';
  const icon = doc.createElement('imp-icon') as ImpIcon;
  icon.size = 'sm';
  icon.name = 'hourglass';
  icon.setAttribute('aria-hidden', 'true');
  const label = doc.createElement('span');
  label.dataset['part'] = 'waiting-label';
  label.textContent = 'Waiting on me';
  const countEl = doc.createElement('imp-badge') as ImpBadge;
  countEl.dataset['part'] = 'waiting-count';
  countEl.variant = 'solid';
  countEl.tone = 'warn';
  countEl.size = 'sm';
  countEl.setAttribute('aria-hidden', 'true');
  countEl.hidden = true;
  chip.append(icon, label, countEl);
  strip.appendChild(chip);

  let syncing = false;
  let lastLabel = '';
  const sync = ({ active, count }: { readonly active: boolean; readonly count: number }): void => {
    const n = Number.isFinite(count) && count > 0 ? Math.trunc(count) : 0;
    const has = n > 0;
    const tone = has ? 'warn' : 'neutral';
    const iconName = active ? 'check' : 'hourglass';
    const countText = has ? String(n) : '';
    const countAttr = String(n);
    const ariaLabel = has ? `Waiting on me (${n})` : 'Waiting on me';
    syncing = true;
    try {
      if (chip.selected !== active) chip.selected = active;
      if (chip.tone !== tone) chip.tone = tone;
      if (has) {
        if (chip.dataset['hasWaiting'] !== 'true') chip.dataset['hasWaiting'] = 'true';
      } else if ('hasWaiting' in chip.dataset) {
        delete chip.dataset['hasWaiting'];
      }
      if (chip.dataset['count'] !== countAttr) chip.dataset['count'] = countAttr;
      if (icon.name !== iconName) icon.name = iconName;
      if (countEl.textContent !== countText) countEl.textContent = countText;
      if (countEl.hidden !== !has) countEl.hidden = !has;
      if (lastLabel !== ariaLabel) {
        lastLabel = ariaLabel;
        chip.setAttribute('aria-label', ariaLabel);
      }
    } finally {
      syncing = false;
    }
  };
  sync({ active: false, count: 0 });

  chip.addEventListener('imp-change', (ev) => {
    if (syncing || ev.target !== chip) return;
    const d = (ev as CustomEvent<{ readonly selected?: boolean }>).detail;
    opts.onToggle(typeof d?.selected === 'boolean' ? d.selected : chip.selected);
  }, { signal: opts.signal });

  return { strip, chip, sync };
}


registerChatFilterEngine({
  isActiveWorkNode,
  collectWorkingRootIds,
  filterChatMessages,
  buildFeedSearchItems,
  projectWaitingByThread: (bus, messagesById, workNodes, edges, derivedByThread, selfId, replySummaries) => projectWaiting({
    messagesById,
    ...(replySummaries ? { replySummaries } : {}),
    workNodes,
    ...(edges ? { edges } : {}),
    ...(derivedByThread ? { derivedByThread } : {}),
    storeState: acquireWaitingStore(bus).state.value,
    selfId,
  }).byThread,
});
