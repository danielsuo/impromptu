// <imp-spinner> — 120ms-delayed calm activity indicator (ui/SPEC.md §7.1, §7.3 #41).

export type SpinnerSize = 'sm' | 'md' | 'lg';

const NS = 'http://www.w3.org/2000/svg';
const DEFAULT_DELAY_MS = 120;

export class ImpSpinner extends HTMLElement {
  static readonly observedAttributes = ['size', 'label', 'delay'];
  private _svg: SVGSVGElement | null = null;

  get size(): SpinnerSize {
    const v = this.getAttribute('size');
    return v === 'sm' || v === 'lg' ? v : 'md';
  }
  set size(v: SpinnerSize) { this.setAttribute('size', v === 'sm' || v === 'lg' ? v : 'md'); }
  get label(): string { return this.getAttribute('label') ?? 'Loading'; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get delay(): number {
    const raw = this.getAttribute('delay'), n = raw === null || raw.trim() === '' ? NaN : Number(raw);
    return Number.isFinite(n) && n >= 0 ? Math.min(2000, Math.round(n)) : DEFAULT_DELAY_MS;
  }
  set delay(v: number) {
    if (Number.isFinite(v) && v >= 0) this.setAttribute('delay', String(Math.round(v)));
    else this.removeAttribute('delay');
  }

  connectedCallback(): void {
    for (const k of ['size', 'label', 'delay'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v;
      }
    }
    if (!this._svg) {
      const svg = (this._svg = document.createElementNS(NS, 'svg'));
      svg.setAttribute('viewBox', '0 0 16 16');
      svg.setAttribute('aria-hidden', 'true');
      const track = document.createElementNS(NS, 'circle');
      track.dataset['part'] = 'track';
      track.setAttribute('cx', '8'); track.setAttribute('cy', '8'); track.setAttribute('r', '6');
      const arc = document.createElementNS(NS, 'path');
      arc.dataset['part'] = 'arc';
      arc.setAttribute('d', 'M8 2 A6 6 0 0 1 14 8');
      svg.append(track, arc);
      this.appendChild(svg);
    }
    this.setAttribute('role', 'status');
    if (!this.hasAttribute('aria-live')) this.setAttribute('aria-live', 'polite');
    this._sync();
  }

  attributeChangedCallback(_n: string, pv: string | null, nx: string | null): void {
    if (pv !== nx) this._sync();
  }

  private _sync(): void {
    if (!this._svg || !this.isConnected) return;
    this.setAttribute('aria-label', this.label || 'Loading');
    const ms = this.delay;
    this.toggleAttribute('data-immediate', ms === 0);
    this.style.setProperty('--_delay', `${ms}ms`);
  }
}

export function defineSpinner(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-spinner')) customElements.define('imp-spinner', ImpSpinner);
}
defineSpinner();
