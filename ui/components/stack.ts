// <imp-stack> — 0-reparent 1D logical flex layout primitive (ui/SPEC.md §7.1, §7.3 #74).

export type StackDirection = 'row' | 'column';
export type StackAlign = 'stretch' | 'start' | 'center' | 'end' | 'baseline';
export type StackJustify = 'start' | 'center' | 'end' | 'between' | 'around' | 'evenly';

const SPACES = new Set(['0', '0h', '1', '2', '3', '4', '5', '6', '8', '10', '11', '12', '16']);
const ALIGNS = new Set<string>(['stretch', 'start', 'center', 'end', 'baseline']);
const JUSTIFIES = new Set<string>(['start', 'center', 'end', 'between', 'around', 'evenly']);
const SAFE_LEN_RE = /^(?:0|\d+(?:\.\d+)?(?:px|rem|em|ch|%)|var\(--imp-space-(?:0h?|\d+)\))$/;

const toGap = (raw: string | null): string => {
  const v = raw?.trim() ?? '';
  return !v ? '' : SPACES.has(v) ? `var(--imp-space-${v})` : SAFE_LEN_RE.test(v) ? v : '';
};

export class ImpStack extends HTMLElement {
  static readonly observedAttributes = ['direction', 'gap', 'align', 'justify', 'wrap'];

  get direction(): StackDirection { return this.getAttribute('direction') === 'row' ? 'row' : 'column'; }
  set direction(v: StackDirection) { this.setAttribute('direction', v === 'row' ? 'row' : 'column'); }
  get gap(): string { return this.getAttribute('gap') ?? ''; }
  set gap(v: string) { const t = v.trim(); if (t) this.setAttribute('gap', t); else this.removeAttribute('gap'); }
  get align(): StackAlign { const v = this.getAttribute('align'); return v && ALIGNS.has(v) ? (v as StackAlign) : 'stretch'; }
  set align(v: StackAlign) { this.setAttribute('align', ALIGNS.has(v) ? v : 'stretch'); }
  get justify(): StackJustify { const v = this.getAttribute('justify'); return v && JUSTIFIES.has(v) ? (v as StackJustify) : 'start'; }
  set justify(v: StackJustify) { this.setAttribute('justify', JUSTIFIES.has(v) ? v : 'start'); }
  get wrap(): boolean { return this.hasAttribute('wrap') && this.getAttribute('wrap') !== 'false'; }
  set wrap(v: boolean) { this.toggleAttribute('wrap', v); }

  connectedCallback(): void {
    for (const k of ['direction', 'gap', 'align', 'justify', 'wrap'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    this._sync();
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev !== next && name === 'gap') this._sync();
  }

  private _sync(): void {
    const g = toGap(this.getAttribute('gap'));
    if (g) this.style.setProperty('--_gap', g); else this.style.removeProperty('--_gap');
  }
}

export function defineStack(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-stack')) customElements.define('imp-stack', ImpStack);
}
defineStack();
