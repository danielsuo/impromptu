// Flagship Exemplar #12: <imp-plot> — Light-DOM 2D chart (clients/web/SPEC.md).

import { attachDrivable, type DrivableHandle, type DrivableSpec, type JsonObject } from '../core/drivable';
import * as F from '../core/format';
import type { FormatKind } from '../core/format';
import * as M from '../core/plot_math';
import type {
  BandScale, Column, ContinuousScale, MarkerShape, NumericColumn,
  PlotRingBuffer, ScaleType, SeriesStats, SeriesStyle,
} from '../core/plot_math';
import { type ResolvedTheme, onThemeChange, resolveTheme } from '../theme/index';

let { createPlotRingBuffer, isPlotRingBuffer } = M;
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
  readonly tickFormat?: (value: number, span: number) => string;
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
let SB = new Map<string, { ps: Set<ImpPlot>; raf: number; src: ImpPlot | null; x: number | null }>();
export const getPlotSyncPeerCount = (key: string): number => SB.get(key)?.ps.size ?? 0;
let SL = (k: string, q: ImpPlot, add: boolean): void => {
  let g = SB.get(k);
  k && (add ? (g ? g.ps.add(q) : SB.set(k, { ps: new Set([q]), raf: 0, src: null, x: null }))
    : g && (g.ps.delete(q), g.src === q && (g.src = null), g.ps.size || (cancelAnimationFrame(g.raf), SB.delete(k))));
};

let el = <K extends keyof HTMLElementTagNameMap>(t: K, c?: string, s?: string, q?: Element): HTMLElementTagNameMap[K] => {
  let n = document.createElement(t); c && (n.className = c); s && (n.textContent = s); q?.append(n); return n;
},
fin = Number.isFinite, { abs, ceil, max, min, round } = Math,
isN = (v: unknown): v is number => typeof v === 'number', num = (c: Column, i: number): number => (isN(c[i]) ? c[i] as number : NaN),
clp = (v: number, a: number, b: number): number => (v < a ? a : v > b ? b : v),
iP = (v: unknown): v is readonly [number, number] => Array.isArray(v) && v.length === 2 && v.every((x) => isN(x) && fin(x)),
iS = (c: Column | null | undefined): c is readonly string[] => Array.isArray(c) && typeof c.find((v) => v != null) === 'string',
pv = (n: HTMLElement, m: Record<string, number>): void => { for (let k in m) { n.style.setProperty(`--_${k}`, `${m[k]}px`); } },
sg0 = (c: CanvasRenderingContext2D, a: number, b: number, u: number, v: number): void => { c.moveTo(a, b); c.lineTo(u, v); };

function gl(c: CanvasRenderingContext2D, m: MarkerShape, x: number, y: number, r: number): void {
  if (m === 'square') { return c.fillRect(x - r, y - r, r * 2, r * 2); }
  c.beginPath();
  if (m === 'circle' || m === 'ring') { c.arc(x, y, r, 0, 6.3); m === 'ring' ? c.stroke() : c.fill(); }
  else if (m === 'cross' || m === 'plus') { let d = m === 'cross' ? r : 0; sg0(c, x - r, y - d, x + r, y + d); sg0(c, x + d, y - r, x - d, y + r); c.stroke(); }
  else { let dm = m === 'diamond'; c.moveTo(x, y - r * 1.2); c.lineTo(x + r, dm ? y : y + r); dm && c.lineTo(x, y + r * 1.2); c.lineTo(x - r, dm ? y : y + r); c.fill(); }
}

function trc(c: CanvasRenderingContext2D, xs: number[], ys: number[], cv: string, mo: boolean): void {
  let n = xs.length; c.moveTo(xs[0]!, ys[0]!);
  if (mo && n > 2) {
    let sl = (i: number): number => (ys[i + 1]! - ys[i]!) / ((xs[i + 1]! - xs[i]!) || 1),
    tg = (i: number): number => (!i ? sl(0) : i > n - 2 ? sl(n - 2) : sl(i - 1) * sl(i) > 0 ? (sl(i - 1) + sl(i)) / 2 : 0);
    for (let i = 0; i < n - 1; i++) { let a = xs[i]!, b = xs[i + 1]!, h = (b - a) / 3; c.bezierCurveTo(a + h, ys[i]! + tg(i) * h, b - h, ys[i + 1]! - tg(i + 1) * h, b, ys[i + 1]!); }
  } else for (let i = 1; i < n; i++) { cv === 'step' && c.lineTo(xs[i]!, ys[i - 1]!); c.lineTo(xs[i]!, ys[i]!); }
}

function mc(H: ImpPlot, ad: (...ns: Node[]) => void) {
  let p: {
    marks: readonly PlotMark[]; x?: AxisSpec; y?: AxisSpec; color?: PlotColorSpec;
    tz: string; syncKey: string; brush: PlotBrushMode; legend?: boolean; title: string; completeness: PlotCompleteness;
  } = { marks: [], tz: 'local', syncKey: '', brush: 'none', title: '', completeness: 'complete' };
  let hid = new Set<string>(), oM = new WeakMap<object, Uint32Array | null>(), rU: (() => void)[] = [],
  w = 0, h = 0, l = 50, pw = 0, ph = 0, ser: Series[] = [], m4 = new Int32Array(0), cur = -1, ms = 0, rev = 0, raf = 0, drop = 0,
  sT = false, hlk = false, lD = true, zm: PlotZoom | null = null, frz: [readonly [number, number], readonly [number, number]] | null = null,
  so: string | null = null, b0: [number, number] | null = null, xs: ContinuousScale | null = null, ys: ContinuousScale | null = null,
  xb: BandScale | null = null, yb: BandScale | null = null, hx: number | null = null, err: string | null = null, rdy = false,
  hdr!: HTMLElement, ttl!: HTMLElement, bdg!: HTMLElement, leg!: HTMLElement, rst!: HTMLButtonElement, tbl!: HTMLButtonElement,
  stg!: HTMLElement, cv!: HTMLCanvasElement, g2: CanvasRenderingContext2D | null = null, ov!: HTMLElement,
  ch!: HTMLElement, dot!: HTMLElement, br!: HTMLElement, tE!: HTMLElement, msg!: HTMLElement, tw!: HTMLElement, tb!: HTMLTableElement,
  ac: AbortController | null = null, ro: ResizeObserver | null = null, uT: (() => void) | null = null, drv: DrivableHandle | null = null,
  sM: [number, JsonObject[]] | null = null, stR: DOMRect | null = null,
  T = 12,
  fmt = (v: number, sp: AxisSpec | undefined, sc: ContinuousScale | null, tk?: boolean): string => {
    let d = sc ? abs(sc.domain[1] - sc.domain[0]) : 0, u = sp?.unit, tz = p.tz, a = abs(v);
    return !sc ? F.formatNumber(v)
      : tk && sp?.tickFormat ? sp.tickFormat(v, d)
      : sp?.format ? F.formatValue(v, sp.format, u ? { unit: u, tz } : { tz })
      : sc.type === 'time' ? F.formatDate(v, { style: d <= 1728e5 ? 'time' : 'short', tz })
      : (a && (a >= 1e6 || a < 1e-3) ? F.formatValue(v, 'si') : F.formatNumber(v, { maxDecimals: a >= 100 ? 0 : 2 })) + (u ? (u[0] === '/' || u[0] === '%' ? '' : ' ') + u : '');
  },
  lk0 = (): boolean => !!(b0 || hlk || zm),
  bp = (leg?: boolean): void => { rev++; leg && (lD = true); drv?.bumpEpoch(); },
  sc0 = (): void => { H.isConnected && (raf ||= requestAnimationFrame(() => { raf = 0; rn(); })); },
  emit = (k: string, detail: unknown): void => { H.dispatchEvent(new CustomEvent(k, { bubbles: true, composed: true, detail })); },
  xPx = (s: Series, i: number): number => s.xc && xs ? xs.scale(num(s.xc, i)) : s.xk && xb ? (xb.center(s.xk[i] ?? '') ?? NaN) : NaN,
  sL = (s: Series): number => (s.ord ? s.ord.length : s.n),
  rp = (t: ResolvedTheme, v: number, d: readonly [number, number]): string => {
    let [a, b] = p.color?.domain ?? d, u = b === a ? 0.5 : clp((v - a) / (b - a), 0, 1);
    return p.color?.ramp === 'diverging' ? t.sampleDiverging(u * 2 - 1) : t.sampleSequential(u);
  },
  bA = (): void => { p.brush === 'none' ? H.removeAttribute('brush') : H.getAttribute('brush') !== p.brush && H.setAttribute('brush', p.brush); },
  sP = (k: (typeof SIMPLE)[number], v: unknown): void => {
    if (k === 'syncKey') { let s = typeof v === 'string' ? v : ''; if (s !== p.syncKey) { H.isConnected && SL(p.syncKey, H, false); p.syncKey = s; H.isConnected && SL(s, H, true); } return; }
    if (k === 'brush') { p.brush = v === 'x' || v === 'xy' ? v : 'none'; H.isConnected && bA(); return; }
    (p as Record<string, unknown>)[k] = k === 'marks' ? (Array.isArray(v) ? v : []) : k === 'tz' ? (typeof v === 'string' && v ? v : 'local') : k === 'title' ? (typeof v === 'string' ? v : '')
      : k === 'completeness' ? (v === 'partial-cache' || v === 'stale-offline' ? v : 'complete') : k === 'legend' ? (v == null ? void 0 : v !== false && v !== 'false') : v;
    k === 'marks' && rg(); bp(k === 'marks' || k === 'legend'); sc0();
  },
  rg = (): void => {
    rU.splice(0).forEach((u) => u());
    H.isConnected && new Set(p.marks.map((m) => m.data).filter(isPlotRingBuffer)).forEach((rb) => rU.push(rb.subscribe(() => { bp(); sc0(); })));
  },
  rows = (cap: number, fn: (sk: string, x: string | number, y: number, xs0: boolean) => void): void => {
    let n = 0;
    for (let s of ser) if (!s.hide && s.slot >= 0) for (let i = 0, m = sL(s), st = cap ? max(1, ceil(m / cap)) : 1; i < m && (!cap || n < cap); i += st, n++) {
      let k = s.ord ? s.ord[i]! : i; fn(s.k, s.xk ? (s.xk[k] ?? '') : s.xc ? num(s.xc, k) : k, s.yc ? num(s.yc, k) : NaN, !!(s.xc && !s.xk));
    }
  },
  csv = (): string => {
    let q = (v: string | number): string => (/[",\r\n]/.test(`${v}`) ? `"${`${v}`.replaceAll('"', '""')}"` : `${v}`), o = ['series,x,y'];
    rows(0, (sk, x, y) => o.push(`${q(sk)},${q(isN(x) && !fin(x) ? '' : x)},${fin(y) ? y : ''}`)); return o.join('\n');
  },
  hA = (xv: number): PlotHit[] => !xs || !ys ? [] : ser.flatMap((s) => {
    let q = !s.hide && s.slot >= 0 && s.xc && s.yc ? M.findNearestPoint(s.xc, s.yc, xv, { order: s.ord, xMin: min(...xs!.domain), xMax: max(...xs!.domain) }) : null,
    px = q ? xs!.scale(q.x) : NaN, py = q ? ys!.scale(s.b1 ? s.b1[q.index]! : q.y) : NaN;
    return q && fin(px + py) ? [{ series: s.k, index: q.index, x: q.x, y: q.y, px, py, color: s.c }] : [];
  });
  let hitTest = (sx: number): PlotHit[] => {
    if (pw <= 0 || ph <= 0 || !ys) { return []; }
    if (!xb) { return xs ? hA(xs.invert(clp(sx, l, l + pw))) : []; }
    let cat = xb.invert(sx), cx = cat != null ? xb.center(cat) : void 0;
    return cx == null ? [] : ser.flatMap((s) => {
      let i = !s.hide && s.xk && s.yc ? s.xk.indexOf(cat!) : -1, y = i >= 0 ? num(s.yc!, i) : NaN;
      return fin(y) ? [{ series: s.k, index: i, x: i, y, px: cx, py: ys!.scale(s.b1 ? s.b1[i]! : y), color: s.c, xLabel: cat! }] : [];
    });
  },
  tip = (hs: readonly PlotHit[] | null, pub?: boolean): void => {
    let h0 = hs?.[0], g = pub ? SB.get(p.syncKey) : void 0; if (!rdy) { return; }
    ch.hidden = dot.hidden = tE.hidden = !h0;
    if (h0) {
      pv(ov, { x: h0.px, y: h0.py }); dot.style.setProperty('--_c', h0.color);
      tE.replaceChildren(el('small', '', h0.xLabel ?? fmt(h0.x, p.x, xs)),
        ...hs!.map((q) => { let r = el('div'); el('span', '', q.series, r); el('strong', '', fmt(q.y, p.y, ys), r); return r; }));
      pv(tE, { x: h0.px > l + pw * 0.58 ? max(4, h0.px - 148) : min(w - 120, h0.px + 10), y: clp(h0.py - 18, T + 2, T + ph - 44) });
    }
    hx = h0 && h0.xLabel == null ? h0.x : null;
    if (g && g.ps.size > 1) { g.src = H; g.x = hx; g.raf ||= requestAnimationFrame(() => { let s = g.src; g.raf = 0; g.src = null; g.ps.forEach((q) => q !== s && q._sync(g.x)); }); }
  },
  setZoom = (nx: PlotZoom | null, fr = true): void => {
    zm = nx && (nx.x || nx.y) ? nx : null; H.toggleAttribute('data-brushed', !!(zm));
    (!zm || !lk0()) && (frz = null);
    bp(); rn();
    fr && (SB.get(p.syncKey)?.ps.forEach((q) => q !== H && q.setZoom(zm, false)), emit('imp-select', { domain: zm }));
  },
  tg = (n: string, iso = false): void => {
    iso ? (hid.clear(), so = so === n ? null : (ser.forEach((s) => s.slot >= 0 && s.k !== n && hid.add(s.k)), n)) : (so = null, hid.delete(n) || hid.add(n));
    bp(true); rn(); emit('imp-series-toggle', { series: n, hidden: [...hid], isolated: so });
  };

  let mA = (yAx: boolean, sp: AxisSpec | undefined, rng: [number, number], fb: ScaleType, pin?: readonly [number, number]): [ContinuousScale | null, BandScale | null] => {
    let tp = sp?.type ?? fb;
    if (tp === 'band' || tp === 'ordinal') { return [null, M.createBandScale(Array.isArray(sp?.domain) && !iP(sp.domain) ? [...sp.domain] : [...new Set(ser.flatMap((s) => (yAx ? s.yk : s.xk) ?? []))], [min(...rng), max(...rng)])]; }
    let calc = (): [number, number] => {
      let r = M.computeContinuousDomain(ser.flatMap((s) => s.hide ? [] : (!yAx ? [s.xc, s.x2] : s.b1 ? [s.b0, s.b1] : [s.yc, s.y2]).filter((c): c is Column => !!(c))), tp,
        { includeZero: yAx && tp === 'linear' && ser.some((s) => !s.hide && (s.m.type === 'bar' || s.b1)) });
      drop += r.droppedNonPositive;
      let d: [number, number] = [r.domain[0], r.domain[1]], pd = (d[1] - d[0]) * 0.04;
      yAx && tp === 'linear' && ser.some((s) => s.m.type !== 'rect') && (d[0] && (d[0] -= pd), d[1] += pd);
      return d;
    };
    let d: [number, number] = pin ? [pin[0], pin[1]] : iP(sp?.domain) ? (tp === 'log' && calc(), [sp.domain[0], sp.domain[1]]) : calc();
    return [M.createContinuousScale(tp, d, rng, { tz: p.tz, ...(sp?.symlogConstant != null ? { constant: sp.symlogConstant } : {}) }), null];
  };

  let pn = (C: CanvasRenderingContext2D, s: Series, t: ResolvedTheme, hc: boolean): void => {
    let tp = s.m.type, fd = s.fc && (tp === 'dot' || tp === 'rect') ? M.computeContinuousDomain([s.fc], 'linear', { padDegenerate: false }).domain : null,
    fB = (x0: number, x1: number, y0: number, y1: number, str?: boolean): void => {
      let rx = min(x0, x1), ry = min(y0, y1), rw = max(1, abs(x1 - x0)), rh = max(1, abs(y1 - y0));
      fin(x0 + x1 + y0 + y1) && (tp !== 'bar' || (x0 - x1 && y0 - y1)) && (C.fillRect(rx, ry, rw, rh), str && C.strokeRect(rx, ry, rw, rh));
    };
    let sp0 = (ks: readonly string[] | null, bd: BandScale | null, c1: Column | null, c2: Column | null, sc: ContinuousScale | null, d: number, i: number): [number, number] => {
      let v = ks && bd ? bd.scale(ks[i] ?? '') : undefined, a = c1 && sc ? sc.scale(num(c1, i)) : NaN;
      return v != null ? [v, v + bd!.bandwidth] : [a, c2 && sc ? sc.scale(num(c2, i)) : a + d];
    };
    C.save(); C.fillStyle = C.strokeStyle = s.c;

    if (tp === 'line' || tp === 'area' || (tp === 'band' && s.xc && s.yc && s.y2)) {
      let yc = s.b1 ?? s.yc, xc = s.xc, gap = s.m.gapMs, cv = s.m.curve ?? 'linear', fill = tp !== 'line';
      if (!ys || !yc) { return C.restore(); }
      let dec = !!(xc && xs && sL(s) > max(8, pw * 2)), mo = cv === 'monotone' && !dec, xg = !!(!dec && s.ord && xc && s.ord.length < xc.length),
      ix: Int32Array | Uint32Array | null = s.ord, cnt = sL(s);
      if (dec && xc && xs) {
        m4.length < pw * 4 + 16 && (m4 = new Int32Array(pw * 4 + 16));
        ({ indices: ix, count: cnt } = M.decimateM4(xc, yc, xs, pw, { order: s.ord, out: m4, ...(gap != null ? { gapMs: gap } : {}) }));
      }
      let bc = s.b0 ?? s.y2, dLo = min(...ys.domain), zy = ys.scale(ys.type === 'log' ? dLo : clp(0, dLo, max(...ys.domain))),
      rs: [number[], number[], number[]][] = [],
      rx: number[] = [], ry: number[] = [], rb: number[] = [], x0 = NaN, pk = -1,
      cut = (): void => { rx.length && (rs.push([rx, ry, rb]), rx = [], ry = [], rb = []); };
      for (let i = 0; i < cnt; i++) {
        let k = ix ? ix[i]! : i, xv = k < 0 ? NaN : xc ? num(xc, k) : k;
        xg && M.hasIndexGap(xc!, pk, k) && (cut(), x0 = NaN);
        pk = k;
        let px = k < 0 ? NaN : xc && xs ? xs.scale(xv) : xPx(s, k), py = k < 0 ? NaN : ys.scale(num(yc, k)), by = fill && bc && k >= 0 ? ys.scale(num(bc, k)) : zy;
        if (!fin(px + py) || (tp === 'band' && !fin(by))) { cut(); x0 = NaN; continue; }
        !dec && gap && gap > 0 && xv - x0 > gap && cut();
        rx.push(px); ry.push(py); fill && rb.push(fin(by) ? by : zy); x0 = xv;
      }
      cut();
      if (fill) {
        C.globalAlpha = tp !== 'band' && !s.y2 && t.scheme === 'dark' ? 0.24 : 0.18;
        for (let [ax, ay, ab] of rs) if (tp !== 'band' || ax.length > 1) {
          C.beginPath(); trc(C, ax, ay, cv, mo);
          for (let j = ax.length - 1; j >= 0; j--) { cv === 'step' && j < ax.length - 1 && C.lineTo(ax[j + 1]!, ab[j]!); C.lineTo(ax[j]!, ab[j]!); }
          C.fill();
        }
        C.globalAlpha = 1;
      }
      if (tp !== 'band') {
        C.lineWidth = hc ? 2.25 : 1.75; C.lineJoin = C.lineCap = 'round'; C.setLineDash([...s.st.dash]); C.beginPath();
        rs.forEach(([ax, ay]) => ax.length > 1 && trc(C, ax, ay, cv, mo));
        C.stroke(); C.setLineDash([]);
        rs.forEach(([ax, ay]) => ax.length === 1 && gl(C, s.st.marker, ax[0]!, ay[0]!, 3));
      }
    } else if (tp === 'band') {
      C.globalAlpha = 0.16;
      for (let i = 0; i < s.n; i++) s.yc && s.y2 && ys ? fB(l, l + pw, ys.scale(num(s.yc, i)), ys.scale(num(s.y2, i))) : s.xc && s.x2 && xs && fB(xs.scale(num(s.xc, i)), xs.scale(num(s.x2, i)), T, T + ph);
    } else if (tp === 'bar') {
      C.strokeStyle = t.colors['--imp-surface-2']; C.lineWidth = hc ? 1.5 : 1;
      let str = !!(hc || s.b1), yc = s.b1 ?? s.yc, bc = s.b0 ?? s.y2;
      if (s.yk && yb && s.xc && xs) for (let i = 0, z = xs.scale(0); i < s.n; i++) fB(s.x2 ? xs.scale(num(s.x2, i)) : z, xs.scale(num(s.xc, i)), ...sp0(s.yk, yb, null, null, null, 0, i), str);
      else if (ys && yc) {
        let yz = ys.scale(ys.type === 'log' ? min(...ys.domain) : 0), ps = !s.m.stack && xb ? ser.filter((q) => !q.hide && q.m.type === 'bar' && !q.m.stack) : [s],
        fl = xb ? xb.bandwidth : clp((pw / (s.n || 1)) * 0.72, 2, 28), bw = fl / ps.length, gi = max(0, ps.indexOf(s));
        for (let i = 0; i < s.n; i++) {
          let [a, b] = sp0(s.xk, xb, s.xc, s.x2, xs, fl, i), x0 = s.xk ? a + gi * bw : s.x2 ? a : a - fl / 2;
          fB(x0, s.xk ? x0 + bw : s.x2 ? b : x0 + fl, bc ? ys.scale(num(bc, i)) : yz, ys.scale(num(yc, i)), str);
        }
      }
    } else if (tp === 'dot' && ys && s.yc) {
      C.lineWidth = hc ? 2 : 1.5; let r = hc ? 3.5 : 3;
      if (s.xc && xs && s.n > 800 && !fd) {
        let b = M.decimateDotBins(s.xc, s.yc, xs, ys, pw, ph, 3), dn = Math.log1p(b.maxCount || 1);
        for (let i = 0; i < b.bins; i++) { C.globalAlpha = 0.28 + 0.72 * (Math.log1p(b.counts[i]!) / dn); gl(C, s.st.marker, b.bx[i]!, b.by[i]!, r); }
      } else for (let i = 0; i < s.n; i++) {
        let px = xPx(s, i), py = ys.scale(num(s.yc, i)), fv = s.fc ? num(s.fc, i) : 0;
        fin(px + py + fv) && (fd && (C.fillStyle = C.strokeStyle = rp(t, fv, fd)), gl(C, s.st.marker, px, py, r));
      }
    } else if (tp === 'rect') {
      if (s.xc && s.yc && !s.x2 && !s.y2 && xs && ys && s.n > 400) {
        let a = M.decimateRectAgg(s.xc, s.yc, s.fc ?? void 0, xs, ys, pw, ph);
        for (let i = 0; i < a.length; i++) { C.fillStyle = rp(t, a.values[i]!, [a.min, a.max]); C.fillRect(l + a.gx[i]! * a.cellW, T + a.gy[i]! * a.cellH, ceil(a.cellW), ceil(a.cellH)); }
      } else for (let i = 0, n = s.n || 1; i < s.n; i++) {
        let fv = s.fc ? num(s.fc, i) : 0;
        fin(fv) && (fd && (C.fillStyle = rp(t, fv, fd)), fB(...sp0(s.xk, xb, s.xc, s.x2, xs, max(4, pw / n), i), ...sp0(s.yk, yb, s.yc, s.y2, ys, max(4, ph / n), i)));
      }
    } else if (tp === 'rule') {
      C.lineWidth = hc ? 1.75 : 1.25;
      /warn|danger|muted/.test(s.m.tone ?? '') && C.setLineDash([4, 3]);
      C.beginPath(); let lx = NaN, ly = NaN; let hz = !!(s.yc && !s.xc);
      for (let i = 0; i < s.n; i++) {
        let px = s.xc && xs ? xs.scale(num(s.xc, i)) : NaN, py = s.yc && ys ? ys.scale(num(s.yc, i)) : NaN;
        if (hz && fin(py)) { sg0(C, l, ly = (py | 0) + .5, l + pw, ly); lx = l + pw - 4; ly -= 4; }
        else if (!s.yc && fin(px)) { sg0(C, lx = (px | 0) + .5, T, lx, T + ph); lx += 4; ly = T + 11; }
        else if (fin(px + py)) { sg0(C, px, py, s.x2 && xs ? xs.scale(num(s.x2, i)) : px, s.y2 && ys ? ys.scale(num(s.y2, i)) : py); }
      }
      C.stroke();
      s.m.label && !s.lb && fin(lx + ly) && (C.textAlign = hz ? 'right' : 'left', C.fillText(s.m.label, lx, max(T + 10, ly)));
    } else if (tp === 'text') {
      C.textBaseline = 'bottom'; C.lineWidth = 3; C.strokeStyle = t.colors['--imp-surface-2'];
      for (let i = 0; i < s.n; i++) {
        let lb = s.lb ? (s.lb[i] ?? '') : (s.m.label ?? ''), px = lb ? xPx(s, i) : NaN, py = s.yc && ys ? ys.scale(num(s.yc, i)) : s.yk && yb ? (yb.center(s.yk[i] ?? '') ?? NaN) : NaN;
        if (fin(px + py)) { let rt = px > l + pw - 48, tx = rt ? px - 4 : px + 4, ty = max(T + 12, py - 3); C.textAlign = rt ? 'right' : 'left'; C.strokeText(lb, tx, ty); C.fillText(lb, tx, ty); }
      }
    }
    C.restore();
  };

  let fT = (): void => {
    let hd = el('thead'), hr = el('tr', '', '', hd), bd = el('tbody');
    ['Series', p.x?.label ?? (p.x?.type === 'time' ? 'Time' : 'X'), p.y?.label ?? 'Y'].forEach((s) => el('th', '', s, hr));
    rows(200, (sk, x, y, xs0) => { let tr = el('tr', '', '', bd); [sk, xs0 ? fmt(x as number, p.x, xs) : `${x}`, fin(y) ? fmt(y, p.y, ys) : '—'].forEach((s) => el('td', '', s, tr)); });
    tb.replaceChildren(hd, bd);
  };

  let rn = (): void => {
    if (!rdy || !H.isConnected) { return; }
    cancelAnimationFrame(raf); raf = 0; stR = null;
    let t0 = performance.now();
    try {
      let t = resolveTheme(H), dpr = max(1, fin(devicePixelRatio) ? devicePixelRatio : 1), d0 = M.resolveSeriesStyle(0, '', 1);
      (w <= 0 || h <= 0) && ({ width: w, height: h } = stg.getBoundingClientRect());
      ttl.textContent = p.title; ttl.hidden = !p.title; rst.hidden = !zm;
      let slot = 0, decN = 0, pts = 0, live = false;
      ser = [];
      p.marks.forEach((m, mi) => {
        let tp = m.type, rb = isPlotRingBuffer(m.data) ? m.data : null, rec = rb ? null : m.data as Readonly<Record<string, Column>>, br2 = tp === 'band' || tp === 'rect',
        raw = (k?: string): Column | null => !k ? null : rb ? (rb.columns().includes(k) ? rb.readInto(k) : null) : (rec![k] ?? null),
        rl0 = tp === 'rule', ak = (a: 'x' | 'y', b: 'x' | 'y') => m[a] ?? ((rl0 && m[b]) || ((rl0 || tp === 'band') && !raw(a)) ? void 0 : a), xk = ak('x', 'y'), yk = ak('y', 'x'),
        gc = rec && m.series ? raw(m.series) : null, rl = rec && m.label ? raw(m.label) : null, gs = new Map<string, number[] | null>();
        iS(gc) ? gc.forEach((k, i) => { let a = gs.get(k); a ? a.push(i) : gs.set(k, [i]); }) : gs.set((!rl && m.label) || yk || xk || `${tp}-${mi + 1}`, null);
        let sub = (c: Column | null, is: number[] | null): Column | null => !c || !is ? c : iS(c) ? is.map((i) => c[i] ?? '') : Float64Array.from(is, (i) => num(c, i)),
        dec = !!(rb || iS(gc) || (tp !== 'rule' && tp !== 'band' && tp !== 'text'));
        for (let [k, is] of gs) {
          let rx = sub(raw(xk), is), ry = sub(raw(yk), is), x2 = sub(raw(m.x2 ?? (br2 ? 'x2' : void 0)), is), y2 = sub(raw(m.y2 ?? (br2 ? 'y2' : void 0)), is),
          sx = iS(rx) ? rx : null, sy = iS(ry) ? ry : null, xc = sx ? null : rx, hide = hid.has(k),
          ord: Uint32Array | null = null;
          xc && tp !== 'rule' && tp !== 'text' && (ord = rb ? M.ensureSortedIndices(xc) : oM.has(xc) ? oM.get(xc)! : (oM.set(xc, (ord = M.ensureSortedIndices(xc))), ord));
          let n = max(rx?.length ?? 0, ry?.length ?? 0, x2?.length ?? 0, y2?.length ?? 0);
          live ||= !!(rb); hide || (pts += n); dec && decN++;
          ser.push({ k, m, st: d0, c: '', xc, x2, yc: sy ? null : ry, y2, fc: sub(raw(m.fill), is), xk: sx, yk: sy, lb: iS(rl) ? sub(rl, is) as string[] : null, n, ord, hide, slot: dec ? (M.isBaselineSeriesName(k) ? 1e9 : slot++) : -1, b0: null, b1: null });
        }
      });
      let hc = t.contrast === 'more' || t.forcedColors;
      for (let s of ser) {
        let fb = s.slot >= 0 ? ((s.st = M.resolveSeriesStyle(s.slot, s.k, decN, decN > 1 || hc)), t.chart[s.st.colorIndex]) : t.colors[s.m.type === 'rule' ? '--imp-border-strong' : s.m.type === 'text' ? '--imp-fg' : '--imp-accent'];
        s.c = s.m.tone ? t.colors[s.m.tone === 'muted' ? '--imp-fg-muted' : (`--imp-${s.m.tone}` as const)] : fb;
      }
      for (let tp of ['bar', 'area'] as const) {
        let sg = ser.filter((s) => !s.hide && s.m.type === tp && s.m.stack && s.yc);
        sg.length && M.stackDiverging(sg.map((s) => s.yc!)).layers.forEach((ly, i) => { sg[i]!.b0 = ly.y0; sg[i]!.b1 = ly.y1; });
      }
      if (lD) {
        lD = false;
        let uniq = [...new Map(ser.filter((s) => s.slot >= 0).map((s) => [s.k, s])).values()];
        leg.hidden = !(p.legend ?? uniq.length > 1) || !uniq.length;
        leg.replaceChildren(...(leg.hidden ? [] : uniq.map((s) => {
          let b = el('button'); b.type = 'button'; b.dataset['series'] = s.k;
          b.setAttribute('aria-pressed', `${!s.hide}`); b.style.setProperty('--_c', s.c);
          s.st.dash.length && (b.dataset['dash'] = `${s.st.dash}`); s.m.type === 'dot' && (b.dataset['dot'] = '');
          b.append(el('i'), s.k); return b;
        })));
      }
      H.toggleAttribute('data-streaming', live); H.toggleAttribute('data-stream-locked', live && lk0());

      drop = 0;
      if (p.marks.length) {
        ph = max(0, (h - T - (p.x?.label ? 40 : 26)) | 0);
        let lk = live && lk0() ? frz : null, y1 = T + ph, c = g2, yl = p.y?.label, fn = `11px ${t.fontSans}`;
        [ys, yb] = mA(true, p.y, [y1, T], ser.some((s) => s.yk) ? 'band' : 'linear', zm?.y ?? lk?.[1]);
        c && (c.font = fn);
        let cTk = (sc: ContinuousScale | null, sp: AxisSpec | undefined, n: number, a: number, b: number): [number, string, number][] =>
          sc?.ticks(n).flatMap((v) => { let q = round(sc.scale(v)) - .5, s = fmt(v, sp, sc, true); return s && q >= a - 1 && q <= b + 1 ? [[q, s, (c ? c.measureText(s).width : 0) / 2 + 4]] : []; }) ?? [];
        let yt = cTk(ys, p.y, clp((ph / 38) | 0, 2, 6), T, y1);
        l = max(yl ? 42 : 50, ceil(max(0, ...yt.map(k => k[2] * 2))) + (yl ? 18 : 2));
        pw = max(0, (w - l - 14) | 0); pv(ov, { t: T, p: ph }); if (pw <= 2 || ph <= 2) { return; }
        let x1 = l + pw, bw = max(1, round(w * dpr)), bh = max(1, round(h * dpr));
        [xs, xb] = mA(false, p.x, [l, x1], ser.some((s) => s.xk) ? 'band' : M.inferScaleType(ser.find((s) => s.xc)?.xc ?? void 0), zm?.x ?? lk?.[0]);
        live && !lk0() && xs && ys && (frz = [xs.domain, ys.domain]);
        cv.width !== bw && (cv.width = bw); cv.height !== bh && (cv.height = bh);
        if (c) {
          let bl = (bd: BandScale | null, n: number, f: (k: string, q: number) => void): void =>
            bd?.domain.forEach((k, i, a) => i % max(1, ceil(a.length / max(2, n))) || f(k, bd.center(k) ?? 0));
          c.save(); c.scale(dpr, dpr); c.clearRect(0, 0, w, h);
          t.forcedColors && (c.fillStyle = t.colors['--imp-surface-2'], c.fillRect(0, 0, w, h));
          c.lineWidth = hc ? 1.5 : 1; c.strokeStyle = t.colors['--imp-border']; c.fillStyle = t.colors['--imp-fg-muted'];
          c.font = fn; c.beginPath(); c.textAlign = 'right';
          yt.forEach(([q, s]) => { p.y?.grid !== false && sg0(c, l, q, x1, q); c.fillText(s, l - 6, q + 3.5); });
          ys || bl(yb, (ph / 20) | 0, (k, q) => c.fillText(k.slice(0, 8), l - 6, q + 3.5));
          c.textAlign = 'center';
          let xt = cTk(xs, p.x, clp((pw / 64) | 0, 2, 8), l, x1), ux = (k: [number, string, number]): number => max(l + k[2] - 4, min(k[0], w - k[2])),
          xf = xt, st = 1;
          while (xf.some((k, i) => i && (ux(k) - k[2] < ux(xf[i - 1]!) + xf[i - 1]![2] || k[1] === xf[i - 1]![1]))) { ++st; xf = xt.filter((_, i) => !(i % st)); }
          xf.forEach((k) => (p.x?.grid && sg0(c, k[0], T, k[0], y1), c.fillText(k[1], ux(k), y1 + 15)));
          xs || bl(xb, (pw / 56) | 0, (k, q) => c.fillText(k, q, y1 + 15));
          c.globalAlpha = .55; c.stroke(); c.globalAlpha = 1;
          p.x?.label && c.fillText(p.x.label, l + pw / 2, h - 4);
          yl && (c.save(), c.translate(11, T + ph / 2), c.rotate(-1.5708), c.fillText(yl, 0, 0), c.restore());
          c.save(); c.beginPath(); c.rect(l, T, pw, ph); c.clip();
          ser.forEach((s) => !s.hide && s.n && pn(c, s, t, hc));
          c.restore(); c.beginPath(); sg0(c, l - .5, T, l - .5, y1 - .5); c.lineTo(x1, y1 - .5);
          xf.forEach((k) => sg0(c, k[0], y1 - .5, k[0], y1 + 3));
          c.stroke(); c.restore();
        }
      } else g2?.clearRect(0, 0, cv.width, cv.height);

      let note = [p.completeness !== 'complete' ? p.completeness : '', drop ? `${drop} ≤0` : ''].filter(Boolean).join(' · ');
      bdg.hidden = !(bdg.textContent = note);
      err = null; msg.removeAttribute('role'); msg.hidden = !(msg.textContent = H.loading ? 'Loading…' : pts ? '' : 'No data');
      let vis = ser.filter((s) => !s.hide && s.slot >= 0 && sL(s)), f = vis[0], fn = f ? sL(f) : 0, lv = f?.yc ? num(f.yc, f.ord ? f.ord[fn - 1]! : fn - 1) : NaN;
      H.setAttribute('aria-label', [p.title || 'Plot', vis.length ? `${vis.length} series` : msg.textContent,
        vis.length && ys ? `${fmt(ys.domain[0], p.y, ys)}..${fmt(ys.domain[1], p.y, ys)}` : '',
        f && fin(lv) ? `${f.k} ${fmt(lv, p.y, ys)}` : '', note].filter(Boolean).join(', '));
      sT && fT(); hx != null && xs && tip(hA(hx));
    } catch (e) { msg.setAttribute('role', 'alert'); msg.hidden = !(msg.textContent = err = e instanceof Error ? e.message : 'Error'); }
    finally { ms = performance.now() - t0; }
  };

  let uM = (): void => {
    cancelAnimationFrame(raf); raf = 0; stR = null; rU.splice(0).forEach((u) => u()); SL(p.syncKey, H, false);
    ro?.disconnect(); uT?.(); ac?.abort(); ro = uT = ac = drv = b0 = null; hlk = false;
  };

  let mn = (): void => {
    if (!rdy) {
      rdy = true; hdr = el('header'); ttl = el('strong', '', '', hdr); bdg = el('span', 'bg', '', hdr);
      let ctl = el('nav', '', '', hdr), btn = (a: string, tx: string): HTMLButtonElement => { let b = el('button', '', tx, ctl); b.type = 'button'; b.dataset['action'] = a; return b; };
      leg = el('div', 'lg', '', ctl); rst = btn('reset', 'Reset'); tbl = btn('table', 'Table'); btn('csv', 'CSV');
      stg = el('div', 'st'); cv = el('canvas', '', '', stg); g2 = cv.getContext('2d'); ov = el('div', 'ov', '', stg);
      bdg.hidden = rst.hidden = true; tbl.setAttribute('aria-expanded', 'false');
      stg.tabIndex = 0; stg.setAttribute('role', 'group'); stg.setAttribute('aria-label', 'Plot area'); cv.setAttribute('aria-hidden', 'true');
      let sub = (k: string): HTMLElement => { let n = el('div', k, '', ov); n.hidden = true; return n; };
      ch = sub('ch'); dot = sub('dt'); br = sub('br'); tE = sub('tp'); msg = sub('ms');
      tw = el('div', 'tw'); tw.hidden = true; tb = el('table', '', '', tw); ad(hdr, stg, tw);
    }
    ac && uM();
    let signal = (ac = new AbortController()).signal, hr = H as unknown as Record<string, unknown>;
    for (let k of ['loading', 'disabled']) if (Object.hasOwn(H, k)) { let v = hr[k]; delete hr[k]; hr[k] = v; }
    bA(); H.setAttribute('role', 'figure');
    let pt = (e: PointerEvent): [number, number] => { let r = stR ??= stg.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; },
    box = (a: [number, number], b: [number, number]): [number, number, number, number] => {
      let xy = p.brush === 'xy', x0 = clp(min(a[0], b[0]), l, l + pw), x1 = clp(max(a[0], b[0]), l, l + pw),
      y0 = xy ? clp(min(a[1], b[1]), T, T + ph) : T, y1 = xy ? clp(max(a[1], b[1]), T, T + ph) : T + ph;
      pv(br, { x: x0, y: y0, w: max(1, x1 - x0), h: max(1, y1 - y0) }); br.hidden = false; return [x0, x1, y0, y1];
    };
    let uL = (): void => { let live = H.hasAttribute('data-streaming'), lk = lk0(); H.toggleAttribute('data-stream-locked', live && lk); lk || (frz = null, live && sc0()); },
    on = <K extends keyof HTMLElementEventMap>(k: K, fn: (e: HTMLElementEventMap[K]) => void): void => stg.addEventListener(k, fn, { signal });
    addEventListener('scroll', () => { stR = null; }, { capture: true, passive: true, signal });
    on('pointermove', (e) => !H.disabled && (b0 ? box(b0, pt(e)) : (hlk = true, tip(hitTest(pt(e)[0]), true))));
    on('pointerleave', () => { stR = null; if (!b0) { tip(null, true); hlk && (hlk = false, uL()); } hlk = false; });
    on('pointerdown', (e) => {
      stR = null; let q = pt(e); if (H.disabled || p.brush === 'none' || e.button || !xs || q[0] < l || q[0] > l + pw) { return; }
      try { stg.setPointerCapture(e.pointerId); } catch { /* synthetic */ }
      H.toggleAttribute('data-stream-locked', H.hasAttribute('data-streaming')); box((b0 = q), q);
    });
    on('pointerup', (e) => {
      if (!b0) { return; }
      let [x0, x1, y0, y1] = box(b0, pt(e)); b0 = null; br.hidden = true;
      let inv = (sc: ContinuousScale | null, a: number, b: number): [number, number] | undefined => {
        let u = sc ? sc.invert(a) : NaN, v = sc ? sc.invert(b) : NaN; return abs(b - a) >= 4 && fin(u + v) && u !== v ? [u, v] : void 0;
      };
      let x = inv(xs, x0, x1), y = p.brush === 'xy' ? inv(ys, y1, y0) : void 0;
      x ? setZoom(y ? { x, y } : { x }) : uL();
    });
    on('pointercancel', () => { b0 = null; hlk = false; br.hidden = true; uL(); });
    on('dblclick', () => zm && setZoom(null));
    on('keydown', (e) => {
      let k = e.key, br = p.brush !== 'none', s = ser.find((q) => !q.hide && q.slot >= 0 && sL(q)), sn = s ? sL(s) : 0, at = (i: number): number => (s?.ord ? s.ord[i]! : i);
      if (H.disabled) { return; }
      if (k === 'Escape') { tip(null, true); zm && (setZoom(null), e.preventDefault()); }
      else if (s && /^(Arrow(Left|Right)|Home|End)$/.test(k)) {
        e.preventDefault();
        let pv = clp(cur, 0, sn - 1), rt = k[5] === 'R', st = e.shiftKey && br ? max(1, (sn * 0.1) | 0) : 1,
        nx = k === 'Home' ? 0 : k === 'End' ? sn - 1 : clp(pv + (rt ? st : -st), 0, sn - 1);
        if (e.shiftKey && !br && s.yc && k[0] === 'A') for (let i = 0, m = rt ? -1 / 0 : 1 / 0; i < sn; i++) { let v = num(s.yc, at(i)); (rt ? v > m : v < m) && (m = v, nx = i); }
        cur = nx;
        let v0 = e.shiftKey && br && s.xc && nx !== pv ? num(s.xc, at(min(pv, nx))) : NaN, v1 = fin(v0) ? num(s.xc!, at(max(pv, nx))) : NaN;
        fin(v0 + v1) && v0 !== v1 ? setZoom({ x: [v0, v1] }) : tip(hitTest(xPx(s, at(nx))), true);
      } else if (br && xs && /^[+=-]$/.test(k)) {
        e.preventDefault(); let [a, b] = xs.range, m = (a + b) / 2, r = ((b - a) / 2) * (k === '-' ? 1.5 : 0.65), u = xs.invert(m - r), v = xs.invert(m + r);
        fin(u + v) && u !== v && setZoom({ x: [u, v] });
      }
    });
    hdr.addEventListener('click', (e) => {
      let b = (e.target as Element | null)?.closest('button'), sk = b?.dataset['series']; let a = b?.dataset['action'];
      if (!b || H.disabled) { return; }
      sk != null ? tg(sk, !e.shiftKey) : a === 'reset' ? setZoom(null)
        : a === 'table' ? (tbl.setAttribute('aria-expanded', `${(sT = !sT)}`), (tw.hidden = !sT) || fT())
        : (void F.copyText(a = csv()), emit('imp-export-csv', { csv: a }));
    }, { signal });
    typeof ResizeObserver === 'function' && (ro = new ResizeObserver((es) => {
      stR = null; let r = es.at(-1)?.contentRect; r && (r.width !== w || r.height !== h) && (w = r.width, h = r.height, sc0());
    })).observe(stg);
    uT = onThemeChange(() => { lD = true; sc0(); });
    SL(p.syncKey, H, true); rg(); lD = true;
    let zr = (nx: PlotZoom | null) => { let pv = zm; setZoom(nx); return { value: { brush: zm }, undo: () => setZoom(pv), redo: () => setZoom(nx) }; };
    const cmd = (s: string, run: NonNullable<DrivableSpec['commands']>[number]['run'], ro0?: boolean): NonNullable<DrivableSpec['commands']>[number] => {
      const id = `plot.${s}`; return { id, title: id, description: id, door: ro0 ? 'read' : 'two-way', capabilities: [ro0 ? 'ui.read' : 'ui.select'], run };
    };
    drv = attachDrivable(H, {
      kind: 'imp-plot', label: () => p.title || 'Plot',
      state: () => (sM?.[0] === rev || (sM = [rev, ser.filter((s) => s.slot >= 0).slice(0, 12).map((s) => ({ name: s.k, visible: !s.hide, ...M.computeSeriesStats(s.yc ?? []) }))]),
        { title: p.title, xDomain: xs?.domain ?? xb?.domain ?? null, yDomain: ys?.domain ?? yb?.domain ?? null, brush: zm ? { x: zm.x ?? null, y: zm.y ?? null } : null, hiddenSeries: [...hid], streamLocked: lk0(), completeness: p.completeness, error: err, series: sM[1] }),
      commands: [
        cmd('zoom', (a) => zr({ ...(iP(a['x']) ? { x: a['x'] } : {}), ...(iP(a['y']) ? { y: a['y'] } : {}) })),
        cmd('reset_zoom', () => zr(null)),
        cmd('toggle_series', (a) => {
          let ph0 = [...hid], ps = so, nm = typeof a['series'] === 'string' ? a['series'] : '', iso = a['isolate'] === true;
          nm && tg(nm, iso);
          return { value: { hiddenSeries: [...hid] }, undo: () => { hid.clear(); ph0.forEach((k) => hid.add(k)); so = ps; bp(true); rn(); }, redo: () => nm && tg(nm, iso) };
        }),
        cmd('export_csv', () => ({ csv: csv() }), true),
      ],
    }, { signal });
    rn();
  };

  let hr = H as unknown as Record<string, unknown>;
  for (let k of SIMPLE) { let has = Object.hasOwn(H, k), v = hr[k]; Object.defineProperty(H, k, { get: () => p[k], set: (u: unknown) => sP(k, u) }); has && sP(k, v); }
  Object.assign(H, {
    setZoom, resetZoom: (e = true) => setZoom(null, e), toggleSeries: tg, exportCsv: csv, hitTest, renderNow: rn,
    _sync: (x: number | null) => { !H.isConnected || x === null || !xs ? tip(null) : (tip(hA(x)), hx = x); },
  });
  return [mn, uM, (n: string, nx: string | null) => (ATTRS[n] ? sP(ATTRS[n]!, nx) : n === 'loading' ? (H.loading = nx !== null) : sc0()), () => [zm, ms, lk0()] as const] as const;
}

export class ImpPlot extends HTMLElement {
  static readonly observedAttributes = [...Object.keys(ATTRS), 'disabled', 'loading', 'aria-busy'];
  declare marks: readonly PlotMark[]; declare x: AxisSpec | undefined; declare y: AxisSpec | undefined; declare color: PlotColorSpec | undefined;
  declare tz: string; declare legend: boolean | undefined; declare title: string; declare completeness: PlotCompleteness;
  declare syncKey: string; declare brush: PlotBrushMode;
  declare setZoom: (z: PlotZoom | null, emit?: boolean) => void; declare resetZoom: (emit?: boolean) => void;
  declare toggleSeries: (name: string, isolate?: boolean) => void; declare exportCsv: () => string;
  declare hitTest: (stageX: number) => readonly PlotHit[]; declare renderNow: () => void; declare _sync: (x: number | null) => void;
  readonly _ = mc(this, (...ns) => super.append(...ns));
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
  attributeChangedCallback(n: string, pv: string | null, nx: string | null): void { pv !== nx && this._[2](n, nx); }
  override append(row: Readonly<Record<string, number>>, markIndex?: number): void;
  override append(...nodes: (string | Node)[]): void;
  override append(...a: unknown[]): void {
    let [r, i] = a;
    if (r && typeof r === 'object' && !(r instanceof Node) && (isN(i) || i == null)) {
      let d = (isN(i) ? this.marks[i] : this.marks.find((q) => isPlotRingBuffer(q.data)))?.data;
      isPlotRingBuffer(d) && d.append(r as Readonly<Record<string, number>>);
    } else super.append(...(a as (string | Node)[]));
  }
}
export const definePlot = (): void => { globalThis.customElements && !customElements.get('imp-plot') && customElements.define('imp-plot', ImpPlot); };
definePlot();
