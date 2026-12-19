// Headless chart math kernel (@imp/core/plot-math, ui/SPEC.md §1.1, §7.2.2). Zero DOM, zero deps.

export type NumericColumn = readonly number[] | Float32Array | Float64Array;
export type Column = NumericColumn | readonly (string | number | null | undefined)[];
export type ContinuousScaleType = 'linear' | 'log' | 'symlog' | 'time';
export type ScaleType = ContinuousScaleType | 'band' | 'ordinal';
export type MarkerShape = 'circle' | 'square' | 'triangle' | 'diamond' | 'cross' | 'plus' | 'ring';

export interface ContinuousScale {
  readonly type: ContinuousScaleType;
  readonly domain: readonly [number, number];
  readonly range: readonly [number, number];
  readonly constant?: number;
  scale(value: number): number;
  invert(px: number): number;
  ticks(count?: number): number[];
}

export interface BandScale {
  readonly type: 'band';
  readonly domain: readonly string[];
  readonly range: readonly [number, number];
  readonly bandwidth: number;
  readonly step: number;
  scale(value: string): number | undefined;
  center(value: string): number | undefined;
  index(value: string): number;
  invert(px: number): string | undefined;
}

export interface OrdinalScale<V = string> {
  readonly type: 'ordinal';
  readonly domain: readonly string[];
  readonly range: readonly V[];
  scale(value: string): V | undefined;
  index(value: string): number;
}

export interface DomainResult {
  readonly domain: readonly [number, number];
  readonly droppedNonPositive: number;
  readonly finiteCount: number;
  readonly empty: boolean;
}

export interface DomainOptions {
  readonly includeZero?: boolean;
  readonly padDegenerate?: boolean;
}

export interface StackResult {
  readonly layers: readonly { readonly y0: Float64Array; readonly y1: Float64Array }[];
  readonly domain: readonly [number, number];
}

export interface M4Options {
  readonly gapMs?: number;
  readonly xMin?: number;
  readonly xMax?: number;
  readonly order?: Uint32Array | null;
  readonly out?: Int32Array;
}

export interface M4Result {
  readonly indices: Int32Array;
  readonly count: number;
}

export interface DotBinResult {
  readonly bx: Float32Array;
  readonly by: Float32Array;
  readonly counts: Uint32Array;
  readonly maxCount: number;
  readonly bins: number;
}

export interface RectAggResult {
  readonly gx: Uint16Array;
  readonly gy: Uint16Array;
  readonly values: Float64Array;
  readonly counts: Uint32Array;
  readonly min: number;
  readonly max: number;
  readonly cols: number;
  readonly rows: number;
  readonly cellW: number;
  readonly cellH: number;
  readonly length: number;
}

export interface SeriesStats {
  readonly count: number;
  readonly min: number | null;
  readonly p50: number | null;
  readonly p95: number | null;
  readonly max: number | null;
  readonly last: number | null;
}

export interface NearestHit {
  readonly index: number;
  readonly x: number;
  readonly y: number;
  readonly distX: number;
}

export interface SeriesStyle {
  readonly colorIndex: 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7;
  readonly dash: readonly number[];
  readonly marker: MarkerShape;
  readonly secondaryActive: boolean;
}

const RING: unique symbol = Symbol();

export interface PlotRingBuffer {
  readonly [RING]: true;
  readonly capacity: number;
  readonly length: number;
  readonly totalAppended: number;
  columns(): readonly string[];
  append(row: Readonly<Record<string, number>>): void;
  at(column: string, index: number): number;
  readInto(column: string, target?: Float64Array): Float64Array;
  toArray(column: string): Float64Array;
  clear(): void;
  subscribe(listener: () => void): () => void;
}

const DAY = 864e5, LMIN = 1e-300, MAXV = Number.MAX_VALUE, fin = Number.isFinite, F64 = Float64Array, { abs, ceil, floor, log10, max, min, round, sign } = Math;
const T_STEPS = [...[1, 10, 100, 1e3].flatMap((u) => [u, u * 2, u * 5]), 1e4, 15e3, 3e4, ...[1, 2, 5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880, 10080, 20160].map((m) => m * 6e4)];
const SD: readonly (readonly number[])[] = [[], [6, 3], [2, 2.5], [8, 3, 2, 3], [4, 4], [10, 2.5, 2, 2.5], [3, 2]];
const SM: readonly MarkerShape[] = ['circle', 'square', 'triangle', 'diamond', 'cross', 'plus', 'ring'];
export const isBaselineSeriesName = (s: string): boolean => /^(others?|baseline|reference)$/i.test(s.trim());

const ok = (v: number, f: number): number => (fin(v) ? v : f);
const numAt = (c: Column, i: number): number => { const v = c[i]; return typeof v === 'number' ? v : NaN; };
export const hasIndexGap = (xs: Column, a: number, b: number): boolean => {
  const d = b > a ? 1 : -1; return a >= 0 && abs(b - a) > 1 && (!fin(numAt(xs, a + d)) || !fin(numAt(xs, b - d)));
};
const clp = (v: number, a: number, b: number): number => (v < a ? a : v > b ? b : v);
const nt = (c = 5): number => (fin(c) ? clp(c | 0, 1, 64) : 5);
const nz = (v: number, e = 0): number => (abs(v) <= e ? 0 : v);
const ord2 = (a: number, b: number): [number, number, boolean] => (a > b ? [b, a, true] : [a, b, false]);
const finT = (o: number[], f: number, r: boolean): number[] => (o.length || o.push(f), r ? o.reverse() : o);
const bsearch = (xs: Column, o: Uint32Array | null, a: number, b: number, t: number, eq?: boolean): number => {
  while (a < b) { const m = (a + b) >>> 1, v = numAt(xs, o ? o[m]! : m); if (eq ? v <= t : v < t) a = m + 1; else b = m; }
  return a;
};
const dedupe = (src: readonly string[]): [string[], Map<string, number>] => {
  const m = new Map<string, number>(); for (const k of src) if (!m.has(k)) m.set(k, m.size); return [[...m.keys()], m];
};
const stepOf = (sp: number, n: number): number => {
  const r = sp / max(1, n), p = 10 ** floor(log10(r)), e = r / p;
  return fin(r) && r > 0 ? (e > 7.07 ? 10 : e > 3.16 ? 5 : e > 1.414 ? 2 : 1) * p : 0;
};

export function resolveSeriesStyle(i: number, name: string, total: number, force = false): SeriesStyle {
  const sec = force || total > 1, n = i | 0, s = ((n % 7) + 7) % 7, k = (s + (n > 6 ? (n / 7) | 0 : 0)) % 7;
  return isBaselineSeriesName(name)
    ? { colorIndex: 7, dash: sec ? [4, 3] : [], marker: 'ring', secondaryActive: sec }
    : { colorIndex: s as SeriesStyle['colorIndex'], dash: sec ? SD[k]! : [], marker: SM[k]!, secondaryActive: sec };
}

export function niceLinearTicks(min: number, max: number, count = 5): number[] {
  if (!fin(min) || !fin(max)) return [];
  const [lo, hi, rev] = ord2(min, max), s = stepOf(hi - lo, nt(count)), out: number[] = [];
  if (lo === hi || !s) return lo === hi ? [nz(lo)] : [nz(min), nz(max)];
  for (let i = ceil(lo / s - 1e-10), e = floor(hi / s + 1e-10); i <= e && out.length < 256; i++) out.push(nz(+(i * s).toPrecision(12), s * 1e-10));
  return finT(out, nz(lo), rev);
}

export function niceDomain(min: number, max: number, count = 5): [number, number] {
  if (!fin(min) || !fin(max)) return [0, 1];
  if (min === max) { const p = abs(min) * 0.05 || 1; return [min - p, max + p]; }
  const [lo, hi, rev] = ord2(min, max), s = stepOf(hi - lo, nt(count));
  if (!s) return [min, max];
  const a = nz(floor(lo / s + 1e-10) * s, s * 1e-10), b = nz(ceil(hi / s - 1e-10) * s, s * 1e-10);
  return rev ? [b, a] : [a, b];
}

export function computeContinuousDomain(cols: readonly Column[], type: ContinuousScaleType, opts?: DomainOptions): DomainResult {
  let lo = Infinity, hi = -Infinity, drop = 0, fc = 0;
  const lg = type === 'log';
  for (const c of cols) for (let i = 0; i < c.length; i++) {
    const v = numAt(c, i);
    if (fin(v)) { if (lg && v <= 0) drop++; else { fc++; if (v < lo) lo = v; if (v > hi) hi = v; } }
  }
  if (!fc) return { domain: lg ? [1, 10] : [0, type === 'time' ? 1e3 : 1], droppedNonPositive: drop, finiteCount: 0, empty: true };
  if (!lg && opts?.includeZero) { if (lo > 0) lo = 0; if (hi < 0) hi = 0; }
  if (lo === hi && opts?.padDegenerate !== false) {
    if (lg) { lo = max(LMIN, lo / 10); hi = min(MAXV, hi * 10); }
    else { const p = type === 'time' ? 500 : abs(lo) * 0.05 || 1; lo -= p; hi += p; }
  }
  return { domain: [lo, hi], droppedNonPositive: drop, finiteCount: fc, empty: false };
}

export function inferScaleType(col: Column | undefined): 'linear' | 'time' | 'band' {
  let n = 0, ep = 0;
  for (let i = 0, m = min(col?.length ?? 0, 32); i < m; i++) {
    const v = col![i]; if (typeof v === 'string') return 'band';
    if (typeof v === 'number' && fin(v)) { n++; if (v >= 9466848e5 && v <= 41024448e5) ep++; }
  }
  return n && ep === n ? 'time' : 'linear';
}

function mkScale(type: ContinuousScaleType, d: [number, number], r: readonly [number, number], fwd: (v: number) => number, inv: (u: number) => number, ticks: (c?: number) => number[], constant?: number): ContinuousScale {
  const r0 = ok(r[0], 0), r1 = ok(r[1], 0), u0 = fwd(d[0]), du = fwd(d[1]) - u0, dr = r1 - r0;
  return {
    type, domain: d, range: [r0, r1], ...(constant !== undefined ? { constant } : {}),
    scale: (v) => { const u = fwd(v); return fin(u) ? r0 + (du ? (u - u0) / du : 0.5) * dr : NaN; },
    invert: (p) => (fin(p) ? (dr && du ? inv(u0 + ((p - r0) / dr) * du) : d[0]) : NaN),
    ticks,
  };
}
const idFn = (v: number): number => (fin(v) ? v : NaN);

export function createLinearScale(d: readonly [number, number], r: readonly [number, number]): ContinuousScale {
  const m: [number, number] = [ok(d[0], 0), ok(d[1], 1)];
  return mkScale('linear', m, r, idFn, idFn, (c) => niceLinearTicks(m[0], m[1], c));
}

const tzOff = (ms: number, tz?: string): number => {
  if (!tz || /^utc$/i.test(tz)) return 0;
  if (tz === 'local') return -new Date(ms).getTimezoneOffset() * 6e4;
  try { return Date.parse(`${new Date(ms).toLocaleString('sv-SE', { timeZone: tz }).replace(' ', 'T')}Z`) - floor(ms / 1e3) * 1e3; } catch { return 0; }
};

export function niceTimeTicks(minMs: number, maxMs: number, count = 5, tz?: string): number[] {
  if (!fin(minMs) || !fin(maxMs) || minMs === maxMs || max(abs(minMs), abs(maxMs)) > 8.63e15) return niceLinearTicks(minMs, maxMs, count);
  const [lo, hi, rev] = ord2(minMs, maxMs), tgt = (hi - lo) / nt(count), out: number[] = [];
  if (tgt <= 14 * DAY) {
    const s = T_STEPS.find((x) => x >= tgt * 0.75) ?? 14 * DAY, o0 = s >= 36e5 ? tzOff(lo, tz) : 0;
    for (let w = ceil((lo + o0) / s) * s, k = 0; out.length < 256 && k < 512; k++, w += s) {
      const t = s >= 36e5 ? w - tzOff(w - o0, tz) : w;
      if (!(t <= hi)) break; if (t >= lo && t !== out.at(-1)) out.push(t); if (!(w + s > w)) break;
    }
  } else {
    const mr = tgt / (30.44 * DAY), ms = [1, 2, 3, 6].find((m) => mr <= m * 1.5) ?? max(1, round(stepOf(mr / 12, 1))) * 12, d0 = new Date(lo + tzOff(lo, tz));
    for (let ym = floor((d0.getUTCFullYear() * 12 + d0.getUTCMonth()) / ms) * ms, k = 0; out.length < 256 && k < 512; ym += ms, k++) {
      const w = Date.UTC(floor(ym / 12), ((ym % 12) + 12) % 12, 1), t = w - tzOff(w, tz);
      if (!(t <= hi)) break; if (t >= lo) out.push(t);
    }
  }
  return finT(out, lo, rev);
}

export function createTimeScale(d: readonly [number, number], r: readonly [number, number], tz?: string): ContinuousScale {
  const m: [number, number] = [ok(d[0], 0), ok(d[1], 1e3)];
  return mkScale('time', m, r, idFn, idFn, (c) => niceTimeTicks(m[0], m[1], c, tz));
}

export function createLogScale(d: readonly [number, number], r: readonly [number, number]): ContinuousScale {
  const d0 = d[0] > 0 && fin(d[0]) ? max(LMIN, d[0]) : 1;
  const d1 = d[1] > 0 && fin(d[1]) ? max(LMIN, d[1]) : d0 === 1 ? 10 : min(MAXV, d0 * 10);
  return mkScale('log', [d0, d1], r, (v) => (v > 0 && fin(v) ? log10(v) : NaN), (u) => (u > 308.25 ? MAXV : u < -300 ? LMIN : 10 ** u), (c) => {
    const n = nt(c), [lo, hi, rev] = ord2(d0, d1), e0 = floor(log10(lo) + 1e-12), sp = ceil(log10(hi) - 1e-12) - e0;
    if (lo === hi) return [lo];
    const st = max(1, ceil(sp / n)), out: number[] = [];
    for (let e = ceil(e0 / st) * st; sp > 0 && e <= e0 + sp && out.length < 128; e += st)
      for (const m of st < 2 && sp <= n >> 1 ? [1, 2, 5] : [1]) { const v = 10 ** e * m; if (fin(v) && v >= lo * (1 - 1e-11) && v <= hi * (1 + 1e-11)) out.push(v); }
    return finT(out.length ? out : niceLinearTicks(lo, hi, n).filter((v) => v > 0), lo, rev);
  });
}

export function createSymlogScale(d: readonly [number, number], r: readonly [number, number], constant = 1): ContinuousScale {
  const c = constant > 0 && fin(constant) ? constant : 1, dm: [number, number] = [ok(d[0], -1), ok(d[1], 1)];
  return mkScale('symlog', dm, r, (v) => (fin(v) ? sign(v) * Math.log1p(abs(v) / c) : NaN),
    (u) => sign(u) * (abs(u) > 709 ? MAXV : c * Math.expm1(abs(u))), (cnt) => {
      const n = nt(cnt), [lo, hi, rev] = ord2(dm[0], dm[1]), mx = max(-lo, hi), out: number[] = [];
      if (lo === hi || mx <= c * 2) return niceLinearTicks(dm[0], dm[1], n);
      const ce = ceil(log10(c) - 1e-12), he = floor(log10(mx) + 1e-12);
      const st = max(1, ceil((he - ce + 1) / (lo < 0 && hi > 0 ? max(1, (n - 1) >> 1) : n)));
      const push = (v: number): void => { if (fin(v) && v >= lo && v <= hi) out.push(v); };
      for (let e = he; lo < 0 && e >= ce; e -= st) push(-(10 ** e));
      push(0);
      for (let e = ce; hi > 0 && e <= he; e += st) push(10 ** e);
      return finT(out, nz(lo), rev);
    }, c);
}

export const createContinuousScale = (t: ContinuousScaleType, d: readonly [number, number], r: readonly [number, number], o?: { readonly tz?: string; readonly constant?: number }): ContinuousScale =>
  t === 'log' ? createLogScale(d, r) : t === 'symlog' ? createSymlogScale(d, r, o?.constant) : t === 'time' ? createTimeScale(d, r, o?.tz) : createLinearScale(d, r);

export function createBandScale(domain: readonly string[], range: readonly [number, number], opts?: { readonly paddingInner?: number; readonly paddingOuter?: number }): BandScale {
  const [ks, map] = dedupe(domain), r0 = ok(range[0], 0), r1 = ok(range[1], 0), n = ks.length, dir = r1 >= r0 ? 1 : -1;
  const pi = clp(opts?.paddingInner ?? 0.2, 0, 0.95), po = clp(opts?.paddingOuter ?? 0.1, 0, 1);
  const step = n ? abs(r1 - r0) / max(1, n - pi + po * 2) : 0, bw = step * (1 - pi), s0 = r0 + dir * step * po;
  const scale = (v: string): number | undefined => { const i = map.get(v); return i === undefined ? undefined : dir > 0 ? s0 + i * step : s0 - i * step - bw; };
  return {
    type: 'band', domain: ks, range: [r0, r1], bandwidth: bw, step, scale,
    center: (v) => { const p = scale(v); return p === undefined ? undefined : p + bw / 2; },
    index: (v) => map.get(v) ?? -1,
    invert: (p) => !step || !fin(p) || p < min(r0, r1) || p > max(r0, r1) ? undefined : ks[clp(floor(((dir > 0 ? p - s0 : s0 - p) + step * pi / 2) / step), 0, n - 1)],
  };
}

export function createOrdinalScale<V = string>(domain: readonly string[], values: readonly V[]): OrdinalScale<V> {
  const [ks, map] = dedupe(domain), vs = [...values];
  return { type: 'ordinal', domain: ks, range: vs, scale: (v) => { const i = map.get(v); return i === undefined ? undefined : vs[i % vs.length]; }, index: (v) => map.get(v) ?? -1 };
}

export function stackDiverging(series: readonly Column[], len = max(0, ...series.map((s) => s.length))): StackResult {
  const n = max(0, len | 0), pos = new F64(n), neg = new F64(n);
  let lo = 0, hi = 0;
  return {
    layers: series.map((c) => {
      const y0 = new F64(n), y1 = new F64(n);
      for (let i = 0; i < n; i++) {
        const v = ok(numAt(c, i), 0), b = v < 0 ? neg : pos, w = (y1[i] = (y0[i] = b[i]!) + v);
        b[i] = w; if (w < lo) lo = w; if (w > hi) hi = w;
      }
      return { y0, y1 };
    }),
    domain: [lo, hi],
  };
}

export function ensureSortedIndices(xs: Column): Uint32Array | null {
  let pv = -Infinity, sorted = true, k = 0;
  for (let i = 0; i < xs.length; i++) { const v = numAt(xs, i); if (fin(v)) { if (v < pv) sorted = false; pv = v; k++; } else sorted = false; }
  if (sorted || xs.length < 2) return null;
  const o = new Uint32Array(k);
  for (let i = 0, w = 0; i < xs.length; i++) if (fin(numAt(xs, i))) o[w++] = i;
  return o.sort((a, b) => ((xs[a] as number) - (xs[b] as number)) || a - b);
}

export function decimateM4(xs: Column, ys: Column, xScale: ContinuousScale, widthPx: number, opts?: M4Options): M4Result {
  const cols = max(1, ok(widthPx, 1) | 0), ord = opts?.order ?? null, tot = ord ? ord.length : min(xs.length, ys.length);
  let out = opts?.out && opts.out.length >= cols * 4 + 8 ? opts.out : new Int32Array(cols * 4 + 8);
  if (!tot) return { indices: out, count: 0 };
  const [d0, d1] = xScale.domain, [r0, r1] = xScale.range, xMin = opts?.xMin ?? min(d0, d1), xMax = opts?.xMax ?? max(d0, d1);
  const rLo = min(r0, r1), pk = cols / (abs(r1 - r0) || cols), gap = opts?.gapMs && opts.gapMs > 0 ? opts.gapMs : Infinity;
  const lk = (xScale.type === 'linear' || xScale.type === 'time') && d1 !== d0 ? (r1 - r0) / (d1 - d0) : 0;
  const a0 = tot > 64 ? bsearch(xs, ord, 0, tot, xMin) : 0, e = tot > 64 ? min(tot, bsearch(xs, ord, a0, tot, xMax, true) + 1) : tot;
  const xGap = !!(ord && ord.length < xs.length);
  let w = 0, bc = -2, fi = -1, li = -1, loI = -1, hiI = -1, loP = 0, hiP = 0, loY = 0, hiY = 0, px0 = NaN, pi = -1, brk = false;
  const put = (v: number): void => { if (w === out.length) { const g = new Int32Array(w * 2); g.set(out); out = g; } out[w++] = v; };
  const flush = (): void => {
    if (fi < 0) return;
    const [a, b] = loP < hiP ? [loI, hiI] : [hiI, loI];
    put(fi); if (a !== fi && a !== li) put(a); if (b !== a && b !== fi && b !== li) put(b); if (li !== fi) put(li);
    fi = -1; bc = -2;
  };
  const cut = (): void => { flush(); brk ||= w > 0; px0 = NaN; };
  for (let p = a0 ? a0 - 1 : 0; p < e; p++) {
    const i = ord ? ord[p]! : p, vx = xs[i] as number, vy = ys[i] as number;
    if (xGap && hasIndexGap(xs, pi, i)) cut();
    pi = i;
    if (typeof vx !== 'number' || typeof vy !== 'number' || !fin(vx + vy)) { cut(); continue; }
    if (vx - px0 > gap) cut();
    px0 = vx; if (vx < xMin || vx > xMax) continue;
    const px = lk ? r0 + (vx - d0) * lk : xScale.scale(vx);
    if (!fin(px)) { cut(); continue; }
    if (brk) { put(-1); brk = false; }
    const c = clp(floor((px - rLo) * pk), 0, cols - 1);
    if (c !== bc) { flush(); bc = c; fi = li = loI = hiI = i; loP = hiP = p; loY = hiY = vy; }
    else { li = i; if (vy < loY) { loY = vy; loI = i; loP = p; } if (vy > hiY) { hiY = vy; hiI = i; hiP = p; } }
  }
  flush(); return { indices: out, count: w };
}

function gridBin(xs: Column, ys: Column, vs: Column | undefined, xS: ContinuousScale, yS: ContinuousScale, cols: number, rows: number, cw: number, ch: number, mode: string) {
  const sz = cols * rows, dot = !mode, cnt = new Uint32Array(sz), a = new F64(sz), b = dot ? new F64(sz) : null;
  if (mode === 'max') a.fill(-Infinity);
  const x0 = min(...xS.range), y0 = min(...yS.range), w = cols * cw, h = rows * ch, useV = !!(!dot && mode !== 'count' && vs);
  let len = 0, maxCount = 0, mn = Infinity, mx = -Infinity;
  for (let i = 0, n = min(xs.length, ys.length, useV && vs ? vs.length : Infinity); i < n; i++) {
    const v = useV ? numAt(vs!, i) : 1, dx = xS.scale(numAt(xs, i)) - x0, dy = yS.scale(numAt(ys, i)) - y0;
    if (fin(v) && dx >= 0 && dx <= w && dy >= 0 && dy <= h) {
      const k = min(rows - 1, (dy / ch) | 0) * cols + min(cols - 1, (dx / cw) | 0), nc = ++cnt[k]!;
      if (nc === 1) len++; if (nc > maxCount) maxCount = nc;
      if (b) { a[k]! += x0 + dx; b[k]! += y0 + dy; } else a[k] = mode === 'max' ? max(a[k]!, v) : a[k]! + v;
    }
  }
  const bx = new Float32Array(dot ? len : 0), by = new Float32Array(dot ? len : 0), gx = new Uint16Array(dot ? 0 : len), gy = new Uint16Array(dot ? 0 : len);
  const values = new F64(dot ? 0 : len), counts = new Uint32Array(len);
  for (let k = 0, j = 0; k < sz; k++) if (cnt[k]) {
    const c = (counts[j] = cnt[k]!);
    if (b) { bx[j] = a[k]! / c; by[j++] = b[k]! / c; }
    else { const v = (values[j] = mode === 'mean' ? a[k]! / c : a[k]!); gx[j] = k % cols; gy[j++] = (k / cols) | 0; if (v < mn) mn = v; if (v > mx) mx = v; }
  }
  return { bx, by, gx, gy, values, counts, maxCount, bins: len, min: len ? mn : 0, max: len ? mx : 0, cols, rows, cellW: cw, cellH: ch, length: len };
}

export function decimateDotBins(xs: Column, ys: Column, xS: ContinuousScale, yS: ContinuousScale, w: number, h: number, binPx = 2): DotBinResult {
  const b = max(1, binPx); return gridBin(xs, ys, undefined, xS, yS, ceil(max(1, w) / b), ceil(max(1, h) / b), b, b, '');
}

export function decimateRectAgg(xs: Column, ys: Column, vs: Column | undefined, xS: ContinuousScale, yS: ContinuousScale, w: number, h: number, o?: { readonly cols?: number; readonly rows?: number; readonly mode?: 'mean' | 'sum' | 'max' | 'count' }): RectAggResult {
  const W = max(1, w), H = max(1, h), c = clp((o?.cols ?? min(128, ceil(W / 4))) | 0, 1, 512), r = clp((o?.rows ?? min(64, ceil(H / 4))) | 0, 1, 512);
  return gridBin(xs, ys, vs, xS, yS, c, r, W / c, H / r, o?.mode ?? (vs ? 'mean' : 'count'));
}

export function findNearestPoint(xs: Column, ys: Column, tx: number, o?: { readonly order?: Uint32Array | null; readonly xMin?: number; readonly xMax?: number }): NearestHit | null {
  const ord = o && 'order' in o ? (o.order ?? null) : ensureSortedIndices(xs), n = fin(tx) ? (ord ? ord.length : min(xs.length, ys.length)) : 0, lo = o?.xMin ?? -Infinity, hi = o?.xMax ?? Infinity;
  let hit: NearestHit | null = null, best = Infinity;
  const chk = (p: number): boolean => {
    const i = ord ? ord[p]! : p, vx = numAt(xs, i), vy = numAt(ys, i), d = abs(vx - tx);
    if (d > best) return true;
    if (vx >= lo && vx <= hi && fin(vx + vy) && d < best) hit = { index: i, x: vx, y: vy, distX: (best = d) };
    return false;
  };
  const a = n ? bsearch(xs, ord, 0, n, tx) : 0;
  for (let l = a - 1; l >= 0 && !chk(l); l--);
  for (let r = a; r < n && !chk(r); r++);
  return hit;
}

export function quantile(s: NumericColumn, p: number): number {
  const n = s.length, x = (n - 1) * clp(p, 0, 1), i = floor(x);
  return !n || !fin(p) ? NaN : i >= n - 1 ? s[n - 1]! : s[i]! + (s[i + 1]! - s[i]!) * (x - i);
}

export function computeSeriesStats(vs: Column): SeriesStats {
  const b = new F64(vs.length); let k = 0, last: number | null = null;
  for (let i = 0; i < vs.length; i++) { const v = numAt(vs, i); if (fin(v)) b[k++] = last = v; }
  const a = b.subarray(0, k).sort(), q = (f: number): number | null => (k ? quantile(a, f) : null);
  return { count: k, min: q(0), p50: q(0.5), p95: q(0.95), max: q(1), last };
}

export const isPlotRingBuffer = (v: unknown): v is PlotRingBuffer => typeof v === 'object' && v !== null && RING in v;

export function createPlotRingBuffer(capacity: number, initialColumns?: readonly string[]): PlotRingBuffer {
  if (!fin(capacity) || capacity < 1) throw new RangeError();
  const cap = capacity | 0, cols = new Map<string, [Float64Array, Float64Array]>(), subs = new Set<() => void>();
  let head = 0, len = 0, total = 0;
  const ensure = (k: string): void => { cols.has(k) || cols.set(k, [new F64(cap).fill(NaN), new F64(cap)]); };
  initialColumns?.forEach(ensure);
  return {
    [RING]: true, capacity: cap,
    get length() { return len; }, get totalAppended() { return total; },
    columns: () => [...cols.keys()],
    append(row) {
      Object.keys(row).forEach(ensure);
      cols.forEach(([b], k) => { b[head] = typeof row[k] === 'number' ? row[k]! : NaN; });
      head = (head + 1) % cap; if (len < cap) len++; total++; subs.forEach((f) => f());
    },
    at: (col, i) => { const p = cols.get(col); return !p || i < 0 || i >= len ? NaN : p[0][(len < cap ? i : head + i) % cap]!; },
    readInto(col, target) {
      const p = cols.get(col), out = target && target.length >= len ? target : (p?.[1] ?? new F64(len));
      if (!p || !len) return out.subarray(0, 0);
      if (len < cap || !head) out.set(p[0].subarray(0, len));
      else { out.set(p[0].subarray(head)); out.set(p[0].subarray(0, head), cap - head); }
      return out.subarray(0, len);
    },
    toArray(col) { return new F64(this.readInto(col)); },
    clear() { head = len = 0; cols.forEach(([b]) => b.fill(NaN)); subs.forEach((f) => f()); },
    subscribe: (f) => (subs.add(f), () => { subs.delete(f); }),
  };
}
