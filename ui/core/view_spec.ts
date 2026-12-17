/**
 * Declarative zero-JS `ViewSpec` (Tier 2 / `PaneMode::Spec`) 10-atom renderer.
 *
 * Strictly composes the 10 closed atoms (`list`, `table`, `board`, `kv`,
 * `sparkline`, `filter_bar`, `metric_chip`, `text`, `button`, `confirm_gate`)
 * from `@imp/components`, `@imp/motion`, `@imp/store`, and `@imp/doors` with
 * zero `eval`, zero `innerHTML`, and live Store SSE updates.
 */

import {
  createBadge,
  createBanner,
  createBoard,
  createButton,
  createCard,
  createDetailKV,
  createFeed,
  createFilterBar,
  createItemRow,
  createList,
  createSkeleton,
  createSparkline,
  createStateCard,
  createTable,
  createTimeseriesChart,
  registerPureComponents,
  showToast,
  type BoardLane,
  type FeedConfig,
  type FeedItemConfig,
  type FilterChipOption,
  type ImpFeed,
  type TableColumn,
  type TimeseriesSeries,
} from '../sdk/components';
import {
  OneWay,
  TwoWay,
  can,
  clampTaintedManifest,
  propose,
  type CapabilityManifest,
} from '../sdk/doors';
import {
  animateConstructionFlip,
  animateConstructionStage,
  reconcileConstructionTree,
} from '../sdk/motion';
import {
  callTool,
  commit,
  onSelect,
  read,
  select,
  subscribe,
  type CommitOp,
  type SelectionPayload,
  type StoreReadRequest,
} from '../sdk/store';

/** Door reversibility classification for a ViewSpec action. */
export type ViewDoorClass = 'two_way' | 'two-way' | 'one_way' | 'one-way';
/** Top-level layout mode for a ViewSpec surface. */
export type ViewLayout = 'stack' | 'grid' | 'split';
/** Responsive region slot within a ViewSpec layout. */
export type ViewRegion = 'nav' | 'main' | 'detail';
/** Supported pure client-side predicate operators. */
export type FilterOp = 'eq' | 'neq' | 'in' | 'contains';
/** Sort order direction for a ViewSpec source. */
export type SortDir = 'asc' | 'desc';
/** Supported value display formatters. */
export type ValueFormat = 'compact' | 'duration' | 'time_pt' | 'pct';
/** Supported KPI aggregation functions. */
export type MetricAgg = 'count' | 'sum' | 'avg' | 'min' | 'max' | 'pct';
/** Display variants for the `text` atom. */
export type TextVariant = 'heading' | 'body' | 'muted' | 'banner';

/** Pure client-side row filter predicate. */
export interface FilterClause {
  path: string;
  op: FilterOp;
  value: unknown;
}

/** Client-side sort specification for a ViewSpec source. */
export interface SortSpec {
  path: string;
  dir: SortDir;
}

/** Read-only RPC or same-origin `/api/...` source specification. */
export interface RpcSourceSpec {
  endpoint?: string;
  query?: Record<string, string>;
  plugin?: string;
  kind?: string;
  action?: string;
  payload?: Record<string, unknown>;
  rows_path?: string;
  poll_ms?: number;
}

/** Declarative Store or RPC read + pure filter/sort pipeline. */
export interface StoreReadFilter {
  read?: StoreReadRequest;
  rpc?: RpcSourceSpec;
  store_id?: string | null;
  where?: FilterClause[];
  sort?: SortSpec | null;
}

/** Supported chart visualization modes for the `chart` atom. */
export type ChartType = 'line' | 'area' | 'bar';
/** Supported Y-axis scale modes for the `chart` atom. */
export type ChartYScale = 'linear' | 'log';

/** Explicit series binding for a multi-series `chart` atom. */
export interface ChartSeriesSpec {
  key: string;
  label: string;
  value_path: string;
  tone?: string;
}

/** Parameter definition bound to filter bars or templates. */
export interface ParamDef {
  type: 'string' | 'number' | 'boolean' | 'string_list';
  default?: unknown;
}

/** Confirmation metadata required for one-way actions. */
export interface ConfirmSpec {
  title: string;
  summary: string;
  blast_radius: string;
  confirm_label: string;
  cancel_label?: string;
  tone?: 'warn' | 'bad';
}

/** Declarative mutating action definition tagged with DoorClass. */
export interface ViewActionSpec {
  label: string;
  door: ViewDoorClass;
  capability: string;
  target: string;
  args?: Record<string, unknown>;
  undo?: Record<string, unknown> | null;
  confirm?: ConfirmSpec | null;
}

/** Column descriptor for the `table` atom. */
export interface TableColSpec {
  key: string;
  label: string;
  path: string;
  format?: ValueFormat;
  numeric?: boolean;
  empty_label?: string;
}

/** Lane descriptor for the `board` atom. */
export interface BoardLaneSpec {
  id: string;
  label: string;
  tone?: 'neutral' | 'working' | 'idle' | 'stale' | 'offline';
}

/** Field descriptor for the `kv` detail atom. */
export interface KvFieldSpec {
  label: string;
  path: string;
  format?: ValueFormat;
  empty_label?: string;
}

/** Static option entry for filter bar chips and sort pickers. */
export interface LabeledOption {
  id: string;
  label: string;
}

/** Filter chip group descriptor for the `filter_bar` atom. */
export interface FilterBarItem {
  param: string;
  label: string;
  options?: LabeledOption[];
  from_source_field?: string;
}

/** Closed 12-atom discriminated union rendered natively by `mountViewSpec`. */
export type ViewAtom =
  | {
      kind: 'list';
      id?: string;
      region?: ViewRegion;
      source: string;
      row_key: string;
      primary: string;
      secondary?: string;
      badge?: string;
      empty_label: string;
      select_as?: string;
      row_actions?: string[];
    }
  | {
      kind: 'feed';
      id?: string;
      region?: ViewRegion;
      source: string;
      row_key: string;
      author: string;
      avatar_text?: string;
      timestamp?: string;
      body: string;
      role?: string;
      chips?: string[];
      unread?: string;
      empty_label: string;
      select_as?: string;
    }
  | {
      kind: 'table';
      id?: string;
      region?: ViewRegion;
      source: string;
      row_key: string;
      columns: TableColSpec[];
      select_as?: string;
      empty_label: string;
    }
  | {
      kind: 'board';
      id?: string;
      region?: ViewRegion;
      source: string;
      row_key: string;
      lane_path: string;
      lanes: BoardLaneSpec[];
      card_title: string;
      card_meta?: string;
      move_action?: string;
      select_as?: string;
      empty_lane_label?: string;
    }
  | {
      kind: 'kv';
      id?: string;
      region?: ViewRegion;
      source?: string;
      bind?: string;
      title?: string;
      fields: KvFieldSpec[];
      empty_label?: string;
    }
  | {
      kind: 'sparkline';
      id?: string;
      region?: ViewRegion;
      source: string;
      value_path: string;
      label: string;
      unit: string;
      explain: string;
      tone?: 'accent' | 'ok' | 'warn' | 'bad';
      fill?: boolean;
      show_min_max?: boolean;
      empty_label: string;
    }
  | {
      kind: 'chart';
      id?: string;
      region?: ViewRegion;
      source: string;
      label: string;
      unit: string;
      explain: string;
      chart_type?: ChartType;
      x_path: string;
      y_path?: string;
      series_path?: string;
      series?: ChartSeriesSpec[];
      y_scale?: ChartYScale;
      empty_label: string;
    }
  | {
      kind: 'filter_bar';
      id?: string;
      region?: ViewRegion;
      source?: string;
      search_param?: string;
      placeholder?: string;
      filters?: FilterBarItem[];
      sort_param?: string;
      sort_options?: LabeledOption[];
    }
  | {
      kind: 'metric_chip';
      id?: string;
      region?: ViewRegion;
      label: string;
      source: string;
      agg: MetricAgg;
      value_path?: string;
      unit: string;
      explain: string;
      tone?: string;
      empty_label: string;
    }
  | {
      kind: 'text';
      id?: string;
      region?: ViewRegion;
      variant: TextVariant;
      template: string;
      title?: string;
      tone?: 'info' | 'warn' | 'bad' | 'ok';
    }
  | {
      kind: 'button';
      id?: string;
      region?: ViewRegion;
      label: string;
      action_id: string;
      args?: Record<string, unknown>;
      variant?: 'default' | 'filled' | 'outlined' | 'ghost' | 'danger' | 'primary';
      icon?: string;
    }
  | {
      kind: 'confirm_gate';
      id?: string;
      region?: ViewRegion;
      action_id: string;
      trigger_label: string;
      title: string;
      summary: string;
      blast_radius: string;
      confirm_label: string;
      cancel_label?: string;
      tone?: 'warn' | 'bad';
    };

/** Root declarative Tier-2 ViewSpec document (v1). */
export interface ViewSpec {
  v: 1;
  id?: string;
  title: string;
  layout?: ViewLayout;
  sources?: Record<string, StoreReadFilter>;
  params?: Record<string, ParamDef>;
  actions?: Record<string, ViewActionSpec>;
  capabilities?: string[];
  tainted?: boolean;
  atoms: ViewAtom[];
}

/** Options passed to `mountViewSpec`. */
export interface MountViewSpecOptions {
  spec: ViewSpec;
  surfaceId?: string;
  storeId?: string;
  tainted?: boolean;
  /** Optional custom action runner (primarily for tests or plugin actions). */
  onExecuteAction?: (
    actionId: string,
    action: ViewActionSpec,
    resolvedArgs: Record<string, unknown>,
  ) => Promise<unknown>;
  onActionResult?: (actionId: string, result: unknown) => void;
}

/** Lifecycle handle returned by `mountViewSpec`. */
export interface ViewSpecHandle {
  refresh(): Promise<void>;
  destroy(): void;
  getSelected(): Record<string, unknown> | null;
  getParams(): Record<string, unknown>;
}

interface EvalContext {
  row?: Record<string, unknown> | null;
  params: Record<string, unknown>;
  selected: Record<string, unknown> | null;
  arg?: Record<string, unknown>;
  prev?: Record<string, unknown>;
}

const FORBIDDEN_SEGMENTS = new Set(['__proto__', 'prototype', 'constructor']);
const ALLOWED_ATOM_KINDS = new Set<ViewAtom['kind']>([
  'list',
  'feed',
  'table',
  'board',
  'kv',
  'sparkline',
  'chart',
  'filter_bar',
  'metric_chip',
  'text',
  'button',
  'confirm_gate',
]);

const VIEWSPEC_STYLE_ID = 'imp-viewspec-styles';
const VIEWSPEC_CSS = [
  '.imp-viewspec{container-type:inline-size;display:flex;flex-direction:column;gap:var(--imp-space-3,12px);padding:var(--imp-space-3,12px);color:var(--imp-fg,inherit);font-family:var(--imp-font-sans,system-ui,sans-serif)}',
  '.imp-viewspec-regions{display:grid;gap:var(--imp-space-3,12px);grid-template-columns:minmax(0,1fr)}',
  '.imp-viewspec[data-layout="grid"] .imp-viewspec-regions{grid-template-columns:repeat(auto-fit,minmax(260px,1fr))}',
  '.imp-viewspec[data-layout="split"] .imp-viewspec-regions.has-detail{grid-template-columns:minmax(0,1.5fr) minmax(240px,1fr)}',
  '.imp-viewspec[data-layout="split"] .imp-viewspec-regions.has-nav.has-detail{grid-template-columns:minmax(180px,.7fr) minmax(0,1.4fr) minmax(240px,1fr)}',
  '@container (max-width:680px){.imp-viewspec[data-layout="split"] .imp-viewspec-regions,.imp-viewspec[data-layout="split"] .imp-viewspec-regions.has-detail,.imp-viewspec[data-layout="split"] .imp-viewspec-regions.has-nav.has-detail{grid-template-columns:minmax(0,1fr)}}',
  '.imp-viewspec-region{display:flex;flex-direction:column;gap:var(--imp-space-3,12px);min-width:0}',
  '.imp-viewspec-heading{margin:0;font-size:var(--imp-text-lg,1.05rem);font-weight:600;color:var(--imp-fg,inherit)}',
  '.imp-viewspec-body{margin:0;font-size:var(--imp-text-sm,.875rem);color:var(--imp-fg,inherit)}',
  '.imp-viewspec-muted,.imp-viewspec-metric-unit,.imp-viewspec-metric-explain,.imp-viewspec-chart-explain,.imp-viewspec-board-card-meta{margin:0;font-size:var(--imp-text-xs,.78rem);color:var(--imp-fg-muted,currentColor);opacity:.8}',
  '.imp-viewspec-metric{display:inline-flex;flex-direction:column;gap:2px;padding:var(--imp-space-2,8px) var(--imp-space-3,12px);border-radius:var(--imp-radius-md,8px);border:1px solid var(--imp-border,currentColor);background:var(--imp-surface-2,transparent)}',
  '.imp-viewspec-metric-top{display:flex;align-items:baseline;gap:6px}',
  '.imp-viewspec-metric-val{font-size:1.25rem;font-weight:600;font-variant-numeric:tabular-nums}',
  '.imp-viewspec-chart-body,.imp-viewspec-kv-card{display:flex;flex-direction:column;gap:8px}',
  '.imp-viewspec-chart-legend{display:flex;flex-wrap:wrap;gap:8px;font-size:var(--imp-text-xs,.75rem);color:var(--imp-fg-muted,currentColor)}',
  '.imp-viewspec-chart-legend-item{display:inline-flex;align-items:center;gap:5px}',
  '.imp-viewspec-chart-dot{width:8px;height:8px;border-radius:50%;flex-shrink:0}',
  '.imp-viewspec-bars{display:flex;flex-direction:column;gap:6px}',
  '.imp-viewspec-bar-row{display:grid;grid-template-columns:minmax(72px,140px) minmax(0,1fr) auto;align-items:center;gap:8px;font-size:var(--imp-text-xs,.78rem)}',
  '.imp-viewspec-bar-label{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--imp-fg,inherit)}',
  '.imp-viewspec-bar-track{height:10px;border-radius:999px;background:var(--imp-surface-2,var(--soft));overflow:hidden}',
  '.imp-viewspec-bar-fill{height:100%;border-radius:999px;min-width:2px}',
  '.imp-viewspec-bar-val{font-variant-numeric:tabular-nums;font-weight:600;color:var(--imp-fg,inherit)}',
  '.imp-viewspec-board-card{display:flex;flex-direction:column;gap:6px;padding:8px 10px;border-radius:var(--imp-radius-sm,6px);border:1px solid var(--imp-border,currentColor);background:var(--imp-surface-1,transparent);cursor:pointer}',
  '.imp-viewspec-board-card.is-selected{outline:2px solid var(--imp-accent,currentColor)}',
  '.imp-viewspec-board-card-title{font-size:var(--imp-text-sm,.85rem);font-weight:500}',
  '.imp-viewspec-board-actions,.imp-viewspec-action-row{display:flex;flex-wrap:wrap;gap:6px;align-items:center}',
].join('');

function ensureViewSpecStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(VIEWSPEC_STYLE_ID)) {
    return;
  }
  const style = document.createElement('style');
  style.id = VIEWSPEC_STYLE_ID;
  style.textContent = VIEWSPEC_CSS;
  document.head.appendChild(style);
}

function asRecord(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v)
    ? (v as Record<string, unknown>)
    : null;
}

/** Safely evaluate a dotted `$row`/`$params`/`$selected`/`$arg`/`$prev` binding path. */
export function evaluateBindingPath(rawPath: string, ctx: EvalContext): unknown {
  const path = rawPath.trim();
  if (path === '$selected') return ctx.selected;
  if (path === '$row') return ctx.row ?? null;

  let root: unknown = null;
  let rest = '';
  if (path.startsWith('$row.')) {
    root = ctx.row ?? null;
    rest = path.slice(5);
  } else if (path.startsWith('$params.')) {
    root = ctx.params;
    rest = path.slice(8);
  } else if (path.startsWith('$selected.')) {
    root = ctx.selected;
    rest = path.slice(10);
  } else if (path.startsWith('$arg.')) {
    root = ctx.arg ?? null;
    rest = path.slice(5);
  } else if (path.startsWith('$prev.')) {
    root = ctx.prev ?? null;
    rest = path.slice(6);
  } else {
    return undefined;
  }

  let cur: unknown = root;
  for (const seg of rest.split('.')) {
    if (!seg || FORBIDDEN_SEGMENTS.has(seg)) return undefined;
    const rec = asRecord(cur);
    if (!rec || !Object.prototype.hasOwnProperty.call(rec, seg)) return undefined;
    cur = rec[seg];
  }
  return cur;
}

/** Safely interpolate `{{$path}}` tokens into plain text (never HTML). */
export function interpolateTemplate(template: string, ctx: EvalContext): string {
  return template.replace(
    /\{\{\s*(\$(?:row|params|selected|arg|prev)(?:\.[A-Za-z0-9_-]+)*)\s*\}\}/g,
    (_m, expr: string) => {
      const val = evaluateBindingPath(expr, ctx);
      return val == null ? '—' : String(val);
    },
  );
}

/** Format a field value according to a declared `ValueFormat` with an honest fallback. */
export function formatValue(
  val: unknown,
  fmt?: ValueFormat,
  emptyLabel = '—',
): string {
  if (val == null || val === '') return emptyLabel;
  if (fmt === 'compact' && typeof val === 'number' && Number.isFinite(val)) {
    return new Intl.NumberFormat('en-US', {notation: 'compact', maximumFractionDigits: 1}).format(val);
  }
  if (fmt === 'pct' && typeof val === 'number' && Number.isFinite(val)) {
    return `${(val <= 1 && val >= 0 ? val * 100 : val).toFixed(1)}%`;
  }
  if (fmt === 'duration' && typeof val === 'number' && Number.isFinite(val)) {
    if (val < 1000) return `${Math.round(val)}ms`;
    if (val < 60_000) return `${(val / 1000).toFixed(1)}s`;
    return `${(val / 60_000).toFixed(1)}m`;
  }
  if (fmt === 'time_pt') {
    const dt = typeof val === 'number' ? new Date(val) : new Date(String(val));
    if (!Number.isNaN(dt.getTime())) {
      return `${dt.toLocaleTimeString('en-US', {
        timeZone: 'America/Los_Angeles',
        hour: 'numeric',
        minute: '2-digit',
      })} PT`;
    }
  }
  if (typeof val === 'object') return JSON.stringify(val);
  return String(val);
}

function unwrapSqlVal(v: unknown): unknown {
  if (v === 'Null' || v == null) return null;
  const rec = asRecord(v);
  if (!rec) return v;
  for (const key of ['Text', 'Int', 'Real', 'Bool', 'Json', 'Blob']) {
    if (Object.prototype.hasOwnProperty.call(rec, key)) {
      return rec[key];
    }
  }
  return v;
}

function unwrapRowObject(row: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(row)) {
    out[k] = unwrapSqlVal(v);
  }
  return out;
}

/** Normalize a `StoreReadResult` payload into an array of unwrapped row records. */
export function normalizeStoreRows(raw: unknown): Array<Record<string, unknown>> {
  if (Array.isArray(raw)) {
    return raw.map((r) => asRecord(r) ?? {value: r}).map(unwrapRowObject);
  }
  const rec = asRecord(raw);
  if (!rec) return [];
  for (const key of ['Nodes', 'Edges', 'Events', 'TableRows', 'rows', 'nodes', 'events']) {
    const arr = rec[key];
    if (Array.isArray(arr)) {
      return arr.map((r) => asRecord(r) ?? {value: r}).map(unwrapRowObject);
    }
  }
  for (const key of ['Node', 'TableRow']) {
    const single = asRecord(rec[key]);
    if (single) return [unwrapRowObject(single)];
  }
  return [];
}

function matchClause(row: Record<string, unknown>, clause: FilterClause, params: Record<string, unknown>): boolean {
  const actual = evaluateBindingPath(clause.path, {row, params, selected: null});
  const expected =
    typeof clause.value === 'string' && clause.value.startsWith('$')
      ? evaluateBindingPath(clause.value, {row, params, selected: null})
      : clause.value;
  switch (clause.op) {
    case 'eq':
      return actual === expected;
    case 'neq':
      return actual !== expected;
    case 'in':
      return Array.isArray(expected) ? expected.includes(actual) : false;
    case 'contains':
      return actual != null && expected != null
        ? String(actual).toLowerCase().includes(String(expected).toLowerCase())
        : false;
    default:
      return false;
  }
}

/** Apply declarative `where`, filter-bar params, and `sort` clauses to Store rows. */
export function applyClientFilterAndSort(
  rows: ReadonlyArray<Record<string, unknown>>,
  filter: StoreReadFilter,
  params: Record<string, unknown>,
  activeSearchParam?: string,
  activeChipFilters?: ReadonlyArray<{param: string; fieldPath?: string}>,
): Array<Record<string, unknown>> {
  let out = rows.slice();
  if (filter.where && filter.where.length > 0) {
    out = out.filter((row) => filter.where!.every((c) => matchClause(row, c, params)));
  }

  if (activeSearchParam) {
    const q = String(params[activeSearchParam] ?? '').trim().toLowerCase();
    if (q) {
      out = out.filter((row) => JSON.stringify(row).toLowerCase().includes(q));
    }
  }

  if (activeChipFilters) {
    for (const f of activeChipFilters) {
      const selected = String(params[f.param] ?? '').trim();
      if (!selected) continue;
      const fieldPath = f.fieldPath || `$row.${f.param}`;
      out = out.filter((row) => {
        const v = evaluateBindingPath(fieldPath, {row, params, selected: null});
        return v != null && String(v) === selected;
      });
    }
  }

  if (filter.sort) {
    const {path, dir} = filter.sort;
    out.sort((a, b) => {
      const av = evaluateBindingPath(path, {row: a, params, selected: null});
      const bv = evaluateBindingPath(path, {row: b, params, selected: null});
      const cmp =
        typeof av === 'number' && typeof bv === 'number'
          ? av - bv
          : String(av ?? '').localeCompare(String(bv ?? ''));
      return dir === 'desc' ? -cmp : cmp;
    });
  }
  return out;
}

/** Compute a pure aggregation over filtered rows for `metric_chip`. */
export function computeMetricAgg(
  rows: ReadonlyArray<Record<string, unknown>>,
  agg: MetricAgg,
  valuePath: string | undefined,
  params: Record<string, unknown>,
): number | null {
  if (agg === 'count') return rows.length;
  if (!valuePath || rows.length === 0) return null;
  const nums: number[] = [];
  for (const row of rows) {
    const raw = evaluateBindingPath(valuePath, {row, params, selected: null});
    if (typeof raw === 'number' && Number.isFinite(raw)) {
      nums.push(raw);
    } else if (typeof raw === 'string' && raw.trim() !== '' && Number.isFinite(Number(raw))) {
      nums.push(Number(raw));
    }
  }
  if (nums.length === 0) return null;
  switch (agg) {
    case 'sum':
      return nums.reduce((a, b) => a + b, 0);
    case 'avg':
      return nums.reduce((a, b) => a + b, 0) / nums.length;
    case 'min':
      return Math.min(...nums);
    case 'max':
      return Math.max(...nums);
    case 'pct':
      return (nums.filter((n) => n > 0).length / rows.length) * 100;
    default:
      return null;
  }
}

function isOneWayDoor(door: ViewDoorClass): boolean {
  return door === 'one_way' || door === 'one-way';
}

function resolveArgsTemplate(
  template: Record<string, unknown> | undefined,
  ctx: EvalContext,
): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (!template) return out;
  for (const [k, v] of Object.entries(template)) {
    out[k] = typeof v === 'string' && v.startsWith('$') ? evaluateBindingPath(v, ctx) : v;
  }
  return out;
}

const CHART_TONE_PALETTE: readonly string[] = [
  'var(--accent)',
  'var(--ok, var(--imp-working, var(--accent)))',
  'var(--warn, var(--imp-waiting, var(--accent)))',
  'var(--bad, var(--imp-bad, var(--accent)))',
  'var(--muted, currentColor)',
];
const CHART_TONE_IDX: Record<string, number> = {accent: 0, ok: 1, warn: 2, bad: 3, muted: 4};

function resolveChartToneColor(tone: string | undefined, idx: number): string {
  const key = (tone || '').trim().toLowerCase();
  return CHART_TONE_PALETTE[key in CHART_TONE_IDX ? CHART_TONE_IDX[key] : idx % CHART_TONE_PALETTE.length];
}

function readSafeDottedPath(root: unknown, rawPath: string | undefined): unknown {
  if (!rawPath) return root;
  let cur: unknown = root;
  for (const seg of rawPath.trim().split('.')) {
    if (!seg || FORBIDDEN_SEGMENTS.has(seg) || cur == null || typeof cur !== 'object') return undefined;
    if (!Object.prototype.hasOwnProperty.call(cur, seg)) return undefined;
    cur = (cur as Record<string, unknown>)[seg];
  }
  return cur;
}

function normalizeRpcRows(raw: unknown, rowsPath?: string): Array<Record<string, unknown>> {
  const picked = rowsPath ? readSafeDottedPath(raw, rowsPath) : raw;
  const wrap = (arr: unknown[]): Array<Record<string, unknown>> =>
    arr.map((item, idx) => asRecord(item) ?? {index: idx, value: item});
  if (Array.isArray(picked)) return wrap(picked);
  const rec = asRecord(picked);
  if (!rec) return [];
  for (const key of ['rows', 'items', 'data', 'state', 'nodes', 'events', 'series']) {
    if (Array.isArray(rec[key])) return wrap(rec[key] as unknown[]);
  }
  if (rec.state && typeof rec.state === 'object' && !Array.isArray(rec.state)) {
    const inner = rec.state as Record<string, unknown>;
    for (const key of ['rows', 'items', 'data', 'nodes']) {
      if (Array.isArray(inner[key])) return wrap(inner[key] as unknown[]);
    }
    return [inner];
  }
  return [rec];
}

async function fetchRpcSource(
  rpc: RpcSourceSpec,
  tainted = false,
): Promise<Array<Record<string, unknown>>> {
  if (rpc.endpoint) {
    const ep = rpc.endpoint.trim();
    const safeEp =
      ep.startsWith('/api/') &&
      !ep.includes('..') &&
      !ep.includes('//') &&
      !ep.includes('?') &&
      !ep.includes('#') &&
      !/[\x00-\x20\x7f]/.test(ep);
    if (!safeEp) throw new Error(`Invalid ViewSpec rpc endpoint '${ep}'`);
    const qs = new URLSearchParams();
    if (rpc.query) {
      for (const [k, v] of Object.entries(rpc.query)) qs.set(k, String(v));
    }
    const url = qs.toString() ? `${ep}?${qs.toString()}` : ep;
    const res = await fetch(url, {cache: 'no-store'});
    if (!res.ok) throw new Error(`HTTP ${res.status} loading ${ep}`);
    return normalizeRpcRows((await res.json()) as unknown, rpc.rows_path);
  }
  if (rpc.plugin && rpc.kind && rpc.action) {
    if (tainted) throw new Error('Plugin POST RPC sources are blocked on tainted ViewSpec surfaces');
    const url = `/api/plugins/widgets/${encodeURIComponent(rpc.plugin)}/${encodeURIComponent(rpc.kind)}/action`;
    const res = await fetch(url, {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({action: rpc.action, payload: rpc.payload ?? {}}),
    });
    if (!res.ok) throw new Error(`RPC HTTP ${res.status} on ${rpc.plugin}:${rpc.kind}.${rpc.action}`);
    return normalizeRpcRows((await res.json()) as unknown, rpc.rows_path);
  }
  return [];
}

function toFiniteNumber(v: unknown): number | null {
  if (v == null || typeof v === 'boolean') return null;
  if (typeof v === 'number') return Number.isFinite(v) ? v : null;
  if (typeof v === 'string') {
    const trimmed = v.trim();
    if (!trimmed) return null;
    const n = Number(trimmed);
    return Number.isFinite(n) ? n : null;
  }
  return null;
}

async function executeRpcActionTarget(
  target: string,
  payloadArgs: Record<string, unknown>,
): Promise<unknown> {
  const parts = target.slice('rpc:'.length).split(':');
  if (parts.length !== 3 || !parts[0] || !parts[1] || !parts[2]) {
    throw new Error(`Invalid rpc action target '${target}'`);
  }
  const [plugin, kind, action] = parts;
  const r = await callTool(action, payloadArgs, {target: {plugin, kind}, door: 'two-way'});
  if (!r.ok) throw new Error(r.error || 'RPC action failed');
  return r.raw ?? r.data;
}

function parseTimestampMs(raw: unknown, fallbackIdx: number): number {
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    return raw > 1e11 ? raw : raw > 1e8 ? raw * 1000 : raw;
  }
  if (typeof raw === 'string' && raw.trim()) {
    const num = Number(raw);
    if (Number.isFinite(num)) return num > 1e11 ? num : num > 1e8 ? num * 1000 : num;
    const parsed = Date.parse(raw);
    if (Number.isFinite(parsed)) return parsed;
  }
  return fallbackIdx * 60_000;
}

function buildCommitOpForAction(
  target: string,
  args: Record<string, unknown>,
  surfaceId: string,
  selected: Record<string, unknown> | null,
): CommitOp | null {
  if (target === 'store.node.patch') {
    const id = typeof args.id === 'string' ? args.id : '';
    if (!id) return null;
    const prevBody = asRecord(selected?.body) ?? {};
    const patch: Record<string, unknown> = {...prevBody};
    for (const [k, v] of Object.entries(args)) {
      if (k !== 'id' && v !== undefined) patch[k] = v;
    }
    const prevTags = Array.isArray(selected?.tags)
      ? selected.tags.filter((t): t is string => typeof t === 'string')
      : [];
    return {
      PutNode: {
        id,
        tags: prevTags,
        owner: typeof selected?.owner === 'string' ? selected.owner : '',
        body: {...patch, via_surface: surfaceId},
      },
    };
  }
  if (target === 'store.node.delete') {
    const id = typeof args.id === 'string' ? args.id : '';
    if (!id) return null;
    return {DeleteNode: {id}};
  }
  if (target === 'store.emit') {
    return {
      EmitEvent: {
        kind: typeof args.kind === 'string' ? args.kind : 'surface.action',
        target: typeof args.target === 'string' ? args.target : surfaceId,
        payload: {...args, via_surface: surfaceId},
      },
    };
  }
  return null;
}

/** Mount a verified Tier-2 `ViewSpec` natively into `container` with live Store SSE updates. */
export function mountViewSpec(
  container: HTMLElement,
  opts: MountViewSpecOptions,
): ViewSpecHandle {
  registerPureComponents();
  ensureViewSpecStyles();

  const {spec} = opts;
  const surfaceId = opts.surfaceId || spec.id || 'view-spec';
  const tainted = Boolean(spec.tainted || opts.tainted);

  const errorViewHandle = (title: string, message: string): ViewSpecHandle => {
    container.replaceChildren(createStateCard({state: 'error', title, message}));
    return {
      refresh: async () => {},
      destroy: () => {},
      getSelected: () => null,
      getParams: () => ({}),
    };
  };

  if (spec.v !== 1 || !Array.isArray(spec.atoms)) {
    return errorViewHandle('Invalid ViewSpec', 'Expected ViewSpec v1 with an atoms array.');
  }

  for (const atom of spec.atoms) {
    if (!ALLOWED_ATOM_KINDS.has(atom.kind)) {
      return errorViewHandle(
        'Rejected ViewSpec atom',
        `Unknown atom kind '${String((atom as {kind?: unknown}).kind ?? '')}'.`,
      );
    }
  }

  const rawManifest: CapabilityManifest = {
    reads: Object.keys(spec.sources || {}),
    capabilities: spec.capabilities || ['store.read', 'ui.select', 'ui.filter'],
    tainted,
  };
  const manifest = clampTaintedManifest(rawManifest);

  const params: Record<string, unknown> = {};
  for (const [k, def] of Object.entries(spec.params || {})) {
    params[k] = def.default ?? '';
  }

  const rawSourceData: Record<string, Array<Record<string, unknown>>> = {};
  const sourceNames = Object.keys(spec.sources || {});
  const hydratedSources = new Set<string>();
  for (const name of sourceNames) {
    rawSourceData[name] = [];
  }

  let selected: Record<string, unknown> | null = null;
  let destroyed = false;
  const unsubs: Array<() => void> = [];
  const stagedKeys = new Set<string>();
  const hydratedAtomKeys = new Set<string>();

  // Identify filter_bar bindings per source so filtered views update reactively.
  const searchBySource = new Map<string, string>();
  const chipFiltersBySource = new Map<string, Array<{param: string; fieldPath?: string}>>();
  for (const atom of spec.atoms) {
    if (atom.kind !== 'filter_bar') continue;
    const targets = atom.source ? [atom.source] : Object.keys(spec.sources || {});
    for (const s of targets) {
      if (atom.search_param) searchBySource.set(s, atom.search_param);
      const list = chipFiltersBySource.get(s) || [];
      for (const f of atom.filters || []) {
        list.push({param: f.param, fieldPath: f.from_source_field});
      }
      chipFiltersBySource.set(s, list);
    }
  }

  function getFilteredRows(sourceName: string): Array<Record<string, unknown>> {
    const filter = spec.sources?.[sourceName];
    const rows = rawSourceData[sourceName] || [];
    if (!filter) return rows;
    return applyClientFilterAndSort(
      rows,
      filter,
      params,
      searchBySource.get(sourceName),
      chipFiltersBySource.get(sourceName),
    );
  }

  const mkEl = (tag: string, cls: string, text?: string): HTMLElement => {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined) el.textContent = text;
    return el;
  };
  const emptyCard = (title: string, message: string): HTMLElement =>
    createStateCard({state: 'empty', title, message});

  const root = mkEl('section', 'imp-viewspec');
  root.dataset.layout = spec.layout || 'stack';
  root.dataset.viewId = surfaceId;
  root.dataset.buildKey = `view:${surfaceId}`;
  root.setAttribute('aria-label', spec.title);

  const mkRegion = (name: string): HTMLElement => {
    const el = mkEl('div', `imp-viewspec-region imp-viewspec-region-${name}`);
    el.dataset.buildKey = `region:${name}`;
    return el;
  };
  const regionsWrap = mkEl('div', 'imp-viewspec-regions');
  const navRegion = mkRegion('nav');
  const mainRegion = mkRegion('main');
  const detailRegion = mkRegion('detail');

  const hasNav = spec.atoms.some((a) => a.region === 'nav');
  const hasDetail = spec.atoms.some((a) => a.region === 'detail');
  const regionItems: Array<{key: string; create: () => HTMLElement}> = [];
  if (hasNav) {
    regionsWrap.classList.add('has-nav');
    regionItems.push({key: 'region:nav', create: () => navRegion});
  }
  regionItems.push({key: 'region:main', create: () => mainRegion});
  if (hasDetail) {
    regionsWrap.classList.add('has-detail');
    regionItems.push({key: 'region:detail', create: () => detailRegion});
  }
  reconcileConstructionTree(regionsWrap, regionItems, {animate: false});
  root.appendChild(regionsWrap);
  container.replaceChildren(root);

  const atomHosts: Array<{atom: ViewAtom; host: HTMLElement; buildKey: string; idx: number}> = [];
  const regionAtoms = new Map<HTMLElement, Array<{key: string; create: () => HTMLElement}>>();
  spec.atoms.forEach((atom, idx) => {
    const buildKey = `atom:${atom.id || `${atom.kind}:${idx}`}`;
    const host = mkEl('div', `imp-viewspec-atom imp-viewspec-atom-${atom.kind}`);
    host.dataset.atomKind = atom.kind;
    host.dataset.buildKey = buildKey;
    if (atom.id) host.dataset.atomId = atom.id;
    const targetRegion =
      atom.region === 'nav' && hasNav
        ? navRegion
        : atom.region === 'detail' && hasDetail
          ? detailRegion
          : mainRegion;
    const list = regionAtoms.get(targetRegion) || [];
    list.push({key: buildKey, create: () => host});
    regionAtoms.set(targetRegion, list);
    atomHosts.push({atom, host, buildKey, idx});
  });
  for (const [regionEl, items] of regionAtoms.entries()) {
    reconcileConstructionTree(regionEl, items, {animate: false});
  }

  async function executeViewAction(
    actionId: string,
    extraArgs?: Record<string, unknown>,
    gateOverride?: {
      title: string;
      summary: string;
      blast_radius: string;
      confirm_label: string;
      cancel_label?: string;
      tone?: 'warn' | 'bad';
    },
  ): Promise<void> {
    const action = spec.actions?.[actionId];
    if (!action) {
      showToast(`Unknown action '${actionId}'`, 'err');
      return;
    }
    if (tainted || !can(action.capability, manifest)) {
      showToast(
        tainted
          ? `Action '${action.label}' blocked: tainted surface is read-only.`
          : `Action '${action.label}' requires capability '${action.capability}'.`,
        'warn',
      );
      return;
    }

    const prevSnapshot = selected ? {...selected} : undefined;
    const ctx: EvalContext = {
      row: selected,
      params,
      selected,
      arg: extraArgs,
      prev: prevSnapshot,
    };
    const resolvedArgs = resolveArgsTemplate(action.args, ctx);
    if (extraArgs) {
      for (const [k, v] of Object.entries(extraArgs)) {
        if (!(k in resolvedArgs)) resolvedArgs[k] = v;
      }
    }

    const runCore = async (payloadArgs: Record<string, unknown>): Promise<unknown> => {
      if (opts.onExecuteAction) {
        return opts.onExecuteAction(actionId, action, payloadArgs);
      }
      if (action.target.startsWith('rpc:')) {
        return executeRpcActionTarget(action.target, payloadArgs);
      }
      const op = buildCommitOpForAction(action.target, payloadArgs, surfaceId, selected);
      if (!op) {
        throw new Error(`Unable to build commit op for '${action.target}' (select a row first)`);
      }
      return commit(op, {
        storeId: opts.storeId,
        door: isOneWayDoor(action.door) ? 'one-way' : 'two-way',
      });
    };

    try {
      if (isOneWayDoor(action.door)) {
        const c = gateOverride || action.confirm;
        if (!c) {
          showToast(`One-way action '${action.label}' missing confirm metadata`, 'err');
          return;
        }
        const desc = OneWay<Record<string, unknown>, unknown>({
          id: actionId,
          label: action.label,
          capabilities: [action.capability],
          confirm: {
            title: c.title,
            summary: c.summary,
            target: c.blast_radius,
            actionLabel: c.confirm_label,
            cancelLabel: c.cancel_label || 'Cancel',
            tone: c.tone || 'warn',
            capabilities: [action.capability],
          },
          run: runCore,
        });
        const res = await propose(desc, resolvedArgs, manifest);
        if (res.ok) {
          showToast(`${action.label} completed`, 'ok');
          opts.onActionResult?.(actionId, res.value);
          await refresh();
        }
      } else {
        const undoArgs = action.undo ? resolveArgsTemplate(action.undo, ctx) : null;
        const desc = TwoWay<Record<string, unknown>, unknown>({
          id: actionId,
          label: action.label,
          capabilities: [action.capability],
          run: runCore,
          undo: undoArgs
            ? async () => {
                await runCore(undoArgs);
                await refresh();
              }
            : undefined,
        });
        const res = await propose(desc, resolvedArgs, manifest);
        if (res.ok) {
          showToast(
            undoArgs ? `${action.label} applied (undo available)` : `${action.label} applied`,
            'ok',
          );
          opts.onActionResult?.(actionId, res.value);
          await refresh();
        }
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), 'err');
    }
  }

  const canSel = manifest.capabilities.includes('ui.select') || manifest.capabilities.includes('ui.*');
  const findRowByKey = (rowId: string): Record<string, unknown> | null => {
    const kps = spec.atoms.map((a) => ('row_key' in a ? a.row_key : '')).filter(Boolean);
    for (const rows of Object.values(rawSourceData)) {
      for (const r of rows) {
        if (String(r.id ?? '') === rowId || kps.some((kp) => String(evaluateBindingPath(kp, {row: r, params, selected}) ?? '') === rowId)) return r;
      }
    }
    return null;
  };
  const rowKeyOf = (row: Record<string, unknown>, kp: string, idx: number): string =>
    String(evaluateBindingPath(kp, {row, params, selected}) ?? idx);
  const isRowSelected = (row: Record<string, unknown>, kp: string): boolean =>
    selected != null &&
    evaluateBindingPath(kp, {row, params, selected}) ===
      evaluateBindingPath(kp, {row: selected, params, selected});
  const optStr = (p: string | undefined, rCtx: EvalContext): string | undefined =>
    p ? formatValue(evaluateBindingPath(p, rCtx), undefined, '') || undefined : undefined;
  const selectRow = (row: Record<string, unknown>, selectAs?: string, rowKeyPath?: string): void => {
    selected = row;
    renderAllAtoms(false);
    if (!canSel) return;
    const id = String((rowKeyPath ? evaluateBindingPath(rowKeyPath, {row, params, selected}) : row.id) ?? '');
    if (!id) return;
    const b = asRecord(row.body);
    const label = [row.title, b?.title, row.label, b?.label].find((v): v is string => typeof v === 'string' && Boolean(v));
    select({kind: selectAs?.trim() || 'row', id, label, surfaceId, data: row});
  };

  function isAtomSourceHydrated(atom: ViewAtom): boolean {
    if (sourceNames.length === 0) return true;
    if ('source' in atom && atom.source) return hydratedSources.has(atom.source);
    return true;
  }

  function isSourceBackedDataAtom(atom: ViewAtom): boolean {
    return (
      atom.kind === 'list' ||
      atom.kind === 'feed' ||
      atom.kind === 'table' ||
      atom.kind === 'board' ||
      atom.kind === 'sparkline' ||
      atom.kind === 'chart' ||
      atom.kind === 'metric_chip' ||
      (atom.kind === 'kv' && Boolean(atom.source))
    );
  }

  function renderAtom(
    atom: ViewAtom,
    host: HTMLElement,
    animate: boolean,
    buildKey = host.dataset.buildKey || atom.id || atom.kind,
    idx = 0,
  ): void {
    const baseCtx: EvalContext = {row: selected, params, selected};
    const sourceBacked = isSourceBackedDataAtom(atom);
    if (sourceBacked && !isAtomSourceHydrated(atom)) {
      const skelVariant =
        atom.kind === 'sparkline' || atom.kind === 'chart'
          ? 'chart'
          : atom.kind === 'kv' || atom.kind === 'metric_chip'
            ? 'kv'
            : 'list';
      const skel = createSkeleton({
        variant: skelVariant,
        lines: atom.kind === 'metric_chip' ? 1 : 3,
      });
      skel.dataset.buildKey = `${buildKey}:skeleton`;
      host.replaceChildren(skel);
      const skelStageKey = `${buildKey}:skeleton`;
      if (!stagedKeys.has(skelStageKey)) {
        stagedKeys.add(skelStageKey);
        void animateConstructionStage(host, 'skeleton', {
          delayMs: Math.min(idx, 5) * 20,
        });
      }
      return;
    }

    switch (atom.kind) {
      case 'text': {
        const rendered = interpolateTemplate(atom.template, baseCtx);
        if (atom.variant === 'banner') {
          host.replaceChildren(
            createBanner({tone: atom.tone || 'info', title: atom.title, message: rendered}),
          );
        } else {
          const cls = atom.variant === 'heading' ? 'imp-viewspec-heading' : atom.variant === 'muted' ? 'imp-viewspec-muted' : 'imp-viewspec-body';
          host.replaceChildren(mkEl(atom.variant === 'heading' ? 'h3' : 'p', cls, rendered));
        }
        break;
      }

      case 'filter_bar': {
        const srcRows = atom.source ? rawSourceData[atom.source] || [] : [];
        const chips: FilterChipOption[] = [];
        const firstFilter = atom.filters?.[0];
        if (firstFilter) {
          if (firstFilter.options && firstFilter.options.length > 0) {
            for (const o of firstFilter.options) chips.push({id: o.id, label: o.label});
          } else if (firstFilter.from_source_field) {
            const seen = new Set<string>();
            for (const row of srcRows) {
              const v = evaluateBindingPath(firstFilter.from_source_field, {row, params, selected});
              const s = v == null ? '' : String(v).trim();
              if (s && !seen.has(s)) {
                seen.add(s);
                chips.push({id: s, label: s});
              }
            }
          }
        }
        const activeChipVal = firstFilter ? String(params[firstFilter.param] ?? '') : '';
        const bar = createFilterBar({
          query: atom.search_param ? String(params[atom.search_param] ?? '') : '',
          placeholder: atom.placeholder || 'Filter…',
          chips,
          selectedChips: activeChipVal ? [activeChipVal] : [],
          sortOptions: atom.sort_options,
          sortId: atom.sort_param ? String(params[atom.sort_param] ?? '') : undefined,
          resultCount: atom.source ? getFilteredRows(atom.source).length : undefined,
          onChange: (st) => {
            if (atom.search_param) params[atom.search_param] = st.query;
            if (firstFilter) params[firstFilter.param] = st.selectedChips[0] ?? '';
            if (atom.sort_param) params[atom.sort_param] = st.sortId;
            renderAllAtoms(false, atom);
          },
          onReset: () => {
            if (atom.search_param) params[atom.search_param] = '';
            if (firstFilter) params[firstFilter.param] = '';
            renderAllAtoms(false);
          },
        });
        host.replaceChildren(bar);
        break;
      }

      case 'metric_chip': {
        const val = computeMetricAgg(getFilteredRows(atom.source), atom.agg, atom.value_path, params);
        const wrap = mkEl('div', 'imp-viewspec-metric');
        wrap.title = atom.explain;
        const top = mkEl('div', 'imp-viewspec-metric-top');
        top.append(
          mkEl('span', 'imp-viewspec-metric-val', val == null ? atom.empty_label : String(Math.round(val * 100) / 100)),
          mkEl('span', 'imp-viewspec-metric-unit', val == null ? '' : atom.unit),
        );
        wrap.append(mkEl('span', 'imp-viewspec-metric-explain', atom.label), top, mkEl('span', 'imp-viewspec-metric-explain', atom.explain));
        host.replaceChildren(wrap);
        break;
      }

      case 'sparkline': {
        const values = getFilteredRows(atom.source).map((row) => {
          const v = evaluateBindingPath(atom.value_path, {row, params, selected});
          return typeof v === 'number' && Number.isFinite(v) ? v : null;
        });
        host.replaceChildren(
          values.every((v) => v == null)
            ? emptyCard(atom.label, `${atom.empty_label} — ${atom.explain}`)
            : createSparkline({
                values,
                label: atom.label,
                unit: atom.unit,
                explain: atom.explain,
                tone: atom.tone || 'accent',
                fill: Boolean(atom.fill),
                showMinMax: Boolean(atom.show_min_max),
              }),
        );
        break;
      }

      case 'chart': {
        const rows = getFilteredRows(atom.source);
        const mode = atom.chart_type || 'line';
        if (rows.length === 0) {
          host.replaceChildren(emptyCard(atom.label, `${atom.empty_label} — ${atom.explain}`));
          break;
        }
        const body = mkEl('div', 'imp-viewspec-chart-body');
        body.dataset.chartType = mode;

        if (mode === 'bar') {
          const valPath = atom.y_path || atom.series?.[0]?.value_path || '';
          const tone = atom.series?.[0]?.tone;
          const entries: Array<{label: string; value: number}> = [];
          for (let i = 0; i < rows.length; i += 1) {
            const rCtx: EvalContext = {row: rows[i], params, selected};
            const yNum = toFiniteNumber(valPath ? evaluateBindingPath(valPath, rCtx) : null);
            if (yNum == null) continue;
            entries.push({label: formatValue(evaluateBindingPath(atom.x_path, rCtx), undefined, `#${i + 1}`), value: yNum});
          }
          if (entries.length === 0) {
            host.replaceChildren(emptyCard(atom.label, `${atom.empty_label} — ${atom.explain}`));
            break;
          }
          const maxVal = Math.max(...entries.map((e) => Math.abs(e.value)), 1e-9);
          const barColor = resolveChartToneColor(tone, 0);
          const barsWrap = mkEl('div', 'imp-viewspec-bars');
          for (const entry of entries) {
            const rowEl = mkEl('div', 'imp-viewspec-bar-row');
            const lbl = mkEl('span', 'imp-viewspec-bar-label', entry.label);
            lbl.title = entry.label;
            const track = mkEl('div', 'imp-viewspec-bar-track');
            const fill = mkEl('div', 'imp-viewspec-bar-fill');
            fill.style.width = `${Math.max(2, Math.min(100, (Math.abs(entry.value) / maxVal) * 100))}%`;
            fill.style.background = barColor;
            track.appendChild(fill);
            rowEl.append(lbl, track, mkEl('span', 'imp-viewspec-bar-val', `${formatValue(entry.value, 'compact')} ${atom.unit}`.trim()));
            barsWrap.appendChild(rowEl);
          }
          body.appendChild(barsWrap);
        } else {
          const fillArea = mode === 'area';
          const seriesList: TimeseriesSeries[] = [];
          if (atom.series && atom.series.length > 0) {
            const xVals = rows.map((row, i) =>
              parseTimestampMs(evaluateBindingPath(atom.x_path, {row, params, selected}), i),
            );
            atom.series.forEach((s, si) => {
              const pts = rows.map((row, i) => {
                const v = evaluateBindingPath(s.value_path, {row, params, selected});
                return {tsMs: xVals[i], value: toFiniteNumber(v)};
              });
              seriesList.push({
                key: s.key,
                label: s.label,
                color: resolveChartToneColor(s.tone, si),
                fillArea,
                points: pts,
              });
            });
          } else if (atom.series_path && atom.y_path) {
            const grouped = new Map<string, Array<{tsMs: number; value: number | null}>>();
            rows.forEach((row, i) => {
              const rCtx: EvalContext = {row, params, selected};
              const sKey = formatValue(evaluateBindingPath(atom.series_path!, rCtx), undefined, 'default');
              const tsMs = parseTimestampMs(evaluateBindingPath(atom.x_path, rCtx), i);
              const rawY = evaluateBindingPath(atom.y_path!, rCtx);
              const pts = grouped.get(sKey) || [];
              pts.push({tsMs, value: toFiniteNumber(rawY)});
              grouped.set(sKey, pts);
            });
            let si = 0;
            for (const [sKey, pts] of grouped.entries()) {
              pts.sort((a, b) => a.tsMs - b.tsMs);
              seriesList.push({
                key: sKey,
                label: sKey,
                color: resolveChartToneColor(undefined, si++),
                fillArea,
                points: pts,
              });
            }
          } else if (atom.y_path) {
            const pts: Array<{tsMs: number; value: number | null}> = [];
            rows.forEach((row, i) => {
              const rCtx: EvalContext = {row, params, selected};
              const tsMs = parseTimestampMs(evaluateBindingPath(atom.x_path, rCtx), i);
              const rawY = evaluateBindingPath(atom.y_path!, rCtx);
              pts.push({tsMs, value: toFiniteNumber(rawY)});
            });
            seriesList.push({
              key: 'value',
              label: atom.label,
              color: resolveChartToneColor('accent', 0),
              fillArea,
              points: pts,
            });
          }

          const hasPoints = seriesList.some(
            (s) =>
              (s.values && s.values.some((v) => v != null)) ||
              (s.points && s.points.some((p) => p.value != null)),
          );
          if (!hasPoints) {
            host.replaceChildren(emptyCard(atom.label, `${atom.empty_label} — ${atom.explain}`));
            break;
          }

          if (seriesList.length > 1) {
            const legend = mkEl('div', 'imp-viewspec-chart-legend');
            for (const s of seriesList) {
              const item = mkEl('span', 'imp-viewspec-chart-legend-item');
              const dot = mkEl('span', 'imp-viewspec-chart-dot');
              dot.style.background = s.color || 'var(--accent)';
              item.append(dot, document.createTextNode(s.label));
              legend.appendChild(item);
            }
            body.appendChild(legend);
          }

          body.appendChild(createTimeseriesChart({
            series: seriesList,
            yScale: atom.y_scale || 'linear',
            yUnit: atom.unit,
            ariaLabel: `${atom.label} (${atom.unit})`,
            height: 180,
          }));
        }

        body.appendChild(mkEl('div', 'imp-viewspec-chart-explain', atom.explain));
        host.replaceChildren(createCard({title: `${atom.label} (${atom.unit})`, body, className: 'imp-viewspec-chart-card'}));
        break;
      }

      case 'list': {
        const rows = getFilteredRows(atom.source);
        const list = createList<Record<string, unknown>>({
          items: rows,
          getKey: (row, idx) => rowKeyOf(row, atom.row_key, idx),
          empty: atom.empty_label,
          renderItem: (row, rowIdx) => {
            const rCtx: EvalContext = {row, params, selected};
            const rowKey = rowKeyOf(row, atom.row_key, rowIdx);
            const primary = formatValue(evaluateBindingPath(atom.primary, rCtx));
            const secondary = optStr(atom.secondary, rCtx);
            const badgeRaw = atom.badge ? evaluateBindingPath(atom.badge, rCtx) : undefined;
            const rowEl = createItemRow({
              title: primary,
              subtitle: secondary,
              selected: isRowSelected(row, atom.row_key),
              trailing: badgeRaw != null ? createBadge(String(badgeRaw)) : undefined,
              onClick: () => selectRow(row, atom.select_as, atom.row_key),
            });
            rowEl.dataset.buildKey = `row:${rowKey}`;
            return rowEl;
          },
        });
        host.replaceChildren(list);
        break;
      }

      case 'feed': {
        const rows = getFilteredRows(atom.source);
        const items: FeedItemConfig[] = rows.map((row, rowIdx) => {
          const rCtx: EvalContext = {row, params, selected};
          const key = rowKeyOf(row, atom.row_key, rowIdx);
          const author = formatValue(evaluateBindingPath(atom.author, rCtx), undefined, 'Unknown');
          const avatarText = optStr(atom.avatar_text, rCtx);
          const role = optStr(atom.role, rCtx);
          const timestampText = optStr(atom.timestamp, rCtx);
          const body = formatValue(evaluateBindingPath(atom.body, rCtx), undefined, '');
          const rawUnread = atom.unread ? evaluateBindingPath(atom.unread, rCtx) : false;
          const unread =
            rawUnread === true ||
            rawUnread === 1 ||
            String(rawUnread || '').toLowerCase() === 'unread' ||
            String(rawUnread || '').toLowerCase() === 'true';
          const chips = (atom.chips || [])
            .map((cp) => formatValue(evaluateBindingPath(cp, rCtx), undefined, ''))
            .filter(Boolean)
            .map((label) => ({label}));
          const isSel = isRowSelected(row, atom.row_key);
          return {
            key,
            author,
            avatarText,
            role,
            timestampText,
            body,
            unread,
            selected: isSel,
            chips: chips.length ? chips : undefined,
            signature: JSON.stringify([author, avatarText, role, timestampText, body, unread, chips, isSel]),
            onClick: () => selectRow(row, atom.select_as, atom.row_key),
          };
        });
        const cfg: FeedConfig = {
          items,
          empty: atom.empty_label,
          animateNew: false,
          ariaLabel: atom.id || spec.title,
        };
        const cur = host.firstElementChild as ImpFeed | null;
        if (cur && cur.tagName === 'IMP-FEED') {
          cur.config = cfg;
        } else {
          host.replaceChildren(createFeed(cfg));
        }
        break;
      }

      case 'table': {
        const rows = getFilteredRows(atom.source);
        const columns: Array<TableColumn<Record<string, unknown>>> = atom.columns.map((c) => ({
          key: c.key,
          label: c.label,
          numeric: Boolean(c.numeric),
          sortable: true,
          value: (row) => {
            const raw = evaluateBindingPath(c.path, {row, params, selected});
            return formatValue(raw, c.format, c.empty_label || '—');
          },
        }));
        const table = createTable<Record<string, unknown>>({
          columns,
          rows,
          getKey: (row, idx) => rowKeyOf(row, atom.row_key, idx),
          onRowClick: (row) => selectRow(row, atom.select_as, atom.row_key),
          emptyText: atom.empty_label,
        });
        host.replaceChildren(table);
        break;
      }

      case 'board': {
        const rows = getFilteredRows(atom.source);
        const lanes: BoardLane[] = atom.lanes.map((l) => ({
          id: l.id,
          label: l.label,
          tone: l.tone,
        }));
        const existingCards = Array.from(host.querySelectorAll<HTMLElement>('.imp-viewspec-board-card'));
        const renderBoard = () => {
          const board = createBoard<Record<string, unknown>>({
            lanes,
            items: rows,
            getLane: (row) =>
              String(evaluateBindingPath(atom.lane_path, {row, params, selected}) ?? lanes[0]?.id ?? ''),
            getKey: (row, idx) => rowKeyOf(row, atom.row_key, idx),
            emptyLaneText: atom.empty_lane_label || 'Empty',
            renderItem: (row, cardIdx) => {
              const rCtx: EvalContext = {row, params, selected};
              const card = mkEl('div', 'imp-viewspec-board-card');
              card.dataset.buildKey = `card:${rowKeyOf(row, atom.row_key, cardIdx)}`;
              if (isRowSelected(row, atom.row_key)) card.classList.add('is-selected');
              card.addEventListener('click', () => selectRow(row, atom.select_as, atom.row_key));
              card.appendChild(mkEl('div', 'imp-viewspec-board-card-title', formatValue(evaluateBindingPath(atom.card_title, rCtx), undefined, '(untitled)')));
              if (atom.card_meta) {
                card.appendChild(mkEl('div', 'imp-viewspec-board-card-meta', formatValue(evaluateBindingPath(atom.card_meta, rCtx), undefined, '—')));
              }

              if (atom.move_action && !tainted) {
                const curLane = String(evaluateBindingPath(atom.lane_path, rCtx) ?? '');
                const curIdx = lanes.findIndex((l) => l.id === curLane);
                const nextLane = curIdx >= 0 && curIdx + 1 < lanes.length ? lanes[curIdx + 1] : null;
                if (nextLane) {
                  const actionsBar = mkEl('div', 'imp-viewspec-board-actions');
                  actionsBar.appendChild(createButton({
                    label: `→ ${nextLane.label}`,
                    size: 'sm',
                    variant: 'ghost',
                    onClick: (ev) => {
                      ev.stopPropagation();
                      selected = row;
                      void executeViewAction(atom.move_action!, {status: nextLane.id});
                    },
                  }));
                  card.appendChild(actionsBar);
                }
              }
              return card;
            },
          });
          host.replaceChildren(board);
        };
        if (animate && existingCards.length > 0) {
          void animateConstructionFlip(existingCards, renderBoard);
        } else {
          renderBoard();
        }
        break;
      }

      case 'kv': {
        const targetObj = atom.source
          ? getFilteredRows(atom.source)[0] ?? null
          : selected;
        if (!targetObj) {
          host.replaceChildren(emptyCard(atom.title || 'Details', atom.empty_label || 'Select an item to inspect details.'));
          break;
        }
        const pairs: Array<[string, string]> = atom.fields.map((f) => [
          f.label,
          formatValue(evaluateBindingPath(f.path, {row: targetObj, params, selected: targetObj}), f.format, f.empty_label || '—'),
        ]);
        host.replaceChildren(createCard({title: atom.title || 'Details', body: createDetailKV(pairs), className: 'imp-viewspec-kv-card'}));
        break;
      }

      case 'button': {
        const action = spec.actions?.[atom.action_id];
        const disabled = !action || tainted || !can(action.capability, manifest);
        host.replaceChildren(createButton({
          label: atom.label,
          variant: atom.variant as ButtonVariant | undefined,
          icon: atom.icon as IconName | undefined,
          disabled,
          title: disabled && tainted ? 'Disabled on tainted (read-only) surface' : atom.label,
          onClick: () => void executeViewAction(atom.action_id, atom.args),
        }));
        break;
      }

      case 'confirm_gate': {
        const action = spec.actions?.[atom.action_id];
        const validOneWay = Boolean(action && isOneWayDoor(action.door));
        const disabled = !validOneWay || tainted || !can(action!.capability, manifest);
        host.replaceChildren(createButton({
          label: atom.trigger_label,
          variant: atom.tone === 'bad' ? 'danger' : 'outlined',
          disabled,
          title: disabled && tainted ? 'One-way actions blocked on tainted surface' : atom.title,
          onClick: () =>
            void executeViewAction(atom.action_id, undefined, {
              title: atom.title,
              summary: atom.summary,
              blast_radius: atom.blast_radius,
              confirm_label: atom.confirm_label,
              cancel_label: atom.cancel_label || 'Cancel',
              tone: atom.tone || 'warn',
            }),
        }));
        break;
      }

      default:
        break;
    }

    if (
      atom.kind === 'button' ||
      atom.kind === 'confirm_gate' ||
      atom.kind === 'filter_bar'
    ) {
      const ctrlStageKey = `${buildKey}:controls`;
      if (!stagedKeys.has(ctrlStageKey)) {
        stagedKeys.add(ctrlStageKey);
        const door =
          atom.kind === 'confirm_gate'
            ? 'one-way'
            : atom.kind === 'button'
              ? 'two-way'
              : undefined;
        void animateConstructionStage(host, 'controls', {
          delayMs: 36 + Math.min(idx, 4) * 18,
          door,
        });
      }
    } else if (sourceBacked && !hydratedAtomKeys.has(buildKey)) {
      hydratedAtomKeys.add(buildKey);
      const hadSkeleton = stagedKeys.has(`${buildKey}:skeleton`);
      void animateConstructionStage(host, 'live', {
        crossFade: hadSkeleton,
        delayMs: Math.min(idx, 5) * 16,
      });
    } else if (!host.dataset.buildStage) {
      host.dataset.buildStage = 'live';
    }
  }

  function renderAllAtoms(animate: boolean, skipAtom?: ViewAtom): void {
    if (destroyed) return;
    for (const {atom, host, buildKey, idx} of atomHosts) {
      if (skipAtom && atom === skipAtom) continue;
      renderAtom(atom, host, animate, buildKey, idx);
    }
  }

  const rawSourceSigs: Record<string, string> = {};
  let initialHydrated = false;

  function applySourceRows(name: string, raw: unknown): boolean {
    const rows = normalizeStoreRows(raw);
    const sig = JSON.stringify(rows);
    const changed = !hydratedSources.has(name) || sig !== rawSourceSigs[name];
    rawSourceSigs[name] = sig;
    rawSourceData[name] = rows;
    hydratedSources.add(name);
    return changed;
  }

  async function fetchOneSource(name: string, filter: StoreReadFilter): Promise<boolean> {
    try {
      if (filter.read) {
        return applySourceRows(name, await read(filter.read));
      }
      if (filter.rpc && (!tainted || Boolean(filter.rpc.endpoint))) {
        return applySourceRows(name, await fetchRpcSource(filter.rpc, tainted));
      }
    } catch {
      // Keep error fallback below.
    }
    return applySourceRows(name, []);
  }

  async function refresh(): Promise<void> {
    if (destroyed) return;
    const entries = Object.entries(spec.sources || {});
    const flags = await Promise.all(entries.map(([name, filter]) => fetchOneSource(name, filter)));
    const first = !initialHydrated;
    initialHydrated = true;
    if (first || flags.some(Boolean)) renderAllAtoms(first);
  }

  // Subscribe each StoreReadFilter to live Store SSE updates (0 LLM tokens),
  // and register optional poll timers for allowed RPC sources (cleaned up on destroy).
  for (const [name, filter] of Object.entries(spec.sources || {})) {
    if (filter.read) {
      const unsub = subscribe(filter.read, (raw) => {
        if (destroyed) return;
        if (applySourceRows(name, raw)) renderAllAtoms(false);
      });
      unsubs.push(unsub);
    } else if (
      filter.rpc?.poll_ms &&
      filter.rpc.poll_ms >= 1000 &&
      (!tainted || Boolean(filter.rpc.endpoint))
    ) {
      const timer = setInterval(() => {
        if (destroyed) return;
        void fetchOneSource(name, filter).then((changed) => {
          if (!destroyed && changed) renderAllAtoms(false);
        });
      }, filter.rpc.poll_ms);
      unsubs.push(() => clearInterval(timer));
    }
  }

  if (canSel) {
    const kinds = new Set(spec.atoms.map((a) => ('select_as' in a && a.select_as ? a.select_as.trim() : '')).filter(Boolean));
    unsubs.push(onSelect((sel: SelectionPayload) => {
      if (destroyed || sel.surfaceId === surfaceId || (kinds.size > 0 && !kinds.has(sel.kind) && sel.kind !== 'row')) return;
      const next = sel.id ? findRowByKey(sel.id) : null;
      if ((!sel.id && selected !== null) || (next && next !== selected)) {
        selected = next;
        renderAllAtoms(false);
      }
    }));
  }

  renderAllAtoms(false);
  void animateConstructionStage(root, 'shell');
  void refresh();

  return {
    refresh,
    destroy: () => {
      destroyed = true;
      for (const u of unsubs) {
        try {
          u();
        } catch {
          // ignore
        }
      }
      unsubs.length = 0;
    },
    getSelected: () => selected,
    getParams: () => ({...params}),
  };
}
