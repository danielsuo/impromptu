// <imp-callout> — Quiet tinted notice banner with matching <imp-icon>, status/alert ARIA & actions slot (ui/SPEC.md §7.3 #37).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { effect, signal } from '../core/reactive';
import { type IconName, type ImpIcon, defineIcon, renderIconSvg } from './icon';

export type CalloutTone = 'info' | 'success' | 'warning' | 'danger';

const TONE_ICON: Readonly<Record<CalloutTone, IconName>> = {
  info: 'info', success: 'check-circle', warning: 'alert-triangle', danger: 'alert-circle',
};
const normTone = (v: string | null): CalloutTone =>
  v === 'success' || v === 'ok' ? 'success' : v === 'warning' || v === 'warn' ? 'warning' : v === 'danger' ? 'danger' : 'info';

export class ImpCallout extends HTMLElement {
  static readonly observedAttributes = ['tone', 'title', 'dismissible', 'hidden'] as const;
  private _ac: AbortController | null = null; private _mo: MutationObserver | null = null;
  private _drv: DrivableHandle | null = null; private _icon: ImpIcon | null = null;
  private _body: HTMLDivElement | null = null; private _titleEl: HTMLDivElement | null = null;
  private _closeBtn: HTMLButtonElement | null = null;
  private _title = ''; private _dismissed = false;
  private readonly _sig = signal(true);

  get tone(): CalloutTone { return normTone(this.getAttribute('tone')); }
  set tone(v: CalloutTone) { this.setAttribute('tone', normTone(v)); }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._sync(); this._drv?.bumpEpoch(); }
  get dismissible(): boolean { return this.hasAttribute('dismissible'); }
  set dismissible(v: boolean) { this.toggleAttribute('dismissible', Boolean(v)); }
  get dismissed(): boolean { return this._dismissed; }

  connectedCallback(): void {
    defineIcon();
    for (const k of ['tone', 'title', 'dismissible'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    this._ac?.abort(); const ac = (this._ac = new AbortController()), doc = this.ownerDocument;
    if (!this._body) {
      const kids = Array.from(this.childNodes);
      this._icon = Object.assign(doc.createElement('imp-icon') as ImpIcon, { className: 'imp-callout-icon' }); this._icon.dataset['part'] = 'icon';
      this._body = Object.assign(doc.createElement('div'), { className: 'imp-callout-body' }); this._body.dataset['part'] = 'body';
      this._titleEl = Object.assign(doc.createElement('div'), { className: 'imp-callout-title' }); this._titleEl.dataset['part'] = 'title';
      this._body.appendChild(this._titleEl);
      const x = (this._closeBtn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-callout-dismiss' }));
      x.dataset['part'] = 'dismiss'; x.setAttribute('aria-label', 'Dismiss'); x.appendChild(renderIconSvg(doc, 'x', 'sm'));
      this.prepend(this._icon, this._body); this.append(x);
      for (const n of kids) if (!(n instanceof HTMLElement && n.dataset['slot'] === 'actions')) this._body.appendChild(n);
    }
    this._mo?.disconnect();
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver(() => {
        for (const c of Array.from(this.childNodes)) {
          if (c === this._icon || c === this._body || c === this._closeBtn) continue;
          if (c instanceof HTMLElement && c.dataset['slot'] === 'actions') { if (this._closeBtn && (this._closeBtn.compareDocumentPosition(c) & 4)) this.insertBefore(c, this._closeBtn); }
          else this._body!.appendChild(c);
        }
      });
      this._mo.observe(this, { childList: true });
    }
    this._sig.value = !this._dismissed && !this.hidden;
    presence(this, this._sig, { effect, keepAlive: true, onExited: () => { if (this._dismissed) this.hidden = true; }, signal: ac.signal });
    attachPress(this._closeBtn!, { signal: ac.signal, disabled: () => !this.dismissible || this._dismissed, onPress: () => this.dismiss() });
    if (this.dismissible) this._ensureDrivable(ac.signal);
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._mo?.disconnect(); this._mo = null; this._ac?.abort(); this._ac = null; this._drv = null; }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); }
    if (n === 'hidden') { if (!this.hidden) this._dismissed = false; this._sig.value = !this.hidden; }
    if (n === 'dismissible' && this.dismissible && !this._drv) this._ensureDrivable(this._ac.signal);
    this._sync(); this._drv?.bumpEpoch();
  }

  dismiss(): void {
    if (!this.dismissible || this._dismissed) return;
    this._dismissed = true; this._sig.value = false; this._drv?.bumpEpoch();
    this.dispatchEvent(new CustomEvent('imp-close', { detail: { tone: this.tone }, bubbles: true, composed: true }));
  }
  show(): void {
    if (this._sig.peek() && !this._dismissed && !this.hidden) return;
    this._dismissed = false; this.hidden = false; this._sig.value = true; this._drv?.bumpEpoch();
  }

  private _ensureDrivable(signal: AbortSignal): void {
    this._drv = attachDrivable(this, {
      kind: 'callout', label: () => this._title || `${this.tone} notice`,
      state: () => ({ tone: this.tone, dismissible: this.dismissible, dismissed: this._dismissed }),
      commands: [{ id: 'callout.dismiss', title: 'Dismiss callout', description: 'Dismisses the callout notice', door: 'two-way', capabilities: ['ui.navigate'],
        run: () => { if (!this.dismissible || this._dismissed) return false; this.dismiss(); return { value: true, undo: () => this.show() }; } }],
    }, { signal });
  }
  private _sync(): void {
    if (!this._icon || !this._titleEl || !this._closeBtn) return;
    const t = this.tone; this.dataset['tone'] = t;
    this.setAttribute('role', t === 'danger' ? 'alert' : 'status');
    this._icon.name = TONE_ICON[t];
    this._titleEl.textContent = this._title; this._titleEl.hidden = !this._title;
    this._closeBtn.hidden = !this.dismissible;
  }
}

export function defineCallout(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-callout')) customElements.define('imp-callout', ImpCallout);
}
defineCallout();
