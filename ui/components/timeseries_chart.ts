const TS_SVG_NS = 'http://www.w3.org/2000/svg';
const TS_STYLE_ID = 'imp-timeseries-chart-css';

export const TIMESERIES_CHART_CSS = `@layer components {
  imp-timeseries-chart,
  .imp-ts-chart {
    position: relative;
    display: block;
    min-width: 0;
    width: 100%;
    outline: none;
  }
  .imp-ts-chart:focus-visible .imp-ts-svg {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
    border-radius: var(--imp-radius-sm, 6px);
  }
  .imp-ts-svg {
    width: 100%;
    height: auto;
    min-height: 80px;
    display: block;
    overflow: visible;
    user-select: none;
    touch-action: pan-y;
  }
  .imp-ts-tooltip {
    position: absolute;
    z-index: var(--imp-z-tooltip, 90);
    pointer-events: none;
    min-width: 148px;
    max-width: min(280px, calc(100% - 16px));
    padding: 6px 8px;
    border-radius: var(--imp-radius-sm, 6px);
    background: var(--imp-surface-high, var(--surface));
    border: 1px solid var(--imp-hairline-strong, var(--bd));
    box-shadow: var(--shadow-float);
    color: var(--fg);
    font-size: var(--imp-fs-2xs, 11px);
    line-height: 1.4;
    font-variant-numeric: tabular-nums;
  }
  .imp-ts-tooltip[hidden] {
    display: none;
  }
  .imp-ts-tt-title {
    font-weight: 700;
    color: var(--fg);
    margin-bottom: 2px;
  }
  .imp-ts-tt-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .imp-ts-tt-lbl {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .imp-ts-tt-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
  }
  .imp-ts-tt-val {
    font-weight: 600;
    color: var(--fg);
    white-space: nowrap;
  }
  .imp-ts-tt-extra {
    margin-top: 3px;
    padding-top: 3px;
    border-top: 1px solid var(--imp-hairline, var(--bd));
    color: var(--muted);
  }
}`;

/** Inject `<imp-timeseries-chart>` component styles idempotently into `document.head`. */
export function ensureTimeseriesChartStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(TS_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = TS_STYLE_ID;
  style.textContent = TIMESERIES_CHART_CSS;
  document.head.appendChild(style);
}

export type TimeseriesStrokeStyle = 'solid' | 'dotted' | 'dashed';
export type TimeseriesYScale = 'linear' | 'log';
export type TimeseriesYMode = 'auto' | 'percent';

export interface TimeseriesPoint {
  tsMs: number;
  value: number | null;
}

export interface TimeseriesSeries {
  key: string;
  label: string;
  color?: string;
  strokeStyle?: TimeseriesStrokeStyle;
  strokeWidth?: number;
  fillArea?: boolean;
  fillOpacity?: number;
  values?: readonly (number | null)[];
  points?: readonly TimeseriesPoint[];
  hidden?: boolean;
}

export interface TimeseriesBand {
  key?: string;
  startTsMs: number;
  endTsMs: number;
  label?: string;
  tone?: 'bad' | 'warn' | 'accent' | 'ok';
  color?: string;
  capColor?: string;
  minWidthPx?: number;
}

export interface TimeseriesThreshold {
  key?: string;
  value: number;
  label?: string;
  color?: string;
  strokeStyle?: TimeseriesStrokeStyle;
  strokeWidth?: number;
}

export interface TimeseriesMarker {
  key?: string;
  tsMs: number;
  label?: string;
  color?: string;
  strokeStyle?: TimeseriesStrokeStyle;
}

export interface TimeseriesBreachContext {
  tsMs: number;
  value: number;
  ceiling: number;
  index: number;
}

export interface TimeseriesBreachFill {
  key: string;
  seriesKey: string;
  ceilingSeriesKey?: string;
  ceilingValues?: readonly (number | null)[];
  ceilingPoints?: readonly TimeseriesPoint[];
  ceilingValue?: number;
  activeIndices?: readonly number[];
  activeMask?: readonly boolean[];
  activePredicate?: (ctx: TimeseriesBreachContext) => boolean;
  tone: 'warn' | 'bad';
  fillColor?: string;
  strokeColor?: string;
  strokeWidth?: number;
  showBreachDots?: boolean;
}

export interface TimeseriesFocusEntry {
  key: string;
  label: string;
  color: string;
  value: number | null;
  formatted: string;
}

export interface TimeseriesFocusContext {
  index: number;
  tsMs: number | null;
  timeLabel: string;
  entries: readonly TimeseriesFocusEntry[];
}

export interface TimeseriesTooltipData {
  title?: string;
  lines?: readonly string[];
}

/**
 * Pure single-Y-axis native-unit time-series chart configuration.
 * Intentionally omits any `y2` or secondary Y-axis field by construction.
 */
export interface TimeseriesChartConfig {
  series: readonly TimeseriesSeries[];
  xLabels?: readonly string[];
  xDomain?: {minTs: number; maxTs: number};
  yUnit?: string;
  yMode?: TimeseriesYMode;
  yScale?: TimeseriesYScale;
  yMin?: number;
  yMax?: number;
  yFmt?: (v: number) => string;
  splitDropThreshold?: number;
  bands?: readonly TimeseriesBand[];
  thresholds?: readonly TimeseriesThreshold[];
  markers?: readonly TimeseriesMarker[];
  breachFills?: readonly TimeseriesBreachFill[];
  height?: number;
  emptyText?: string;
  ariaLabel?: string;
  syncGroup?: string;
  formatTime?: (tsMs: number) => string;
  formatTooltip?: (ctx: TimeseriesFocusContext) => TimeseriesTooltipData;
  onPointFocus?: (ctx: TimeseriesFocusContext | null) => void;
  className?: string;
}

interface Geom {
  W: number;
  H: number;
  padL: number;
  padR: number;
  padT: number;
  padB: number;
  pw: number;
  ph: number;
  nPts: number;
  yMin: number;
  yMax: number;
  yScale: TimeseriesYScale;
  isPct: boolean;
  yFmt: (v: number) => string;
  xDomain?: {minTs: number; maxTs: number};
  xFor: (i: number) => number;
  yFor: (v: number) => number;
  xForTs: (tsMs: number) => number;
  splitDropThreshold?: number;
}

interface ResolvedSample {
  x: number;
  y: number;
  v: number;
  tsMs: number;
  idx: number;
}

const SYNC_GROUPS = new Map<string, Set<ImpTimeseriesChart>>();

/** Format a Unix timestamp in milliseconds as `HH:MM PT` (`America/Los_Angeles`). */
export function formatPtTime(tsMs: number): string {
  if (!Number.isFinite(tsMs) || tsMs <= 0) return '';
  try {
    return (
      new Date(tsMs).toLocaleTimeString('en-US', {
        timeZone: 'America/Los_Angeles',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      }) + ' PT'
    );
  } catch {
    return '';
  }
}

/** Compute clean rounded upper bound (`[1.2, 2, 2.5, 5, 10] × 10^k`) for single-axis counts/rates. */
export function niceAxisMax(rawMax: number): number {
  if (!(rawMax > 0) || !Number.isFinite(rawMax)) return 10;
  const pow = Math.pow(10, Math.floor(Math.log10(rawMax)));
  const norm = rawMax / pow;
  const nice =
    norm <= 1.2 ? 1.2 : norm <= 2 ? 2 : norm <= 2.5 ? 2.5 : norm <= 5 ? 5 : 10;
  return nice * pow;
}

function strokeDashArray(style?: TimeseriesStrokeStyle): string {
  if (style === 'dotted') return '2 3.5';
  if (style === 'dashed') return '6 4';
  return '';
}

function tsPatchAttr(el: Element, attr: string, next: string): void {
  if (el.getAttribute(attr) !== next) el.setAttribute(attr, next);
}

function tsPatchText(el: Element | null, next: string): void {
  if (el && el.textContent !== next) el.textContent = next;
}

function tsReconcileKeyed<T, E extends Element>(
  parent: Element,
  items: readonly T[],
  keyOf: (item: T) => string,
  attrName: string,
  createEl: (key: string) => E,
  updateEl: (el: E, item: T, idx: number) => void,
): void {
  const existing = new Map<string, E>();
  const stale: Element[] = [];
  for (const child of Array.from(parent.children)) {
    const k = child.getAttribute(attrName);
    if (k !== null) existing.set(k, child as E);
    else stale.push(child);
  }
  const wanted = new Set<string>(items.map(keyOf));
  for (const el of stale) el.remove();
  for (const [k, el] of existing) if (!wanted.has(k)) el.remove();
  let cursor: Element | null = parent.firstElementChild;
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const key = keyOf(item);
    let el = existing.get(key);
    if (!el) {
      el = createEl(key);
      el.setAttribute(attrName, key);
    }
    updateEl(el, item, i);
    if (el !== cursor) parent.insertBefore(el, cursor);
    cursor = el.nextElementSibling;
  }
}

function seriesLength(s: TimeseriesSeries): number {
  return Math.max(s.values?.length || 0, s.points?.length || 0);
}

function seriesHasData(s: TimeseriesSeries): boolean {
  if (s.points) {
    for (const pt of s.points) {
      if (pt.value != null && Number.isFinite(pt.value)) return true;
    }
  }
  if (s.values) {
    for (const v of s.values) {
      if (v != null && Number.isFinite(v)) return true;
    }
  }
  return false;
}

function resolveXDomain(
  cfg: TimeseriesChartConfig,
  seriesList: readonly TimeseriesSeries[],
): {minTs: number; maxTs: number} | undefined {
  if (
    cfg.xDomain &&
    Number.isFinite(cfg.xDomain.minTs) &&
    Number.isFinite(cfg.xDomain.maxTs)
  ) {
    return cfg.xDomain;
  }
  let minTs = Infinity;
  let maxTs = -Infinity;
  for (const s of seriesList) {
    if (!s.points) continue;
    for (const pt of s.points) {
      if (!Number.isFinite(pt.tsMs)) continue;
      if (pt.tsMs < minTs) minTs = pt.tsMs;
      if (pt.tsMs > maxTs) maxTs = pt.tsMs;
    }
  }
  if (Number.isFinite(minTs) && Number.isFinite(maxTs) && maxTs >= minTs) {
    return {minTs, maxTs};
  }
  return undefined;
}

function resolveScaleBounds(
  cfg: TimeseriesChartConfig,
  visible: readonly TimeseriesSeries[],
): {
  yScale: TimeseriesYScale;
  yMin: number;
  yMax: number;
  dataMax: number;
  ticks: number[];
} {
  const isPct = cfg.yMode === 'percent';
  const requestedScale: TimeseriesYScale = cfg.yScale === 'log' ? 'log' : 'linear';

  let dataMax = 0;
  let minPos = Infinity;
  const recordVal = (v: number | null | undefined): void => {
    if (v == null || !Number.isFinite(v)) return;
    if (v > dataMax) dataMax = v;
    if (v > 0 && v < minPos) minPos = v;
  };

  for (const s of visible) {
    if (s.points) for (const pt of s.points) recordVal(pt.value);
    if (s.values) for (const v of s.values) recordVal(v);
  }
  let rawMax = dataMax;
  for (const t of cfg.thresholds || []) {
    if (Number.isFinite(t.value) && t.value >= 0) {
      if (t.value > rawMax) rawMax = t.value;
      if (t.value > 0 && t.value < minPos) minPos = t.value;
    }
  }

  if (requestedScale === 'log' && Number.isFinite(minPos) && rawMax > 0) {
    const rawMinOpt = cfg.yMin != null && cfg.yMin > 0 ? cfg.yMin : null;
    const rawMaxOpt = cfg.yMax != null && cfg.yMax > 0 ? cfg.yMax : null;
    let expMin = Math.floor(Math.log10(rawMinOpt ?? minPos));
    const expMax = Math.max(
      expMin + 1,
      Math.ceil(
        Math.log10(
          rawMaxOpt ?? Math.max(rawMax, Math.pow(10, expMin + 1)),
        ),
      ),
    );
    if (rawMinOpt == null && expMax - expMin > 5) {
      // Keep positive domain readable without over-stretching tiny sub-unit noise.
      expMin = Math.max(expMin, expMax - 5);
    }
    const yMin = rawMinOpt ?? Math.pow(10, expMin);
    const yMax = rawMaxOpt != null && rawMaxOpt > yMin ? rawMaxOpt : Math.pow(10, expMax);
    const loExp = Math.ceil(Math.log10(yMin) - 1e-12);
    const hiExp = Math.floor(Math.log10(yMax) + 1e-12);
    const totalDecades = Math.max(1, hiExp - loExp);
    const step = totalDecades > 4 ? 2 : 1;
    const ticks: number[] = [];
    for (let e = loExp; e <= hiExp; e += step) {
      const tv = Math.pow(10, e);
      if (tv >= yMin * (1 - 1e-9) && tv <= yMax * (1 + 1e-9)) {
        ticks.push(tv);
      }
    }
    if (ticks.length < 2) {
      ticks.length = 0;
      ticks.push(yMin, Math.sqrt(yMin * yMax), yMax);
    }
    return {yScale: 'log', yMin, yMax, dataMax, ticks};
  }

  const yMin = cfg.yMin != null && Number.isFinite(cfg.yMin) ? cfg.yMin : 0;
  const yMax =
    cfg.yMax != null && Number.isFinite(cfg.yMax) && cfg.yMax > yMin
      ? cfg.yMax
      : isPct
        ? 100
        : rawMax <= 0
          ? 4
          : niceAxisMax(rawMax);
  const fracs = isPct ? [0, 0.25, 0.5, 0.75, 1] : [0, 0.5, 1];
  const ticks = fracs.map((f) => yMin + (yMax - yMin) * f);
  return {yScale: 'linear', yMin, yMax, dataMax, ticks};
}

function buildGeom(
  cfg: TimeseriesChartConfig,
  measuredW: number,
  visible: readonly TimeseriesSeries[],
): {geom: Geom; ticks: number[]; dataMax: number} {
  const W = measuredW >= 120 ? measuredW : 640;
  const H = Math.max(80, Math.round(cfg.height ?? 186));
  const padL = 48;
  const padR = 14;
  const padT = 18;
  const padB = 24;
  const pw = Math.max(40, W - padL - padR);
  const ph = Math.max(30, H - padT - padB);
  const isPct = cfg.yMode === 'percent';
  const yFmt =
    cfg.yFmt ||
    ((v: number) => (isPct ? `${Math.round(v)}%` : String(Math.round(v))));

  const nPts = Math.max(
    1,
    ...cfg.series.map(seriesLength),
    cfg.xLabels?.length || 0,
  );
  const xDomain = resolveXDomain(cfg, cfg.series);
  const scale = resolveScaleBounds(cfg, visible);

  const xFor = (i: number): number =>
    nPts <= 1 ? padL + pw / 2 : padL + (i / (nPts - 1)) * pw;
  const xForTs = (tsMs: number): number =>
    xDomain && xDomain.maxTs > xDomain.minTs
      ? padL + ((tsMs - xDomain.minTs) / (xDomain.maxTs - xDomain.minTs)) * pw
      : padL + pw / 2;

  const yFor = (v: number): number => {
    if (scale.yScale === 'log') {
      const clamped = Math.max(scale.yMin, Math.min(scale.yMax, v));
      const logMin = Math.log10(scale.yMin);
      const logMax = Math.log10(scale.yMax);
      const frac = logMax > logMin ? (Math.log10(clamped) - logMin) / (logMax - logMin) : 0;
      return padT + ph - frac * ph;
    }
    const span = scale.yMax - scale.yMin || 1;
    const clamped = Math.max(scale.yMin, Math.min(scale.yMax, v));
    return padT + ph - ((clamped - scale.yMin) / span) * ph;
  };

  return {
    geom: {
      W,
      H,
      padL,
      padR,
      padT,
      padB,
      pw,
      ph,
      nPts,
      yMin: scale.yMin,
      yMax: scale.yMax,
      yScale: scale.yScale,
      isPct,
      yFmt,
      xDomain,
      xFor,
      yFor,
      xForTs,
      splitDropThreshold: cfg.splitDropThreshold,
    },
    ticks: scale.ticks,
    dataMax: scale.dataMax,
  };
}

function bandColors(band: TimeseriesBand): {fill: string; cap: string} {
  if (band.color) {
    return {
      fill: band.color,
      cap: band.capColor || 'var(--bad)',
    };
  }
  switch (band.tone) {
    case 'warn':
      return {
        fill: 'var(--chart-breach-warn, color-mix(in oklch, var(--warn) 16%, transparent))',
        cap: band.capColor || 'var(--warn)',
      };
    case 'accent':
      return {
        fill: 'color-mix(in oklch, var(--accent) 12%, transparent)',
        cap: band.capColor || 'var(--accent)',
      };
    case 'ok':
      return {
        fill: 'color-mix(in oklch, var(--ok) 12%, transparent)',
        cap: band.capColor || 'var(--ok)',
      };
    case 'bad':
    default:
      return {
        fill: 'var(--chart-overload-band, color-mix(in oklch, var(--bad) 14%, transparent))',
        cap: band.capColor || 'var(--bad)',
      };
  }
}

function breachFillColor(fill: TimeseriesBreachFill): string {
  if (fill.fillColor) return fill.fillColor;
  return fill.tone === 'bad'
    ? 'var(--chart-breach-bad, color-mix(in oklch, var(--bad) 26%, transparent))'
    : 'var(--chart-breach-warn, color-mix(in oklch, var(--warn) 24%, transparent))';
}

function extractSeriesPoints(
  s: TimeseriesSeries,
  g: Geom,
): Array<{x: number; tsMs: number; value: number | null; idx: number}> {
  if (s.points && s.points.length) {
    return s.points.map((pt, idx) => ({
      x: g.xDomain ? g.xForTs(pt.tsMs) : g.xFor(idx),
      tsMs: pt.tsMs,
      value: pt.value,
      idx,
    }));
  }
  const vals = s.values || [];
  return vals.map((v, idx) => ({
    x: g.xFor(idx),
    tsMs:
      g.xDomain && g.nPts > 1
        ? g.xDomain.minTs + (idx / (g.nPts - 1)) * (g.xDomain.maxTs - g.xDomain.minTs)
        : 0,
    value: v,
    idx,
  }));
}

let tsSvgTmpl: SVGSVGElement | null = null;
/**
 * Returns a cloned SVG scaffold for time-series chart rendering.
 * @return {!SVGSVGElement}
 */
function cloneTsSvgTemplate(): SVGSVGElement {
  if (!tsSvgTmpl) {
    const svg = document.createElementNS(TS_SVG_NS, 'svg') as SVGSVGElement;
    svg.setAttribute('class', 'imp-ts-svg');
    svg.setAttribute('role', 'img');
    svg.innerHTML =
      '<g data-layer="bands"></g>' +
      '<g data-layer="grid"></g>' +
      '<g data-layer="breaches"></g>' +
      '<g data-layer="thresholds"></g>' +
      '<g data-layer="markers"></g>' +
      '<g data-layer="series"></g>' +
      '<g data-layer="breach-fg"></g>' +
      '<g data-layer="xlabels"></g>' +
      '<text data-role="yunit" y="12" text-anchor="start" fill="var(--muted)" font-size="11"></text>' +
      '<line data-role="empty-zero" style="display:none"></line>' +
      '<text data-role="empty-label" text-anchor="middle" fill="var(--muted)" font-size="11" style="display:none"></text>' +
      '<g data-role="hover" style="display:none">' +
      '<line stroke="var(--fg)" stroke-opacity="0.45" stroke-width="1" stroke-dasharray="2 2"></line>' +
      '</g>';
    tsSvgTmpl = svg;
  }
  return tsSvgTmpl.cloneNode(true) as SVGSVGElement;
}

let tsSeriesGrpTmpl: SVGGElement | null = null;
/**
 * Returns a cloned SVG group scaffold for a single time-series curve.
 * @return {!SVGGElement}
 */
function cloneSeriesGroupTemplate(): SVGGElement {
  if (!tsSeriesGrpTmpl) {
    const grp = document.createElementNS(TS_SVG_NS, 'g') as SVGGElement;
    grp.innerHTML =
      '<path data-role="area" stroke="none"></path>' +
      '<path data-role="line" fill="none" stroke-linejoin="round" stroke-linecap="round"></path>' +
      '<g data-role="dots"></g>';
    tsSeriesGrpTmpl = grp;
  }
  return tsSeriesGrpTmpl.cloneNode(true) as SVGGElement;
}

let tsGridGrpTmpl: SVGGElement | null = null;
/**
 * Returns a cloned SVG group scaffold for a chart horizontal gridline and label.
 * @return {!SVGGElement}
 */
function cloneGridGroupTemplate(): SVGGElement {
  if (!tsGridGrpTmpl) {
    const grp = document.createElementNS(TS_SVG_NS, 'g') as SVGGElement;
    grp.innerHTML =
      '<line stroke="var(--imp-hairline, var(--bd))" stroke-dasharray="2 3" stroke-width="1"></line>' +
      '<text data-ytick="1" text-anchor="end" fill="var(--muted)" font-size="11"></text>';
    tsGridGrpTmpl = grp;
  }
  return tsGridGrpTmpl.cloneNode(true) as SVGGElement;
}

/**
 * Pure SVG single-Y-axis native-unit time-series custom element (`<imp-timeseries-chart>`).
 * Supports solid/dotted/dashed curves, vertical bands (`minWidthPx >= 3`), horizontal
 * thresholds, vertical reset markers, 2-of-3 & 3-of-3 breach fills, `linear | log` scale,
 * `null` gap breaks, `syncGroup` linked crosshairs, and keyboard/pointer PT tooltips.
 */
export class ImpTimeseriesChart extends HTMLElement {
  private _built = false;
  private _cfg: TimeseriesChartConfig = {series: []};
  private _svg: SVGSVGElement | null = null;
  private _tooltip: HTMLElement | null = null;
  private _observer: ResizeObserver | null = null;
  private _rafId = 0;
  private _lastW = 0;
  private _activeSyncGroup = '';
  private _geom: Geom | null = null;
  private _visible: readonly TimeseriesSeries[] = [];
  private _sampleTs: number[] = [];
  private _focusIdx = -1;

  connectedCallback(): void {
    ensureTimeseriesChartStyles();
    this._registerSyncGroup(this._cfg.syncGroup || '');
    if (!this.hasAttribute('tabindex')) this.setAttribute('tabindex', '0');
    if (!this.hasAttribute('role')) this.setAttribute('role', 'region');
    if (!this._built) this.render();
    this._attachResizeObserver();
  }

  disconnectedCallback(): void {
    this._registerSyncGroup('');
    if (this._rafId) {
      cancelAnimationFrame(this._rafId);
      this._rafId = 0;
    }
    if (this._observer) {
      this._observer.disconnect();
      this._observer = null;
    }
  }

  set config(cfg: TimeseriesChartConfig) {
    this._cfg = cfg || {series: []};
    if (this.isConnected) {
      this._registerSyncGroup(this._cfg.syncGroup || '');
    }
    this.render();
  }

  get config(): TimeseriesChartConfig {
    return this._cfg;
  }

  private _registerSyncGroup(nextGroup: string): void {
    const clean = nextGroup.trim();
    if (this._activeSyncGroup === clean) {
      if (clean && !SYNC_GROUPS.get(clean)?.has(this)) {
        let set = SYNC_GROUPS.get(clean);
        if (!set) {
          set = new Set();
          SYNC_GROUPS.set(clean, set);
        }
        set.add(this);
      }
      return;
    }
    if (this._activeSyncGroup) {
      const prevSet = SYNC_GROUPS.get(this._activeSyncGroup);
      prevSet?.delete(this);
      if (prevSet && prevSet.size === 0) SYNC_GROUPS.delete(this._activeSyncGroup);
    }
    this._activeSyncGroup = clean;
    if (clean) {
      let set = SYNC_GROUPS.get(clean);
      if (!set) {
        set = new Set();
        SYNC_GROUPS.set(clean, set);
      }
      set.add(this);
    }
  }

  private _attachResizeObserver(): void {
    if (this._observer || typeof ResizeObserver === 'undefined') return;
    this._observer = new ResizeObserver((entries) => {
      const ent = entries[entries.length - 1];
      const obsW = ent ? Math.round(ent.contentRect.width) : 0;
      if (obsW >= 120 && this._built && Math.abs(obsW - this._lastW) < 4) return;
      if (this._rafId) cancelAnimationFrame(this._rafId);
      this._rafId = requestAnimationFrame(() => {
        this._rafId = 0;
        if (!this.isConnected) {
          this._observer?.disconnect();
          this._observer = null;
          return;
        }
        const nextW = obsW > 0
          ? obsW
          : Math.round(this.clientWidth || this.getBoundingClientRect().width || 0);
        if (nextW < 120 || (this._built && Math.abs(nextW - this._lastW) < 4)) return;
        this._renderWithMeasuredWidth(nextW);
      });
    });
    this._observer.observe(this);
  }

  private _ensureDom(): void {
    if (this._svg && this._tooltip && this._svg.isConnected && this._tooltip.isConnected) {
      return;
    }
    this.replaceChildren();
    const svg = cloneTsSvgTemplate();

    const tooltip = document.createElement('div');
    tooltip.className = 'imp-ts-tooltip';
    tooltip.setAttribute('role', 'status');
    tooltip.setAttribute('aria-live', 'polite');
    tooltip.hidden = true;

    this._svg = svg;
    this._tooltip = tooltip;
    this.append(svg, tooltip);
    this._bindInteractions(svg);
  }

  render(): void {
    const measuredW = Math.round(
      this.clientWidth || this.getBoundingClientRect().width || 0,
    );
    this._renderWithMeasuredWidth(measuredW);
  }

  _renderWithMeasuredWidth(measuredW: number): void {
    this._built = true;
    ensureTimeseriesChartStyles();
    const cfg = this._cfg;
    const nextCls = ['imp-ts-chart', cfg.className || ''].filter(Boolean).join(' ');
    if (this.className !== nextCls) this.className = nextCls;
    this._ensureDom();
    const svg = this._svg!;
    const visible = (cfg.series || []).filter((s) => !s.hidden && seriesHasData(s));
    const {geom, ticks, dataMax} = buildGeom(cfg, measuredW, visible);
    this._lastW = geom.W;
    this._geom = geom;
    this._visible = visible;
    if (geom.xDomain && geom.xDomain.maxTs > geom.xDomain.minTs) {
      const tsSet = new Set<number>();
      for (const s of visible) {
        if (!s.points) continue;
        for (const pt of s.points) {
          if (
            Number.isFinite(pt.tsMs) &&
            pt.value != null &&
            Number.isFinite(pt.value) &&
            pt.tsMs >= geom.xDomain.minTs &&
            pt.tsMs <= geom.xDomain.maxTs
          ) {
            tsSet.add(pt.tsMs);
          }
        }
      }
      this._sampleTs = Array.from(tsSet).sort((a, b) => a - b);
    } else {
      this._sampleTs = [];
    }

    const aria =
      cfg.ariaLabel ||
      (cfg.yUnit
        ? `Time-series chart (${cfg.yUnit}, ${geom.yScale} scale)`
        : `Time-series chart (${geom.yScale} scale)`);
    this.setAttribute('aria-label', aria);
    svg.setAttribute('aria-label', aria);
    svg.removeAttribute('preserveAspectRatio');
    tsPatchAttr(svg, 'viewBox', `0 0 ${geom.W} ${geom.H}`);

    const unitLbl = svg.querySelector<SVGElement>('[data-role="yunit"]');
    const unitTxt =
      geom.isPct && (!cfg.yUnit || cfg.yUnit === '%')
        ? ''
        : (cfg.yUnit ?? '');
    if (unitLbl) {
      tsPatchAttr(unitLbl, 'x', String(geom.padL));
      tsPatchAttr(unitLbl, 'text-anchor', 'start');
      tsPatchText(unitLbl, unitTxt);
      unitLbl.style.display = unitTxt ? '' : 'none';
    }

    this._patchBands(svg, geom, cfg.bands || []);
    this._patchAxes(svg, geom, ticks, cfg.xLabels || []);
    this._patchThresholds(svg, geom, cfg.thresholds || []);
    this._patchMarkers(svg, geom, cfg.markers || []);
    this._patchBreaches(svg, geom, cfg.series || [], cfg.breachFills || []);
    this._patchSeries(svg, geom, visible);

    const zeroLine = svg.querySelector<SVGElement>('[data-role="empty-zero"]');
    const emptyLbl = svg.querySelector<SVGElement>('[data-role="empty-label"]');
    const isZero =
      visible.length === 0 || (dataMax <= 0 && !geom.isPct && !(cfg.thresholds || []).length);
    if (zeroLine && emptyLbl) {
      if (isZero && !geom.isPct) {
        const baseY = geom.yFor(geom.yMin).toFixed(1);
        tsPatchAttr(zeroLine, 'x1', String(geom.padL));
        tsPatchAttr(zeroLine, 'x2', String(geom.W - geom.padR));
        tsPatchAttr(zeroLine, 'y1', baseY);
        tsPatchAttr(zeroLine, 'y2', baseY);
        tsPatchAttr(zeroLine, 'stroke', 'var(--accent)');
        tsPatchAttr(zeroLine, 'stroke-width', '2');
        tsPatchAttr(zeroLine, 'stroke-opacity', '0.55');
        zeroLine.style.display = '';
        tsPatchAttr(emptyLbl, 'x', String(geom.padL + geom.pw / 2));
        tsPatchAttr(emptyLbl, 'y', String(geom.padT + geom.ph / 2 - 4));
        tsPatchText(
          emptyLbl,
          visible.length === 0
            ? (cfg.series || []).some((s) => s.hidden)
              ? 'All series hidden'
              : cfg.emptyText || '0 activity in this window'
            : cfg.emptyText || '0 activity in this window',
        );
        emptyLbl.style.display = '';
      } else {
        zeroLine.style.display = 'none';
        emptyLbl.style.display = 'none';
      }
    }
  }

  private _patchBands(
    svg: SVGSVGElement,
    g: Geom,
    bands: readonly TimeseriesBand[],
  ): void {
    const layer = svg.querySelector('[data-layer="bands"]');
    if (!layer) return;
    const dom = g.xDomain;
    const valid =
      dom && dom.maxTs > dom.minTs
        ? bands.filter((b) => {
            if (!Number.isFinite(b.startTsMs) || !Number.isFinite(b.endTsMs)) {
              return false;
            }
            const lo = Math.min(b.startTsMs, b.endTsMs);
            const hi = Math.max(b.startTsMs, b.endTsMs);
            return hi >= dom.minTs && lo <= dom.maxTs;
          })
        : [];
    tsReconcileKeyed(
      layer,
      valid.map((b, idx) => ({key: b.key || `${idx}:${b.startTsMs}`, b})),
      (it) => it.key,
      'data-bkey',
      () => {
        const grp = document.createElementNS(TS_SVG_NS, 'g');
        grp.innerHTML =
          '<rect data-role="band-rect"></rect>' +
          '<line data-role="band-cap" stroke-width="2"></line>';
        return grp;
      },
      (grp, it) => {
        const minW = Math.min(g.pw, Math.max(3, it.b.minWidthPx ?? 3));
        const rawX1 = g.xForTs(Math.min(it.b.startTsMs, it.b.endTsMs));
        const rawX2 = g.xForTs(Math.max(it.b.startTsMs, it.b.endTsMs));
        let x1 = Math.max(g.padL, Math.min(g.padL + g.pw, rawX1));
        let x2 = Math.max(g.padL, Math.min(g.padL + g.pw, rawX2));
        if (x2 - x1 < minW) {
          const mid = (x1 + x2) / 2;
          x1 = Math.max(g.padL, Math.min(g.padL + g.pw - minW, mid - minW / 2));
          x2 = Math.min(g.padL + g.pw, x1 + minW);
        }
        const width = Math.min(g.padL + g.pw - x1, Math.max(minW, x2 - x1));
        const colors = bandColors(it.b);
        const rect = grp.children[0];
        const cap = grp.children[1];
        tsPatchAttr(rect, 'x', x1.toFixed(1));
        tsPatchAttr(rect, 'y', String(g.padT));
        tsPatchAttr(rect, 'width', width.toFixed(1));
        tsPatchAttr(rect, 'height', String(g.ph));
        tsPatchAttr(rect, 'fill', colors.fill);
        tsPatchAttr(cap, 'x1', x1.toFixed(1));
        tsPatchAttr(cap, 'x2', (x1 + width).toFixed(1));
        tsPatchAttr(cap, 'y1', String(g.padT + 1));
        tsPatchAttr(cap, 'y2', String(g.padT + 1));
        tsPatchAttr(cap, 'stroke', colors.cap);
      },
    );
  }

  private _patchAxes(
    svg: SVGSVGElement,
    g: Geom,
    ticks: readonly number[],
    rawXLabels: readonly string[],
  ): void {
    const gridLayer = svg.querySelector('[data-layer="grid"]');
    if (gridLayer) {
      tsReconcileKeyed(
        gridLayer,
        ticks.map((val, idx) => ({key: `${idx}:${val}`, val})),
        (t) => t.key,
        'data-ytick-g',
        () => cloneGridGroupTemplate(),
        (grp, t) => {
          const y = g.yFor(t.val);
          const line = grp.firstElementChild!;
          const lbl = grp.lastElementChild!;
          tsPatchAttr(line, 'x1', String(g.padL));
          tsPatchAttr(line, 'x2', String(g.W - g.padR));
          tsPatchAttr(line, 'y1', y.toFixed(1));
          tsPatchAttr(line, 'y2', y.toFixed(1));
          tsPatchAttr(lbl, 'x', String(g.padL - 5));
          tsPatchAttr(lbl, 'y', (y + 3.5).toFixed(1));
          tsPatchText(lbl, g.yFmt(t.val));
        },
      );
    }

    const fmtTime = this._cfg.formatTime || formatPtTime;
    const xLabels =
      rawXLabels.length > 0
        ? rawXLabels
        : g.xDomain
          ? [
              fmtTime(g.xDomain.minTs),
              fmtTime(Math.round((g.xDomain.minTs + g.xDomain.maxTs) / 2)),
              fmtTime(g.xDomain.maxTs),
            ]
          : [];
    const useDomainLabels = Boolean(g.xDomain && xLabels.length === 3);
    const labelIdxs = useDomainLabels
      ? [0, 1, 2]
      : [0, Math.floor((g.nPts - 1) / 2), g.nPts - 1].filter(
          (v, i, a) => v >= 0 && v < xLabels.length && a.indexOf(v) === i,
        );

    const xLayer = svg.querySelector('[data-layer="xlabels"]');
    if (xLayer) {
      tsReconcileKeyed(
        xLayer,
        labelIdxs.map((idx) => ({key: String(idx), idx})),
        (it) => it.key,
        'data-xidx',
        () => {
          const t = document.createElementNS(TS_SVG_NS, 'text');
          t.setAttribute('fill', 'var(--muted)');
          t.setAttribute('font-size', '11');
          return t;
        },
        (el, it, pos) => {
          const anchor =
            pos === 0 ? 'start' : pos === labelIdxs.length - 1 ? 'end' : 'middle';
          const xPos = useDomainLabels
            ? pos === 0
              ? g.padL
              : pos === labelIdxs.length - 1
                ? g.padL + g.pw
                : g.padL + g.pw / 2
            : g.xFor(it.idx);
          tsPatchAttr(el, 'y', String(g.H - 6));
          tsPatchAttr(el, 'x', xPos.toFixed(1));
          tsPatchAttr(el, 'text-anchor', anchor);
          tsPatchText(el, xLabels[it.idx] || '');
        },
      );
    }
  }

  private _patchThresholds(
    svg: SVGSVGElement,
    g: Geom,
    lines: readonly TimeseriesThreshold[],
  ): void {
    const layer = svg.querySelector('[data-layer="thresholds"]');
    if (!layer) return;
    const valid = lines
      .filter(
        (t) =>
          Number.isFinite(t.value) &&
          (g.yScale !== 'log' || t.value > 0) &&
          t.value >= g.yMin &&
          t.value <= g.yMax,
      )
      .map((t, idx) => ({key: t.key || `${idx}:${t.label || ''}`, t, y: g.yFor(t.value)}))
      .sort((a, b) => a.y - b.y);

    // Prevent label collisions when multiple horizontal thresholds sit close together.
    const labelYs: number[] = [];
    for (const item of valid) {
      let ly = Math.max(g.padT + 10, item.y - 4);
      for (const prevLy of labelYs) {
        if (Math.abs(ly - prevLy) < 12) {
          ly = Math.min(g.padT + g.ph - 2, item.y + 11);
        }
      }
      labelYs.push(ly);
    }

    tsReconcileKeyed(
      layer,
      valid.map((it, idx) => ({...it, labelY: labelYs[idx]})),
      (it) => it.key,
      'data-tkey',
      () => {
        const grp = document.createElementNS(TS_SVG_NS, 'g');
        grp.innerHTML =
          '<line stroke-opacity="0.88"></line>' +
          '<text text-anchor="end" font-size="10.5" font-weight="600"></text>';
        return grp;
      },
      (grp, it) => {
        const color = it.t.color || 'var(--warn)';
        const dash = strokeDashArray(it.t.strokeStyle || 'dashed');
        const line = grp.firstElementChild!;
        const lbl = grp.lastElementChild!;
        tsPatchAttr(line, 'x1', String(g.padL));
        tsPatchAttr(line, 'x2', String(g.W - g.padR));
        tsPatchAttr(line, 'y1', it.y.toFixed(1));
        tsPatchAttr(line, 'y2', it.y.toFixed(1));
        tsPatchAttr(line, 'stroke', color);
        tsPatchAttr(line, 'stroke-width', String(it.t.strokeWidth ?? 1.25));
        if (dash) tsPatchAttr(line, 'stroke-dasharray', dash);
        else line.removeAttribute('stroke-dasharray');
        tsPatchAttr(lbl, 'x', String(g.W - g.padR - 2));
        tsPatchAttr(lbl, 'y', it.labelY.toFixed(1));
        tsPatchAttr(lbl, 'fill', color);
        tsPatchText(lbl, it.t.label || '');
      },
    );
  }

  private _patchMarkers(
    svg: SVGSVGElement,
    g: Geom,
    markers: readonly TimeseriesMarker[],
  ): void {
    const layer = svg.querySelector('[data-layer="markers"]');
    if (!layer) return;
    const dom = g.xDomain;
    const valid =
      dom && dom.maxTs > dom.minTs
        ? markers.filter(
            (m) => Number.isFinite(m.tsMs) && m.tsMs >= dom.minTs && m.tsMs <= dom.maxTs,
          )
        : [];
    tsReconcileKeyed(
      layer,
      valid.map((m, idx) => ({key: m.key || `${idx}:${m.tsMs}`, m})),
      (it) => it.key,
      'data-mkey',
      () => {
        const grp = document.createElementNS(TS_SVG_NS, 'g');
        grp.innerHTML =
          '<line stroke-width="1.25" stroke-opacity="0.85"></line>' +
          '<text font-size="10.5" font-weight="600"></text>';
        return grp;
      },
      (grp, it) => {
        const x = Math.max(g.padL, Math.min(g.padL + g.pw, g.xForTs(it.m.tsMs)));
        const color = it.m.color || 'var(--chart-threshold, var(--muted))';
        const dash = strokeDashArray(it.m.strokeStyle || 'dashed');
        const line = grp.firstElementChild!;
        const lbl = grp.lastElementChild!;
        tsPatchAttr(line, 'x1', x.toFixed(1));
        tsPatchAttr(line, 'x2', x.toFixed(1));
        tsPatchAttr(line, 'y1', String(g.padT));
        tsPatchAttr(line, 'y2', String(g.padT + g.ph));
        tsPatchAttr(line, 'stroke', color);
        if (dash) tsPatchAttr(line, 'stroke-dasharray', dash);
        else line.removeAttribute('stroke-dasharray');
        const nearRight = x > g.padL + g.pw - 64;
        tsPatchAttr(lbl, 'x', (nearRight ? x - 4 : x + 4).toFixed(1));
        tsPatchAttr(lbl, 'y', String(g.padT + 11));
        tsPatchAttr(lbl, 'text-anchor', nearRight ? 'end' : 'start');
        tsPatchAttr(lbl, 'fill', color);
        tsPatchText(lbl, it.m.label || '');
      },
    );
  }

  private _patchBreaches(
    svg: SVGSVGElement,
    g: Geom,
    allSeries: readonly TimeseriesSeries[],
    breachFills: readonly TimeseriesBreachFill[],
  ): void {
    const bgLayer = svg.querySelector('[data-layer="breaches"]');
    const fgLayer = svg.querySelector('[data-layer="breach-fg"]');
    if (!bgLayer || !fgLayer) return;
    const byKey = new Map<string, TimeseriesSeries>();
    for (const s of allSeries) byKey.set(s.key, s);

    type BreachRunPt = {x: number; yVal: number; yCeil: number};
    const computed = breachFills.map((bf) => {
      const src = byKey.get(bf.seriesKey);
      if (!src || src.hidden) {
        return {bf, polyD: '', strokeD: '', dots: [] as BreachRunPt[]};
      }
      const pts = extractSeriesPoints(src, g);
      const ceilSeries = bf.ceilingSeriesKey ? byKey.get(bf.ceilingSeriesKey) : undefined;
      const ceilPts = ceilSeries ? extractSeriesPoints(ceilSeries, g) : null;
      const ceilSeriesMap = new Map<number, number>();
      if (ceilPts) {
        for (const cp of ceilPts) {
          if (cp.tsMs > 0 && cp.value != null && Number.isFinite(cp.value)) {
            ceilSeriesMap.set(cp.tsMs, cp.value);
          }
        }
      }
      const ceilPropMap = new Map<number, number>();
      if (bf.ceilingPoints) {
        for (const cp of bf.ceilingPoints) {
          if (cp.tsMs > 0 && cp.value != null && Number.isFinite(cp.value)) {
            ceilPropMap.set(cp.tsMs, cp.value);
          }
        }
      }
      const activeIdxSet = bf.activeIndices ? new Set(bf.activeIndices) : null;

      const ceilingAt = (idx: number, tsMs: number): number | null => {
        let dyn: number | null = null;
        if (ceilPts) {
          if (tsMs > 0 && ceilSeriesMap.has(tsMs)) {
            dyn = ceilSeriesMap.get(tsMs)!;
          } else if (
            ceilPts[idx] &&
            (tsMs <= 0 || ceilPts[idx].tsMs === tsMs) &&
            ceilPts[idx].value != null &&
            Number.isFinite(ceilPts[idx].value)
          ) {
            dyn = ceilPts[idx].value;
          }
        } else if (bf.ceilingPoints) {
          if (tsMs > 0 && ceilPropMap.has(tsMs)) {
            dyn = ceilPropMap.get(tsMs)!;
          } else {
            const match = bf.ceilingPoints[idx];
            if (
              match &&
              (tsMs <= 0 || match.tsMs === tsMs) &&
              match.value != null &&
              Number.isFinite(match.value)
            ) {
              dyn = match.value;
            }
          }
        } else if (bf.ceilingValues && bf.ceilingValues[idx] != null) {
          dyn = bf.ceilingValues[idx];
        }
        const floor =
          bf.ceilingValue != null && Number.isFinite(bf.ceilingValue)
            ? bf.ceilingValue
            : null;
        if (dyn != null && floor != null) return Math.max(dyn, floor);
        return dyn ?? floor;
      };

      const runs: BreachRunPt[][] = [];
      const activeDots: BreachRunPt[] = [];
      let cur: BreachRunPt[] = [];
      for (let i = 0; i < pts.length; i++) {
        const p = pts[i];
        const val = p.value;
        const ceil = ceilingAt(i, p.tsMs);
        if (val == null || !Number.isFinite(val) || ceil == null || !Number.isFinite(ceil)) {
          if (cur.length) {
            runs.push(cur);
            cur = [];
          }
          continue;
        }
        const rawActive = bf.activeMask
          ? Boolean(bf.activeMask[i])
          : activeIdxSet
            ? activeIdxSet.has(i)
            : bf.activePredicate
              ? bf.activePredicate({tsMs: p.tsMs, value: val, ceiling: ceil, index: i})
              : val > ceil;
        const active = rawActive && val > ceil;
        if (!active) {
          if (cur.length) {
            runs.push(cur);
            cur = [];
          }
          continue;
        }
        const bp = {x: p.x, yVal: g.yFor(val), yCeil: g.yFor(ceil)};
        cur.push(bp);
        activeDots.push(bp);
      }
      if (cur.length) runs.push(cur);

      const stepPx = Math.max(3, g.pw / Math.max(1, pts.length - 1));
      const polyD = runs
        .map((run) => {
          if (run.length === 1) {
            const p = run[0];
            const half = Math.max(1.5, stepPx * 0.45);
            const xL = Math.max(g.padL, p.x - half).toFixed(1);
            const xR = Math.min(g.padL + g.pw, p.x + half).toFixed(1);
            return `M ${xL} ${p.yVal.toFixed(1)} L ${xR} ${p.yVal.toFixed(1)} L ${xR} ${p.yCeil.toFixed(1)} L ${xL} ${p.yCeil.toFixed(1)} Z`;
          }
          const top = run.map((p) => `${p.x.toFixed(1)} ${p.yVal.toFixed(1)}`).join(' L ');
          const bot = [...run]
            .reverse()
            .map((p) => `${p.x.toFixed(1)} ${p.yCeil.toFixed(1)}`)
            .join(' L ');
          return `M ${top} L ${bot} Z`;
        })
        .join(' ');
      const strokeD = bf.strokeColor
        ? runs
            .filter((r) => r.length >= 2)
            .map((run) => `M ${run.map((p) => `${p.x.toFixed(1)} ${p.yVal.toFixed(1)}`).join(' L ')}`)
            .join(' ')
        : '';

      return {bf, polyD, strokeD, dots: activeDots};
    });

    tsReconcileKeyed(
      bgLayer,
      computed,
      (it) => it.bf.key,
      'data-bfkey',
      () => {
        const poly = document.createElementNS(TS_SVG_NS, 'path');
        poly.setAttribute('data-role', 'breach-poly');
        poly.setAttribute('stroke', 'none');
        return poly;
      },
      (poly, it) => {
        tsPatchAttr(poly, 'fill', breachFillColor(it.bf));
        tsPatchAttr(poly, 'd', it.polyD);
      },
    );

    tsReconcileKeyed(
      fgLayer,
      computed,
      (it) => it.bf.key,
      'data-bf-fg-key',
      () => {
        const grp = document.createElementNS(TS_SVG_NS, 'g');
        grp.innerHTML =
          '<path data-role="breach-stroke" fill="none" stroke-linecap="round" stroke-linejoin="round"></path>' +
          '<g data-role="breach-dots"></g>';
        return grp;
      },
      (grp, it) => {
        const strokeEl = grp.children[0];
        tsPatchAttr(strokeEl, 'stroke', it.bf.strokeColor || 'none');
        tsPatchAttr(strokeEl, 'stroke-width', String(it.bf.strokeWidth ?? 2.5));
        tsPatchAttr(strokeEl, 'd', it.strokeD);

        tsReconcileKeyed(
          grp.children[1],
          it.bf.showBreachDots ? it.dots.map((p, idx) => ({key: String(idx), p})) : [],
          (d) => d.key,
          'data-bdot-idx',
          () => document.createElementNS(TS_SVG_NS, 'circle'),
          (c, d) => {
            tsPatchAttr(c, 'cx', d.p.x.toFixed(1));
            tsPatchAttr(c, 'cy', d.p.yVal.toFixed(1));
            tsPatchAttr(c, 'r', '3.5');
            tsPatchAttr(c, 'fill', it.bf.strokeColor || 'var(--bad)');
          },
        );
      },
    );
  }

  private _patchSeries(
    svg: SVGSVGElement,
    g: Geom,
    visible: readonly TimeseriesSeries[],
  ): void {
    const layer = svg.querySelector('[data-layer="series"]');
    if (!layer) return;
    const yZero = g.yFor(g.yMin).toFixed(1);
    tsReconcileKeyed(
      layer,
      visible,
      (s) => s.key,
      'data-skey',
      () => cloneSeriesGroupTemplate(),
      (grp, s) => {
        const color = s.color || 'var(--accent)';
        const rawPts = extractSeriesPoints(s, g);
        const segs: ResolvedSample[][] = [];
        let cur: ResolvedSample[] = [];
        for (let i = 0; i < rawPts.length; i++) {
          const pt = rawPts[i];
          const v = pt.value;
          if (v == null || !Number.isFinite(v)) {
            if (cur.length) {
              segs.push(cur);
              cur = [];
            }
            continue;
          }
          if (
            g.splitDropThreshold != null &&
            cur.length > 0 &&
            cur[cur.length - 1].v - v >= g.splitDropThreshold
          ) {
            segs.push(cur);
            cur = [];
          }
          cur.push({
            x: pt.x,
            y: g.yFor(v),
            v,
            tsMs: pt.tsMs,
            idx: pt.idx,
          });
        }
        if (cur.length) segs.push(cur);

        const showArea = s.fillArea !== false && s.strokeStyle !== 'dotted' && s.strokeStyle !== 'dashed';
        let areaD = '';
        let lineD = '';
        for (let i = 0; i < segs.length; i++) {
          const sg = segs[i];
          if (sg.length < 2) continue;
          let segLine = '';
          for (let j = 0; j < sg.length; j++) {
            const p = sg[j];
            const xy = `${p.x.toFixed(1)} ${p.y.toFixed(1)}`;
            segLine += j === 0 ? `M ${xy}` : ` L ${xy}`;
          }
          lineD += lineD ? ` ${segLine}` : segLine;
          if (showArea) {
            let segArea = `M ${sg[0].x.toFixed(1)} ${yZero}`;
            for (let j = 0; j < sg.length; j++) {
              const p = sg[j];
              segArea += ` L ${p.x.toFixed(1)} ${p.y.toFixed(1)}`;
            }
            segArea += ` L ${sg[sg.length - 1].x.toFixed(1)} ${yZero} Z`;
            areaD += areaD ? ` ${segArea}` : segArea;
          }
        }

        const areaEl = grp.children[0];
        const lineEl = grp.children[1];
        tsPatchAttr(areaEl, 'fill', color);
        tsPatchAttr(areaEl, 'fill-opacity', String(s.fillOpacity ?? 0.08));
        tsPatchAttr(areaEl, 'd', areaD);

        tsPatchAttr(lineEl, 'stroke', color);
        tsPatchAttr(lineEl, 'stroke-width', String(s.strokeWidth ?? 2));
        const dash = strokeDashArray(s.strokeStyle);
        if (dash) tsPatchAttr(lineEl, 'stroke-dasharray', dash);
        else lineEl.removeAttribute('stroke-dasharray');
        tsPatchAttr(lineEl, 'd', lineD);

        const flat = segs.flat();
        const singletons = segs.filter((sg) => sg.length === 1).map((sg) => sg[0]);
        const lastPt = flat.length ? flat[flat.length - 1] : null;
        const lastSeg = segs.length ? segs[segs.length - 1] : null;
        const dotPts: ResolvedSample[] =
          flat.length <= 24 && s.strokeStyle !== 'dotted' && s.strokeStyle !== 'dashed'
            ? flat
            : lastPt && lastSeg && lastSeg.length === 1
              ? singletons
              : lastPt && s.strokeStyle !== 'dotted' && s.strokeStyle !== 'dashed'
                ? [...singletons, lastPt]
                : singletons;

        tsReconcileKeyed(
          grp.children[2],
          dotPts.map((p, idx) => ({key: String(idx), p})),
          (d) => d.key,
          'data-dot-idx',
          () => document.createElementNS(TS_SVG_NS, 'circle'),
          (c, d) => {
            tsPatchAttr(c, 'cx', d.p.x.toFixed(1));
            tsPatchAttr(c, 'cy', d.p.y.toFixed(1));
            tsPatchAttr(c, 'r', flat.length === 1 ? '3.5' : '2.2');
            tsPatchAttr(c, 'fill', color);
          },
        );
      },
    );
  }

  private _buildFocusAtX(xSvg: number): {
    cx: number;
    ctx: TimeseriesFocusContext;
  } | null {
    const g = this._geom;
    const visible = this._visible;
    if (!g || !visible.length || g.nPts <= 0) return null;
    const clampedX = Math.max(g.padL, Math.min(g.padL + g.pw, xSvg));
    const hasSampleTs =
      Boolean(g.xDomain && g.xDomain.maxTs > g.xDomain.minTs) && this._sampleTs.length > 0;

    let idx = 0;
    let cx = clampedX;
    let tsMs: number | null = null;
    if (hasSampleTs) {
      let bestDist = Infinity;
      let bestIdx = 0;
      for (let i = 0; i < this._sampleTs.length; i++) {
        const d = Math.abs(g.xForTs(this._sampleTs[i]) - clampedX);
        if (d < bestDist) {
          bestDist = d;
          bestIdx = i;
        }
      }
      idx = bestIdx;
      tsMs = this._sampleTs[bestIdx];
      cx = g.xForTs(tsMs);
    } else {
      idx = Math.max(
        0,
        Math.min(g.nPts - 1, Math.round(((clampedX - g.padL) / (g.pw || 1)) * (g.nPts - 1))),
      );
      cx = g.xDomain ? clampedX : g.xFor(idx);
      tsMs =
        g.xDomain && g.xDomain.maxTs > g.xDomain.minTs
          ? Math.round(
              g.xDomain.minTs + ((cx - g.padL) / (g.pw || 1)) * (g.xDomain.maxTs - g.xDomain.minTs),
            )
          : null;
    }

    const fmtTime = this._cfg.formatTime || formatPtTime;
    const xLabels = this._cfg.xLabels || [];
    const timeLabel = tsMs && tsMs > 0 ? fmtTime(tsMs) : xLabels[idx] || '';

    const entries: TimeseriesFocusEntry[] = [];
    for (const s of visible) {
      let val: number | null = null;
      if (s.points && s.points.length && g.xDomain) {
        if (hasSampleTs && tsMs != null) {
          for (const pt of s.points) {
            if (pt.tsMs === tsMs && pt.value != null && Number.isFinite(pt.value)) {
              val = pt.value;
              break;
            }
          }
          if (val == null) {
            let bestDist = Infinity;
            for (const pt of s.points) {
              if (pt.value == null || !Number.isFinite(pt.value)) continue;
              const dist = Math.abs(g.xForTs(pt.tsMs) - cx);
              if (dist < bestDist) {
                bestDist = dist;
                val = pt.value;
              }
            }
            if (bestDist > 2) val = null;
          }
        } else {
          let bestDist = Infinity;
          for (const pt of s.points) {
            if (pt.value == null || !Number.isFinite(pt.value)) continue;
            const dist = Math.abs(g.xForTs(pt.tsMs) - cx);
            if (dist < bestDist) {
              bestDist = dist;
              val = pt.value;
            }
          }
          if (bestDist > Math.max(24, g.pw * 0.15)) val = null;
        }
      } else if (s.values) {
        const raw = s.values[idx];
        val = raw != null && Number.isFinite(raw) ? raw : null;
      }
      entries.push({
        key: s.key,
        label: s.label,
        color: s.color || 'var(--accent)',
        value: val,
        formatted: val != null ? g.yFmt(val) : '—',
      });
    }
    return {cx, ctx: {index: idx, tsMs, timeLabel, entries}};
  }

  private _renderFocus(cx: number, ctx: TimeseriesFocusContext): void {
    const svg = this._svg;
    const tooltip = this._tooltip;
    const g = this._geom;
    if (!svg || !tooltip || !g) return;
    const hoverG = svg.querySelector<SVGGElement>('[data-role="hover"]');
    if (hoverG) {
      const hoverLine = hoverG.firstElementChild!;
      tsPatchAttr(hoverLine, 'x1', cx.toFixed(1));
      tsPatchAttr(hoverLine, 'x2', cx.toFixed(1));
      tsPatchAttr(hoverLine, 'y1', String(g.padT));
      tsPatchAttr(hoverLine, 'y2', String(g.padT + g.ph));
      hoverG.style.display = '';
    }

    const custom = this._cfg.formatTooltip?.(ctx);
    const title = custom?.title ?? (ctx.timeLabel || `Point #${ctx.index + 1}`);
    tooltip.replaceChildren();
    const titleEl = document.createElement('div');
    titleEl.className = 'imp-ts-tt-title';
    titleEl.textContent = title;
    tooltip.appendChild(titleEl);

    const shownEntries = ctx.entries.filter((e) => e.value != null).slice(0, 6);
    for (const e of shownEntries) {
      const row = document.createElement('div');
      row.className = 'imp-ts-tt-row';
      const lbl = document.createElement('span');
      lbl.className = 'imp-ts-tt-lbl';
      const dot = document.createElement('span');
      dot.className = 'imp-ts-tt-dot';
      dot.style.background = e.color;
      const txt = document.createElement('span');
      txt.textContent = e.label;
      lbl.append(dot, txt);
      const valEl = document.createElement('span');
      valEl.className = 'imp-ts-tt-val';
      valEl.textContent =
        this._cfg.yUnit && !e.formatted.endsWith(this._cfg.yUnit)
          ? `${e.formatted} ${this._cfg.yUnit}`
          : e.formatted;
      row.append(lbl, valEl);
      tooltip.appendChild(row);
    }
    if (custom?.lines && custom.lines.length) {
      const extra = document.createElement('div');
      extra.className = 'imp-ts-tt-extra';
      for (const line of custom.lines) {
        const d = document.createElement('div');
        d.textContent = line;
        extra.appendChild(d);
      }
      tooltip.appendChild(extra);
    }

    tooltip.hidden = false;
    const rect = svg.getBoundingClientRect();
    const pxX = rect.width > 0 ? (cx / g.W) * rect.width : cx;
    const tipW = tooltip.offsetWidth || 168;
    const maxW = rect.width > 0 ? rect.width : g.W;
    const left =
      pxX + tipW + 14 <= maxW
        ? Math.max(4, pxX + 10)
        : Math.max(4, pxX - tipW - 10);
    tooltip.style.left = `${Math.round(left)}px`;
    tooltip.style.top = `${Math.max(4, g.padT)}px`;
  }

  private _clearFocus(): void {
    const hoverG = this._svg?.querySelector<SVGGElement>('[data-role="hover"]');
    if (hoverG) hoverG.style.display = 'none';
    if (this._tooltip) this._tooltip.hidden = true;
    this._focusIdx = -1;
  }

  /** Receive a linked crosshair broadcast from a peer chart in the same `syncGroup`. */
  syncFocusFromPeer(tsMs: number | null, index: number): void {
    const g = this._geom;
    if (!g || !this._visible.length) return;
    if (tsMs == null && index < 0) {
      this._clearFocus();
      return;
    }
    const xSvg =
      tsMs != null && g.xDomain && g.xDomain.maxTs > g.xDomain.minTs
        ? g.xForTs(tsMs)
        : g.xFor(Math.max(0, Math.min(g.nPts - 1, index)));
    const focus = this._buildFocusAtX(xSvg);
    if (!focus) return;
    this._focusIdx = focus.ctx.index;
    this._renderFocus(focus.cx, focus.ctx);
  }

  private _broadcastFocus(tsMs: number | null, index: number): void {
    if (!this._activeSyncGroup) return;
    const peers = SYNC_GROUPS.get(this._activeSyncGroup);
    if (!peers) return;
    for (const peer of peers) {
      if (peer !== this) peer.syncFocusFromPeer(tsMs, index);
    }
  }

  private _bindInteractions(svg: SVGSVGElement): void {
    const focusAtClientX = (clientX: number): void => {
      const g = this._geom;
      if (!g || !this._visible.length) return;
      const rect = svg.getBoundingClientRect();
      if (!rect.width) return;
      const xSvg = ((clientX - rect.left) / rect.width) * g.W;
      const focus = this._buildFocusAtX(xSvg);
      if (!focus) return;
      this._focusIdx = focus.ctx.index;
      this._renderFocus(focus.cx, focus.ctx);
      this._cfg.onPointFocus?.(focus.ctx);
      this._broadcastFocus(focus.ctx.tsMs, focus.ctx.index);
    };

    const dismiss = (): void => {
      this._clearFocus();
      this._cfg.onPointFocus?.(null);
      this._broadcastFocus(null, -1);
    };

    svg.onmousemove = (ev: MouseEvent) => focusAtClientX(ev.clientX);
    svg.onpointerdown = (ev: PointerEvent) => {
      if (ev.pointerType !== 'mouse') focusAtClientX(ev.clientX);
    };
    svg.onmouseleave = dismiss;
    this.onblur = dismiss;

    this.onkeydown = (ev: KeyboardEvent) => {
      const g = this._geom;
      const totalSteps = this._sampleTs.length > 0 ? this._sampleTs.length : (g?.nPts ?? 0);
      if (!g || !this._visible.length || totalSteps <= 0) return;
      let nextIdx = this._focusIdx;
      if (ev.key === 'ArrowRight') {
        nextIdx = nextIdx < 0 ? 0 : Math.min(totalSteps - 1, nextIdx + 1);
      } else if (ev.key === 'ArrowLeft') {
        nextIdx = nextIdx < 0 ? totalSteps - 1 : Math.max(0, nextIdx - 1);
      } else if (ev.key === 'Home') {
        nextIdx = 0;
      } else if (ev.key === 'End') {
        nextIdx = totalSteps - 1;
      } else if (ev.key === 'Escape') {
        if (this._focusIdx >= 0) {
          ev.stopPropagation();
          dismiss();
        }
        return;
      } else {
        return;
      }
      ev.preventDefault();
      const targetX =
        this._sampleTs.length > 0 ? g.xForTs(this._sampleTs[nextIdx]) : g.xFor(nextIdx);
      const focus = this._buildFocusAtX(targetX);
      if (!focus) return;
      this._focusIdx = focus.ctx.index;
      this._renderFocus(focus.cx, focus.ctx);
      this._cfg.onPointFocus?.(focus.ctx);
      this._broadcastFocus(focus.ctx.tsMs, focus.ctx.index);
    };
  }
}

/**
 * Create a pure single-Y-axis native-unit `<imp-timeseries-chart>` element.
 * @param {!Object} cfg Chart configuration options.
 * @return {!ImpTimeseriesChart} Timeseries chart custom element.
 */
export function createTimeseriesChart(
  cfg: TimeseriesChartConfig,
): ImpTimeseriesChart {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-timeseries-chart')) {
    customElements.define('imp-timeseries-chart', ImpTimeseriesChart);
  }
  const el = document.createElement('imp-timeseries-chart') as ImpTimeseriesChart;
  el.config = cfg;
  return el;
}
