// <imp-badge> — Strictly non-interactive status/count pill with tabular-nums & non-color shape dot (ui/SPEC.md §7.3 #31).

export type BadgeTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
export type BadgeVariant = 'soft' | 'solid' | 'outline' | 'dot';
export type BadgeSize = 'sm' | 'md' | 'lg';

const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const VARIANTS = new Set<string>(['soft', 'solid', 'outline', 'dot']);
const SIZES = new Set<string>(['sm', 'md', 'lg']);

export class ImpBadge extends HTMLElement {
  static readonly observedAttributes = ['tone', 'variant', 'size', 'dot'] as const;

  get tone(): BadgeTone { const v = this.getAttribute('tone'); return v && TONES.has(v) ? (v as BadgeTone) : 'neutral'; }
  set tone(v: BadgeTone) { this.setAttribute('tone', TONES.has(v) ? v : 'neutral'); }
  get variant(): BadgeVariant { const v = this.getAttribute('variant'); return v && VARIANTS.has(v) ? (v as BadgeVariant) : 'soft'; }
  set variant(v: BadgeVariant) { this.setAttribute('variant', VARIANTS.has(v) ? v : 'soft'); }
  get size(): BadgeSize { const v = this.getAttribute('size'); return v && SIZES.has(v) ? (v as BadgeSize) : 'md'; }
  set size(v: BadgeSize) { this.setAttribute('size', SIZES.has(v) ? v : 'md'); }
  get dot(): boolean { return this.hasAttribute('dot') || this.variant === 'dot'; }
  set dot(v: boolean) { this.toggleAttribute('dot', Boolean(v)); }

  connectedCallback(): void {
    for (const k of ['tone', 'variant', 'size', 'dot'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { /* pure DOM leaf */ }
  attributeChangedCallback(_n: string, o: string | null, v: string | null): void { if (o !== v && this.isConnected) this._sync(); }

  private _sync(): void { this.dataset['tone'] = this.tone; this.dataset['variant'] = this.variant; }
}

export function defineBadge(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-badge')) customElements.define('imp-badge', ImpBadge);
}
defineBadge();
