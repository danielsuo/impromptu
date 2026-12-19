// Cohort-S Component #50: <imp-kpi> — editorial stat card w/ honest nulls, CVD polarity & 0-reparent sparkline slot (ui/SPEC.md §7.3 #50).
import { type DrivableHandle, type JsonObject, type JsonValue, attachDrivable } from '../core/drivable';
import { type FormatKind, MISSING_VALUE, formatBytes, formatCount, formatDuration, formatNumber, formatPercent, formatRate, formatSI, formatValue } from '../core/format';

export const IMP_KPI_TAG = 'imp-kpi' as const;
export type KpiValue = number | string | Date | null | undefined;
export type KpiPolarity = 'up-good' | 'up-bad' | 'neutral';
export type KpiCompleteness = 'exact' | 'partial' | 'stale' | 'unknown';
export type KpiDeltaTone = 'ok' | 'danger' | 'neutral';
export type KpiDeltaDirection = 'up' | 'down' | 'flat';
export interface FormattedKpiValue { readonly text: string; readonly unitText: string; readonly missing: boolean; }
export interface ResolvedKpiDelta { readonly text: string; readonly glyph: '▲' | '▼' | '—'; readonly direction: KpiDeltaDirection; readonly tone: KpiDeltaTone; }
export interface CompletenessCue { readonly label: string; readonly glyph: string; readonly tone: 'warn' | 'neutral'; }

const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;
const FMTS = new Set<string>(['number', 'compact', 'si', 'bytes', 'iec', 'percent', 'rate', 'duration', 'date', 'reltime', 'missing']);
const POLS = new Set<string>(['up-good', 'up-bad', 'neutral']), COMPS = new Set<string>(['exact', 'partial', 'stale', 'unknown']);
const UPGRADE = ['label', 'value', 'format', 'unit', 'delta', 'deltaLabel', 'polarity', 'completeness'] as const;
const CUES: Readonly<Record<Exclude<KpiCompleteness, 'exact'>, CompletenessCue>> = Object.freeze({
  partial: { label: 'Partial', glyph: '◐', tone: 'warn' }, stale: { label: 'Stale', glyph: '◷', tone: 'warn' }, unknown: { label: 'Unknown', glyph: '?', tone: 'neutral' },
});
const MISS: FormattedKpiValue = Object.freeze({ text: MISSING_VALUE, unitText: '', missing: true });
let kpiSeq = 0;

export function formatKpiValue(value: KpiValue, format?: FormatKind, unit?: string): FormattedKpiValue {
  if (value == null || format === 'missing') return MISS;
  const u = (unit ?? '').trim();
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return MISS;
    if (format === 'si' || format === 'rate') return { text: formatValue(value, format, u ? { unit: u } : undefined), unitText: '', missing: false };
    const text = format ? formatValue(value, format) : formatNumber(value);
    return text === MISSING_VALUE ? MISS : { text, unitText: u, missing: false };
  }
  if (value instanceof Date) {
    const text = Number.isNaN(value.getTime()) ? MISSING_VALUE : formatValue(value, format === 'reltime' ? 'reltime' : 'date');
    return text === MISSING_VALUE ? MISS : { text, unitText: u, missing: false };
  }
  const s = String(value); if (!s.trim()) return MISS;
  const text = format === 'date' || format === 'reltime' ? formatValue(s, format) : s;
  return text === MISSING_VALUE ? MISS : { text, unitText: u, missing: false };
}
export function resolveKpiDelta(delta: number | null | undefined, polarity: KpiPolarity = 'neutral', format?: FormatKind, unit?: string): ResolvedKpiDelta | null {
  if (typeof delta !== 'number' || !Number.isFinite(delta)) return null;
  const d = delta === 0 ? 0 : delta, direction: KpiDeltaDirection = d > 0 ? 'up' : d < 0 ? 'down' : 'flat';
  const glyph: '▲' | '▼' | '—' = direction === 'up' ? '▲' : direction === 'down' ? '▼' : '—';
  const tone: KpiDeltaTone = direction === 'flat' || polarity === 'neutral' ? 'neutral' : (polarity === 'up-good') === (direction === 'up') ? 'ok' : 'danger';
  const sign = { signDisplay: 'exceptZero' as const }, u = (unit ?? '').trim(), uo = u ? { ...sign, unit: u } : sign;
  const text = format === 'percent' ? formatPercent(d, sign) : format === 'compact' ? formatCount(d, sign)
    : format === 'si' ? formatSI(d, uo) : format === 'rate' ? formatRate(d, uo)
    : format === 'bytes' || format === 'iec' ? formatBytes(d, { ...sign, base: format === 'iec' ? 'iec' : 'si' })
    : format === 'duration' ? `${d > 0 ? '+' : ''}${formatDuration(d)}` : formatNumber(d, sign);
  return { text, glyph, direction, tone };
}
export const describeKpiCompleteness = (c?: KpiCompleteness): CompletenessCue | null => (!c || c === 'exact' ? null : CUES[c]);
const parseVal = (r: string | null): KpiValue => { const t = r?.trim() ?? ''; if (!t) return null; if (/^[+-]?(?:Infinity|NaN)$/.test(t)) return NaN; const n = Number(t); return Number.isFinite(n) && (!/^[+-]?\d+$/.test(t) || Number.isSafeInteger(n)) ? n : r; };

export class ImpKpi extends BaseEl {
  static readonly observedAttributes = ['label', 'value', 'format', 'unit', 'delta', 'delta-label', 'polarity', 'completeness', 'aria-label'] as const;
  #value: KpiValue = null; #hasVal = false; #delta: number | null | undefined = undefined; #hasDelta = false;
  #syncing = false; #uid = 0; #ac: AbortController | null = null; #drv: DrivableHandle | null = null;
  #hdr: HTMLDivElement | null = null; #lblEl: HTMLSpanElement | null = null; #compEl: HTMLSpanElement | null = null;
  #valEl: HTMLSpanElement | null = null; #unitEl: HTMLSpanElement | null = null; #foot: HTMLDivElement | null = null;
  #deltaEl: HTMLSpanElement | null = null; #glyphEl: HTMLSpanElement | null = null; #deltaValEl: HTMLSpanElement | null = null; #deltaLblEl: HTMLSpanElement | null = null;

  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { this.#attr('label', v ? String(v) : null); }
  get value(): KpiValue { return this.#hasVal ? this.#value : parseVal(this.getAttribute('value')); }
  set value(v: KpiValue) { this.#hasVal = true; this.#value = v; this.#render(); this.#drv?.bumpEpoch(); }
  get format(): FormatKind | undefined { const f = this.getAttribute('format'); return f && FMTS.has(f) ? (f as FormatKind) : undefined; }
  set format(v: FormatKind | undefined) { this.#attr('format', v && FMTS.has(v) ? v : null); }
  get unit(): string | undefined { return this.getAttribute('unit') || undefined; }
  set unit(v: string | undefined) { this.#attr('unit', v ? String(v) : null); }
  get delta(): number | null | undefined { if (this.#hasDelta) return this.#delta; const r = this.getAttribute('delta'), n = r !== null && r.trim() ? Number(r) : NaN; return Number.isFinite(n) ? n : undefined; }
  set delta(v: number | null | undefined) {
    this.#hasDelta = true; this.#delta = v; this.#syncing = true;
    if (typeof v === 'number' && Number.isFinite(v)) this.setAttribute('delta', String(v)); else this.removeAttribute('delta');
    this.#syncing = false; this.#render(); this.#drv?.bumpEpoch();
  }
  get deltaLabel(): string | undefined { return this.getAttribute('delta-label') || undefined; }
  set deltaLabel(v: string | undefined) { this.#attr('delta-label', v ? String(v) : null); }
  get polarity(): KpiPolarity { const p = this.getAttribute('polarity'); return p && POLS.has(p) ? (p as KpiPolarity) : 'neutral'; }
  set polarity(v: KpiPolarity) { this.#attr('polarity', POLS.has(v) ? v : 'neutral'); }
  get completeness(): KpiCompleteness | undefined { const c = this.getAttribute('completeness'); return c && COMPS.has(c) ? (c as KpiCompleteness) : undefined; }
  set completeness(v: KpiCompleteness | undefined) { this.#attr('completeness', v && COMPS.has(v) ? v : null); }
  #attr(n: string, v: string | null): void { if (v === null) this.removeAttribute(n); else if (this.getAttribute(n) !== v) this.setAttribute(n, v); }

  connectedCallback(): void {
    const bag = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    if (this.#ac && !this.#ac.signal.aborted) return;
    const ac = (this.#ac = new AbortController());
    if (!this.#hdr) {
      const doc = this.ownerDocument, mk = <K extends keyof HTMLElementTagNameMap>(t: K, p: string): HTMLElementTagNameMap[K] => { const el = doc.createElement(t); el.dataset['part'] = p; return el; };
      while (!this.#uid || doc.getElementById(`imp-kpi-lbl-${this.#uid}`)) this.#uid = ++kpiSeq;
      this.#hdr = mk('div', 'header'); this.#lblEl = mk('span', 'label'); this.#lblEl.id = `imp-kpi-lbl-${this.#uid}`; this.#compEl = mk('span', 'completeness'); this.#hdr.append(this.#lblEl, this.#compEl);
      const body = mk('div', 'body'); this.#valEl = mk('span', 'value'); this.#unitEl = mk('span', 'unit'); body.append(this.#valEl, this.#unitEl);
      this.#foot = mk('div', 'footer'); this.#deltaEl = mk('span', 'delta'); this.#glyphEl = mk('span', 'delta-glyph'); this.#glyphEl.setAttribute('aria-hidden', 'true');
      this.#deltaValEl = mk('span', 'delta-value'); this.#deltaEl.append(this.#glyphEl, this.#deltaValEl); this.#deltaLblEl = mk('span', 'delta-label'); this.#foot.append(this.#deltaEl, this.#deltaLblEl);
      this.prepend(this.#hdr, body, this.#foot); // 0-reparent: [slot|data-slot="sparkline"] stays direct child.
      if (!this.hasAttribute('role')) this.setAttribute('role', 'group');
    }
    this.#render();
    this.#drv = attachDrivable(this, {
      kind: 'imp-kpi', key: () => this.dataset['key'] ?? this.id, label: () => this.label.trim() || this.getAttribute('aria-label')?.trim() || 'KPI',
      state: (): JsonObject => {
        const raw = this.value, fv = formatKpiValue(raw, this.format, this.unit), d = resolveKpiDelta(this.delta, this.polarity, this.format, this.unit);
        const jv: JsonValue = fv.missing ? null : raw instanceof Date ? raw.toISOString() : raw === 0 ? 0 : (raw as number | string);
        return { label: this.label, value: jv, formatted: fv.unitText ? `${fv.text} ${fv.unitText}` : fv.text, missing: fv.missing,
          format: this.format ?? null, unit: this.unit ?? null, delta: typeof this.delta === 'number' && Number.isFinite(this.delta) ? (this.delta === 0 ? 0 : this.delta) : null,
          deltaText: d ? `${d.glyph} ${d.text}` : null, deltaTone: d?.tone ?? null, deltaDirection: d?.direction ?? null, deltaLabel: this.deltaLabel ?? null,
          polarity: this.polarity, completeness: this.completeness ?? 'exact', hasSparkline: Boolean(this.querySelector(':scope > [slot="sparkline"], :scope > [data-slot="sparkline"]')) };
      },
    }, { signal: ac.signal });
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { if (this.isConnected) return; this.#ac?.abort(); this.#ac = null; this.#drv = null; }
  attributeChangedCallback(name: string, o: string | null, n: string | null): void {
    if (o === n || this.#syncing) return;
    if (name === 'value') { this.#hasVal = true; this.#value = parseVal(n); } else if (name === 'delta') { this.#hasDelta = false; this.#delta = undefined; }
    if (this.#ac) { this.#render(); this.#drv?.bumpEpoch(); }
  }
  #render(): void {
    if (!this.#hdr || !this.isConnected) return;
    const lbl = this.label.trim(), fv = formatKpiValue(this.value, this.format, this.unit), d = resolveKpiDelta(this.delta, this.polarity, this.format, this.unit);
    const dl = (this.deltaLabel ?? '').trim(), comp = this.completeness, cue = describeKpiCompleteness(comp);
    this.#lblEl!.textContent = lbl;
    if (lbl && !this.hasAttribute('aria-label')) this.setAttribute('aria-labelledby', this.#lblEl!.id);
    else if (this.getAttribute('aria-labelledby') === this.#lblEl!.id) this.removeAttribute('aria-labelledby');
    this.#compEl!.hidden = !cue; this.#compEl!.textContent = cue ? `${cue.glyph} ${cue.label}` : '';
    if (cue) this.#compEl!.dataset['tone'] = cue.tone; else delete this.#compEl!.dataset['tone'];
    if (comp) this.dataset['completeness'] = comp; else delete this.dataset['completeness'];
    this.#valEl!.textContent = fv.text; this.toggleAttribute('data-missing', fv.missing); this.#unitEl!.textContent = fv.unitText; this.#unitEl!.hidden = !fv.unitText;
    this.#deltaEl!.hidden = !d; this.#glyphEl!.textContent = d?.glyph ?? ''; this.#deltaValEl!.textContent = d?.text ?? '';
    if (d) { this.#deltaEl!.dataset['tone'] = d.tone; this.#deltaEl!.dataset['direction'] = d.direction; } else { delete this.#deltaEl!.dataset['tone']; delete this.#deltaEl!.dataset['direction']; }
    this.#deltaLblEl!.textContent = dl; this.#deltaLblEl!.hidden = !dl; this.#foot!.hidden = !d && !dl;
  }
}

export function defineKpi(): typeof ImpKpi { if (typeof customElements !== 'undefined' && !customElements.get(IMP_KPI_TAG)) customElements.define(IMP_KPI_TAG, ImpKpi); return ImpKpi; }
defineKpi();

