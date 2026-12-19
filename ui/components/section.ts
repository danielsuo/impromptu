// <imp-section> — 0fr->1fr presence() disclosure & exclusive group accordion (ui/SPEC.md §7.1, §7.3 #81).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type Signal, effect, signal } from '../core/reactive';

export type SectionBodyFactory = () => Node | readonly Node[];
let sectionSeq = 0;

export class ImpSection extends HTMLElement {
  static readonly observedAttributes = ['title', 'open', 'group', 'lazy', 'disabled'];
  private readonly _uid = `imp-sec-${++sectionSeq}`;
  private readonly _openSig: Signal<boolean> = signal(false);
  private _ac: AbortController | null = null; private _drivable: DrivableHandle | null = null;
  private _btn: HTMLButtonElement | null = null; private _titleEl: HTMLSpanElement | null = null;
  private _panel: HTMLDivElement | null = null; private _inner: HTMLDivElement | null = null;
  private _renderBody: SectionBodyFactory | null = null;
  private _bodyMounted = false; private _ready = false; private _syncing = false;

  override get title(): string { return this.getAttribute('title') ?? ''; }
  override set title(v: string) { if (v) this.setAttribute('title', v); else this.removeAttribute('title'); }
  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(v, false); }
  get group(): string { return this.getAttribute('group')?.trim() ?? ''; }
  set group(v: string) { const t = v.trim(); if (t) this.setAttribute('group', t); else this.removeAttribute('group'); }
  get lazy(): boolean { return this.hasAttribute('lazy') && this.getAttribute('lazy') !== 'false'; }
  set lazy(v: boolean) { this.toggleAttribute('lazy', v); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', v); }
  get renderBody(): SectionBodyFactory | null { return this._renderBody; }
  set renderBody(fn: SectionBodyFactory | null) {
    this._renderBody = fn;
    if (fn && this.isConnected && (!this.lazy || this.open) && !this._bodyMounted) this._mountLazy();
  }
  get bodyMounted(): boolean { return this._bodyMounted; }

  toggle(force?: boolean): boolean { if (!this.disabled) this._setOpen(force ?? !this.open, true); return this.open; }

  connectedCallback(): void {
    for (const k of ['renderBody', 'lazy', 'group', 'title', 'disabled', 'open'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    if (!this._panel) {
      const existing = Array.from(this.childNodes);
      const hdr = document.createElement('div'), h = document.createElement('h3'), btn = document.createElement('button');
      const chev = document.createElement('span'), ttl = document.createElement('span');
      const panel = document.createElement('div'), inner = document.createElement('div');
      hdr.dataset['part'] = 'header'; h.dataset['part'] = 'heading';
      btn.type = 'button'; btn.id = `${this._uid}-btn`; btn.dataset['part'] = 'trigger';
      chev.dataset['part'] = 'chevron'; chev.setAttribute('aria-hidden', 'true'); chev.textContent = '▸';
      ttl.dataset['part'] = 'title';
      panel.id = `${this._uid}-panel`; panel.dataset['part'] = 'panel';
      panel.setAttribute('role', 'region'); panel.setAttribute('aria-labelledby', btn.id);
      btn.setAttribute('aria-controls', panel.id); inner.dataset['part'] = 'body';
      btn.append(chev, ttl); h.appendChild(btn); hdr.appendChild(h); panel.appendChild(inner);
      let direct = false;
      for (const n of existing) {
        if (n instanceof HTMLTemplateElement && (!n.dataset['slot'] || n.dataset['slot'] === 'body')) continue;
        if (n instanceof HTMLElement && n.dataset['slot'] === 'actions') hdr.appendChild(n);
        else { inner.appendChild(n); if (n.nodeType === 1 || (n.nodeType === 3 && (n.textContent ?? '').trim())) direct = true; }
      }
      this.append(hdr, panel);
      for (const n of existing) if (n instanceof HTMLTemplateElement && !n.isConnected) this.appendChild(n);
      this._btn = btn; this._titleEl = ttl; this._panel = panel; this._inner = inner;
      if (direct && !this.lazy) this._bodyMounted = true;
    }
    this._ac?.abort();
    const ac = (this._ac = new AbortController()), isOpen = this.open;
    if (isOpen || !this.lazy) this._mountLazy();
    this._openSig.value = isOpen;
    presence(this._panel, this._openSig, { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._btn!, { signal: ac.signal, disabled: () => this.disabled, onPress: () => { this.toggle(); } });
    this._drivable = attachDrivable(this, {
      kind: 'section', label: () => this.title || 'Section',
      state: () => ({ open: this.open, group: this.group, lazy: this.lazy, bodyMounted: this._bodyMounted, disabled: this.disabled }),
      commands: [{
        id: 'section.toggle', title: 'Toggle section', description: 'Expand or collapse this disclosure section.',
        door: 'two-way', capabilities: ['ui.navigate'],
        argsSchema: { type: 'object', properties: { open: { type: 'boolean' } }, additionalProperties: false },
        run: (a) => {
          if (this.disabled) return { value: this.open };
          const prev = this.open, next = typeof a['open'] === 'boolean' ? a['open'] : !prev;
          this._setOpen(next, true);
          return { value: this.open, undo: () => this._setOpen(prev, true), redo: () => this._setOpen(next, true) };
        },
      }],
    }, { signal: ac.signal });
    this._ready = true; this._syncChrome();
    if (isOpen && this.group) this._closeSiblings(false);
  }
  disconnectedCallback(): void { this._ac?.abort(); this._ac = null; this._drivable = null; this._ready = false; }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this._ready || this._syncing) return;
    if (name === 'open') this._applyOpen(next !== null, false);
    else if (name === 'group' && this.open && this.group) this._closeSiblings(false);
    else this._syncChrome();
  }

  private _setOpen(next: boolean, emit: boolean): void {
    if (next === this.open) return;
    this._syncing = true; try { this.toggleAttribute('open', next); } finally { this._syncing = false; }
    if (this._ready) this._applyOpen(next, emit);
  }
  private _applyOpen(next: boolean, emit: boolean): void {
    if (next) { this._mountLazy(); if (this.group) this._closeSiblings(true); }
    this._openSig.value = next; this._syncChrome(); this._drivable?.bumpEpoch();
    if (emit) this.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: next } }));
  }
  private _closeSiblings(emit: boolean): void {
    const g = this.group, parent = this.parentElement;
    if (!g || !parent) return;
    for (const sib of Array.from(parent.children)) if (sib !== this && sib instanceof ImpSection && sib.group === g && sib.open) sib._setOpen(false, emit);
  }
  private _mountLazy(): void {
    if (this._bodyMounted || !this._inner) return;
    let mounted = false;
    for (const ch of Array.from(this.children)) {
      if (ch instanceof HTMLTemplateElement && (!ch.dataset['slot'] || ch.dataset['slot'] === 'body')) { this._inner.appendChild(ch.content.cloneNode(true)); mounted = true; }
    }
    if (this._renderBody) {
      const out = this._renderBody();
      if (Array.isArray(out)) this._inner.append(...(out as readonly Node[])); else this._inner.appendChild(out as Node);
      mounted = true;
    }
    if (mounted || Array.from(this._inner.childNodes).some((n) => n.nodeType === 1 || Boolean(n.textContent?.trim()))) this._bodyMounted = true;
  }
  private _syncChrome(): void {
    if (this._btn && this._titleEl) { this._titleEl.textContent = this.title; this._btn.disabled = this.disabled; this._btn.setAttribute('aria-expanded', this.open ? 'true' : 'false'); }
  }
}

export function defineSection(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-section')) customElements.define('imp-section', ImpSection);
}
defineSection();
