// Shared compact 32x32 radial arc dial helper (styled via `[data-imp-dial]` in `./icon.css`).

import { MISSING_VALUE } from '../core/format';
import { svgEl } from './element';

/** Semantic tone applied to standalone `[data-imp-dial]` stages (omit to inherit `currentColor`). */
export type DialTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

/** Reusable DOM handle returned by `createDialStage` for in-place `preserveDom` updates. */
export interface DialStageHandle {
  readonly stage: HTMLSpanElement;
  readonly dial: SVGSVGElement;
  readonly arc: SVGPathElement;
  readonly pct: HTMLSpanElement;
  readonly num: HTMLSpanElement;
  readonly sym: HTMLSpanElement;
}

/** Formats the compact numeric label centered inside the dial (without `%`), keeping non-zero `<0.5%` distinct from `0%`. */
export function formatDialPctNumber(pct: number | null, blocked = false): string | null {
  if (blocked) return '100';
  if (pct === null || !Number.isFinite(pct)) return null;
  if (pct <= 0) return '0';
  return String(Math.round(pct) || '<1');
}

const setOpt = (el: Element, k: string, v: string | null | undefined): void => {
  if (v != null && v !== '') el.setAttribute(k, v);
  else el.removeAttribute(k);
};

/** Creates an `aria-hidden` 32x32 radial arc dial stage with centered `tabular-nums` readout. */
export function createDialStage(doc: Document): DialStageHandle {
  const sp = (part: string, hide = false): HTMLSpanElement => {
    const el = doc.createElement('span');
    el.setAttribute('data-part', `dial-${part}`);
    if (hide) el.setAttribute('aria-hidden', 'true');
    return el;
  };
  const dial = svgEl(doc, 'svg', {
    viewBox: '0 0 32 32', width: '32', height: '32', fill: 'none', 'aria-hidden': 'true', 'data-part': 'dial',
  });
  // 270-degree arc centered at (16, 16), radius 14, sweeping 135deg -> 405deg.
  const base = { d: 'M 6.1 25.9 A 14 14 0 1 1 25.9 25.9', pathLength: '100', 'stroke-linecap': 'round' };
  const arc = svgEl(doc, 'path', { ...base, 'stroke-width': '2.1', 'stroke-dasharray': '0 100', 'data-part': 'dial-arc', hidden: '' });
  dial.append(svgEl(doc, 'path', { ...base, 'stroke-width': '2', 'data-part': 'dial-track' }), arc);
  const pct = sp('pct', true), num = sp('pct-num'), sym = sp('pct-sym'), stage = sp('stage', true);
  num.textContent = MISSING_VALUE;
  sym.hidden = true;
  pct.append(num, sym);
  stage.setAttribute('data-imp-dial', '');
  stage.append(dial, pct);
  return { stage, dial, arc, pct, num, sym };
}

/** Updates a dial stage in place, distinguishing verified `0%` from absent `null` (`—`). */
export function syncDialStage(
  h: DialStageHandle,
  fraction: number | null,
  rawPct?: number | null,
  blocked = false,
  tone?: DialTone,
): void {
  const { stage, dial, arc, pct, num, sym } = h;
  const ok = fraction !== null && Number.isFinite(fraction);
  const c = ok ? Math.min(1, Math.max(0, fraction)) : 0;
  const raw = ok ? (rawPct != null && Number.isFinite(rawPct) ? Math.max(0, rawPct) : c * 100) : 0;
  const r = Math.round(c * 1000) / 10;
  const fill = ok ? (raw > 0 ? Math.max(0.1, r) : r) : 0;
  const ns = ok ? (formatDialPctNumber(raw, blocked) ?? MISSING_VALUE) : MISSING_VALUE;
  setOpt(stage, 'data-tone', tone);
  setOpt(dial, 'data-gauge', ok ? String(c) : null);
  setOpt(dial, 'data-fill-pct', ok ? String(fill) : null);
  arc.toggleAttribute('hidden', fill <= 0);
  arc.style.display = fill > 0 ? '' : 'none';
  arc.setAttribute('stroke-dasharray', `${fill} 100`);
  pct.toggleAttribute('data-empty', !ok);
  pct.toggleAttribute('data-wide', ok && ns.length >= 3);
  num.textContent = ns;
  sym.textContent = ok ? '%' : '';
  sym.hidden = !ok;
}
