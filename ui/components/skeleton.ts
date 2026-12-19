// <imp-skeleton> — zero-CLS 120ms-delayed phase-synced shimmer (ui/SPEC.md §7.1, §7.3 #42).

export type SkeletonVariant = 'text' | 'rect' | 'circle';

const DEFAULT_DELAY_MS = 120;
const CYCLE_MS = 1600;
const MAX_LINES = 24;

export class ImpSkeleton extends HTMLElement {
  static readonly observedAttributes = ['variant', 'lines', 'delay'];

  get variant(): SkeletonVariant {
    const v = this.getAttribute('variant');
    return v === 'rect' || v === 'circle' ? v : 'text';
  }
  set variant(v: SkeletonVariant) {
    this.setAttribute('variant', v === 'rect' || v === 'circle' ? v : 'text');
  }
  get lines(): number {
    const raw = this.getAttribute('lines'), n = raw === null || raw.trim() === '' ? NaN : Number(raw);
    return Number.isFinite(n) ? Math.min(MAX_LINES, Math.max(1, Math.trunc(n))) : 1;
  }
  set lines(v: number) {
    if (Number.isFinite(v)) this.setAttribute('lines', String(Math.min(MAX_LINES, Math.max(1, Math.trunc(v)))));
    else this.removeAttribute('lines');
  }
  get delay(): number {
    const raw = this.getAttribute('delay'), n = raw === null || raw.trim() === '' ? NaN : Number(raw);
    return Number.isFinite(n) && n >= 0 ? Math.min(2000, Math.round(n)) : DEFAULT_DELAY_MS;
  }
  set delay(v: number) {
    if (Number.isFinite(v) && v >= 0) this.setAttribute('delay', String(Math.round(v)));
    else this.removeAttribute('delay');
  }

  connectedCallback(): void {
    for (const k of ['variant', 'lines', 'delay'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v;
      }
    }
    if (!this.hasAttribute('variant')) this.setAttribute('variant', 'text');
    this.setAttribute('aria-hidden', 'true');
    this.setAttribute('role', 'presentation');
    // Align every mounted skeleton to the same wall-clock shimmer phase (0 per-frame JS).
    const now = typeof performance !== 'undefined' ? performance.now() : 0;
    this.style.setProperty('--_phase', `${-Math.round(now % CYCLE_MS)}ms`);
    this._sync();
  }

  attributeChangedCallback(_n: string, pv: string | null, nx: string | null): void {
    if (pv !== nx) this._sync();
  }

  private _sync(): void {
    if (!this.isConnected) return;
    const variant = this.variant, count = variant === 'text' ? this.lines : 1;
    const ms = this.delay;
    this.toggleAttribute('data-immediate', ms === 0);
    this.style.setProperty('--_delay', `${ms}ms`);

    const bones = this.children;
    while (bones.length > count) bones[bones.length - 1]!.remove();
    while (bones.length < count) {
      const b = document.createElement('span');
      b.dataset['part'] = 'bone';
      this.appendChild(b);
    }
    for (let i = 0; i < count; i++) {
      (bones[i] as HTMLElement).toggleAttribute('data-tail', variant === 'text' && count > 1 && i === count - 1);
    }
  }
}

export function defineSkeleton(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-skeleton')) customElements.define('imp-skeleton', ImpSkeleton);
}
defineSkeleton();
