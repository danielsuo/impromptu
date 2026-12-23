// plugins/flywheel/ui/flywheel_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer for the Flywheel dashboard (`/?view=flywheel`).
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O,
// zero raw-HTML wipes, zero timers/frame scheduling, and zero forced sync layout reads.
// Zero cross-plugin imports: depends only on `@imp/core/{focus,format,reactive}` and `@imp/components/*`.

import { hasOpenOverlay } from '@imp/core/focus';
import { formatNumber, isSafeUrl } from '@imp/core/format';
import { signal } from '@imp/core/reactive';
import { defineButton } from '@imp/components/button';
import { defineIcon } from '@imp/components/icon';
import {
  type PageSearchItem,
  type PageSearchTag,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_search';
import { type AxisSpec, type ImpPlot, type PlotMark, definePlot } from '@imp/components/plot';
import { ImpPopover } from '@imp/components/popover';
import { defineStateCard } from '@imp/components/state_card';
import {
  FlywheelHealthRenderer,
  type FlywheelHealthData,
  type FlywheelHealthGateSummary,
  type FlywheelHealthHistoryPoint,
  type FlywheelHealthMetric,
  type FlywheelHealthSeverityCounts,
  type FlywheelHealthSuite,
  type FlywheelHealthViolation,
} from './flywheel_health_render.js';

export type {
  FlywheelHealthData,
  FlywheelHealthGateSummary,
  FlywheelHealthHistoryPoint,
  FlywheelHealthMetric,
  FlywheelHealthSeverityCounts,
  FlywheelHealthSuite,
  FlywheelHealthViolation,
};

export const IMP_FLYWHEEL_VIEW_TAG = 'imp-flywheel-view' as const;

let fwFilterPopSeq = 0;

function ensurePopoverDefined(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-popover')) {
    customElements.define('imp-popover', ImpPopover);
  }
}

/** Normalizes an executor or source/scope filter token to match backend `sanitize_filter_token`. */
export function normalizeFlywheelFacet(raw: unknown): string {
  if (typeof raw !== 'string') return 'all';
  const v = raw.trim().toLowerCase();
  return !v || v === 'all' || v === '*' ? 'all' : v;
}

/** Toggles a facet chip: re-selecting the active non-default value resets it to `'all'`. */
export function toggleFlywheelFacet(current: string, next: string): string {
  const cur = normalizeFlywheelFacet(current);
  const target = normalizeFlywheelFacet(next);
  return target === 'all' || target === cur ? 'all' : target;
}

export type FlywheelWindowId = '6h' | '24h' | '4d' | '7d';

export interface FlywheelExecutorInfo {
  readonly id: string;
  readonly label: string;
  readonly kind: string;
  readonly active_count: number;
  readonly landed_count: number;
  readonly changes_per_hr: number;
  readonly available: boolean;
  readonly updated_at_ms: number | null;
  readonly stale: boolean;
}

export interface FlywheelSourceInfo {
  readonly id: string;
  readonly label: string;
  readonly kind: string;
  readonly active_count: number;
  readonly landed_count: number;
}

export interface FlywheelStageSummary {
  readonly id: string;
  readonly label: string;
  readonly is_active: boolean;
  readonly count: number;
  readonly by_executor: Readonly<Record<string, number>>;
  readonly median_dwell_ms: number | null;
  readonly p90_dwell_ms: number | null;
  readonly oldest_age_ms: number | null;
  readonly oldest_item_id: string | null;
  readonly is_bottleneck: boolean;
}

export interface FlywheelPressureBucket {
  readonly ts_ms: number;
  readonly label: string;
  readonly by_stage: Readonly<Record<string, number>>;
  readonly by_executor?: Readonly<Record<string, Readonly<Record<string, number>>>>;
  readonly total: number;
}

export interface FlywheelThroughputBucket {
  readonly ts_ms: number;
  readonly label: string;
  readonly partial: boolean;
  readonly elapsed_fraction: number;
  readonly denom_hrs?: number;
  readonly total: number;
  readonly rate_per_hr: number;
  readonly rolling_avg_per_hr: number;
  readonly by_executor: Readonly<Record<string, number>>;
  readonly rate_by_executor?: Readonly<Record<string, number>>;
  readonly by_tier?: Readonly<Record<string, number>>;
}

export type FlywheelBlockerCategory = 'waiting' | 'dependency' | 'parked' | 'failure' | 'other';

export interface FlywheelItemBlocker {
  readonly category: FlywheelBlockerCategory;
  readonly label: string;
  readonly summary: string;
  readonly stage?: string | null;
  readonly target?: string | null;
  readonly dependency_count?: number;
  readonly circuit_open?: boolean;
}

export interface FlywheelQueueItem {
  readonly id: string;
  readonly title: string;
  readonly executor_id: string;
  readonly executor_label: string;
  readonly source_id: string;
  readonly source_label: string;
  readonly stage: string;
  readonly stage_label: string;
  readonly is_active: boolean;
  readonly raw_status: string;
  readonly priority: number;
  readonly stage_age_ms: number;
  readonly total_age_ms: number;
  readonly batch_tier: string;
  readonly change_ref: string | null;
  readonly url: string | null;
  readonly blocker?: FlywheelItemBlocker | null;
}

export interface FlywheelDashboardData {
  readonly window: FlywheelWindowId;
  readonly executor: string;
  readonly source: string;
  readonly now_ms: number;
  readonly compute_ms: number;
  readonly warming?: boolean;
  readonly truncated?: boolean;
  readonly executors: readonly FlywheelExecutorInfo[];
  readonly sources: readonly FlywheelSourceInfo[];
  readonly summary: {
    readonly pending_triage_count?: number;
    readonly active_wip: number;
    readonly queued: number;
    readonly todo_count: number;
    readonly blocked_count: number;
    readonly working: number;
    readonly in_review: number;
    readonly in_flight: number;
    readonly workers_active: number;
    readonly workers_max: number;
    readonly reviewers_active: number;
    readonly approved: number;
    readonly submitted: number;
    readonly promoting_refs: string | null;
    readonly landed_in_window: number;
    readonly landed_by_tier?: Readonly<Record<string, number>>;
    readonly landed_today: number;
    readonly landed_last_1h: number;
    readonly changes_per_hr: number;
    readonly rolling_changes_per_hr: number;
    readonly bottleneck_stage: string | null;
    readonly bottleneck_reason: string | null;
    readonly median_cycle_ms: number | null;
    readonly p90_cycle_ms: number | null;
  };
  readonly stages: readonly FlywheelStageSummary[];
  readonly pressure_series: {
    readonly bucket_ms: number;
    readonly buckets: readonly FlywheelPressureBucket[];
  };
  readonly throughput_series: {
    readonly bucket_ms: number;
    readonly buckets: readonly FlywheelThroughputBucket[];
  };
  readonly lane_health: {
    readonly submit_lane: {
      readonly state: string;
      readonly queued: number;
      readonly active: number;
      readonly active_prep?: FlywheelActivePrep | null;
    };
    readonly promote_lane: {
      readonly state: string;
      readonly promoting: number;
      readonly last_promoted_rev: number | null;
    };
    readonly merge_train?: FlywheelMergeTrainMetrics | null;
    readonly circuit_breaker: {
      readonly state: string;
      readonly parked_count: number;
      readonly circuit_open?: boolean;
      readonly external_pause_active?: boolean;
    };
  };
  readonly items_total?: number;
  readonly items_truncated?: boolean;
  readonly items: readonly FlywheelQueueItem[];
}

export interface FlywheelActivePrep {
  readonly batch_id?: number | string | null;
  readonly base_rev?: number | string | null;
  readonly phase?: string | null;
  readonly candidate_task_ids?: readonly string[];
  readonly started_at_ms?: number | null;
}

export interface FlywheelMergeTrainMetrics {
  readonly batches_assembled: number;
  readonly batches_submitted: number;
  readonly batches_promoted: number;
  readonly peeled_conflicts: number;
  readonly last_batch_id?: number | string | null;
  readonly last_prep_ms?: number | null;
  readonly last_verify_ms?: number | null;
  readonly last_submit_ms?: number | null;
  readonly last_promote_ms?: number | null;
  readonly last_overlap_ms?: number | null;
  readonly total_overlap_ms?: number | null;
}

export type FlywheelStageChipId = 'queued' | 'in_flight' | 'approved' | 'submitted' | 'landed';
export type FlywheelQueueTabId = 'active' | 'blocked' | 'landed' | 'all';

export interface FlywheelBadgeIndicator {
  readonly tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
  readonly count: number;
  readonly cap: number;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface FlywheelViewCallbacks {
  onFilterChange?: (patch: { window?: FlywheelWindowId; executor?: string; source?: string }) => void;
  onRefresh?: () => void;
  onRunHealth?: (suiteId?: string, force?: boolean) => void;
  onLoadFullHealth?: () => void;
  onNavigate?: (url: string) => void;
}

export interface FlywheelViewStatePatch {
  data?: FlywheelDashboardData | null;
  loading?: boolean;
  error?: string | null;
  healthData?: FlywheelHealthData | null;
  healthUnavailable?: boolean;
  healthError?: string | null;
  healthRunningSuite?: string | null;
  healthDetailLoading?: boolean;
  window?: FlywheelWindowId;
  executor?: string;
  source?: string;
}

function formatDur(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return '—';
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  const remM = m % 60;
  if (h < 24) return remM > 0 ? `${h}h ${remM}m` : `${h}h`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}

function formatRate(v: number): string {
  if (!Number.isFinite(v)) return '0';
  return v >= 10 ? String(Math.round(v)) : String(Math.round(v * 10) / 10);
}

function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (className) n.className = className;
  if (text !== undefined) n.textContent = text;
  return n;
}

const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;
/** Default visible row cap for the Flywheel queue list before "Show all". */
export const FLYWHEEL_QUEUE_PAGE_SIZE = 25;
const QUEUE_PAGE_SIZE = FLYWHEEL_QUEUE_PAGE_SIZE;

const DIRTY_STATUS = 1;
const DIRTY_LOADING = 2;
const DIRTY_PLOTS = 4;
const DIRTY_TABLES = 8;
const DIRTY_QUEUE = 16;
const DIRTY_HEALTH = 32;
const DIRTY_ALL =
  DIRTY_STATUS | DIRTY_LOADING | DIRTY_PLOTS | DIRTY_TABLES | DIRTY_QUEUE | DIRTY_HEALTH;

const STAGE_CHIP_LABELS: Readonly<Record<FlywheelStageChipId, string>> = Object.freeze({
  queued: 'Queued',
  in_flight: 'In Flight',
  approved: 'Approved',
  submitted: 'Promoting',
  landed: 'Landed',
});
const FLYWHEEL_STAGE_IDS: readonly FlywheelStageChipId[] = Object.freeze([
  'queued', 'in_flight', 'approved', 'submitted', 'landed',
]);
/** Declared `#<tag>` facets surfaced by `flywheel.dashboard` in omnibox `#` and `?` search. */
export const FLYWHEEL_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'queued', description: 'Queued stage items', icon: 'inbox', alwaysShow: true },
  { tag: 'in_flight', description: 'Working or in-review items', icon: 'bot', alwaysShow: true },
  { tag: 'approved', description: 'Approved awaiting submit', icon: 'check', alwaysShow: true },
  { tag: 'submitted', description: 'Submitted & promoting', icon: 'arrow-up', alwaysShow: true },
  { tag: 'landed', description: 'Landed in active window', icon: 'check-circle', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked queue items', icon: 'alert-triangle', alwaysShow: true },
]);
const PRESSURE_STAGE_DEFS: readonly {
  readonly key: string;
  readonly label: string;
  readonly tone: 'muted' | 'accent' | 'info' | 'warn' | 'ok';
}[] = Object.freeze([
  { key: 'queued', label: 'Queued', tone: 'muted' },
  { key: 'working', label: 'Working', tone: 'accent' },
  { key: 'in_review', label: 'In Review', tone: 'info' },
  { key: 'approved', label: 'Approved', tone: 'warn' },
  { key: 'submitted', label: 'Promoting', tone: 'ok' },
]);
const EXEC_TONES: readonly ('accent' | 'info' | 'ok' | 'muted')[] = Object.freeze([
  'accent',
  'info',
  'ok',
  'muted',
]);
const FLYWHEEL_WINDOWS: readonly FlywheelWindowId[] = ['6h', '24h', '4d', '7d'];
const FLYWHEEL_WINDOW_MS: Readonly<Record<FlywheelWindowId, number>> = Object.freeze({
  '6h': 6 * HOUR_MS,
  '24h': 24 * HOUR_MS,
  '4d': 4 * DAY_MS,
  '7d': 7 * DAY_MS,
});
const NICE_AXIS_STEPS: readonly number[] = [1, 1.5, 2, 3, 4, 5, 6, 8, 10];
const timeTickFmtCache = new Map<string, Intl.DateTimeFormat>();

function getTimeTickFmt(
  mode: 'hms' | 'hm' | 'md' | 'mdhm' | 'my' | 'parts',
  tz: string,
  locale?: string,
): Intl.DateTimeFormat {
  const timeZone = !tz || tz === 'local' ? undefined : tz === 'utc' ? 'UTC' : tz;
  const key = `${locale ?? ''}|${timeZone ?? ''}|${mode}`;
  const hit = timeTickFmtCache.get(key);
  if (hit) return hit;
  const opts: Intl.DateTimeFormatOptions =
    mode === 'hms'
      ? { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' }
      : mode === 'hm' || mode === 'parts'
        ? { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }
        : mode === 'md'
          ? { month: 'short', day: 'numeric' }
          : mode === 'mdhm'
            ? { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }
            : { month: 'short', year: '2-digit' };
  if (timeZone !== undefined) opts.timeZone = timeZone;
  let fmt: Intl.DateTimeFormat;
  try {
    fmt = new Intl.DateTimeFormat(locale, opts);
  } catch {
    delete opts.timeZone;
    fmt = new Intl.DateTimeFormat(locale, opts);
  }
  if (timeTickFmtCache.size >= 64) timeTickFmtCache.clear();
  timeTickFmtCache.set(key, fmt);
  return fmt;
}

function isMidnightInTz(date: Date, tz: string): boolean {
  const parts = getTimeTickFmt('parts', tz, 'en-US').formatToParts(date);
  let h = '';
  let m = '';
  for (const pt of parts) {
    if (pt.type === 'hour') h = pt.value;
    else if (pt.type === 'minute') m = pt.value;
  }
  return (h === '00' || h === '24') && m === '00';
}

/** Formats concise, unambiguous time-axis tick labels across short, 24h, 4d, 7d, and zoomed spans. */
export function formatFlywheelTimeTick(
  ms: number,
  spanMs: number,
  tz = 'local',
  locale?: string,
): string {
  if (!Number.isFinite(ms)) return '';
  const span = Number.isFinite(spanMs) ? Math.abs(spanMs) : 0;
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '';
  if (span <= 10 * 60_000) return getTimeTickFmt('hms', tz, locale).format(date);
  if (span <= 36 * HOUR_MS) {
    if (span > 12 * HOUR_MS && isMidnightInTz(date, tz)) {
      return getTimeTickFmt('md', tz, locale).format(date);
    }
    return getTimeTickFmt('hm', tz, locale).format(date);
  }
  if (span < 3 * DAY_MS) {
    return isMidnightInTz(date, tz)
      ? getTimeTickFmt('md', tz, locale).format(date)
      : getTimeTickFmt('mdhm', tz, locale).format(date);
  }
  if (span <= 180 * DAY_MS) {
    return isMidnightInTz(date, tz) ? getTimeTickFmt('md', tz, locale).format(date) : '';
  }
  return getTimeTickFmt('my', tz, locale).format(date);
}

/** Formats integer-only Y-axis tick labels for discrete item counts (empty string hides fractional ticks). */
export function formatFlywheelCountTick(v: number): string {
  if (!Number.isFinite(v) || Math.abs(v - Math.round(v)) > 1e-9) return '';
  return formatNumber(Math.round(v), { maxDecimals: 0 });
}

/** Formats clean numeric Y-axis tick labels for throughput rates (unit carried on axis label & tooltip). */
export function formatFlywheelRateTick(v: number): string {
  if (!Number.isFinite(v)) return '';
  return formatNumber(v, { maxDecimals: Math.abs(v) >= 10 ? 0 : 1 });
}

/** Computes a zero-anchored, nicely rounded `[0, max]` Y domain (never negative on all-zero series). */
export function computeFlywheelYDomain(
  maxVal: number,
  kind: 'count' | 'rate',
): readonly [number, number] {
  if (!Number.isFinite(maxVal) || maxVal <= 0) return [0, 4];
  if (kind === 'count' && maxVal < 4) return [0, 4];
  const target = maxVal * 1.02;
  if (kind === 'rate' && target <= 1) return [0, 1];
  const exp = Math.floor(Math.log10(target));
  const base = 10 ** exp;
  const norm = target / base;
  const step = NICE_AXIS_STEPS.find((s) => s >= norm - 1e-9) ?? 10;
  const raw = Number((step * base).toPrecision(12));
  const hi = kind === 'count' ? Math.max(4, Math.ceil(raw)) : Math.max(1, raw);
  return [0, hi];
}

/** Computes one shared, finite `[startMs, endMs]` X domain aligning both synced Flywheel plots. */
export function computeFlywheelXDomain(
  data: Pick<FlywheelDashboardData, 'window' | 'now_ms' | 'pressure_series' | 'throughput_series'>,
): readonly [number, number] {
  const pBms = Number.isFinite(data.pressure_series.bucket_ms) && data.pressure_series.bucket_ms > 0
    ? data.pressure_series.bucket_ms
    : HOUR_MS;
  const tBms = Number.isFinite(data.throughput_series.bucket_ms) && data.throughput_series.bucket_ms > 0
    ? data.throughput_series.bucket_ms
    : HOUR_MS;
  let minStart = Infinity;
  let maxStart = -Infinity;
  let maxEnd = -Infinity;
  let refBms = HOUR_MS;
  for (const b of data.pressure_series.buckets) {
    if (!Number.isFinite(b.ts_ms)) continue;
    if (b.ts_ms < minStart) minStart = b.ts_ms;
    if (b.ts_ms > maxStart) maxStart = b.ts_ms;
    if (b.ts_ms + pBms > maxEnd) maxEnd = b.ts_ms + pBms;
    refBms = pBms;
  }
  for (const b of data.throughput_series.buckets) {
    if (!Number.isFinite(b.ts_ms)) continue;
    if (b.ts_ms < minStart) minStart = b.ts_ms;
    if (b.ts_ms > maxStart) maxStart = b.ts_ms;
    if (b.ts_ms + tBms > maxEnd) maxEnd = b.ts_ms + tBms;
    refBms = Math.max(refBms, tBms);
  }
  if (!Number.isFinite(minStart) || !Number.isFinite(maxEnd)) {
    const end = Number.isFinite(data.now_ms) ? data.now_ms : Date.now();
    return [end - FLYWHEEL_WINDOW_MS[data.window], end];
  }
  if (minStart === maxStart) {
    const pad = Math.max(60_000, refBms);
    return [minStart - pad * 0.5, Math.max(maxEnd, minStart + pad) + pad * 0.5];
  }
  return [minStart, maxEnd > minStart ? maxEnd : minStart + Math.max(60_000, refBms)];
}

/** Returns true when `bottleneck_stage` denotes a real bottleneck (excludes null, empty, and `'none'`). */
export function hasFlywheelBottleneck(stage: string | null | undefined): boolean {
  return typeof stage === 'string' && stage.length > 0 && stage !== 'none';
}

/** Tidies server bottleneck copy (`item(s)` pluralization and `>=60m` oldest durations). */
export function formatBottleneckReason(raw: string): string {
  return raw
    .replace(/\b(\d+)\s+item\(s\)/g, (_m, n: string) => `${n} ${n === '1' ? 'item' : 'items'}`)
    .replace(/\boldest\s+(\d+)m\b/g, (m, mins: string) => {
      const n = Number(mins);
      return Number.isFinite(n) && n >= 60 ? `oldest ${formatDur(n * 60_000)}` : m;
    });
}

function setText(node: Node, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}

function setAttr(node: Element, name: string, val: string): void {
  if (node.getAttribute(name) !== val) node.setAttribute(name, val);
}

function setTitle(node: HTMLElement, val: string): void {
  if (node.title !== val) node.title = val;
}

function setDataAttr(node: HTMLElement, key: string, val: string | null): void {
  if (val === null) {
    if (key in node.dataset) delete node.dataset[key];
  } else if (node.dataset[key] !== val) {
    node.dataset[key] = val;
  }
}

function syncChildren(parent: HTMLElement, next: readonly HTMLElement[]): void {
  const cur = parent.children;
  if (cur.length === next.length) {
    let same = true;
    for (let i = 0; i < next.length; i++) {
      if (cur[i] !== next[i]) {
        same = false;
        break;
      }
    }
    if (same) return;
  }
  const keep = new Set<Element>(next);
  for (let i = cur.length - 1; i >= 0; i--) {
    const ch = cur[i]!;
    if (!keep.has(ch)) ch.remove();
  }
  for (let i = 0; i < next.length; i++) {
    const want = next[i]!;
    const at = parent.children[i] ?? null;
    if (at !== want) parent.insertBefore(want, at);
  }
}

function matchesStageChip(item: FlywheelQueueItem, chip: FlywheelStageChipId): boolean {
  if (chip === 'in_flight') return item.stage === 'working' || item.stage === 'in_review';
  return item.stage === chip;
}

/** Collects canonical lowercase `#` search tags for a Flywheel queue item. */
export function collectFlywheelItemSearchTags(item: FlywheelQueueItem): readonly string[] {
  const out = new Set<string>();
  for (const chip of FLYWHEEL_STAGE_IDS) {
    if (matchesStageChip(item, chip)) out.add(chip);
  }
  if (isBlockedItem(item)) out.add('blocked');
  const ex = item.executor_id ? sanitizeNodeSearchTag(`executor:${item.executor_id}`) : null;
  if (ex) out.add(ex);
  const src = item.source_id ? sanitizeNodeSearchTag(`source:${item.source_id}`) : null;
  if (src) out.add(src);
  return [...out];
}

function matchesFlywheelSearchText(item: FlywheelQueueItem, q: string): boolean {
  const needle = q.toLowerCase();
  return (
    item.title.toLowerCase().includes(needle)
    || item.id.toLowerCase().includes(needle)
    || item.stage_label.toLowerCase().includes(needle)
    || item.executor_label.toLowerCase().includes(needle)
    || item.source_label.toLowerCase().includes(needle)
    || (item.change_ref?.toLowerCase().includes(needle) ?? false)
  );
}

/** Formats an aggregate blocked-task count with an explicit noun (`1 task blocked`, `3 tasks blocked`). */
export function formatFlywheelTasksBlocked(count: number): string {
  const n = Math.max(0, Math.floor(Number.isFinite(count) ? count : 0));
  return n === 1 ? '1 task blocked' : `${n} tasks blocked`;
}

/** Formats the Flywheel blocked queue tab label with an explicit task noun. */
export function formatFlywheelBlockedTabLabel(count: number): string {
  const n = Math.max(0, Math.floor(Number.isFinite(count) ? count : 0));
  return `Blocked tasks (${n})`;
}

/** Resolves the concise category label, tone, and 1-line blocker reason for a Flywheel queue row. */
export function resolveFlywheelItemBlocker(
  item: FlywheelQueueItem,
): { readonly category: FlywheelBlockerCategory; readonly label: string; readonly summary: string; readonly tone: 'danger' | 'warn' | 'info' | null } | null {
  if (!item.is_active) return null;
  const b = item.blocker;
  if (b && b.summary.trim().length > 0) {
    const tone = b.category === 'failure'
      ? 'danger'
      : b.category === 'waiting'
        ? 'warn'
        : b.category === 'dependency'
          ? 'info'
          : b.category === 'parked'
            ? null
            : 'danger';
    return { category: b.category, label: b.label.trim() || 'Blocked', summary: b.summary.trim(), tone };
  }
  if (item.raw_status === 'awaiting_trust') {
    return { category: 'waiting', label: 'Waiting', summary: 'Waiting on owner: trust approval needed', tone: 'warn' };
  }
  if (isBlockedItem(item)) {
    return { category: 'other', label: 'Blocked', summary: 'Blocked — no reason recorded', tone: 'danger' };
  }
  return null;
}

function isBlockedItem(item: FlywheelQueueItem): boolean {
  return item.is_active && (item.raw_status === 'blocked' || item.raw_status === 'awaiting_trust');
}

function isPlainLeftClick(ev: MouseEvent): boolean {
  return ev.button === 0 && !ev.metaKey && !ev.ctrlKey && !ev.shiftKey && !ev.altKey;
}

interface StatusTileRefs {
  readonly id: FlywheelStageChipId;
  readonly btn: HTMLButtonElement;
  readonly label: HTMLElement;
  readonly scope: HTMLElement | null;
  readonly value: HTMLElement;
  readonly sub: HTMLElement;
}

interface LaneRowRefs {
  readonly row: HTMLElement;
  readonly name: HTMLElement;
  readonly chip: HTMLElement;
}

interface StageRowRefs {
  readonly row: HTMLElement;
  readonly icon: HTMLElement;
  readonly name: HTMLElement;
  readonly flag: HTMLElement;
  readonly count: HTMLElement;
  readonly p50: HTMLElement;
  readonly p90: HTMLElement;
  readonly oldest: HTMLElement;
  readonly execs: HTMLElement;
}

interface ExecRowRefs {
  readonly row: HTMLElement;
  readonly name: HTMLElement;
  readonly badge: HTMLElement;
  readonly wip: HTMLElement;
  readonly landed: HTMLElement;
  readonly rate: HTMLElement;
}

function collectPressureExecIds(
  d: Pick<FlywheelDashboardData, 'executor' | 'executors' | 'pressure_series'>,
): string[] {
  const ids: string[] = [];
  for (const ex of d.executors) {
    if ((d.executor === 'all' || d.executor === ex.id) && !ids.includes(ex.id)) {
      ids.push(ex.id);
    }
  }
  for (const b of d.pressure_series.buckets) {
    for (const eid of Object.keys(b.by_executor ?? {})) {
      if ((d.executor === 'all' || d.executor === eid) && !ids.includes(eid)) {
        ids.push(eid);
      }
    }
  }
  return ids;
}

function collectThroughputExecIds(
  d: Pick<FlywheelDashboardData, 'executor' | 'executors' | 'throughput_series'>,
): string[] {
  const ids: string[] = [];
  if (d.executor !== 'all') {
    ids.push(d.executor);
    return ids;
  }
  for (const ex of d.executors) {
    if (!ids.includes(ex.id)) ids.push(ex.id);
  }
  for (const b of d.throughput_series.buckets) {
    for (const eid of Object.keys(b.by_executor ?? {})) {
      if (!ids.includes(eid)) ids.push(eid);
    }
  }
  return ids;
}

function sumPressureExecBucket(b: FlywheelPressureBucket, eid: string): number {
  const stages = b.by_executor?.[eid];
  if (!stages || typeof stages !== 'object') return 0;
  let sum = 0;
  for (const v of Object.values(stages)) {
    if (typeof v === 'number' && Number.isFinite(v) && v > 0) sum += v;
  }
  return sum;
}

function computeBucketExecRate(b: FlywheelThroughputBucket, eid: string, bHrs: number): number {
  const serverRate = b.rate_by_executor?.[eid];
  if (typeof serverRate === 'number' && Number.isFinite(serverRate)) {
    return Math.max(0, serverRate);
  }
  const cnt = b.by_executor[eid] ?? 0;
  const hrs = b.denom_hrs ?? (b.partial ? Math.max(1 / 60, b.elapsed_fraction * bHrs) : bHrs);
  return Number.isFinite(cnt) && hrs > 0 ? Math.max(0, Math.round((cnt / hrs) * 100) / 100) : 0;
}

/** Compact deterministic signature of the rendered queueing-pressure plot series. */
export function computePressureSeriesSig(
  d: Pick<FlywheelDashboardData, 'window' | 'executor' | 'executors' | 'pressure_series'>,
  mode: 'stage' | 'executor',
  xDomain: readonly [number, number],
): string {
  const buckets = d.pressure_series.buckets;
  const pBms =
    Number.isFinite(d.pressure_series.bucket_ms) && d.pressure_series.bucket_ms > 0
      ? d.pressure_series.bucket_ms
      : HOUR_MS;
  let sig = `${d.window}|${mode}|${xDomain[0]}|${xDomain[1]}|${pBms}|${buckets.length}`;
  if (buckets.length === 0) return sig;
  if (mode === 'executor') {
    const execIds = collectPressureExecIds(d);
    for (const eid of execIds) {
      const lbl = d.executors.find((e) => e.id === eid)?.label ?? eid;
      sig += `|${eid}=${lbl}`;
    }
    for (const b of buckets) {
      sig += `;${b.ts_ms}`;
      for (const eid of execIds) sig += `,${sumPressureExecBucket(b, eid)}`;
    }
    return sig;
  }
  for (const b of buckets) {
    const bs = b.by_stage;
    sig += `;${b.ts_ms},${bs['queued'] ?? 0},${bs['working'] ?? 0},${bs['in_review'] ?? 0},${bs['approved'] ?? 0},${bs['submitted'] ?? 0}`;
  }
  return sig;
}

/** Compact deterministic signature of the rendered landing-throughput plot series. */
export function computeThroughputSeriesSig(
  d: Pick<FlywheelDashboardData, 'window' | 'executor' | 'executors' | 'throughput_series'>,
  xDomain: readonly [number, number],
): string {
  const buckets = d.throughput_series.buckets;
  const tBms =
    Number.isFinite(d.throughput_series.bucket_ms) && d.throughput_series.bucket_ms > 0
      ? d.throughput_series.bucket_ms
      : HOUR_MS;
  let sig = `${d.window}|${d.executor}|${xDomain[0]}|${xDomain[1]}|${tBms}|${buckets.length}`;
  if (buckets.length === 0) return sig;
  const bHrs = Math.max(1 / 60, tBms / HOUR_MS);
  const execIds = collectThroughputExecIds(d);
  for (const eid of execIds) {
    const lbl = d.executors.find((e) => e.id === eid)?.label ?? eid;
    sig += `|${eid}=${lbl}`;
  }
  for (const b of buckets) {
    const rv =
      Number.isFinite(b.rolling_avg_per_hr) && b.rolling_avg_per_hr > 0 ? b.rolling_avg_per_hr : 0;
    sig += `;${b.ts_ms},${rv}`;
    for (const eid of execIds) sig += `,${computeBucketExecRate(b, eid, bHrs)}`;
  }
  return sig;
}

interface ItemRowRefs {
  readonly row: HTMLElement;
  readonly isLink: boolean;
  readonly title: HTMLElement;
  readonly chip: HTMLElement;
  readonly age: HTMLElement;
  readonly blocker: HTMLElement;
  readonly prio: HTMLElement;
  readonly meta: HTMLElement;
}

export class ImpFlywheelView extends HTMLElement {
  private _scroll: HTMLElement | null = null;
  private _wrap: HTMLElement | null = null;
  private _stateCard: HTMLElement | null = null;
  private _dashboardRoot: HTMLElement | null = null;
  private _liveNote: HTMLElement | null = null;
  private _statusTiles: StatusTileRefs[] = [];
  private _statusReadout: HTMLElement | null = null;
  private _statusReadoutText: HTMLElement | null = null;
  private _statusClearBtn: HTMLButtonElement | null = null;
  private _pulseCard: HTMLElement | null = null;
  private _bBar: HTMLElement | null = null;
  private _bIcon: HTMLElement | null = null;
  private _bText: HTMLElement | null = null;
  private _bMeta: HTMLElement | null = null;
  private _staleErr: HTMLElement | null = null;
  private _laneRows: HTMLElement | null = null;
  private _laneIdle: HTMLElement | null = null;
  private _laneRefs = new Map<string, LaneRowRefs>();
  private _winSection: HTMLElement | null = null;
  private _winBadge: HTMLElement | null = null;
  private _winCycle: HTMLElement | null = null;
  private _winTrain: LaneRowRefs | null = null;
  private _winStatus: HTMLElement | null = null;
  private _winScopeNote: HTMLElement | null = null;
  private _winBtns = new Map<FlywheelWindowId, HTMLButtonElement>();
  private _filterToggle: HTMLButtonElement | null = null;
  private _filterToggleCount: HTMLElement | null = null;
  private _filterToggleDot: HTMLElement | null = null;
  private _filterClearInline: HTMLButtonElement | null = null;
  private _filterClearBtn: HTMLButtonElement | null = null;
  private _filterPopover: ImpPopover | null = null;
  private _execSection: HTMLElement | null = null;
  private _execGroup: HTMLElement | null = null;
  private _execBtns = new Map<string, HTMLButtonElement>();
  private _srcSection: HTMLElement | null = null;
  private _srcGroup: HTMLElement | null = null;
  private _srcBtns = new Map<string, HTMLButtonElement>();
  private _refreshBtn: HTMLElement | null = null;
  private _pHeadMeta: HTMLElement | null = null;
  private _pModeBtns = new Map<'stage' | 'executor', HTMLButtonElement>();
  private _pPlot: ImpPlot | null = null;
  private _pFootStrip: HTMLElement | null = null;
  private _tHeadMeta: HTMLElement | null = null;
  private _tPlot: ImpPlot | null = null;
  private _tTierStrip: HTMLElement | null = null;
  private _funnelMeta: HTMLElement | null = null;
  private _funnelGrid: HTMLElement | null = null;
  private _stageRefs = new Map<string, StageRowRefs>();
  private _execMeta: HTMLElement | null = null;
  private _execColHead: HTMLElement | null = null;
  private _execList: HTMLElement | null = null;
  private _execEmpty: HTMLElement | null = null;
  private _execRefs = new Map<string, ExecRowRefs>();
  private _sourcesStrip: HTMLElement | null = null;
  private _healthCard: HTMLElement | null = null;
  private _itemsScope: HTMLElement | null = null;
  private _itemsStageBtn: HTMLButtonElement | null = null;
  private _itemsTabBtns = new Map<FlywheelQueueTabId, HTMLButtonElement>();
  private _itemsList: HTMLElement | null = null;
  private _itemsEmpty: HTMLElement | null = null;
  private _itemRefs = new Map<string, ItemRowRefs>();
  private _itemsFoot: HTMLElement | null = null;
  private _itemsFootMeta: HTMLElement | null = null;
  private _itemsMoreBtn: HTMLButtonElement | null = null;
  private _data: FlywheelDashboardData | null = null;
  private _dirty = DIRTY_ALL;
  private _lastPlotWindow: FlywheelWindowId | null = null;
  private _lastPressureSig = '';
  private _lastThroughputSig = '';
  private _loading = true;
  private _error: string | null = null;
  private _healthRenderer = new FlywheelHealthRenderer();
  private _healthData: FlywheelHealthData | null = null;
  private _healthUnavailable = false;
  private _healthError: string | null = null;
  private _healthRunningSuite: string | null = null;
  private _healthDetailLoading = false;
  private _window: FlywheelWindowId = '24h';
  private _executor = 'all';
  private _source = 'all';
  private _selectedStage: FlywheelStageChipId | null = null;
  private _queueTab: FlywheelQueueTabId = 'active';
  private _searchText = '';
  private _itemsShowAll = false;
  private _pressureMode: 'stage' | 'executor' = 'stage';
  private readonly _searchVersion = signal(0);
  private readonly _searchFilter = signal('');
  private readonly _searchActive = signal(false);
  private _disposeSearch: (() => void) | null = null;
  private _onFilterChange: ((patch: { window?: FlywheelWindowId; executor?: string; source?: string }) => void) | null = null;
  private _onRefresh: (() => void) | null = null;
  private _onRunHealth: ((suiteId?: string, force?: boolean) => void) | null = null;
  private _onLoadFullHealth: (() => void) | null = null;
  private _onNavigate: ((url: string) => void) | null = null;

  connectedCallback(): void {
    defineIcon();
    defineButton();
    definePlot();
    ensurePopoverDefined();
    defineStateCard();
    if (!this._scroll) {
      const doc = this.ownerDocument;
      this._scroll = el(doc, 'div', 'fw-scroll');
      this._wrap = el(doc, 'div', 'fw-wrap');
      this._scroll.append(this._wrap);
      this.replaceChildren(this._scroll);
    }
    this._disposeSearch?.();
    this._disposeSearch = registerPageSearch(this, {
      id: 'flywheel.dashboard',
      label: 'Search Flywheel',
      placeholder: 'Search flywheel or #tag\u2026',
      version: this._searchVersion,
      filterActive: this._searchActive,
      getTags: () => FLYWHEEL_SEARCH_TAGS,
      getFilter: () => this._searchFilter.value,
      applyFilter: (q) => this._applySearchFilter(q),
      clearFilter: () => this._applySearchFilter(''),
      getItems: () => this._buildSearchItems(),
    });
    this._dirty = DIRTY_ALL;
    this._render();
  }

  connectedMoveCallback(): void {
    // Preserve mounted DOM and filter popover state across moveBefore().
  }

  disconnectedCallback(): void {
    this._disposeSearch?.();
    this._disposeSearch = null;
    this.closeFilters();
  }

  private _formatSearchFilter(): string {
    const parts: string[] = [];
    if (this._selectedStage) parts.push(`#${this._selectedStage}`);
    else if (this._queueTab === 'blocked') parts.push('#blocked');
    else if (this._queueTab === 'landed') parts.push('#landed');
    if (this._executor !== 'all') {
      const ex = sanitizeNodeSearchTag(`executor:${this._executor}`);
      if (ex) parts.push(`#${ex}`);
    }
    if (this._source !== 'all') {
      const src = sanitizeNodeSearchTag(`source:${this._source}`);
      if (src) parts.push(`#${src}`);
    }
    if (this._searchText) parts.push(this._searchText);
    return parts.join(' ');
  }

  private _syncSearchState(): void {
    const q = this._formatSearchFilter();
    const active = q.length > 0 || this._executor !== 'all' || this._source !== 'all';
    if (this._searchFilter.peek() !== q) this._searchFilter.value = q;
    if (this._searchActive.peek() !== active) this._searchActive.value = active;
    this._searchVersion.value = this._searchVersion.peek() + 1;
  }

  private _applySearchFilter(raw: string): void {
    const { tags, rest } = splitSearchTagTokens(raw);
    let nextStage: FlywheelStageChipId | null = null;
    let nextTab: FlywheelQueueTabId = 'active';
    let nextExec = 'all';
    let nextSrc = 'all';
    const d = this._data;
    for (const t of tags) {
      if ((FLYWHEEL_STAGE_IDS as readonly string[]).includes(t)) {
        nextStage = t as FlywheelStageChipId;
        nextTab = 'active';
      } else if (t === 'blocked') {
        nextStage = null;
        nextTab = 'blocked';
      } else if (t.startsWith('executor:')) {
        const val = t.slice('executor:'.length);
        const hit = d?.executors.find((e) => e.id.toLowerCase() === val);
        nextExec = normalizeFlywheelFacet(hit?.id ?? val);
      } else if (t.startsWith('source:')) {
        const val = t.slice('source:'.length);
        const hit = d?.sources.find((s) => s.id.toLowerCase() === val);
        nextSrc = normalizeFlywheelFacet(hit?.id ?? val);
      }
    }
    const facetChanged = nextExec !== this._executor || nextSrc !== this._source;
    this._selectedStage = nextStage;
    this._queueTab = nextTab;
    this._searchText = rest.trim();
    this._executor = nextExec;
    this._source = nextSrc;
    this._itemsShowAll = false;
    this._markAndRender(DIRTY_STATUS | DIRTY_QUEUE);
    if (!this.isConnected) this._syncSearchState();
    if (facetChanged) this._onFilterChange?.({ executor: nextExec, source: nextSrc });
  }

  private _buildSearchItems(): readonly PageSearchItem[] {
    const d = this._data;
    if (!d) return [];
    const out: PageSearchItem[] = [];
    for (const tile of this._statusTiles) {
      out.push({
        id: `flywheel:stage:${tile.id}`,
        label: STAGE_CHIP_LABELS[tile.id],
        description: [tile.value.textContent?.trim(), tile.sub.textContent?.trim()].filter(Boolean).join(' \u00b7 '),
        category: 'Pipeline Status',
        icon: 'pinwheel',
        resolveTarget: () => tile.btn,
      });
    }
    for (const it of d.items.slice(0, 200)) {
      if (this._searchText && !matchesFlywheelSearchText(it, this._searchText)) continue;
      out.push({
        id: `flywheel:item:${it.id}`,
        label: it.title || it.id,
        description: [it.id, it.executor_label, it.change_ref ?? ''].filter(Boolean).join(' \u00b7 '),
        category: 'Queue',
        icon: isBlockedItem(it) ? 'alert-triangle' : 'pinwheel',
        badge: isBlockedItem(it) ? 'Blocked' : it.stage_label,
        keywords: [it.id, it.executor_id, it.source_id, it.stage, ...(it.change_ref ? [it.change_ref] : [])],
        tags: collectFlywheelItemSearchTags(it),
        resolveTarget: () => {
          const cur = this._itemRefs.get(it.id)?.row;
          if (cur?.isConnected) return cur;
          this._selectedStage = null;
          this._queueTab = 'all';
          this._itemsShowAll = true;
          this._markAndRender(DIRTY_STATUS | DIRTY_QUEUE);
          return this._itemRefs.get(it.id)?.row ?? this._itemsList;
        },
      });
    }
    return out;
  }

  /** Closes the anchored Flywheel filter popover if currently open. */
  closeFilters(): void {
    if (this._filterPopover?.open) {
      this._filterPopover.hide();
    }
  }

  setCallbacks(cbs: FlywheelViewCallbacks): void {
    this._onFilterChange = cbs.onFilterChange ?? null;
    this._onRefresh = cbs.onRefresh ?? null;
    this._onRunHealth = cbs.onRunHealth ?? null;
    this._onLoadFullHealth = cbs.onLoadFullHealth ?? null;
    this._onNavigate = cbs.onNavigate ?? null;
  }

  setState(next: FlywheelViewStatePatch): void {
    let dirty = 0;
    if (next.data !== undefined && next.data !== this._data) {
      const prev = this._data;
      this._data = next.data;
      if (!prev || !next.data) {
        dirty |= DIRTY_ALL;
      } else {
        dirty |= DIRTY_STATUS | DIRTY_PLOTS | DIRTY_TABLES | DIRTY_QUEUE;
        if (
          this._healthData &&
          this._healthData.suites.length > 0 &&
          (Math.floor(prev.now_ms / 60_000) !== Math.floor(next.data.now_ms / 60_000) ||
            prev.lane_health.promote_lane.last_promoted_rev !==
              next.data.lane_health.promote_lane.last_promoted_rev)
        ) {
          dirty |= DIRTY_HEALTH;
        }
      }
    }
    if (next.loading !== undefined && next.loading !== this._loading) {
      this._loading = next.loading;
      dirty |= DIRTY_LOADING;
    }
    if (next.error !== undefined && next.error !== this._error) {
      this._error = next.error;
      dirty |= DIRTY_STATUS;
    }
    if (next.healthData !== undefined && next.healthData !== this._healthData) {
      this._healthData = next.healthData;
      dirty |= DIRTY_HEALTH;
    }
    if (next.healthUnavailable !== undefined && next.healthUnavailable !== this._healthUnavailable) {
      this._healthUnavailable = next.healthUnavailable;
      dirty |= DIRTY_HEALTH;
    }
    if (next.healthError !== undefined && next.healthError !== this._healthError) {
      this._healthError = next.healthError;
      dirty |= DIRTY_HEALTH;
    }
    if (
      next.healthRunningSuite !== undefined &&
      next.healthRunningSuite !== this._healthRunningSuite
    ) {
      this._healthRunningSuite = next.healthRunningSuite;
      dirty |= DIRTY_HEALTH;
    }
    if (
      next.healthDetailLoading !== undefined &&
      next.healthDetailLoading !== this._healthDetailLoading
    ) {
      this._healthDetailLoading = next.healthDetailLoading;
      dirty |= DIRTY_HEALTH;
    }
    if (next.window !== undefined && next.window !== this._window) {
      this._window = next.window;
      dirty |= DIRTY_STATUS;
    }
    if (next.executor !== undefined) {
      const ne = normalizeFlywheelFacet(next.executor);
      if (ne !== this._executor) {
        this._executor = ne;
        dirty |= DIRTY_STATUS;
      }
    }
    if (next.source !== undefined) {
      const ns = normalizeFlywheelFacet(next.source);
      if (ns !== this._source) {
        this._source = ns;
        dirty |= DIRTY_STATUS;
      }
    }
    if (dirty === 0) return;
    this._dirty |= dirty;
    if (this.isConnected) this._render();
  }

  private _markAndRender(bits: number): void {
    this._dirty |= bits;
    if (this.isConnected) this._render();
  }

  private _ensureDashboard(doc: Document): HTMLElement {
    if (this._dashboardRoot) return this._dashboardRoot;
    const dr = el(doc, 'div', 'fw-dashboard-root');

    // 1. Single-row 5-chip Pipeline Status strip (first child at top)
    const statusGrid = el(doc, 'section', 'fw-status-grid');
    statusGrid.setAttribute('aria-label', 'Pipeline Status');
    const liveHead = el(doc, 'div', 'fw-section-eyebrow');
    const liveTitle = el(doc, 'span', 'fw-section-eyebrow-title', 'Pipeline Status');
    const liveTag = el(doc, 'span', 'fw-scope-tag', 'Live');
    liveTag.dataset['scope'] = 'live';
    const liveNote = el(doc, 'span', 'fw-section-eyebrow-note');
    liveHead.append(liveTitle, liveTag, liveNote);
    const statusStrip = el(doc, 'div', 'fw-status-strip');
    const chipDefs: ReadonlyArray<readonly [FlywheelStageChipId, string]> = [
      ['queued', 'Queued'],
      ['in_flight', 'In Flight'],
      ['approved', 'Approved'],
      ['submitted', 'Promoting'],
      ['landed', 'Landed'],
    ];
    this._statusTiles = chipDefs.map(([id, labelText]) => {
      const isWindowed = id === 'landed';
      if (isWindowed) {
        const divider = el(doc, 'span', 'fw-strip-divider');
        divider.setAttribute('aria-hidden', 'true');
        statusStrip.append(divider);
      }
      const btn = el(doc, 'button', 'fw-status-tile');
      btn.type = 'button';
      btn.dataset['stage'] = id;
      btn.dataset['scope'] = isWindowed ? 'window' : 'live';
      btn.setAttribute('aria-pressed', 'false');
      const head = el(doc, 'span', 'fw-tile-head');
      const label = el(doc, 'span', 'fw-tile-label', labelText);
      let scope: HTMLElement | null = null;
      if (isWindowed) {
        const labelWrap = el(doc, 'span', 'fw-tile-label-wrap');
        scope = el(doc, 'span', 'fw-scope-tag fw-tile-scope', this._window);
        scope.dataset['scope'] = 'window';
        labelWrap.append(label, scope);
        head.append(labelWrap);
      } else {
        head.append(label);
      }
      const value = el(doc, 'span', 'fw-tile-value', '0');
      head.append(value);
      const sub = el(doc, 'span', 'fw-tile-sub', '');
      btn.append(head, sub);
      btn.addEventListener('click', () => {
        this._selectedStage = this._selectedStage === id ? null : id;
        this._itemsShowAll = false;
        this._markAndRender(DIRTY_STATUS | DIRTY_QUEUE);
      });
      statusStrip.append(btn);
      return { id, btn, label, scope, value, sub };
    });
    const clearStage = (): void => {
      if (this._selectedStage === null) return;
      this._selectedStage = null;
      this._itemsShowAll = false;
      this._markAndRender(DIRTY_STATUS | DIRTY_QUEUE);
    };
    const statusReadout = el(doc, 'div', 'fw-status-readout');
    const statusReadoutText = el(doc, 'span', 'fw-status-readout-text');
    const statusClearBtn = el(doc, 'button', 'fw-link-btn', 'Clear');
    statusClearBtn.type = 'button';
    statusClearBtn.hidden = true;
    statusClearBtn.setAttribute('aria-label', 'Clear stage filter');
    statusClearBtn.addEventListener('click', clearStage);
    statusGrid.addEventListener('keydown', (ev) => {
      if (
        ev.key !== 'Escape' ||
        ev.defaultPrevented ||
        ev.isComposing ||
        ev.ctrlKey ||
        ev.metaKey ||
        ev.altKey ||
        ev.shiftKey ||
        this._selectedStage === null ||
        hasOpenOverlay(doc)
      ) {
        return;
      }
      ev.preventDefault();
      ev.stopPropagation();
      const wasClear = doc.activeElement === statusClearBtn;
      const prev = this._statusTiles.find((t) => t.id === this._selectedStage)?.btn;
      clearStage();
      if (wasClear && prev) prev.focus({ preventScroll: true });
    });
    statusReadout.append(statusReadoutText, statusClearBtn);
    statusGrid.append(liveHead, statusStrip, statusReadout);

    // 2. Attention & Active Lanes pulse bar
    const pulseCard = el(doc, 'section', 'fw-pulse-card');
    pulseCard.setAttribute('aria-label', 'Pipeline Health and Lanes');
    const bBar = el(doc, 'div', 'fw-bottleneck-bar');
    const bLeft = el(doc, 'span', 'fw-bottleneck-text');
    const bIcon = doc.createElement('imp-icon');
    bIcon.setAttribute('name', 'check-circle');
    bIcon.setAttribute('size', 'sm');
    bIcon.setAttribute('aria-hidden', 'true');
    const bText = el(doc, 'span');
    bLeft.append(bIcon, bText);
    const bMeta = el(doc, 'span', 'fw-bottleneck-meta');
    bBar.append(bLeft, bMeta);
    const staleErr = el(doc, 'div', 'fw-stale-err');
    staleErr.setAttribute('role', 'alert');
    staleErr.hidden = true;
    const laneRows = el(doc, 'div', 'fw-lane-rows');
    const laneIdle = el(doc, 'span', 'fw-lane-idle');
    pulseCard.append(bBar, staleErr, laneRows);

    // 3. Windowed Pipeline Activity band (header + controls + summary + charts + tables)
    const winSection = el(doc, 'section', 'fw-window-section');
    winSection.setAttribute('aria-label', 'Pipeline Activity');
    winSection.setAttribute('aria-busy', 'false');
    const winHead = el(doc, 'div', 'fw-win-head');
    const winTitleRow = el(doc, 'div', 'fw-win-title-row');
    const winTitle = el(doc, 'h2', 'fw-section-title', 'Pipeline Activity');
    const winBadge = el(doc, 'span', 'fw-scope-tag fw-win-badge', `Last ${this._window}`);
    winBadge.dataset['scope'] = 'window';
    const winStatus = el(doc, 'span', 'fw-win-status');
    winStatus.setAttribute('role', 'status');
    winStatus.setAttribute('aria-live', 'polite');
    winStatus.hidden = true;
    winTitleRow.append(winTitle, winBadge, winStatus);

    const controls = el(doc, 'div', 'fw-controls');
    const winGroup = el(doc, 'div', 'fw-seg-group fw-win-group');
    winGroup.setAttribute('role', 'group');
    winGroup.setAttribute('aria-label', 'Time window');
    for (const w of FLYWHEEL_WINDOWS) {
      const btn = el(doc, 'button', 'fw-seg-btn', w);
      btn.type = 'button';
      btn.dataset['window'] = w;
      btn.setAttribute('aria-pressed', 'false');
      btn.addEventListener('click', () => this._onFilterChange?.({ window: w }));
      this._winBtns.set(w, btn);
      winGroup.append(btn);
    }
    const actions = el(doc, 'div', 'fw-controls-actions');
    const filterToggle = el(doc, 'button', 'fw-seg-btn fw-filter-toggle');
    filterToggle.type = 'button';
    filterToggle.setAttribute('aria-expanded', 'false');
    filterToggle.setAttribute('aria-haspopup', 'dialog');
    filterToggle.setAttribute('aria-label', 'Filters');
    const filterToggleLabel = el(doc, 'span', 'fw-filter-toggle-label', 'Filters');
    const filterToggleCount = el(doc, 'span', 'fw-filter-count');
    filterToggleCount.hidden = true;
    const filterToggleDot = el(doc, 'span', 'fw-stale-dot');
    filterToggleDot.title = 'Executor snapshot stale (>5m)';
    filterToggleDot.setAttribute('aria-hidden', 'true');
    filterToggleDot.hidden = true;
    const filterChevron = doc.createElement('imp-icon');
    filterChevron.className = 'fw-filter-chevron';
    filterChevron.setAttribute('name', 'chevron-down');
    filterChevron.setAttribute('size', 'sm');
    filterChevron.setAttribute('aria-hidden', 'true');
    filterToggle.append(filterToggleLabel, filterToggleCount, filterToggleDot, filterChevron);

    const filterPopover = doc.createElement('imp-popover') as ImpPopover;
    filterPopover.id = `fw-filter-pop-${++fwFilterPopSeq}`;
    filterPopover.className = 'fw-filter-popover';
    filterPopover.trigger = 'manual';
    filterPopover.placement = 'bottom-end';
    filterPopover.hidden = true;
    filterPopover.setAttribute('role', 'dialog');
    filterPopover.setAttribute('aria-label', 'Flywheel filters');
    filterPopover.anchor = filterToggle;
    filterToggle.setAttribute('aria-controls', filterPopover.id);
    filterPopover.addEventListener('imp-open-change', () => {
      setAttr(filterToggle, 'aria-expanded', String(filterPopover.open && !filterToggle.hidden));
    });
    filterToggle.addEventListener('click', () => {
      if (filterPopover.open) {
        filterPopover.hide();
      } else {
        if (doc.activeElement !== filterToggle) filterToggle.focus({ preventScroll: true });
        filterPopover.show(filterToggle);
      }
    });

    const clearFilters = (): void => {
      const hadActive = this._executor !== 'all' || this._source !== 'all';
      if (filterPopover.open) filterPopover.hide();
      if (!filterToggle.hidden) filterToggle.focus({ preventScroll: true });
      if (hadActive) this._onFilterChange?.({ executor: 'all', source: 'all' });
    };
    const makeClearBtn = (cls: string): HTMLButtonElement => {
      const btn = el(doc, 'button', `fw-link-btn ${cls}`, 'Clear');
      btn.type = 'button';
      btn.hidden = true;
      btn.setAttribute('aria-label', 'Clear filters');
      btn.addEventListener('click', clearFilters);
      return btn;
    };
    const filterClearInline = makeClearBtn('fw-filter-clear-inline');
    const filterClearBtn = makeClearBtn('fw-filter-clear');

    const filterCloseBtn = el(doc, 'button', 'fw-seg-btn fw-filter-close');
    filterCloseBtn.type = 'button';
    filterCloseBtn.setAttribute('aria-label', 'Close filters');
    filterCloseBtn.title = 'Close filters';
    const xIcon = doc.createElement('imp-icon');
    xIcon.setAttribute('name', 'x');
    xIcon.setAttribute('size', 'sm');
    xIcon.setAttribute('aria-hidden', 'true');
    filterCloseBtn.append(xIcon);
    filterCloseBtn.addEventListener('click', () => {
      filterPopover.hide();
      if (!filterToggle.hidden) filterToggle.focus({ preventScroll: true });
    });

    const filterHead = el(doc, 'div', 'fw-filter-head');
    const filterHeadActions = el(doc, 'div', 'fw-filter-head-actions');
    filterHeadActions.append(filterClearBtn, filterCloseBtn);
    filterHead.append(el(doc, 'span', 'fw-filter-title', 'Filters'), filterHeadActions);

    const execSection = el(doc, 'div', 'fw-filter-section');
    const execGroup = el(doc, 'div', 'fw-filter-chips');
    execGroup.setAttribute('role', 'group');
    execGroup.setAttribute('aria-label', 'Executor filter');
    execSection.append(el(doc, 'span', 'fw-filter-label', 'Executor'), execGroup);

    const srcSection = el(doc, 'div', 'fw-filter-section');
    const srcGroup = el(doc, 'div', 'fw-filter-chips');
    srcGroup.setAttribute('role', 'group');
    srcGroup.setAttribute('aria-label', 'Source filter');
    srcSection.append(el(doc, 'span', 'fw-filter-label', 'Source'), srcGroup);
    filterPopover.append(filterHead, execSection, srcSection);

    const refreshBtn = doc.createElement('imp-button');
    refreshBtn.className = 'fw-refresh-btn';
    refreshBtn.setAttribute('variant', 'ghost');
    refreshBtn.setAttribute('size', 'sm');
    refreshBtn.setAttribute('aria-label', 'Refresh Flywheel');
    refreshBtn.title = 'Refresh Flywheel';
    const rIcon = doc.createElement('imp-icon');
    rIcon.setAttribute('name', 'refresh-cw');
    rIcon.setAttribute('size', 'sm');
    rIcon.setAttribute('aria-hidden', 'true');
    refreshBtn.append(rIcon);
    refreshBtn.addEventListener('click', () => this._onRefresh?.());
    actions.append(filterClearInline, filterToggle, refreshBtn);
    controls.append(winGroup, actions, filterPopover);
    winHead.append(winTitleRow, controls);

    const winSummary = el(doc, 'div', 'fw-win-summary');
    const winMetrics = el(doc, 'div', 'fw-win-metrics');
    const winCycle = el(doc, 'span', 'fw-win-cycle');
    const trainRow = el(doc, 'div', 'fw-lane-row');
    trainRow.dataset['lane'] = 'train';
    trainRow.hidden = true;
    const trainName = el(doc, 'span', 'fw-lane-name');
    const trainChip = el(doc, 'span', 'fw-chip');
    trainRow.append(trainName, trainChip);
    const winTrain: LaneRowRefs = { row: trainRow, name: trainName, chip: trainChip };
    winMetrics.append(winCycle, trainRow);
    const winScopeNote = el(doc, 'span', 'fw-win-scope-note');
    winSummary.append(winMetrics, winScopeNote);

    // 3a. Two synced charts (updated in place without unmounting <imp-plot>)
    const chartsGrid = el(doc, 'section', 'fw-charts-grid');
    const pCard = el(doc, 'article', 'fw-card fw-chart-card');
    const pHead = el(doc, 'div', 'fw-card-head');
    const pHeadRight = el(doc, 'div', 'fw-card-head-right');
    const pHeadMeta = el(doc, 'span', 'fw-card-meta');
    const pModeGroup = el(doc, 'div', 'fw-seg-group fw-seg-group--compact');
    pModeGroup.setAttribute('role', 'group');
    pModeGroup.setAttribute('aria-label', 'Queueing pressure breakdown');
    for (const [modeId, modeLabel] of [
      ['stage', 'By Stage'],
      ['executor', 'By Executor'],
    ] as const) {
      const mBtn = el(doc, 'button', 'fw-seg-btn', modeLabel);
      mBtn.type = 'button';
      mBtn.dataset['pressureMode'] = modeId;
      mBtn.setAttribute('aria-pressed', String(this._pressureMode === modeId));
      mBtn.addEventListener('click', () => {
        if (this._pressureMode !== modeId) {
          this._pressureMode = modeId;
          this._markAndRender(DIRTY_PLOTS);
        }
      });
      this._pModeBtns.set(modeId, mBtn);
      pModeGroup.append(mBtn);
    }
    pHeadRight.append(pHeadMeta, pModeGroup);
    pHead.append(el(doc, 'h3', 'fw-card-title', 'Queueing Pressure'), pHeadRight);
    const pHost = el(doc, 'div', 'fw-plot-host');
    const pPlot = doc.createElement('imp-plot') as ImpPlot;
    pHost.append(pPlot);
    const pFootStrip = el(doc, 'div', 'fw-plot-foot');
    pCard.append(pHead, pHost, pFootStrip);

    const tCard = el(doc, 'article', 'fw-card fw-chart-card');
    const tHead = el(doc, 'div', 'fw-card-head');
    const tHeadMeta = el(doc, 'span', 'fw-card-meta');
    tHead.append(el(doc, 'h3', 'fw-card-title', 'Landing Throughput'), tHeadMeta);
    const tHost = el(doc, 'div', 'fw-plot-host');
    const tPlot = doc.createElement('imp-plot') as ImpPlot;
    tHost.append(tPlot);
    const tTierStrip = el(doc, 'div', 'fw-tier-strip');
    tCard.append(tHead, tHost, tTierStrip);
    chartsGrid.append(pCard, tCard);

    // 3b. Mid split: dense Stage Dwell table + Executors & Sources table
    const midGrid = el(doc, 'section', 'fw-mid-grid');
    const funnelCard = el(doc, 'article', 'fw-card');
    const fHead = el(doc, 'div', 'fw-card-head');
    const funnelMeta = el(doc, 'span', 'fw-card-meta');
    fHead.append(el(doc, 'h3', 'fw-card-title', 'Stage Dwell'), funnelMeta);
    const fTable = el(doc, 'div', 'fw-table-wrap');
    fTable.setAttribute('role', 'table');
    fTable.setAttribute('aria-label', 'Stage dwell times');
    const fColHead = el(doc, 'div', 'fw-funnel-head');
    fColHead.setAttribute('role', 'row');
    for (const [txt, cls] of [
      ['Stage', ''],
      ['N', 'fw-num'],
      ['p50', 'fw-num'],
      ['p90', 'fw-num'],
      ['Oldest', 'fw-num'],
    ] as const) {
      const ch = el(doc, 'span', cls, txt);
      ch.setAttribute('role', 'columnheader');
      fColHead.append(ch);
    }
    const funnelGrid = el(doc, 'div', 'fw-funnel-grid');
    funnelGrid.setAttribute('role', 'rowgroup');
    fTable.append(fColHead, funnelGrid);
    funnelCard.append(fHead, fTable);

    const exCard = el(doc, 'article', 'fw-card');
    const exHead = el(doc, 'div', 'fw-card-head');
    const execMeta = el(doc, 'span', 'fw-card-meta');
    exHead.append(el(doc, 'h3', 'fw-card-title', 'Executors'), execMeta);
    const exTable = el(doc, 'div', 'fw-table-wrap');
    exTable.setAttribute('role', 'table');
    exTable.setAttribute('aria-label', 'Executor comparison');
    const exColHead = el(doc, 'div', 'fw-exec-colhead');
    exColHead.setAttribute('role', 'row');
    for (const [txt, cls] of [
      ['Backend', ''],
      ['State', ''],
      ['WIP', 'fw-num'],
      ['Landed', 'fw-num'],
      ['Rate', 'fw-num'],
    ] as const) {
      const ch = el(doc, 'span', cls, txt);
      ch.setAttribute('role', 'columnheader');
      exColHead.append(ch);
    }
    const execList = el(doc, 'div', 'fw-exec-list');
    execList.setAttribute('role', 'rowgroup');
    const execEmpty = el(doc, 'div', 'fw-tile-sub', 'No executors reporting.');
    exTable.append(exColHead, execList);
    const sourcesStrip = el(doc, 'div', 'fw-sources-strip');
    exCard.append(exHead, exTable, sourcesStrip);
    midGrid.append(funnelCard, exCard);
    winSection.append(winHead, winSummary, chartsGrid, midGrid);

    // 5. Active-first Queue Items
    const itemsCard = el(doc, 'section', 'fw-card fw-items-card');
    const iHead = el(doc, 'div', 'fw-card-head');
    const iHeadLeft = el(doc, 'div', 'fw-card-head-left');
    const itemsScope = el(doc, 'span', 'fw-inline-meta fw-items-scope');
    const itemsStageBtn = el(doc, 'button', 'fw-link-btn');
    itemsStageBtn.type = 'button';
    itemsStageBtn.hidden = true;
    itemsStageBtn.addEventListener('click', clearStage);
    iHeadLeft.append(el(doc, 'h2', 'fw-card-title', 'Queue'), itemsScope, itemsStageBtn);
    const iTabs = el(doc, 'div', 'fw-seg-group');
    iTabs.setAttribute('role', 'group');
    iTabs.setAttribute('aria-label', 'Queue filter');
    for (const [tabId, tabLabel] of [
      ['active', 'Active'],
      ['blocked', 'Blocked tasks'],
      ['landed', 'Landed'],
      ['all', 'All'],
    ] as const) {
      const tb = el(doc, 'button', 'fw-seg-btn', tabLabel);
      tb.type = 'button';
      tb.dataset['queueTab'] = tabId;
      tb.setAttribute('aria-pressed', 'false');
      tb.addEventListener('click', () => {
        const hadStage = this._selectedStage !== null;
        this._queueTab = tabId;
        this._selectedStage = null;
        this._itemsShowAll = false;
        this._markAndRender(hadStage ? DIRTY_STATUS | DIRTY_QUEUE : DIRTY_QUEUE);
      });
      this._itemsTabBtns.set(tabId, tb);
      iTabs.append(tb);
    }
    iHead.append(iHeadLeft, iTabs);
    const itemsList = el(doc, 'div', 'fw-items-list');
    const itemsEmpty = el(doc, 'div', 'fw-tile-sub');
    const itemsFoot = el(doc, 'div', 'fw-items-foot');
    itemsFoot.hidden = true;
    const itemsFootMeta = el(doc, 'span', 'fw-inline-meta');
    const itemsMoreBtn = el(doc, 'button', 'fw-link-btn');
    itemsMoreBtn.type = 'button';
    itemsMoreBtn.addEventListener('click', () => {
      this._itemsShowAll = !this._itemsShowAll;
      this._markAndRender(DIRTY_QUEUE);
    });
    itemsFoot.append(itemsFootMeta, itemsMoreBtn);
    itemsCard.append(iHead, itemsList, itemsFoot);

    // 4 / 6. Project Health Scorecard (outside windowed band; promoted above Queue on warn/fail/error)
    const healthCard = el(doc, 'section', 'fw-card fw-health-card');
    healthCard.setAttribute('aria-label', 'Project Health');

    dr.append(statusGrid, pulseCard, winSection, itemsCard, healthCard);
    this._dashboardRoot = dr;
    this._liveNote = liveNote;
    this._statusReadout = statusReadout;
    this._statusReadoutText = statusReadoutText;
    this._statusClearBtn = statusClearBtn;
    this._pulseCard = pulseCard;
    this._bBar = bBar;
    this._bIcon = bIcon;
    this._bText = bText;
    this._bMeta = bMeta;
    this._staleErr = staleErr;
    this._laneRows = laneRows;
    this._laneIdle = laneIdle;
    this._winSection = winSection;
    this._winBadge = winBadge;
    this._winCycle = winCycle;
    this._winTrain = winTrain;
    this._winStatus = winStatus;
    this._winScopeNote = winScopeNote;
    this._filterToggle = filterToggle;
    this._filterToggleCount = filterToggleCount;
    this._filterToggleDot = filterToggleDot;
    this._filterClearInline = filterClearInline;
    this._filterClearBtn = filterClearBtn;
    this._filterPopover = filterPopover;
    this._execSection = execSection;
    this._execGroup = execGroup;
    this._srcSection = srcSection;
    this._srcGroup = srcGroup;
    this._refreshBtn = refreshBtn;
    this._pHeadMeta = pHeadMeta;
    this._pPlot = pPlot;
    this._pFootStrip = pFootStrip;
    this._tHeadMeta = tHeadMeta;
    this._tPlot = tPlot;
    this._tTierStrip = tTierStrip;
    this._funnelMeta = funnelMeta;
    this._funnelGrid = funnelGrid;
    this._execMeta = execMeta;
    this._execColHead = exColHead;
    this._execList = execList;
    this._execEmpty = execEmpty;
    this._sourcesStrip = sourcesStrip;
    this._itemsScope = itemsScope;
    this._itemsStageBtn = itemsStageBtn;
    this._itemsList = itemsList;
    this._itemsEmpty = itemsEmpty;
    this._itemsFoot = itemsFoot;
    this._itemsFootMeta = itemsFootMeta;
    this._itemsMoreBtn = itemsMoreBtn;
    this._healthCard = healthCard;
    return dr;
  }

  private _renderStateCard(
    doc: Document,
    wrap: HTMLElement,
    tone: 'danger' | 'neutral',
    title: string,
    description: string,
  ): void {
    let card = this._stateCard;
    if (!card) {
      card = doc.createElement('imp-state-card');
      this._stateCard = card;
    }
    setAttr(card, 'tone', tone);
    setAttr(card, 'title', title);
    setAttr(card, 'description', description);
    if (card.parentElement !== wrap) {
      this.closeFilters();
      wrap.replaceChildren(card);
    }
  }

  private _renderRefreshButton(): void {
    const btn = this._refreshBtn;
    if (btn) {
      const rLabel = this._loading ? 'Syncing Flywheel' : 'Refresh Flywheel';
      setAttr(btn, 'aria-label', rLabel);
      setTitle(btn, rLabel);
      setDataAttr(btn, 'syncing', this._loading ? 'true' : null);
    }
    const d = this._data;
    const winMismatch = Boolean(d && d.window !== this._window);
    const winPending = winMismatch && this._loading;
    if (this._winSection) {
      setDataAttr(this._winSection, 'windowPending', winPending ? 'true' : null);
      setAttr(this._winSection, 'aria-busy', String(winPending));
    }
    const landedTile = this._statusTiles[4]?.btn;
    if (landedTile) {
      setDataAttr(landedTile, 'windowPending', winPending ? 'true' : null);
    }
    if (this._winStatus && d) {
      if (winPending) {
        setText(this._winStatus, `Loading ${this._window}… (showing ${d.window})`);
        this._winStatus.hidden = false;
      } else if (winMismatch && this._error) {
        setText(this._winStatus, `Showing ${d.window} (${this._window} failed)`);
        this._winStatus.hidden = false;
      } else {
        setText(this._winStatus, '');
        this._winStatus.hidden = true;
      }
    }
  }

  private _render(): void {
    const wrap = this._wrap;
    if (!wrap) return;
    const doc = this.ownerDocument;

    if (this._error && !this._data) {
      this._dirty = 0;
      this._renderStateCard(doc, wrap, 'danger', 'Unable to load Flywheel telemetry', this._error);
      this._syncSearchState();
      return;
    }

    const d = this._data;
    if (!d) {
      this._dirty = 0;
      this._renderStateCard(
        doc,
        wrap,
        'neutral',
        this._loading ? 'Loading Flywheel telemetry…' : 'No Flywheel data',
        'Collecting pipeline stages, dwell times, and landing throughput.',
      );
      this._syncSearchState();
      return;
    }

    let dirty = this._dirty;
    const dr = this._ensureDashboard(doc);
    if (dr.parentElement !== wrap) {
      wrap.replaceChildren(dr);
      dirty = DIRTY_ALL;
    }
    if (dirty === 0) return;
    this._dirty = 0;

    if (dirty & DIRTY_STATUS) this._renderStatusAndControls(doc, d);
    if (dirty & (DIRTY_LOADING | DIRTY_STATUS)) this._renderRefreshButton();
    if (dirty & DIRTY_PLOTS) this._renderPlots(d);
    if (dirty & DIRTY_TABLES) this._renderTables(doc, d);
    if (dirty & DIRTY_QUEUE) this._renderQueue(doc, d);
    if (dirty & DIRTY_HEALTH) this._renderHealthCard(doc, d.now_ms);
    if (dirty & (DIRTY_STATUS | DIRTY_QUEUE)) this._syncSearchState();
  }

  private _renderStatusAndControls(doc: Document, d: FlywheelDashboardData): void {
    setDataAttr(this._dashboardRoot!, 'warming', d.warming ? 'true' : null);
    const win = d.window;
    const s = d.summary;
    const aStage = d.stages.find((st) => st.id === 'approved');
    const bnStage = hasFlywheelBottleneck(s.bottleneck_stage) ? s.bottleneck_stage : null;
    const sl = d.lane_health.submit_lane;
    const pl = d.lane_health.promote_lane;
    const cb = d.lane_health.circuit_breaker;
    const mt = d.lane_health.merge_train ?? null;
    const ap = sl.active_prep ?? null;
    const dataFiltered =
      normalizeFlywheelFacet(d.executor) !== 'all' || normalizeFlywheelFacet(d.source) !== 'all';

    // 1. Single-row 5-chip Pipeline Status (4 live stages + 1 window-scoped Landed chip)
    setText(
      this._liveNote!,
      `Active stages & lanes are live · Landed tracks ${win}${dataFiltered ? ' · filtered' : ''}`,
    );
    const blockedText = formatFlywheelTasksBlocked(s.blocked_count);
    const queuedSub = `${s.todo_count} todo · ${blockedText}`;
    const inFlightSub = s.workers_max > 0
      ? `${s.workers_active}/${s.workers_max} w · ${s.in_review} r`
      : `${s.working} w · ${s.in_review} r`;
    const approvedOldest =
      aStage?.oldest_age_ms !== null && aStage?.oldest_age_ms !== undefined
        ? `oldest ${formatDur(aStage.oldest_age_ms)}`
        : null;
    const approvedSub = s.approved > 0 ? (approvedOldest ?? 'awaiting submit') : 'clear';
    const approvedDetail = s.approved > 0
      ? (approvedOldest ? `awaiting submit · ${approvedOldest}` : 'awaiting submit')
      : 'clear';
    const promotingRefs = s.promoting_refs && s.promoting_refs.trim().length > 0 ? s.promoting_refs.trim() : null;
    const promotingSub = promotingRefs ?? (s.submitted > 0 ? `${s.submitted} promoting` : 'idle');
    const promotingDetail = pl.last_promoted_rev ? `${promotingSub} · last @${pl.last_promoted_rev}` : promotingSub;
    const avgRate = formatRate(s.changes_per_hr);
    const landedSub = `${avgRate}/hr avg · ${s.landed_today} today · +${s.landed_last_1h}/1h`;

    const tileSpecs: ReadonlyArray<{
      id: FlywheelStageChipId;
      label: string;
      value: string;
      sub: string;
      detail: string;
      tone: 'ok' | 'accent' | 'warn' | null;
      bottleneck: boolean;
    }> = [
      { id: 'queued', label: 'Queued', value: String(s.queued), sub: queuedSub, detail: queuedSub, tone: s.blocked_count > 0 ? 'warn' : null, bottleneck: bnStage === 'queued' },
      { id: 'in_flight', label: 'In Flight', value: String(s.in_flight), sub: inFlightSub, detail: inFlightSub, tone: s.in_flight > 0 ? 'accent' : null, bottleneck: bnStage === 'working' || bnStage === 'in_review' },
      { id: 'approved', label: 'Approved', value: String(s.approved), sub: approvedSub, detail: approvedDetail, tone: s.approved === 0 ? 'ok' : 'warn', bottleneck: bnStage === 'approved' },
      { id: 'submitted', label: 'Promoting', value: String(s.submitted), sub: promotingSub, detail: promotingDetail, tone: s.submitted > 0 ? 'accent' : null, bottleneck: bnStage === 'submitted' },
      { id: 'landed', label: 'Landed', value: String(s.landed_in_window), sub: landedSub, detail: landedSub, tone: 'ok', bottleneck: false },
    ];
    let selectedSpec: (typeof tileSpecs)[number] | null = null;
    for (let i = 0; i < this._statusTiles.length; i++) {
      const ref = this._statusTiles[i]!;
      const spec = tileSpecs[i]!;
      const isSel = this._selectedStage === spec.id;
      if (isSel) selectedSpec = spec;
      setText(ref.label, spec.label);
      if (ref.scope) setText(ref.scope, win);
      setText(ref.value, spec.value);
      setText(ref.sub, spec.sub);
      setDataAttr(ref.value, 'tone', spec.tone);
      setDataAttr(ref.btn, 'bottleneck', spec.bottleneck ? 'true' : null);
      setAttr(ref.btn, 'aria-pressed', String(isSel));
      const scopeLbl = spec.id === 'landed' ? `last ${win}` : 'live';
      const tip = `${spec.label} (${scopeLbl}): ${spec.value} (${spec.detail})${spec.bottleneck ? ' — bottleneck' : ''}`;
      setTitle(ref.btn, tip);
      setAttr(ref.btn, 'aria-label', tip);
    }
    const readout = this._statusReadout!;
    if (selectedSpec) {
      setDataAttr(readout, 'selected', 'true');
      const selScope = selectedSpec.id === 'landed' ? ` (${win})` : ' (live)';
      setText(this._statusReadoutText!, `${selectedSpec.label}${selScope}: ${selectedSpec.value} · ${selectedSpec.detail}`);
      this._statusClearBtn!.hidden = false;
    } else {
      setDataAttr(readout, 'selected', null);
      const qPart = s.blocked_count > 0 ? blockedText : `${s.todo_count} todo`;
      const todayPart = s.landed_today !== s.landed_in_window ? ` · ${s.landed_today} today` : '';
      setText(
        this._statusReadoutText!,
        `${qPart} · ${inFlightSub} · ${avgRate}/hr (${win})${todayPart} · +${s.landed_last_1h}/1h`,
      );
      this._statusClearBtn!.hidden = true;
    }

    // 2. Live Attention & Active Lanes pulse bar
    const cbOpen = cb.circuit_open === true || cb.state === 'open' || cb.external_pause_active === true;
    const cbWarn = cbOpen || cb.state !== 'closed' || cb.parked_count > 0;
    const isIdle =
      !bnStage &&
      !cbWarn &&
      sl.queued === 0 &&
      sl.active === 0 &&
      !ap &&
      sl.state === 'idle' &&
      pl.promoting === 0 &&
      pl.state === 'idle';

    const pulseTone = cbOpen ? 'danger' : bnStage || cbWarn ? 'warn' : null;
    setDataAttr(this._pulseCard!, 'tone', pulseTone);
    setDataAttr(this._pulseCard!, 'idle', isIdle ? 'true' : null);
    setDataAttr(this._bBar!, 'danger', cbOpen ? 'true' : null);
    setDataAttr(this._bBar!, 'warn', !cbOpen && (bnStage || cbWarn) ? 'true' : null);
    const iconName = cbOpen ? 'shield-alert' : bnStage || cbWarn ? 'alert-triangle' : 'check-circle';
    if (this._bIcon!.getAttribute('name') !== iconName) this._bIcon!.setAttribute('name', iconName);

    const bnReason = s.bottleneck_reason ? formatBottleneckReason(s.bottleneck_reason) : (bnStage ?? '');
    let headline: string;
    if (cbOpen) {
      const lead = cb.external_pause_active ? 'Paused' : 'Circuit open';
      const parked = cb.parked_count > 0 ? ` (${cb.parked_count} parked)` : '';
      headline = `${lead}${parked}${bnStage && bnReason ? ` · ${bnReason}` : ''}`;
    } else if (bnStage) {
      const blockedNote =
        bnStage === 'queued' && s.blocked_count > 0 && !/blocked/i.test(bnReason)
          ? ` · ${blockedText}`
          : '';
      headline = `Bottleneck: ${bnReason}${blockedNote}`;
    } else if (cbWarn) {
      headline = `Breaker ${cb.state}${cb.parked_count > 0 ? ` (${cb.parked_count} parked)` : ''}`;
    } else {
      headline = 'Pipeline clear';
    }
    setText(this._bText!, headline);
    setTitle(
      this._bText!,
      bnStage ? `Active bottleneck ranked by live count and ${win} p90 dwell` : '',
    );
    const warming = d.warming === true;
    this._bMeta!.hidden = isIdle && !warming;
    const liveMeta = `${s.active_wip} active WIP now`;
    setText(this._bMeta!, warming ? `${liveMeta} · indexing history…` : liveMeta);
    setTitle(
      this._bMeta!,
      `Live pipeline snapshot · computed in ${Math.round(d.compute_ms)}ms${warming ? ' (backfilling history)' : ''}`,
    );
    if (this._error) {
      const targetNote = this._window !== win ? ` for ${this._window}` : '';
      setText(
        this._staleErr!,
        `Refresh failed${targetNote}: ${this._error} (showing last ${win} snapshot)`,
      );
      this._staleErr!.hidden = false;
    } else {
      this._staleErr!.hidden = true;
    }

    if (isIdle) {
      setText(
        this._laneIdle!,
        `Lanes idle · breaker closed${pl.last_promoted_rev ? ` · @${pl.last_promoted_rev}` : ''}`,
      );
      syncChildren(this._laneRows!, [this._laneIdle!]);
    } else {
      const upsertLane = (
        key: string,
        name: string,
        detail: string,
        tone: 'ok' | 'accent' | 'warn' | 'danger',
        title = '',
      ): HTMLElement => {
        let ref = this._laneRefs.get(key);
        if (!ref) {
          const row = el(doc, 'div', 'fw-lane-row');
          row.dataset['lane'] = key;
          const nameEl = el(doc, 'span', 'fw-lane-name');
          const chip = el(doc, 'span', 'fw-chip');
          row.append(nameEl, chip);
          ref = { row, name: nameEl, chip };
          this._laneRefs.set(key, ref);
        }
        setText(ref.name, name);
        setText(ref.chip, detail);
        setDataAttr(ref.chip, 'tone', tone);
        if (ref.chip.title !== title) ref.chip.title = title;
        return ref.row;
      };
      const laneNodes: HTMLElement[] = [];
      let submitDetail = `${sl.state} (${sl.queued} queued)`;
      let submitTitle = `Submit lane: ${sl.state}, ${sl.queued} queued, ${sl.active} active`;
      if (ap) {
        const bId = ap.batch_id !== null && ap.batch_id !== undefined ? `#${ap.batch_id} ` : '';
        const cIds = Array.isArray(ap.candidate_task_ids) ? ap.candidate_task_ids : [];
        const cPart = cIds.length > 0 ? ` (${cIds.length})` : '';
        submitDetail = `${bId}${ap.phase || sl.state}${cPart} · ${sl.queued} queued`;
        const agePart =
          typeof ap.started_at_ms === 'number' && Number.isFinite(ap.started_at_ms)
            ? ` · ${formatDur(Math.max(0, d.now_ms - ap.started_at_ms))}`
            : '';
        const basePart = ap.base_rev !== null && ap.base_rev !== undefined ? ` · base @${ap.base_rev}` : '';
        submitTitle = `Batch ${bId.trim() || 'active'}${agePart}${basePart}${cIds.length > 0 ? ` · ${cIds.join(', ')}` : ''}`;
      }
      laneNodes.push(
        upsertLane(
          'submit',
          'Submit',
          submitDetail,
          sl.state === 'paused' || sl.queued > 0 ? 'warn' : sl.active > 0 ? 'accent' : 'ok',
          submitTitle,
        ),
      );
      const promoteDetail = promotingRefs
        ? `${pl.state} ${pl.promoting} · ${promotingRefs}`
        : `${pl.state}${pl.promoting > 0 ? ` ${pl.promoting}` : ''}${pl.last_promoted_rev ? ` @${pl.last_promoted_rev}` : ''}`;
      const promoteTitle = [
        `Promote lane: ${pl.state} (${pl.promoting} promoting)`,
        promotingRefs ? `refs ${promotingRefs}` : '',
        pl.last_promoted_rev ? `last promoted @${pl.last_promoted_rev}` : '',
      ].filter(Boolean).join(' · ');
      laneNodes.push(
        upsertLane('promote', 'Promote', promoteDetail, pl.promoting > 0 ? 'accent' : 'ok', promoteTitle),
      );
      const breakerDetail = `${cb.state}${cb.parked_count > 0 ? ` (${cb.parked_count} parked)` : ''}${
        cb.external_pause_active ? ' · paused' : ''
      }`;
      laneNodes.push(
        upsertLane('breaker', 'Breaker', breakerDetail, cbOpen ? 'danger' : cbWarn ? 'warn' : 'ok', `Circuit breaker: ${breakerDetail}`),
      );
      syncChildren(this._laneRows!, laneNodes);
    }

    // 3. Windowed Pipeline Activity header, summary strip & controls (keyed in-place updates)
    setDataAttr(this._winSection!, 'window', win);
    setText(this._winBadge!, `Last ${win}`);
    const hasCycle = s.median_cycle_ms !== null || s.p90_cycle_ms !== null;
    const cycleTxt = hasCycle
      ? `Cycle (${win}): p50 ${formatDur(s.median_cycle_ms)} · p90 ${formatDur(s.p90_cycle_ms)}`
      : `Cycle (${win}): —`;
    setText(this._winCycle!, cycleTxt);
    setTitle(
      this._winCycle!,
      `Creation-to-landing cycle time across ${s.landed_in_window} landed ${
        s.landed_in_window === 1 ? 'item' : 'items'
      } in the last ${win}`,
    );
    const trainRef = this._winTrain!;
    if (mt) {
      const hasTrainActivity =
        mt.batches_assembled > 0 ||
        mt.batches_submitted > 0 ||
        mt.batches_promoted > 0 ||
        mt.peeled_conflicts > 0;
      const trainDetail = hasTrainActivity
        ? `${mt.batches_submitted}/${mt.batches_assembled} sub${
            mt.batches_promoted > 0 ? ` · ${mt.batches_promoted} prom` : ''
          }${mt.peeled_conflicts > 0 ? ` · ${mt.peeled_conflicts} peeled` : ''}`
        : '0 batches';
      const trainScope = dataFiltered ? `last ${win}, all local batches` : `last ${win}`;
      const trainTitle = [
        `Merge train (${trainScope}): ${mt.batches_assembled} assembled, ${mt.batches_submitted} submitted, ${mt.batches_promoted} promoted, ${mt.peeled_conflicts} peeled`,
        mt.last_prep_ms != null ? `prep ${formatDur(mt.last_prep_ms)}` : '',
        mt.last_verify_ms != null ? `verify ${formatDur(mt.last_verify_ms)}` : '',
        mt.last_submit_ms != null ? `submit ${formatDur(mt.last_submit_ms)}` : '',
        mt.last_promote_ms != null ? `promote ${formatDur(mt.last_promote_ms)}` : '',
      ].filter(Boolean).join(' · ');
      setText(trainRef.name, `Train (${win})`);
      setText(trainRef.chip, trainDetail);
      setDataAttr(
        trainRef.chip,
        'tone',
        mt.peeled_conflicts > 0 ? 'warn' : hasTrainActivity ? 'ok' : null,
      );
      setTitle(trainRef.chip, trainTitle);
      trainRef.row.hidden = false;
    } else {
      trainRef.row.hidden = true;
    }
    this._syncWinScopeNote();

    for (const [w, btn] of this._winBtns) {
      setAttr(btn, 'aria-pressed', String(this._window === w));
    }
    const activeFilters = (this._executor !== 'all' ? 1 : 0) + (this._source !== 'all' ? 1 : 0);
    const showExec = d.executors.length > 1 || this._executor !== 'all';
    const showSrc = d.sources.length > 1 || this._source !== 'all';
    const anyStale = showExec && d.executors.some((ex) => ex.stale);
    const hasFilterChoices = showExec || showSrc;
    const toggleHadFocus = !hasFilterChoices && doc.activeElement === this._filterToggle;
    this._filterToggle!.hidden = !hasFilterChoices;
    if (!hasFilterChoices) {
      this.closeFilters();
      if (toggleHadFocus) this._refreshBtn?.focus({ preventScroll: true });
    }
    setAttr(this._filterToggle!, 'aria-expanded', String(hasFilterChoices && this._filterPopover!.open));
    setDataAttr(this._filterToggle!, 'active', activeFilters > 0 ? 'true' : null);
    const toggleAria = activeFilters > 0 ? `Filters (${activeFilters} active)` : 'Filters';
    setAttr(this._filterToggle!, 'aria-label', toggleAria);
    setTitle(this._filterToggle!, anyStale ? `${toggleAria} · executor snapshot stale (>5m)` : toggleAria);
    this._filterToggleCount!.hidden = activeFilters === 0;
    setText(this._filterToggleCount!, activeFilters > 0 ? String(activeFilters) : '');
    this._filterToggleDot!.hidden = !anyStale;
    this._filterClearBtn!.hidden = activeFilters === 0;
    this._filterClearInline!.hidden = activeFilters === 0;

    const upsertFacetBtn = (
      kind: 'executor' | 'source',
      cache: Map<string, HTMLButtonElement>,
      id: string,
      label: string,
      selected: boolean,
      stale: boolean,
    ): HTMLButtonElement => {
      let btn = cache.get(id);
      if (!btn) {
        btn = el(doc, 'button', 'fw-seg-btn');
        btn.type = 'button';
        btn.dataset[kind] = id;
        btn.append(el(doc, 'span', 'fw-filter-chip-label'));
        btn.addEventListener('click', () => {
          const cur = kind === 'executor' ? this._executor : this._source;
          const next = toggleFlywheelFacet(cur, id);
          if (next !== cur) {
            this._onFilterChange?.(kind === 'executor' ? { executor: next } : { source: next });
          }
        });
        cache.set(id, btn);
      }
      setText(btn.firstElementChild!, label);
      setTitle(btn, stale ? `${label} · snapshot stale (>5m)` : label);
      setAttr(btn, 'aria-pressed', String(selected));
      const existingDot = btn.querySelector<HTMLElement>('.fw-stale-dot');
      if (stale && !existingDot) {
        const dot = el(doc, 'span', 'fw-stale-dot');
        dot.title = 'Executor snapshot stale (>5m)';
        dot.setAttribute('aria-hidden', 'true');
        btn.append(dot);
      } else if (!stale && existingDot) {
        existingDot.remove();
      }
      return btn;
    };
    const syncFacet = (
      kind: 'executor' | 'source',
      visible: boolean,
      entries: ReadonlyArray<{ readonly id: string; readonly label: string; readonly stale?: boolean }>,
    ): void => {
      const isExec = kind === 'executor';
      const section = isExec ? this._execSection! : this._srcSection!;
      section.hidden = !visible;
      if (!visible) return;
      const group = isExec ? this._execGroup! : this._srcGroup!;
      const cache = isExec ? this._execBtns : this._srcBtns;
      const activeId = isExec ? this._executor : this._source;
      const seen = new Set<string>(['all']);
      const nodes: HTMLButtonElement[] = [
        upsertFacetBtn(kind, cache, 'all', isExec ? 'All' : 'All sources', activeId === 'all', false),
      ];
      for (const entry of entries) {
        const id = normalizeFlywheelFacet(entry.id);
        if (seen.has(id)) continue;
        seen.add(id);
        nodes.push(upsertFacetBtn(kind, cache, id, entry.label, activeId === id, entry.stale === true));
      }
      if (activeId !== 'all' && !seen.has(activeId)) {
        seen.add(activeId);
        nodes.push(upsertFacetBtn(kind, cache, activeId, activeId, true, false));
      }
      if (cache.size > 64) {
        for (const k of cache.keys()) {
          if (!seen.has(k)) cache.delete(k);
        }
      }
      syncChildren(group, nodes);
    };
    syncFacet(
      'executor',
      showExec,
      d.executors.map((ex) => ({ id: ex.id, label: `${ex.label} (${ex.active_count})`, stale: ex.stale })),
    );
    syncFacet('source', showSrc, d.sources);

  }

  private _renderTables(doc: Document, d: FlywheelDashboardData): void {
    const win = d.window;
    // 3b. Stage Dwell dense table (keyed in place)
    setText(this._funnelMeta!, `p50/p90 ${win} · active N & oldest live`);
    const stageNodes: HTMLElement[] = [];
    for (const st of d.stages) {
      let ref = this._stageRefs.get(st.id);
      if (!ref) {
        const row = el(doc, 'div', 'fw-stage-card');
        row.setAttribute('role', 'row');
        row.dataset['stage'] = st.id;
        const top = el(doc, 'div', 'fw-stage-top');
        top.setAttribute('role', 'cell');
        const icon = doc.createElement('imp-icon');
        icon.setAttribute('name', 'alert-triangle');
        icon.setAttribute('size', 'sm');
        icon.setAttribute('aria-hidden', 'true');
        icon.hidden = true;
        const name = el(doc, 'span', 'fw-stage-name');
        const flag = el(doc, 'span', 'fw-stage-flag', 'bottleneck');
        flag.hidden = true;
        top.append(icon, name, flag);
        const mkCell = (cls: string): HTMLElement => {
          const c = el(doc, 'span', cls);
          c.setAttribute('role', 'cell');
          return c;
        };
        const count = mkCell('fw-stage-count');
        const p50 = mkCell('fw-stage-dwell');
        const p90 = mkCell('fw-stage-dwell');
        const oldest = mkCell('fw-stage-dwell');
        const execs = el(doc, 'div', 'fw-stage-execs');
        execs.hidden = true;
        row.append(top, count, p50, p90, oldest, execs);
        ref = { row, icon, name, flag, count, p50, p90, oldest, execs };
        this._stageRefs.set(st.id, ref);
      }
      setDataAttr(ref.row, 'bottleneck', st.is_bottleneck ? 'true' : null);
      ref.icon.hidden = !st.is_bottleneck;
      ref.flag.hidden = !st.is_bottleneck;
      setText(ref.name, st.is_active ? st.label : `${st.label} (${win})`);
      setText(ref.count, String(st.count));
      setText(ref.p50, formatDur(st.median_dwell_ms));
      setText(ref.p90, formatDur(st.p90_dwell_ms));
      setText(ref.oldest, formatDur(st.oldest_age_ms));
      setTitle(ref.oldest, st.oldest_item_id ? `Oldest: ${st.oldest_item_id}` : '');
      const execEntries = Object.entries(st.by_executor ?? {}).filter(
        ([eid, cnt]) => (d.executor === 'all' || d.executor === eid) && cnt > 0,
      );
      const showExecs = execEntries.length > 1 || (d.executor !== 'all' && execEntries.length > 0);
      if (showExecs) {
        const labels = execEntries.map(([eid, cnt]) => {
          const exLabel = d.executors.find((e) => e.id === eid)?.label ?? eid;
          return `${exLabel}: ${cnt}`;
        });
        const sig = labels.join('|');
        if (ref.execs.dataset['sig'] !== sig) {
          ref.execs.dataset['sig'] = sig;
          ref.execs.replaceChildren(...labels.map((txt) => el(doc, 'span', 'fw-stage-exec-pill', txt)));
        }
        ref.execs.hidden = false;
      } else {
        if (ref.execs.dataset['sig']) {
          delete ref.execs.dataset['sig'];
          ref.execs.replaceChildren();
        }
        ref.execs.hidden = true;
      }
      stageNodes.push(ref.row);
    }
    syncChildren(this._funnelGrid!, stageNodes);

    // 3c. Executors & Sources dense table (keyed in place)
    const backendNoun = d.executors.length === 1 ? 'backend' : 'backends';
    setText(this._execMeta!, `${d.executors.length} ${backendNoun} · WIP live · landed/rate ${win}`);
    const execRows: HTMLElement[] = [];
    for (const ex of d.executors) {
      let ref = this._execRefs.get(ex.id);
      if (!ref) {
        const row = el(doc, 'div', 'fw-exec-card');
        row.setAttribute('role', 'row');
        row.dataset['executor'] = ex.id;
        const name = el(doc, 'span', 'fw-exec-name');
        name.setAttribute('role', 'cell');
        const badgeWrap = el(doc, 'span');
        badgeWrap.setAttribute('role', 'cell');
        const badge = el(doc, 'span', 'fw-chip');
        badgeWrap.append(badge);
        const wip = el(doc, 'span', 'fw-num');
        wip.setAttribute('role', 'cell');
        const landed = el(doc, 'span', 'fw-num');
        landed.setAttribute('role', 'cell');
        const rate = el(doc, 'span', 'fw-num');
        rate.setAttribute('role', 'cell');
        row.append(name, badgeWrap, wip, landed, rate);
        ref = { row, name, badge, wip, landed, rate };
        this._execRefs.set(ex.id, ref);
      }
      setText(ref.name, ex.label);
      const stateTxt = !ex.available ? 'offline' : ex.stale ? 'stale' : 'live';
      setText(ref.badge, stateTxt);
      setDataAttr(ref.badge, 'tone', !ex.available ? 'danger' : ex.stale ? 'warn' : 'ok');
      setText(ref.wip, String(ex.active_count));
      setText(ref.landed, String(ex.landed_count));
      setText(ref.rate, `${formatRate(ex.changes_per_hr)}/hr`);
      execRows.push(ref.row);
    }
    if (execRows.length > 0) {
      this._execColHead!.hidden = false;
      syncChildren(this._execList!, execRows);
    } else {
      this._execColHead!.hidden = true;
      syncChildren(this._execList!, [this._execEmpty!]);
    }

    const activeSources = d.sources.filter((src) => src.active_count > 0 || src.landed_count > 0);
    const shownSources = activeSources.length > 0 ? activeSources : d.sources;
    if (shownSources.length > 0) {
      const srcTxt = shownSources
        .map((src) => `${src.label} (${src.active_count} WIP, ${src.landed_count} landed)`)
        .join(' · ');
      setText(this._sourcesStrip!, `Sources (WIP live, landed ${win}): ${srcTxt}`);
      this._sourcesStrip!.hidden = false;
    } else {
      this._sourcesStrip!.hidden = true;
    }

  }

  private _renderQueue(doc: Document, d: FlywheelDashboardData): void {
    const win = d.window;
    const s = d.summary;
    const selectedLabel = this._selectedStage ? STAGE_CHIP_LABELS[this._selectedStage] : null;
    setText(this._itemsScope!, `Active & blocked live · Landed ${win}`);
    // 5. Active-first Queue Items (keyed in place, capped at QUEUE_PAGE_SIZE)
    let loadedActive = 0;
    let loadedBlocked = 0;
    let loadedLanded = 0;
    for (const it of d.items) {
      if (it.is_active) loadedActive += 1;
      if (isBlockedItem(it)) loadedBlocked += 1;
      if (!it.is_active || it.stage === 'landed') loadedLanded += 1;
    }
    const itemsTruncated = d.items_truncated === true;
    const activeN = itemsTruncated ? Math.max(loadedActive, s.active_wip) : loadedActive;
    const blockedN = itemsTruncated ? Math.max(loadedBlocked, s.blocked_count) : loadedBlocked;
    const landedN = itemsTruncated ? Math.max(loadedLanded, s.landed_in_window) : loadedLanded;
    const allN = itemsTruncated
      ? Math.max(d.items.length, d.items_total ?? activeN + landedN)
      : d.items.length;
    const tabLabels: Readonly<Record<FlywheelQueueTabId, string>> = {
      active: `Active (${activeN})`,
      blocked: formatFlywheelBlockedTabLabel(blockedN),
      landed: `Landed ${win} (${landedN})`,
      all: `All (${allN})`,
    };
    for (const [tabId, btn] of this._itemsTabBtns) {
      setText(btn, tabLabels[tabId]);
      setAttr(btn, 'aria-pressed', String(this._selectedStage === null && this._queueTab === tabId));
      setDataAttr(btn, 'tone', tabId === 'blocked' && blockedN > 0 ? 'danger' : null);
      if (tabId === 'blocked') {
        const tip = `Blocked tasks: ${formatFlywheelTasksBlocked(blockedN)}`;
        setAttr(btn, 'aria-label', tip);
        setTitle(btn, tip);
      }
    }
    if (selectedLabel) {
      const chipTxt = this._selectedStage === 'landed' ? `Landed (${win}) ×` : `${selectedLabel} ×`;
      setText(this._itemsStageBtn!, chipTxt);
      setAttr(this._itemsStageBtn!, 'aria-label', `Clear ${selectedLabel} stage filter`);
      this._itemsStageBtn!.hidden = false;
    } else {
      this._itemsStageBtn!.hidden = true;
    }

    const filtered = d.items.filter((it) => {
      if (this._searchText && !matchesFlywheelSearchText(it, this._searchText)) return false;
      if (this._selectedStage !== null) return matchesStageChip(it, this._selectedStage);
      if (this._queueTab === 'active') return it.is_active;
      if (this._queueTab === 'blocked') return isBlockedItem(it);
      if (this._queueTab === 'landed') return !it.is_active || it.stage === 'landed';
      return true;
    });
    const expectedTotal =
      this._selectedStage === 'queued'
        ? s.queued
        : this._selectedStage === 'in_flight'
          ? s.in_flight
          : this._selectedStage === 'approved'
            ? s.approved
            : this._selectedStage === 'submitted'
              ? s.submitted
              : this._selectedStage === 'landed'
                ? landedN
                : this._queueTab === 'active'
                  ? activeN
                  : this._queueTab === 'blocked'
                    ? blockedN
                    : this._queueTab === 'landed'
                      ? landedN
                      : allN;
    const viewTotal = itemsTruncated ? Math.max(filtered.length, expectedTotal) : filtered.length;
    const viewCapped = itemsTruncated && viewTotal > filtered.length;
    const isLandedView =
      this._selectedStage === 'landed' ||
      (this._selectedStage === null && this._queueTab === 'landed');
    const visible = this._itemsShowAll ? filtered : filtered.slice(0, QUEUE_PAGE_SIZE);
    const multiExec = d.executors.filter((e) => e.active_count > 0 || e.landed_count > 0).length > 1;

    if (visible.length === 0) {
      let msg: string;
      if (viewCapped) {
        const itemNoun = viewTotal === 1 ? 'item' : 'items';
        const subject = isLandedView
          ? `${viewTotal} landed in the last ${win}`
          : selectedLabel
            ? `${viewTotal} ${selectedLabel.toLowerCase()} ${itemNoun}`
            : this._queueTab === 'blocked'
              ? formatFlywheelTasksBlocked(viewTotal)
              : `${viewTotal} ${this._queueTab} ${itemNoun}`;
        msg = `${subject} — omitted from this list (capped at first ${d.items.length} items, active first).`;
      } else if (d.items.length === 0 || (this._selectedStage === null && this._queueTab === 'all')) {
        msg = `No matching flywheel items (live or landed in the last ${win}).`;
      } else if (isLandedView) {
        msg = `No landed items in the last ${win}.`;
      } else if (selectedLabel) {
        msg = `No ${selectedLabel.toLowerCase()} items right now.`;
      } else if (this._queueTab === 'blocked') {
        msg = 'No blocked tasks right now.';
      } else {
        msg = `No ${this._queueTab} items right now.`;
      }
      setText(this._itemsEmpty!, msg);
      syncChildren(this._itemsList!, [this._itemsEmpty!]);
    } else {
      const seen = new Set<string>();
      const rowNodes: HTMLElement[] = [];
      for (const it of visible) {
        seen.add(it.id);
        const safeHref = it.url && isSafeUrl(it.url) ? it.url : null;
        const wantLink = safeHref !== null;
        let ref = this._itemRefs.get(it.id);
        if (!ref || ref.isLink !== wantLink) {
          const row = wantLink ? el(doc, 'a', 'fw-item-row') : el(doc, 'div', 'fw-item-row');
          row.dataset['itemId'] = it.id;
          if (row instanceof HTMLAnchorElement) {
            row.addEventListener('click', (ev) => {
              const targetHref = row.dataset['navHref'] ?? '';
              if (targetHref.startsWith('/?') && this._onNavigate && isPlainLeftClick(ev)) {
                ev.preventDefault();
                this._onNavigate(targetHref);
              }
            });
          }
          const top = el(doc, 'div', 'fw-item-top');
          const title = el(doc, 'span', 'fw-item-title');
          const right = el(doc, 'span', 'fw-item-right');
          const chip = el(doc, 'span', 'fw-chip');
          const age = el(doc, 'span', 'fw-item-age');
          right.append(chip, age);
          top.append(title, right);
          const blockerEl = el(doc, 'div', 'fw-item-blocker');
          blockerEl.hidden = true;
          const metaRow = el(doc, 'div', 'fw-item-meta');
          const prio = el(doc, 'span', 'fw-item-prio');
          const meta = el(doc, 'span', 'fw-item-meta-text');
          metaRow.append(prio, meta);
          row.append(top, blockerEl, metaRow);
          ref = { row, isLink: wantLink, title, chip, age, blocker: blockerEl, prio, meta };
          this._itemRefs.set(it.id, ref);
        }
        if (ref.row instanceof HTMLAnchorElement && safeHref) {
          if (ref.row.dataset['navHref'] !== safeHref) {
            ref.row.dataset['navHref'] = safeHref;
            ref.row.href = safeHref;
          }
        }
        setText(ref.title, it.title);
        if (ref.title.title !== it.title) ref.title.title = it.title;
        const blocked = isBlockedItem(it);
        const blocker = resolveFlywheelItemBlocker(it);
        const chipLabel = blocked
          ? (blocker && blocker.label !== 'Blocked' ? blocker.label : 'Blocked')
          : it.stage_label;
        setText(ref.chip, chipLabel);
        const tone = blocked
          ? (blocker ? blocker.tone : 'danger')
          : it.stage === 'landed'
            ? 'ok'
            : it.stage === 'approved'
              ? 'warn'
              : it.stage === 'in_review'
                ? 'info'
                : it.stage === 'working' || it.stage === 'submitted'
                  ? 'accent'
                  : null;
        setDataAttr(ref.chip, 'tone', tone);
        setTitle(ref.chip, blocked && blocker ? `Blocked · ${blocker.label}` : '');
        if (blocker) {
          ref.blocker.hidden = false;
          setDataAttr(ref.blocker, 'category', blocker.category);
          setDataAttr(ref.blocker, 'tone', blocker.tone);
          setText(ref.blocker, blocker.summary);
          setTitle(ref.blocker, blocker.summary);
        } else {
          ref.blocker.hidden = true;
          setDataAttr(ref.blocker, 'category', null);
          setDataAttr(ref.blocker, 'tone', null);
          setText(ref.blocker, '');
          setTitle(ref.blocker, '');
        }
        setText(ref.age, formatDur(it.stage_age_ms));
        setTitle(
          ref.age,
          it.stage === 'landed'
            ? `Landed ${formatDur(it.stage_age_ms)} ago · cycle ${formatDur(it.total_age_ms)}`
            : `In stage ${formatDur(it.stage_age_ms)} · total ${formatDur(it.total_age_ms)}`,
        );
        setText(ref.prio, `P${it.priority}`);
        setDataAttr(ref.prio, 'p0', it.priority === 0 ? 'true' : null);
        const metaParts = [it.id];
        if (multiExec) metaParts.push(it.executor_label);
        metaParts.push(it.source_label, it.batch_tier);
        if (it.change_ref) metaParts.push(`#${it.change_ref}`);
        setText(ref.meta, metaParts.join(' · '));
        rowNodes.push(ref.row);
      }
      if (this._itemRefs.size > 200) {
        for (const k of this._itemRefs.keys()) {
          if (!seen.has(k)) this._itemRefs.delete(k);
        }
      }
      syncChildren(this._itemsList!, rowNodes);
    }

    const canExpand = filtered.length > QUEUE_PAGE_SIZE;
    if (canExpand || (viewCapped && filtered.length > 0)) {
      this._itemsFoot!.hidden = false;
      setText(
        this._itemsFootMeta!,
        viewCapped
          ? `Showing ${visible.length} of ${filtered.length} loaded (${viewTotal} total; capped at ${d.items.length})`
          : `Showing ${visible.length} of ${filtered.length}`,
      );
      this._itemsMoreBtn!.hidden = !canExpand;
      setText(
        this._itemsMoreBtn!,
        this._itemsShowAll
          ? 'Show fewer'
          : viewCapped
            ? `Show ${filtered.length} loaded`
            : `Show all ${filtered.length}`,
      );
    } else {
      this._itemsFoot!.hidden = true;
    }

  }

  private _renderPlots(d: FlywheelDashboardData): void {
    const pPlot = this._pPlot!;
    const tPlot = this._tPlot!;
    const s = d.summary;
    const win = d.window;
    setText(this._pHeadMeta!, `${win} · ${s.active_wip} WIP now`);
    for (const [modeId, btn] of this._pModeBtns) {
      setAttr(btn, 'aria-pressed', String(this._pressureMode === modeId));
    }

    const windowChanged = this._lastPlotWindow !== null && this._lastPlotWindow !== d.window;
    this._lastPlotWindow = d.window;
    if (windowChanged) {
      pPlot.setZoom(null, false);
      tPlot.setZoom(null, false);
    }

    const xDomain = computeFlywheelXDomain(d);
    const xAxis: AxisSpec = {
      type: 'time',
      domain: xDomain,
      tickFormat: (v: number, span: number) => formatFlywheelTimeTick(v, span),
    };

    const pSig = computePressureSeriesSig(d, this._pressureMode, xDomain);
    if (pSig !== this._lastPressureSig) {
      this._lastPressureSig = pSig;
      const pBuckets = d.pressure_series.buckets;
      const pBms =
        Number.isFinite(d.pressure_series.bucket_ms) && d.pressure_series.bucket_ms > 0
          ? d.pressure_series.bucket_ms
          : HOUR_MS;
      if (pBuckets.length > 0) {
        const xs = Float64Array.from(pBuckets, (b) => b.ts_ms);
        const totals = new Float64Array(pBuckets.length);
        let pMarks: PlotMark[];
        if (this._pressureMode === 'executor') {
          const pExecIds = collectPressureExecIds(d);
          pMarks = pExecIds.map((eid, idx) => {
            const exLabel = d.executors.find((e) => e.id === eid)?.label ?? eid;
            const ys = Float64Array.from(pBuckets, (b, bi) => {
              const sum = sumPressureExecBucket(b, eid);
              totals[bi] = (totals[bi] ?? 0) + sum;
              return sum;
            });
            return {
              type: 'area',
              curve: 'step',
              stack: true,
              tone: EXEC_TONES[idx % EXEC_TONES.length]!,
              label: exLabel,
              data: { x: xs, y: ys },
            };
          });
        } else {
          pMarks = PRESSURE_STAGE_DEFS.map((sd) => {
            const ys = Float64Array.from(pBuckets, (b, bi) => {
              const raw = b.by_stage[sd.key] ?? 0;
              const v = Number.isFinite(raw) && raw > 0 ? raw : 0;
              totals[bi] = (totals[bi] ?? 0) + v;
              return v;
            });
            return {
              type: 'area',
              curve: 'step',
              stack: true,
              tone: sd.tone,
              label: sd.label,
              data: { x: xs, y: ys },
            };
          });
        }
        let peakWip = 0;
        for (const v of totals) if (v > peakWip) peakWip = v;
        const pYAxis: AxisSpec = {
          domain: computeFlywheelYDomain(peakWip, 'count'),
          unit: 'items',
          label: 'items',
          grid: true,
          tickFormat: formatFlywheelCountTick,
        };
        pPlot.setProps({
          x: xAxis,
          y: pYAxis,
          syncKey: 'flywheel',
          brush: 'x',
          legend: true,
          marks: pMarks,
        });
        setText(
          this._pFootStrip!,
          `Peak ${Math.round(peakWip)} items (${win}) · ${formatDur(pBms)} buckets · local time`,
        );
      } else {
        const pYAxis: AxisSpec = {
          domain: [0, 4],
          unit: 'items',
          label: 'items',
          grid: true,
          tickFormat: formatFlywheelCountTick,
        };
        pPlot.setProps({
          x: xAxis,
          y: pYAxis,
          syncKey: 'flywheel',
          brush: 'none',
          legend: false,
          marks: [{ type: 'line', label: 'WIP', data: { x: new Float64Array(0), y: new Float64Array(0) } }],
        });
        setText(this._pFootStrip!, `0 items · ${d.window} window · local time`);
      }
    }

    const tBuckets = d.throughput_series.buckets;
    const tBms =
      Number.isFinite(d.throughput_series.bucket_ms) && d.throughput_series.bucket_ms > 0
        ? d.throughput_series.bucket_ms
        : HOUR_MS;
    let hasPartial = false;
    let completedCount = 0;
    let docsN = 0;
    let uiN = 0;
    let binN = 0;
    let otherN = 0;
    for (const b of tBuckets) {
      if (b.partial) hasPartial = true;
      else completedCount += 1;
      docsN += b.by_tier?.['docs'] ?? 0;
      uiN += b.by_tier?.['ui'] ?? 0;
      binN += b.by_tier?.['binary'] ?? 0;
      otherN += b.by_tier?.['other'] ?? 0;
    }
    if (s.landed_by_tier) {
      docsN = s.landed_by_tier['docs'] ?? 0;
      uiN = s.landed_by_tier['ui'] ?? 0;
      binN = s.landed_by_tier['binary'] ?? 0;
      otherN = s.landed_by_tier['other'] ?? 0;
    }
    const rollingSpan = completedCount > 0 ? `${formatDur(Math.min(3, completedCount) * tBms)} ` : '';
    const tMeta = `${formatRate(s.changes_per_hr)}/hr ${win} avg · ${formatRate(s.rolling_changes_per_hr)}/hr ${rollingSpan}rolling${hasPartial ? ' · current bar partial' : ''}`;
    setText(this._tHeadMeta!, tMeta);
    setTitle(this._tHeadMeta!, tMeta);
    setText(
      this._tTierStrip!,
      `Batch mix (${win}): Docs ${docsN} · UI ${uiN} · Binary ${binN}${
        otherN > 0 ? ` · Other ${otherN}` : ''
      } · ${formatDur(tBms)} buckets`,
    );

    const tSig = computeThroughputSeriesSig(d, xDomain);
    if (tSig !== this._lastThroughputSig) {
      this._lastThroughputSig = tSig;
      if (tBuckets.length > 0) {
        const bHrs = Math.max(1 / 60, tBms / HOUR_MS);
        const x0 = Float64Array.from(tBuckets, (b) => b.ts_ms);
        const x1 = Float64Array.from(tBuckets, (b) => b.ts_ms + tBms * 0.88);
        const xMid = Float64Array.from(tBuckets, (b) => b.ts_ms + tBms * 0.44);
        const execIds = collectThroughputExecIds(d);
        const stackTotals = new Float64Array(tBuckets.length);
        const tMarks: PlotMark[] = [];
        execIds.forEach((eid, idx) => {
          const exLabel = d.executors.find((e) => e.id === eid)?.label ?? eid;
          const ys = Float64Array.from(tBuckets, (b, bi) => {
            const rate = computeBucketExecRate(b, eid, bHrs);
            stackTotals[bi] = (stackTotals[bi] ?? 0) + rate;
            return rate;
          });
          tMarks.push({
            type: 'bar',
            stack: true,
            tone: EXEC_TONES[idx % EXEC_TONES.length]!,
            x: 'x',
            x2: 'x2',
            y: 'y',
            label: exLabel,
            data: { x: x0, x2: x1, y: ys },
          });
        });
        const rolling = Float64Array.from(tBuckets, (b) =>
          Number.isFinite(b.rolling_avg_per_hr) && b.rolling_avg_per_hr > 0
            ? b.rolling_avg_per_hr
            : 0,
        );
        tMarks.push({
          type: 'line',
          tone: 'warn',
          label: 'Rolling avg',
          data: { x: xMid, y: rolling },
        });
        let maxRate = 0;
        for (let i = 0; i < tBuckets.length; i++) {
          const st = stackTotals[i] ?? 0;
          const rv = rolling[i] ?? 0;
          if (st > maxRate) maxRate = st;
          if (rv > maxRate) maxRate = rv;
        }
        const tYAxis: AxisSpec = {
          domain: computeFlywheelYDomain(maxRate, 'rate'),
          unit: '/hr',
          label: 'chg/hr',
          grid: true,
          tickFormat: formatFlywheelRateTick,
        };
        tPlot.setProps({
          x: xAxis,
          y: tYAxis,
          syncKey: 'flywheel',
          brush: 'x',
          legend: true,
          marks: tMarks,
        });
      } else {
        const tYAxis: AxisSpec = {
          domain: [0, 4],
          unit: '/hr',
          label: 'chg/hr',
          grid: true,
          tickFormat: formatFlywheelRateTick,
        };
        tPlot.setProps({
          x: xAxis,
          y: tYAxis,
          syncKey: 'flywheel',
          brush: 'none',
          legend: false,
          marks: [{ type: 'line', label: 'Rate', data: { x: new Float64Array(0), y: new Float64Array(0) } }],
        });
      }
    }
  }

  private _syncWinScopeNote(): void {
    const note = this._winScopeNote;
    if (!note) return;
    const healthHidden = this._healthUnavailable && !this._healthData && !this._healthError;
    setText(
      note,
      healthHidden
        ? 'Applies to this section & Landed counts'
        : 'Applies to this section & Landed counts · Project Health shows latest runs',
    );
  }

  private _renderHealthCard(doc: Document, nowMs: number): void {
    const card = this._healthCard;
    if (!card) return;
    this._healthRenderer.render({
      card,
      doc,
      nowMs,
      data: this._healthData,
      unavailable: this._healthUnavailable,
      error: this._healthError,
      runningSuite: this._healthRunningSuite,
      detailLoading: this._healthDetailLoading,
      fallbackPromotedRev: this._data?.lane_health.promote_lane.last_promoted_rev ?? null,
      onRunHealth: this._onRunHealth,
      onLoadFullHealth: this._onLoadFullHealth,
    });
    this._syncWinScopeNote();
  }
}

export function defineFlywheelView(): void {
  ensurePopoverDefined();
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_VIEW_TAG)) {
    customElements.define(IMP_FLYWHEEL_VIEW_TAG, ImpFlywheelView);
  }
}

/** Computes the Flywheel bottom-nav badge indicator from active pipeline WIP. */
export function computeFlywheelBadgeIndicator(
  data: FlywheelDashboardData,
): FlywheelBadgeIndicator | null {
  const wip = data.summary.active_wip;
  if (wip > 0) {
    return {
      tone: data.summary.bottleneck_stage === 'approved' ? 'warn' : 'accent',
      count: wip,
      cap: 99,
      tooltip: `Flywheel · ${wip} active`,
      ariaLabel: `Flywheel (${wip} active)`,
    };
  }
  return null;
}
