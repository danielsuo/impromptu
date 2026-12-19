// <imp-state-card> — Unified calm empty/error/offline panel with ARIA live/alert & actions slot (ui/SPEC.md §7.3 #43).
import { type IconName, type ImpIcon, defineIcon } from './icon';

export type StateCardKind = 'empty' | 'error' | 'offline';

const DEFAULT_ICON: Readonly<Record<StateCardKind, IconName>> = { empty: 'inbox', error: 'alert-circle', offline: 'wifi-off' };
let seq = 0;

export class ImpStateCard extends HTMLElement {
  static readonly observedAttributes = ['kind', 'title', 'description', 'icon'] as const;
  private _icon: ImpIcon | null = null; private _titleEl: HTMLHeadingElement | null = null;
  private _descEl: HTMLParagraphElement | null = null; private _title = '';

  get kind(): StateCardKind { const k = this.getAttribute('kind'); return k === 'error' || k === 'offline' ? k : 'empty'; }
  set kind(v: StateCardKind) { this.setAttribute('kind', v === 'error' || v === 'offline' ? v : 'empty'); }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._sync(); }
  get description(): string { return this.getAttribute('description') ?? ''; }
  set description(v: string) { if (v) this.setAttribute('description', v); else this.removeAttribute('description'); }
  get icon(): string { return this.getAttribute('icon') ?? ''; }
  set icon(v: string) { if (v) this.setAttribute('icon', v); else this.removeAttribute('icon'); }

  connectedCallback(): void {
    defineIcon();
    for (const k of ['kind', 'title', 'description', 'icon'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    if (!this._titleEl) {
      const doc = this.ownerDocument;
      this._icon = Object.assign(doc.createElement('imp-icon') as ImpIcon, { className: 'imp-state-card-icon', size: 'lg' as const }); this._icon.dataset['part'] = 'icon';
      this._titleEl = Object.assign(doc.createElement('h3'), { className: 'imp-state-card-title', id: `imp-sc-t-${++seq}` }); this._titleEl.dataset['part'] = 'title';
      this._descEl = Object.assign(doc.createElement('p'), { className: 'imp-state-card-desc' }); this._descEl.dataset['part'] = 'description';
      this.prepend(this._icon, this._titleEl, this._descEl);
    }
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { /* pure DOM leaf */ }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this.isConnected) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); }
    this._sync();
  }

  private _sync(): void {
    if (!this._icon || !this._titleEl || !this._descEl) return;
    const k = this.kind, desc = this.description;
    this.dataset['kind'] = k;
    if (k === 'error') { this.setAttribute('role', 'alert'); this.removeAttribute('aria-live'); }
    else { this.setAttribute('role', 'status'); this.setAttribute('aria-live', 'polite'); }
    this._icon.name = this.icon.trim() || DEFAULT_ICON[k];
    this._titleEl.textContent = this._title;
    this._titleEl.hidden = !this._title;
    if (this._title) this.setAttribute('aria-labelledby', this._titleEl.id); else this.removeAttribute('aria-labelledby');
    this._descEl.textContent = desc;
    this._descEl.hidden = !desc;
  }
}

export function defineStateCard(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-state-card')) customElements.define('imp-state-card', ImpStateCard);
}
defineStateCard();
