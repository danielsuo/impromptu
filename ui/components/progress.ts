// <imp-progress> — determinate & indeterminate linear bar (ui/SPEC.md §7.1, §7.3 #39).
import { formatNumber } from '../core/format';

export type ProgressTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';

const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);

export class ImpProgress extends HTMLElement {
  static readonly observedAttributes = ['value', 'max', 'label', 'tone', 'disabled', 'aria-invalid'];
  private _fill: HTMLDivElement | null = null;

  get value(): number | null {
    const raw = this.getAttribute('value');
    if (raw === null || raw.trim() === '') return null;
    const n = Number(raw);
    return Number.isFinite(n) ? n : null;
  }
  set value(v: number | null | undefined) {
    if (v != null && Number.isFinite(v)) this.setAttribute('value', String(v));
    else this.removeAttribute('value');
  }
  get max(): number {
    const raw = this.getAttribute('max'), n = raw === null || raw.trim() === '' ? NaN : Number(raw);
    return Number.isFinite(n) && n > 0 ? n : 100;
  }
  set max(v: number) {
    if (Number.isFinite(v) && v > 0) this.setAttribute('max', String(v));
    else this.removeAttribute('max');
  }
  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get tone(): ProgressTone {
    const v = this.getAttribute('tone');
    return v && TONES.has(v) ? (v as ProgressTone) : 'accent';
  }
  set tone(v: ProgressTone) { this.setAttribute('tone', TONES.has(v) ? v : 'accent'); }
  get indeterminate(): boolean { return this.value === null; }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', v); }

  connectedCallback(): void {
    for (const k of ['value', 'max', 'label', 'tone', 'disabled'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v;
      }
    }
    if (!this._fill) {
      const fill = (this._fill = document.createElement('div'));
      fill.dataset['part'] = 'fill';
      fill.setAttribute('aria-hidden', 'true');
      this.appendChild(fill);
    }
    this.setAttribute('role', 'progressbar');
    this._sync();
  }

  attributeChangedCallback(_n: string, pv: string | null, nx: string | null): void {
    if (pv !== nx) this._sync();
  }

  private _sync(): void {
    if (!this._fill || !this.isConnected) return;
    const max = this.max, raw = this.value, label = this.label;
    if (label) this.setAttribute('aria-label', label);
    else if (!this.hasAttribute('aria-label') && !this.hasAttribute('aria-labelledby')) this.setAttribute('aria-label', 'Progress');
    this.setAttribute('aria-valuemin', '0');
    this.setAttribute('aria-valuemax', String(max));

    if (raw === null) {
      this.setAttribute('data-indeterminate', '');
      this.removeAttribute('aria-valuenow');
      this.setAttribute('aria-valuetext', 'In progress');
      this._fill.style.removeProperty('--_ratio');
      return;
    }
    const now = Math.min(max, Math.max(0, raw)), ratio = now / max;
    this.removeAttribute('data-indeterminate');
    this.setAttribute('aria-valuenow', String(now));
    this.setAttribute('aria-valuetext', `${formatNumber(ratio * 100, { maxDecimals: 0 })}%`);
    this._fill.style.setProperty('--_ratio', ratio.toFixed(4));
  }
}

export function defineProgress(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-progress')) customElements.define('imp-progress', ImpProgress);
}
defineProgress();
