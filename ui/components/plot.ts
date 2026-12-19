// Flagship Exemplar #12: <imp-plot> — Light-DOM 2D chart (ui/SPEC.md §1.2, §2.2, §2.5, §7.2.2).

import { attachDrivable, type DrivableHandle, type DrivableSpec, type JsonObject } from '../core/drivable';
import { copyText, formatDate, formatNumber, formatValue, type FormatKind } from '../core/format';
import {
  type BandScale, type Column, type ContinuousScale,
  type MarkerShape, type NumericColumn, type PlotRingBuffer, type ScaleType,
  type SeriesStats, type SeriesStyle,
  computeContinuousDomain, computeSeriesStats, createBandScale,
  createContinuousScale, createPlotRingBuffer, decimateDotBins, decimateM4,
  decimateRectAgg, ensureSortedIndices, findNearestPoint, inferScaleType,
  hasIndexGap, isBaselineSeriesName, isPlotRingBuffer, resolveSeriesStyle, stackDiverging,
} from '../core/plot_math';
import { type ResolvedTheme, onThemeChange, resolveTheme } from '../theme/index';

export { createPlotRingBuffer, isPlotRingBuffer };
export type { Column, MarkerShape, NumericColumn, PlotRingBuffer, ScaleType, SeriesStats };

export type MarkType = 'line' | 'area' | 'bar' | 'dot' | 'rule' | 'band' | 'rect' | 'text';
export type PlotTone = 'accent' | 'ok' | 'warn' | 'danger' | 'info' | 'muted';
export type PlotCompleteness = 'complete' | 'partial-cache' | 'stale-offline';
export type PlotBrushMode = 'none' | 'x' | 'xy';
export type PlotRamp = 'categorical' | 'sequential' | 'diverging';

export interface PlotMark {
  readonly type: MarkType;
  readonly data: Readonly<Record<string, Column>> | PlotRingBuffer;
  readonly x?: string;
  readonly x2?: string;
  readonly y?: string;
  readonly y2?: string;
  readonly series?: string;
  readonly fill?: string;
  readonly curve?: 'linear' | 'step' | 'monotone';
  readonly stack?: boolean;
  readonly gapMs?: number;
  readonly tone?: PlotTone;
  readonly label?: string;
}

export interface AxisSpec {
  readonly type?: ScaleType;
  readonly domain?: readonly [number, number] | readonly string[];
  readonly format?: FormatKind;
  readonly unit?: string;
  readonly label?: string;
  readonly grid?: boolean;
  readonly symlogConstant?: number;
}

export interface PlotColorSpec {
  readonly ramp?: PlotRamp;
  readonly domain?: readonly [number, number];
}

export interface PlotProps {
  readonly marks: readonly PlotMark[];
  readonly x?: AxisSpec;
  readonly y?: AxisSpec;
  readonly color?: PlotColorSpec;
  readonly tz?: 'local' | 'utc' | string;
  readonly syncKey?: string;
  readonly brush?: PlotBrushMode;
  readonly legend?: boolean;
  readonly title?: string;
  readonly completeness?: PlotCompleteness;
}

export interface PlotZoom {
  readonly x?: readonly [number, number];
  readonly y?: readonly [number, number];
}

export interface PlotHit {
  readonly series: string;
  readonly index: number;
  readonly x: number;
  readonly y: number;
  readonly px: number;
  readonly py: number;
  readonly color: string;
  readonly xLabel?: string;
}

interface Series {
  k: string; m: PlotMark; st: SeriesStyle; c: string;
  xc: Column | null; x2: Column | null; yc: Column | null; y2: Column | null; fc: Column | null;
  xk: readonly string[] | null; yk: readonly string[] | null; lb: readonly string[] | null;
  n: number; ord: Uint32Array | null; hide: boolean; slot: number;
  b0: Float64Array | null; b1: Float64Array | null;
}


const SIMPLE = ['marks', 'x', 'y', 'color', 'tz', 'legend', 'title', 'completeness', 'syncKey', 'brush'] as const;
const ATTRS = Object.fromEntries(SIMPLE.slice(4).map((k) => [k === 'syncKey' ? 'sync-key' : k, k])) as Readonly<Record<string, (typeof SIMPLE)[number]>>;
const syncBus = new Map<string, { ps: Set<ImpPlot>; raf: number; src: ImpPlot | null; x: number | null }>();
export const getPlotSyncPeerCount = (key: string): number => syncBus.get(key)?.ps.size ?? 0;
const syncLink = (k: string, q: ImpPlot, add: boolean): void => {
  const g = syncBus.get(k);
  if (k) add ? (g ? g.ps.add(q) : syncBus.set(k, { ps: new Set([q]), raf: 0, src: null, x: null }))
    : g && (g.ps.delete(q), g.src === q && (g.src = null), g.ps.size || (cancelAnimationFrame(g.raf), syncBus.delete(k)));
};

const el = <K extends keyof HTMLElementTagNameMap>(t: K, c?: string, s?: string, q?: Element): HTMLElementTagNameMap[K] => {
  const n = document.createElement(t); if (c) n.className = c; if (s) n.textContent = s; q?.append(n); return n;
};
const fin = Number.isFinite, { abs, ceil, max, min, round } = Math, DS = 'data-streaming', DL = 'data-stream-locked', isRb = isPlotRingBuffer;
const num = (c: Column, i: number): number => (typeof c[i] === 'number' ? c[i] as number : NaN);
const clp = (v: number, a: number, b: number): number => (v < a ? a : v > b ? b : v);
const isPair = (v: unknown): v is readonly [number, number] => Array.isArray(v) && v.length === 2 && v.every((x) => typeof x === 'number' && fin(x));
const isStr = (c: Column | null | undefined): c is readonly string[] => Array.isArray(c) && typeof c.find((v) => v != null) === 'string';
const fmt = (v: number, sp: AxisSpec | undefined, sc: ContinuousScale | null, tz: string): string => {
  if (!sc) return formatNumber(v);
  if (sp?.format) return formatValue(v, sp.format, sp.unit ? { unit: sp.unit, tz } : { tz });
  if (sc.type === 'time') return formatDate(v, { style: abs(sc.domain[1] - sc.domain[0]) <= 1728e5 ? 'time' : 'short', tz });
  const a = abs(v), s = a && (a >= 1e6 || a < 1e-3) ? formatValue(v, 'si') : formatNumber(v, { maxDecimals: a >= 100 ? 0 : 2 });
  return sp?.unit ? `${s} ${sp.unit}` : s;
};
const pxVars = (n: HTMLElement, m: Record<string, number>): void => { for (const k in m) n.style.setProperty(`--_${k}`, `${m[k]}px`); };

function glyph(c: CanvasRenderingContext2D, m: MarkerShape, x: number, y: number, r: number): void {
  if (m === 'square') { c.fillRect(x - r, y - r, r * 2, r * 2); return; }
  c.beginPath();
  if (m === 'circle' || m === 'ring') { c.arc(x, y, r, 0, 6.3); m === 'ring' ? c.stroke() : c.fill(); }
  else if (m === 'cross' || m === 'plus') { const d = m === 'cross' ? r : 0; c.moveTo(x - r, y - d); c.lineTo(x + r, y + d); c.moveTo(x + d, y - r); c.lineTo(x - d, y + r); c.stroke(); }
  else { const dm = m === 'diamond'; c.moveTo(x, y - r * 1.2); c.lineTo(x + r, dm ? y : y + r); if (dm) c.lineTo(x, y + r * 1.2); c.lineTo(x - r, dm ? y : y + r); c.fill(); }
}

function trace(c: CanvasRenderingContext2D, xs: number[], ys: number[], cv: string, mono: boolean): void {
  const n = xs.length; c.moveTo(xs[0]!, ys[0]!);
  if (mono && n > 2) {
    const sl = (i: number): number => (ys[i + 1]! - ys[i]!) / ((xs[i + 1]! - xs[i]!) || 1);
    const tg = (i: number): number => (!i ? sl(0) : i > n - 2 ? sl(n - 2) : sl(i - 1) * sl(i) > 0 ? (sl(i - 1) + sl(i)) / 2 : 0);
    for (let i = 0; i < n - 1; i++) { const a = xs[i]!, b = xs[i + 1]!, h = (b - a) / 3; c.bezierCurveTo(a + h, ys[i]! + tg(i) * h, b - h, ys[i + 1]! - tg(i + 1) * h, b, ys[i + 1]!); }
  } else for (let i = 1; i < n; i++) { if (cv === 'step') c.lineTo(xs[i]!, ys[i - 1]!); c.lineTo(xs[i]!, ys[i]!); }
}

function makeCtl(host: ImpPlot, addDom: (...ns: Node[]) => void) {
  const p: {
    marks: readonly PlotMark[]; x?: AxisSpec; y?: AxisSpec; color?: PlotColorSpec;
    tz: string; syncKey: string; brush: PlotBrushMode; legend?: boolean; title: string; completeness: PlotCompleteness;
  } = { marks: [], tz: 'local', syncKey: '', brush: 'none', title: '', completeness: 'complete' };
  const hid = new Set<string>(), ordMap = new WeakMap<object, Uint32Array | null>(), rUns: (() => void)[] = [];
  let w = 0, h = 0, l = 50, pw = 0, ph = 0, ser: Series[] = [], m4 = new Int32Array(0), cur = -1, ms = 0, rev = 0, raf = 0, drop = 0;
  let showTbl = false, hlk = false, lDirty = true, zm: PlotZoom | null = null, frz: [readonly [number, number], readonly [number, number]] | null = null;
  let solo: string | null = null, b0: [number, number] | null = null, xs: ContinuousScale | null = null, ys: ContinuousScale | null = null;
  let xb: BandScale | null = null, yb: BandScale | null = null, hx: number | null = null, err: string | null = null, rdy = false;
  let hdr!: HTMLElement, ttl!: HTMLElement, bdg!: HTMLElement, leg!: HTMLElement, rst!: HTMLButtonElement, tbl!: HTMLButtonElement;
  let stg!: HTMLElement, cv!: HTMLCanvasElement, g2: CanvasRenderingContext2D | null = null, ov!: HTMLElement;
  let ch!: HTMLElement, dot!: HTMLElement, br!: HTMLElement, tipEl!: HTMLElement, msg!: HTMLElement, tw!: HTMLElement, tb!: HTMLTableElement;
  let ac: AbortController | null = null, ro: ResizeObserver | null = null, unTh: (() => void) | null = null, drv: DrivableHandle | null = null;
  let sMemo: [number, JsonObject[]] | null = null, stR: DOMRect | null = null;
  const T = 12;

  const locked = (): boolean => !!(b0 || hlk || zm);
  const bump = (leg?: boolean): void => { rev++; if (leg) lDirty = true; drv?.bumpEpoch(); };
  const sched = (): void => { if (host.isConnected) raf ||= requestAnimationFrame(() => { raf = 0; render(); }); };
  const emit = (k: string, detail: unknown): void => { host.dispatchEvent(new CustomEvent(k, { bubbles: true, composed: true, detail })); };
  const xPx = (s: Series, i: number): number => s.xc && xs ? xs.scale(num(s.xc, i)) : s.xk && xb ? (xb.center(s.xk[i] ?? '') ?? NaN) : NaN;
  const slen = (s: Series): number => (s.ord ? s.ord.length : s.n);
  const ramp = (t: ResolvedTheme, v: number, d: readonly [number, number]): string => {
    const [a, b] = p.color?.domain ?? d, u = b === a ? 0.5 : clp((v - a) / (b - a), 0, 1);
    return p.color?.ramp === 'diverging' ? t.sampleDiverging(u * 2 - 1) : t.sampleSequential(u);
  };
  const bAttr = (): void => { p.brush === 'none' ? host.removeAttribute('brush') : host.getAttribute('brush') !== p.brush && host.setAttribute('brush', p.brush); };
  const setProp = (k: (typeof SIMPLE)[number], v: unknown): void => {
    if (k === 'syncKey') {
      const s = typeof v === 'string' ? v : '';
      if (s !== p.syncKey) { if (host.isConnected) syncLink(p.syncKey, host, false); p.syncKey = s; if (host.isConnected) syncLink(s, host, true); }
      return;
    }
    if (k === 'brush') { p.brush = v === 'x' || v === 'xy' ? v : 'none'; if (host.isConnected) bAttr(); return; }
    (p as Record<string, unknown>)[k] = k === 'marks' ? (Array.isArray(v) ? v : []) : k === 'tz' ? (typeof v === 'string' && v ? v : 'local') : k === 'title' ? (typeof v === 'string' ? v : '')
      : k === 'completeness' ? (v === 'partial-cache' || v === 'stale-offline' ? v : 'complete') : k === 'legend' ? (v == null ? undefined : v !== false && v !== 'false') : v;
    if (k === 'marks') rings();
    bump(k === 'marks' || k === 'legend'); sched();
  };
  const rings = (): void => {
    rUns.splice(0).forEach((u) => u());
    if (host.isConnected) new Set(p.marks.map((m) => m.data).filter(isRb)).forEach((rb) => rUns.push(rb.subscribe(() => { bump(); sched(); })));
  };
  const rows = (cap: number, fn: (sk: string, x: string | number, y: number, xs0: boolean) => void): void => {
    let n = 0;
    for (const s of ser) if (!s.hide && s.slot >= 0) for (let i = 0, m = slen(s), st = cap ? max(1, ceil(m / cap)) : 1; i < m && (!cap || n < cap); i += st, n++) {
      const k = s.ord ? s.ord[i]! : i; fn(s.k, s.xk ? (s.xk[k] ?? '') : s.xc ? num(s.xc, k) : k, s.yc ? num(s.yc, k) : NaN, !!(s.xc && !s.xk));
    }
  };
  const csv = (): string => {
    const q = (v: string | number): string => (/[",\r\n]/.test(`${v}`) ? `"${`${v}`.replaceAll('"', '""')}"` : `${v}`), o = ['series,x,y'];
    rows(0, (sk, x, y) => o.push(`${q(sk)},${q(typeof x === 'number' && !fin(x) ? '' : x)},${fin(y) ? y : ''}`)); return o.join('\n');
  };
  const hitsAt = (xv: number): PlotHit[] => !xs || !ys ? [] : ser.flatMap((s) => {
    const q = !s.hide && s.slot >= 0 && s.xc && s.yc ? findNearestPoint(s.xc, s.yc, xv, { order: s.ord, xMin: min(...xs!.domain), xMax: max(...xs!.domain) }) : null;
    const px = q ? xs!.scale(q.x) : NaN, py = q ? ys!.scale(s.b1 ? s.b1[q.index]! : q.y) : NaN;
    return q && fin(px + py) ? [{ series: s.k, index: q.index, x: q.x, y: q.y, px, py, color: s.c }] : [];
  });
  const hitTest = (sx: number): PlotHit[] => {
    if (pw <= 0 || ph <= 0 || !ys) return [];
    if (!xb) return xs ? hitsAt(xs.invert(clp(sx, l, l + pw))) : [];
    const cat = xb.invert(sx), cx = cat !== undefined ? xb.center(cat) : undefined;
    return cx === undefined ? [] : ser.flatMap((s) => {
      const i = !s.hide && s.xk && s.yc ? s.xk.indexOf(cat!) : -1, y = i >= 0 ? num(s.yc!, i) : NaN;
      return fin(y) ? [{ series: s.k, index: i, x: i, y, px: cx, py: ys!.scale(s.b1 ? s.b1[i]! : y), color: s.c, xLabel: cat! }] : [];
    });
  };
  const tip = (hs: readonly PlotHit[] | null, pub?: boolean): void => {
    const h0 = hs?.[0], g = pub ? syncBus.get(p.syncKey) : undefined; if (!rdy) return;
    ch.hidden = dot.hidden = tipEl.hidden = !h0;
    if (h0) {
      pxVars(ov, { x: h0.px, y: h0.py }); dot.style.setProperty('--_c', h0.color);
      tipEl.replaceChildren(el('small', '', h0.xLabel ?? fmt(h0.x, p.x, xs, p.tz)),
        ...hs!.map((q) => { const r = el('div'); el('span', '', q.series, r); el('strong', '', fmt(q.y, p.y, ys, p.tz), r); return r; }));
      pxVars(tipEl, { x: h0.px > l + pw * 0.58 ? max(4, h0.px - 148) : min(w - 120, h0.px + 10), y: clp(h0.py - 18, T + 2, T + ph - 44) });
    }
    hx = h0 && h0.xLabel === undefined ? h0.x : null;
    if (g && g.ps.size > 1) { g.src = host; g.x = hx; g.raf ||= requestAnimationFrame(() => { const s = g.src; g.raf = 0; g.src = null; g.ps.forEach((q) => q !== s && q._sync(g.x)); }); }
  };
  const setZoom = (nx: PlotZoom | null, fire = true): void => {
    zm = nx && (nx.x || nx.y) ? nx : null; host.toggleAttribute('data-brushed', !!(zm));
    if (!zm || !locked()) frz = null;
    bump(); render();
    if (fire) { syncBus.get(p.syncKey)?.ps.forEach((q) => q !== host && q.setZoom(zm, false)); emit('imp-select', { domain: zm }); }
  };
  const toggle = (name: string, iso = false): void => {
    if (iso) { hid.clear(); solo = solo === name ? null : (ser.forEach((s) => s.slot >= 0 && s.k !== name && hid.add(s.k)), name); }
    else { solo = null; hid.delete(name) || hid.add(name); }
    bump(true); render(); emit('imp-series-toggle', { series: name, hidden: [...hid], isolated: solo });
  };

  const mkAxis = (yAx: boolean, sp: AxisSpec | undefined, rng: [number, number], fb: ScaleType, pin?: readonly [number, number]): [ContinuousScale | null, BandScale | null] => {
    const tp = sp?.type ?? fb;
    if (tp === 'band' || tp === 'ordinal')
      return [null, createBandScale(Array.isArray(sp?.domain) && !isPair(sp.domain) ? [...sp.domain] : [...new Set(ser.flatMap((s) => (yAx ? s.yk : s.xk) ?? []))], [min(...rng), max(...rng)])];
    const calc = (): [number, number] => {
      const r = computeContinuousDomain(ser.flatMap((s) => s.hide ? [] : (!yAx ? [s.xc, s.x2] : s.b1 ? [s.b0, s.b1] : [s.yc, s.y2]).filter((c): c is Column => !!(c))), tp,
        { includeZero: yAx && tp === 'linear' && ser.some((s) => !s.hide && (s.m.type === 'bar' || s.b1)) });
      drop += r.droppedNonPositive;
      const d: [number, number] = [r.domain[0], r.domain[1]], pd = (d[1] - d[0]) * 0.04;
      if (yAx && tp === 'linear' && ser.some((s) => s.m.type !== 'rect')) { if (d[0]) d[0] -= pd; d[1] += pd; }
      return d;
    };
    const d: [number, number] = pin ? [pin[0], pin[1]] : isPair(sp?.domain) ? (tp === 'log' && calc(), [sp.domain[0], sp.domain[1]]) : calc();
    return [createContinuousScale(tp, d, rng, { tz: p.tz, ...(sp?.symlogConstant !== undefined ? { constant: sp.symlogConstant } : {}) }), null];
  };

  const paint = (ctx: CanvasRenderingContext2D, s: Series, t: ResolvedTheme, hc: boolean): void => {
    const tp = s.m.type, fd = s.fc && (tp === 'dot' || tp === 'rect') ? computeContinuousDomain([s.fc], 'linear', { padDegenerate: false }).domain : null;
    const fBox = (x0: number, x1: number, y0: number, y1: number, str?: boolean): void => {
      const rx = min(x0, x1), ry = min(y0, y1), rw = max(1, abs(x1 - x0)), rh = max(1, abs(y1 - y0));
      if (fin(x0 + x1 + y0 + y1)) { ctx.fillRect(rx, ry, rw, rh); if (str) ctx.strokeRect(rx, ry, rw, rh); }
    };
    const span = (ks: readonly string[] | null, bd: BandScale | null, c1: Column | null, c2: Column | null, sc: ContinuousScale | null, d: number, i: number): [number, number] => {
      const v = ks && bd ? bd.scale(ks[i] ?? '') : undefined, a = c1 && sc ? sc.scale(num(c1, i)) : NaN;
      return v !== undefined ? [v, v + bd!.bandwidth] : [a, c2 && sc ? sc.scale(num(c2, i)) : a + d];
    };
    ctx.save(); ctx.fillStyle = ctx.strokeStyle = s.c;

    if (tp === 'line' || tp === 'area' || (tp === 'band' && s.xc && s.yc && s.y2)) {
      const yc = s.b1 ?? s.yc, xc = s.xc, gap = s.m.gapMs, cv = s.m.curve ?? 'linear', fill = tp !== 'line';
      if (!ys || !yc) { ctx.restore(); return; }
      const dec = !!(xc && xs && slen(s) > max(8, pw * 2)), mono = cv === 'monotone' && !dec, xGap = !!(!dec && s.ord && xc && s.ord.length < xc.length);
      let idxs: Int32Array | Uint32Array | null = s.ord, cnt = slen(s);
      if (dec && xc && xs) {
        if (m4.length < pw * 4 + 16) m4 = new Int32Array(pw * 4 + 16);
        ({ indices: idxs, count: cnt } = decimateM4(xc, yc, xs, pw, { order: s.ord, out: m4, ...(gap !== undefined ? { gapMs: gap } : {}) }));
      }
      const bc = s.b0 ?? s.y2, dLo = min(...ys.domain), zy = ys.scale(ys.type === 'log' ? dLo : clp(0, dLo, max(...ys.domain)));
      const runs: [number[], number[], number[]][] = [];
      let rx: number[] = [], ry: number[] = [], rb: number[] = [], x0 = NaN, pk = -1;
      const cut = (): void => { if (rx.length) { runs.push([rx, ry, rb]); rx = []; ry = []; rb = []; } };
      for (let i = 0; i < cnt; i++) {
        const k = idxs ? idxs[i]! : i, xv = k < 0 ? NaN : xc ? num(xc, k) : k;
        if (xGap && hasIndexGap(xc!, pk, k)) { cut(); x0 = NaN; }
        pk = k;
        const px = k < 0 ? NaN : xc && xs ? xs.scale(xv) : xPx(s, k), py = k < 0 ? NaN : ys.scale(num(yc, k)), by = fill && bc && k >= 0 ? ys.scale(num(bc, k)) : zy;
        if (!fin(px + py) || (tp === 'band' && !fin(by))) { cut(); x0 = NaN; continue; }
        if (!dec && gap && gap > 0 && xv - x0 > gap) cut();
        rx.push(px); ry.push(py); if (fill) rb.push(fin(by) ? by : zy); x0 = xv;
      }
      cut();
      if (fill) {
        ctx.globalAlpha = tp !== 'band' && !s.y2 && t.scheme === 'dark' ? 0.24 : 0.18;
        for (const [ax, ay, ab] of runs) if (tp !== 'band' || ax.length > 1) {
          ctx.beginPath(); trace(ctx, ax, ay, cv, mono);
          for (let j = ax.length - 1; j >= 0; j--) { if (cv === 'step' && j < ax.length - 1) ctx.lineTo(ax[j + 1]!, ab[j]!); ctx.lineTo(ax[j]!, ab[j]!); }
          ctx.fill();
        }
        ctx.globalAlpha = 1;
      }
      if (tp !== 'band') {
        ctx.lineWidth = hc ? 2.25 : 1.75; ctx.lineJoin = ctx.lineCap = 'round'; ctx.setLineDash([...s.st.dash]); ctx.beginPath();
        for (const [ax, ay] of runs) if (ax.length > 1) trace(ctx, ax, ay, cv, mono);
        ctx.stroke(); ctx.setLineDash([]);
        for (const [ax, ay] of runs) if (ax.length === 1) glyph(ctx, s.st.marker, ax[0]!, ay[0]!, 3);
      }
    } else if (tp === 'band') {
      ctx.globalAlpha = 0.16;
      for (let i = 0; i < s.n; i++) s.yc && s.y2 && ys ? fBox(l, l + pw, ys.scale(num(s.yc, i)), ys.scale(num(s.y2, i))) : s.xc && s.x2 && xs && fBox(xs.scale(num(s.xc, i)), xs.scale(num(s.x2, i)), T, T + ph);
    } else if (tp === 'bar') {
      ctx.strokeStyle = t.colors['--imp-surface-2']; ctx.lineWidth = hc ? 1.5 : 1;
      const str = !!(hc || s.b1), yc = s.b1 ?? s.yc, bc = s.b0 ?? s.y2;
      if (s.yk && yb && s.xc && xs) for (let i = 0, z = xs.scale(0); i < s.n; i++) fBox(s.x2 ? xs.scale(num(s.x2, i)) : z, xs.scale(num(s.xc, i)), ...span(s.yk, yb, null, null, null, 0, i), str);
      else if (ys && yc) {
        const yz = ys.scale(ys.type === 'log' ? min(...ys.domain) : 0), ps = !s.m.stack && xb ? ser.filter((q) => !q.hide && q.m.type === 'bar' && !q.m.stack) : [s];
        const full = xb ? xb.bandwidth : clp((pw / (s.n || 1)) * 0.72, 2, 28), bw = full / ps.length, gi = max(0, ps.indexOf(s));
        for (let i = 0; i < s.n; i++) {
          const [a, b] = span(s.xk, xb, s.xc, s.x2, xs, full, i), x0 = s.xk ? a + gi * bw : s.x2 ? a : a - full / 2;
          fBox(x0, s.xk ? x0 + bw : s.x2 ? b : x0 + full, bc ? ys.scale(num(bc, i)) : yz, ys.scale(num(yc, i)), str);
        }
      }
    } else if (tp === 'dot' && ys && s.yc) {
      ctx.lineWidth = hc ? 2 : 1.5; const r = hc ? 3.5 : 3;
      if (s.xc && xs && s.n > 800 && !fd) {
        const b = decimateDotBins(s.xc, s.yc, xs, ys, pw, ph, 3), dn = Math.log1p(b.maxCount || 1);
        for (let i = 0; i < b.bins; i++) { ctx.globalAlpha = 0.28 + 0.72 * (Math.log1p(b.counts[i]!) / dn); glyph(ctx, s.st.marker, b.bx[i]!, b.by[i]!, r); }
      } else for (let i = 0; i < s.n; i++) {
        const px = xPx(s, i), py = ys.scale(num(s.yc, i)), fv = s.fc ? num(s.fc, i) : 0;
        if (fin(px + py + fv)) { if (fd) ctx.fillStyle = ctx.strokeStyle = ramp(t, fv, fd); glyph(ctx, s.st.marker, px, py, r); }
      }
    } else if (tp === 'rect') {
      if (s.xc && s.yc && !s.x2 && !s.y2 && xs && ys && s.n > 400) {
        const a = decimateRectAgg(s.xc, s.yc, s.fc ?? undefined, xs, ys, pw, ph);
        for (let i = 0; i < a.length; i++) { ctx.fillStyle = ramp(t, a.values[i]!, [a.min, a.max]); ctx.fillRect(l + a.gx[i]! * a.cellW, T + a.gy[i]! * a.cellH, ceil(a.cellW), ceil(a.cellH)); }
      } else for (let i = 0, n = s.n || 1; i < s.n; i++) {
        const fv = s.fc ? num(s.fc, i) : 0;
        if (fin(fv)) { if (fd) ctx.fillStyle = ramp(t, fv, fd); fBox(...span(s.xk, xb, s.xc, s.x2, xs, max(4, pw / n), i), ...span(s.yk, yb, s.yc, s.y2, ys, max(4, ph / n), i)); }
      }
    } else if (tp === 'rule') {
      ctx.lineWidth = hc ? 1.75 : 1.25;
      if (/warn|danger|muted/.test(s.m.tone ?? '')) ctx.setLineDash([4, 3]);
      ctx.beginPath(); let lx = NaN, ly = NaN; const hz = !!(s.yc && !s.xc);
      for (let i = 0; i < s.n; i++) {
        const px = s.xc && xs ? xs.scale(num(s.xc, i)) : NaN, py = s.yc && ys ? ys.scale(num(s.yc, i)) : NaN;
        if (hz && fin(py)) { ctx.moveTo(l, (ly = (py | 0) + 0.5)); ctx.lineTo(l + pw, ly); lx = l + pw - 4; ly -= 4; }
        else if (!s.yc && fin(px)) { ctx.moveTo((lx = (px | 0) + 0.5), T); ctx.lineTo(lx, T + ph); lx += 4; ly = T + 11; }
        else if (fin(px + py)) { ctx.moveTo(px, py); ctx.lineTo(s.x2 && xs ? xs.scale(num(s.x2, i)) : px, s.y2 && ys ? ys.scale(num(s.y2, i)) : py); }
      }
      ctx.stroke();
      if (s.m.label && !s.lb && fin(lx + ly)) { ctx.textAlign = hz ? 'right' : 'left'; ctx.fillText(s.m.label, lx, max(T + 10, ly)); }
    } else if (tp === 'text') {
      ctx.textBaseline = 'bottom'; ctx.lineWidth = 3; ctx.strokeStyle = t.colors['--imp-surface-2'];
      for (let i = 0; i < s.n; i++) {
        const lb = s.lb ? (s.lb[i] ?? '') : (s.m.label ?? ''), px = lb ? xPx(s, i) : NaN, py = s.yc && ys ? ys.scale(num(s.yc, i)) : s.yk && yb ? (yb.center(s.yk[i] ?? '') ?? NaN) : NaN;
        if (fin(px + py)) { const rt = px > l + pw - 48, tx = rt ? px - 4 : px + 4, ty = max(T + 12, py - 3); ctx.textAlign = rt ? 'right' : 'left'; ctx.strokeText(lb, tx, ty); ctx.fillText(lb, tx, ty); }
      }
    }
    ctx.restore();
  };

  const fillTbl = (): void => {
    const hd = el('thead'), hr = el('tr', '', '', hd), bd = el('tbody');
    ['Series', p.x?.label ?? 'X', p.y?.label ?? 'Y'].forEach((s) => el('th', '', s, hr));
    rows(200, (sk, x, y, xs0) => { const tr = el('tr', '', '', bd); [sk, xs0 ? fmt(x as number, p.x, xs, p.tz) : `${x}`, fin(y) ? fmt(y, p.y, ys, p.tz) : '—'].forEach((s) => el('td', '', s, tr)); });
    tb.replaceChildren(hd, bd);
  };

  const render = (): void => {
    if (!rdy || !host.isConnected) return;
    cancelAnimationFrame(raf); raf = 0; stR = null;
    const t0 = performance.now();
    try {
      const t = resolveTheme(host), dpr = max(1, fin(devicePixelRatio) ? devicePixelRatio : 1), d0 = resolveSeriesStyle(0, '', 1);
      if (w <= 0 || h <= 0) ({ width: w, height: h } = stg.getBoundingClientRect());
      ttl.textContent = p.title; ttl.hidden = !p.title; rst.hidden = !zm;
      let slot = 0, decN = 0, pts = 0, live = false;
      ser = [];
      p.marks.forEach((m, mi) => {
        const tp = m.type, rb = isRb(m.data) ? m.data : null, rec = rb ? null : m.data as Readonly<Record<string, Column>>, br2 = tp === 'band' || tp === 'rect';
        const raw = (k?: string): Column | null => !k ? null : rb ? (rb.columns().includes(k) ? rb.readInto(k) : null) : (rec![k] ?? null);
        const xk = m.x ?? ((tp === 'rule' && m.y) || ((tp === 'rule' || tp === 'band') && !raw('x')) ? undefined : 'x'), yk = m.y ?? ((tp === 'rule' && m.x) || ((tp === 'rule' || tp === 'band') && !raw('y')) ? undefined : 'y');
        const gc = rec && m.series ? raw(m.series) : null, rl = rec && m.label ? raw(m.label) : null, gs = new Map<string, number[] | null>();
        if (isStr(gc)) gc.forEach((k, i) => { const a = gs.get(k); a ? a.push(i) : gs.set(k, [i]); }); else gs.set((!rl && m.label) || yk || xk || `${tp}-${mi + 1}`, null);
        const sub = (c: Column | null, is: number[] | null): Column | null => !c || !is ? c : isStr(c) ? is.map((i) => c[i] ?? '') : Float64Array.from(is, (i) => num(c, i));
        const dec = !!(rb || isStr(gc) || (tp !== 'rule' && tp !== 'band' && tp !== 'text'));
        for (const [k, is] of gs) {
          const rx = sub(raw(xk), is), ry = sub(raw(yk), is), x2 = sub(raw(m.x2 ?? (br2 ? 'x2' : undefined)), is), y2 = sub(raw(m.y2 ?? (br2 ? 'y2' : undefined)), is);
          const sx = isStr(rx) ? rx : null, sy = isStr(ry) ? ry : null, xc = sx ? null : rx, hide = hid.has(k);
          let ord: Uint32Array | null = null;
          if (xc && tp !== 'rule' && tp !== 'text') ord = rb ? ensureSortedIndices(xc) : ordMap.has(xc) ? ordMap.get(xc)! : (ordMap.set(xc, (ord = ensureSortedIndices(xc))), ord);
          const n = max(rx?.length ?? 0, ry?.length ?? 0, x2?.length ?? 0, y2?.length ?? 0);
          live ||= !!(rb); if (!hide) pts += n; if (dec) decN++;
          ser.push({ k, m, st: d0, c: '', xc, x2, yc: sy ? null : ry, y2, fc: sub(raw(m.fill), is), xk: sx, yk: sy, lb: isStr(rl) ? sub(rl, is) as string[] : null, n, ord, hide, slot: dec ? (isBaselineSeriesName(k) ? 1e9 : slot++) : -1, b0: null, b1: null });
        }
      });
      const hc = t.contrast === 'more' || t.forcedColors;
      for (const s of ser) {
        const fb = s.slot >= 0 ? ((s.st = resolveSeriesStyle(s.slot, s.k, decN, decN > 1 || hc)), t.chart[s.st.colorIndex]) : t.colors[s.m.type === 'rule' ? '--imp-border-strong' : s.m.type === 'text' ? '--imp-fg' : '--imp-accent'];
        s.c = s.m.tone ? t.colors[s.m.tone === 'muted' ? '--imp-fg-muted' : (`--imp-${s.m.tone}` as const)] : fb;
      }
      for (const tp of ['bar', 'area'] as const) {
        const sg = ser.filter((s) => !s.hide && s.m.type === tp && s.m.stack && s.yc);
        if (sg.length) stackDiverging(sg.map((s) => s.yc!)).layers.forEach((ly, i) => { sg[i]!.b0 = ly.y0; sg[i]!.b1 = ly.y1; });
      }
      if (lDirty) {
        lDirty = false;
        const uniq = [...new Map(ser.filter((s) => s.slot >= 0).map((s) => [s.k, s])).values()];
        leg.hidden = !(p.legend ?? uniq.length > 1) || !uniq.length;
        leg.replaceChildren(...(leg.hidden ? [] : uniq.map((s) => {
          const b = el('button'); b.type = 'button'; b.dataset['series'] = s.k;
          b.setAttribute('aria-pressed', `${!s.hide}`); b.style.setProperty('--_c', s.c);
          if (s.st.dash.length) b.dataset['dash'] = `${s.st.dash}`;
          if (s.m.type === 'dot') b.dataset['dot'] = '';
          b.append(el('i'), s.k); return b;
        })));
      }
      host.toggleAttribute(DS, live); host.toggleAttribute(DL, live && locked());

      drop = 0;
      if (p.marks.length) {
        l = p.y?.label ? 62 : 50; pw = max(0, (w - l - 14) | 0); ph = max(0, (h - T - (p.x?.label ? 40 : 26)) | 0);
        pxVars(ov, { t: T, p: ph }); if (pw <= 2 || ph <= 2) return;
        const lk = live && locked() ? frz : null, x1 = l + pw, y1 = T + ph;
        [xs, xb] = mkAxis(false, p.x, [l, x1], ser.some((s) => s.xk) ? 'band' : inferScaleType(ser.find((s) => s.xc)?.xc ?? undefined), zm?.x ?? lk?.[0]);
        [ys, yb] = mkAxis(true, p.y, [y1, T], ser.some((s) => s.yk) ? 'band' : 'linear', zm?.y ?? lk?.[1]);
        if (live && !locked() && xs && ys) frz = [xs.domain, ys.domain];
        const bw = max(1, round(w * dpr)), bh = max(1, round(h * dpr)), ctx = g2;
        if (cv.width !== bw) cv.width = bw;
        if (cv.height !== bh) cv.height = bh;
        if (ctx) {
          ctx.save(); ctx.scale(dpr, dpr); ctx.clearRect(0, 0, w, h);
          if (t.forcedColors) { ctx.fillStyle = t.colors['--imp-surface-2']; ctx.fillRect(0, 0, w, h); }
          ctx.lineWidth = hc ? 1.5 : 1; ctx.strokeStyle = t.colors['--imp-border']; ctx.fillStyle = t.colors['--imp-fg-muted'];
          ctx.font = `11px ${t.fontSans}`; ctx.beginPath();
          const bLbl = (bd: BandScale | null, n: number, fn: (c: string, q: number) => void): void =>
            bd?.domain.forEach((c, i, a) => i % max(1, ceil(a.length / max(2, n))) || fn(c, bd.center(c) ?? 0));
          const cLbl = (sc: ContinuousScale | null, sp: AxisSpec | undefined, n: number, a: number, b: number, fn: (q: number, s: string) => void): void =>
            sc?.ticks(n).forEach((v) => { const q = round(sc.scale(v)) + 0.5; if (q >= a - 1 && q <= b + 1) fn(q, fmt(v, sp, sc, p.tz)); });
          ctx.textAlign = 'right';
          cLbl(ys, p.y, clp((ph / 38) | 0, 2, 6), T, y1, (q, s) => { if (p.y?.grid !== false) { ctx.moveTo(l, q); ctx.lineTo(x1, q); } ctx.fillText(s, l - 6, q + 3.5); });
          if (!ys) bLbl(yb, (ph / 20) | 0, (c, q) => ctx.fillText(c.slice(0, 8), l - 6, q + 3.5));
          ctx.textAlign = 'center'; let rx = 0;
          cLbl(xs, p.x, clp((pw / 76) | 0, 2, 8), l, x1, (q, s) => { if (p.x?.grid) { ctx.moveTo(q, T); ctx.lineTo(q, y1); } const d = s.length * 4, u = clp(q, l + d, x1 - d); if (u - d >= rx) { ctx.fillText(s, u, y1 + 15); rx = u + d; } });
          if (!xs) bLbl(xb, (pw / 56) | 0, (c, q) => ctx.fillText(c, q, y1 + 15));
          ctx.globalAlpha = 0.55; ctx.stroke(); ctx.globalAlpha = 1;
          ctx.beginPath(); ctx.moveTo(l, y1 + 0.5); ctx.lineTo(x1, y1 + 0.5); ctx.stroke();
          if (p.x?.label) ctx.fillText(p.x.label, l + pw / 2, h - 4);
          if (p.y?.label) { ctx.save(); ctx.translate(10, T + ph / 2); ctx.rotate(-1.5708); ctx.fillText(p.y.label, 0, 0); ctx.restore(); }
          ctx.beginPath(); ctx.rect(l, T, pw, ph); ctx.clip();
          ser.forEach((s) => !s.hide && s.n && paint(ctx, s, t, hc));
          ctx.restore();
        }
      } else g2?.clearRect(0, 0, cv.width, cv.height);

      const note = [p.completeness !== 'complete' ? p.completeness : '', drop ? `${drop} ≤0` : ''].filter(Boolean).join(' · ');
      bdg.hidden = !(bdg.textContent = note);
      err = null; msg.removeAttribute('role'); msg.hidden = !(msg.textContent = host.loading ? 'Loading…' : pts ? '' : 'No data');
      const vis = ser.filter((s) => !s.hide && s.slot >= 0 && slen(s)), f = vis[0], fn = f ? slen(f) : 0, lv = f?.yc ? num(f.yc, f.ord ? f.ord[fn - 1]! : fn - 1) : NaN;
      host.setAttribute('aria-label', [p.title || 'Plot', vis.length ? `${vis.length} series` : msg.textContent,
        vis.length && ys ? `${fmt(ys.domain[0], p.y, ys, p.tz)}..${fmt(ys.domain[1], p.y, ys, p.tz)}` : '',
        f && fin(lv) ? `${f.k} ${fmt(lv, p.y, ys, p.tz)}` : '', note].filter(Boolean).join(', '));
      if (showTbl) fillTbl();
      if (hx != null && xs) tip(hitsAt(hx));
    } catch (e) { msg.setAttribute('role', 'alert'); msg.hidden = !(msg.textContent = err = e instanceof Error ? e.message : 'Error'); }
    finally { ms = performance.now() - t0; }
  };

  const unmount = (): void => {
    cancelAnimationFrame(raf); raf = 0; stR = null; rUns.splice(0).forEach((u) => u()); syncLink(p.syncKey, host, false);
    ro?.disconnect(); unTh?.(); ac?.abort(); ro = unTh = ac = drv = b0 = null; hlk = false;
  };

  const mount = (): void => {
    if (!rdy) {
      rdy = true; hdr = el('header'); ttl = el('strong', '', '', hdr); bdg = el('span', 'bg', '', hdr);
      const ctl = el('nav', '', '', hdr), btn = (a: string, tx: string): HTMLButtonElement => { const b = el('button', '', tx, ctl); b.type = 'button'; b.dataset['action'] = a; return b; };
      leg = el('div', 'lg', '', ctl); rst = btn('reset', 'Reset'); tbl = btn('table', 'Table'); btn('csv', 'CSV');
      stg = el('div', 'st'); cv = el('canvas', '', '', stg); g2 = cv.getContext('2d'); ov = el('div', 'ov', '', stg);
      bdg.hidden = rst.hidden = true; tbl.setAttribute('aria-expanded', 'false');
      stg.tabIndex = 0; stg.setAttribute('role', 'group'); stg.setAttribute('aria-label', 'Plot area'); cv.setAttribute('aria-hidden', 'true');
      const sub = (k: string): HTMLElement => { const n = el('div', k, '', ov); n.hidden = true; return n; };
      ch = sub('ch'); dot = sub('dt'); br = sub('br'); tipEl = sub('tp'); msg = sub('ms');
      tw = el('div', 'tw'); tw.hidden = true; tb = el('table', '', '', tw); addDom(hdr, stg, tw);
    }
    if (ac) unmount();
    const signal = (ac = new AbortController()).signal, hr = host as unknown as Record<string, unknown>;
    for (const k of ['loading', 'disabled']) if (Object.hasOwn(host, k)) { const v = hr[k]; delete hr[k]; hr[k] = v; }
    bAttr(); host.setAttribute('role', 'figure');
    const pt = (e: PointerEvent): [number, number] => { const r = (stR ??= stg.getBoundingClientRect()); return [e.clientX - r.left, e.clientY - r.top]; };
    const box = (a: [number, number], b: [number, number]): [number, number, number, number] => {
      const xy = p.brush === 'xy', x0 = clp(min(a[0], b[0]), l, l + pw), x1 = clp(max(a[0], b[0]), l, l + pw);
      const y0 = xy ? clp(min(a[1], b[1]), T, T + ph) : T, y1 = xy ? clp(max(a[1], b[1]), T, T + ph) : T + ph;
      pxVars(br, { x: x0, y: y0, w: max(1, x1 - x0), h: max(1, y1 - y0) }); br.hidden = false; return [x0, x1, y0, y1];
    };
    const unlock = (): void => { const live = host.hasAttribute(DS), lk = locked(); host.toggleAttribute(DL, live && lk); if (!lk) { frz = null; if (live) sched(); } };
    const on = <K extends keyof HTMLElementEventMap>(k: K, fn: (e: HTMLElementEventMap[K]) => void): void => stg.addEventListener(k, fn, { signal });
    addEventListener('scroll', () => { stR = null; }, { capture: true, passive: true, signal });
    on('pointermove', (e) => !host.disabled && (b0 ? box(b0, pt(e)) : (hlk = true, tip(hitTest(pt(e)[0]), true))));
    on('pointerleave', () => { stR = null; if (!b0) { tip(null, true); if (hlk) { hlk = false; unlock(); } } hlk = false; });
    on('pointerdown', (e) => {
      stR = null; const q = pt(e); if (host.disabled || p.brush === 'none' || e.button || !xs || q[0] < l || q[0] > l + pw) return;
      try { stg.setPointerCapture(e.pointerId); } catch { /* synthetic */ }
      host.toggleAttribute(DL, host.hasAttribute(DS)); box((b0 = q), q);
    });
    on('pointerup', (e) => {
      if (!b0) return;
      const [x0, x1, y0, y1] = box(b0, pt(e)); b0 = null; br.hidden = true;
      const inv = (sc: ContinuousScale | null, a: number, b: number): [number, number] | undefined => {
        const u = sc ? sc.invert(a) : NaN, v = sc ? sc.invert(b) : NaN; return abs(b - a) >= 4 && fin(u + v) && u !== v ? [u, v] : undefined;
      };
      const x = inv(xs, x0, x1), y = p.brush === 'xy' ? inv(ys, y1, y0) : undefined;
      x ? setZoom(y ? { x, y } : { x }) : unlock();
    });
    on('pointercancel', () => { b0 = null; hlk = false; br.hidden = true; unlock(); });
    on('dblclick', () => zm && setZoom(null));
    on('keydown', (e) => {
      const k = e.key, br = p.brush !== 'none', s = ser.find((q) => !q.hide && q.slot >= 0 && slen(q)), sn = s ? slen(s) : 0, at = (i: number): number => (s?.ord ? s.ord[i]! : i);
      if (host.disabled) return;
      if (k === 'Escape') { tip(null, true); if (zm) { setZoom(null); e.preventDefault(); } }
      else if (s && /^(Arrow(Left|Right)|Home|End)$/.test(k)) {
        e.preventDefault();
        const pv = clp(cur, 0, sn - 1), rt = k[5] === 'R', st = e.shiftKey && br ? max(1, (sn * 0.1) | 0) : 1;
        let nx = k === 'Home' ? 0 : k === 'End' ? sn - 1 : clp(pv + (rt ? st : -st), 0, sn - 1);
        if (e.shiftKey && !br && s.yc && k[0] === 'A') for (let i = 0, m = rt ? -Infinity : Infinity; i < sn; i++) { const v = num(s.yc, at(i)); if (rt ? v > m : v < m) { m = v; nx = i; } }
        cur = nx;
        const v0 = e.shiftKey && br && s.xc && nx !== pv ? num(s.xc, at(min(pv, nx))) : NaN, v1 = fin(v0) ? num(s.xc!, at(max(pv, nx))) : NaN;
        fin(v0 + v1) && v0 !== v1 ? setZoom({ x: [v0, v1] }) : tip(hitTest(xPx(s, at(nx))), true);
      } else if (br && xs && /^[+=-]$/.test(k)) {
        e.preventDefault(); const [a, b] = xs.range, m = (a + b) / 2, r = ((b - a) / 2) * (k === '-' ? 1.5 : 0.65), u = xs.invert(m - r), v = xs.invert(m + r);
        if (fin(u + v) && u !== v) setZoom({ x: [u, v] });
      }
    });
    hdr.addEventListener('click', (e) => {
      const b = (e.target as Element | null)?.closest('button'), sk = b?.dataset['series']; let a = b?.dataset['action'];
      if (!b || host.disabled) return;
      sk !== undefined ? toggle(sk, !e.shiftKey) : a === 'reset' ? setZoom(null)
        : a === 'table' ? (tbl.setAttribute('aria-expanded', `${(showTbl = !showTbl)}`), (tw.hidden = !showTbl) || fillTbl())
        : (void copyText(a = csv()), emit('imp-export-csv', { csv: a }));
    }, { signal });
    if (typeof ResizeObserver === 'function') (ro = new ResizeObserver((es) => {
      stR = null; const r = es.at(-1)?.contentRect; if (r && (r.width !== w || r.height !== h)) { w = r.width; h = r.height; sched(); }
    })).observe(stg);
    unTh = onThemeChange(() => { lDirty = true; sched(); });
    syncLink(p.syncKey, host, true); rings(); lDirty = true;
    const zRun = (nx: PlotZoom | null) => { const pv = zm; setZoom(nx); return { value: { brush: zm }, undo: () => setZoom(pv), redo: () => setZoom(nx) }; };
    const cmd = (s: string, run: NonNullable<DrivableSpec['commands']>[number]['run'], ro0?: boolean): NonNullable<DrivableSpec['commands']>[number] => {
      const id = `plot.${s}`; return { id, title: id, description: id, door: ro0 ? 'read' : 'two-way', capabilities: [ro0 ? 'ui.read' : 'ui.select'], run };
    };
    drv = attachDrivable(host, {
      kind: 'imp-plot', label: () => p.title || 'Plot',
      state: () => (sMemo?.[0] === rev || (sMemo = [rev, ser.filter((s) => s.slot >= 0).slice(0, 12).map((s) => ({ name: s.k, visible: !s.hide, ...computeSeriesStats(s.yc ?? []) }))]),
        { title: p.title, xDomain: xs?.domain ?? xb?.domain ?? null, yDomain: ys?.domain ?? yb?.domain ?? null, brush: zm ? { x: zm.x ?? null, y: zm.y ?? null } : null, hiddenSeries: [...hid], streamLocked: locked(), completeness: p.completeness, error: err, series: sMemo[1] }),
      commands: [
        cmd('zoom', (a) => zRun({ ...(isPair(a['x']) ? { x: a['x'] } : {}), ...(isPair(a['y']) ? { y: a['y'] } : {}) })),
        cmd('reset_zoom', () => zRun(null)),
        cmd('toggle_series', (a) => {
          const ph0 = [...hid], ps = solo, nm = typeof a['series'] === 'string' ? a['series'] : '', iso = a['isolate'] === true;
          if (nm) toggle(nm, iso);
          return { value: { hiddenSeries: [...hid] }, undo: () => { hid.clear(); ph0.forEach((k) => hid.add(k)); solo = ps; bump(true); render(); }, redo: () => nm && toggle(nm, iso) };
        }),
        cmd('export_csv', () => ({ csv: csv() }), true),
      ],
    }, { signal });
    render();
  };

  const hr = host as unknown as Record<string, unknown>;
  for (const k of SIMPLE) { const has = Object.hasOwn(host, k), v = hr[k]; Object.defineProperty(host, k, { get: () => p[k], set: (u: unknown) => setProp(k, u) }); if (has) setProp(k, v); }
  Object.assign(host, {
    setZoom, resetZoom: (e = true) => setZoom(null, e), toggleSeries: toggle, exportCsv: csv, hitTest, renderNow: render,
    _sync: (x: number | null) => { if (!host.isConnected || x === null || !xs) tip(null); else { tip(hitsAt(x)); hx = x; } },
  });
  return [mount, unmount, (n: string, nx: string | null) => (ATTRS[n] ? setProp(ATTRS[n]!, nx) : n === 'loading' ? (host.loading = nx !== null) : sched()), () => [zm, ms, locked()] as const] as const;
}

export class ImpPlot extends HTMLElement {
  static readonly observedAttributes = [...Object.keys(ATTRS), 'disabled', 'loading', 'aria-busy'];
  declare marks: readonly PlotMark[]; declare x: AxisSpec | undefined; declare y: AxisSpec | undefined; declare color: PlotColorSpec | undefined;
  declare tz: string; declare legend: boolean | undefined; declare title: string; declare completeness: PlotCompleteness;
  declare syncKey: string; declare brush: PlotBrushMode;
  declare setZoom: (z: PlotZoom | null, emit?: boolean) => void; declare resetZoom: (emit?: boolean) => void;
  declare toggleSeries: (name: string, isolate?: boolean) => void; declare exportCsv: () => string;
  declare hitTest: (stageX: number) => readonly PlotHit[]; declare renderNow: () => void; declare _sync: (x: number | null) => void;
  readonly _ = makeCtl(this, (...ns) => super.append(...ns));
  get loading(): boolean { return this.getAttribute('aria-busy') === 'true'; }
  set loading(v: boolean) { v ? this.setAttribute('aria-busy', 'true') : this.removeAttribute('aria-busy'); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', v); }
  get zoom(): PlotZoom | null { return this._[3]()[0]; }
  get lastDrawMs(): number { return this._[3]()[1]; }
  get streamLocked(): boolean { return this._[3]()[2]; }
  setProps(p: PlotProps): void { Object.assign(this, p); }
  connectedCallback(): void { this._[0](); }
  disconnectedCallback(): void { this._[1](); }
  attributeChangedCallback(n: string, pv: string | null, nx: string | null): void { if (pv !== nx) this._[2](n, nx); }
  override append(row: Readonly<Record<string, number>>, markIndex?: number): void;
  override append(...nodes: (string | Node)[]): void;
  override append(...a: unknown[]): void {
    const [r, i] = a;
    if (r && typeof r === 'object' && !(r instanceof Node) && (typeof i === 'number' || i === undefined)) {
      const d = (typeof i === 'number' ? this.marks[i] : this.marks.find((q) => isRb(q.data)))?.data;
      if (isRb(d)) d.append(r as Readonly<Record<string, number>>);
    } else super.append(...(a as (string | Node)[]));
  }
}
export const definePlot = (): void => { if (typeof customElements !== 'undefined' && !customElements.get('imp-plot')) customElements.define('imp-plot', ImpPlot); };
definePlot();
