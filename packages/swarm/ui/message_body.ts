// Editorial message renderer, nonced <imp-frame> sandbox host & aux:// reader dialog (WORKBENCH.md).

import type { ImpClient } from '@imp/core/host/client.js';
import { formatDate } from '@imp/core/format.js';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { defineAvatar } from '@imp/components/avatar.js';
import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type ImpDialog } from '@imp/components/dialog.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { type IconName, type ImpIcon, defineIcon } from '@imp/components/icon.js';
import { defineInput } from '@imp/components/input.js';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown.js';
import { type ImpMessage, defineMessage } from '@imp/components/message.js';
import { attachMessageSelectScope } from '@imp/components/message_helpers.js';
import { type ImpPopover, isCoarseOnlyTouch } from '@imp/components/popover.js';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers.js';
import { type ImpTooltip } from '@imp/components/tooltip.js';
import { showToast } from '@imp/components/toast.js';
import {
  type AnyUiState,
  type RestoreDraftHandler,
  type SwarmSharedBus,
  restoreFailedDraft,
  retrySwarmSend,
} from './bus.js';
import { type SwarmEmbedPoolApi, getEmbedPoolApi, resolveBusWaiting } from './channel_mute.js';
import type { FrameChordDetail } from './embed_pool.js';

const PEOPLE_ONLY_BADGE_LABEL = 'People only' as const;
function isPeopleOnlyMessage(msg: GraphMessage): boolean {
  for (const raw of msg.tags) {
    const t = raw.trim().toLowerCase();
    if (t === 'audience:people' || t === 'audience:humans' || t === 'side_chat') return true;
  }
  return false;
}
import { computeFeedThreadUnread } from './feed_read.js';
import {
  type SwarmOutboxState,
  formatPendingBadge,
  getSwarmOutboxState,
  isSwarmOutboxState,
  isSwarmSyncOffline,
  syncInlineOutboxBar,
} from './outbox.js';
import {
  type ReadSeedGate,
  acquireChannelReadStore,
  bindClientImage,
  collectSummarySeedMarkers,
  isRootReadByThread,
  markAttachmentOffline,
  markSummariesRead,
} from './history.js';
import {
  EDGE_ABOUT,
  EDGE_CITES,
  EDGE_MENTIONS,
  EDGE_REPLIES_TO,
  type GraphMessage,
  type KnowledgeDoc,
  type KnowledgeKind,
  MAX_INLINE_FRAME_PX,
  type MessageAttachment,
  type ProfileResolveContext,
  type ResolvedAuxRef,
  type StoreGraphProjection,
  type StreamRow,
  bindButtonRole,
  createMentionChip,
  extractAuxRefs,
  isSyntheticPrincipal,
  linkifyMarkdownMentions,
  normalizeMarkdownAuxLinks,
  parseRichMessageBody,
  resolveAttachmentThumb,
  resolveAuxRef,
  setMentionText,
  tokenizeSwarmInline,
  visibleAboutRefs,
} from './graph.js';
import { CHAT_MARK_READ_EVENT, type PluginChannelDescriptor, filterRepliesForRoot } from './channels.js';
import {
  type FormattedReplyBar,
  addUnreadMention,
  addUnreadMessage,
  addWaitingCount,
  clampUnreadCount,
  escapeMessageAttr,
  formatReplyBarMeta,
  getUnreadMentions,
  getWaitingCounts,
  isDirectSelfMention,
  sameAttentionCounts,
  syncEntryMentionState,
  updateReplyBarEl,
} from './mentions.js';
import {
  type PersistedThreadReadState,
  THREAD_READ_STORAGE_KEY,
  acquireThreadReadStore,
  isThreadReplyUnread,
} from './message_status.js';
export const MAX_LIVE_CHAT_EMBED_FRAMES = 8;
export {
  type FormattedReplyBar,
  type FrameChordDetail,
  formatReplyBarMeta,
};
export * from './bus.js';

let embedLoadP: Promise<SwarmEmbedPoolApi> | null = null;
function mountLazyEmbed(
  doc: Document,
  sig: AbortSignal,
  build: (api: SwarmEmbedPoolApi) => HTMLElement,
): HTMLElement {
  const ready = getEmbedPoolApi();
  const frameReady = typeof customElements === 'undefined' || Boolean(customElements.get('imp-frame'));
  if (ready && frameReady) return build(ready);
  const ph = doc.createElement('div');
  ph.className = 'swarm-embed-slot';
  ph.dataset['embedLoading'] = 'true';
  if (!sig.aborted) {
    const p = embedLoadP ?? (embedLoadP = Promise.all([
      import('./embed_pool.js'),
      frameReady ? Promise.resolve() : import('@imp/components/frame.js'),
    ]).then(
      ([m]) => getEmbedPoolApi() ?? {
        createPooledChatEmbed: m.createPooledChatEmbed,
        createSandboxedEmbedFrame: m.createSandboxedEmbedFrame,
      },
      (err) => { embedLoadP = null; throw err; },
    ));
    void p.then((api) => {
      if (sig.aborted || !ph.parentNode) return;
      ph.replaceWith(build(api));
    }, () => undefined);
  }
  return ph;
}

export const SWARM_CHAT_WRITES = Object.freeze([
  'message', 'channel:*', 'view:*', EDGE_REPLIES_TO, EDGE_MENTIONS, EDGE_CITES, EDGE_ABOUT, 'message_reactions',
]);

import type { Capability } from '@imp/core/doors.js';
import type { WidgetManifest } from '@imp/core/widgets.js';
import { SWARM_THREAD_KIND, SWARM_THREAD_PARAMS_SCHEMA } from './mention_mask.js';

export const SWARM_THREAD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_THREAD_KIND,
  title: 'Thread',
  description: 'Collapsible reply thread view over Store replies_to edges.',
  icon: 'message-circle',
  mode: 'module',
  entry: 'ui/dist/thread.js',
  slot: 'aside',
  order: 20,
  paramsSchema: SWARM_THREAD_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.clipboard', 'state.read', 'state.write',
    ]),
    reads: Object.freeze(['*']),
    writes: SWARM_CHAT_WRITES,
  }),
});

const KIND_ICON: Readonly<Record<KnowledgeKind, IconName>> = {
  doc: 'file', report: 'file', plot: 'gauge', dataset: 'folder', snapshot: 'eye',
  decision: 'check-circle', runbook: 'terminal', note: 'edit', artifact: 'link',
};

// Register side-effect components on load (tree-shake guard).
// `<imp-frame>` loads lazily through `./embed_pool.js` when an HTML embed is actually mounted.
import '@imp/components/dialog.js';
import '@imp/components/popover.js';
import '@imp/components/tooltip.js';

export interface MessageRenderHooks {
  readonly getKnowledge: () => ReadonlyMap<string, KnowledgeDoc>;
  readonly getUnreadReplies?: (messageId: string) => number;
  readonly getUnreadMentions?: (messageId: string) => number;
  readonly getWaitingCount?: (messageId: string) => number;
  readonly includeRootUnread?: boolean;
  readonly isUnreadMention?: (messageId: string) => boolean;
  readonly onOpenThread?: (messageId: string, intent: 'reply' | 'inspect', triggerEl: HTMLElement) => void;
  readonly onOpenProfile?: (raw: string, kind?: 'human' | 'agent' | 'system') => void;
  readonly onOpenAgent?: (handle: string) => void;
  readonly onOpenHuman?: (handle: string) => void;
  readonly getProfileContext?: () => ProfileResolveContext | undefined;
  readonly onFilter?: (query: string) => void;
  readonly onToggleAudit?: (clusterKey: string) => void;
  readonly onRetry?: (message: GraphMessage) => void;
  readonly onRestoreDraft?: (message: GraphMessage) => void | Promise<boolean>;
  readonly outboxState?: SwarmOutboxState | null;
  readonly onNotify?: (message: string, tone: 'neutral' | 'warn' | 'danger') => void;
  readonly onOpenAux: (ref: ResolvedAuxRef, triggerEl: HTMLElement) => void;
  readonly onHoverAux: (ref: ResolvedAuxRef, anchor: HTMLElement, entering: boolean) => void;
  readonly onZoomImage: (att: MessageAttachment, triggerEl: HTMLElement) => void;
  readonly onFrameChord: (detail: FrameChordDetail) => void;
  readonly frameBridge?: FrameHostBridge;
  readonly client?: ImpClient;
  readonly signal: AbortSignal;
}

export function ensureMessageComponents(): void {
  defineAvatar(); defineBadge(); defineButton(); defineIcon(); defineMarkdown(); defineMessage();
}

export function createMessageOutboxHooks(
  doc: Document,
  state: AnyUiState,
  bus: SwarmSharedBus,
  dispatch: WidgetContext['dispatch'],
  onRestoreDraft?: RestoreDraftHandler,
): Pick<MessageRenderHooks, 'onRetry' | 'onRestoreDraft' | 'outboxState' | 'onNotify'> {
  return {
    outboxState: getSwarmOutboxState(bus) ?? (isSwarmOutboxState(state) ? state : null),
    onNotify: (message, tone) => showToast({ message, tone, durationMs: 2_500, document: doc }),
    onRetry: (m) => { if (m.clientOpId) void retrySwarmSend(state, bus, m.clientOpId, m); },
    onRestoreDraft: async (m) => {
      if (m.clientOpId) {
        const cached = bus.sendCache.get(m.clientOpId);
        if (cached && cached.text !== m.body) bus.sendCache.set(m.clientOpId, { ...cached, text: m.body });
      }
      const { restored } = await restoreFailedDraft(state, bus, m, {
        dispatch,
        ...(onRestoreDraft ? { onRestoreDraft } : {}),
      });
      showToast({
        message: restored ? 'Draft restored' : 'Omnibox unavailable — failed message kept',
        tone: restored ? 'neutral' : 'warn',
        durationMs: 2_500,
        document: doc,
      });
      return restored;
    },
  };
}

export function makeIconEl(doc: Document, name: IconName, cls?: string): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('aria-hidden', 'true');
  if (cls) ic.className = cls;
  return ic;
}

function makeAuxChip(doc: Document, ref: ResolvedAuxRef, labelOverride: string | undefined, hooks: MessageRenderHooks): HTMLElement {
  if (!ref.resolved) {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.className = 'swarm-aux-chip';
    btn.variant = 'outline';
    btn.size = 'sm';
    btn.dataset['auxUri'] = ref.uri;
    btn.dataset['auxId'] = ref.id;
    btn.dataset['auxResolved'] = 'false';
    const text = labelOverride && !labelOverride.startsWith('aux://') && !labelOverride.startsWith('artifact://')
      ? labelOverride
      : `${ref.title} (unavailable)`;
    btn.setAttribute('aria-label', `${ref.title}, unavailable in Store`);
    btn.append(makeIconEl(doc, 'alert-circle', 'swarm-aux-icon'), Object.assign(doc.createElement('span'), { className: 'swarm-aux-title', textContent: text }));
    btn.addEventListener('click', (ev) => { ev.stopPropagation(); hooks.onOpenAux(ref, btn); }, { signal: hooks.signal });
    btn.addEventListener('pointerenter', (ev) => { if (ev.pointerType !== 'touch') hooks.onHoverAux(ref, btn, true); }, { signal: hooks.signal });
    btn.addEventListener('pointerleave', (ev) => { if (ev.pointerType !== 'touch') hooks.onHoverAux(ref, btn, false); }, { signal: hooks.signal });
    btn.addEventListener('focus', () => hooks.onHoverAux(ref, btn, true), { signal: hooks.signal });
    btn.addEventListener('blur', () => hooks.onHoverAux(ref, btn, false), { signal: hooks.signal });
    return btn;
  }
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.className = 'swarm-aux-chip';
  btn.variant = 'secondary';
  btn.size = 'sm';
  btn.dataset['auxUri'] = ref.uri;
  btn.dataset['auxId'] = ref.id;
  btn.dataset['auxResolved'] = 'true';
  btn.dataset['auxKind'] = ref.kind;
  const shown = ref.title;
  btn.setAttribute('aria-label', `Open ${ref.kind}: ${shown}`);
  btn.append(
    makeIconEl(doc, KIND_ICON[ref.kind] ?? 'file', 'swarm-aux-icon'),
    Object.assign(doc.createElement('span'), { className: 'swarm-aux-title', textContent: shown }),
  );
  btn.addEventListener('click', (ev) => { ev.stopPropagation(); hooks.onOpenAux(ref, btn); }, { signal: hooks.signal });
  btn.addEventListener('pointerenter', (ev) => { if (ev.pointerType !== 'touch') hooks.onHoverAux(ref, btn, true); }, { signal: hooks.signal });
  btn.addEventListener('pointerleave', (ev) => { if (ev.pointerType !== 'touch') hooks.onHoverAux(ref, btn, false); }, { signal: hooks.signal });
  btn.addEventListener('focus', () => hooks.onHoverAux(ref, btn, true), { signal: hooks.signal });
  btn.addEventListener('blur', () => hooks.onHoverAux(ref, btn, false), { signal: hooks.signal });
  return btn;
}

/** Upgrades non-code text nodes inside rendered `<imp-markdown>` with interactive `@mention`, `about:`, and resolved `aux://` chips. */
function enhanceMarkdownTokens(md: ImpMarkdown, hooks: MessageRenderHooks): void {
  const doc = md.ownerDocument;
  const kn = hooks.getKnowledge();
  // Also replace blocked `[title](aux://id)` spans emitted by `<imp-markdown>` URL sanitizer when label maps to aux.
  const walker = doc.createTreeWalker(md, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      const p = node.parentElement;
      if (!p) return NodeFilter.FILTER_REJECT;
      if (p.closest('code, pre, imp-code-block, a, imp-button, button')) return NodeFilter.FILTER_REJECT;
      const v = node.nodeValue ?? '';
      return (v.includes('@') || v.includes('aux://') || v.includes('artifact://') || v.includes('about:'))
        ? NodeFilter.FILTER_ACCEPT
        : NodeFilter.FILTER_REJECT;
    },
  });
  const textNodes: Text[] = [];
  for (let n = walker.nextNode(); n; n = walker.nextNode()) textNodes.push(n as Text);
  for (const tn of textNodes) {
    const raw = tn.nodeValue ?? '';
    const toks = tokenizeSwarmInline(raw);
    if (toks.length === 1 && toks[0]?.kind === 'text') continue;
    const frag = doc.createDocumentFragment();
    for (const tok of toks) {
      if (tok.kind === 'text') {
        frag.appendChild(doc.createTextNode(tok.text));
      } else if (tok.kind === 'mention') {
        frag.appendChild(createMentionChip(doc, tok.handle, tok.target, tok.isRole, hooks));
      } else if (tok.kind === 'about') {
        const pill = doc.createElement('button');
        pill.type = 'button';
        pill.className = 'swarm-link-chip';
        pill.dataset['about'] = tok.id;
        pill.textContent = tok.id;
        pill.setAttribute('aria-label', `Filter messages about ${tok.id}`);
        if (hooks.onFilter) {
          const onFilter = hooks.onFilter;
          pill.addEventListener('click', (ev) => { ev.stopPropagation(); onFilter(`about:${tok.id}`); }, { signal: hooks.signal });
        }
        frag.appendChild(pill);
      } else {
        const resolved = resolveAuxRef(tok.scheme, tok.id, kn);
        frag.appendChild(makeAuxChip(doc, resolved, tok.label, hooks));
      }
    }
    tn.replaceWith(frag);
  }
}

export { normalizeMarkdownAuxLinks };

export function renderRichBody(doc: Document, msg: GraphMessage, hooks: MessageRenderHooks): HTMLDivElement {
  const wrap = doc.createElement('div');
  wrap.className = 'swarm-msg-body';
  const segs = parseRichMessageBody(msg.body);
  const inlineAuxSeen = new Set<string>();
  let embedIndex = 0;

  for (const seg of segs) {
    if (seg.kind === 'markdown') {
      const md = doc.createElement('imp-markdown') as ImpMarkdown;
      md.className = 'swarm-msg-md';
      if (msg.status === 'streaming') md.streaming = true;
      const src = normalizeMarkdownAuxLinks(seg.text);
      md.src = src;
      // If connected later, enhance both after initial render and on connect.
      queueEnhance(md, src, hooks, inlineAuxSeen);
      wrap.appendChild(md);
    } else {
      const idx = embedIndex++;
      wrap.appendChild(mountLazyEmbed(doc, hooks.signal, (api) => (
        api.createPooledChatEmbed(doc, msg.id, idx, seg.kind, seg.html, seg.title, hooks)
      )));
    }
  }

  // Render cited `aux://` docs and non-message entity `about` refs when not repeated verbatim in prose.
  const kn = hooks.getKnowledge();
  const extraCites = msg.cites.filter((cid) => !msg.body.includes(`aux://${cid}`) && !msg.body.includes(`artifact://${cid}`));
  const aboutRefs = visibleAboutRefs(msg, kn);
  if (extraCites.length > 0 || aboutRefs.length > 0) {
    const refs = doc.createElement('div');
    refs.className = 'swarm-msg-refs';
    refs.dataset['impChrome'] = '';
    for (const cid of extraCites) {
      const scheme: 'aux' | 'artifact' = /^[0-9a-f]{64}$/i.test(cid) ? 'artifact' : 'aux';
      refs.appendChild(makeAuxChip(doc, resolveAuxRef(scheme, cid, kn), undefined, hooks));
    }
    for (const aid of aboutRefs) {
      const chip = doc.createElement('button');
      chip.type = 'button';
      chip.className = 'swarm-link-chip';
      chip.dataset['about'] = aid;
      chip.append(makeIconEl(doc, 'link', 'swarm-link-icon'), doc.createTextNode(aid));
      chip.setAttribute('aria-label', `Filter messages about ${aid}`);
      if (hooks.onFilter) {
        const onFilter = hooks.onFilter;
        chip.addEventListener('click', (ev) => { ev.stopPropagation(); onFilter(`about:${aid}`); }, { signal: hooks.signal });
      }
      refs.appendChild(chip);
    }
    if (refs.childNodes.length > 0) wrap.appendChild(refs);
  }

  // Render content-addressed `/api/blobs/<id>` attachments with intrinsic aspect-ratio reservation (`0` CLS).
  if (msg.attachments.length > 0) {
    const grid = doc.createElement('div');
    grid.className = 'swarm-msg-attachments';
    grid.dataset['impChrome'] = '';
    for (const att of msg.attachments) {
      if (att.mime.startsWith('image/')) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'swarm-att-thumb';
        btn.setAttribute('aria-label', `Zoom image ${att.name}`);
        const w = att.width ?? 320;
        const h = att.height ?? 200;
        btn.style.aspectRatio = `${w} / ${h}`;
        if (att.width && att.width > 0) btn.style.maxInlineSize = `${att.width}px`;
        const img = Object.assign(doc.createElement('img'), {
          alt: att.name, width: w, height: h, loading: 'lazy' as const, decoding: 'async' as const,
        });
        const thumb = resolveAttachmentThumb(att, doc.defaultView?.innerWidth);
        bindClientImage(
          img, att.url, hooks.client, hooks.signal, att.blobId,
          () => markAttachmentOffline(doc, btn, img, att.name),
          { mime: att.mime, defer: true, ...(thumb ?? {}) },
        );
        btn.appendChild(img);
        btn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          if (btn.dataset['offline'] !== '1') hooks.onZoomImage(att, btn);
        }, { signal: hooks.signal });
        grid.appendChild(btn);
      } else {
        const tag = doc.createElement('imp-badge') as ImpBadge;
        tag.variant = 'outline'; tag.size = 'sm';
        tag.append(makeIconEl(doc, 'file'), doc.createTextNode(att.name));
        grid.appendChild(tag);
      }
    }
    wrap.appendChild(grid);
  }

  return wrap;
}

function queueEnhance(md: ImpMarkdown, src: string, hooks: MessageRenderHooks, _seen: Set<string>): void {
  if (!src.includes('@') && !src.includes('aux://') && !src.includes('artifact://') && !src.includes('about:')) return;
  let enhanced = false;
  const run = (): boolean => {
    if (enhanced || hooks.signal.aborted || !md.isConnected || md.childNodes.length === 0) return false;
    enhanced = true;
    enhanceMarkdownTokens(md, hooks);
    return true;
  };
  if (run()) return;
  queueMicrotask(() => {
    if (!run() && !enhanced && !hooks.signal.aborted && typeof MutationObserver === 'function') {
      const mo = new MutationObserver(() => { if (run()) mo.disconnect(); });
      mo.observe(md, { childList: true });
      hooks.signal.addEventListener('abort', () => mo.disconnect(), { once: true });
    }
  });
}

interface MountedMessageMeta {
  readonly msg: GraphMessage;
  readonly compact: boolean;
  readonly isRoot: boolean;
  readonly inThread: boolean;
  readonly hasSpecial: boolean;
  readonly hasEmbed: boolean;
  readonly auxSig: string;
  readonly visibleAbout: readonly string[];
  unreadCount: number;
  mentionCount: number;
  waitingCount: number;
  includeRoot: boolean;
  readonly replyHooks?: Pick<MessageRenderHooks, 'onOpenThread' | 'signal'>;
  readonly mentionsSelf: boolean;
  readonly unreadMention: boolean;
  readonly peopleOnly: boolean;
}

const EMPTY_ABOUT: readonly string[] = Object.freeze([]);
const mountedMessageMeta = new WeakMap<HTMLElement, MountedMessageMeta>();

function bindReplyTrigger(
  btn: ImpButton,
  article: HTMLElement,
  messageId: string,
  hooks: Pick<MessageRenderHooks, 'onOpenThread' | 'signal'>,
): void {
  // Guard on `hooks.signal.aborted` instead of binding `{ signal }` so 50k virtual-scroll
  // row recycling does not retain abort listeners on the long-lived widget signal.
  const openThread = hooks.onOpenThread;
  if (!openThread) return;
  btn.addEventListener('imp-action', (ev) => {
    ev.stopPropagation();
    if (!hooks.signal.aborted) openThread(messageId, 'reply', article);
  });
  btn.addEventListener('click', (ev) => { ev.stopPropagation(); });
}

function createReplyBarEl(
  doc: Document,
  article: HTMLElement,
  messageId: string,
  hooks: Pick<MessageRenderHooks, 'onOpenThread' | 'signal'>,
): ImpButton {
  const bar = doc.createElement('imp-button') as ImpButton;
  bar.className = 'swarm-reply-bar';
  bar.variant = 'ghost';
  bar.size = 'sm';
  bar.dataset['action'] = 'open-replies';
  bar.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-reply-count' }));
  bindReplyTrigger(bar, article, messageId, hooks);
  return bar;
}

function createReplyActionEl(
  doc: Document,
  article: HTMLElement,
  messageId: string,
  hooks: Pick<MessageRenderHooks, 'onOpenThread' | 'signal'>,
): ImpButton {
  const replyIcon = doc.createElement('imp-button') as ImpButton;
  replyIcon.className = 'swarm-reply-action';
  replyIcon.variant = 'ghost';
  replyIcon.size = 'sm';
  replyIcon.iconOnly = true;
  replyIcon.dataset['action'] = 'reply';
  replyIcon.setAttribute('aria-label', 'Reply in thread');
  replyIcon.appendChild(makeIconEl(doc, 'message-circle'));
  bindReplyTrigger(replyIcon, article, messageId, hooks);
  return replyIcon;
}

function syncEntryReplyControl(
  article: HTMLElement,
  msg: GraphMessage,
  unreadCount: number,
  mentionCount: number,
  nowMs: number,
  hooks: Pick<MessageRenderHooks, 'onOpenThread' | 'signal'>,
  doc: Document = article.ownerDocument,
  compact = article.dataset['compact'] === 'true',
  waitingCount = 0,
  includeRoot = false,
): boolean {
  if (!hooks.onOpenThread || msg.pending || msg.status === 'failed') return true;
  let actions = article.querySelector<HTMLElement>('.swarm-entry-actions');
  if (!actions) {
    const im = compact ? null : article.querySelector<HTMLElement>(':scope > imp-message');
    if (!compact && !im) return false;
    article.dataset['hasActions'] = 'true';
    actions = doc.createElement('div');
    actions.className = 'swarm-entry-actions';
    const statusSlot = article.querySelector<HTMLElement>(':scope > .swarm-entry-status');
    if (statusSlot) actions.appendChild(statusSlot);
    if (im) {
      actions.dataset['slot'] = 'actions';
      const foot = im.querySelector?.<HTMLElement>(':scope > .imp-message-footer') ?? null;
      if (foot && typeof im.insertBefore === 'function') im.insertBefore(actions, foot);
      else im.appendChild(actions);
    } else {
      const rxStrip = article.querySelector<HTMLElement>(':scope > .swarm-reactions');
      if (rxStrip && typeof article.insertBefore === 'function') article.insertBefore(actions, rxStrip);
      else article.appendChild(actions);
    }
  }
  const swap = (keep: string, drop: string, mk: typeof createReplyBarEl): HTMLElement => {
    const old = actions!.querySelector<HTMLElement>(drop);
    const foc = Boolean(old && doc.activeElement === old);
    old?.remove();
    let el = actions!.querySelector<HTMLElement>(keep);
    if (!el) { el = mk(doc, article, msg.id, hooks); actions!.appendChild(el); }
    if (foc) el.focus?.({ preventScroll: true });
    return el;
  };
  if (msg.replyCount > 0 || unreadCount > 0 || waitingCount > 0) {
    if (msg.replyCount > 0) article.dataset['hasReplies'] = 'true';
    else delete article.dataset['hasReplies'];
    article.dataset['hasBar'] = 'true';
    const bar = swap(':scope > .swarm-reply-bar', ':scope > .swarm-reply-action', createReplyBarEl);
    defineBadge();
    updateReplyBarEl(article, bar, msg, unreadCount, nowMs, mentionCount, waitingCount, includeRoot);
    return true;
  }
  for (const k of ['hasReplies', 'hasBar', 'hasWait', 'hasUnread', 'hasMention']) delete article.dataset[k];
  swap(':scope > .swarm-reply-action', ':scope > .swarm-reply-bar', createReplyActionEl);
  return true;
}

/** Patches a mounted feed `.swarm-entry` row's waiting/mention/unread badges in place (zero row remount). */
export function applyEntryReplyUnread(
  article: HTMLElement,
  unreadCount: number,
  nowMs = Date.now(),
  mentionCount = 0,
  waitingCount = 0,
  includeRoot?: boolean,
): boolean {
  const meta = mountedMessageMeta.get(article);
  if (!meta || meta.inThread) return false;
  const inc = includeRoot ?? meta.includeRoot;
  const u = clampUnreadCount(unreadCount, meta.msg.replyCount + (inc ? 1 : 0));
  const m = clampUnreadCount(mentionCount, u), w = clampUnreadCount(waitingCount);
  if (meta.unreadCount === u && meta.mentionCount === m && meta.waitingCount === w && meta.includeRoot === inc) return false;
  const bar = article.querySelector<HTMLElement>('.swarm-reply-bar');
  const flip = (meta.msg.replyCount > 0 || u > 0 || w > 0) !== Boolean(bar);
  if (flip && !meta.replyHooks?.onOpenThread) {
    meta.unreadCount = meta.mentionCount = meta.waitingCount = 0;
    let had = false;
    for (const k of ['hasWait', 'hasUnread', 'hasMention']) if (k in article.dataset) { delete article.dataset[k]; had = true; }
    return had;
  }
  meta.unreadCount = u; meta.mentionCount = m; meta.waitingCount = w; meta.includeRoot = inc;
  if (flip) return syncEntryReplyControl(article, meta.msg, u, m, nowMs, meta.replyHooks!, article.ownerDocument, meta.compact, w, inc);
  if (!bar) return false;
  defineBadge();
  return updateReplyBarEl(article, bar, meta.msg, u, nowMs, m, w, inc);
}

function syncMountedFeedUnread(
  container: ParentNode,
  prev: ReadonlyMap<string, number>,
  next: ReadonlyMap<string, number>,
  nowMs: number,
  includeRoot: boolean,
): boolean {
  const prevW = getWaitingCounts(prev), nextW = getWaitingCounts(next);
  if (!prev.size && !next.size && !prevW.size && !nextW.size) return false;
  const nextM = getUnreadMentions(next), seen = new Set<string>();
  let changed = false;
  for (const map of [next, nextW, prev, prevW]) for (const id of map.keys()) {
    if (seen.has(id)) continue;
    seen.add(id);
    const art = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeMessageAttr(id)}"]`);
    if (art && applyEntryReplyUnread(art, next.get(id) ?? 0, nowMs, nextM.get(id) ?? 0, nextW.get(id) ?? 0, includeRoot)) changed = true;
  }
  return changed;
}

/** Handle returned by `attachFeedThreadUnread` for `swarm.feed`. */
export interface FeedThreadUnreadHandle {
  readonly counts: ReadonlySignal<ReadonlyMap<string, number>>;
  readonly channelFloor: ReadonlySignal<number | null>;
  get(rootId: string): number;
  getMentions(rootId: string): number;
  getWaiting(rootId: string): number;
  syncRows(): boolean;
  markAll(): { readonly undo: () => void; readonly redo: () => void };
}

const EMPTY_THREAD_UNREAD: ReadonlyMap<string, number> = new Map();

/** Binds persisted per-thread read watermarks to `swarm.feed` and syncs mounted reply/sigil pills in place. */
export function attachFeedThreadUnread(opts: {
  readonly ctx: WidgetContext;
  readonly bus: object;
  readonly feed: ParentNode;
  readonly projection: ReadonlySignal<{
    readonly graph: StoreGraphProjection;
    readonly completeness: string;
    readonly selfId: string;
  }>;
  readonly activeChannel: ReadonlySignal<string>;
  readonly registered: ReadonlySignal<readonly PluginChannelDescriptor[]>;
  readonly seedGate?: ReadonlySignal<ReadSeedGate>;
  readonly getSeedWatermark: () => number | null;
  readonly includeRoot?: boolean;
  readonly now: () => number;
  readonly onChange: () => void;
  readonly preserveBottom?: (mutate: () => boolean) => boolean;
}): FeedThreadUnreadHandle {
  const { ctx, feed, projection, activeChannel, registered, getSeedWatermark, now, onChange } = opts;
  const incRoot = Boolean(opts.includeRoot);
  const store = acquireThreadReadStore(opts.bus);
  const chStore = acquireChannelReadStore(opts.bus);
  const persisted = ctx.state.local<JsonValue>('persisted', THREAD_READ_STORAGE_KEY, null);
  store.bind(persisted, ctx.signal);
  let latest: ReadonlyMap<string, number> = EMPTY_THREAD_UNREAD;
  let latestRows: ReadonlyMap<string, number> = EMPTY_THREAD_UNREAD;
  const counts = signal<ReadonlyMap<string, number>>(EMPTY_THREAD_UNREAD);
  const channelFloor = computed<number | null>(() => {
    void store.state.value;
    return store.channelFloor(activeChannel.value)?.s ?? null;
  });

  const runRows = (
    graph: StoreGraphProjection,
    selfId: string,
    ch: string,
    seedWm: number | null,
    wp = resolveBusWaiting(opts.bus, graph.messagesById, selfId, graph.replySummaries, undefined, false),
  ): boolean => {
    const chCur = incRoot ? chStore.cursorFor(ch, seedWm) : null;
    let out: Map<string, number> | null = null;
    const ensure = (): Map<string, number> => {
      if (!out) { out = new Map(latest); for (const [k, v] of getUnreadMentions(latest)) addUnreadMention(out, k, v); }
      return out;
    };
    if (chCur) for (const m of graph.omniMessages) {
      if (!m.isAudit && !wp.viewerIds.has(m.id) && isThreadReplyUnread(m, chCur, selfId) && !isRootReadByThread(m, store)) {
        addUnreadMessage(ensure(), m.id, m, selfId);
      }
    }
    for (const [rid, ids] of wp.viewerByThread) if (ids.size) addWaitingCount(ensure(), rid, ids.size);
    const prevRows = latestRows;
    latestRows = out ?? latest;
    return syncMountedFeedUnread(feed, prevRows, latestRows, now(), incRoot);
  };

  effect(() => {
    const { graph, completeness, selfId } = projection.value;
    const gate = opts.seedGate?.value;
    const ch = activeChannel.value;
    const reg = registered.value;
    const storeId = ctx.state.sync?.peek().storeId ?? 'default';
    const seedWm = getSeedWatermark();
    const canSeed = completeness === 'complete' && (gate ? gate.canSeed : true);
    const partial = gate?.partial === true;
    const headMarkers = canSeed && partial ? collectSummarySeedMarkers(graph.replySummaries, graph.headSeq) : undefined;
    store.seed({
      storeId,
      ...(gate?.storeUid ? { storeUid: gate.storeUid } : {}),
      messagesById: graph.messagesById,
      headSeq: graph.headSeq,
      complete: canSeed,
      ...(partial ? { partial: true } : {}),
      ...(headMarkers ? { headMarkers } : {}),
      watermark: seedWm,
    });
    const st = store.state.value;
    const pinned = store.pinnedThread.value;
    if (incRoot) void chStore.state.value;
    const wp = resolveBusWaiting(opts.bus, graph.messagesById, selfId, graph.replySummaries);
    const prev = latest;
    latest = (st !== null || seedWm !== null)
      ? computeFeedThreadUnread(graph, store, seedWm, pinned, selfId, (r) => filterRepliesForRoot(ch, r, reg), ch, wp.viewerIds)
      : EMPTY_THREAD_UNREAD;
    if (!sameAttentionCounts(prev, latest)) counts.value = latest;
    const sync = (): boolean => runRows(graph, selfId, ch, seedWm, wp);
    if (opts.preserveBottom ? opts.preserveBottom(sync) : sync()) onChange();
  }, { signal: ctx.signal, owner: ctx.owner });

  const markAll = (): { readonly undo: () => void; readonly redo: () => void } => {
    const { graph } = projection.peek();
    const storeId = ctx.state.sync?.peek().storeId ?? 'default';
    const prev: PersistedThreadReadState | null = store.markAllRead(graph.messagesById, graph.headSeq, storeId);
    markSummariesRead(opts.bus, store, graph.headSeq, graph.replySummaries, graph.messagesById);
    const after: PersistedThreadReadState | null = store.state.peek();
    const prevCh: PersistedThreadReadState | null = chStore.markAllRead(graph.messagesById, graph.headSeq, storeId);
    const afterCh: PersistedThreadReadState | null = chStore.state.peek();
    return {
      undo: () => { store.restore(prev); chStore.restore(prevCh); },
      redo: () => { store.restore(after); chStore.restore(afterCh); },
    };
  };

  const doc = (feed as Partial<Node>).ownerDocument;
  doc?.addEventListener?.(CHAT_MARK_READ_EVENT, (ev) => {
    const d = (ev as CustomEvent<{ readonly view?: string } | null>).detail;
    if (ctx.signal.aborted || (d?.view && d.view !== 'chat')) return;
    const gateOk = opts.seedGate ? opts.seedGate.peek().canSeed : true;
    if (store.state.peek() !== null || (projection.peek().completeness === 'complete' && gateOk)) markAll();
  }, { signal: ctx.signal });

  return {
    counts,
    channelFloor,
    get: (rootId) => latestRows.get(rootId) ?? 0,
    getMentions: (rootId) => getUnreadMentions(latestRows).get(rootId) ?? 0,
    getWaiting: (rootId) => getWaitingCounts(latestRows).get(rootId) ?? 0,
    syncRows: () => {
      if (ctx.signal.aborted) return false;
      const p = projection.peek();
      return runRows(p.graph, p.selfId, activeChannel.peek(), getSeedWatermark());
    },
    markAll,
  };
}

function sameList(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function sameAtts(a: readonly MessageAttachment[], b: readonly MessageAttachment[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!, y = b[i]!;
    if (x.url !== y.url || x.mime !== y.mime || x.name !== y.name || x.width !== y.width || x.height !== y.height
      || x.thumbUrl !== y.thumbUrl || x.thumbWidth !== y.thumbWidth) return false;
  }
  return true;
}

function computeAuxSig(msg: GraphMessage, kn: ReadonlyMap<string, KnowledgeDoc>): string {
  if (msg.cites.length === 0 && !msg.body.includes('aux://') && !msg.body.includes('artifact://')) return '';
  const parts: string[] = [];
  const push = (scheme: 'aux' | 'artifact', id: string): void => {
    const r = resolveAuxRef(scheme, id, kn);
    parts.push(`${r.uri}:${r.resolved ? 1 : 0}:${r.kind}:${r.format}:${r.title}:${r.doc?.version ?? 0}`);
  };
  for (const cid of msg.cites) push(/^[0-9a-f]{64}$/i.test(cid) ? 'artifact' : 'aux', cid);
  for (const ref of extractAuxRefs(msg.body)) push(ref.scheme, ref.id);
  return parts.join('\x1f');
}

/** Patches an existing message row in place (including optimistic-to-confirmed ACK) to preserve DOM, selection & live `<imp-frame>`s. */
function tryPatchMessageRow(
  doc: Document,
  prev: HTMLElement,
  nextMeta: MountedMessageMeta,
  hooks: MessageRenderHooks,
  nowMs: number,
): boolean {
  const pm = mountedMessageMeta.get(prev);
  if (!pm) return false;
  const a = pm.msg, b = nextMeta.msg;
  const bodyTextSame = a.body === b.body;
  const statusChanged = a.status !== b.status;
  const timeChanged = a.createdAt !== b.createdAt;
  const pendingCleared = a.pending && !b.pending;
  if ((pm.hasEmbed || nextMeta.hasEmbed) && !bodyTextSame) return false;
  if (
    a.id !== b.id
    || pm.compact !== nextMeta.compact
    || pm.isRoot !== nextMeta.isRoot
    || pm.inThread !== nextMeta.inThread
    || pm.hasSpecial !== nextMeta.hasSpecial
    || pm.auxSig !== nextMeta.auxSig
    || a.author !== b.author
    || a.authorKind !== b.authorKind
    || a.avatar !== b.avatar
    || (timeChanged && !bodyTextSame)
    || (a.pending !== b.pending && !(pendingCleared && bodyTextSame))
    || a.tainted !== b.tainted
    || pm.peopleOnly !== nextMeta.peopleOnly
    || a.status === 'failed'
    || b.status === 'failed'
    || !sameList(a.cites, b.cites)
    || !sameList(pm.visibleAbout, nextMeta.visibleAbout)
    || !sameAtts(a.attachments, b.attachments)
  ) return false;

  const ownerDoc = prev.ownerDocument ?? doc;
  const im = !nextMeta.compact ? (prev.querySelector(':scope > imp-message') as ImpMessage | null) : null;
  if (!nextMeta.compact && (timeChanged || pendingCleared || statusChanged || !bodyTextSame) && !im) return false;
  const gutter = nextMeta.compact && timeChanged
    ? (prev.querySelector(':scope > .swarm-compact-time') as HTMLTimeElement | null)
    : null;
  if (nextMeta.compact && timeChanged && !gutter) return false;
  const md = !bodyTextSame && (nextMeta.compact || nextMeta.hasSpecial)
    ? (prev.querySelector('.swarm-msg-md') as ImpMarkdown | null)
    : null;
  if (!bodyTextSame && (nextMeta.compact || nextMeta.hasSpecial) && !md) return false;

  const replyChanged = !nextMeta.inThread && (
    pendingCleared
    || a.replyCount !== b.replyCount
    || a.lastReplyAt !== b.lastReplyAt
    || pm.unreadCount !== nextMeta.unreadCount
    || pm.mentionCount !== nextMeta.mentionCount
    || pm.waitingCount !== nextMeta.waitingCount
    || pm.includeRoot !== nextMeta.includeRoot
    || !sameList(a.replyAuthors, b.replyAuthors)
  );
  if (replyChanged && !syncEntryReplyControl(prev, b, nextMeta.unreadCount, nextMeta.mentionCount, nowMs, hooks, ownerDoc, nextMeta.compact, nextMeta.waitingCount, nextMeta.includeRoot)) {
    return false;
  }

  if (timeChanged) {
    if (im) {
      im.timestamp = b.createdAt;
      if (im.hasAttribute('data-full-time')) {
        const full = formatDate(b.createdAt, { style: 'long' });
        im.setAttribute('data-full-time', full);
        const te = im.querySelector<HTMLElement>(':scope > .imp-message-header > .imp-message-time');
        if (te) te.title = full;
      }
    } else if (gutter) {
      const iso = new Date(b.createdAt).toISOString();
      const shortTs = formatDate(b.createdAt, { style: 'time' });
      gutter.dateTime = iso;
      gutter.textContent = shortTs;
      if (gutter.title) gutter.title = formatDate(b.createdAt, { style: 'long' });
      const rxTime = prev.querySelector<HTMLTimeElement>(':scope > .swarm-reactions > .swarm-rx-compact-time');
      if (rxTime) {
        rxTime.dateTime = iso;
        rxTime.textContent = shortTs;
      }
    }
  }

  if (pendingCleared) {
    delete prev.dataset['pending'];
    if (im) im.pending = false;
    else prev.querySelector<HTMLElement>(':scope > .swarm-msg-body > [data-part="pending-badge"]')?.remove?.();
    syncInlineOutboxBar(ownerDoc, prev, b, hooks);
  } else if (b.pending) {
    if (hooks.outboxState) defineInput();
    syncInlineOutboxBar(ownerDoc, prev, b, hooks);
  }

  if (b.sourceView) prev.dataset['sourceView'] = b.sourceView;
  else delete prev.dataset['sourceView'];
  syncEntryMentionState(prev, nextMeta.mentionsSelf, nextMeta.unreadMention, b.author);

  if (bodyTextSame) {
    if (statusChanged) {
      prev.dataset['status'] = b.status;
      if (im) {
        im.status = b.status;
        if (b.pending) syncInlineOutboxBar(ownerDoc, prev, b, hooks);
      }
      if ((nextMeta.compact || nextMeta.hasSpecial) && (a.status === 'streaming' || b.status === 'streaming') && typeof prev.querySelectorAll === 'function') {
        const nextStreaming = b.status === 'streaming';
        for (const el of prev.querySelectorAll('.swarm-msg-md')) {
          const m = el as ImpMarkdown;
          m.streaming = nextStreaming;
          queueEnhance(m, m.src, hooks, new Set());
        }
      }
    }
    mountedMessageMeta.set(prev, nextMeta);
    return true;
  }

  prev.dataset['status'] = b.status;
  if (im) im.status = b.status;
  if (!nextMeta.compact && !nextMeta.hasSpecial) {
    if (im!.body !== b.body) im!.body = b.body;
    if (b.pending) syncInlineOutboxBar(ownerDoc, prev, b, hooks);
    mountedMessageMeta.set(prev, nextMeta);
    return true;
  }

  const nextStreaming = b.status === 'streaming';
  const streamingChanged = md!.streaming !== nextStreaming;
  md!.streaming = nextStreaming;
  const src = normalizeMarkdownAuxLinks(b.body);
  const srcChanged = md!.src !== src;
  if (srcChanged) md!.src = src;
  if (srcChanged || streamingChanged) queueEnhance(md!, src, hooks, new Set());
  mountedMessageMeta.set(prev, nextMeta);
  return true;
}

/** Renders (or patches in place via `opts.prev`) a single virtualized stream row (`message` | compact `message` | `audit` | `audit-cluster` | `replies-divider`). */
export function renderStreamRow(
  doc: Document,
  row: StreamRow,
  hooks: MessageRenderHooks,
  opts: { readonly inThread?: boolean; readonly nowMs?: number; readonly prev?: HTMLElement } = {},
): HTMLElement {
  ensureMessageComponents();
  const nowMs = opts.nowMs ?? Date.now();

  if (row.kind === 'replies-divider') {
    const lbl = row.count === 0 ? 'No replies yet' : row.count === 1 ? '1 reply' : `${row.count} replies`;
    const prevSpan = opts.prev?.className === 'swarm-replies-divider'
      ? opts.prev.querySelector<HTMLElement>(':scope > .swarm-replies-count')
      : null;
    if (opts.prev && prevSpan) {
      if (prevSpan.textContent !== lbl) prevSpan.textContent = lbl;
      return opts.prev;
    }
    const div = doc.createElement('div');
    div.className = 'swarm-replies-divider';
    div.dataset['part'] = 'replies-divider';
    div.setAttribute('role', 'separator');
    div.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-replies-count', textContent: lbl }));
    return div;
  }

  if (row.kind === 'audit-cluster' || row.kind === 'audit') {
    const isCluster = row.kind === 'audit-cluster';
    const msg = isCluster ? row.messages[row.messages.length - 1]! : row.message;
    const el = doc.createElement('div');
    el.className = isCluster ? 'swarm-audit-row swarm-audit-cluster' : 'swarm-audit-row';
    el.dataset['impSelectRow'] = '';
    const txt = Object.assign(doc.createElement('span'), { className: 'swarm-audit-text' });
    txt.dataset['impSelectScope'] = '';
    attachMessageSelectScope(doc, hooks.signal);
    setMentionText(txt, isCluster ? `${row.messages.length} system updates — ${msg.body}` : msg.body, hooks);
    if (isCluster) {
      el.dataset['auditCluster'] = row.key;
      el.setAttribute('aria-expanded', row.expanded ? 'true' : 'false');
      el.appendChild(makeIconEl(doc, 'more-horizontal', 'swarm-audit-icon'));
      bindButtonRole(el, () => hooks.onToggleAudit?.(row.key), false, hooks.signal);
    } else {
      el.dataset['messageId'] = msg.id;
    }
    const auditTime = Object.assign(doc.createElement('time'), {
      className: 'swarm-audit-time',
      dateTime: new Date(msg.createdAt).toISOString(),
      textContent: formatDate(msg.createdAt, { style: 'message', now: nowMs }),
    });
    auditTime.addEventListener('pointerenter', () => {
      if (!auditTime.title) auditTime.title = formatDate(msg.createdAt, { style: 'long' });
    }, { once: true });
    el.append(txt, auditTime);
    return el;
  }

  const msg = row.message;
  const bodyLower = msg.body.toLowerCase();
  const hasEmbed = bodyLower.includes('<html-inline') || bodyLower.includes('<html-widget');
  const hasAuxText = bodyLower.includes('aux://') || bodyLower.includes('artifact://');
  const kn = msg.about.length > 0 || msg.cites.length > 0 || hasAuxText ? hooks.getKnowledge() : undefined;
  const visibleAbout = msg.about.length > 0 ? visibleAboutRefs(msg, kn) : EMPTY_ABOUT;
  const hasSpecialBody = hasEmbed
    || hasAuxText
    || msg.body.includes('@')
    || msg.body.includes('about:')
    || msg.cites.length > 0
    || visibleAbout.length > 0
    || msg.attachments.length > 0;
  const includeRoot = Boolean(hooks.includeRootUnread);
  const unreadCount = !opts.inThread ? clampUnreadCount(hooks.getUnreadReplies?.(msg.id), msg.replyCount + (includeRoot ? 1 : 0)) : 0;
  const mentionCount = unreadCount > 0 ? clampUnreadCount(hooks.getUnreadMentions?.(msg.id), unreadCount) : 0;
  const waitingCount = !opts.inThread ? clampUnreadCount(hooks.getWaitingCount?.(msg.id)) : 0;
  const selfId = msg.mentions.length > 0 ? hooks.getProfileContext?.()?.selfId : undefined;
  const mentionsSelf = Boolean(selfId) && isDirectSelfMention(msg, selfId!);
  const unreadMention = mentionsSelf && Boolean(hooks.isUnreadMention?.(msg.id));
  const peopleOnly = isPeopleOnlyMessage(msg);
  const meta: MountedMessageMeta = {
    msg,
    compact: Boolean(row.compact),
    isRoot: Boolean(row.isRoot),
    inThread: Boolean(opts.inThread),
    hasSpecial: hasSpecialBody,
    hasEmbed,
    auxSig: hasSpecialBody && kn ? computeAuxSig(msg, kn) : '',
    visibleAbout,
    unreadCount,
    mentionCount,
    waitingCount,
    includeRoot,
    ...(!opts.inThread && hooks.onOpenThread ? { replyHooks: hooks } : {}),
    mentionsSelf,
    unreadMention,
    peopleOnly,
  };
  if (opts.prev && tryPatchMessageRow(doc, opts.prev, meta, hooks, nowMs)) {
    return opts.prev;
  }

  const article = doc.createElement('article');
  article.className = 'swarm-entry';
  article.dataset['impSelectRow'] = '';
  article.dataset['messageId'] = msg.id;
  article.dataset['author'] = msg.author;
  article.dataset['authorKind'] = msg.authorKind;
  article.dataset['status'] = msg.status;
  if (row.compact) article.dataset['compact'] = 'true';
  if (row.isRoot) article.dataset['threadRoot'] = 'true';
  if (msg.pending) article.dataset['pending'] = 'true';
  if (msg.tainted) article.dataset['tainted'] = 'true';
  if (msg.sourceView) article.dataset['sourceView'] = msg.sourceView;
  if (peopleOnly) {
    article.dataset['audience'] = 'people';
    article.dataset['peopleOnly'] = 'true';
    article.style.borderInlineStart = '2px solid var(--imp-border-subtle)';
    article.style.background = 'var(--imp-surface-1)';
  }
  if (mentionsSelf) syncEntryMentionState(article, true, unreadMention, msg.author);
  mountedMessageMeta.set(article, meta);

  if (!row.compact) {
    // Full editorial entry composed directly over `<imp-message>` (zero duplicate message chrome).
    const im = doc.createElement('imp-message') as ImpMessage;
    im.className = 'swarm-imp-message';
    const realAuthor = msg.authorKind !== 'system' && !isSyntheticPrincipal(msg.author);
    im.author = msg.author;
    if (realAuthor && msg.authorKind === 'agent') im.authorBadge = 'Agent';
    else if (peopleOnly) im.authorBadge = PEOPLE_ONLY_BADGE_LABEL;
    if (msg.avatar) im.avatar = msg.avatar;
    im.timestamp = msg.createdAt;
    if (msg.status !== 'sent') im.status = msg.status;
    if (msg.pending) im.pending = true;
    if (msg.tainted) im.tainted = true;
    if (!hasSpecialBody) {
      im.body = msg.body;
    } else {
      im.appendChild(renderRichBody(doc, msg, hooks));
    }
    const canOpenProfile = Boolean(hooks.onOpenProfile && realAuthor);
    if (canOpenProfile) im.authorInteractive = true;
    im.addEventListener('imp-action', (ev) => {
      if (ev.target && ev.target !== im) return;
      const id = (ev as CustomEvent<{ id?: string }>).detail?.id;
      if (id !== 'retry' && id !== 'reply' && !(id === 'author' && canOpenProfile)) return;
      ev.stopPropagation();
      if (hooks.signal.aborted) return;
      const cur = mountedMessageMeta.get(article)?.msg ?? msg;
      if (id === 'retry') hooks.onRetry?.(cur);
      else if (id === 'reply') hooks.onOpenThread?.(cur.id, 'reply', article);
      else hooks.onOpenProfile?.(cur.author, cur.authorKind);
    });
    // Stamp full local timestamp lazily on hover/focus so 50k virtual scroll avoids eager Intl formatting per row.
    const stampFullTs = (): void => {
      if (!im.hasAttribute('data-full-time')) {
        const cur = mountedMessageMeta.get(article)?.msg ?? msg;
        const full = formatDate(cur.createdAt, { style: 'long' });
        im.setAttribute('data-full-time', full);
        const te = im.querySelector<HTMLElement>(':scope > .imp-message-header > .imp-message-time');
        if (te) te.title = full;
      }
    };
    im.addEventListener('pointerenter', stampFullTs, { once: true });
    im.addEventListener('focusin', stampFullTs, { once: true });
    article.appendChild(im);
  } else {
    // Compact consecutive-author entry (<= 5 min window): whisper-quiet hover time in gutter + aligned prose.
    const gutter = doc.createElement('time');
    gutter.className = 'swarm-compact-time';
    gutter.dateTime = new Date(msg.createdAt).toISOString();
    gutter.textContent = formatDate(msg.createdAt, { style: 'time' });
    gutter.addEventListener('pointerenter', () => {
      if (!gutter.title) {
        const cur = mountedMessageMeta.get(article)?.msg ?? msg;
        gutter.title = formatDate(cur.createdAt, { style: 'long' });
      }
    }, { once: true });
    const body = renderRichBody(doc, msg, hooks);
    body.dataset['impSelectScope'] = '';
    attachMessageSelectScope(doc, hooks.signal);
    if (msg.pending) {
      const bi = formatPendingBadge(msg.pendingStatus, { offline: isSwarmSyncOffline(hooks.outboxState?.sync.peek()) });
      const pb = doc.createElement('imp-badge') as ImpBadge;
      pb.variant = 'soft'; pb.size = 'sm'; pb.tone = bi.tone; pb.dataset['part'] = 'pending-badge'; pb.dataset['impChrome'] = '';
      pb.dataset['commitState'] = bi.state;
      pb.textContent = bi.label;
      body.appendChild(pb);
    }
    if (peopleOnly) {
      const ab = doc.createElement('imp-badge') as ImpBadge;
      ab.variant = 'soft'; ab.size = 'sm'; ab.tone = 'neutral'; ab.dataset['part'] = 'audience-badge'; ab.dataset['impChrome'] = '';
      ab.textContent = PEOPLE_ONLY_BADGE_LABEL;
      body.appendChild(ab);
    }
    article.append(gutter, body);
  }

  // Inline Queued / Sending… / Needs review / Failed recovery strip (specs/offline.md).
  if (msg.pending || msg.status === 'failed') {
    if (hooks.outboxState) defineInput();
    syncInlineOutboxBar(doc, article, msg, hooks);
  }

  // Optional reply thread affordance (top-level Omni-Chat messages only):
  // single inline pill showing `N replies` when replied, or the chat-bubble starter at 0 replies.
  if (!opts.inThread && hooks.onOpenThread && !msg.pending && msg.status !== 'failed') {
    syncEntryReplyControl(article, msg, unreadCount, mentionCount, nowMs, hooks, doc, Boolean(row.compact), waitingCount, includeRoot);
  }

  return article;
}

export interface AuxOverlayController {
  openAux(ref: ResolvedAuxRef, trigger?: HTMLElement | null): void;
  hoverAux(ref: ResolvedAuxRef, anchor: HTMLElement, entering: boolean): void;
  zoomImage(att: MessageAttachment, trigger?: HTMLElement | null): void;
  close(): boolean;
}

/** Shared single `<imp-dialog>` reader + hover `<imp-popover>` preview (zero per-row overlay DOM across 50k messages). */
export function createAuxOverlayController(
  host: HTMLElement,
  signal: AbortSignal,
  opts: {
    readonly onFrameChord: (detail: FrameChordDetail) => void;
    readonly onOpenProfile?: (raw: string, kind?: 'human' | 'agent' | 'system') => void;
    readonly onOpenAgent?: (handle: string) => void;
    readonly onOpenHuman?: (handle: string) => void;
    readonly getProfileContext?: () => ProfileResolveContext | undefined;
    readonly frameBridge?: FrameHostBridge;
    readonly client?: ImpClient;
  },
): AuxOverlayController {
  const doc = host.ownerDocument;
  let dialog: ImpDialog | null = null;
  let dialogBody: HTMLDivElement | null = null;
  let imgAc: AbortController | null = null;
  const stopImg = (): void => { imgAc?.abort(); imgAc = null; };
  const nextImgSig = (): AbortSignal => { stopImg(); imgAc = new AbortController(); if (signal.aborted) imgAc.abort(); return imgAc.signal; };
  let popover: ImpPopover | null = null;
  let popBody: HTMLDivElement | null = null;
  const close = (): boolean => {
    clearTimers();
    const was = Boolean(popover?.open || dialog?.open);
    if (popover) popover.open = false;
    if (dialog?.open) dialog.close('programmatic');
    return was;
  };
  const auxLinkOpts = { ...opts, onBeforeNavigate: close, signal };
  const docMeta = (k: KnowledgeDoc): string => [k.kind, k.author ? `@${k.author}` : '', `v${k.version}`].filter(Boolean).join(' · ');
  let hoverTimer: ReturnType<typeof setTimeout> | null = null;
  let hideTimer: ReturnType<typeof setTimeout> | null = null;
  let lastTrigger: HTMLElement | null = null;

  const clearTimers = (): void => {
    if (hoverTimer !== null) { clearTimeout(hoverTimer); hoverTimer = null; }
    if (hideTimer !== null) { clearTimeout(hideTimer); hideTimer = null; }
  };

  const ensureDialog = (): ImpDialog => {
    if (dialog) return dialog;
    const d = doc.createElement('imp-dialog') as ImpDialog;
    d.className = 'swarm-aux-dialog';
    d.size = 'lg';
    d.dismissible = true;
    const body = doc.createElement('div');
    body.className = 'swarm-aux-dialog-body';
    body.dataset['part'] = 'aux-body';
    attachKeyboardScrollAnchor(body, { signal });
    d.appendChild(body);
    d.addEventListener('imp-close', () => {
      stopImg();
      body.replaceChildren();
      const back = lastTrigger;
      lastTrigger = null;
      if (back?.isConnected) back.focus({ preventScroll: true });
    }, { signal });
    host.appendChild(d);
    dialog = d;
    dialogBody = body;
    return d;
  };

  const ensurePopover = (): ImpPopover => {
    if (popover) return popover;
    const p = doc.createElement('imp-popover') as ImpPopover;
    p.className = 'swarm-aux-popover';
    p.trigger = 'manual';
    p.dataset['passive'] = '';
    p.placement = 'top-start';
    const body = doc.createElement('div');
    body.className = 'swarm-aux-popover-body';
    p.appendChild(body);
    host.appendChild(p);
    popover = p;
    popBody = body;
    return p;
  };

  signal.addEventListener('abort', () => {
    clearTimers();
    if (popover) { popover.open = false; popover.remove(); popover = null; popBody = null; }
    stopImg();
    if (dialog) { dialog.open = false; dialog.remove(); dialog = null; dialogBody = null; }
  }, { once: true });

  return {
    openAux(ref, trigger) {
      clearTimers();
      if (popover) popover.open = false;
      lastTrigger = trigger ?? null;
      const d = ensureDialog();
      const body = dialogBody!;
      const imgSig = nextImgSig();
      body.replaceChildren();
      d.setAttribute('title', ref.title);
      if (!ref.resolved || !ref.doc) {
        d.description = `${ref.uri} · Not found in Store`;
        const p = Object.assign(doc.createElement('p'), {
          className: 'swarm-aux-missing',
          textContent: `The referenced item (${ref.id}) is not available in the current Store.`,
        });
        body.appendChild(p);
        d.show();
        return;
      }
      const kdoc = ref.doc;
      const meta = docMeta(kdoc);
      const descText = kdoc.summary ? `${meta} — ${kdoc.summary}` : meta;
      d.description = descText;

      if (kdoc.format === 'html') {
        body.appendChild(mountLazyEmbed(doc, signal, (api) => api.createSandboxedEmbedFrame(doc, 'html-inline', kdoc.body, kdoc.title, {
          onFrameChord: opts.onFrameChord,
          ...(opts.frameBridge ? { frameBridge: opts.frameBridge } : {}),
          signal,
        }, MAX_INLINE_FRAME_PX)));
      } else if (kdoc.format === 'image' && kdoc.blobId) {
        const img = Object.assign(doc.createElement('img'), {
          className: 'swarm-aux-image',
          alt: kdoc.title,
        });
        bindClientImage(img, '', opts.client, imgSig, kdoc.blobId);
        body.appendChild(img);
      } else if (kdoc.format === 'plot-json') {
        const pre = Object.assign(doc.createElement('pre'), { className: 'swarm-aux-pre', textContent: kdoc.body });
        body.appendChild(pre);
      } else if (kdoc.format === 'text') {
        body.appendChild(Object.assign(doc.createElement('pre'), { className: 'swarm-aux-pre', textContent: kdoc.body }));
      } else {
        defineMarkdown();
        const md = doc.createElement('imp-markdown') as ImpMarkdown;
        md.className = 'swarm-aux-md';
        md.src = kdoc.body || kdoc.summary;
        body.appendChild(md);
        queueMicrotask(() => { if (!signal.aborted) linkifyMarkdownMentions(md, auxLinkOpts); });
      }
      d.show();
      const descEl = d.querySelector<HTMLElement>('.imp-dialog-desc');
      if (descEl) setMentionText(descEl, descText, auxLinkOpts);
    },
    hoverAux(ref, anchor, entering) {
      clearTimers();
      if (!entering) {
        hideTimer = setTimeout(() => { if (popover) popover.open = false; }, 150);
        return;
      }
      if (isCoarseOnlyTouch(doc)) return;
      hoverTimer = setTimeout(() => {
        if (signal.aborted || !anchor.isConnected) return;
        const p = ensurePopover();
        const body = popBody!;
        body.replaceChildren();
        const title = Object.assign(doc.createElement('div'), { className: 'swarm-aux-pop-title', textContent: ref.title });
        const sub = Object.assign(doc.createElement('div'), { className: 'swarm-aux-pop-summary' });
        setMentionText(sub, ref.doc?.summary || (ref.resolved ? ref.doc?.kind ?? 'Document' : 'Not indexed in Store'), auxLinkOpts);
        body.append(title, sub);
        if (ref.doc) {
          const meta = Object.assign(doc.createElement('div'), { className: 'swarm-aux-pop-meta' });
          setMentionText(meta, docMeta(ref.doc), auxLinkOpts);
          body.appendChild(meta);
        }
        p.anchor = anchor;
        p.open = true;
      }, 220);
    },
    zoomImage(att, trigger) {
      clearTimers();
      lastTrigger = trigger ?? null;
      const d = ensureDialog();
      const body = dialogBody!;
      const imgSig = nextImgSig();
      body.replaceChildren();
      d.setAttribute('title', att.name);
      d.description = att.mime;
      const img = Object.assign(doc.createElement('img'), { className: 'swarm-aux-image', alt: att.name });
      bindClientImage(img, att.url, opts.client, imgSig, att.blobId);
      body.appendChild(img);
      d.show();
    },
    close,
  };
}

export function attachControlTooltip(doc: Document, host: HTMLElement, anchor: HTMLElement, text: string, chord?: string): ImpTooltip {
  const tip = doc.createElement('imp-tooltip') as ImpTooltip;
  tip.text = text;
  if (chord) tip.chord = chord;
  tip.anchor = anchor;
  tip.placement = 'bottom';
  host.appendChild(tip);
  return tip;
}
