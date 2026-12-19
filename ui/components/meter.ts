// <imp-meter> — threshold/quota gauge with ARIA role="meter" & tabular-nums (ui/SPEC.md §7.1, §7.3 #40).
import { type FormatKind, formatNumber, formatValue } from '../core/format';

export type MeterTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';

const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const FORMATS = new Set<string>(['si', 'bytes', 'iec', 'duration', 'percent', 'rate', 'date']);
const numAttr = (el: Element, name: string): number => {
  const raw = el.getAttribute(name);
  return raw === null || raw.trim() === '' ? NaN : Number(raw);
};

export class ImpMeter extends HTMLElement {
  static readonly observedAttributes = [
    'value', 'min', 'max', 'warn-at', 'danger-at', 'label', 'format', 'unit', 'tone', 'disabled', 'aria-invalid',
  ];

  private _lbl: HTMLSpanElement | null = null;
  private _val: HTMLSpanElement | null = null;
  private _fill: HTMLDivElement | null = null;
  private _wTick: HTMLSpanElement | null = null;
  private _dTick: HTMLSpanElement | null = null;

  get value(): number { return numAttr(this, 'value'); }
  set value(v: number) { this.setAttribute('value', String(v)); }
  get min(): number { const n = numAttr(this, 'min'); return Number.isFinite(n) ? n : 0; }
  set min(v: number) { if (Number.isFinite(v)) this.setAttribute('min', String(v)); else this.removeAttribute('min'); }
  get max(): number { const n = numAttr(this, 'max'); return Number.isFinite(n) ? n : 100; }
  set max(v: number) { if (Number.isFinite(v)) this.setAttribute('max', String(v)); else this.removeAttribute('max'); }
  get warnAt(): number | undefined { const n = numAttr(this, 'warn-at'); return Number.isFinite(n) ? n : undefined; }
  set warnAt(v: number | undefined) {
    if (v !== undefined && Number.isFinite(v)) this.setAttribute('warn-at', String(v)); else this.removeAttribute('warn-at');
  }
  get dangerAt(): number | undefined { const n = numAttr(this, 'danger-at'); return Number.isFinite(n) ? n : undefined; }
  set dangerAt(v: number | undefined) {
    if (v !== undefined && Number.isFinite(v)) this.setAttribute('danger-at', String(v)); else this.removeAttribute('danger-at');
  }
  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get format(): FormatKind | undefined {
    const v = this.getAttribute('format');
    return v && FORMATS.has(v) ? (v as FormatKind) : undefined;
  }
  set format(v: FormatKind | undefined) { if (v && FORMATS.has(v)) this.setAttribute('format', v); else this.removeAttribute('format'); }
  get unit(): string { return this.getAttribute('unit') ?? ''; }
  set unit(v: string) { if (v) this.setAttribute('unit', v); else this.removeAttribute('unit'); }
  get tone(): MeterTone | undefined {
    const v = this.getAttribute('tone');
    return v && TONES.has(v) ? (v as MeterTone) : undefined;
  }
  set tone(v: MeterTone | undefined) { if (v && TONES.has(v)) this.setAttribute('tone', v); else this.removeAttribute('tone'); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', v); }
  get status(): MeterTone { return (this.dataset['status'] as MeterTone | undefined) ?? 'accent'; }

  connectedCallback(): void {
    for (const k of ['value', 'min', 'max', 'warnAt', 'dangerAt', 'label', 'format', 'unit', 'tone', 'disabled'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v;
      }
    }
    if (!this._fill) {
      const hdr = document.createElement('div'), lbl = document.createElement('span'), val = document.createElement('span');
      hdr.dataset['part'] = 'header'; lbl.dataset['part'] = 'label'; val.dataset['part'] = 'value';
      hdr.append(lbl, val);
      const trk = document.createElement('div'), fill = document.createElement('div');
      const wt = document.createElement('span'), dt = document.createElement('span');
      trk.dataset['part'] = 'track'; fill.dataset['part'] = 'fill';
      wt.dataset['part'] = 'warn-tick'; dt.dataset['part'] = 'danger-tick';
      trk.setAttribute('aria-hidden', 'true'); wt.hidden = dt.hidden = true;
      trk.append(fill, wt, dt);
      this.append(hdr, trk);
      this._lbl = lbl; this._val = val; this._fill = fill; this._wTick = wt; this._dTick = dt;
    }
    this.setAttribute('role', 'meter');
    this._sync();
  }

  attributeChangedCallback(_n: string, pv: string | null, nx: string | null): void {
    if (pv !== nx) this._sync();
  }

  private _sync(): void {
    if (!this._fill || !this.isConnected) return;
    const min = this.min, max = Math.max(min, this.max), span = max - min;
    const raw = this.value, valid = Number.isFinite(raw);
    const now = valid ? Math.min(max, Math.max(min, raw)) : min;
    const ratio = valid && span > 0 ? (now - min) / span : 0;

    const warn = this.warnAt, danger = this.dangerAt, explicit = this.tone;
    let status: MeterTone = explicit ?? 'accent';
    if (!explicit && valid && (warn !== undefined || danger !== undefined)) {
      const descending = warn !== undefined && danger !== undefined && warn > danger;
      status = descending
        ? (now <= danger ? 'danger' : now <= warn ? 'warn' : 'ok')
        : (danger !== undefined && now >= danger ? 'danger' : warn !== undefined && now >= warn ? 'warn' : 'ok');
    }

    const fmt = this.format, unit = this.unit;
    const text = !valid ? '—'
      : fmt === 'percent' ? formatValue(ratio, 'percent')
      : fmt ? formatValue(now, fmt, unit ? { unit } : undefined)
      : unit ? `${formatNumber(now, { maxDecimals: 1 })} ${unit}` : formatNumber(now, { maxDecimals: 1 });

    this.dataset['status'] = status;
    this.toggleAttribute('data-empty', !valid);
    const label = this.label;
    if (label) this.setAttribute('aria-label', label);
    this.setAttribute('aria-valuemin', String(min));
    this.setAttribute('aria-valuemax', String(max));
    this.setAttribute('aria-valuenow', String(now));
    this.setAttribute('aria-valuetext', valid ? text : 'No data');

    this._lbl!.textContent = label;
    this._val!.textContent = text;
    this._fill.style.setProperty('--_ratio', ratio.toFixed(4));
    const placeTick = (el: HTMLSpanElement, at: number | undefined): void => {
      const show = at !== undefined && span > 0 && at > min && at < max;
      el.hidden = !show;
      if (show) el.style.setProperty('--_at', `${(((at - min) / span) * 100).toFixed(2)}%`);
    };
    placeTick(this._wTick!, warn);
    placeTick(this._dTick!, danger);
  }
}

export function defineMeter(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-meter')) customElements.define('imp-meter', ImpMeter);
}
defineMeter();
