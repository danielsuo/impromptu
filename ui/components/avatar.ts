// <imp-avatar> — Lazy/async image with deterministic OKLCH initials fallback & shaped presence dot (ui/SPEC.md §7.3 #30).
import { isSafeUrl } from '../core/format';

export type AvatarSize = 'sm' | 'md' | 'lg';
export type AvatarStatus = 'online' | 'busy' | 'idle' | 'offline';

const SIZES = new Set<string>(['sm', 'md', 'lg']);
const STATUSES = new Set<string>(['online', 'busy', 'idle', 'offline']);
const PALETTE_SLOTS = 6;
const PICTO_RE = /\p{Extended_Pictographic}/u;
const WIDE_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Extended_Pictographic}]/u;
const seg = typeof Intl !== 'undefined' && typeof Intl.Segmenter === 'function'
  ? new Intl.Segmenter(undefined, { granularity: 'grapheme' }) : null;

function graphemes(input: string, max: number): string[] {
  const out: string[] = [];
  for (const ch of seg ? Array.from(seg.segment(input), (s) => s.segment) : input) {
    out.push(ch);
    if (out.length >= max) break;
  }
  return out;
}

export function computeInitials(name: string): string {
  const words = (typeof name === 'string' ? name : '').trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return '–';
  if (words.length >= 2) {
    const a = graphemes(words[0]!, 1)[0] ?? '', b = graphemes(words[words.length - 1]!, 1)[0] ?? '';
    return (PICTO_RE.test(a) ? a : PICTO_RE.test(b) ? a : a + b).toLocaleUpperCase();
  }
  const gs = graphemes(words[0]!, 2), first = gs[0] ?? '–';
  if (WIDE_RE.test(first) || gs.length < 2 || WIDE_RE.test(gs[1]!)) return first.toLocaleUpperCase();
  return (first + gs[1]!).toLocaleUpperCase();
}

export function avatarPaletteIndex(name: string): number {
  const norm = (typeof name === 'string' ? name : '').trim().toLowerCase();
  if (!norm) return 0;
  let h = 0x811c9dc5;
  for (let i = 0; i < norm.length; i++) h = Math.imul(h ^ norm.charCodeAt(i), 0x01000193);
  return (h >>> 0) % PALETTE_SLOTS;
}

export class ImpAvatar extends HTMLElement {
  static readonly observedAttributes = ['src', 'name', 'size', 'status'] as const;
  private _ac: AbortController | null = null;
  private _init: HTMLSpanElement | null = null;
  private _img: HTMLImageElement | null = null;
  private _dot: HTMLSpanElement | null = null;
  private _curSrc = '';

  get src(): string { return this.getAttribute('src') ?? ''; }
  set src(v: string) { if (v) this.setAttribute('src', v); else this.removeAttribute('src'); }
  get name(): string { return this.getAttribute('name') ?? ''; }
  set name(v: string) { if (v) this.setAttribute('name', v); else this.removeAttribute('name'); }
  get size(): AvatarSize { const v = this.getAttribute('size'); return v && SIZES.has(v) ? (v as AvatarSize) : 'md'; }
  set size(v: AvatarSize) { this.setAttribute('size', SIZES.has(v) ? v : 'md'); }
  get status(): AvatarStatus | undefined { const v = this.getAttribute('status'); return v && STATUSES.has(v) ? (v as AvatarStatus) : undefined; }
  set status(v: AvatarStatus | undefined) { if (v && STATUSES.has(v)) this.setAttribute('status', v); else this.removeAttribute('status'); }

  connectedCallback(): void {
    for (const k of ['src', 'name', 'size', 'status'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    if (!this._init) {
      const doc = this.ownerDocument;
      this._init = Object.assign(doc.createElement('span'), { className: 'imp-avatar-initials' });
      this._init.dataset['part'] = 'initials'; this._init.setAttribute('aria-hidden', 'true');
      this._img = Object.assign(doc.createElement('img'), { className: 'imp-avatar-img', alt: '', loading: 'lazy' as const, decoding: 'async' as const, referrerPolicy: 'no-referrer' });
      this._img.dataset['part'] = 'image';
      this._dot = Object.assign(doc.createElement('span'), { className: 'imp-avatar-status', hidden: true });
      this._dot.dataset['part'] = 'status'; this._dot.setAttribute('aria-hidden', 'true');
      this.replaceChildren(this._init, this._img, this._dot);
    }
    const img = this._img!;
    img.addEventListener('load', () => { if (this._curSrc && img.naturalWidth > 0) this._setLoaded(true); }, { signal: ac.signal });
    img.addEventListener('error', () => this._setLoaded(false), { signal: ac.signal });
    this.setAttribute('role', 'img');
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._ac?.abort(); this._ac = null; }
  attributeChangedCallback(_n: string, o: string | null, v: string | null): void { if (o !== v && this._ac) this._sync(); }

  private _setLoaded(ok: boolean): void {
    if (!this._img || !this._init) return;
    this.toggleAttribute('data-loaded', ok); this.toggleAttribute('data-fallback', !ok); this._init.hidden = ok;
  }
  private _sync(): void {
    if (!this._init || !this._img || !this._dot) return;
    const nm = this.name.trim(), st = this.status, raw = this.src.trim();
    this._init.textContent = computeInitials(nm);
    this.dataset['palette'] = String(avatarPaletteIndex(nm));
    this.setAttribute('aria-label', st ? `${nm || 'Avatar'} (${st})` : (nm || 'Avatar'));
    this._dot.hidden = !st;
    if (st) this._dot.dataset['status'] = st; else delete this._dot.dataset['status'];
    const safe = raw !== '' && isSafeUrl(raw) && !/^mailto:/i.test(raw) && !raw.startsWith('#') ? raw : '';
    if (safe !== this._curSrc) {
      this._curSrc = safe; this._setLoaded(false);
      if (safe) { this._img.src = safe; if (this._img.complete && this._img.naturalWidth > 0) this._setLoaded(true); }
      else this._img.removeAttribute('src');
    } else if (!safe) this._setLoaded(false);
  }
}

export function defineAvatar(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-avatar')) customElements.define('imp-avatar', ImpAvatar);
}
defineAvatar();
