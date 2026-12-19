// <imp-sparkline> — inline axis-free micro-chart (ui/SPEC.md §7.1, §7.3 #51).
import { formatNumber } from '../core/format';

export type SparklineValues = readonly (number | null)[] | Float32Array | Float64Array;
export type SparklineKind = 'line' | 'area' | 'bar';
export type SparklineBaseline = 'auto' | 'zero';
export type SparklineTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';

const NS = 'http://www.w3.org/2000/svg', W = 96, H = 24, P = 2;
const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const svgEl = <K extends keyof SVGElementTagNameMap>(t: K, part?: string): SVGElementTagNameMap[K] => {
  const n = document.createElementNS(NS, t); if (part) n.dataset['part'] = part; return n;
};

export class ImpSparkline extends HTMLElement {
  static readonly observedAttributes = ['kind', 'baseline', 'tone', 'threshold', 'label', 'values'];
  private _vals: SparklineValues = [];
  private _svg: SVGSVGElement | null = null;

  get values(): SparklineValues { return this._vals; }
  set values(v: SparklineValues) { this._vals = v ?? []; this._render(); }
  get kind(): SparklineKind { const v = this.getAttribute('kind'); return v === 'area' || v === 'bar' ? v : 'line'; }
  set kind(v: SparklineKind) { this.setAttribute('kind', v === 'area' || v === 'bar' ? v : 'line'); }
  get baseline(): SparklineBaseline { return this.getAttribute('baseline') === 'zero' ? 'zero' : 'auto'; }
  set baseline(v: SparklineBaseline) { this.setAttribute('baseline', v === 'zero' ? 'zero' : 'auto'); }
  get tone(): SparklineTone { const v = this.getAttribute('tone'); return v && TONES.has(v) ? (v as SparklineTone) : 'accent'; }
  set tone(v: SparklineTone) { this.setAttribute('tone', TONES.has(v) ? v : 'accent'); }
  get threshold(): number | undefined {
    const r = this.getAttribute('threshold'), n = r === null || r === '' ? NaN : Number(r);
    return Number.isFinite(n) ? n : undefined;
  }
  set threshold(v: number | undefined) {
    if (v !== undefined && Number.isFinite(v)) this.setAttribute('threshold', String(v)); else this.removeAttribute('threshold');
  }
  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }

  connectedCallback(): void {
    for (const k of ['values', 'kind', 'baseline', 'tone', 'threshold', 'label'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) {
        const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v;
      }
    }
    if (!this._svg) {
      const s = (this._svg = svgEl('svg')); s.setAttribute('viewBox', `0 0 ${W} ${H}`);
      s.setAttribute('preserveAspectRatio', 'none'); s.setAttribute('aria-hidden', 'true'); this.appendChild(s);
    }
    this.setAttribute('role', 'img');
    const attrVals = this.getAttribute('values');
    if (attrVals && !this._vals.length) this._vals = attrVals.split(',').map((t) => (t.trim() === '' ? null : Number(t)));
    this._render();
  }

  attributeChangedCallback(n: string, pv: string | null, nx: string | null): void {
    if (pv === nx) return;
    if (n === 'values' && nx !== null) this._vals = nx ? nx.split(',').map((t) => (t.trim() === '' ? null : Number(t))) : [];
    this._render();
  }

  private _render(): void {
    const svg = this._svg; if (!svg || !this.isConnected) return;
    const vs = this._vals, th = this.threshold, kind = this.kind, n = vs.length;
    let lo = Infinity, hi = -Infinity, cnt = 0, last = NaN, lastX = 0, lastY = 0;
    for (let i = 0; i < n; i++) {
      const v = vs[i]; if (typeof v === 'number' && Number.isFinite(v)) { cnt++; last = v; if (v < lo) lo = v; if (v > hi) hi = v; }
    }
    const dLo = lo, dHi = hi;
    if (cnt && (this.baseline === 'zero' || kind === 'bar')) { if (lo > 0) lo = 0; if (hi < 0) hi = 0; }
    if (cnt && th !== undefined) { if (th < lo) lo = th; if (th > hi) hi = th; }
    this.toggleAttribute('data-empty', !cnt);
    this.setAttribute('aria-label', cnt
      ? `${this.label || 'Sparkline'}: ${formatNumber(last)} (min ${formatNumber(dLo)}, max ${formatNumber(dHi)})`
      : `${this.label || 'Sparkline'}: no data`);
    svg.replaceChildren();
    if (!cnt) {
      const ln = svgEl('line', 'empty');
      ln.setAttribute('x1', `${P}`); ln.setAttribute('x2', `${W - P}`); ln.setAttribute('y1', `${H / 2}`); ln.setAttribute('y2', `${H / 2}`);
      svg.appendChild(ln); return;
    }
    const iw = W - P * 2, ih = H - P * 2, sp = hi - lo;
    const yOf = (v: number): number => (sp ? P + ih - ((v - lo) / sp) * ih : H / 2);
    const zy = yOf(Math.min(hi, Math.max(lo, 0)));
    if (th !== undefined) {
      const rl = svgEl('line', 'threshold'), ty = yOf(th).toFixed(2);
      rl.setAttribute('x1', `${P}`); rl.setAttribute('x2', `${W - P}`); rl.setAttribute('y1', ty); rl.setAttribute('y2', ty);
      svg.appendChild(rl);
    }
    if (kind === 'bar') {
      const step = iw / Math.max(1, n), bw = Math.max(1, step * 0.72);
      for (let i = 0; i < n; i++) {
        const v = vs[i]; if (typeof v !== 'number' || !Number.isFinite(v)) continue;
        const r = svgEl('rect', 'bar'), y = yOf(v);
        r.setAttribute('x', (P + i * step + (step - bw) / 2).toFixed(2)); r.setAttribute('width', bw.toFixed(2));
        r.setAttribute('y', Math.min(y, zy).toFixed(2)); r.setAttribute('height', Math.max(1, Math.abs(zy - y)).toFixed(2));
        svg.appendChild(r);
      }
      return;
    }
    const runs: [number, number][][] = [];
    let cur: [number, number][] = [];
    for (let i = 0; i < n; i++) {
      const v = vs[i];
      if (typeof v === 'number' && Number.isFinite(v)) {
        lastX = n < 2 ? W / 2 : P + (i / (n - 1)) * iw; lastY = yOf(v); cur.push([lastX, lastY]);
      } else if (cur.length) { runs.push(cur); cur = []; }
    }
    if (cur.length) runs.push(cur);
    for (const run of runs) if (run.length > 1) {
      const d = run.map(([x, y], j) => `${j ? 'L' : 'M'}${x.toFixed(2)} ${y.toFixed(2)}`).join(' ');
      if (kind === 'area') {
        const a = svgEl('path', 'area');
        a.setAttribute('d', `${d} L${run[run.length - 1]![0].toFixed(2)} ${zy.toFixed(2)} L${run[0]![0].toFixed(2)} ${zy.toFixed(2)} Z`);
        svg.appendChild(a);
      }
      const ln = svgEl('path', 'line'); ln.setAttribute('d', d); svg.appendChild(ln);
    }
    const dot = svgEl('circle', 'dot');
    dot.setAttribute('cx', lastX.toFixed(2)); dot.setAttribute('cy', lastY.toFixed(2)); dot.setAttribute('r', '2');
    svg.appendChild(dot);
  }
}

export function defineSparkline(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-sparkline')) customElements.define('imp-sparkline', ImpSparkline);
}
defineSparkline();
