// Editorial message renderer, nonced <imp-frame> sandbox host & aux:// reader dialog (WORKBENCH.md §§5.1-5.4).

import type { ImpClient } from '@imp/core/client.js';
import { formatDate } from '@imp/core/format.js';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';
import type { WidgetContext } from '@imp/core/widgets.js';
import { defineAvatar } from '@imp/components/avatar.js';
import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type ImpDialog } from '@imp/components/dialog.js';
import { DEFAULT_FRAME_CAPABILITIES, type FrameHostBridge, type ImpFrame } from '@imp/components/frame.js';
import { type IconName, type ImpIcon, defineIcon } from '@imp/components/icon.js';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown.js';
import { type ImpMessage, defineMessage } from '@imp/components/message.js';
import { attachMessageSelectScope } from '@imp/components/message_helpers.js';
import { type ImpPopover } from '@imp/components/popover.js';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers.js';
import { type ImpTooltip } from '@imp/components/tooltip.js';
import { computeFeedThreadUnread } from './feed_read.js';
import { acquireChannelReadStore, bindClientImage, markAttachmentOffline, markSummariesRead } from './history.js';
import {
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
  buildSandboxFramePayload,
  createMentionChip,
  extractAuxRefs,
  isSyntheticPrincipal,
  linkifyMarkdownMentions,
  normalizeMarkdownAuxLinks,
  parseRichMessageBody,
  resolveAuxRef,
  setMentionText,
  tokenizeSwarmInline,
  visibleAboutRefs,
} from './graph.js';
import { CHAT_MARK_READ_EVENT, type PluginChannelDescriptor, filterRepliesForRoot } from './channels.js';
import {
  type FormattedReplyBar,
  clampUnreadCount,
  escapeMessageAttr,
  formatReplyBarMeta,
  getUnreadMentions,
  isDirectSelfMention,
  sameCountMap,
  syncEntryMentionState,
  updateReplyBarEl,
} from './mentions.js';
import {
  type PersistedThreadReadState,
  THREAD_READ_STORAGE_KEY,
  acquireThreadReadStore,
} from './message_status.js';
export { type FormattedReplyBar, formatReplyBarMeta };
export * from './bus.js';

const KIND_ICON: Readonly<Record<KnowledgeKind, IconName>> = {
  doc: 'file', report: 'file', plot: 'gauge', dataset: 'folder', snapshot: 'eye',
  decision: 'check-circle', runbook: 'terminal', note: 'edit', artifact: 'link',
};

// Register side-effect components on load (tree-shake guard).
import '@imp/components/dialog.js';
import '@imp/components/frame.js';
import '@imp/components/popover.js';
import '@imp/components/tooltip.js';

function randomHex128(): string {
  const buf = new Uint8Array(16);
  globalThis.crypto.getRandomValues(buf);
  return Array.from(buf, (b) => b.toString(16).padStart(2, '0')).join('');
}

function ctEq(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

export interface FrameChordDetail {
  readonly chord: 'Mod+Shift+p' | 'Mod+Shift+f' | 'Escape';
  readonly frame: ImpFrame;
}

export interface MessageRenderHooks {
  readonly getKnowledge: () => ReadonlyMap<string, KnowledgeDoc>;
  readonly getUnreadReplies?: (messageId: string) => number;
  readonly getUnreadMentions?: (messageId: string) => number;
  readonly isUnreadMention?: (messageId: string) => boolean;
  readonly onOpenThread?: (messageId: string, intent: 'reply' | 'inspect', triggerEl: HTMLElement) => void;
  readonly onOpenProfile?: (raw: string, kind?: 'human' | 'agent' | 'system') => void;
  readonly onOpenAgent?: (handle: string) => void;
  readonly onOpenHuman?: (handle: string) => void;
  readonly getProfileContext?: () => ProfileResolveContext | undefined;
  readonly onFilter?: (query: string) => void;
  readonly onToggleAudit?: (clusterKey: string) => void;
  readonly onRetry?: (message: GraphMessage) => void;
  readonly onRestoreDraft?: (message: GraphMessage) => void;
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

export function makeIconEl(doc: Document, name: IconName, cls?: string): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('aria-hidden', 'true');
  if (cls) ic.className = cls;
  return ic;
}

interface FrameChordSlot {
  readonly token: string;
  readonly frameRef: WeakRef<ImpFrame>;
  readonly onChord: (detail: FrameChordDetail) => void;
}

const frameChordRouters = new WeakMap<AbortSignal, FrameChordSlot[]>();

/** Registers a frame on a single shared per-widget `window` `message` router, pruning detached/GC'd frames. */
function registerFrameChordSlot(
  win: Window,
  signal: AbortSignal,
  slot: FrameChordSlot,
): void {
  if (signal.aborted) return;
  let slots = frameChordRouters.get(signal);
  if (!slots) {
    slots = [];
    const active = slots;
    frameChordRouters.set(signal, active);
    const onMsg = (ev: MessageEvent): void => {
      if (ev.origin !== 'null' || active.length === 0) return;
      const d: unknown = ev.data;
      if (!d || typeof d !== 'object' || Array.isArray(d)) return;
      const rec = d as Record<string, unknown>;
      if (rec['v'] !== 1 || rec['type'] !== 'swarm.frame.chord' || typeof rec['token'] !== 'string') return;
      const chord = rec['chord'];
      if (chord !== 'Mod+Shift+p' && chord !== 'Mod+Shift+f' && chord !== 'Escape') return;
      const tok = rec['token'];
      for (let i = active.length - 1; i >= 0; i--) {
        const entry = active[i]!;
        const f = entry.frameRef.deref();
        if (!f) { active.splice(i, 1); continue; }
        if (!f.isConnected) { active.splice(i, 1); continue; }
        const iframe = f.querySelector('iframe');
        if (!iframe?.contentWindow || ev.source !== iframe.contentWindow) continue;
        if (ctEq(tok, entry.token)) {
          f.dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, detail: { chord } }));
          entry.onChord({ chord, frame: f });
        }
        return;
      }
    };
    win.addEventListener('message', onMsg, { signal });
    signal.addEventListener('abort', () => { active.length = 0; }, { once: true });
  } else if (slots.length >= 16) {
    const active = slots;
    queueMicrotask(() => {
      if (signal.aborted) return;
      for (let i = active.length - 1; i >= 0; i--) {
        const f = active[i]!.frameRef.deref();
        if (!f || !f.isConnected) active.splice(i, 1);
      }
    });
  }
  slots.push(slot);
}

/** Creates an isolated `<imp-frame>` (`capabilities: [], tainted: true`, `[48, 720]`, 1-paint theme sync & chord escape). */
export function createSandboxedEmbedFrame(
  doc: Document,
  kind: 'html-inline' | 'html-widget',
  rawHtml: string,
  title: string,
  hooks: Pick<MessageRenderHooks, 'onFrameChord' | 'frameBridge' | 'signal'>,
  maxHeight = MAX_INLINE_FRAME_PX,
): ImpFrame {
  const frame = doc.createElement('imp-frame') as ImpFrame;
  frame.className = 'swarm-embed-frame';
  frame.dataset['embedKind'] = kind;
  frame.title = title;
  frame.protocol = 'imp';
  frame.capabilities = DEFAULT_FRAME_CAPABILITIES;
  frame.maxHeight = maxHeight;
  if (hooks.frameBridge) frame.hostBridge = hooks.frameBridge;

  const win = doc.defaultView;
  const parentOrigin = win?.location?.origin && win.location.origin !== 'null' ? win.location.origin : '';
  const escapeToken = randomHex128();
  const payload = buildSandboxFramePayload(kind, rawHtml, { escapeToken, parentOrigin, maxHeight });

  if (win && parentOrigin) {
    registerFrameChordSlot(win, hooks.signal, {
      token: escapeToken,
      frameRef: new WeakRef(frame),
      onChord: hooks.onFrameChord,
    });
  }

  frame.srcHtml = payload.srcHtml;
  frame.srcModule = payload.srcModule;
  return frame;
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
    btn.addEventListener('pointerenter', () => hooks.onHoverAux(ref, btn, true), { signal: hooks.signal });
    btn.addEventListener('pointerleave', () => hooks.onHoverAux(ref, btn, false), { signal: hooks.signal });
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
  btn.addEventListener('pointerenter', () => hooks.onHoverAux(ref, btn, true), { signal: hooks.signal });
  btn.addEventListener('pointerleave', () => hooks.onHoverAux(ref, btn, false), { signal: hooks.signal });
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
      wrap.appendChild(createSandboxedEmbedFrame(doc, seg.kind, seg.html, seg.title, hooks));
    }
  }

  // Render cited `aux://` docs and non-message entity `about` refs when not repeated verbatim in prose.
  const kn = hooks.getKnowledge();
  const extraCites = msg.cites.filter((cid) => !msg.body.includes(`aux://${cid}`) && !msg.body.includes(`artifact://${cid}`));
  const aboutRefs = visibleAboutRefs(msg, kn);
  if (extraCites.length > 0 || aboutRefs.length > 0) {
    const refs = doc.createElement('div');
    refs.className = 'swarm-msg-refs';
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
        bindClientImage(
          img, att.url, hooks.client, hooks.signal, att.blobId,
          () => markAttachmentOffline(doc, btn, img, att.name),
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
  readonly mentionsSelf: boolean;
  readonly unreadMention: boolean;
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
): boolean {
  if (!hooks.onOpenThread || msg.pending || msg.status === 'failed') return true;
  const actions = article.querySelector<HTMLElement>('.swarm-entry-actions');
  if (!actions) return false;
  const doc = article.ownerDocument;
  if (msg.replyCount > 0) {
    article.dataset['hasReplies'] = 'true';
    let bar = actions.querySelector<HTMLElement>(':scope > .swarm-reply-bar');
    if (!bar) {
      actions.querySelector<HTMLElement>(':scope > .swarm-reply-action')?.remove();
      bar = createReplyBarEl(doc, article, msg.id, hooks);
      actions.appendChild(bar);
    }
    defineBadge();
    updateReplyBarEl(article, bar, msg, unreadCount, nowMs, mentionCount);
    return true;
  }
  delete article.dataset['hasReplies'];
  delete article.dataset['hasUnread'];
  delete article.dataset['hasMention'];
  actions.querySelector<HTMLElement>(':scope > .swarm-reply-bar')?.remove();
  if (!actions.querySelector(':scope > .swarm-reply-action')) {
    actions.appendChild(createReplyActionEl(doc, article, msg.id, hooks));
  }
  return true;
}

/** Patches a mounted feed `.swarm-entry` row's unread/mention reply badges in place (zero row remount). */
export function applyEntryReplyUnread(
  article: HTMLElement,
  unreadCount: number,
  nowMs = Date.now(),
  mentionCount = 0,
): boolean {
  const meta = mountedMessageMeta.get(article);
  if (!meta || meta.inThread) return false;
  const clamped = clampUnreadCount(unreadCount, meta.msg.replyCount);
  const clampedM = clampUnreadCount(mentionCount, clamped);
  if (meta.unreadCount === clamped && meta.mentionCount === clampedM) return false;
  const bar = article.querySelector<HTMLElement>('.swarm-reply-bar');
  if (!bar) {
    meta.unreadCount = 0;
    meta.mentionCount = 0;
    const had = 'hasUnread' in article.dataset || 'hasMention' in article.dataset;
    delete article.dataset['hasUnread'];
    delete article.dataset['hasMention'];
    return had;
  }
  meta.unreadCount = clamped;
  meta.mentionCount = clampedM;
  defineBadge();
  return updateReplyBarEl(article, bar, meta.msg, clamped, nowMs, clampedM);
}

/** Updates only mounted `.swarm-entry` rows referenced by `prev` or `next` unread reply maps. */
export function syncMountedFeedUnread(
  container: ParentNode,
  prev: ReadonlyMap<string, number>,
  next: ReadonlyMap<string, number>,
  nowMs = Date.now(),
): boolean {
  if (prev.size === 0 && next.size === 0) return false;
  const nextMentions = getUnreadMentions(next);
  let changed = false;
  const syncId = (id: string, count: number, mentions: number): void => {
    const article = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeMessageAttr(id)}"]`);
    if (article && applyEntryReplyUnread(article, count, nowMs, mentions)) changed = true;
  };
  for (const [id, count] of next) syncId(id, count, nextMentions.get(id) ?? 0);
  for (const id of prev.keys()) if (!next.has(id)) syncId(id, 0, 0);
  return changed;
}

/** Handle returned by `attachFeedThreadUnread` for `swarm.feed`. */
export interface FeedThreadUnreadHandle {
  readonly counts: ReadonlySignal<ReadonlyMap<string, number>>;
  readonly channelFloor: ReadonlySignal<number | null>;
  get(rootId: string): number;
  getMentions(rootId: string): number;
  markAll(): { readonly undo: () => void; readonly redo: () => void };
}

const EMPTY_THREAD_UNREAD: ReadonlyMap<string, number> = new Map();

/** Binds persisted per-thread read watermarks to `swarm.feed` and syncs mounted reply pills in place. */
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
  readonly getSeedWatermark: () => number | null;
  readonly now: () => number;
  readonly onChange: () => void;
}): FeedThreadUnreadHandle {
  const { ctx, feed, projection, activeChannel, registered, getSeedWatermark, now, onChange } = opts;
  const store = acquireThreadReadStore(opts.bus);
  const persisted = ctx.state.local<JsonValue>('persisted', THREAD_READ_STORAGE_KEY, null);
  store.bind(persisted, ctx.signal);
  let latest: ReadonlyMap<string, number> = EMPTY_THREAD_UNREAD;
  const counts = signal<ReadonlyMap<string, number>>(EMPTY_THREAD_UNREAD);
  const channelFloor = computed<number | null>(() => {
    void store.state.value;
    return store.channelFloor(activeChannel.value)?.s ?? null;
  });

  effect(() => {
    const { graph, completeness, selfId } = projection.value;
    const ch = activeChannel.value;
    const reg = registered.value;
    const storeId = ctx.state.sync?.peek().storeId ?? 'default';
    const seedWm = getSeedWatermark();
    store.seed({
      storeId,
      messagesById: graph.messagesById,
      headSeq: graph.headSeq,
      complete: completeness === 'complete',
      watermark: seedWm,
    });
    const st = store.state.value;
    const pinned = store.pinnedThread.value;
    const prev = latest;
    latest = (st !== null || seedWm !== null)
      ? computeFeedThreadUnread(graph, store, seedWm, pinned, selfId, (r) => filterRepliesForRoot(ch, r, reg), ch)
      : EMPTY_THREAD_UNREAD;
    if (!sameCountMap(prev, latest) || !sameCountMap(getUnreadMentions(prev), getUnreadMentions(latest))) {
      counts.value = latest;
    }
    if (syncMountedFeedUnread(feed, prev, latest, now())) onChange();
  }, { signal: ctx.signal, owner: ctx.owner });

  const chStore = acquireChannelReadStore(opts.bus);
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
    if (store.state.peek() !== null || projection.peek().completeness === 'complete') markAll();
  }, { signal: ctx.signal });

  return {
    counts,
    channelFloor,
    get: (rootId) => latest.get(rootId) ?? 0,
    getMentions: (rootId) => getUnreadMentions(latest).get(rootId) ?? 0,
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
    if (x.url !== y.url || x.mime !== y.mime || x.name !== y.name || x.width !== y.width || x.height !== y.height) return false;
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

/** Patches an existing message row in place when only `body`/`status`/reply summary changed (preserving DOM & selection). */
function tryPatchMessageRow(
  prev: HTMLElement,
  nextMeta: MountedMessageMeta,
  hooks: MessageRenderHooks,
  nowMs: number,
): boolean {
  const pm = mountedMessageMeta.get(prev);
  if (!pm) return false;
  const a = pm.msg, b = nextMeta.msg;
  const bodySame = a.body === b.body && a.status === b.status;
  if ((pm.hasEmbed || nextMeta.hasEmbed) && !bodySame) return false;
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
    || a.createdAt !== b.createdAt
    || a.pending !== b.pending
    || a.tainted !== b.tainted
    || a.status === 'failed'
    || b.status === 'failed'
    || !sameList(a.cites, b.cites)
    || !sameList(pm.visibleAbout, nextMeta.visibleAbout)
    || !sameAtts(a.attachments, b.attachments)
  ) return false;

  const replyChanged = !nextMeta.inThread && (
    a.replyCount !== b.replyCount
    || a.lastReplyAt !== b.lastReplyAt
    || pm.unreadCount !== nextMeta.unreadCount
    || pm.mentionCount !== nextMeta.mentionCount
    || !sameList(a.replyAuthors, b.replyAuthors)
  );
  if (replyChanged && !syncEntryReplyControl(prev, b, nextMeta.unreadCount, nextMeta.mentionCount, nowMs, hooks)) return false;
  syncEntryMentionState(prev, nextMeta.mentionsSelf, nextMeta.unreadMention, b.author);
  if (bodySame) {
    mountedMessageMeta.set(prev, nextMeta);
    return true;
  }

  if (!nextMeta.compact && !nextMeta.hasSpecial) {
    const im = prev.querySelector(':scope > imp-message') as ImpMessage | null;
    if (!im) return false;
    prev.dataset['status'] = b.status;
    im.status = b.status;
    if (im.body !== b.body) im.body = b.body;
    mountedMessageMeta.set(prev, nextMeta);
    return true;
  }

  const md = prev.querySelector('.swarm-msg-md') as ImpMarkdown | null;
  if (!md) return false;
  if (!nextMeta.compact) {
    const im = prev.querySelector(':scope > imp-message') as ImpMessage | null;
    if (!im) return false;
    im.status = b.status;
  }
  prev.dataset['status'] = b.status;
  const nextStreaming = b.status === 'streaming';
  const streamingChanged = md.streaming !== nextStreaming;
  md.streaming = nextStreaming;
  const src = normalizeMarkdownAuxLinks(b.body);
  const srcChanged = md.src !== src;
  if (srcChanged) md.src = src;
  if (srcChanged || streamingChanged) queueEnhance(md, src, hooks, new Set());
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
    const txt = Object.assign(doc.createElement('span'), { className: 'swarm-audit-text' });
    setMentionText(txt, isCluster ? `${row.messages.length} system updates — ${msg.body}` : msg.body, hooks);
    if (isCluster) {
      el.dataset['auditCluster'] = row.key;
      el.setAttribute('aria-expanded', row.expanded ? 'true' : 'false');
      el.appendChild(makeIconEl(doc, 'more-horizontal', 'swarm-audit-icon'));
      bindButtonRole(el, () => hooks.onToggleAudit?.(row.key), false, hooks.signal);
    } else {
      el.dataset['messageId'] = msg.id;
    }
    el.append(txt, Object.assign(doc.createElement('time'), {
      className: 'swarm-audit-time',
      dateTime: new Date(msg.createdAt).toISOString(),
      textContent: formatDate(msg.createdAt, { style: 'time' }),
    }));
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
  const unreadCount = !opts.inThread ? clampUnreadCount(hooks.getUnreadReplies?.(msg.id), msg.replyCount) : 0;
  const mentionCount = unreadCount > 0 ? clampUnreadCount(hooks.getUnreadMentions?.(msg.id), unreadCount) : 0;
  const selfId = msg.mentions.length > 0 ? hooks.getProfileContext?.()?.selfId : undefined;
  const mentionsSelf = Boolean(selfId) && isDirectSelfMention(msg, selfId!);
  const unreadMention = mentionsSelf && Boolean(hooks.isUnreadMention?.(msg.id));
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
    mentionsSelf,
    unreadMention,
  };
  if (opts.prev && tryPatchMessageRow(opts.prev, meta, hooks, nowMs)) {
    return opts.prev;
  }

  const article = doc.createElement('article');
  article.className = 'swarm-entry';
  article.dataset['messageId'] = msg.id;
  article.dataset['author'] = msg.author;
  article.dataset['authorKind'] = msg.authorKind;
  article.dataset['status'] = msg.status;
  if (row.compact) article.dataset['compact'] = 'true';
  if (row.isRoot) article.dataset['threadRoot'] = 'true';
  if (msg.pending) article.dataset['pending'] = 'true';
  if (msg.tainted) article.dataset['tainted'] = 'true';
  if (mentionsSelf) syncEntryMentionState(article, true, unreadMention, msg.author);
  mountedMessageMeta.set(article, meta);

  let impMsg: ImpMessage | null = null;
  if (!row.compact) {
    // Full editorial entry composed directly over `<imp-message>` (zero duplicate message chrome).
    const im = doc.createElement('imp-message') as ImpMessage;
    impMsg = im;
    im.className = 'swarm-imp-message';
    const realAuthor = msg.authorKind !== 'system' && !isSyntheticPrincipal(msg.author);
    im.author = msg.author;
    if (realAuthor && msg.authorKind === 'agent') im.authorBadge = 'Agent';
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
    im.addEventListener('imp-retry', () => { if (!hooks.signal.aborted) hooks.onRetry?.(msg); });
    im.addEventListener('imp-reply', () => { if (!hooks.signal.aborted) hooks.onOpenThread?.(msg.id, 'reply', article); });
    if (hooks.onOpenProfile && realAuthor) {
      im.authorInteractive = true;
      im.addEventListener('imp-action', (ev) => {
        if ((ev as CustomEvent<{ id?: string }>).detail?.id !== 'author') return;
        ev.stopPropagation();
        if (!hooks.signal.aborted) hooks.onOpenProfile?.(msg.author, msg.authorKind);
      });
    }
    // Stamp full local timestamp lazily on hover/focus so 50k virtual scroll avoids eager Intl formatting per row.
    const stampFullTs = (): void => {
      if (!im.hasAttribute('data-full-time')) im.setAttribute('data-full-time', formatDate(msg.createdAt, { style: 'long' }));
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
      if (!gutter.title) gutter.title = formatDate(msg.createdAt, { style: 'long' });
    }, { once: true });
    const body = renderRichBody(doc, msg, hooks);
    body.dataset['impSelectScope'] = '';
    attachMessageSelectScope(doc, hooks.signal);
    if (msg.pending) {
      const pb = doc.createElement('imp-badge') as ImpBadge;
      pb.variant = 'soft'; pb.size = 'sm'; pb.tone = 'neutral'; pb.dataset['part'] = 'pending-badge';
      pb.textContent = 'Queued';
      body.appendChild(pb);
    }
    article.append(gutter, body);
  }

  // Failed delivery recovery strip (1-tap Retry + Restore draft, 0 lost prose).
  if (msg.status === 'failed') {
    const failBar = doc.createElement('div');
    failBar.className = 'swarm-fail-bar';
    failBar.dataset['part'] = 'fail-bar';
    const reason = Object.assign(doc.createElement('span'), {
      className: 'swarm-fail-text',
      textContent: msg.errorMessage ? `Failed · ${msg.errorMessage}` : 'Failed to send',
    });
    const retryBtn = doc.createElement('imp-button') as ImpButton;
    retryBtn.variant = 'outline'; retryBtn.size = 'sm'; retryBtn.tone = 'danger';
    retryBtn.dataset['action'] = 'retry';
    retryBtn.textContent = 'Retry';
    retryBtn.addEventListener('click', (ev) => { ev.stopPropagation(); hooks.onRetry?.(msg); }, { signal: hooks.signal });
    const restoreBtn = doc.createElement('imp-button') as ImpButton;
    restoreBtn.variant = 'ghost'; restoreBtn.size = 'sm';
    restoreBtn.dataset['action'] = 'restore-draft';
    restoreBtn.textContent = 'Restore draft';
    restoreBtn.addEventListener('click', (ev) => { ev.stopPropagation(); hooks.onRestoreDraft?.(msg); }, { signal: hooks.signal });
    failBar.append(reason, retryBtn, restoreBtn);
    article.appendChild(failBar);
  }

  // Optional reply thread affordance (top-level Omni-Chat messages only):
  // single inline pill showing `N replies` when replied, or the chat-bubble starter at 0 replies.
  if (!opts.inThread && hooks.onOpenThread && !msg.pending && msg.status !== 'failed') {
    article.dataset['hasActions'] = 'true';
    const actions = doc.createElement('div');
    actions.className = 'swarm-entry-actions';
    if (msg.replyCount > 0) {
      article.dataset['hasReplies'] = 'true';
      const bar = createReplyBarEl(doc, article, msg.id, hooks);
      updateReplyBarEl(article, bar, msg, unreadCount, nowMs, mentionCount);
      actions.appendChild(bar);
    } else {
      actions.appendChild(createReplyActionEl(doc, article, msg.id, hooks));
    }

    if (impMsg) {
      actions.dataset['slot'] = 'actions';
      impMsg.appendChild(actions);
    } else {
      article.appendChild(actions);
    }
  }

  return article;
}

export interface AuxOverlayController {
  openAux(ref: ResolvedAuxRef, trigger?: HTMLElement | null): void;
  hoverAux(ref: ResolvedAuxRef, anchor: HTMLElement, entering: boolean): void;
  zoomImage(att: MessageAttachment, trigger?: HTMLElement | null): void;
  close(): void;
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
  const close = (): void => {
    clearTimers();
    if (popover) popover.open = false;
    if (dialog?.open) dialog.close('programmatic');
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
        body.appendChild(createSandboxedEmbedFrame(doc, 'html-inline', kdoc.body, kdoc.title, {
          onFrameChord: opts.onFrameChord,
          ...(opts.frameBridge ? { frameBridge: opts.frameBridge } : {}),
          signal,
        }, MAX_INLINE_FRAME_PX));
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
