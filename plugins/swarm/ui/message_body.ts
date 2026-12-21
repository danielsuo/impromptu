// Editorial message renderer, nonced <imp-frame> sandbox host & aux:// reader dialog (WORKBENCH.md §§5.1-5.4).

import { formatDate, formatRelativeTime } from '@imp/core/format.js';
import { type ReadonlySignal, effect } from '@imp/core/reactive.js';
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
import { type ImpPopover } from '@imp/components/popover.js';
import { type ImpTooltip } from '@imp/components/tooltip.js';
import {
  type GraphMessage,
  type KnowledgeDoc,
  type KnowledgeKind,
  MAX_INLINE_FRAME_PX,
  type MessageAttachment,
  type ResolvedAuxRef,
  type StoreGraphProjection,
  type StreamRow,
  buildSandboxFramePayload,
  extractAuxRefs,
  maskCodeSpans,
  parseRichMessageBody,
  resolveAuxRef,
  tokenizeSwarmInline,
  visibleAboutRefs,
} from './graph.js';
import { CHAT_MARK_READ_EVENT, type PluginChannelDescriptor, filterRepliesForRoot, formatUnreadCount } from './channels.js';
import {
  type PersistedThreadReadState,
  THREAD_READ_STORAGE_KEY,
  acquireThreadReadStore,
  countUnreadThreadReplies,
} from './message_status.js';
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
  readonly onOpenThread?: (messageId: string, intent: 'reply' | 'inspect', triggerEl: HTMLElement) => void;
  readonly onFilter?: (query: string) => void;
  readonly onToggleAudit?: (clusterKey: string) => void;
  readonly onRetry?: (message: GraphMessage) => void;
  readonly onRestoreDraft?: (message: GraphMessage) => void;
  readonly onOpenAux: (ref: ResolvedAuxRef, triggerEl: HTMLElement) => void;
  readonly onHoverAux: (ref: ResolvedAuxRef, anchor: HTMLElement, entering: boolean) => void;
  readonly onZoomImage: (att: MessageAttachment, triggerEl: HTMLElement) => void;
  readonly onFrameChord: (detail: FrameChordDetail) => void;
  readonly frameBridge?: FrameHostBridge;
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
        const pill = doc.createElement('button');
        pill.type = 'button';
        pill.className = 'swarm-mention-chip';
        pill.dataset['mention'] = tok.target;
        if (tok.isRole) pill.dataset['role'] = 'true';
        pill.textContent = tok.handle;
        pill.setAttribute('aria-label', `Filter messages mentioning ${tok.handle}`);
        if (hooks.onFilter) {
          const onFilter = hooks.onFilter;
          pill.addEventListener('click', (ev) => { ev.stopPropagation(); onFilter(tok.handle); }, { signal: hooks.signal });
        }
        frag.appendChild(pill);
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

/** Pre-rewrites `[label](aux://id)` links into bare `aux://id` outside fenced/inline code so `<imp-markdown>` passes them cleanly to chip hydration. */
export function normalizeMarkdownAuxLinks(mdText: string): string {
  const low = mdText.toLowerCase();
  if (!low.includes('](aux://') && !low.includes('](artifact://')) return mdText;
  const masked = maskCodeSpans(mdText);
  const re = /\[([^\]\n]{1,160})\]\((aux|artifact):\/\/([a-z0-9][a-z0-9._-]{0,63})\)/gi;
  let out = '';
  let cursor = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(masked)) !== null) {
    out += `${mdText.slice(cursor, m.index)}${m[2]!.toLowerCase()}://${m[3]!}`;
    cursor = m.index + m[0].length;
  }
  return cursor === 0 ? mdText : `${out}${mdText.slice(cursor)}`;
}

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
        const img = Object.assign(doc.createElement('img'), {
          src: att.url, alt: att.name, width: w, height: h, loading: 'lazy' as const, decoding: 'async' as const,
        });
        btn.appendChild(img);
        btn.addEventListener('click', (ev) => { ev.stopPropagation(); hooks.onZoomImage(att, btn); }, { signal: hooks.signal });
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
}

const EMPTY_ABOUT: readonly string[] = Object.freeze([]);
const mountedMessageMeta = new WeakMap<HTMLElement, MountedMessageMeta>();

/** Formatted display & accessibility copy for a feed message's inline thread reply pill. */
export interface FormattedReplyBar {
  readonly count: number;
  readonly unread: number;
  readonly countLabel: string;
  readonly badgeText: string;
  readonly ariaLabel: string;
  readonly title: string;
}

/** Formats total vs. unread reply counts for `.swarm-reply-bar` (clamping `unread` to `[0, replyCount]`). */
export function formatReplyBarMeta(
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
): FormattedReplyBar {
  const count = Number.isFinite(msg.replyCount) && msg.replyCount > 0 ? Math.floor(msg.replyCount) : 0;
  const unread = count > 0 && Number.isFinite(unreadCount) && unreadCount > 0
    ? Math.min(count, Math.floor(unreadCount))
    : 0;
  const countLabel = count === 1 ? '1 reply' : `${count} replies`;
  const badgeText = unread > 0 ? `${formatUnreadCount(unread)} new` : '';
  const lastRel = msg.lastReplyAt !== null
    ? formatRelativeTime(msg.lastReplyAt, { now: nowMs, style: 'short' })
    : '';
  const metaParts = [
    ...(unread > 0 ? [`${unread} unread`] : []),
    ...(msg.replyAuthors.length > 0 ? [`from ${msg.replyAuthors.slice(0, 3).join(', ')}`] : []),
    ...(lastRel ? [`last reply ${lastRel}`] : []),
  ];
  return {
    count,
    unread,
    countLabel,
    badgeText,
    ariaLabel: metaParts.length > 0 ? `Open thread, ${countLabel}, ${metaParts.join(', ')}` : `Open thread, ${countLabel}`,
    title: metaParts.length > 0 ? `${countLabel} · ${metaParts.join(' · ')}` : '',
  };
}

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

function updateReplyBarEl(
  article: HTMLElement,
  bar: HTMLElement,
  msg: Pick<GraphMessage, 'replyCount' | 'replyAuthors' | 'lastReplyAt'>,
  unreadCount: number,
  nowMs: number,
): boolean {
  const fmt = formatReplyBarMeta(msg, unreadCount, nowMs);
  let changed = false;
  const countStr = String(fmt.count);
  const unreadStr = String(fmt.unread);
  if (bar.dataset['replyCount'] !== countStr) { bar.dataset['replyCount'] = countStr; changed = true; }
  if (bar.dataset['unreadCount'] !== unreadStr) { bar.dataset['unreadCount'] = unreadStr; changed = true; }
  if (fmt.unread > 0) {
    if (article.dataset['hasUnread'] !== 'true') { article.dataset['hasUnread'] = 'true'; changed = true; }
    if (bar.dataset['hasUnread'] !== 'true') { bar.dataset['hasUnread'] = 'true'; changed = true; }
  } else {
    if ('hasUnread' in article.dataset) { delete article.dataset['hasUnread']; changed = true; }
    if ('hasUnread' in bar.dataset) { delete bar.dataset['hasUnread']; changed = true; }
  }
  const countSpan = bar.querySelector<HTMLElement>(':scope > .swarm-reply-count');
  if (countSpan && countSpan.textContent !== fmt.countLabel) {
    countSpan.textContent = fmt.countLabel;
    changed = true;
  }
  let badge = bar.querySelector<ImpBadge>(':scope > .swarm-reply-unread');
  if (fmt.unread > 0) {
    if (!badge) {
      defineBadge();
      badge = bar.ownerDocument.createElement('imp-badge') as ImpBadge;
      badge.className = 'swarm-reply-unread';
      badge.tone = 'accent';
      badge.variant = 'solid';
      badge.size = 'sm';
      badge.dataset['part'] = 'reply-unread';
      badge.setAttribute('aria-hidden', 'true');
      bar.append(bar.ownerDocument.createTextNode(' '), badge);
      changed = true;
    }
    if (badge.textContent !== fmt.badgeText) { badge.textContent = fmt.badgeText; changed = true; }
    if (badge.hidden) { badge.hidden = false; changed = true; }
  } else if (badge) {
    if (!badge.hidden) { badge.hidden = true; changed = true; }
    if (badge.textContent !== '') { badge.textContent = ''; changed = true; }
  }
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

function syncEntryReplyControl(
  article: HTMLElement,
  msg: GraphMessage,
  unreadCount: number,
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
    updateReplyBarEl(article, bar, msg, unreadCount, nowMs);
    return true;
  }
  delete article.dataset['hasReplies'];
  delete article.dataset['hasUnread'];
  actions.querySelector<HTMLElement>(':scope > .swarm-reply-bar')?.remove();
  if (!actions.querySelector(':scope > .swarm-reply-action')) {
    actions.appendChild(createReplyActionEl(doc, article, msg.id, hooks));
  }
  return true;
}

/** Patches a mounted feed `.swarm-entry` row's unread reply badge/labels in place (zero row remount). */
export function applyEntryReplyUnread(article: HTMLElement, unreadCount: number, nowMs = Date.now()): boolean {
  const meta = mountedMessageMeta.get(article);
  if (!meta || meta.inThread) return false;
  const clamped = meta.msg.replyCount > 0 && Number.isFinite(unreadCount) && unreadCount > 0
    ? Math.min(meta.msg.replyCount, Math.floor(unreadCount))
    : 0;
  if (meta.unreadCount === clamped) return false;
  const bar = article.querySelector<HTMLElement>('.swarm-reply-bar');
  if (!bar) {
    meta.unreadCount = 0;
    if ('hasUnread' in article.dataset) { delete article.dataset['hasUnread']; return true; }
    return false;
  }
  meta.unreadCount = clamped;
  return updateReplyBarEl(article, bar, meta.msg, clamped, nowMs);
}

function escapeMsgAttr(raw: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
    ? CSS.escape(raw)
    : raw.replace(/["\\]/g, '\\$&');
}

/** Updates only mounted `.swarm-entry` rows referenced by `prev` or `next` unread reply maps. */
export function syncMountedFeedUnread(
  container: ParentNode,
  prev: ReadonlyMap<string, number>,
  next: ReadonlyMap<string, number>,
  nowMs = Date.now(),
): boolean {
  if (prev.size === 0 && next.size === 0) return false;
  let changed = false;
  const syncId = (id: string, count: number): void => {
    const article = container.querySelector<HTMLElement>(`article.swarm-entry[data-message-id="${escapeMsgAttr(id)}"]`);
    if (article && applyEntryReplyUnread(article, count, nowMs)) changed = true;
  };
  for (const [id, count] of next) syncId(id, count);
  for (const id of prev.keys()) if (!next.has(id)) syncId(id, 0);
  return changed;
}

/** Handle returned by `attachFeedThreadUnread` for `swarm.feed`. */
export interface FeedThreadUnreadHandle {
  get(rootId: string): number;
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
    let next: Map<string, number> | null = null;
    if ((st !== null || seedWm !== null) && graph.repliesByRoot.size > 0) {
      for (const [rootId, rawReplies] of graph.repliesByRoot) {
        if (rootId === pinned || rawReplies.length === 0) continue;
        const replies = filterRepliesForRoot(ch, rawReplies, reg);
        const n = countUnreadThreadReplies(replies, store.cursorFor(rootId, seedWm), selfId);
        if (n > 0) {
          if (!next) next = new Map<string, number>();
          next.set(rootId, n);
        }
      }
    }
    const prev = latest;
    latest = next ?? EMPTY_THREAD_UNREAD;
    if (syncMountedFeedUnread(feed, prev, latest, now())) onChange();
  }, { signal: ctx.signal, owner: ctx.owner });

  const markAll = (): { readonly undo: () => void; readonly redo: () => void } => {
    const { graph } = projection.peek();
    const storeId = ctx.state.sync?.peek().storeId ?? 'default';
    const prev: PersistedThreadReadState | null = store.markAllRead(graph.messagesById, graph.headSeq, storeId);
    const after: PersistedThreadReadState | null = store.state.peek();
    return {
      undo: () => store.restore(prev),
      redo: () => store.restore(after),
    };
  };

  const doc = (feed as Partial<Node>).ownerDocument;
  doc?.addEventListener?.(CHAT_MARK_READ_EVENT, (ev) => {
    const d = (ev as CustomEvent<{ readonly view?: string } | null>).detail;
    if (ctx.signal.aborted || (d?.view && d.view !== 'chat')) return;
    if (store.state.peek() !== null || projection.peek().completeness === 'complete') markAll();
  }, { signal: ctx.signal });

  return {
    get: (rootId) => latest.get(rootId) ?? 0,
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
    || !sameList(a.replyAuthors, b.replyAuthors)
  );
  if (replyChanged && !syncEntryReplyControl(prev, b, nextMeta.unreadCount, nowMs, hooks)) return false;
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

  if (row.kind === 'audit-cluster') {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'swarm-audit-row swarm-audit-cluster';
    btn.dataset['auditCluster'] = row.key;
    btn.setAttribute('aria-expanded', row.expanded ? 'true' : 'false');
    const latest = row.messages[row.messages.length - 1]!;
    btn.append(
      makeIconEl(doc, 'more-horizontal', 'swarm-audit-icon'),
      Object.assign(doc.createElement('span'), {
        className: 'swarm-audit-text',
        textContent: `${row.messages.length} system updates — ${latest.body}`,
      }),
      Object.assign(doc.createElement('time'), {
        className: 'swarm-audit-time',
        dateTime: new Date(latest.createdAt).toISOString(),
        textContent: formatDate(latest.createdAt, { style: 'time' }),
      }),
    );
    if (hooks.onToggleAudit) {
      const toggle = hooks.onToggleAudit;
      btn.addEventListener('click', () => toggle(row.key), { signal: hooks.signal });
    }
    return btn;
  }

  if (row.kind === 'audit') {
    const el = doc.createElement('div');
    el.className = 'swarm-audit-row';
    el.dataset['messageId'] = row.message.id;
    el.append(
      Object.assign(doc.createElement('span'), { className: 'swarm-audit-text', textContent: row.message.body }),
      Object.assign(doc.createElement('time'), {
        className: 'swarm-audit-time',
        dateTime: new Date(row.message.createdAt).toISOString(),
        textContent: formatDate(row.message.createdAt, { style: 'time' }),
      }),
    );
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
  const rawUnread = !opts.inThread && msg.replyCount > 0 ? (hooks.getUnreadReplies?.(msg.id) ?? 0) : 0;
  const unreadCount = Number.isFinite(rawUnread) && rawUnread > 0 ? Math.min(msg.replyCount, Math.floor(rawUnread)) : 0;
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
  mountedMessageMeta.set(article, meta);

  let impMsg: ImpMessage | null = null;
  if (!row.compact) {
    // Full editorial entry composed directly over `<imp-message>` (zero duplicate message chrome).
    const im = doc.createElement('imp-message') as ImpMessage;
    impMsg = im;
    im.className = 'swarm-imp-message';
    im.author = msg.author;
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
      updateReplyBarEl(article, bar, msg, unreadCount, nowMs);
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
    readonly frameBridge?: FrameHostBridge;
  },
): AuxOverlayController {
  const doc = host.ownerDocument;
  let dialog: ImpDialog | null = null;
  let dialogBody: HTMLDivElement | null = null;
  let popover: ImpPopover | null = null;
  let popBody: HTMLDivElement | null = null;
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
    d.appendChild(body);
    d.addEventListener('imp-close', () => {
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
    if (dialog) { dialog.open = false; dialog.remove(); dialog = null; dialogBody = null; }
  }, { once: true });

  return {
    openAux(ref, trigger) {
      clearTimers();
      if (popover) popover.open = false;
      lastTrigger = trigger ?? null;
      const d = ensureDialog();
      const body = dialogBody!;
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
      const meta = [kdoc.kind, kdoc.author ? `@${kdoc.author}` : '', `v${kdoc.version}`].filter(Boolean).join(' · ');
      d.description = kdoc.summary ? `${meta} — ${kdoc.summary}` : meta;

      if (kdoc.format === 'html') {
        body.appendChild(createSandboxedEmbedFrame(doc, 'html-inline', kdoc.body, kdoc.title, {
          onFrameChord: opts.onFrameChord,
          ...(opts.frameBridge ? { frameBridge: opts.frameBridge } : {}),
          signal,
        }, MAX_INLINE_FRAME_PX));
      } else if (kdoc.format === 'image' && kdoc.blobId) {
        const img = Object.assign(doc.createElement('img'), {
          className: 'swarm-aux-image',
          src: `/api/blobs/${encodeURIComponent(kdoc.blobId)}`,
          alt: kdoc.title,
        });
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
      }
      d.show();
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
        const sub = Object.assign(doc.createElement('div'), {
          className: 'swarm-aux-pop-summary',
          textContent: ref.doc?.summary || (ref.resolved ? ref.doc?.kind ?? 'Document' : 'Not indexed in Store'),
        });
        body.append(title, sub);
        if (ref.doc) {
          const meta = Object.assign(doc.createElement('div'), {
            className: 'swarm-aux-pop-meta',
            textContent: [ref.doc.kind, `@${ref.doc.author}`, `v${ref.doc.version}`].join(' · '),
          });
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
      body.replaceChildren();
      d.setAttribute('title', att.name);
      d.description = att.mime;
      body.appendChild(Object.assign(doc.createElement('img'), { className: 'swarm-aux-image', src: att.url, alt: att.name }));
      d.show();
    },
    close() {
      clearTimers();
      if (popover) popover.open = false;
      if (dialog?.open) dialog.close('programmatic');
    },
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
