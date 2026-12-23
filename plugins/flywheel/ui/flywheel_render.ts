// plugins/flywheel/ui/flywheel_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer for the Flywheel dashboard (`/?view=flywheel`).
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O,
// zero raw-HTML wipes, zero timers/frame scheduling, and zero forced sync layout reads.
// Zero cross-plugin imports: depends only on `@imp/core/{focus,format}` and `@imp/components/*`.

import { hasOpenOverlay } from '@imp/core/focus';
import { formatNumber, isSafeUrl } from '@imp/core/format';
import { defineButton } from '@imp/components/button';
import { defineIcon } from '@imp/components/icon';
import { type AxisSpec, type ImpPlot, type PlotMark, definePlot } from '@imp/components/plot';
import { ImpPopover } from '@imp/components/popover';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import { defineStateCard } from '@imp/components/state_card';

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

export interface FlywheelHealthMetric {
  readonly id: string;
  readonly label: string;
  readonly value: number;
  readonly unit: string;
  readonly direction: string;
  readonly baseline: number | null;
  readonly target: number | null;
}

export interface FlywheelHealthViolation {
  readonly id?: string;
  readonly gate_id?: string;
  readonly title?: string;
  readonly summary?: string;
  readonly severity: string;
  readonly fingerprint: string;
  readonly detail: string;
  readonly path?: string | null;
}

export interface FlywheelHealthHistoryPoint {
  readonly ts_ms: number;
  readonly status: string;
  readonly ratchet_ok: boolean;
  readonly violation_count: number;
  readonly duration_ms: number;
}

export interface FlywheelHealthSuite {
  readonly suite_id: string;
  readonly label: string;
  readonly kind: string;
  readonly gate: string;
  readonly last_run_at_ms: number | null;
  readonly last_status: string;
  readonly last_error?: string | null;
  readonly ratchet_ok: boolean;
  readonly ratchet_failures?: readonly string[];
  readonly open_triage_count?: number;
  readonly open_violations_count?: number;
  readonly metrics: readonly FlywheelHealthMetric[];
  readonly open_violations: readonly FlywheelHealthViolation[];
  readonly history: readonly FlywheelHealthHistoryPoint[];
}

export interface FlywheelHealthData {
  readonly enabled: boolean;
  readonly now_ms: number;
  readonly ratchet_warn_pct: number;
  readonly open_triage_count: number;
  readonly suites: readonly FlywheelHealthSuite[];
}

export type FlywheelWindowId = '6h' | '24h' | '4d' | '7d';
/** Filter values accepted by the Flywheel triage queue status tabs. */
export type FlywheelTriageStatusFilter = 'pending' | 'accepted' | 'rejected' | 'deferred' | 'all';
/** Supported human triage decision actions. */
export type FlywheelTriageActionKind = 'accept' | 'reject' | 'defer';

/** Audit log entry attached to a Flywheel binding's triage history. */
export interface FlywheelTriageAuditEntry {
  readonly action: string;
  readonly actor: string;
  readonly at_ms: number;
  readonly revision: string;
  readonly executor?: string | null;
  readonly note?: string | null;
  readonly until_ms?: number | null;
}

/** Normalized Flywheel binding item returned by `/api/flywheel/triage`. */
export interface FlywheelTriageItem {
  readonly binding_id: string;
  readonly source_name: string;
  readonly source_label: string;
  readonly source_item_id: string;
  readonly dedup_key: string;
  readonly item_kind: string;
  readonly kind_badge: string;
  readonly kind_label: string;
  readonly author: string;
  readonly trusted_author: boolean;
  readonly title: string;
  readonly body?: string;
  readonly body_preview: string;
  readonly url: string | null;
  readonly labels: readonly string[];
  readonly file_scopes: readonly string[];
  readonly priority: number;
  readonly revision_fingerprint: string;
  readonly head_sha: string | null;
  readonly snapshot_id: string | null;
  readonly triage_status: 'pending' | 'accepted' | 'rejected' | 'deferred';
  readonly re_triage_reason: string | null;
  readonly prior_revision: string | null;
  readonly triaged_by: string | null;
  readonly triaged_at: number | null;
  readonly accepted_revision: string | null;
  readonly reason: string | null;
  readonly defer_until_ms: number | null;
  readonly executor_name: string | null;
  readonly execution_id: string | null;
  readonly execution_url: string | null;
  readonly execution_phase: string;
  readonly triage_audit?: readonly FlywheelTriageAuditEntry[];
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
}

/** Target executor option offered inside the Flywheel triage queue. */
export interface FlywheelTriageExecutorOption {
  readonly id: string;
  readonly label: string;
  readonly kind: string;
  readonly available: boolean;
}

/** Response payload returned by `GET /api/flywheel/triage`. */
export interface FlywheelTriageData {
  readonly status: FlywheelTriageStatusFilter;
  readonly source: string;
  readonly now_ms: number;
  readonly truncated?: boolean;
  readonly counts: {
    readonly pending: number;
    readonly accepted: number;
    readonly rejected: number;
    readonly deferred: number;
    readonly all: number;
  };
  readonly executors: readonly FlywheelTriageExecutorOption[];
  readonly sources: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
    readonly kind: string;
    readonly pending_count: number;
  }>;
  readonly items: readonly FlywheelTriageItem[];
}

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
  onTriageStatusChange?: (status: FlywheelTriageStatusFilter) => void;
  onTriageAction?: (req: {
    readonly bindingId: string;
    readonly action: FlywheelTriageActionKind;
    readonly expectedRevision: string;
    readonly executor?: string;
    readonly note?: string;
  }) => Promise<void>;
  onRefresh?: () => void;
  onRunHealth?: (suiteId?: string) => void;
  onNavigate?: (url: string) => void;
}

export interface FlywheelViewStatePatch {
  data?: FlywheelDashboardData | null;
  triage?: FlywheelTriageData | null;
  triageUnavailable?: boolean;
  triageLoading?: boolean;
  triageError?: string | null;
  triageStatus?: FlywheelTriageStatusFilter;
  loading?: boolean;
  error?: string | null;
  healthData?: FlywheelHealthData | null;
  healthUnavailable?: boolean;
  healthError?: string | null;
  healthRunningSuite?: string | null;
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

/** Returns canonical HTTPS href if safe for `<a href>`, or null for unsafe/non-HTTPS URLs. */
export function isSafeHttpsUrl(raw: string | null | undefined): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048 || /[\s\x00-\x1f\x7f]/.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'https:' || !parsed.hostname) return null;
    if (parsed.username || parsed.password) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

/** Formats a compact display prefix for a revision fingerprint. */
export function shortRev(rev: string | null | undefined): string {
  if (!rev) return '';
  if (rev.startsWith('pr:')) {
    const rest = rev.slice(3);
    const colon = rest.indexOf(':');
    return colon > 0 ? rest.slice(0, Math.min(8, colon)) : rest.slice(0, 10);
  }
  if (rev.startsWith('sha256:')) return rev.slice(7, 15);
  return rev.length > 18 ? `${rev.slice(0, 18)}…` : rev;
}

const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;
/** Default visible row cap for the Flywheel queue list before "Show all". */
export const FLYWHEEL_QUEUE_PAGE_SIZE = 25;
/** Default visible card cap (and increment) for the Flywheel triage queue. */
export const FLYWHEEL_TRIAGE_PAGE_SIZE = 20;
const QUEUE_PAGE_SIZE = FLYWHEEL_QUEUE_PAGE_SIZE;
const TRIAGE_PAGE_SIZE = FLYWHEEL_TRIAGE_PAGE_SIZE;

const DIRTY_STATUS = 1;
const DIRTY_LOADING = 2;
const DIRTY_PLOTS = 4;
const DIRTY_TABLES = 8;
const DIRTY_QUEUE = 16;
const DIRTY_TRIAGE = 32;
const DIRTY_HEALTH = 64;
const DIRTY_ALL =
  DIRTY_STATUS | DIRTY_LOADING | DIRTY_PLOTS | DIRTY_TABLES | DIRTY_QUEUE | DIRTY_TRIAGE | DIRTY_HEALTH;

const STAGE_CHIP_LABELS: Readonly<Record<FlywheelStageChipId, string>> = Object.freeze({
  queued: 'Queued',
  in_flight: 'In Flight',
  approved: 'Approved',
  submitted: 'Promoting',
  landed: 'Landed',
});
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
const DEFAULT_TRIAGE_EXEC_OPTIONS: readonly FlywheelTriageExecutorOption[] = Object.freeze([
  { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', available: true },
]);
const TRIAGE_TAB_DEFS: ReadonlyArray<readonly [FlywheelTriageStatusFilter, string]> = Object.freeze([
  ['pending', 'Pending'],
  ['accepted', 'Accepted'],
  ['deferred', 'Deferred'],
  ['rejected', 'Rejected'],
  ['all', 'All'],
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

function setBoolAttr(node: Element, name: string, on: boolean): void {
  if (node.hasAttribute(name) !== on) node.toggleAttribute(name, on);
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

function isBlockedItem(item: FlywheelQueueItem): boolean {
  return item.is_active && item.raw_status === 'blocked';
}

function isPlainLeftClick(ev: MouseEvent): boolean {
  return ev.button === 0 && !ev.metaKey && !ev.ctrlKey && !ev.shiftKey && !ev.altKey;
}

interface StatusTileRefs {
  readonly id: FlywheelStageChipId;
  readonly btn: HTMLButtonElement;
  readonly label: HTMLElement;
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

function computeHealthSuiteSig(suite: FlywheelHealthSuite): string {
  const effStatus = !suite.ratchet_ok ? 'fail' : suite.last_status;
  let sig = [
    suite.suite_id,
    suite.label,
    suite.kind,
    suite.gate,
    effStatus,
    suite.last_error ?? '',
  ].join('\x1f');
  const mLen = Math.min(4, suite.metrics.length);
  sig += `\x1eM${mLen}`;
  for (let i = 0; i < mLen; i++) {
    const m = suite.metrics[i]!;
    sig += `\x1f${m.label || m.id}:${m.value}:${m.unit}:${m.baseline ?? ''}:${m.target ?? ''}`;
  }
  const hStart = Math.max(0, suite.history.length - 12);
  sig += `\x1eH${suite.history.length - hStart}`;
  for (let i = hStart; i < suite.history.length; i++) {
    const pt = suite.history[i]!;
    sig += `\x1f${pt.ratchet_ok ? 1 : 0}:${pt.status}:${pt.violation_count}`;
  }
  const vLen = Math.min(2, suite.open_violations.length);
  sig += `\x1eV${vLen}`;
  for (let i = 0; i < vLen; i++) {
    const v = suite.open_violations[i]!;
    sig += `\x1f${v.summary || v.title || v.fingerprint}`;
  }
  return sig;
}

function computeTriageItemContentSig(item: FlywheelTriageItem): string {
  return [
    item.triage_status,
    item.re_triage_reason ?? '',
    item.kind_badge,
    item.kind_label,
    item.source_label,
    item.source_item_id,
    item.url ?? '',
    item.priority,
    item.author,
    item.trusted_author ? 1 : 0,
    item.title,
    item.body_preview,
    item.labels.slice(0, 6).join('\x1d'),
    item.file_scopes.slice(0, 4).join('\x1d'),
    item.revision_fingerprint,
    item.head_sha ?? '',
    item.snapshot_id ?? '',
    item.prior_revision ?? '',
    item.triaged_by ?? '',
    item.reason ?? '',
    item.execution_id ?? '',
    item.execution_url ?? '',
    item.execution_phase,
  ].join('\x1f');
}

interface ItemRowRefs {
  readonly row: HTMLElement;
  readonly isLink: boolean;
  readonly title: HTMLElement;
  readonly chip: HTMLElement;
  readonly age: HTMLElement;
  readonly prio: HTMLElement;
  readonly meta: HTMLElement;
}

interface HealthShellRefs {
  readonly emptyHead: HTMLElement;
  readonly emptyMeta: HTMLElement;
  readonly head: HTMLElement;
  readonly toggleBtn: HTMLButtonElement;
  readonly chev: HTMLElement;
  readonly summary: HTMLElement;
  readonly triageChip: HTMLElement;
  readonly runAllBtn: HTMLElement;
  readonly runAllLabel: Text;
  readonly errBanner: HTMLElement;
  readonly grid: HTMLElement;
}

interface HealthSuiteRefs {
  readonly box: HTMLElement;
  readonly head: HTMLElement;
  readonly title: HTMLElement;
  readonly sub: HTMLElement;
  readonly stChip: HTMLElement;
  readonly mList: HTMLElement;
  readonly spark: HTMLElement;
  readonly vList: HTMLElement;
  readonly foot: HTMLElement;
  readonly footMeta: HTMLElement;
  readonly runBtn: HTMLElement;
  readonly runLabel: Text;
  sig: string;
}

interface TriageShellRefs {
  readonly head: HTMLElement;
  readonly headLeft: HTMLElement;
  readonly toggleBtn: HTMLButtonElement;
  readonly chev: HTMLElement;
  readonly countChip: HTMLElement;
  readonly collapsedMeta: HTMLElement;
  readonly statusGroup: HTMLElement;
  readonly tabBtns: Map<FlywheelTriageStatusFilter, HTMLButtonElement>;
  readonly errBanner: HTMLElement;
  readonly emptyEl: HTMLElement;
  readonly list: HTMLElement;
  readonly foot: HTMLElement;
  readonly footMeta: HTMLElement;
  readonly moreBtn: HTMLButtonElement;
}

interface TriageActionBtnRef {
  readonly btn: HTMLElement;
  readonly labelNode: Text;
  readonly baseLabel: string;
}

interface TriageItemRefs {
  readonly itemEl: HTMLElement;
  readonly topRow: HTMLElement;
  readonly badges: HTMLElement;
  readonly rightMeta: HTMLElement;
  readonly ageEl: HTMLElement;
  readonly titleEl: HTMLElement;
  readonly bodyEl: HTMLElement;
  readonly tagStrip: HTMLElement;
  readonly revStrip: HTMLElement;
  readonly conflictEl: HTMLElement;
  actionsRow: HTMLElement | null;
  execSelect: ImpSelect | null;
  noteInput: HTMLInputElement | null;
  actionBtns: TriageActionBtnRef[];
  contentSig: string;
  execOptsSig: string;
  currentRevision: string;
  hasBody: boolean;
  hasTags: boolean;
}

export class ImpFlywheelView extends HTMLElement {
  private _scroll: HTMLElement | null = null;
  private _wrap: HTMLElement | null = null;
  private _stateCard: HTMLElement | null = null;
  private _dashboardRoot: HTMLElement | null = null;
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
  private _triageCard: HTMLElement | null = null;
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
  private _triageShell: TriageShellRefs | null = null;
  private _triageRefs = new Map<string, TriageItemRefs>();
  private _triageVisibleLimit = TRIAGE_PAGE_SIZE;
  private _triageDeferredRender = false;
  private _triageRenderedStatus: FlywheelTriageStatusFilter | null = null;
  private _triage: FlywheelTriageData | null = null;
  private _triageUnavailable = false;
  private _triageLoading = false;
  private _triageError: string | null = null;
  private _triageStatus: FlywheelTriageStatusFilter = 'pending';
  private _triageExpanded: boolean | null = null;
  private _triageInFlight = new Set<string>();
  private _triageConflicts = new Map<string, string>();
  private _triageDrafts = new Map<string, { executor?: string; note?: string }>();
  private _loading = true;
  private _error: string | null = null;
  private _healthShell: HealthShellRefs | null = null;
  private _healthSuiteRefs = new Map<string, HealthSuiteRefs>();
  private _healthData: FlywheelHealthData | null = null;
  private _healthUnavailable = false;
  private _healthError: string | null = null;
  private _healthRunningSuite: string | null = null;
  private _healthExpanded: boolean | null = null;
  private _window: FlywheelWindowId = '24h';
  private _executor = 'all';
  private _source = 'all';
  private _selectedStage: FlywheelStageChipId | null = null;
  private _queueTab: FlywheelQueueTabId = 'active';
  private _itemsShowAll = false;
  private _pressureMode: 'stage' | 'executor' = 'stage';
  private _onFilterChange: ((patch: { window?: FlywheelWindowId; executor?: string; source?: string }) => void) | null = null;
  private _onTriageStatusChange: ((status: FlywheelTriageStatusFilter) => void) | null = null;
  private _onTriageAction: ((req: {
    readonly bindingId: string;
    readonly action: FlywheelTriageActionKind;
    readonly expectedRevision: string;
    readonly executor?: string;
    readonly note?: string;
  }) => Promise<void>) | null = null;
  private _onRefresh: (() => void) | null = null;
  private _onRunHealth: ((suiteId?: string) => void) | null = null;
  private _onNavigate: ((url: string) => void) | null = null;

  connectedCallback(): void {
    defineIcon();
    defineButton();
    definePlot();
    ensurePopoverDefined();
    defineSelect();
    defineStateCard();
    if (!this._scroll) {
      const doc = this.ownerDocument;
      this._scroll = el(doc, 'div', 'fw-scroll');
      this._wrap = el(doc, 'div', 'fw-wrap');
      this._scroll.append(this._wrap);
      this.replaceChildren(this._scroll);
    }
    this._dirty = DIRTY_ALL;
    this._render();
  }

  connectedMoveCallback(): void {
    // Preserve mounted DOM and filter popover state across moveBefore().
  }

  disconnectedCallback(): void {
    this.closeFilters();
  }

  /** Closes the anchored Flywheel filter popover if currently open. */
  closeFilters(): void {
    if (this._filterPopover?.open) {
      this._filterPopover.hide();
    }
  }

  setCallbacks(cbs: FlywheelViewCallbacks): void {
    this._onFilterChange = cbs.onFilterChange ?? null;
    this._onTriageStatusChange = cbs.onTriageStatusChange ?? null;
    this._onTriageAction = cbs.onTriageAction ?? null;
    this._onRefresh = cbs.onRefresh ?? null;
    this._onRunHealth = cbs.onRunHealth ?? null;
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
          !this._triage &&
          prev.summary.pending_triage_count !== next.data.summary.pending_triage_count
        ) {
          dirty |= DIRTY_TRIAGE;
        }
        if (
          this._healthData &&
          this._healthData.suites.length > 0 &&
          Math.floor(prev.now_ms / 60_000) !== Math.floor(next.data.now_ms / 60_000)
        ) {
          dirty |= DIRTY_HEALTH;
        }
      }
    }
    if (next.triage !== undefined && next.triage !== this._triage) {
      this._triage = next.triage;
      dirty |= DIRTY_TRIAGE;
    }
    if (next.triageUnavailable !== undefined && next.triageUnavailable !== this._triageUnavailable) {
      this._triageUnavailable = next.triageUnavailable;
      dirty |= DIRTY_TRIAGE;
    }
    if (next.triageLoading !== undefined && next.triageLoading !== this._triageLoading) {
      this._triageLoading = next.triageLoading;
      dirty |= DIRTY_TRIAGE;
    }
    if (next.triageError !== undefined && next.triageError !== this._triageError) {
      this._triageError = next.triageError;
      dirty |= DIRTY_TRIAGE;
    }
    if (next.triageStatus !== undefined && next.triageStatus !== this._triageStatus) {
      this._triageStatus = next.triageStatus;
      this._triageVisibleLimit = TRIAGE_PAGE_SIZE;
      dirty |= DIRTY_TRIAGE;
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

  markTriageInFlight(bindingId: string, busy: boolean): void {
    const had = this._triageInFlight.has(bindingId);
    if (busy) this._triageInFlight.add(bindingId);
    else this._triageInFlight.delete(bindingId);
    if (had === busy) return;
    if (this.isConnected && this._triageCard) this._renderTriageSection();
    else this._dirty |= DIRTY_TRIAGE;
  }

  applyTriageResult(bindingId: string, item: FlywheelTriageItem | null): void {
    this._triageInFlight.delete(bindingId);
    this._triageConflicts.delete(bindingId);
    this._triageDrafts.delete(bindingId);
    if (item && this._triage) {
      const nextItems = this._triage.items.map((it) => (it.binding_id === bindingId ? item : it));
      this._triage = { ...this._triage, items: nextItems };
    }
    if (this.isConnected && this._triageCard) this._renderTriageSection();
    else this._dirty |= DIRTY_TRIAGE;
  }

  applyTriageConflict(bindingId: string, message: string, refreshed: FlywheelTriageItem | null): void {
    this._triageInFlight.delete(bindingId);
    this._triageConflicts.set(bindingId, message);
    if (refreshed && this._triage) {
      const exists = this._triage.items.some((it) => it.binding_id === bindingId);
      const nextItems = exists
        ? this._triage.items.map((it) => (it.binding_id === bindingId ? refreshed : it))
        : [refreshed, ...this._triage.items];
      this._triage = { ...this._triage, items: nextItems };
    }
    if (this.isConnected && this._triageCard) this._renderTriageSection();
    else this._dirty |= DIRTY_TRIAGE;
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
    const statusStrip = el(doc, 'div', 'fw-status-strip');
    const chipDefs: ReadonlyArray<readonly [FlywheelStageChipId, string]> = [
      ['queued', 'Queued'],
      ['in_flight', 'In Flight'],
      ['approved', 'Approved'],
      ['submitted', 'Promoting'],
      ['landed', 'Landed'],
    ];
    this._statusTiles = chipDefs.map(([id, labelText]) => {
      const btn = el(doc, 'button', 'fw-status-tile');
      btn.type = 'button';
      btn.dataset['stage'] = id;
      btn.setAttribute('aria-pressed', 'false');
      const head = el(doc, 'span', 'fw-tile-head');
      const label = el(doc, 'span', 'fw-tile-label', labelText);
      const value = el(doc, 'span', 'fw-tile-value', '0');
      head.append(label, value);
      const sub = el(doc, 'span', 'fw-tile-sub', '');
      btn.append(head, sub);
      btn.addEventListener('click', () => {
        this._selectedStage = this._selectedStage === id ? null : id;
        this._itemsShowAll = false;
        this._markAndRender(DIRTY_STATUS | DIRTY_QUEUE);
      });
      statusStrip.append(btn);
      return { id, btn, label, value, sub };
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
    statusGrid.append(statusStrip, statusReadout);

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

    // 3. Controls & Filters (single compact row + anchored Top-Layer filter popover)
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

    // 4 / 8. Human Triage Queue (CSS order promotes above charts when pending/errored)
    const triageCard = el(doc, 'section', 'fw-card fw-triage-card');
    triageCard.setAttribute('aria-label', 'Triage Queue');

    // 5. Two synced charts (updated in place without unmounting <imp-plot>)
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
    pHead.append(el(doc, 'h2', 'fw-card-title', 'Queueing Pressure'), pHeadRight);
    const pHost = el(doc, 'div', 'fw-plot-host');
    const pPlot = doc.createElement('imp-plot') as ImpPlot;
    pHost.append(pPlot);
    const pFootStrip = el(doc, 'div', 'fw-plot-foot');
    pCard.append(pHead, pHost, pFootStrip);

    const tCard = el(doc, 'article', 'fw-card fw-chart-card');
    const tHead = el(doc, 'div', 'fw-card-head');
    const tHeadMeta = el(doc, 'span', 'fw-card-meta');
    tHead.append(el(doc, 'h2', 'fw-card-title', 'Landing Throughput'), tHeadMeta);
    const tHost = el(doc, 'div', 'fw-plot-host');
    const tPlot = doc.createElement('imp-plot') as ImpPlot;
    tHost.append(tPlot);
    const tTierStrip = el(doc, 'div', 'fw-tier-strip');
    tCard.append(tHead, tHost, tTierStrip);
    chartsGrid.append(pCard, tCard);

    // 6. Mid split: dense Stage Dwell table + Executors & Sources table
    const midGrid = el(doc, 'section', 'fw-mid-grid');
    const funnelCard = el(doc, 'article', 'fw-card');
    const fHead = el(doc, 'div', 'fw-card-head');
    const funnelMeta = el(doc, 'span', 'fw-card-meta');
    fHead.append(el(doc, 'h2', 'fw-card-title', 'Stage Dwell'), funnelMeta);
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
    exHead.append(el(doc, 'h2', 'fw-card-title', 'Executors'), execMeta);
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

    // 7. Active-first Queue Items
    const itemsCard = el(doc, 'section', 'fw-card fw-items-card');
    const iHead = el(doc, 'div', 'fw-card-head');
    const iHeadLeft = el(doc, 'div', 'fw-card-head-left');
    const itemsStageBtn = el(doc, 'button', 'fw-link-btn');
    itemsStageBtn.type = 'button';
    itemsStageBtn.hidden = true;
    itemsStageBtn.addEventListener('click', clearStage);
    iHeadLeft.append(el(doc, 'h2', 'fw-card-title', 'Queue'), itemsStageBtn);
    const iTabs = el(doc, 'div', 'fw-seg-group');
    iTabs.setAttribute('role', 'group');
    iTabs.setAttribute('aria-label', 'Queue filter');
    for (const [tabId, tabLabel] of [
      ['active', 'Active'],
      ['blocked', 'Blocked'],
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

    // 4 / 9. Project Health Scorecard (promoted above charts on warn/fail/error)
    const healthCard = el(doc, 'section', 'fw-card fw-health-card');
    healthCard.setAttribute('aria-label', 'Project Health');

    dr.append(statusGrid, pulseCard, controls, triageCard, chartsGrid, midGrid, itemsCard, healthCard);
    this._dashboardRoot = dr;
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
    this._triageCard = triageCard;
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
    if (!btn) return;
    const rLabel = this._loading ? 'Syncing Flywheel' : 'Refresh Flywheel';
    setAttr(btn, 'aria-label', rLabel);
    setTitle(btn, rLabel);
    setDataAttr(btn, 'syncing', this._loading ? 'true' : null);
  }

  private _render(): void {
    const wrap = this._wrap;
    if (!wrap) return;
    const doc = this.ownerDocument;

    if (this._error && !this._data) {
      this._dirty = 0;
      this._renderStateCard(doc, wrap, 'danger', 'Unable to load Flywheel telemetry', this._error);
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
    if (dirty & DIRTY_LOADING) this._renderRefreshButton();
    if (dirty & DIRTY_TRIAGE) this._renderTriageSection();
    if (dirty & DIRTY_PLOTS) this._renderPlots(d);
    if (dirty & DIRTY_TABLES) this._renderTables(doc, d);
    if (dirty & DIRTY_QUEUE) this._renderQueue(doc, d);
    if (dirty & DIRTY_HEALTH) this._renderHealthCard(doc, d.now_ms);
  }

  private _renderStatusAndControls(doc: Document, d: FlywheelDashboardData): void {
    setDataAttr(this._dashboardRoot!, 'warming', d.warming ? 'true' : null);
    const s = d.summary;
    const qStage = d.stages.find((st) => st.id === 'queued');
    const aStage = d.stages.find((st) => st.id === 'approved');
    const bnStage = hasFlywheelBottleneck(s.bottleneck_stage) ? s.bottleneck_stage : null;
    const sl = d.lane_health.submit_lane;
    const pl = d.lane_health.promote_lane;
    const cb = d.lane_health.circuit_breaker;
    const mt = d.lane_health.merge_train ?? null;
    const ap = sl.active_prep ?? null;

    // 1. Single-row 5-chip Pipeline Status (updated in place for preserveDom)
    const queuedSub = `${s.todo_count} todo · ${s.blocked_count} blocked${
      qStage?.median_dwell_ms !== null && qStage?.median_dwell_ms !== undefined
        ? ` · p50 ${formatDur(qStage.median_dwell_ms)}`
        : ''
    }`;
    const inFlightSub = s.workers_max > 0
      ? `${s.workers_active}/${s.workers_max} w · ${s.in_review} r`
      : `${s.working} w · ${s.in_review} r`;
    const approvedSub = s.approved > 0
      ? `~${formatRate(s.rolling_changes_per_hr)}/hr${
          aStage?.median_dwell_ms !== null && aStage?.median_dwell_ms !== undefined
            ? ` · p50 ${formatDur(aStage.median_dwell_ms)}`
            : ''
        }`
      : 'clear';
    const promotingRefs = s.promoting_refs && s.promoting_refs.trim().length > 0 ? s.promoting_refs.trim() : null;
    const promotingSub = promotingRefs ?? (s.submitted > 0 ? `${s.submitted} promoting` : 'idle');
    const promotingDetail = pl.last_promoted_rev ? `${promotingSub} · last @${pl.last_promoted_rev}` : promotingSub;
    const landedSub = `${s.landed_today} today · +${s.landed_last_1h}/1h · ${formatRate(s.rolling_changes_per_hr)}/hr`;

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
      { id: 'approved', label: 'Approved', value: String(s.approved), sub: approvedSub, detail: s.approved > 0 ? `draining ${approvedSub}` : 'clear', tone: s.approved === 0 ? 'ok' : 'warn', bottleneck: bnStage === 'approved' },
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
      setText(ref.value, spec.value);
      setText(ref.sub, spec.sub);
      setDataAttr(ref.value, 'tone', spec.tone);
      setDataAttr(ref.btn, 'bottleneck', spec.bottleneck ? 'true' : null);
      setAttr(ref.btn, 'aria-pressed', String(isSel));
      const tip = `${spec.label}: ${spec.value} (${spec.detail})${spec.bottleneck ? ' — bottleneck' : ''}`;
      setTitle(ref.btn, tip);
      setAttr(ref.btn, 'aria-label', tip);
    }
    const readout = this._statusReadout!;
    if (selectedSpec) {
      setDataAttr(readout, 'selected', 'true');
      setText(this._statusReadoutText!, `${selectedSpec.label}: ${selectedSpec.value} · ${selectedSpec.detail}`);
      this._statusClearBtn!.hidden = false;
    } else {
      setDataAttr(readout, 'selected', null);
      const qPart = s.blocked_count > 0 ? `${s.blocked_count} blocked` : `${s.todo_count} todo`;
      const todayPart = s.landed_today !== s.landed_in_window ? ` · ${s.landed_today} today` : '';
      setText(
        this._statusReadoutText!,
        `${qPart} · ${inFlightSub}${todayPart} · +${s.landed_last_1h}/1h · ${formatRate(s.rolling_changes_per_hr)}/hr`,
      );
      this._statusClearBtn!.hidden = true;
    }

    // 2. Attention & Active Lanes pulse bar
    const cbOpen = cb.circuit_open === true || cb.state === 'open' || cb.external_pause_active === true;
    const cbWarn = cbOpen || cb.state !== 'closed' || cb.parked_count > 0;
    const hasTrain = Boolean(mt && (mt.batches_assembled > 0 || mt.peeled_conflicts > 0));
    const hasPeels = Boolean(mt && mt.peeled_conflicts > 0);
    const isIdle =
      !bnStage &&
      !cbWarn &&
      !hasPeels &&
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
          ? ` · ${s.blocked_count} blocked`
          : '';
      headline = `Bottleneck: ${bnReason}${blockedNote}`;
    } else if (cbWarn) {
      headline = `Breaker ${cb.state}${cb.parked_count > 0 ? ` (${cb.parked_count} parked)` : ''}`;
    } else {
      headline = 'Pipeline clear';
    }
    setText(this._bText!, headline);
    const hasCycle = s.median_cycle_ms !== null || s.p90_cycle_ms !== null;
    const warming = d.warming === true;
    this._bMeta!.hidden = isIdle && !hasCycle && !warming;
    const cycleTxt = hasCycle
      ? `Cycle p50 ${formatDur(s.median_cycle_ms)} · p90 ${formatDur(s.p90_cycle_ms)}`
      : 'Cycle —';
    setText(this._bMeta!, warming ? `${cycleTxt} · indexing history…` : cycleTxt);
    setTitle(
      this._bMeta!,
      `Computed in ${Math.round(d.compute_ms)}ms${warming ? ' (backfilling history)' : ''}`,
    );
    if (this._error) {
      setText(this._staleErr!, `Refresh failed: ${this._error} (showing last snapshot)`);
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
      if (hasTrain && mt) {
        const trainDetail = `${mt.batches_submitted}/${mt.batches_assembled} sub${
          mt.batches_promoted > 0 ? ` · ${mt.batches_promoted} prom` : ''
        }${mt.peeled_conflicts > 0 ? ` · ${mt.peeled_conflicts} peeled` : ''}`;
        const trainTitle = [
          `Merge train: ${mt.batches_assembled} assembled, ${mt.batches_submitted} submitted, ${mt.batches_promoted} promoted, ${mt.peeled_conflicts} peeled`,
          mt.last_prep_ms != null ? `prep ${formatDur(mt.last_prep_ms)}` : '',
          mt.last_verify_ms != null ? `verify ${formatDur(mt.last_verify_ms)}` : '',
          mt.last_submit_ms != null ? `submit ${formatDur(mt.last_submit_ms)}` : '',
          mt.last_promote_ms != null ? `promote ${formatDur(mt.last_promote_ms)}` : '',
        ].filter(Boolean).join(' · ');
        laneNodes.push(upsertLane('train', 'Train', trainDetail, mt.peeled_conflicts > 0 ? 'warn' : 'ok', trainTitle));
      }
      syncChildren(this._laneRows!, laneNodes);
    }

    // 3. Controls Row (keyed in-place updates)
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
    // 6a. Stage Dwell dense table (keyed in place)
    setText(this._funnelMeta!, `${d.window} window`);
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
      setText(ref.name, st.label);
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

    // 6b. Executors & Sources dense table (keyed in place)
    setText(this._execMeta!, `${d.executors.length} ${d.executors.length === 1 ? 'backend' : 'backends'}`);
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
      setText(this._sourcesStrip!, `Sources: ${srcTxt}`);
      this._sourcesStrip!.hidden = false;
    } else {
      this._sourcesStrip!.hidden = true;
    }

  }

  private _renderQueue(doc: Document, d: FlywheelDashboardData): void {
    const selectedLabel = this._selectedStage ? STAGE_CHIP_LABELS[this._selectedStage] : null;
    // 7. Active-first Queue Items (keyed in place, capped at QUEUE_PAGE_SIZE)
    let activeN = 0;
    let blockedN = 0;
    let landedN = 0;
    for (const it of d.items) {
      if (it.is_active) activeN += 1;
      if (isBlockedItem(it)) blockedN += 1;
      if (!it.is_active || it.stage === 'landed') landedN += 1;
    }
    const tabLabels: Readonly<Record<FlywheelQueueTabId, string>> = {
      active: `Active (${activeN})`,
      blocked: `Blocked (${blockedN})`,
      landed: `Landed (${landedN})`,
      all: `All (${d.items.length})`,
    };
    for (const [tabId, btn] of this._itemsTabBtns) {
      setText(btn, tabLabels[tabId]);
      setAttr(btn, 'aria-pressed', String(this._selectedStage === null && this._queueTab === tabId));
      setDataAttr(btn, 'tone', tabId === 'blocked' && blockedN > 0 ? 'danger' : null);
    }
    if (selectedLabel) {
      setText(this._itemsStageBtn!, `${selectedLabel} ×`);
      setAttr(this._itemsStageBtn!, 'aria-label', `Clear ${selectedLabel} stage filter`);
      this._itemsStageBtn!.hidden = false;
    } else {
      this._itemsStageBtn!.hidden = true;
    }

    const filtered = d.items.filter((it) => {
      if (this._selectedStage !== null) return matchesStageChip(it, this._selectedStage);
      if (this._queueTab === 'active') return it.is_active;
      if (this._queueTab === 'blocked') return isBlockedItem(it);
      if (this._queueTab === 'landed') return !it.is_active || it.stage === 'landed';
      return true;
    });
    const visible = this._itemsShowAll ? filtered : filtered.slice(0, QUEUE_PAGE_SIZE);
    const multiExec = d.executors.filter((e) => e.active_count > 0 || e.landed_count > 0).length > 1;

    if (visible.length === 0) {
      const msg =
        d.items.length === 0
          ? 'No matching flywheel items in this window.'
          : selectedLabel
            ? `No ${selectedLabel.toLowerCase()} items in this window.`
            : `No ${this._queueTab} items in this window.`;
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
          const metaRow = el(doc, 'div', 'fw-item-meta');
          const prio = el(doc, 'span', 'fw-item-prio');
          const meta = el(doc, 'span', 'fw-item-meta-text');
          metaRow.append(prio, meta);
          row.append(top, metaRow);
          ref = { row, isLink: wantLink, title, chip, age, prio, meta };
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
        setText(ref.chip, blocked ? 'Blocked' : it.stage_label);
        const tone = blocked
          ? 'danger'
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
        setText(ref.age, formatDur(it.stage_age_ms));
        setTitle(ref.age, `In stage ${formatDur(it.stage_age_ms)} · total ${formatDur(it.total_age_ms)}`);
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

    if (filtered.length > QUEUE_PAGE_SIZE) {
      this._itemsFoot!.hidden = false;
      setText(this._itemsFootMeta!, `Showing ${visible.length} of ${filtered.length}`);
      setText(this._itemsMoreBtn!, this._itemsShowAll ? 'Show fewer' : `Show all ${filtered.length}`);
    } else {
      this._itemsFoot!.hidden = true;
    }

  }

  private _renderPlots(d: FlywheelDashboardData): void {
    const pPlot = this._pPlot!;
    const tPlot = this._tPlot!;
    const s = d.summary;
    setText(this._pHeadMeta!, `WIP ${s.active_wip}`);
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
          `Peak ${Math.round(peakWip)} items · ${formatDur(pBms)} buckets · local time`,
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
    let docsN = 0;
    let uiN = 0;
    let binN = 0;
    let otherN = 0;
    for (const b of tBuckets) {
      if (b.partial) hasPartial = true;
      docsN += b.by_tier?.['docs'] ?? 0;
      uiN += b.by_tier?.['ui'] ?? 0;
      binN += b.by_tier?.['binary'] ?? 0;
      otherN += b.by_tier?.['other'] ?? 0;
    }
    setText(
      this._tHeadMeta!,
      `${formatRate(s.rolling_changes_per_hr)}/hr rolling${hasPartial ? ' · current bar partial' : ''}`,
    );
    setText(
      this._tTierStrip!,
      `Batch mix: Docs ${docsN} · UI ${uiN} · Binary ${binN}${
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

  private _ensureHealthShell(doc: Document): HealthShellRefs {
    if (this._healthShell) return this._healthShell;
    const emptyHead = el(doc, 'div', 'fw-card-head');
    const emptyMeta = el(doc, 'span', 'fw-inline-meta');
    emptyHead.append(el(doc, 'h2', 'fw-card-title', 'Project Health'), emptyMeta);

    const head = el(doc, 'div', 'fw-card-head');
    const hLeft = el(doc, 'div', 'fw-triage-head-left');
    const toggleBtn = el(doc, 'button', 'fw-triage-toggle');
    toggleBtn.type = 'button';
    const chev = doc.createElement('imp-icon');
    chev.setAttribute('name', 'chevron-right');
    chev.setAttribute('size', 'sm');
    chev.setAttribute('aria-hidden', 'true');
    toggleBtn.append(chev, el(doc, 'h2', 'fw-card-title', 'Project Health'));
    toggleBtn.addEventListener('click', () => {
      const cur = toggleBtn.getAttribute('aria-expanded') === 'true';
      this._healthExpanded = !cur;
      this._renderHealthCard(doc, this._data?.now_ms ?? Date.now());
    });
    const summary = el(doc, 'span', 'fw-chip');
    const triageChip = el(doc, 'span', 'fw-chip');
    triageChip.dataset['tone'] = 'warn';
    triageChip.hidden = true;
    hLeft.append(toggleBtn, summary, triageChip);

    const hRight = el(doc, 'div', 'fw-health-actions');
    const runAllBtn = doc.createElement('imp-button');
    runAllBtn.setAttribute('size', 'sm');
    runAllBtn.setAttribute('variant', 'ghost');
    const runAllLabel = doc.createTextNode('Run All');
    runAllBtn.append(runAllLabel);
    runAllBtn.addEventListener('click', () => {
      this._onRunHealth?.();
    });
    hRight.append(runAllBtn);
    head.append(hLeft, hRight);

    const errBanner = el(doc, 'div', 'fw-health-err');
    const grid = el(doc, 'div', 'fw-health-grid');
    this._healthShell = {
      emptyHead,
      emptyMeta,
      head,
      toggleBtn,
      chev,
      summary,
      triageChip,
      runAllBtn,
      runAllLabel,
      errBanner,
      grid,
    };
    return this._healthShell;
  }

  private _renderHealthCard(doc: Document, nowMs: number): void {
    const card = this._healthCard;
    if (!card) return;
    const h = this._healthData;
    if (this._healthUnavailable && !h && !this._healthError) {
      card.hidden = true;
      return;
    }
    card.hidden = false;

    const sh = this._ensureHealthShell(doc);
    const suites: readonly FlywheelHealthSuite[] = h && Array.isArray(h.suites) ? h.suites : [];
    const hasErr = Boolean(this._healthError);
    if (hasErr) setText(sh.errBanner, this._healthError!);

    let okN = 0;
    let warnN = 0;
    let failN = 0;
    for (const st of suites) {
      if (st.last_status === 'fail' || !st.ratchet_ok) failN += 1;
      else if (st.last_status === 'warn') warnN += 1;
      else if (st.last_status === 'pass') okN += 1;
    }
    const hasIssue = failN > 0 || warnN > 0 || this._healthError !== null;
    setDataAttr(card, 'priority', hasIssue ? 'high' : null);

    if (suites.length === 0) {
      setDataAttr(card, 'collapsed', hasErr ? 'false' : 'true');
      setText(sh.emptyMeta, h ? 'No suites configured' : 'Loading…');
      syncChildren(card, hasErr ? [sh.emptyHead, sh.errBanner] : [sh.emptyHead]);
      return;
    }

    const expanded = this._healthExpanded !== null ? this._healthExpanded : hasIssue;
    setDataAttr(card, 'collapsed', expanded ? 'false' : 'true');
    setAttr(sh.toggleBtn, 'aria-expanded', String(expanded));
    setAttr(sh.chev, 'name', expanded ? 'chevron-down' : 'chevron-right');
    setText(sh.summary, `${okN} pass · ${warnN} warn · ${failN} fail`);
    setDataAttr(sh.summary, 'tone', failN > 0 ? 'danger' : warnN > 0 ? 'warn' : okN > 0 ? 'ok' : 'accent');
    if (h && h.open_triage_count > 0) {
      setText(sh.triageChip, `${h.open_triage_count} open triage`);
      sh.triageChip.hidden = false;
    } else {
      sh.triageChip.hidden = true;
    }
    const running = this._healthRunningSuite;
    const allTxt = running === '__all__' ? 'Running…' : 'Run All';
    if (sh.runAllLabel.data !== allTxt) sh.runAllLabel.data = allTxt;
    setBoolAttr(sh.runAllBtn, 'disabled', running !== null);

    if (!expanded) {
      syncChildren(card, hasErr ? [sh.head, sh.errBanner] : [sh.head]);
      return;
    }

    const seen = new Set<string>();
    const suiteNodes: HTMLElement[] = [];
    for (const suite of suites) {
      const sid = suite.suite_id;
      seen.add(sid);
      let ref = this._healthSuiteRefs.get(sid);
      if (!ref) {
        const box = el(doc, 'article', 'fw-health-suite');
        box.dataset['suiteId'] = sid;
        const head = el(doc, 'div', 'fw-health-suite-head');
        const titleWrap = el(doc, 'div', '');
        const title = el(doc, 'div', 'fw-health-suite-title');
        const sub = el(doc, 'div', 'fw-health-suite-sub');
        titleWrap.append(title, sub);
        const stChip = el(doc, 'span', 'fw-chip');
        head.append(titleWrap, stChip);
        const mList = el(doc, 'div', 'fw-health-metrics');
        const spark = el(doc, 'div', 'fw-health-spark');
        const vList = el(doc, 'div', 'fw-health-violations');
        const foot = el(doc, 'div', 'fw-health-foot');
        const footMeta = el(doc, 'span', '');
        const runBtn = doc.createElement('imp-button');
        runBtn.setAttribute('size', 'sm');
        runBtn.setAttribute('variant', 'ghost');
        const runLabel = doc.createTextNode('Run');
        runBtn.append(runLabel);
        runBtn.addEventListener('click', () => {
          this._onRunHealth?.(sid);
        });
        foot.append(footMeta, runBtn);
        ref = {
          box,
          head,
          title,
          sub,
          stChip,
          mList,
          spark,
          vList,
          foot,
          footMeta,
          runBtn,
          runLabel,
          sig: '',
        };
        this._healthSuiteRefs.set(sid, ref);
      }

      const sig = computeHealthSuiteSig(suite);
      if (sig !== ref.sig) {
        ref.sig = sig;
        const effStatus = !suite.ratchet_ok ? 'fail' : suite.last_status;
        setDataAttr(ref.box, 'status', effStatus);
        setText(ref.title, suite.label || sid);
        setText(ref.sub, `${suite.kind} · ${suite.gate}`);
        setText(ref.stChip, effStatus);
        setDataAttr(
          ref.stChip,
          'tone',
          effStatus === 'pass'
            ? 'ok'
            : effStatus === 'warn'
              ? 'warn'
              : effStatus === 'fail'
                ? 'danger'
                : null,
        );
        const parts: HTMLElement[] = [ref.head];
        if (suite.metrics.length > 0) {
          const rows: HTMLElement[] = [];
          for (const m of suite.metrics.slice(0, 4)) {
            const row = el(doc, 'div', 'fw-health-metric');
            const basePart =
              m.baseline !== null && m.baseline !== undefined ? ` / ${m.baseline}` : '';
            const targetPart =
              m.target !== null && m.target !== undefined ? ` → ${m.target}` : '';
            const valTxt = `${m.value}${m.unit ? ` ${m.unit}` : ''}${basePart}${targetPart}`;
            row.append(
              el(doc, 'span', 'fw-health-suite-sub', m.label || m.id),
              el(doc, 'span', 'fw-health-metric-val', valTxt),
            );
            rows.push(row);
          }
          ref.mList.replaceChildren(...rows);
          parts.push(ref.mList);
        }
        if (suite.history.length > 0) {
          const bars: HTMLElement[] = [];
          for (const pt of suite.history.slice(-12)) {
            const bar = el(doc, 'span', 'fw-health-bar');
            bar.dataset['status'] = !pt.ratchet_ok ? 'fail' : pt.status;
            bar.title = `${pt.status} · ${pt.violation_count} issues`;
            bars.push(bar);
          }
          ref.spark.replaceChildren(...bars);
          parts.push(ref.spark);
        }
        if (suite.open_violations.length > 0) {
          const vRows = suite.open_violations
            .slice(0, 2)
            .map((v) => el(doc, 'div', '', `• ${v.summary || v.title || v.fingerprint}`));
          ref.vList.replaceChildren(...vRows);
          parts.push(ref.vList);
        } else if (suite.last_error) {
          ref.vList.replaceChildren(el(doc, 'div', '', `• ${suite.last_error}`));
          parts.push(ref.vList);
        }
        parts.push(ref.foot);
        syncChildren(ref.box, parts);
      }

      const ageTxt = suite.last_run_at_ms
        ? `Ran ${formatDur(Math.max(0, nowMs - suite.last_run_at_ms))} ago`
        : 'Never run';
      const issueN =
        suite.open_triage_count ?? suite.open_violations_count ?? suite.open_violations.length;
      setText(ref.footMeta, issueN > 0 ? `${ageTxt} · ${issueN} open` : ageTxt);
      const oneTxt = running === sid ? 'Running…' : 'Run';
      if (ref.runLabel.data !== oneTxt) ref.runLabel.data = oneTxt;
      setBoolAttr(ref.runBtn, 'disabled', running !== null);
      suiteNodes.push(ref.box);
    }
    if (this._healthSuiteRefs.size > 64) {
      for (const k of this._healthSuiteRefs.keys()) {
        if (!seen.has(k)) this._healthSuiteRefs.delete(k);
      }
    }
    syncChildren(sh.grid, suiteNodes);
    syncChildren(card, hasErr ? [sh.head, sh.errBanner, sh.grid] : [sh.head, sh.grid]);
  }

  private _ensureTriageShell(doc: Document): TriageShellRefs {
    if (this._triageShell) return this._triageShell;
    const head = el(doc, 'div', 'fw-triage-head');
    const headLeft = el(doc, 'div', 'fw-triage-head-left');
    const toggleBtn = el(doc, 'button', 'fw-triage-toggle');
    toggleBtn.type = 'button';
    const chev = doc.createElement('imp-icon');
    chev.setAttribute('name', 'chevron-right');
    chev.setAttribute('size', 'sm');
    chev.setAttribute('aria-hidden', 'true');
    toggleBtn.append(chev, el(doc, 'h2', 'fw-card-title', 'Triage Queue'));
    toggleBtn.addEventListener('click', () => {
      const cur = toggleBtn.getAttribute('aria-expanded') === 'true';
      this._triageExpanded = !cur;
      this._renderTriageSection();
    });
    const countChip = el(doc, 'span', 'fw-chip fw-triage-count-chip');
    countChip.dataset['part'] = 'triage-pending';
    headLeft.append(toggleBtn, countChip);

    const collapsedMeta = el(doc, 'span', 'fw-inline-meta');
    const statusGroup = el(doc, 'div', 'fw-seg-group fw-triage-tabs');
    statusGroup.setAttribute('role', 'group');
    statusGroup.setAttribute('aria-label', 'Triage status filter');
    const tabBtns = new Map<FlywheelTriageStatusFilter, HTMLButtonElement>();
    for (const [tabId, tabLabel] of TRIAGE_TAB_DEFS) {
      const btn = el(doc, 'button', 'fw-seg-btn', `${tabLabel} (0)`);
      btn.type = 'button';
      btn.dataset['triageTab'] = tabId;
      btn.setAttribute('aria-pressed', 'false');
      btn.addEventListener('click', () => {
        if (this._triageStatus !== tabId) {
          this._triageStatus = tabId;
          this._triageExpanded = true;
          this._triageVisibleLimit = TRIAGE_PAGE_SIZE;
          this._renderTriageSection();
          this._onTriageStatusChange?.(tabId);
        }
      });
      tabBtns.set(tabId, btn);
      statusGroup.append(btn);
    }

    const errBanner = el(doc, 'div', 'fw-triage-conflict');
    errBanner.setAttribute('role', 'alert');
    const emptyEl = el(doc, 'div', 'fw-tile-sub fw-triage-empty');
    const list = el(doc, 'div', 'fw-triage-list');
    const foot = el(doc, 'div', 'fw-items-foot fw-triage-foot');
    const footMeta = el(doc, 'span', 'fw-inline-meta');
    const moreBtn = el(doc, 'button', 'fw-link-btn');
    moreBtn.type = 'button';
    moreBtn.dataset['triageMore'] = 'true';
    moreBtn.addEventListener('click', () => {
      const loaded = this._triage?.items.length ?? 0;
      if (this._triageVisibleLimit >= loaded) {
        this._triageVisibleLimit = TRIAGE_PAGE_SIZE;
      } else {
        this._triageVisibleLimit = Math.min(loaded, this._triageVisibleLimit + TRIAGE_PAGE_SIZE);
      }
      this._renderTriageSection();
    });
    foot.append(footMeta, moreBtn);

    this._triageShell = {
      head,
      headLeft,
      toggleBtn,
      chev,
      countChip,
      collapsedMeta,
      statusGroup,
      tabBtns,
      errBanner,
      emptyEl,
      list,
      foot,
      footMeta,
      moreBtn,
    };
    return this._triageShell;
  }

  private _ensureTriageItemActions(
    doc: Document,
    ref: TriageItemRefs,
    bindingId: string,
  ): HTMLElement {
    if (ref.actionsRow) return ref.actionsRow;
    const actionsRow = el(doc, 'div', 'fw-triage-actions');

    const execSelect = doc.createElement('imp-select') as ImpSelect;
    execSelect.className = 'fw-triage-select';
    execSelect.size = 'sm';
    execSelect.placeholder = 'Executor';
    execSelect.dataset['triageField'] = `${bindingId}:executor`;
    execSelect.addEventListener('imp-change', () => {
      const prev = this._triageDrafts.get(bindingId) ?? {};
      this._triageDrafts.set(bindingId, { ...prev, executor: execSelect.value });
    });

    const noteInput = doc.createElement('input');
    noteInput.type = 'text';
    noteInput.className = 'fw-triage-note';
    noteInput.dataset['triageField'] = `${bindingId}:note`;
    noteInput.placeholder = 'Optional note or reason…';
    noteInput.addEventListener('input', () => {
      const prev = this._triageDrafts.get(bindingId) ?? {};
      this._triageDrafts.set(bindingId, { ...prev, note: noteInput.value });
    });

    const btnRow = el(doc, 'div', 'fw-triage-btns');
    const actionBtns: TriageActionBtnRef[] = [];
    const mkActionBtn = (
      actionKind: FlywheelTriageActionKind,
      baseLabel: string,
      variant: 'primary' | 'ghost' | 'danger',
    ): HTMLElement => {
      const btn = doc.createElement('imp-button');
      btn.setAttribute('variant', variant);
      btn.setAttribute('size', 'sm');
      if (actionKind === 'reject') btn.setAttribute('tone', 'danger');
      btn.dataset['triageAction'] = actionKind;
      const labelNode = doc.createTextNode(baseLabel);
      btn.append(labelNode);
      btn.addEventListener('imp-action', () => {
        if (this._triageInFlight.has(bindingId)) return;
        const currentDraft = this._triageDrafts.get(bindingId);
        const execChoice = currentDraft?.executor ?? execSelect.value;
        const noteText = (currentDraft?.note ?? noteInput.value).trim();
        void this._onTriageAction?.({
          bindingId,
          action: actionKind,
          expectedRevision: ref.currentRevision,
          ...(execChoice ? { executor: execChoice } : {}),
          ...(noteText ? { note: noteText } : {}),
        });
      });
      actionBtns.push({ btn, labelNode, baseLabel });
      return btn;
    };

    btnRow.append(
      mkActionBtn('accept', 'Accept', 'primary'),
      mkActionBtn('defer', 'Defer', 'ghost'),
      mkActionBtn('reject', 'Reject', 'danger'),
    );
    actionsRow.append(execSelect, noteInput, btnRow);
    ref.actionsRow = actionsRow;
    ref.execSelect = execSelect;
    ref.noteInput = noteInput;
    ref.actionBtns = actionBtns;
    return actionsRow;
  }

  private _upsertTriageItem(
    doc: Document,
    item: FlywheelTriageItem,
    execOptions: readonly FlywheelTriageExecutorOption[],
    execOptsSig: string,
    nowMs: number,
  ): HTMLElement {
    let ref = this._triageRefs.get(item.binding_id);
    if (!ref) {
      const itemEl = el(doc, 'article', 'fw-triage-item');
      itemEl.dataset['bindingId'] = item.binding_id;
      const topRow = el(doc, 'div', 'fw-triage-item-top');
      const badges = el(doc, 'div', 'fw-triage-badges');
      const rightMeta = el(doc, 'div', 'fw-triage-meta-right');
      const ageEl = el(doc, 'span', 'fw-tile-sub');
      topRow.append(badges, rightMeta);
      const titleEl = el(doc, 'div', 'fw-triage-title');
      const bodyEl = el(doc, 'div', 'fw-triage-body');
      const tagStrip = el(doc, 'div', 'fw-triage-tags');
      const revStrip = el(doc, 'div', 'fw-triage-rev');
      const conflictEl = el(doc, 'div', 'fw-triage-conflict');
      conflictEl.setAttribute('role', 'alert');
      ref = {
        itemEl,
        topRow,
        badges,
        rightMeta,
        ageEl,
        titleEl,
        bodyEl,
        tagStrip,
        revStrip,
        conflictEl,
        actionsRow: null,
        execSelect: null,
        noteInput: null,
        actionBtns: [],
        contentSig: '',
        execOptsSig: '',
        currentRevision: item.revision_fingerprint,
        hasBody: false,
        hasTags: false,
      };
      this._triageRefs.set(item.binding_id, ref);
    }

    ref.currentRevision = item.revision_fingerprint;
    const contentSig = computeTriageItemContentSig(item);
    if (contentSig !== ref.contentSig) {
      ref.contentSig = contentSig;
      setDataAttr(ref.itemEl, 'status', item.triage_status);
      setDataAttr(ref.itemEl, 'retriage', item.re_triage_reason || null);

      const badgeNodes: HTMLElement[] = [];
      const kindChip = el(doc, 'span', 'fw-chip fw-triage-kind', item.kind_label);
      kindChip.dataset['kind'] = item.kind_badge;
      kindChip.dataset['tone'] =
        item.kind_badge === 'github_pr' || item.kind_badge === 'inbound_cl'
          ? 'accent'
          : item.kind_badge === 'github_issue'
            ? 'warn'
            : 'ok';
      badgeNodes.push(
        kindChip,
        el(doc, 'span', 'fw-triage-src', `${item.source_label} · ${item.source_item_id}`),
      );
      const safeHref = isSafeHttpsUrl(item.url);
      if (safeHref) {
        const ext = el(doc, 'a', 'fw-triage-ext-link', 'Open ↗');
        ext.href = safeHref;
        ext.target = '_blank';
        ext.rel = 'noopener noreferrer';
        ext.setAttribute('aria-label', `Open ${item.kind_label} ${item.source_item_id} in new tab`);
        badgeNodes.push(ext);
      }
      if (item.re_triage_reason === 'revision_changed') {
        const retriageChip = el(doc, 'span', 'fw-chip fw-triage-retriage', 'Updated since review');
        retriageChip.dataset['tone'] = 'warn';
        badgeNodes.push(retriageChip);
      } else if (item.re_triage_reason === 'defer_expired') {
        const retriageChip = el(doc, 'span', 'fw-chip fw-triage-retriage', 'Defer expired');
        retriageChip.dataset['tone'] = 'warn';
        badgeNodes.push(retriageChip);
      }
      ref.badges.replaceChildren(...badgeNodes);

      const rightNodes: HTMLElement[] = [
        el(doc, 'span', 'fw-chip', `P${item.priority}`),
        el(doc, 'span', 'fw-triage-author', `@${item.author}`),
      ];
      if (item.trusted_author) {
        const trChip = el(doc, 'span', 'fw-chip', 'trusted');
        trChip.dataset['tone'] = 'ok';
        rightNodes.push(trChip);
      }
      rightNodes.push(ref.ageEl);
      ref.rightMeta.replaceChildren(...rightNodes);

      setText(ref.titleEl, item.title);
      ref.hasBody = Boolean(item.body_preview);
      if (ref.hasBody) setText(ref.bodyEl, item.body_preview);

      ref.hasTags = item.labels.length > 0 || item.file_scopes.length > 0;
      if (ref.hasTags) {
        const pills: HTMLElement[] = [];
        for (const lbl of item.labels.slice(0, 6)) {
          pills.push(el(doc, 'span', 'fw-stage-exec-pill', lbl));
        }
        for (const scope of item.file_scopes.slice(0, 4)) {
          pills.push(el(doc, 'span', 'fw-stage-exec-pill', scope));
        }
        ref.tagStrip.replaceChildren(...pills);
      }

      const revNodes: HTMLElement[] = [];
      const revChip = el(doc, 'span', 'fw-triage-rev-pill', `rev ${shortRev(item.revision_fingerprint)}`);
      revChip.title = item.revision_fingerprint;
      revNodes.push(revChip);
      if (item.head_sha) {
        const shaChip = el(doc, 'span', 'fw-triage-rev-pill', `head ${item.head_sha.slice(0, 8)}`);
        shaChip.title = item.head_sha;
        revNodes.push(shaChip);
      }
      if (item.snapshot_id) {
        const snapChip = el(doc, 'span', 'fw-triage-rev-pill', `snap ${item.snapshot_id}`);
        snapChip.title = item.snapshot_id;
        revNodes.push(snapChip);
      }
      if (item.prior_revision) {
        const priorChip = el(doc, 'span', 'fw-triage-rev-pill', `prior ${shortRev(item.prior_revision)}`);
        priorChip.title = item.prior_revision;
        revNodes.push(priorChip);
      }
      if (item.triaged_by) {
        revNodes.push(
          el(
            doc,
            'span',
            'fw-tile-sub',
            `${item.triage_status} by ${item.triaged_by}${item.reason ? ` · "${item.reason}"` : ''}`,
          ),
        );
      }
      if (item.execution_id) {
        const safeExecHref =
          item.execution_url &&
          (item.execution_url.startsWith('/?view=') || isSafeHttpsUrl(item.execution_url))
            ? item.execution_url
            : null;
        if (safeExecHref) {
          const execLink = el(
            doc,
            'a',
            'fw-triage-ext-link',
            `${item.execution_id} (${item.execution_phase})`,
          );
          execLink.href = safeExecHref;
          if (safeExecHref.startsWith('/?')) {
            execLink.addEventListener('click', (ev) => {
              if (this._onNavigate && isPlainLeftClick(ev)) {
                ev.preventDefault();
                this._onNavigate(safeExecHref);
              }
            });
          } else {
            execLink.target = '_blank';
            execLink.rel = 'noopener noreferrer';
          }
          revNodes.push(execLink);
        } else {
          revNodes.push(
            el(doc, 'span', 'fw-tile-sub', `${item.execution_id} (${item.execution_phase})`),
          );
        }
      }
      ref.revStrip.replaceChildren(...revNodes);
    }

    setText(ref.ageEl, formatDur(Math.max(0, nowMs - item.updated_at_ms)));

    const parts: HTMLElement[] = [ref.topRow, ref.titleEl];
    if (ref.hasBody) parts.push(ref.bodyEl);
    if (ref.hasTags) parts.push(ref.tagStrip);
    parts.push(ref.revStrip);

    const conflictMsg = this._triageConflicts.get(item.binding_id);
    if (conflictMsg) {
      setText(ref.conflictEl, conflictMsg);
      parts.push(ref.conflictEl);
    }

    if (item.triage_status === 'pending' || item.triage_status === 'deferred') {
      const actionsRow = this._ensureTriageItemActions(doc, ref, item.binding_id);
      const execSelect = ref.execSelect!;
      const noteInput = ref.noteInput!;
      const busy = this._triageInFlight.has(item.binding_id);
      const draft = this._triageDrafts.get(item.binding_id);
      const selectedExecutor =
        draft?.executor ?? item.executor_name ?? execOptions[0]?.id ?? 'impromptu';
      const wantExec = execOptions.some((o) => o.id === selectedExecutor)
        ? selectedExecutor
        : (execOptions[0]?.id ?? '');
      const draftNote = draft?.note ?? '';

      setAttr(execSelect, 'aria-label', `Target executor for ${item.title}`);
      if (execSelect.disabled !== busy) execSelect.disabled = busy;
      if (ref.execOptsSig !== execOptsSig) {
        ref.execOptsSig = execOptsSig;
        execSelect.options = execOptions.map((o) => ({ value: o.id, label: o.label }));
      }
      if (execSelect.value !== wantExec) execSelect.value = wantExec;

      setAttr(noteInput, 'aria-label', `Triage note for ${item.title}`);
      if (noteInput.value !== draftNote && doc.activeElement !== noteInput) {
        noteInput.value = draftNote;
      }
      if (noteInput.disabled !== busy) noteInput.disabled = busy;

      for (const ab of ref.actionBtns) {
        setAttr(ab.btn, 'aria-label', `${ab.baseLabel} ${item.title}`);
        setBoolAttr(ab.btn, 'disabled', busy);
        const wantTxt = busy ? 'Working…' : ab.baseLabel;
        if (ab.labelNode.data !== wantTxt) ab.labelNode.data = wantTxt;
      }
      parts.push(actionsRow);
    }

    syncChildren(ref.itemEl, parts);
    return ref.itemEl;
  }

  private _renderTriageSection(): void {
    const card = this._triageCard;
    if (!card) return;
    const doc = this.ownerDocument;
    const t = this._triage;
    const counts = t?.counts ?? {
      pending: this._data?.summary.pending_triage_count ?? 0,
      accepted: 0,
      rejected: 0,
      deferred: 0,
      all: this._data?.summary.pending_triage_count ?? 0,
    };

    if (this._triageUnavailable && !t && !this._triageError && counts.pending === 0) {
      card.hidden = true;
      return;
    }
    card.hidden = false;

    const expanded =
      this._triageExpanded !== null
        ? this._triageExpanded
        : counts.pending > 0 || this._triageStatus !== 'pending' || this._triageError !== null;

    // Keep an open executor <imp-select> intact across live SSE refreshes.
    const openSelect =
      expanded && this._triageRenderedStatus === this._triageStatus
        ? card.querySelector<ImpSelect>('imp-select[open]')
        : null;
    if (openSelect) {
      if (!this._triageDeferredRender) {
        this._triageDeferredRender = true;
        openSelect.addEventListener(
          'imp-open-change',
          () => {
            if (!openSelect.open && this._triageDeferredRender && this.isConnected) {
              this._triageDeferredRender = false;
              queueMicrotask(() => {
                if (this.isConnected) this._renderTriageSection();
              });
            }
          },
          { once: true },
        );
      }
      return;
    }
    this._triageDeferredRender = false;
    this._triageRenderedStatus = this._triageStatus;

    const sh = this._ensureTriageShell(doc);
    setDataAttr(card, 'collapsed', expanded ? 'false' : 'true');
    setDataAttr(card, 'priority', counts.pending > 0 || this._triageError !== null ? 'high' : null);
    setAttr(sh.toggleBtn, 'aria-expanded', String(expanded));
    setAttr(sh.chev, 'name', expanded ? 'chevron-down' : 'chevron-right');
    setText(sh.countChip, `${counts.pending} pending`);
    setDataAttr(sh.countChip, 'tone', counts.pending > 0 ? 'warn' : null);

    if (!expanded) {
      setText(sh.collapsedMeta, counts.all > 0 ? `${counts.all} total` : 'Clear');
      syncChildren(sh.head, [sh.headLeft, sh.collapsedMeta]);
      syncChildren(card, [sh.head]);
      return;
    }

    for (const [tabId, tabLabel] of TRIAGE_TAB_DEFS) {
      const btn = sh.tabBtns.get(tabId)!;
      setText(btn, `${tabLabel} (${counts[tabId]})`);
      setAttr(btn, 'aria-pressed', String(this._triageStatus === tabId));
    }
    syncChildren(sh.head, [sh.headLeft, sh.statusGroup]);

    const bodyNodes: HTMLElement[] = [sh.head];
    if (this._triageError) {
      setText(sh.errBanner, this._triageError);
      bodyNodes.push(sh.errBanner);
    }

    const items = t?.items ?? [];
    if (items.length === 0) {
      const emptyMsg = this._triageLoading
        ? 'Loading triage queue…'
        : `No ${this._triageStatus === 'all' ? '' : `${this._triageStatus} `}items awaiting human triage.`;
      setText(sh.emptyEl, emptyMsg);
      bodyNodes.push(sh.emptyEl);
      syncChildren(card, bodyNodes);
      return;
    }

    const execOptions =
      t && t.executors.length > 0 ? t.executors : DEFAULT_TRIAGE_EXEC_OPTIONS;
    const execOptsSig = execOptions.map((o) => `${o.id}\x1f${o.label}`).join('\x1e');
    const nowMs = t?.now_ms ?? this._data?.now_ms ?? Date.now();
    const visibleCount = Math.min(items.length, this._triageVisibleLimit);
    const seen = new Set<string>();
    const itemNodes: HTMLElement[] = [];
    for (let i = 0; i < visibleCount; i++) {
      const item = items[i]!;
      seen.add(item.binding_id);
      itemNodes.push(this._upsertTriageItem(doc, item, execOptions, execOptsSig, nowMs));
    }
    if (this._triageRefs.size > 120) {
      for (const k of this._triageRefs.keys()) {
        if (!seen.has(k)) this._triageRefs.delete(k);
      }
    }
    syncChildren(sh.list, itemNodes);
    bodyNodes.push(sh.list);

    const tabTotal = Math.max(items.length, counts[this._triageStatus]);
    if (items.length > TRIAGE_PAGE_SIZE || (t?.truncated && tabTotal > items.length)) {
      const metaTxt =
        t?.truncated && tabTotal > items.length
          ? `Showing ${visibleCount} of ${tabTotal} (latest ${items.length} loaded)`
          : `Showing ${visibleCount} of ${items.length}`;
      setText(sh.footMeta, metaTxt);
      if (items.length > TRIAGE_PAGE_SIZE) {
        sh.moreBtn.hidden = false;
        const remaining = items.length - visibleCount;
        setText(
          sh.moreBtn,
          remaining > 0
            ? `Show ${Math.min(TRIAGE_PAGE_SIZE, remaining)} more`
            : 'Show fewer',
        );
      } else {
        sh.moreBtn.hidden = true;
      }
      bodyNodes.push(sh.foot);
    }

    syncChildren(card, bodyNodes);
  }
}

export function defineFlywheelView(): void {
  ensurePopoverDefined();
  defineSelect();
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_VIEW_TAG)) {
    customElements.define(IMP_FLYWHEEL_VIEW_TAG, ImpFlywheelView);
  }
}

/** Computes the Flywheel bottom-nav badge indicator, prioritizing pending human triage items. */
export function computeFlywheelBadgeIndicator(
  data: FlywheelDashboardData,
): FlywheelBadgeIndicator | null {
  const pendingTriage = data.summary.pending_triage_count ?? 0;
  const wip = data.summary.active_wip;
  if (pendingTriage > 0) {
    return {
      tone: 'warn',
      count: pendingTriage,
      cap: 99,
      tooltip:
        wip > 0
          ? `Flywheel · ${pendingTriage} pending triage · ${wip} active`
          : `Flywheel · ${pendingTriage} pending triage`,
      ariaLabel: `Flywheel (${pendingTriage} pending triage)`,
    };
  }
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
