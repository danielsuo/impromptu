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
  createOmniboxVersionedCache,
  isSearchTagBody,
  parseOptionalSourceView,
  registerPageSearch,
  sanitizeNodeSearchTag,
  VIEW_TAG_PREFIX,
  isValidSourceView,
  searchPlainText,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers.js';
import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox.js';
import type { ImpStateCard } from '@imp/components/state_card.js';
import { type CommandContext, mintClientOpId } from '@imp/core/dispatch.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import {
  type CommitOp,
  type JsonObject,
  type JsonValue,
  type OutboxEntry,
  type TransportCommitResult,
  putEdge,
} from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import {
  type AnyUiState,
  type SwarmSharedBus,
  acquireSwarmBus,
  branchReturns,
  lazyQueryNodes,
  hasNonActorTag,
  queryActors,
  queryNodes,
  retainAckedSend,
} from './bus.js';
import { syncClearFilterAction } from './channel_mute.js';
import {
  CHANNEL_QUERY_TAGS,
  type ChatChannelItem,
  MAIN_CHANNEL,
  PLUGIN_CHANNEL_PREFIX,
  PLUGIN_CHANNEL_TAG,
  type PluginChannelDescriptor,
  USER_CHANNEL_TAG,
  type UserChannelDescriptor,
  buildRoutedAboutIndex,
  buildVisibleChannels,
  mergeChannelNodes,
  parsePluginChannelNode,
  parseUserChannelNode,
  projectPluginChannels,
  projectUserChannels,
  resolveNodeChannel,
  resolveSendChannel,
} from './channels.js';
import {
  CHAT_SEARCH_TAGS,
  type ChatFilterShortcuts,
  type RootAttentionCounts,
  registerChatFilterEngine,
} from './feed_read.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  type StreamRow,
  buildThreadRows,
  filterOmniMessages,
  formatHumanPrincipal,
  normalizePrincipal,
  resolveWorkAssignee,
  stripAgentPrincipal,
} from './graph.js';
import { lookupHydratedNode, recordHydratedThread } from './history.js';
import { parseBranchNode, parseFeedNode } from './history_cache.js';
import { MENTION_BADGE_ICON, UNREAD_BADGE_ICON, isDirectSelfMention } from './mentions.js';
import { createStreamRowStabilizer } from './message_body.js';
import {
  TAG_SWARM_WAKE,
  type ThreadReadCursor,
  type ThreadReadStore,
  isThreadReplyUnread,
} from './message_status.js';
import {
  ACTION_BTW_SEND,
  createChannelHttpRequester,
  isSwarmOutboxState,
  mapChannelFailure,
  resolveMessageOutboxDeps,
} from './outbox.js';
import { type DerivedWorkRef, hasActiveDerivedWork } from './provenance.js';
import { cleanStr, clipText, isRec, stripNodeRef } from './task_blocker.js';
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

export { CHAT_SEARCH_TAGS, type ChatFilterShortcuts, type RootAttentionCounts };

const THREAD_FILTER_STORAGE_KEY = 'swarm.thread.filters.v1' as const;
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
  { tag: 'waiting:me', description: 'Needs you', icon: 'hourglass', alwaysShow: true },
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
function matchesMessageSearchTags(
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
): Promise<HTMLElement | null> {
  if (!feed) return null;
  const find = (k: string): HTMLElement | null => {
    const wrap = feed.querySelector<HTMLElement>(`[data-key="${cssEsc(k)}"]`);
    return wrap?.querySelector<HTMLElement>('article, imp-message') ?? wrap;
  };
  const items: readonly StreamRow[] = Array.isArray(feed.items) ? feed.items : [];
  // A thread's root row is keyed `root:<id>`, not by its bare message id.
  const row = items.find((r) => r.key === msgId) ?? items.find((r) => r.kind === 'message' && r.message.id === msgId);
  const rowKey = row?.key ?? msgId;
  if (!row) {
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
  const body = searchPlainText(msg.body);
  const attNames = msg.attachments.map((a) => a.name).filter(Boolean);
  const primary = body || attNames.join(', ');
  if (!primary) return null;
  const label = clip(primary, 120);
  const rc = !opts.ctx.isRoot && msg.replyCount > 0
    ? `${msg.replyCount} ${msg.replyCount === 1 ? 'reply' : 'replies'}`
    : '';
  const desc = [opts.badge === msg.author ? '' : msg.author, rc, body.length > 120 ? clip(body, 280) : ''].filter(Boolean).join(' \u00b7 ');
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
            const rootAtExpand = viewModel.peek().rootId;
            opts.expandedAudits.value = new Set([...opts.expandedAudits.peek(), ck]);
            const canJump = (): boolean =>
              !ctx.signal.aborted && wrap.isConnected && !wrap.hidden && !feed.hidden && viewModel.peek().rootId === rootAtExpand;
            const win = doc.defaultView;
            if (win && typeof win.requestAnimationFrame === 'function') {
              return new Promise<HTMLElement | null>((resolve) => {
                let done = false;
                let rafId = 0;
                const finish = (res: HTMLElement | null | Promise<HTMLElement | null>): void => {
                  if (done) return;
                  done = true;
                  ctx.signal.removeEventListener('abort', onAbort);
                  void Promise.resolve(res).then(resolve);
                };
                const onAbort = (): void => {
                  if (rafId && typeof win.cancelAnimationFrame === 'function') win.cancelAnimationFrame(rafId);
                  finish(null);
                };
                const attempt = (retriesLeft: number): void => {
                  rafId = win.requestAnimationFrame(() => {
                    rafId = 0;
                    if (done) return;
                    if (!canJump()) { finish(null); return; }
                    if (feed.scrollToItem(key, { align: 'center', focus: false })) {
                      finish(findRow(key, id) ?? Promise.resolve().then(() => (canJump() ? (findRow(key, id) ?? (ck ? findRow(ck, id) : null)) : null)));
                      return;
                    }
                    if (retriesLeft > 0) { attempt(retriesLeft - 1); return; }
                    finish(jumpRow(key, id, ck));
                  });
                };
                ctx.signal.addEventListener('abort', onAbort, { once: true });
                attempt(2);
              });
            }
            return Promise.resolve().then(() => (canJump() ? jumpRow(key, id, ck) : null));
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
  const actorSig = queryActors(state, opts.signal);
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
      const visible = buildVisibleChannels(projectPluginChannels(chNodes, bus?.disabledPlugins.peek()), projectUserChannels(chNodes));
      const activeCh = inChat && bus ? (bus.activeChannel.peek() || MAIN_CHANNEL) : '';
      const out: OmniboxItem[] = visible.map((ch, idx) => ({
        id: `swarm.go:channel:${ch.id}`,
        label: `> ${ch.label}`,
        description: clipOneLine(ch.description || (ch.source === 'plugin' ? 'Plugin channel' : 'Channel'), 72),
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
          const ag = node.deleted ? null : readAgentOmni(node, tags, recOf(node.body), true);
          if (!ag || seen.has(ag.name)) continue;
          seen.add(ag.name);
          out.push({
            id: `swarm.go:agent:${ag.name}`,
            ...ag.fields,
            scoreBoost: (inAgents ? 480 : 110) + (ag.live ? 15 : 0),
            onSelect: () => { opts.navigate?.(ag.target); },
          });
        }
      }
      return out;
    },
  };
}


const hasShortcut = (s: ChatFilterShortcuts): boolean => s.unread || s.mentions || s.working || s.waiting;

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
  label.textContent = 'Needs you';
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
    const ariaLabel = has ? `Needs you (${n})` : 'Needs you';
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

export interface BtwEnv {
  readonly state: AnyUiState;
  readonly bus: SwarmSharedBus | null;
  readonly client?: ImpClient | undefined;
}

export interface BtwHost {
  readonly view?: ReadonlySignal<string>;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
}

export interface BtwChannels {
  readonly registered: readonly PluginChannelDescriptor[];
  readonly userChannels: readonly UserChannelDescriptor[];
  readonly visible: readonly ChatChannelItem[];
}

const reqCache = new WeakMap<BtwEnv, ReturnType<typeof createChannelHttpRequester>>();

function getReq(env: BtwEnv): ReturnType<typeof createChannelHttpRequester> {
  let r = reqCache.get(env);
  if (!r) {
    r = createChannelHttpRequester({
      ...(env.client ? { client: env.client } : {}),
      getStoreId: () => env.state.sync?.peek().storeId,
    });
    reqCache.set(env, r);
  }
  return r;
}

function cacheBtw(
  bus: SwarmSharedBus | null,
  data: Record<string, unknown>,
  meta?: { readonly clientOpId: string; readonly storeId: string; readonly ackSeq: number },
): string {
  const br = parseBranchNode(data['branch']);
  const msg = parseFeedNode(data['message']);
  if (br && bus) {
    recordHydratedThread(bus, br.id, br.id, MAIN_CHANNEL, msg ? [br, msg] : [br]);
    if (msg && meta) {
      retainAckedSend(bus, {
        clientOpId: meta.clientOpId,
        storeId: meta.storeId || 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [
          { PutNode: { id: msg.id, tags: msg.tags, body: msg.body } },
          putEdge(msg.id, `node:${br.id}`, 'replies_to'),
        ],
        baseSnapshot: {},
        status: 'acked',
        ackSeq: meta.ackSeq,
        attempts: 1,
        createdAt: msg.updated_at || Date.now(),
        mergePolicy: 'additive',
      });
    }
  }
  return br?.id ?? '';
}

export async function execBtwOutbox(
  entry: OutboxEntry,
  ctx: { readonly signal: AbortSignal },
  env: BtwEnv,
): Promise<TransportCommitResult> {
  const p = entry.action?.payload;
  if (!p || !cleanStr(p['body'])) {
    return { ok: false, kind: 'validation', message: 'Invalid swarm.btw.send payload.' };
  }
  const res = await getReq(env)(
    'POST',
    '/api/reply',
    { ...p, side_question: true, client_op_id: entry.clientOpId },
    ctx.signal,
  );
  if (!res.ok) return mapChannelFailure(res);
  const ev = isRec(res.data['event']) ? res.data['event'] : null;
  const headSeq = ev && typeof ev['seq'] === 'number' ? ev['seq'] : (res.seq ?? 0);
  cacheBtw(env.bus, res.data, {
    clientOpId: entry.clientOpId,
    storeId: entry.storeId || env.state.sync?.peek().storeId || 'default',
    ackSeq: headSeq,
  });
  return {
    ok: true,
    headSeq,
    clientOpId: entry.clientOpId,
    ...(res.deduped !== undefined ? { deduped: res.deduped } : {}),
  };
}

export async function runBtwCommand(
  args: Readonly<Record<string, unknown>>,
  cmdCtx: Pick<CommandContext, 'clientOpId' | 'signal' | 'prepare'>,
  env: BtwEnv,
  host: BtwHost,
  readCh: () => BtwChannels,
): Promise<unknown> {
  const body = cleanStr(args['body']) || cleanStr(args['text']);
  if (!body) throw new Error('Enter a question after /btw.');
  const sourceView = parseOptionalSourceView(args['sourceView']);
  const { state, bus } = env;
  if (!bus) throw new Error('Swarm message bus unavailable');
  const replyTo = cleanStr(args['replyTo']);
  const taskId = cleanStr(args['taskId']);
  const rawCh = cleanStr(args['channel']);
  const sendView = sourceView ?? (host.view?.peek() ?? bus.route.peek().view ?? 'chat').trim().toLowerCase();
  const actCh = !sendView || sendView === 'chat' ? bus.activeChannel.peek() : MAIN_CHANNEL;
  const channel = rawCh || (!replyTo && !taskId)
    ? resolveSendChannel({
        replyTo: null,
        explicitChannel: rawCh || null,
        activeChannel: actCh,
        ...readCh(),
      })
    : (taskId ? MAIN_CHANNEL : '');
  const now = Date.now();
  const clientOpId = cleanStr(args['clientOpId']) || cmdCtx.clientOpId || mintClientOpId(now);
  const branchId = `branch-${clientOpId.replace(/[^A-Za-z0-9._-]/g, '-').slice(0, 120)}`;
  const to = Array.isArray(args['mentions'])
    ? args['mentions'].filter((m): m is string => typeof m === 'string' && Boolean(m.trim()))
    : [];
  const atts: JsonObject[] = [];
  if (Array.isArray(args['attachments'])) {
    for (const x of args['attachments']) {
      if (!isRec(x)) continue;
      const o: Record<string, string | number> = {
        blobId: cleanStr(x['blobId']),
        name: cleanStr(x['name']),
        mime: cleanStr(x['mime']),
      };
      for (const k of ['size', 'width', 'height'] as const) {
        if (typeof x[k] === 'number') o[k] = x[k];
      }
      atts.push(o);
    }
  }
  const payload: JsonObject = {
    body,
    side_question: true,
    branch_id: branchId,
    ...(replyTo ? { thread_id: replyTo } : {}),
    ...(taskId ? { node_id: taskId } : {}),
    ...(channel ? { channel } : {}),
    ...(sourceView ? { source_view: sourceView } : {}),
    ...(to.length ? { to } : {}),
    ...(atts.length ? { attachments: atts } : {}),
  };
  const open = (bid: string): void => {
    const rr = args['returnTo'];
    const ret: Record<string, string> = {};
    if (isRec(rr) && cleanStr(rr['view'])) {
      for (const [k, v] of Object.entries(rr)) if (typeof v === 'string') ret[k] = v;
    } else {
      ret['view'] = sendView || 'chat';
      if (taskId) ret['task'] = taskId;
      else if (ret['view'] === 'chat') {
        ret['channel'] = actCh === MAIN_CHANNEL ? '' : actCh;
        ret['thread'] = replyTo;
      }
    }
    let rm = branchReturns.get(bus);
    if (!rm) branchReturns.set(bus, (rm = new Map()));
    rm.set(bid, (!ret['view'] || ret['view'] === 'chat') ? { view: 'chat', channel: '', thread: '', ...ret } : ret);
    while (rm.size > 64) rm.delete(rm.keys().next().value!);
    bus.threadOpenIntent.value = 'reply';
    const nc = channel || actCh;
    const dst = { view: 'chat', channel: nc === MAIN_CHANNEL ? '' : nc, thread: bid };
    if (host.navigate) host.navigate(dst);
    else bus.route.value = { ...bus.route.peek(), ...dst };
  };
  if (cmdCtx.prepare) await cmdCtx.prepare();
  const deps = resolveMessageOutboxDeps({
    state,
    bus,
    clientOpId,
    replyTo: replyTo || taskId,
    channel: channel || null,
    attachments: atts as { blobId: string }[],
  });
  const sy = state.sync?.peek() as { phase?: string; authRequired?: boolean; storeId?: string } | undefined;
  if ((sy?.phase ?? 'live') === 'live' && !sy?.authRequired && !deps.dependsOn.length) {
    const res = await getReq(env)('POST', '/api/reply', { ...payload, client_op_id: clientOpId }, cmdCtx.signal);
    if (res.ok) {
      const ev = isRec(res.data['event']) ? res.data['event'] : null;
      const headSeq = ev && typeof ev['seq'] === 'number' ? ev['seq'] : (res.seq ?? 0);
      const bid = cacheBtw(bus, res.data, {
        clientOpId,
        storeId: sy?.storeId || 'default',
        ackSeq: headSeq,
      }) || branchId;
      open(bid);
      return { clientOpId, branchId: bid, status: 'acked' };
    }
    if (res.aborted || cmdCtx.signal?.aborted || res.status !== 0 || !isSwarmOutboxState(state)) {
      throw new Error(res.error);
    }
  }
  if (!isSwarmOutboxState(state)) throw new Error('Offline queue unavailable.');
  const author = formatHumanPrincipal(undefined, host.getViewerUserName?.());
  const pid = taskId || replyTo;
  const pn = pid ? (state.node?.(pid).peek() ?? lookupHydratedNode(bus, pid)) : null;
  const pb = isRec(pn?.body) ? pn.body : null;
  const pl = clipText(
    cleanStr(pb?.['title']) || cleanStr(pb?.['subject']) || cleanStr(pb?.['body']) || cleanStr(pb?.['text']),
    80,
  );
  const brBody: JsonObject = {
    isolated: true,
    side_question: true,
    read_only: true,
    origin_channel: channel || actCh || MAIN_CHANNEL,
    title: clipText(body, 80),
    created_at: now,
    ...(pid
      ? {
          parent_id: pid,
          branch_anchor: pid,
          parent_kind: taskId ? 'task' : 'thread',
          ...(pl ? { parent_label: pl } : {}),
        }
      : {}),
  };
  const mid = `msg-${clientOpId}`;
  const ops: CommitOp[] = [
    { PutNode: { id: branchId, tags: ['branch'], body: brBody } },
    ...(pid ? [putEdge(branchId, `node:${pid}`, 'forked_from')] : []),
    {
      PutNode: {
        id: mid,
        tags: sourceView ? ['message', `view:${sourceView}`] : ['message'],
        body: {
          body,
          author,
          created_at: now,
          client_op_id: clientOpId,
          thread_id: branchId,
          ...(atts.length ? { attachments: atts } : {}),
        },
      },
    },
    putEdge(mid, `node:${branchId}`, 'replies_to'),
  ];
  recordHydratedThread(bus, branchId, branchId, MAIN_CHANNEL, [
    { id: branchId, tags: ['branch'], owner: author, body: brBody, version: 0, updated_at: now },
  ]);
  const entry = await state.enqueue({
    clientOpId,
    door: 'two-way',
    ops,
    mergePolicy: 'additive',
    ...(deps.dependsOn.length ? { dependsOn: deps.dependsOn } : {}),
    ...(deps.blobRefs.length ? { blobRefs: deps.blobRefs } : {}),
    action: { kind: ACTION_BTW_SEND, payload },
    label: `Side question: ${body}`.slice(0, 60),
  });
  if (entry.status === 'failed' || entry.status === 'conflict') {
    throw new Error(entry.error?.message || 'Side question failed');
  }
  open(branchId);
  return {
    value: { clientOpId, branchId, status: entry.status },
    outcome: entry.status === 'acked' ? 'applied' : 'pending',
  };
}

const DEFAULT_STORE_INCLUDE_TAGS = ['channel', 'message', 'task', 'goal', 'agent'] as const;
const DEFAULT_STORE_EXCLUDE_TAGS = [
  'feedback', 'blob', 'blob_ref', 'artifact', 'artifact_version', 'hook', 'tape',
  'heartbeat', 'event', 'telemetry', 'metric', 'snapshot', 'telemetry_snapshot',
  'quota_snapshot', 'metric_snapshot', 'ephemeral', 'auto-audit', 'demo-audit', 'ui_state',
] as const;
const DEFAULT_STORE_EXCLUDE_PREFIXES = ['state:', 'artifact:', 'telemetry:', 'quota:', 'hook:'] as const;
const MAX_STORE_INDEX_ITEMS = 320;
const MAX_PER_KIND = 80;

const recOf = (v: unknown): Record<string, unknown> | null => (isRec(v) ? v : null);
const strOf = (r: Record<string, unknown> | null, key: string): string => cleanStr(r?.[key]);

const clipOneLine = (raw: string, max: number): string => {
  const one = collapse(raw);
  return one.length <= max ? one : `${one.slice(0, max - 1)}\u2026`;
};
const joinDot = (...parts: string[]): string => parts.filter(Boolean).join(' \u00b7 ');
function readAgentOmni(node: NodeRecord, tags: readonly string[], body: Record<string, unknown> | null, withMeta: boolean) {
  if (!tags.includes('agent') || tags.includes('human') || node.id.startsWith('human:') || hasNonActorTag(tags)) return null;
  const name = stripAgentPrincipal(node.id || strOf(body, 'name'));
  if (!name) return null;
  const role = strOf(body, 'role') || strOf(recOf(body?.['spec']), 'role') || tags.find((t) => t.startsWith('role:'))?.slice(5) || '';
  const status = strOf(body, 'status') || (withMeta ? strOf(recOf(body?.['meta']), 'status') : '') || (tags.includes('stopped') ? 'offline' : 'online');
  return {
    name,
    live: status === 'online' || status === 'working',
    target: { view: 'agents', agent: name, human: '', focus: '' } as const,
    fields: { label: `@${name}`, description: joinDot(role, status) || 'Agent', category: 'Agents', icon: 'bot', badge: status, keywords: [name, role, status, 'agent'] },
  };
}

function humanNodeRef(id: string): string {
  return /^(?:task-|goal-|post-|channel:)/.test(id) ? id.replace(/^channel:/, '> ') : '';
}

/**
 * Creates the opt-in `swarm.omnibox.store` provider (`?`), incrementally indexing
 * curated Store node kinds (`channel`, root `message` threads, `task`, `goal`, `agent`) and excluding
 * noisy/internal nodes declared in `[ui.omnibox]`.
 */
export function createSwarmStoreOmnibox(
  state: AnyUiState,
  opts: {
    readonly signal: AbortSignal;
    readonly document?: Document | null;
    readonly omniboxConfig?: SwarmOmniboxConfig;
    readonly navigate?: (next: Readonly<Record<string, unknown>>) => void;
    readonly getViewerUserName?: () => string;
  },
): OmniboxProvider {
  const cfg = opts.omniboxConfig;
  if (cfg?.enabled !== true) {
    return { id: 'swarm.omnibox.store', triggers: ['?'], query: () => [] };
  }
  const includeTags = cfg.nodeTags?.length ? cfg.nodeTags : DEFAULT_STORE_INCLUDE_TAGS;
  const includeSet = new Set(includeTags);
  const excludeTags = new Set(cfg.excludeTags?.length ? cfg.excludeTags : DEFAULT_STORE_EXCLUDE_TAGS);
  const excludePrefixes = cfg.excludeTagPrefixes?.length ? cfg.excludeTagPrefixes : DEFAULT_STORE_EXCLUDE_PREFIXES;
  const bus = opts.document ? acquireSwarmBus(opts.document, opts.signal) : null;
  let storeVer = 0;
  let curDisabled: ReadonlySet<string> | undefined;
  if (bus) {
    effect(() => { curDisabled = bus.disabledPlugins.value; storeVer += 1; }, { signal: opts.signal });
  }
  const loader = createLazyOmniboxLoader<OmniboxItem>(
    state, includeTags, CHANNEL_QUERY_TAGS, MAX_STORE_INDEX_ITEMS, opts.signal, () => { storeVer += 1; },
  );

  const projectNode = (
    node: NodeRecord,
    registered: readonly PluginChannelDescriptor[],
    registeredById: ReadonlyMap<string, PluginChannelDescriptor>,
    userChannels: readonly UserChannelDescriptor[],
    userById: ReadonlyMap<string, UserChannelDescriptor>,
    routedAboutIds: ReadonlyMap<string, string>,
    hasVisibleExtraChannel: boolean,
  ): { readonly kind: string; readonly item: OmniboxItem } | null => {
    if (node.deleted) return null;
    const tags = Array.isArray(node.tags) ? node.tags : [];
    if (!tags.some((t) => includeSet.has(t))) return null;
    for (const t of tags) {
      if (excludeTags.has(t)) return null;
      for (const p of excludePrefixes) if (t.startsWith(p)) return null;
    }
    const body = recOf(node.body);
    const updatedMs = typeof node.updated_at === 'number' ? node.updated_at : 0;
    const id = `swarm.store:${node.id}`;
    const chatNav = (ch: string, extra: Record<string, unknown>): Readonly<Record<string, unknown>> =>
      ch || hasVisibleExtraChannel ? { view: 'chat', channel: ch, ...extra } : { view: 'chat', ...extra };
    const mk = (kind: string, rest: Omit<OmniboxItem, 'id' | 'updatedMs' | 'onSelect'>, target: Readonly<Record<string, unknown>>) => ({
      kind,
      item: { id, ...rest, updatedMs, onSelect: () => { opts.navigate?.(target); } },
    });
    if (tags.includes('agent') && !tags.includes('human') && !node.id.startsWith('human:') && !hasNonActorTag(tags)) {
      const ag = readAgentOmni(node, tags, body, false);
      return ag ? mk('agent', { ...ag.fields, scoreBoost: ag.live ? 40 : 15 }, ag.target) : null;
    }
    const isTask = tags.includes('task');
    if (isTask || tags.includes('goal')) {
      const kind = isTask ? 'task' : 'goal';
      const title = strOf(body, 'title') || strOf(body, 'summary') || humanNodeRef(node.id) || (isTask ? 'Task' : 'Goal');
      const status = strOf(body, 'status') || tags.find((t) => t.startsWith('status:'))?.slice(7).trim() || (isTask ? 'todo' : 'active');
      const rawOwner = resolveWorkAssignee(body, status);
      const owner = rawOwner ? normalizePrincipal(rawOwner, opts.getViewerUserName?.()).id : '';
      const chId = resolveNodeChannel(tags, strOf(body, 'channel') || undefined, registered, userChannels)
        ?? routedAboutIds.get(node.id)
        ?? null;
      const pluginDesc = chId ? registeredById.get(chId) : undefined;
      const userDesc = !pluginDesc && chId ? userById.get(chId) : undefined;
      const navCh = pluginDesc?.visible ? pluginDesc.id : (userDesc?.id ?? '');
      const extra = isTask
        ? { thread: (pluginDesc?.visible ? strOf(body, `${pluginDesc.plugin}_thread_id`) : '') || strOf(body, 'thread_id') || node.id }
        : { q: `about:${node.id}` };
      return mk(kind, {
        label: clipOneLine(title, 68),
        description: joinDot(humanNodeRef(node.id), status, owner ? `@${owner}` : ''),
        category: isTask ? 'Tasks' : 'Goals',
        icon: isTask ? 'check-circle' : 'folder',
        badge: status,
        keywords: [node.id, title, status, owner, kind],
        scoreBoost: isTask
          ? (status === 'in_progress' || status === 'in_review' ? 55 : 25)
          : (status === 'active' || status === 'waiting_on_human' ? 50 : 20),
      }, chatNav(navCh, extra));
    }
    if (tags.includes('channel')) {
      const isPluginCh = tags.includes(PLUGIN_CHANNEL_TAG);
      if (isPluginCh || tags.includes(USER_CHANNEL_TAG)) {
        const parsed = isPluginCh ? parsePluginChannelNode(node, curDisabled) : parseUserChannelNode(node);
        if (!parsed || ('visible' in parsed && !parsed.visible)) return null;
        return mk('channel', {
          label: `> ${parsed.label}`,
          description: clipOneLine(parsed.description || (isPluginCh ? 'Plugin channel' : 'Channel'), 72),
          category: 'Channels',
          icon: 'inbox',
          badge: 'channel',
          keywords: [parsed.id, parsed.label, parsed.description, 'channel'],
          scoreBoost: 55,
        }, { view: 'chat', channel: parsed.id, thread: '' });
      }
      const ch = strOf(body, 'name') || strOf(body, 'channel') || node.id.replace(/^channel:/, '');
      if (!ch) return null;
      const chLc = ch.trim().toLowerCase();
      if (chLc.startsWith(PLUGIN_CHANNEL_PREFIX) && curDisabled?.has(chLc.slice(PLUGIN_CHANNEL_PREFIX.length))) return null;
      const desc = strOf(body, 'description') || 'Channel filter';
      return mk('channel', {
        label: `> ${ch}`,
        description: clipOneLine(desc, 72),
        category: 'Channels',
        icon: 'inbox',
        badge: 'channel',
        keywords: [ch, desc, 'channel'],
        scoreBoost: 50,
      }, { view: 'chat', q: `#${ch}` });
    }
    if (tags.includes('message')) {
      if (strOf(body, 'reply_to') || strOf(body, 'parent_id')) return null;
      const text = strOf(body, 'title') || strOf(body, 'body') || strOf(body, 'text') || strOf(body, 'content');
      if (!text) return null;
      const rawAuthor = strOf(body, 'from') || strOf(body, 'author') || node.owner || '';
      const author = rawAuthor ? normalizePrincipal(rawAuthor, opts.getViewerUserName?.()).id : '';
      const ch = strOf(body, 'channel');
      const aboutRef = (strOf(body, 'node_id') || strOf(body, 'task_id')).replace(/^node:/, '');
      const chId = resolveNodeChannel(tags, ch || undefined, registered, userChannels)
        ?? (aboutRef ? (routedAboutIds.get(aboutRef) ?? null) : null);
      const pluginDesc = chId ? registeredById.get(chId) : undefined;
      if (pluginDesc && !pluginDesc.visible) return null;
      const userDesc = !pluginDesc && chId ? userById.get(chId) : undefined;
      const displayCh = pluginDesc?.id ?? userDesc?.id ?? ch;
      const tid = strOf(body, 'thread_id') || node.id;
      return mk('message', {
        label: clipOneLine(searchPlainText(text), 64),
        description: joinDot(author ? `@${author}` : '', displayCh ? `> ${displayCh}` : '', humanNodeRef(node.id)) || 'Conversation thread',
        category: 'Threads',
        icon: 'message-circle',
        badge: 'thread',
        keywords: [author, displayCh, node.id, 'thread'],
        scoreBoost: 20,
      }, chatNav(pluginDesc?.id ?? userDesc?.id ?? '', { thread: tid }));
    }
    return null;
  };

  const getCached = createOmniboxVersionedCache<OmniboxItem>(() => {
    const raw = [...loader.nodes.peek().items].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
    const chItems = loader.channels.peek().items;
    curDisabled = bus?.disabledPlugins.peek();
    const registered = projectPluginChannels(chItems, curDisabled);
    const registeredById = new Map(registered.map((rc) => [rc.id, rc]));
    const userChannels = projectUserChannels(chItems);
    const userById = new Map(userChannels.map((uc) => [uc.id, uc]));
    const routedAboutIds = buildRoutedAboutIndex(raw, registered, userChannels);
    const hasVisibleExtraChannel = registered.some((rc) => rc.visible) || userChannels.length > 0;
    const items: OmniboxItem[] = [];
    const seen = new Set<string>();
    const perKind = new Map<string, number>();
    for (const n of raw) {
      if (items.length >= MAX_STORE_INDEX_ITEMS) break;
      const projected = projectNode(n, registered, registeredById, userChannels, userById, routedAboutIds, hasVisibleExtraChannel);
      if (!projected || seen.has(projected.item.id)) continue;
      const count = perKind.get(projected.kind) ?? 0;
      if (count >= MAX_PER_KIND) continue;
      perKind.set(projected.kind, count + 1);
      seen.add(projected.item.id);
      items.push(projected.item);
    }
    return items;
  }, () => storeVer);

  return {
    id: 'swarm.omnibox.store',
    triggers: ['?'],
    query: ({ signal }) => loader.run(signal, getCached),
  };
}

function createLazyOmniboxLoader<T>(
  state: AnyUiState,
  includeTags: readonly string[],
  channelTags: readonly string[],
  limit: number,
  sig: AbortSignal,
  invalidate: () => void,
): {
  readonly nodes: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly channels: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly run: (reqSig: AbortSignal, compute: () => readonly T[]) => readonly T[] | Promise<readonly T[]>;
} {
  const nodesLazy = lazyQueryNodes(state, undefined, sig, includeTags, {
    limit,
    orderBy: { field: 'updated_at', dir: 'desc' },
  });
  const chLazy = lazyQueryNodes(state, undefined, sig, channelTags);
  let bound = false;
  const isDone = (q: QueryResult<NodeRecord>): boolean =>
    q.completeness === 'complete' || q.completeness === 'stale-offline';
  return {
    nodes: nodesLazy.query,
    channels: chLazy.query,
    run(reqSig, compute) {
      if (reqSig.aborted || sig.aborted) return [];
      const ns = nodesLazy.ensure();
      const cs = chLazy.ensure();
      if (!bound && !sig.aborted) {
        bound = true;
        effect(() => { void ns.value; void cs.value; invalidate(); }, { signal: sig });
      }
      if ((isDone(ns.peek()) && isDone(cs.peek())) || ns.peek().items.length > 0 || state.sync?.peek().phase === 'offline') {
        return compute();
      }
      return new Promise<readonly T[]>((resolve) => {
        const ac = new AbortController();
        let done = false;
        const finish = (empty: boolean): void => {
          if (done) return;
          done = true;
          clearTimeout(tm);
          ac.abort();
          resolve(empty || reqSig.aborted || sig.aborted ? [] : compute());
        };
        const tm = setTimeout(() => finish(false), 1500);
        reqSig.addEventListener('abort', () => finish(true), { once: true, signal: ac.signal });
        sig.addEventListener('abort', () => finish(true), { once: true, signal: ac.signal });
        effect(() => {
        if (isDone(ns.value) && isDone(cs.value)) finish(false);
        }, { signal: ac.signal });
      });
    },
  };
}
