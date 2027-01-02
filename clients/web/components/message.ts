// <imp-message> — Editorial stream & reply entry w/ 0-reparent slots, 0px action bar & provenance cues (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { MISSING_VALUE, formatCount, formatDate } from '../core/format';
import { attachPress } from '../core/press';
import { type ImpAvatar, defineAvatar } from './avatar';
import { type ImpBadge, defineBadge } from './badge';
import { type IconName, defineIcon } from './icon';
import { type ImpMarkdown, defineMarkdown } from './markdown';
import {
  attachMessageSelectScope,
  displayMessageAuthor,
  resolveMessageAuthorProfile,
  syncMessageAuthor,
  watchDocumentAuthorProfiles,
} from './message_helpers';
import { emitImp, makeEl, makeIcon, upgradeProps } from './omnibox';

export type MessageStatus = 'sending' | 'sent' | 'streaming' | 'failed' | 'edited';
export type MessageTimestamp = string | number | Date;
const STATUSES = new Set<string>(['sending', 'sent', 'streaming', 'failed', 'edited']);

export interface MessageTimeOptions {
  readonly now?: number;
  readonly locale?: string;
  readonly tz?: 'local' | 'utc' | string;
}

export function normalizeMessageTime(
  raw: MessageTimestamp | null | undefined,
  opts?: MessageTimeOptions,
): { readonly iso: string; readonly label: string } {
  if (raw === null || raw === undefined || raw === '') return { iso: '', label: '' };
  let d: Date | null = null;
  if (raw instanceof Date) d = Number.isFinite(raw.getTime()) ? raw : null;
  else if (typeof raw === 'number') d = Number.isFinite(raw) ? new Date(raw) : null;
  else {
    const t = raw.trim();
    if (!t) return { iso: '', label: '' };
    const n = /^-?\d+(?:\.\d+)?$/.test(t) ? Number(t) : Number.NaN, p = new Date(Number.isFinite(n) ? n : t);
    if (!Number.isFinite(p.getTime())) return { iso: '', label: t };
    d = p;
  }
  return d && Number.isFinite(d.getTime())
    ? { iso: d.toISOString(), label: formatDate(d, { ...opts, style: 'message' }) }
    : { iso: '', label: '' };
}

function makeBadge(doc: Document, part: string, tone: 'neutral' | 'warn' | 'danger', text: string, icon?: IconName): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.tone = tone; b.variant = 'soft'; b.size = 'sm'; b.dataset['part'] = part; b.hidden = true;
  if (icon) b.append(makeIcon(doc, icon), doc.createTextNode(text));
  else if (text) b.textContent = text;
  return b;
}

export class ImpMessage extends HTMLElement {
  static readonly observedAttributes = ['author', 'author-badge', 'author-interactive', 'avatar', 'timestamp', 'status', 'pending', 'tainted', 'reply-count', 'body'] as const;
  private _tsProp: MessageTimestamp | null = null; private _bodyProp: string | null = null;
  private _ac: AbortController | null = null; private _drivable: DrivableHandle | null = null;
  private _av: ImpAvatar | null = null; private _head: HTMLDivElement | null = null; private _timeIso = ''; private _timeStamped = false;
  private _authorEl: HTMLElement | null = null; private _authorB: ImpBadge | null = null; private _timeEl: HTMLTimeElement | null = null;
  private _editedEl: HTMLSpanElement | null = null; private _streamEl: HTMLSpanElement | null = null;
  private _pendingB: ImpBadge | null = null; private _taintedB: ImpBadge | null = null; private _failedB: ImpBadge | null = null;
  private _md: ImpMarkdown | null = null; private _foot: HTMLDivElement | null = null;
  private _retryBtn: HTMLButtonElement | null = null; private _replyBtn: HTMLButtonElement | null = null;
  private _replyLbl: HTMLSpanElement | null = null;

  get author(): string { return this.getAttribute('author') ?? ''; }
  set author(v: string) { if (v) this.setAttribute('author', v); else this.removeAttribute('author'); }
  get authorBadge(): string { return this.getAttribute('author-badge') ?? ''; }
  set authorBadge(v: string) { const t = typeof v === 'string' ? v.trim() : ''; if (t) this.setAttribute('author-badge', t); else this.removeAttribute('author-badge'); }
  get authorInteractive(): boolean { return this.hasAttribute('author-interactive'); }
  set authorInteractive(v: boolean) { this.toggleAttribute('author-interactive', Boolean(v)); }
  get avatar(): string { return this.getAttribute('avatar') ?? ''; }
  set avatar(v: string) { if (v) this.setAttribute('avatar', v); else this.removeAttribute('avatar'); }
  get timestamp(): MessageTimestamp { return this._tsProp ?? (this.getAttribute('timestamp') ?? ''); }
  set timestamp(v: MessageTimestamp) {
    this._tsProp = v ?? null;
    if (typeof v === 'string') { const cur = this.getAttribute('timestamp'); if (v) this.setAttribute('timestamp', v); else this.removeAttribute('timestamp'); if ((v || null) === cur && this._ac) { this._sync(); this._drivable?.bumpEpoch(); } }
    else if (this._ac) { this._sync(); this._drivable?.bumpEpoch(); }
  }
  get status(): MessageStatus { const v = this.getAttribute('status'); return v && STATUSES.has(v) ? (v as MessageStatus) : 'sent'; }
  set status(v: MessageStatus) { this.setAttribute('status', STATUSES.has(v) ? v : 'sent'); }
  get pending(): boolean { return this.hasAttribute('pending'); }
  set pending(v: boolean) { this.toggleAttribute('pending', Boolean(v)); }
  get tainted(): boolean { return this.hasAttribute('tainted'); }
  set tainted(v: boolean) { this.toggleAttribute('tainted', Boolean(v)); }
  get replyCount(): number { const n = Number(this.getAttribute('reply-count') ?? '0'); return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0; }
  set replyCount(v: number) { const n = Number.isFinite(v) && v > 0 ? Math.floor(v) : 0; if (n > 0) this.setAttribute('reply-count', String(n)); else this.removeAttribute('reply-count'); }
  get body(): string { return this._bodyProp ?? (this.getAttribute('body') ?? ''); }
  set body(v: string) { this._bodyProp = typeof v === 'string' ? v : ''; if (this._ac) { this._sync(); this._drivable?.bumpEpoch(); } }

  connectedCallback(): void {
    defineAvatar(); defineBadge(); defineIcon(); defineMarkdown();
    upgradeProps(this, ['author', 'authorBadge', 'authorInteractive', 'avatar', 'timestamp', 'status', 'pending', 'tainted', 'replyCount', 'body']);
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    if (!this.hasAttribute('role')) this.setAttribute('role', 'article');
    this._ensureChrome(ac.signal); this._sync();
    watchDocumentAuthorProfiles(this.ownerDocument, () => { if (this._ac) this._syncAuthor(); }, ac.signal);
    this._drivable = attachDrivable(this, {
      kind: 'message', label: () => this.author ? `Message from ${this.author}` : 'Message', tainted: () => this.tainted,
      state: () => ({ author: this.author, status: this.status, pending: this.pending, tainted: this.tainted, replyCount: this.replyCount }),
      commands: [
        { id: 'message.reply', title: 'Open replies', description: 'Opens or focuses the reply thread for this message.',
          door: 'two-way', capabilities: ['ui.navigate'], expose: { omnibox: false }, run: () => (this._emit('reply'), true) },
        { id: 'message.retry', title: 'Retry failed message', description: 'Requests retrying a failed message send.',
          door: 'two-way', capabilities: ['state.write'], expose: { omnibox: false }, run: () => this.status === 'failed' && (this._emit('retry'), true) },
      ],
    }, { signal: ac.signal });
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._ac?.abort(); this._ac = null; this._drivable = null; }
  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal) return;
    if (name === 'timestamp') this._tsProp = null;
    if (name === 'body') this._bodyProp = null;
    if (this._ac) { this._sync(); this._drivable?.bumpEpoch(); }
  }

  private _ensureChrome(sig: AbortSignal): void {
    const doc = this.ownerDocument;
    if (!this._head) {
      const av = doc.createElement('imp-avatar') as ImpAvatar;
      av.className = 'imp-message-avatar'; av.size = 'sm'; av.dataset['impChrome'] = ''; av.dataset['part'] = 'avatar';
      const head = makeEl(doc, 'div', 'imp-message-header', 'header'); head.dataset['impChrome'] = '';
      const author = makeEl(doc, 'span', 'imp-message-author', 'author');
      const authorB = makeBadge(doc, 'author-badge', 'neutral', ''); authorB.className = 'imp-message-author-badge';
      const time = makeEl(doc, 'time', 'imp-message-time', 'time');
      const edited = makeEl(doc, 'span', 'imp-message-edited', 'edited', '(edited)'); edited.hidden = true;
      const stream = makeEl(doc, 'span', 'imp-message-streaming', 'streaming'); stream.hidden = true;
      stream.append(Object.assign(makeEl(doc, 'span', 'imp-message-pulse'), { ariaHidden: 'true' }), doc.createTextNode('Streaming'));
      const pendB = makeBadge(doc, 'pending-badge', 'neutral', 'Pending', 'more-horizontal');
      const taintB = makeBadge(doc, 'tainted-badge', 'warn', 'Untrusted', 'shield-alert');
      const failB = makeBadge(doc, 'failed-badge', 'danger', 'Failed', 'alert-circle');
      head.append(author, authorB, time, edited, stream, pendB, taintB, failB);
      const md = doc.createElement('imp-markdown') as ImpMarkdown;
      md.className = 'imp-message-body'; md.hidden = true; md.dataset['impChrome'] = ''; md.dataset['part'] = 'markdown';
      const foot = makeEl(doc, 'div', 'imp-message-footer', 'footer'); foot.hidden = true; foot.dataset['impChrome'] = '';
      const retry = makeEl(doc, 'button', 'imp-message-retry', 'retry'); retry.type = 'button'; retry.hidden = true;
      retry.append(makeIcon(doc, 'refresh-cw'), makeEl(doc, 'span', '', undefined, 'Retry'));
      const reply = makeEl(doc, 'button', 'imp-message-reply', 'reply'); reply.type = 'button'; reply.hidden = true;
      const rpLbl = makeEl(doc, 'span', 'imp-message-reply-count');
      reply.append(makeIcon(doc, 'message-circle'), rpLbl); foot.append(retry, reply);
      this._av = av; this._head = head; this._authorEl = author; this._authorB = authorB; this._timeEl = time;
      this._editedEl = edited; this._streamEl = stream; this._pendingB = pendB; this._taintedB = taintB; this._failedB = failB;
      this._md = md; this._foot = foot; this._retryBtn = retry; this._replyBtn = reply; this._replyLbl = rpLbl;
      // Insert internal chrome around existing Light-DOM children with zero reparenting of consumer slots.
      this.insertBefore(md, this.firstChild); this.insertBefore(head, md); this.insertBefore(av, head); this.appendChild(foot);
    }
    attachPress(this._retryBtn!, { signal: sig, onPress: () => this._emit('retry') });
    attachPress(this._replyBtn!, { signal: sig, onPress: () => this._emit('reply') });
    const stampTimeTitle = (): void => {
      if (this._timeStamped || !this._timeIso || !this._timeEl) return;
      this._timeStamped = true;
      const full = formatDate(this._timeIso, { style: 'long' });
      this._timeEl.title = full !== MISSING_VALUE ? full : '';
    };
    this.addEventListener('pointerenter', stampTimeTitle, { signal: sig });
    this.addEventListener('focusin', stampTimeTitle, { signal: sig });
    attachMessageSelectScope(doc, sig);
  }
  private _emit(id: 'reply' | 'retry' | 'author'): void {
    const itemKey = this.dataset['key'] ?? (this.id || undefined);
    emitImp(this, 'imp-action', { id, ...(itemKey !== undefined ? { itemKey } : {}) });
  }
  private _syncAuthor(): void {
    if (!this._head) return;
    const kind = this.closest?.('[data-author-kind]')?.getAttribute('data-author-kind');
    const nonHuman = this.authorBadge.trim() === 'Agent' || kind === 'agent' || kind === 'system';
    const prof = resolveMessageAuthorProfile(this.ownerDocument, this.author, nonHuman);
    const author = prof?.displayName || displayMessageAuthor(this.ownerDocument, this.author, nonHuman);
    this._av!.name = author || '–'; this._av!.src = this.avatar || prof?.avatar || '';
    this._authorEl = syncMessageAuthor(this, this._av!, this._authorEl!, author, this.authorInteractive, this._ac?.signal ?? null, () => this._emit('author'));
  }
  private _sync(): void {
    if (!this._head) return;
    const st = this.status;
    const pend = this.pending || st === 'sending';
    const taint = this.tainted, failed = st === 'failed', streaming = st === 'streaming', replies = this.replyCount;
    this._syncAuthor();
    const badge = this.authorBadge.trim();
    if (this._authorB!.textContent !== badge) this._authorB!.textContent = badge;
    this._authorB!.hidden = !badge;
    const tm = normalizeMessageTime(this.timestamp);
    this._timeEl!.textContent = tm.label; this._timeEl!.hidden = !tm.label;
    if (tm.iso) this._timeEl!.dateTime = tm.iso; else this._timeEl!.removeAttribute('datetime');
    if (tm.iso !== this._timeIso) {
      this._timeIso = tm.iso;
      if (this._timeStamped || this._timeEl!.title) {
        const full = tm.iso ? formatDate(tm.iso, { style: 'long' }) : '';
        this._timeEl!.title = full && full !== MISSING_VALUE ? full : '';
        if (!tm.iso) this._timeStamped = false;
      }
    }
    this._editedEl!.hidden = st !== 'edited'; this._streamEl!.hidden = !streaming;
    this._pendingB!.hidden = !pend;
    if (pend) this._pendingB!.lastChild!.textContent = st === 'sending' && !this.pending ? 'Sending' : 'Pending';
    this._taintedB!.hidden = !taint; this._failedB!.hidden = !failed;
    this.dataset['status'] = st;
    if (taint) this.setAttribute('data-tainted', 'true'); else this.removeAttribute('data-tainted');
    this.setAttribute('aria-busy', String(streaming || st === 'sending'));
    const src = this.body, md = this._md!;
    md.hidden = !src;
    if (src) { md.streaming = streaming; md.src = src; } else { md.streaming = false; if (md.src) md.src = ''; }
    this._retryBtn!.hidden = !failed; this._replyBtn!.hidden = replies <= 0;
    if (replies > 0) this._replyLbl!.textContent = replies === 1 ? '1 reply' : `${formatCount(replies, { decimals: 0 })} replies`;
    this._foot!.hidden = !failed && replies <= 0;
  }
}

export function defineMessage(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-message')) customElements.define('imp-message', ImpMessage);
}
defineMessage();
