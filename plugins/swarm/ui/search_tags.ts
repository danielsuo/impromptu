// Page-scoped `#` tag projection, filtering, and PageSearchSource wiring for swarm.feed, swarm.thread, and swarm.agents.
// Consumes typed RolledWait/WaitTargetView only (zero raw waiting:* tag parsing, zero cross-plugin imports).

import type { ImpButton } from '@imp/components/button.js';
import type { ImpFeed } from '@imp/components/feed.js';
import type { ImpList } from '@imp/components/list.js';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  isSearchTagBody,
  matchesSearchTags,
  registerPageSearch,
  sanitizeNodeSearchTag,
  VIEW_TAG_PREFIX,
  isValidSourceView,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import type { ImpStateCard } from '@imp/components/state_card.js';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { type AnyUiState, type SwarmSharedBus, acquireSwarmBus, queryNodes } from './bus.js';
import { mergeChannelNodes } from './channel_crud.js';
import {
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  getSharedOfflineCache,
  isSwarmAuthBlocked,
  syncClearFilterAction,
} from './channel_mute.js';
import {
  CHANNEL_QUERY_TAGS,
  MAIN_CHANNEL,
  buildVisibleChannels,
  projectPluginChannels,
  projectUserChannels,
} from './channels.js';
import {
  type AgentActiveThread,
  type AgentStatusFilter,
  type ClassifiedAgent,
  type GraphMessage,
  type KnowledgeDoc,
  type StreamRow,
  buildThreadRows,
  filterAgents,
  filterOmniMessages,
  stripAgentPrincipal,
} from './graph.js';
import { DEFAULT_HISTORY_PAGE_SIZE, type HistoryPager } from './history.js';
import {
  type FeedPrefetchSnapshot,
  type SwarmNetworkConnectionLike,
  type SwarmPrefetchGateInput,
  type SwarmPrefetchPool,
  type SwarmPrefetchTask,
  type SwarmPrefetcher,
  type SwarmPrefetcherOptions,
  bindIntentPrefetch,
  canSwarmPrefetch,
  createSwarmPrefetcher,
  createThreadPrefetchTaskFactory,
  getSwarmPrefetchPool,
  threadPrefetchRev,
} from './embed_pool.js';
import {
  MENTION_BADGE_ICON,
  SWARM_PREFETCH_DWELL_MS,
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_IDLE_TOP_N,
  SWARM_PREFETCH_MAX_CONCURRENCY,
  SWARM_PREFETCH_NAV_YIELD_MS,
  type SwarmPrefetchDwellSource,
  UNREAD_BADGE_ICON,
  clearHydratedThreads,
  isDirectSelfMention,
  pickTopUnreadThreads,
  resolveThreadPrefetchTarget,
  retainWarmThreadLru,
  warmThreadLruSize,
} from './mentions.js';
import { createStreamRowStabilizer } from './message_body.js';
import {
  TAG_SWARM_WAKE,
  type ThreadReadCursor,
  type ThreadReadStore,
  isThreadReplyUnread,
} from './message_status.js';
import {
  type AgentTaskWork,
  formatAgentType,
  formatAgentWorkLine,
  resolveAgentTaskWork,
} from './role_pool.js';
import {
  type RolledWait,
  matchesWaitingToken,
  readThreadWaiting,
  splitWaitingQuery,
} from './waiting.js';

export const THREAD_FILTER_STORAGE_KEY = 'swarm.thread.filters.v1' as const;
const MAX_THREAD_FILTERS = 32;
const MAX_SEARCH_ITEMS = 500;
const BAD_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export const HAS_UNREAD_TAG_RE = /(?:^|\s)#unread(?:\s|$)/i;
export const HAS_WORKING_TAG_RE = /(?:^|\s)#working(?:\s|$)/i;
export const HAS_WAITING_TAG_RE = /(?:^|\s)#waiting(?::\S*)?(?:\s|$)/i;

const MSG_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['message', 'post', 'event', 'waiting', TAG_SWARM_WAKE]),
  prefixes: ['waiting:', 'channel:', VIEW_TAG_PREFIX, 'swarm:', `${TAG_SWARM_WAKE}:`],
};

const AGENT_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['actor', 'agent', 'human', 'waiting', TAG_SWARM_WAKE]),
  prefixes: ['waiting:', 'swarm:', `${TAG_SWARM_WAKE}:`, 'ephemeral_for:'],
};

export const CHAT_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'unread', description: 'Unread messages or replies', icon: UNREAD_BADGE_ICON, alwaysShow: true },
  { tag: 'working', description: 'Active agent turn or linked work', icon: 'bot', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'hourglass', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'hourglass' },
  { tag: 'mention', description: 'Mentions you', icon: MENTION_BADGE_ICON, alwaysShow: true },
  { tag: 'attachment', description: 'Has attachment', icon: 'paperclip', alwaysShow: true },
]);

export const THREAD_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'unread', description: 'Unread replies in this thread', icon: UNREAD_BADGE_ICON, alwaysShow: true },
  { tag: 'working', description: 'Active agent turn', icon: 'bot', alwaysShow: true },
  { tag: 'waiting:me', description: 'Waiting on you', icon: 'hourglass', alwaysShow: true },
  { tag: 'waiting', description: 'Has active wait', icon: 'hourglass' },
  { tag: 'mention', description: 'Mentions you', icon: MENTION_BADGE_ICON, alwaysShow: true },
  { tag: 'attachment', description: 'Has attachment', icon: 'paperclip', alwaysShow: true },
  { tag: 'root', description: 'Thread root message', icon: 'message-circle' },
]);

export const AGENT_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'attention', description: 'Needs attention', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'working', description: 'Working', icon: 'bot', alwaysShow: true },
  { tag: 'idle', description: 'Idle', icon: 'check-circle', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked agents', icon: 'alert-triangle' },
  { tag: 'offline', description: 'Offline', icon: 'wifi-off', alwaysShow: true },
  { tag: 'error', description: 'Error state', icon: 'x-circle' },
  { tag: 'throttled', description: 'Rate-limited or throttled', icon: 'gauge' },
  { tag: 'stale', description: 'Stale heartbeat', icon: 'alert-circle' },
  { tag: 'paused', description: 'Paused role pool', icon: 'square' },
  { tag: 'pool', description: 'Role pool', icon: 'bot' },
  { tag: 'ephemeral', description: 'Ephemeral instance', icon: 'bot' },
  { tag: 'fork', description: 'Prefix fork', icon: 'bot' },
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
      return buildFeedSearchItems(st.messages, { ...st, category: cat, getFeed });
    },
  }, opts.signal);
}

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

function collectRealAgentTags(a: ClassifiedAgent): string[] {
  const out = new Set<string>();
  for (const raw of a.tags) {
    const t = sanitizeNodeSearchTag(raw, AGENT_TAG_EXCLUDE);
    if (t) out.add(t);
  }
  return [...out];
}

/** Collects canonical lowercase `#` tags (state, role, pool, model, and sanitized node tags) for an agent row. */
export function collectAgentSearchTags(a: ClassifiedAgent): readonly string[] {
  const out = new Set<string>();
  const add = (raw: string): void => {
    const t = sanitizeNodeSearchTag(raw, AGENT_TAG_EXCLUDE);
    if (t) out.add(t);
  };
  out.add(a.state);
  out.add(`status:${a.state}`);
  if (a.attention) { out.add('attention'); out.add('status:attention'); }
  if (a.isPool && (a.state === 'blocked' || a.state === 'offline')) { out.add('paused'); out.add('status:paused'); }
  if (a.role) add(`role:${a.role}`);
  if (a.isPool) {
    out.add('pool');
    if (a.role) add(`pool:${a.role}`);
    if (a.poolLifecycle) add(a.poolLifecycle);
  }
  if (a.poolRole) add(`pool:${a.poolRole}`);
  if (a.isEphemeral) out.add('ephemeral');
  if (a.forkOf) out.add('fork');
  if (a.model) add(`model:${a.model}`);
  for (const t of collectRealAgentTags(a)) out.add(t);
  return [...out];
}

/** Filters agents with canonical `#<tag>` (`AND`) support over derived + sanitized tags, delegating remaining tokens to `filterAgents`. */
export function filterAgentsWithTags(
  agents: readonly ClassifiedAgent[],
  statusFilter: AgentStatusFilter = 'all',
  rawQuery = '',
  extraText?: (agent: ClassifiedAgent) => string,
): readonly ClassifiedAgent[] {
  if (!rawQuery.includes('#')) return filterAgents(agents, statusFilter, rawQuery, extraText);
  const { tags, rest } = splitSearchTagTokens(rawQuery);
  const base = tags.length > 0
    ? agents.filter((a) => matchesSearchTags(collectAgentSearchTags(a), tags))
    : agents;
  return filterAgents(base, statusFilter, rest, extraText);
}

export interface AgentSearchView {
  readonly q: string;
  readonly filtered: readonly ClassifiedAgent[];
  readonly taskIndex: Parameters<typeof resolveAgentTaskWork>[1];
  readonly activeThreads: ReadonlyMap<string, AgentActiveThread>;
  readonly detail: unknown;
}

/** Builds page-search items for the `swarm.agents` roster without duplicating state labels in descriptions. */
export function buildAgentSearchItems(
  rows: readonly ClassifiedAgent[],
  opts: {
    readonly category?: string;
    readonly getTaskWork?: (row: ClassifiedAgent) => AgentTaskWork | null;
    readonly activeThreads?: ReadonlyMap<string, AgentActiveThread>;
    readonly list?: ImpList<unknown> | null;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const category = opts.category?.trim() || 'Agents';
  const list = opts.list ?? null;
  for (let i = 0; i < rows.length && out.length < MAX_SEARCH_ITEMS; i++) {
    const row = rows[i]!;
    const badge = formatAgentType(row)?.label || row.state;
    const work = formatAgentWorkLine(row, opts.getTaskWork?.(row) ?? null, opts.activeThreads?.get(row.nodeId) ?? null);
    const desc = clip([row.model || row.poolCommand || '', work.text].filter(Boolean).join(' \u00b7 '), 200);
    const realTags = collectRealAgentTags(row);
    const tags = collectAgentSearchTags(row);
    const kws = uniq([
      row.nodeId, row.id, `@${row.id}`, row.role, row.model, row.host, row.state, row.stateLabel,
      work.text, row.poolCommand ?? '', row.poolTraceId ?? '', row.forkOf ?? '', ...realTags,
    ]);
    out.push({
      id: `list:0:${row.nodeId}`,
      label: clip(`@${row.id}`, 120),
      ...(desc ? { description: desc } : {}),
      category,
      ...(badge ? { badge: clip(badge, 24) } : {}),
      icon: 'bot',
      keywords: kws,
      tags,
      ...(list ? {
        resolveTarget: async () => {
          list.scrollToKey?.(row.nodeId, 'center');
          const find = (): HTMLElement | null => list.querySelector<HTMLElement>(`:scope > [data-key="${cssEsc(row.nodeId)}"]`);
          const hit = find();
          if (hit) return hit;
          await tick();
          return find();
        },
      } : {}),
    });
  }
  return out;
}

/** Registers the `swarm.agents` `PageSearchSource` on `wrap`. */
export function registerAgentsPageSearch(opts: {
  readonly wrap: HTMLElement;
  readonly list: ImpList<unknown>;
  readonly signal: AbortSignal;
  readonly viewModel: ReadonlySignal<AgentSearchView>;
  readonly applyFilter: (q: string) => void;
  readonly clearFilter: () => void;
}): () => void {
  let seq = 0;
  const version = computed(() => { void opts.viewModel.value; return ++seq; });
  const filterActive = computed(() => opts.viewModel.value.q.trim().length > 0);
  return registerPageSearch(opts.wrap, {
    id: 'swarm.agents',
    label: 'Search Agents',
    placeholder: 'Search agents or #tag\u2026',
    version,
    filterActive,
    getTags: () => AGENT_SEARCH_TAGS,
    getFilter: () => opts.viewModel.peek().q,
    applyFilter: opts.applyFilter,
    clearFilter: opts.clearFilter,
    getItems: () => {
      const vm = opts.viewModel.peek();
      if (vm.detail) return [];
      return buildAgentSearchItems(vm.filtered, {
        category: opts.list.getAttribute('aria-label')?.trim() || 'Agents',
        getTaskWork: (r) => resolveAgentTaskWork(r, vm.taskIndex),
        activeThreads: vm.activeThreads,
        list: opts.list,
      });
    },
  }, opts.signal);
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

export {
  SWARM_PREFETCH_DWELL_MS,
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_IDLE_TOP_N,
  SWARM_PREFETCH_MAX_CONCURRENCY,
  SWARM_PREFETCH_NAV_YIELD_MS,
  type SwarmNetworkConnectionLike,
  type SwarmPrefetchDwellSource,
  type SwarmPrefetchGateInput,
  type SwarmPrefetchPool,
  type SwarmPrefetchTask,
  type SwarmPrefetcher,
  type SwarmPrefetcherOptions,
  bindIntentPrefetch,
  canSwarmPrefetch,
  createSwarmPrefetcher,
  getSwarmPrefetchPool,
  pickTopUnreadThreads,
  resolveThreadPrefetchTarget,
  warmThreadLruSize,
};

const INACTIVE_PANE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';

/** Wires `80 ms` hover/focus/`j,k` dwell, `0 ms` `pointerdown`, and P2 idle top-5 unread thread prefetch on `swarm.feed`. */
export function attachFeedThreadPrefetch(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly bus: object;
  readonly history: Pick<HistoryPager, 'api' | 'state'> & { readonly hasCache?: boolean };
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly activeChannelSig: ReadonlySignal<string>;
  readonly unreadCounts: ReadonlySignal<ReadonlyMap<string, number>>;
  readonly getStoreId: () => string;
  readonly getViewer: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly getSnapshot: () => FeedPrefetchSnapshot;
  readonly canFetch?: () => boolean;
  readonly pageSize?: number;
  readonly now?: () => number;
  readonly idleFallbackMs?: number;
  readonly navYieldMs?: number;
  readonly getConnection?: () => SwarmNetworkConnectionLike | null | undefined;
}): SwarmPrefetcher {
  const { doc, wrap, feed, ctx, bus, history, inChatSig, activeThreadSig, activeChannelSig, unreadCounts } = opts;
  const sig = ctx.signal;
  const limit = Math.max(1, Math.min(100, Math.trunc(opts.pageSize ?? DEFAULT_HISTORY_PAGE_SIZE)));
  const now = opts.now ?? (() => Date.now());
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.getCache ? opts.getCache() : (history.hasCache === false ? null : getSharedOfflineCache());
  retainWarmThreadLru(bus, sig);

  const isInactive = (): boolean =>
    !inChatSig.peek() || Boolean(wrap.hidden || wrap.closest?.(INACTIVE_PANE_SEL));
  const makeTask = createThreadPrefetchTaskFactory({
    bus,
    api: history.api,
    limit,
    defaultChannel: MAIN_CHANNEL,
    signal: sig,
    now,
    getCache: cacheOf,
    getSync: () => ctx.state.sync?.peek(),
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getActiveThread: () => activeThreadSig.peek().trim(),
    getSnapshot: opts.getSnapshot,
    ...(opts.canFetch ? { canFetch: opts.canFetch } : {}),
  });

  let lastIdleSig = '';
  const pf = createSwarmPrefetcher({
    doc,
    sync: ctx.state.sync,
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getCache: cacheOf,
    isPaused: isInactive,
    isBusy: () => history.state.peek().loading,
    pool: getSwarmPrefetchPool(bus),
    now,
    ...(opts.idleFallbackMs !== undefined ? { idleFallbackMs: opts.idleFallbackMs } : {}),
    ...(opts.navYieldMs !== undefined ? { navYieldMs: opts.navYieldMs } : {}),
    ...(opts.getConnection ? { getConnection: opts.getConnection } : {}),
    signal: sig,
    ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}),
    onWipe: () => { lastIdleSig = ''; clearHydratedThreads(bus); },
  });

  bindIntentPrefetch({
    host: feed,
    prefetcher: pf,
    resolve: (t, kind) => resolveThreadPrefetchTarget(t, kind, untrack(opts.getSnapshot).graph.messagesById),
    makeTask,
    signal: sig,
  });
  feed.addEventListener('imp-select', (ev) => {
    const raw = (ev as CustomEvent<{ readonly keys?: readonly string[] }>).detail?.keys?.[0]?.trim() ?? '';
    const msgs = untrack(opts.getSnapshot).graph.messagesById;
    const m = raw ? msgs.get(raw) : undefined;
    const rootId = m ? (m.rootId || m.id) : '';
    const root = rootId ? (msgs.get(rootId) ?? m) : undefined;
    const task = root && root.replyCount > 0 ? makeTask(rootId) : null;
    if (task) pf.dwell(task, 'focus');
    else pf.cancelDwell('focus');
  }, { signal: sig });
  const defer = (): void => pf.deferIdle();
  feed.addEventListener('scroll', defer, { capture: true, passive: true, signal: sig });
  feed.addEventListener('wheel', defer, { passive: true, signal: sig });
  feed.addEventListener('keydown', defer, { passive: true, signal: sig });

  const scheduleTop = (force = false): void => {
    if (sig.aborted || !pf.canPrefetch()) { lastIdleSig = ''; return; }
    const snap = untrack(opts.getSnapshot);
    const ch = activeChannelSig.peek();
    const open = activeThreadSig.peek().trim();
    const top = pickTopUnreadThreads(snap.channelMessages, unreadCounts.peek(), open, SWARM_PREFETCH_IDLE_TOP_N);
    const tasks: SwarmPrefetchTask[] = [];
    const parts: string[] = [];
    for (const id of top) {
      const t = makeTask(id);
      if (t) { tasks.push(t); parts.push(`${id}@${threadPrefetchRev(snap, id)}`); }
    }
    const nextSig = `${ch}\0${parts.join(',')}`;
    if (!force && nextSig === lastIdleSig) return;
    lastIdleSig = nextSig;
    pf.scheduleIdle(tasks);
  };

  const syncGateSig = computed<'live' | 'auth' | 'off'>(() => {
    const s = ctx.state.sync?.value;
    return isSwarmAuthBlocked(s) ? 'auth' : ((s?.phase ?? 'live') === 'live' ? 'live' : 'off');
  });
  let prevInChat: boolean | null = null;
  let prevCh: string | null = null;
  let prevThread: string | null = null;
  effect(() => {
    const inChat = inChatSig.value;
    const ch = activeChannelSig.value;
    const th = activeThreadSig.value.trim();
    const counts = unreadCounts.value;
    const snap = opts.getSnapshot();
    const gate = syncGateSig.value;
    void counts;
    void snap.completeness;
    void snap.queryHasMore;
    void snap.queryNextCursor;
    const navChanged = prevInChat !== null && (prevInChat !== inChat || prevCh !== ch || prevThread !== th);
    const keepKey = prevInChat !== null && inChat && prevCh === ch && th && th !== prevThread ? th : undefined;
    prevInChat = inChat;
    prevCh = ch;
    prevThread = th;
    untrack(() => {
      if (!inChat || gate !== 'live') {
        lastIdleSig = '';
        pf.cancelAll(gate === 'auth');
        return;
      }
      if (navChanged) pf.yieldToNavigation(keepKey ? { keepKey } : undefined);
      scheduleTop(navChanged);
    });
  }, { signal: sig, ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}) });

  doc.addEventListener?.('visibilitychange', () => {
    if (!doc.hidden && doc.visibilityState !== 'hidden') scheduleTop(true);
  }, { signal: sig });

  return pf;
}
