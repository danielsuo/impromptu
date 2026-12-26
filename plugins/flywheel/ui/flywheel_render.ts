import '@imp/components/drawer';
import '@imp/components/popover';
import '@imp/components/sheet';
import { formatDuration, formatNumber, isSafeUrl } from '@imp/core/format';
import { attachDrag, rubberBand } from '@imp/core/gesture';
import { getMotionScale, hapticTick, withHydrating } from '@imp/core/motion';
import { signal } from '@imp/core/reactive';
import { resolveCommitBadge } from '@imp/core/state';
import { defineBadge } from '@imp/components/badge';
import type { ImpBadge } from '@imp/components/badge';
import type { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import { defineSelect } from '@imp/components/select';
import type { ImpSelect } from '@imp/components/select';
import { hasPageSearchHost, isPlainEscape, recoverFilterFocus, registerPageSearch, sanitizeNodeSearchTag, splitSearchTagTokens } from '@imp/components/omnibox_search';
import type { PageSearchItem, PageSearchTag } from '@imp/components/omnibox_search';
import type { ImpPopover } from '@imp/components/popover';
import { createStableScrollBody } from '@imp/components/scroll_helpers';
import type { StableScrollBodyHandle } from '@imp/components/scroll_helpers';
import type { ImpSheet } from '@imp/components/sheet';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';

type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown';

export type FlywheelQueueableTriageAction = 'defer' | 'reject' | 'reopen';
export type FlywheelConnectionState = 'live' | 'reconnecting' | 'offline';
export interface FlywheelQueuedTriageEntry {
  readonly clientOpId: string;
  readonly bindingId: string;
  readonly action: FlywheelQueueableTriageAction;
  readonly expectedRevision: string;
  readonly status: PendingStatus;
  readonly attempts?: number;
  readonly needsProbe?: boolean;
  readonly reason?: string;
  readonly untilMs?: number;
  readonly createdAt: number;
  readonly conflictReason?: string;
  readonly currentRevision?: string | null;
  readonly errorMessage?: string;
}

// plugins/flywheel/ui/flywheel_render.ts — Unified pure synchronous, dirty-gated, keyed DOM
// renderer for Flywheel page, Project Health scorecard, Suite drawer, and Glance summary.
// Enforced by `verifiers/doctor.sh` (`*_f.ts`): zero network/storage I/O, zero raw-HTML wipes,
// zero timers/frame scheduling, and zero forced sync layout reads. Zero cross-plugin imports.



/** Active sub-tab in the docked Suite Detail drawer (`specs/flywheel.md` §4.2). */
export type FlywheelSuiteDrawerTab = 'findings' | 'checks' | 'runs';

/** Number of findings rendered per page inside the Suite Detail drawer. */
const FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE = 12;
/** Maximum number of recent suite execution rows rendered in the Runs tab. */
const FLYWHEEL_HEALTH_RUNS_LIMIT = 12;
const DEFAULT_HEALTH_SUITE_SLOTS = 5;
const MAX_HEALTH_SUITE_SLOTS = 12;
const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;
const PATH_GRACE_MS = 5 * MINUTE_MS;
const MIN_CRON_BUDGET_MS = 30 * MINUTE_MS;
const DEFAULT_MANUAL_STALE_MS = 4 * HOUR_MS;
const MAX_ERROR_PREVIEW_CHARS = 140;
const RUN_ALL_CONFIRM_THRESHOLD = 3;
const MOBILE_FILTER_THRESHOLD = 6;
const TASK_REF_RE = /\btask-[a-z0-9][a-z0-9_-]*\b/gi;

export interface FlywheelTriageCounts {
  readonly pending: number;
  readonly fixing: number;
  readonly snoozed: number;
  readonly dismissed: number;
}

export interface FlywheelHealthSeverityCounts {
  readonly error: number;
  readonly warning: number;
  readonly info: number;
}

export interface FlywheelHealthGateSummary {
  readonly gate_id: string;
  readonly total: number;
  readonly error: number;
  readonly warning: number;
  readonly info: number;
}

export interface FlywheelHealthMetric {
  readonly id: string;
  readonly label: string;
  readonly description?: string | null;
  readonly value: number;
  readonly unit: string;
  readonly direction: string;
  readonly baseline: number | null;
  readonly target: number | null;
}

export interface FlywheelFindingResolution {
  readonly binding_id: string;
  readonly triage_status: 'pending' | 'accepted' | 'deferred' | 'rejected';
  readonly expected_revision?: string | null;
  readonly task_id?: string | null;
  readonly task_status?: string | null;
  readonly task_owner?: string | null;
  readonly change_ref?: string | null;
  readonly deferred_until_ms?: number | null;
  readonly reason?: string | null;
  readonly triaged_by?: string | null;
}

export interface FlywheelHealthViolation {
  readonly id?: string;
  readonly gate_id?: string;
  readonly title?: string;
  readonly summary?: string;
  readonly severity: string;
  readonly fingerprint: string;
  readonly detail?: string | null;
  readonly path?: string | null;
  readonly line?: number | null;
  readonly first_seen_ms?: number | null;
  readonly last_seen_ms?: number | null;
  readonly occurrence?: number | null;
  readonly binding_id?: string | null;
  readonly baseline_capped?: boolean;
  readonly referenced_task_ids?: readonly string[];
  readonly resolution?: FlywheelFindingResolution | null;
}

export interface FlywheelHealthHistoryPoint {
  readonly ts_ms: number;
  readonly status: string;
  readonly ratchet_ok: boolean;
  readonly violation_count: number;
  readonly duration_ms: number;
  readonly trigger?: string | null;
  readonly revision?: string | null;
  readonly promoted_rev?: number | null;
  readonly error_summary?: string | null;
  readonly severity_counts?: FlywheelHealthSeverityCounts | null;
  readonly metric_values?: Readonly<Record<string, number>> | null;
}

export type HealthDisplayStatus =
  | 'blocking_fail'
  | 'run_error'
  | 'needs_triage'
  | 'fixing'
  | 'advisory'
  | 'passing'
  | 'not_run';

export interface FlywheelHealthSuiteCounts {
  readonly unhandled_errors: number;
  readonly unhandled_warnings: number;
  readonly fixing: number;
  readonly snoozed: number;
  readonly dismissed: number;
  readonly baseline_capped: number;
  readonly over_limit: number;
  readonly within_limit: number;
  readonly above_goal: number;
  readonly at_goal: number;
}

export interface FlywheelHealthFreshnessPayload {
  readonly state: string;
  readonly label: string;
  readonly detail?: string | null;
  readonly next_due_at_ms?: number | null;
  readonly last_relevant_rev?: number | null;
  readonly fix_promoted_since_run?: boolean;
}

export interface FlywheelHealthSuite {
  readonly suite_id: string;
  readonly label: string;
  readonly description?: string | null;
  readonly kind: string;
  readonly gate: string;
  readonly enabled?: boolean;
  readonly configured?: boolean;
  readonly schedule_cron?: string | null;
  readonly trigger_paths?: readonly string[];
  readonly ratchet_file?: string | null;
  readonly timeout_secs?: number | null;
  readonly last_run_at_ms: number | null;
  readonly last_duration_ms?: number | null;
  readonly last_trigger?: string | null;
  readonly last_revision?: string | null;
  readonly last_promoted_rev?: number | null;
  readonly last_relevant_rev?: number | null;
  readonly last_relevant_at_ms?: number | null;
  readonly last_status: string;
  readonly last_error?: string | null;
  readonly has_ratchet?: boolean;
  readonly ratchet_ok: boolean;
  readonly ratchet_failures?: readonly string[];
  readonly ratchet_resolution?: FlywheelFindingResolution | null;
  readonly display_status?: HealthDisplayStatus | string | null;
  readonly display_subtext?: string | null;
  readonly freshness?: FlywheelHealthFreshnessPayload | null;
  readonly counts?: Partial<FlywheelHealthSuiteCounts> | null;
  readonly linked_tasks?: readonly string[];
  readonly triage_counts?: Partial<FlywheelTriageCounts> | null;
  readonly open_triage_count?: number;
  readonly open_violations_count?: number;
  readonly violation_counts?: FlywheelHealthSeverityCounts | null;
  readonly violation_gates?: readonly FlywheelHealthGateSummary[];
  readonly metrics: readonly FlywheelHealthMetric[];
  readonly open_violations: readonly FlywheelHealthViolation[];
  readonly history_count?: number;
  readonly history: readonly FlywheelHealthHistoryPoint[];
  readonly snapshot_version?: number | null;
}

export interface FlywheelHealthData {
  readonly enabled: boolean;
  readonly detail_full?: boolean;
  readonly now_ms: number;
  readonly ratchet_warn_pct: number;
  readonly current_promoted_rev?: number | null;
  readonly live_promoted_rev?: number | null;
  readonly open_triage_count: number;
  readonly triage_counts?: Partial<FlywheelTriageCounts> | null;
  readonly suites: readonly FlywheelHealthSuite[];
}

export type HealthTone = 'ok' | 'warn' | 'danger' | 'info' | 'accent' | 'neutral';
export type HealthMetricState = 'over_limit' | 'within_limit' | 'above_goal' | 'at_goal' | 'observed';
export type HealthFreshnessState =
  | 'retired'
  | 'disabled'
  | 'never'
  | 'stale'
  | 'current'
  | 'scheduled_ok';
export type HealthQuickFilter = 'all' | 'needs_triage' | 'fixing' | 'passing';

export interface ClassifiedHealthMetric {
  readonly metric: FlywheelHealthMetric;
  readonly state: HealthMetricState;
  readonly tone: HealthTone;
  readonly goalGap: boolean;
  readonly valueText: string;
  readonly statusText: string;
  readonly boundsText: string;
}

export interface HealthFreshness {
  readonly state: HealthFreshnessState;
  readonly label: string;
  readonly tone: HealthTone;
  readonly detail: string;
  readonly fixPromotedSinceRun: boolean;
}

export interface HealthSuiteDescriptor {
  readonly title: string;
  readonly gate: 'blocking' | 'triage' | 'advisory';
  readonly gateTag: string;
  readonly blocksLanding: boolean;
  readonly cadenceText: string;
}

export interface HealthSuitePresentation {
  readonly status: HealthDisplayStatus;
  readonly badgeLabel: string;
  readonly tone: HealthTone;
  readonly icon: string;
  readonly hasRatchet: boolean;
  readonly ratchetOk: boolean;
  readonly counts: FlywheelHealthSuiteCounts;
  readonly towardGoal: number;
  readonly actionCount: number;
  readonly summary: string;
  readonly subtext: string | null;
  readonly linkedTasks: readonly string[];
}

export interface ParsedHealthViolation {
  readonly severity: 'error' | 'warning' | 'info';
  readonly severityLabel: string;
  readonly tone: HealthTone;
  readonly gateId: string | null;
  readonly summary: string;
  readonly location: string | null;
  readonly baselineCapped: boolean;
  readonly taskRefs: readonly string[];
  readonly resolution: FlywheelFindingResolution | null;
}

export interface HealthOverviewSummary {
  readonly active: readonly FlywheelHealthSuite[];
  readonly inactive: readonly FlywheelHealthSuite[];
  readonly blockingCount: number;
  readonly errorCount: number;
  readonly needsTriageCount: number;
  readonly fixingCount: number;
  readonly advisoryCount: number;
  readonly passingCount: number;
  readonly notRunCount: number;
  readonly retiredCount: number;
  readonly disabledCount: number;
  readonly triageCounts: FlywheelTriageCounts;
}

export interface FlywheelHealthFindingAction {
  readonly kind: 'bound' | 'unbound';
  readonly action: 'accept' | 'defer' | 'reject' | 'reopen';
  readonly suiteId: string;
  readonly bindingId?: string;
  readonly expectedRevision?: string | null;
  readonly expectedVersion?: number | null;
  readonly gateId?: string | null;
  readonly fingerprints?: readonly string[];
  readonly reason?: string;
  readonly untilMs?: number;
}

export interface FlywheelHealthRenderInput {
  readonly card: HTMLElement;
  readonly doc: Document;
  readonly nowMs: number;
  readonly data: FlywheelHealthData | null;
  readonly dashboardHealthTriage: FlywheelTriageCounts | null;
  readonly unavailable: boolean;
  readonly error: string | null;
  readonly offline: boolean;
  readonly runningSuite: string | null;
  readonly busyKey: string | null;
  readonly detailLoading: boolean;
  readonly loadingVisible?: boolean;
  readonly expectedSuiteCount?: number | null;
  readonly fallbackPromotedRev: number | null;
  readonly activeSuiteId?: string | null;
  readonly mobileLayout?: boolean;
  readonly onRunHealth: ((opts: { suiteId?: string; onlyDue?: boolean; force?: boolean }) => void) | null;
  readonly onLoadFullHealth: (() => void) | null;
  readonly onTriageFinding: ((req: FlywheelHealthFindingAction) => void) | null;
  readonly onArchiveSuite: ((suiteId: string) => void) | null;
  readonly onSyncDag: ((taskIds: readonly string[]) => void) | null;
  readonly onSelectSuite: ((suiteId: string, opener?: HTMLElement | null) => void) | null;
  readonly onSelectTriage?: ((bindingId: string, opener?: HTMLElement | null) => void) | null;
  readonly onSelectTask?: ((taskId: string, opener?: HTMLElement | null) => void) | null;
  readonly onNavigate: ((url: string) => void) | null;
}

/** Dry-run DAG edge synchronization preview rendered inside Suite and Task drawers. */
export interface FlywheelSuiteDrawerDagPreview {
  readonly taskIds: readonly string[];
  readonly loading: boolean;
  readonly error: string | null;
  readonly cycleOk: boolean;
  readonly proposedEdges: ReadonlyArray<{ readonly src: string; readonly dst: string; readonly dst_terminal: boolean }>;
  readonly existingEdges: ReadonlyArray<{ readonly src: string; readonly dst: string; readonly dst_terminal: boolean }>;
  readonly cycleEdges: ReadonlyArray<{ readonly src: string; readonly dst: string }>;
  readonly unresolvedRefs: ReadonlyArray<{ readonly src: string; readonly dst: string; readonly reason: string }>;
  readonly autoUnblockTaskIds: readonly string[];
}

/** Pure synchronous render input for the Suite Detail drawer (`specs/flywheel.md` §4.2). */
export interface FlywheelSuiteDrawerInput {
  readonly doc: Document;
  readonly body: HTMLElement;
  readonly suite: FlywheelHealthSuite;
  readonly tab: FlywheelSuiteDrawerTab;
  readonly baselineOpen: boolean;
  readonly findingsPage: number;
  readonly expandedRunTs: number | null;
  readonly detailFull: boolean;
  readonly detailLoading: boolean;
  readonly nowMs: number;
  readonly promotedRev: number | null;
  readonly offline: boolean;
  readonly canQueueOfflineTriage?: boolean;
  readonly runningSuite: string | null;
  readonly busyKey: string | null;
  readonly armedArchive: boolean;
  readonly dagPreview: FlywheelSuiteDrawerDagPreview | null;
  readonly onSelectTab: (tab: FlywheelSuiteDrawerTab) => void;
  readonly onToggleBaseline: () => void;
  readonly onShowMoreFindings: () => void;
  readonly onToggleRunError: (tsMs: number) => void;
  readonly onRunHealth: ((opts: { suiteId?: string; onlyDue?: boolean; force?: boolean }) => void) | null;
  readonly onLoadFullHealth: (() => void) | null;
  readonly onTriageFinding: ((req: FlywheelHealthFindingAction) => void) | null;
  readonly onArchiveSuite: ((suiteId: string, ev: MouseEvent) => void) | null;
  readonly onPreviewDag: ((taskIds: readonly string[]) => void) | null;
  readonly onApplyDag: ((taskIds: readonly string[], ev: MouseEvent) => void) | null;
  readonly onSelectTask: (taskId: string, opener?: HTMLElement | null) => void;
  readonly onSelectTriage: (bindingId: string, opener?: HTMLElement | null) => void;
  readonly onNavigate: ((url: string) => void) | null;
  readonly diffEnabled: boolean;
  readonly mobileLayout?: boolean;
}

const STATUS_SORT_RANK: Readonly<Record<HealthDisplayStatus, number>> = Object.freeze({
  blocking_fail: 0,
  run_error: 1,
  needs_triage: 2,
  fixing: 3,
  advisory: 4,
  passing: 5,
  not_run: 6,
});

const QUICK_FILTERS: readonly { readonly id: HealthQuickFilter; readonly label: string }[] = Object.freeze([
  { id: 'all', label: 'All' },
  { id: 'needs_triage', label: 'Needs Triage' },
  { id: 'fixing', label: 'Fixing' },
  { id: 'passing', label: 'Passing' },
]);

function hEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (tag === 'button') (n as HTMLButtonElement).type = 'button';
  if (className) n.className = className;
  if (text !== undefined) n.textContent = text;
  return n;
}

function hBtn(doc: Document, className: string, text?: string): HTMLButtonElement {
  return hEl(doc, 'button', className, text);
}

function hChip(doc: Document, text: string, tone?: HealthTone, className = 'fw-chip'): HTMLSpanElement {
  const c = hEl(doc, 'span', className, text);
  if (tone) c.dataset['tone'] = tone;
  return c;
}

/** Creates a small `<imp-icon>` element shared across Flywheel renderers. */
function hIcon(doc: Document, name?: string, hidden = false): HTMLElement {
  const ic = doc.createElement('imp-icon');
  if (name) ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  if (hidden) ic.setAttribute('aria-hidden', 'true');
  return ic;
}

/** Syncs offline reason/queueable dataset attributes and tooltip text on a button. */
function setOfflineHint(
  btn: HTMLButtonElement,
  offline: boolean,
  queueable = false,
  onlineTitle?: string,
): void {
  setData(btn, 'offlineReason', offline && !queueable ? 'Needs connection' : null);
  setData(btn, 'offlineQueueable', offline && queueable ? 'true' : null);
  if (offline) btn.title = queueable ? 'Queues offline until reconnected' : 'Needs connection';
  else if (onlineTitle !== undefined) btn.title = onlineTitle;
}

export function setTxt(node: Node, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}

export function setData(node: HTMLElement, key: string, val: string | null): void {
  if (val === null) {
    if (key in node.dataset) delete node.dataset[key];
  } else if (node.dataset[key] !== val) {
    node.dataset[key] = val;
  }
}

export function syncKids(parent: HTMLElement, next: readonly HTMLElement[]): void {
  const cur = parent.children;
  if (cur.length === next.length && next.every((n, i) => cur[i] === n)) return;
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

/** Returns true when `v` is a finite number. */
export function isNum(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

/** Formats a count with a simple singular/plural English noun suffix. */
export function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? '' : 's'}`;
}

export function clampCount(v: unknown): number {
  return isNum(v) && v > 0 ? Math.floor(v) : 0;
}

function formatMetricNum(v: number, unit: string): string {
  if (!isNum(v)) return '—';
  const num = formatNumber(v, { maxDecimals: Number.isInteger(v) ? 0 : 2 });
  const u = unit.trim();
  if (!u || u === 'count') return num;
  return /^(%|ms|s|px|B|KB|MB)$/.test(u) ? `${num}${u}` : `${num} ${u}`;
}

function compactAge(ms: number): string {
  const clamped = Math.max(0, ms);
  if (clamped < MINUTE_MS) return `${Math.floor(clamped / 1000)}s`;
  if (clamped < HOUR_MS) return `${Math.floor(clamped / MINUTE_MS)}m`;
  if (clamped < DAY_MS) {
    const h = Math.floor(clamped / HOUR_MS);
    const m = Math.floor((clamped % HOUR_MS) / MINUTE_MS);
    return h < 6 && m > 0 ? `${h}h ${m}m` : `${h}h`;
  }
  return `${Math.floor(clamped / DAY_MS)}d`;
}

function humanizeId(id: string): string {
  const clean = id.trim().replace(/[_-]+/g, ' ');
  return clean ? clean.replace(/\b[a-z]/g, (c) => c.toUpperCase()) : 'Health Suite';
}

function normalizeGate(raw: string | null | undefined): 'blocking' | 'triage' | 'advisory' {
  const g = (raw ?? 'triage').trim().toLowerCase();
  return g === 'blocking' || g === 'advisory' ? g : 'triage';
}

export function normalizeTriageCounts(
  raw: Partial<FlywheelTriageCounts> | null | undefined,
  fallbackPending = 0,
): FlywheelTriageCounts {
  return {
    pending: clampCount(raw?.pending !== undefined ? raw.pending : fallbackPending),
    fixing: clampCount(raw?.fixing),
    snoozed: clampCount(raw?.snoozed),
    dismissed: clampCount(raw?.dismissed),
  };
}

function isHealthSuiteConfigured(suite: Pick<FlywheelHealthSuite, 'configured'>): boolean {
  return suite.configured !== false;
}

function isHealthSuiteActive(
  suite: Pick<FlywheelHealthSuite, 'enabled' | 'configured'>,
): boolean {
  return suite.configured !== false && suite.enabled !== false;
}

/** Estimates cadence interval (ms) for standard 5-field cron expressions (`specs/flywheel.md` §2.3). */
export function estimateHealthCronIntervalMs(expr: string | null | undefined): number | null {
  const parts = (expr ?? '').trim().split(/\s+/);
  if (parts.length !== 5) return null;
  const [min, hour, dom, , dow] = parts as [string, string, string, string, string];
  if (dom !== '*') return null;
  const isInt = (s: string): boolean => /^\d+$/.test(s);
  const step = (s: string, unit: number): number | null => {
    const n = Number(/^\*\/(\d+)$/.exec(s)?.[1]);
    return n > 0 ? n * unit : null;
  };
  if (dow === '*') {
    if (hour === '*') return isInt(min) ? HOUR_MS : step(min, MINUTE_MS);
    if (isInt(min)) return isInt(hour) ? DAY_MS : step(hour, HOUR_MS);
  } else if (isInt(min) && isInt(hour) && isInt(dow)) {
    return 7 * DAY_MS;
  }
  return null;
}

export function formatHealthCron(expr: string | null | undefined): string | null {
  const ms = estimateHealthCronIntervalMs(expr);
  if (ms !== null) {
    if (ms % DAY_MS === 0) return ms === DAY_MS ? 'Daily' : `Every ${ms / DAY_MS}d`;
    if (ms % HOUR_MS === 0) return ms === HOUR_MS ? 'Hourly' : `Every ${ms / HOUR_MS}h`;
    return `Every ${Math.round(ms / MINUTE_MS)}m`;
  }
  const trimmed = (expr ?? '').trim();
  return trimmed ? `Cron ${trimmed}` : null;
}

/**
 * Classifies one health metric strictly per `specs/flywheel.md` §2.3 (`OD-2`):
 * - `over_limit` iff a configured hard `baseline` was breached;
 * - `within_limit` when holding at or inside `baseline` (including `value === baseline` and `>= 80%`
 *   goal-to-limit span) — NEVER emits a proximity false warning;
 * - `above_goal` for unratcheted (`baseline === null`) goal-only metrics not yet at `target`;
 * - `at_goal` when `target` (or `0` ceiling) is met; `observed` when unbounded.
 */
export function classifyHealthMetric(metric: FlywheelHealthMetric): ClassifiedHealthMetric {
  const up = metric.direction.trim().toLowerCase() === 'up';
  const finite = isNum(metric.value);
  const val = finite ? metric.value : NaN;
  const lim = isNum(metric.baseline) ? metric.baseline : null;
  const tgt = isNum(metric.target) ? metric.target : null;
  const valueText = formatMetricNum(val, metric.unit);
  const missed = tgt !== null && finite && (up ? val < tgt : val > tgt);

  let [state, tone, statusText]: [HealthMetricState, HealthTone, string] = ['observed', 'neutral', 'Observed'];
  if (lim !== null) {
    if (!finite || (up ? val < lim : val > lim)) {
      const delta = finite ? Math.abs(val - lim) : NaN;
      [state, tone, statusText] = [
        'over_limit',
        'warn',
        isNum(delta) ? `Over limit (${up ? '-' : '+'}${formatMetricNum(delta, metric.unit)})` : 'Over limit',
      ];
    } else if (tgt !== null ? !missed : !up && lim === 0 && val <= 0) {
      [state, tone, statusText] = ['at_goal', 'ok', 'At goal'];
    } else {
      [state, tone, statusText] = ['within_limit', 'neutral', 'Within limit'];
    }
  } else if (tgt !== null && finite) {
    [state, tone, statusText] = missed
      ? ['above_goal', 'info', up ? 'Below goal' : 'Above goal']
      : ['at_goal', 'ok', 'At goal'];
  }

  const goalGap = state !== 'over_limit' && missed;
  const boundParts: string[] = [];
  if (lim !== null) boundParts.push(`limit ${formatMetricNum(lim, metric.unit)}`);
  if (tgt !== null) boundParts.push(`goal ${formatMetricNum(tgt, metric.unit)}`);

  return {
    metric,
    state,
    tone,
    goalGap,
    valueText,
    statusText,
    boundsText: boundParts.join(' · '),
  };
}

function describeHealthSuite(suite: FlywheelHealthSuite): HealthSuiteDescriptor {
  const gate = normalizeGate(suite.gate);
  const gateTag =
    gate === 'blocking' ? 'Blocks landing' : gate === 'advisory' ? 'Advisory' : 'Triage';
  const rawLabel = suite.label.trim();
  const title = rawLabel && rawLabel !== suite.suite_id ? rawLabel : humanizeId(suite.suite_id);
  const cron = formatHealthCron(suite.schedule_cron);
  const paths = suite.trigger_paths?.length ?? 0;
  const cadenceText =
    cron && paths > 0
      ? `${cron} + path changes`
      : cron
        ? cron
        : paths > 0
          ? 'On matching path changes'
          : 'Manual';
  return {
    title,
    gate,
    gateTag,
    blocksLanding: gate === 'blocking',
    cadenceText,
  };
}

/** Shortens verbose freshness labels for compact rows and chips (full text stays in `title`). */
export function compactHealthFreshnessLabel(label: string, short = false): string {
  const clean = label.trim().replace(/^Current\s*·\s*no matching changes since\s+(@\S+)$/i, 'Unchanged · $1');
  if (!short) return clean;
  return clean
    .replace(/^(Current|Unchanged)\s*·\s*@\S+$/i, '$1')
    .replace(/\s*·\s*(?:next|behind)\s+.+$/i, '');
}

/** Schedule- and path-aware suite freshness (`specs/flywheel.md` §2.3, Edge Case #3, `OD-8`). */
export function evaluateHealthFreshness(
  suite: FlywheelHealthSuite,
  nowMs: number,
  currentPromotedRev?: number | null,
): HealthFreshness {
  const mk = (
    state: HealthFreshnessState,
    label: string,
    detail: string,
    fixPromotedSinceRun = false,
  ): HealthFreshness => ({
    state,
    label,
    tone: state === 'stale' ? 'warn' : fixPromotedSinceRun ? 'accent' : 'neutral',
    detail,
    fixPromotedSinceRun,
  });
  const srv = suite.freshness;
  const srvLabel = typeof srv?.label === 'string' ? srv.label.trim() : '';
  if (srv && srvLabel) {
    const raw = srv.state.trim().toLowerCase();
    const state = (
      /^(retired|disabled|never|stale|scheduled_ok)$/.test(raw) ? raw : 'current'
    ) as HealthFreshnessState;
    return mk(state, srvLabel, (srv.detail ?? '').trim() || srvLabel, srv.fix_promoted_since_run === true);
  }
  if (!isHealthSuiteConfigured(suite)) {
    return mk('retired', 'Retired', 'Removed from configuration; historical snapshot kept until archived.');
  }
  if (!isHealthSuiteActive(suite)) {
    return mk('disabled', 'Disabled', 'Paused in configuration; excluded from active health counts.');
  }
  if (!isNum(suite.last_run_at_ms)) {
    return mk('never', 'Not run', 'No saved run yet.');
  }

  const refNow = isNum(nowMs) ? nowMs : suite.last_run_at_ms;
  const ageMs = Math.max(0, refNow - suite.last_run_at_ms);
  const age = compactAge(ageMs);
  const cronMs = estimateHealthCronIntervalMs(suite.schedule_cron);
  const hasCron = Boolean((suite.schedule_cron ?? '').trim());
  const hasPaths = (suite.trigger_paths?.length ?? 0) > 0;
  const pos = (v?: number | null): number | null => (v && v > 0 ? v : null);
  const lastRev = pos(suite.last_promoted_rev);
  const curRev = pos(currentPromotedRev);
  const relRev = pos(suite.last_relevant_rev);
  const cronBudget = cronMs !== null ? Math.max(MIN_CRON_BUDGET_MS, Math.round(cronMs * 1.5)) : null;

  // Path staleness compares strictly against `last_relevant_rev` (never unrelated promotions).
  const pathBehind =
    hasPaths &&
    relRev !== null &&
    (lastRev === null || relRev > lastRev) &&
    (suite.last_relevant_at_ms == null || refNow - suite.last_relevant_at_ms > PATH_GRACE_MS);

  if (hasCron && !hasPaths) {
    if (ageMs > (cronBudget ?? DEFAULT_MANUAL_STALE_MS)) {
      return mk('stale', `Stale · ${age} ago`, `Schedule overdue (last run ${age} ago).`);
    }
    const nextMs = cronMs !== null ? Math.max(0, suite.last_run_at_ms + cronMs - refNow) : 0;
    const label = nextMs > 0 ? `${age} ago · next ${compactAge(nextMs)}` : `${age} ago`;
    return mk('scheduled_ok', label, `On schedule (last run ${age} ago).`);
  }

  if (hasPaths) {
    if (pathBehind || (hasCron && cronBudget !== null && ageMs > cronBudget)) {
      return pathBehind && relRev
        ? mk('stale', `Stale · behind @${relRev}`, `Matching path promoted at @${relRev} (last checked ${lastRev ? `@${lastRev}` : `${age} ago`}).`)
        : mk('stale', `Stale · ${age} ago`, `Schedule overdue (last run ${age} ago).`);
    }
    const unchanged = lastRev !== null && curRev !== null && curRev > lastRev;
    return mk(
      'current',
      unchanged ? 'Current' : `Current · ${lastRev !== null ? `@${lastRev}` : `${age} ago`}`,
      unchanged
        ? `Current · no matching changes since @${lastRev} (live @${curRev}, ran ${age} ago).`
        : `Checked ${lastRev ? `at @${lastRev} ` : ''}(${age} ago).`,
    );
  }

  const stale = ageMs > DEFAULT_MANUAL_STALE_MS;
  return mk(stale ? 'stale' : 'current', `${stale ? 'Stale' : 'Current'} · ${age} ago`, `Last run ${age} ago.`);
}

/** Projects strict `ratchet_ok`, gate-aware `display_status`, honest badge, and 1-line summary. */
export function presentHealthSuite(suite: FlywheelHealthSuite): HealthSuitePresentation {
  const gate = normalizeGate(suite.gate);
  const hasRatchetFile = Boolean((suite.ratchet_file ?? '').trim());
  const linked = new Set<string>(suite.linked_tasks ?? []);

  const counts: Record<keyof FlywheelHealthSuiteCounts, number> = {
    unhandled_errors: 0,
    unhandled_warnings: 0,
    fixing: 0,
    snoozed: 0,
    dismissed: 0,
    baseline_capped: 0,
    over_limit: 0,
    within_limit: 0,
    above_goal: 0,
    at_goal: 0,
  };

  if (!isNum(suite.last_run_at_ms)) {
    return {
      status: 'not_run',
      badgeLabel: 'Not run',
      tone: 'neutral',
      icon: 'target',
      hasRatchet: suite.has_ratchet ?? hasRatchetFile,
      ratchetOk: true,
      counts,
      towardGoal: 0,
      actionCount: 0,
      summary: 'Awaiting first run',
      subtext: null,
      linkedTasks: [],
    };
  }

  let towardGoal = 0;
  let anyBaseline = false;
  for (const m of suite.metrics) {
    if (isNum(m.baseline)) anyBaseline = true;
    const cm = classifyHealthMetric(m);
    if (cm.state !== 'observed') counts[cm.state] += 1;
    if (cm.goalGap) towardGoal += 1;
  }

  const hasRatchet = suite.has_ratchet ?? (hasRatchetFile || anyBaseline);
  const hasMetricFailureText = (suite.ratchet_failures ?? []).some(
    (f) => f.includes('missing from HealthReport') || f.includes('regressed '),
  );
  // Strict hard-limit compliance: unratcheted findings and goal-only metrics never flip ratchet_ok false.
  const ratchetOk =
    counts.over_limit === 0 &&
    !hasMetricFailureText &&
    (suite.display_status !== undefined || (hasRatchet && suite.metrics.length === 0)
      ? suite.ratchet_ok !== false
      : true);

  const tallyRes = (res: FlywheelFindingResolution | null | undefined, inc: boolean): boolean => {
    const st = res?.triage_status;
    const key = st === 'accepted' ? 'fixing' : st === 'deferred' ? 'snoozed' : st === 'rejected' ? 'dismissed' : null;
    if (!key) return false;
    if (inc) counts[key] += 1;
    if (key === 'fixing' && res?.task_id) linked.add(res.task_id);
    return true;
  };

  let uInfo = 0;
  for (const v of suite.open_violations) {
    if (v.baseline_capped === true) {
      counts.baseline_capped += 1;
      continue;
    }
    if (tallyRes(v.resolution, true)) continue;
    const sev = v.severity.trim().toLowerCase();
    if (sev === 'error') counts.unhandled_errors += 1;
    else if (sev === 'info') uInfo += 1;
    else counts.unhandled_warnings += 1;
  }

  const sc = suite.counts;
  if (!sc && suite.open_violations.length === 0 && suite.violation_counts) {
    counts.unhandled_errors = clampCount(suite.violation_counts.error);
    counts.unhandled_warnings = clampCount(suite.violation_counts.warning);
    uInfo = clampCount(suite.violation_counts.info);
  }

  const ratchetBreachUnhandled = !ratchetOk && !tallyRes(suite.ratchet_resolution, !sc);

  if (sc) {
    for (const k of Object.keys(counts) as Array<keyof FlywheelHealthSuiteCounts>) {
      if (sc[k] !== undefined) counts[k] = clampCount(sc[k]);
    }
    towardGoal = Math.max(towardGoal, counts.within_limit + counts.above_goal);
  }

  const rawStatus = suite.last_status.trim().toLowerCase();
  const errText = (suite.last_error ?? '').trim();
  const isExecError = rawStatus === 'error' || errText.length > 0;
  const isRawFail = rawStatus === 'fail';
  const hasResolvedOrCapped =
    counts.fixing > 0 || counts.snoozed > 0 || counts.dismissed > 0 || counts.baseline_capped > 0;

  let status: HealthDisplayStatus;
  const srvStatus = typeof suite.display_status === 'string' ? suite.display_status.trim().toLowerCase() : '';
  if (Object.hasOwn(STATUS_SORT_RANK, srvStatus)) {
    const candidate = srvStatus as HealthDisplayStatus;
    // Enforce hard invariant: non-blocking suites NEVER render as red `blocking_fail`.
    status = candidate === 'blocking_fail' && gate !== 'blocking'
      ? (gate === 'advisory' ? 'advisory' : 'needs_triage')
      : candidate;
  } else if (gate === 'blocking') {
    status =
      isExecError || isRawFail || !ratchetOk || counts.unhandled_errors > 0
        ? 'blocking_fail'
        : counts.unhandled_warnings > 0
          ? 'advisory'
          : 'passing';
  } else if (gate === 'advisory') {
    status = isExecError
      ? 'run_error'
      : ratchetBreachUnhandled ||
          counts.unhandled_errors > 0 ||
          counts.unhandled_warnings > 0 ||
          uInfo > 0 ||
          (isRawFail && !hasResolvedOrCapped)
        ? 'advisory'
        : 'passing';
  } else {
    status = isExecError
      ? 'run_error'
      : ratchetBreachUnhandled || counts.unhandled_errors > 0 || (isRawFail && !hasResolvedOrCapped)
        ? 'needs_triage'
        : counts.fixing > 0
          ? 'fixing'
          : counts.unhandled_warnings > 0
            ? 'advisory'
            : 'passing';
  }

  const linkedTasks = [...linked];
  const breachTotal = counts.unhandled_errors + counts.over_limit;
  const advisoryTotal = counts.unhandled_errors + counts.unhandled_warnings + counts.over_limit + uInfo;

  const badgeMap: Record<HealthDisplayStatus, readonly [string, HealthTone, string, number, boolean?]> = {
    blocking_fail: ['Blocking', 'danger', 'x-circle', Math.max(1, breachTotal)],
    run_error: ['Check error', 'warn', 'alert-circle', 1],
    needs_triage: ['Needs triage', 'warn', 'inbox', Math.max(1, breachTotal), true],
    fixing: ['Fixing', 'accent', 'pinwheel', Math.max(1, counts.fixing || linkedTasks.length), true],
    advisory: ['Advisory', 'info', 'info', Math.max(1, advisoryTotal), true],
    passing: ['Passing', 'ok', 'check-circle', 0],
    not_run: ['Not run', 'neutral', 'target', 0],
  };
  const [baseLabel, tone, icon, actionCount, showCount] = badgeMap[status];
  const badgeLabel = showCount ? `${baseLabel} (${actionCount})` : baseLabel;

  const subParts: string[] = [];
  if (status === 'passing') {
    if (towardGoal > 0) subParts.push(`${towardGoal} toward goal`);
    if (counts.snoozed > 0) subParts.push(`${counts.snoozed} snoozed`);
  }
  const subtext =
    status === 'passing'
      ? ((suite.display_subtext ?? '').trim() || (subParts.length > 0 ? subParts.join(' · ') : null))
      : null;

  const summary = buildSuiteOneLine(suite, status, counts, towardGoal, linkedTasks, errText);

  return {
    status,
    badgeLabel,
    tone,
    icon,
    hasRatchet,
    ratchetOk,
    counts,
    towardGoal,
    actionCount,
    summary,
    subtext,
    linkedTasks,
  };
}

function buildSuiteOneLine(
  suite: FlywheelHealthSuite,
  status: HealthDisplayStatus,
  c: FlywheelHealthSuiteCounts,
  towardGoal: number,
  linkedTasks: readonly string[],
  errText: string,
): string {
  if (status === 'run_error' || (status === 'blocking_fail' && errText)) {
    const clean = errText.replace(/\s+/g, ' ').trim();
    if (clean) {
      return clean.length > MAX_ERROR_PREVIEW_CHARS
        ? `${clean.slice(0, MAX_ERROR_PREVIEW_CHARS - 1)}…`
        : clean;
    }
    return 'Suite command failed — re-run to verify';
  }

  const parts: string[] = [];
  if (c.over_limit > 0) parts.push(`${plural(c.over_limit, 'limit')} breached`);
  const unhandled = c.unhandled_errors + c.unhandled_warnings;
  if (unhandled > 0) {
    const lead = suite.open_violations.find(
      (v) => v.baseline_capped !== true && (!v.resolution || v.resolution.triage_status === 'pending'),
    );
    const leadText = (lead?.summary ?? lead?.title ?? '').replace(/\s+/g, ' ').trim();
    if (unhandled === 1 && leadText) {
      parts.push(leadText.length > 96 ? `${leadText.slice(0, 95)}…` : leadText);
    } else {
      const sevParts: string[] = [];
      if (c.unhandled_errors > 0) sevParts.push(plural(c.unhandled_errors, 'error'));
      if (c.unhandled_warnings > 0) sevParts.push(plural(c.unhandled_warnings, 'warning'));
      const topGate = suite.violation_gates?.[0]?.gate_id;
      parts.push(`${sevParts.join(', ')}${topGate && topGate !== 'general' ? ` (${topGate})` : ''}`);
    }
  }
  if (c.fixing > 0) {
    const taskHint = linkedTasks[0] ? ` (${linkedTasks[0]}${linkedTasks.length > 1 ? ` +${linkedTasks.length - 1}` : ''})` : '';
    parts.push(`${c.fixing} fixing${taskHint}`);
  }

  if (parts.length === 0) {
    const ratchetedTotal = suite.metrics.filter((m) => isNum(m.baseline)).length;
    if (ratchetedTotal > 0) {
      parts.push(`${plural(ratchetedTotal, 'limit')} OK`);
    } else if (suite.metrics.length > 0) {
      parts.push(`${plural(suite.metrics.length, 'check')} clean`);
    } else {
      parts.push(status === 'passing' ? 'Clean' : 'Needs review');
    }
    if (towardGoal > 0) parts.push(`${towardGoal} toward goal`);
    if (c.baseline_capped > 0) parts.push(`${c.baseline_capped} capped`);
  }

  if (c.snoozed > 0) parts.push(`${c.snoozed} snoozed`);
  if (c.dismissed > 0 && status === 'passing' && c.snoozed === 0 && towardGoal === 0) {
    parts.push(`${c.dismissed} dismissed`);
  }
  if (suite.last_duration_ms && suite.last_duration_ms >= 1000 && parts.length === 1 && status === 'passing') {
    parts.push(formatDuration(suite.last_duration_ms));
  }
  return parts.join(' · ');
}

function extractTaskRefs(text: string): readonly string[] {
  const out: string[] = [];
  for (const m of text.matchAll(TASK_REF_RE)) {
    const id = m[0].toLowerCase();
    if (!out.includes(id)) out.push(id);
  }
  return out;
}

export function parseHealthViolation(v: FlywheelHealthViolation): ParsedHealthViolation {
  const rawSev = v.severity.trim().toLowerCase();
  const severity: 'error' | 'warning' | 'info' =
    rawSev === 'error' ? 'error' : rawSev === 'info' ? 'info' : 'warning';
  const baselineCapped = v.baseline_capped === true;
  const tone: HealthTone = baselineCapped
    ? 'neutral'
    : severity === 'error'
      ? 'warn'
      : severity === 'warning'
        ? 'info'
        : 'neutral';
  const severityLabel = baselineCapped
    ? 'Capped'
    : severity === 'error'
      ? 'Error'
      : severity === 'warning'
        ? 'Warning'
        : 'Info';
  const gateId = (v.gate_id ?? '').trim() || null;
  const summary = ((v.summary ?? v.title ?? '').replace(/\s+/g, ' ').trim()) || gateId || v.fingerprint;
  const path = (v.path ?? '').trim();
  const location = path
    ? isNum(v.line) && v.line > 0
      ? `${path}:${Math.floor(v.line)}`
      : path
    : null;
  const refs = new Set<string>();
  for (const r of v.referenced_task_ids ?? []) {
    const clean = r.trim();
    if (clean) refs.add(clean);
  }
  for (const r of extractTaskRefs(summary)) refs.add(r);
  return {
    severity,
    severityLabel,
    tone,
    gateId,
    summary,
    location,
    baselineCapped,
    taskRefs: [...refs],
    resolution: v.resolution ?? null,
  };
}

export function summarizeHealthOverview(
  suites: readonly FlywheelHealthSuite[],
  rawTriage?: Partial<FlywheelTriageCounts> | null,
  fallbackPending = 0,
): HealthOverviewSummary {
  const active: FlywheelHealthSuite[] = [];
  const inactive: FlywheelHealthSuite[] = [];
  const by: Record<HealthDisplayStatus, number> = {
    blocking_fail: 0, run_error: 0, needs_triage: 0, fixing: 0, advisory: 0, passing: 0, not_run: 0,
  };
  let retiredCount = 0;
  let disabledCount = 0;

  for (const s of suites) {
    if (!isHealthSuiteActive(s)) {
      inactive.push(s);
      if (!isHealthSuiteConfigured(s)) retiredCount += 1;
      else disabledCount += 1;
    } else {
      active.push(s);
      by[presentHealthSuite(s).status] += 1;
    }
  }

  active.sort((a, b) =>
    STATUS_SORT_RANK[presentHealthSuite(a).status] - STATUS_SORT_RANK[presentHealthSuite(b).status] ||
    a.suite_id.localeCompare(b.suite_id),
  );
  inactive.sort((a, b) => a.suite_id.localeCompare(b.suite_id));

  return {
    active,
    inactive,
    blockingCount: by.blocking_fail,
    errorCount: by.run_error,
    needsTriageCount: by.needs_triage,
    fixingCount: by.fixing,
    advisoryCount: by.advisory,
    passingCount: by.passing,
    notRunCount: by.not_run,
    retiredCount,
    disabledCount,
    triageCounts: normalizeTriageCounts(rawTriage, fallbackPending),
  };
}

function matchesQuickFilter(status: HealthDisplayStatus, filter: HealthQuickFilter): boolean {
  if (filter === 'all') return true;
  if (filter === 'needs_triage') {
    return status === 'blocking_fail' || status === 'run_error' || status === 'needs_triage' || status === 'advisory';
  }
  if (filter === 'fixing') return status === 'fixing';
  return status === 'passing';
}

interface SuiteRowRefs {
  readonly row: HTMLElement;
  readonly badge: HTMLElement;
  readonly icon: HTMLElement;
  readonly badgeText: HTMLElement;
  readonly title: HTMLButtonElement;
  readonly gate: HTMLElement;
  readonly summary: HTMLElement;
  readonly recheck: HTMLElement;
  readonly freshness: HTMLElement;
  readonly triageBtn: HTMLButtonElement;
  readonly taskBtn: HTMLButtonElement;
  readonly runBtn: HTMLButtonElement;
  readonly runIcon: HTMLElement;
  readonly runLabel: HTMLElement;
  suiteId: string;
  taskId: string;
}

interface InactiveRowRefs {
  readonly row: HTMLElement;
  readonly state: HTMLElement;
  readonly title: HTMLButtonElement;
  readonly meta: HTMLElement;
  readonly actionBtn: HTMLButtonElement;
  suiteId: string;
  retired: boolean;
}

const SUITE_DRAWER_TABS: ReadonlyArray<{ readonly id: FlywheelSuiteDrawerTab; readonly label: string }> = Object.freeze([
  { id: 'findings', label: 'Findings' },
  { id: 'checks', label: 'Checks' },
  { id: 'runs', label: 'Runs' },
]);

const METRIC_STATE_ORDER: Readonly<Record<HealthMetricState, number>> = Object.freeze({
  over_limit: 0,
  above_goal: 1,
  within_limit: 2,
  at_goal: 3,
  observed: 4,
});

function splitLocationFile(loc: string): { file: string; line: number | null } | null {
  const clean = loc.trim();
  if (!clean || clean.includes('..') || /^https?:\/\//.test(clean)) return null;
  const m = clean.match(/^([A-Za-z0-9_./-]+\.[A-Za-z0-9]+)(?::(\d+))?(?::\d+)?$/);
  if (!m?.[1]) return null;
  const line = m[2] ? Number(m[2]) : null;
  return { file: m[1], line: isNum(line) && line > 0 ? line : null };
}

function formatMetricDelta(metric: FlywheelHealthMetric, history: readonly FlywheelHealthHistoryPoint[]): string | null {
  if (history.length < 2 || !isNum(metric.value)) return null;
  const sorted = [...history].sort((a, b) => b.ts_ms - a.ts_ms);
  const prev = sorted[1]?.metric_values?.[metric.id];
  if (!isNum(prev)) return null;
  const diff = metric.value - prev;
  if (Math.abs(diff) < 1e-6) return null;
  const sign = diff > 0 ? '+' : '−';
  const mag = formatNumber(Math.abs(diff), { maxDecimals: Number.isInteger(diff) ? 0 : 1 });
  return `${sign}${mag} vs prev`;
}

/** Compact Band 3b `Project Health` scorecard: 1 keyed compact row per active suite, zero card wall. */
export class FlywheelHealthRenderer {
  private _g = false;
  declare private _bX: HTMLElement | undefined;
  declare private _bO: HTMLElement | undefined;
  private _cM = new Map<HealthQuickFilter, HTMLButtonElement>();
  declare private _cf: HTMLButtonElement | undefined;
  declare private _ci: HTMLButtonElement | undefined;
  declare private _bL: HTMLElement | undefined;
  declare private _bD: HTMLElement | undefined;
  declare private _bf: HTMLElement | undefined;
  declare private _aM: HTMLElement | undefined;
  declare private _aa: HTMLElement | undefined;
  private _cD: HTMLElement[] = [];
  declare private _ai: HTMLElement | undefined;
  declare private _cA: HTMLElement | undefined;
  declare private _aU: HTMLElement | undefined;
  declare private _be: HTMLElement | undefined;
  declare private _de: HTMLButtonElement | undefined;
  declare private _cE: HTMLElement | undefined;
  declare private _cP: HTMLElement | undefined;
  declare private _aD: HTMLElement | undefined;
  declare private _aW: HTMLElement | undefined;
  declare private _cC: HTMLButtonElement | undefined;
  declare private _cT: HTMLElement | undefined;
  declare private _dc: HTMLElement | undefined;
  declare private _bE: HTMLElement | undefined;
  private _ag = new Map<string, SuiteRowRefs>();
  private _ak = new Map<string, InactiveRowRefs>();
  private _dk: HTMLElement[] = [];
  private _x: HealthQuickFilter = 'all';
  private _P = false;
  private _ab = false;
  private _T = false;
  private _w: string | null = null;
  private _n: FlywheelHealthRenderInput | null = null;
  private _co: string | null = null;
  private _bg: string | null = null;
  private _bM = 0;

  hasArmedAction(): boolean {
    return this._T || this._w !== null;
  }

  private _bT(): void {
    if (this._n) this.render(this._n);
  }

  private _cU(next: HealthQuickFilter): void {
    if (this._x === next) return;
    this._x = next;
    this.disarmActions();
    this._bT();
  }

  private _cB(): void {
    this._bM = 0;
    this._ag.clear();
    this._ak.clear();
    if (!this._g) return;
    for (const n of [this._bX!, this._aM!, this._ai!, this._aD!, this._bE!]) {
      syncKids(n, []);
    }
    for (const n of [this._aM!, this._ai!, this._aD!, this._be!, this._aW!]) {
      n.hidden = true;
    }
  }

  private _cL(): void {
    syncKids(this._aa!, []);
    this._aa!.hidden = true;
    for (const k of ['loading', 'reserved', 'emptySlots']) setData(this._bL!, k, null);
  }

  /** Disarms any pending `inline_double_tap` state (`specs/flywheel.md` §4.3); returns true when disarmed. */
  disarmActions(): boolean {
    if (!this.hasArmedAction()) return false;
    this._T = false;
    this._w = null;
    this._bT();
    return true;
  }

  closePopovers(): void {
    this.disarmActions();
  }

  /** Clears rendered suite DOM and cached input references on scope switch or sign-out. */
  reset(): void {
    this.disarmActions();
    this._n = null;
    this._co = null;
    this._bg = null;
    this._P = false;
    this._cB();
    if (!this._g) return;
    this._cL();
    this._bD!.hidden = true;
    setTxt(this._bf!, '');
  }

  /** Deep-link helper for `?section=health&focus=suite:<id>` (`specs/flywheel.md` §4.4). */
  focusSuite(suiteId: string): HTMLElement | null {
    const clean = suiteId.trim();
    if (!clean) return null;
    const active = this._ag.get(clean);
    if (active) return active.row;
    const inp = this._n;
    if (!inp?.data) return null;
    const target = inp.data.suites.find((s) => s.suite_id === clean);
    if (!target) return null;
    if (isHealthSuiteActive(target)) {
      let changed = false;
      if (this._x !== 'all') {
        this._x = 'all';
        changed = true;
      }
      if (inp.mobileLayout && !this._P && presentHealthSuite(target).status === 'passing') {
        this._P = true;
        changed = true;
      }
      if (changed) this.render(inp);
      return this._ag.get(clean)?.row ?? null;
    }
    if (!isHealthSuiteActive(target) && !this._ab) {
      this._ab = true;
      this.render(inp);
    }
    return this._ak.get(clean)?.row ?? null;
  }

  render(inp: FlywheelHealthRenderInput): void {
    this._n = inp;
    const { card, doc, data, unavailable, error } = inp;
    if ((unavailable && !data && !error) || (data && !data.enabled && data.suites.length === 0 && !error)) {
      card.hidden = true;
      this.closePopovers();
      return;
    }
    card.hidden = false;
    if (!this._g) this._by(card, doc);

    if (error !== this._co) {
      this._co = error;
      this._bg = null;
    }
    const body = this._bL!;
    const errBar = this._bD!;
    const showErr = Boolean(error) && (!data || error !== this._bg);
    if (showErr && error) {
      errBar.hidden = false;
      setData(errBar, 'overlay', data ? 'true' : null);
      setTxt(this._bf!, data ? error : `Project Health unavailable: ${error}`);
    } else {
      errBar.hidden = true;
      setData(errBar, 'overlay', null);
      setTxt(this._bf!, '');
    }

    const busyAll = inp.runningSuite === '__all__' || inp.runningSuite === '__due__';
    const canRun = Boolean(inp.onRunHealth) && !inp.offline && inp.runningSuite === null;
    const isMobile = inp.mobileLayout === true;

    if (!data) {
      this._cB();
      const rawExpected = inp.expectedSuiteCount;
      const slots =
        isNum(rawExpected) && rawExpected >= 0
          ? Math.min(MAX_HEALTH_SUITE_SLOTS, Math.floor(rawExpected))
          : DEFAULT_HEALTH_SUITE_SLOTS;
      setData(body, 'emptySlots', slots === 0 ? 'true' : null);
      body.style.setProperty('--_fw-suite-slots', String(slots));
      this._bO!.hidden = isMobile && slots <= MOBILE_FILTER_THRESHOLD && this._x === 'all';
      if (error) {
        setData(body, 'loading', null);
        setData(body, 'reserved', 'true');
        syncKids(this._aa!, []);
        this._aa!.hidden = true;
      } else {
        setData(body, 'loading', inp.loadingVisible ? 'skeleton' : 'quiet');
        setData(body, 'reserved', null);
        this._aa!.hidden = false;
        if (inp.loadingVisible) {
          const count = Math.max(1, slots);
          const skels: HTMLElement[] = [];
          for (let i = 0; i < count; i++) {
            let row = this._cD[i];
            if (!row) {
              row = hEl(doc, 'div', 'fw-health-skel-row');
              const sk = doc.createElement('imp-skeleton');
              sk.className = 'fw-skel';
              sk.setAttribute('variant', 'rect');
              sk.setAttribute('delay', '0');
              row.append(sk);
              this._cD.push(row);
            }
            skels.push(row);
          }
          syncKids(this._aa!, skels);
        } else {
          syncKids(this._aa!, []);
        }
      }
      this._cf!.disabled = !canRun;
      this._ci!.disabled = !canRun;
      return;
    }

    this._cL();

    const promotedRev = data.live_promoted_rev ?? data.current_promoted_rev ?? inp.fallbackPromotedRev;
    // Reconcile health triage counts identically with dashboard `health_triage_counts` when supplied.
    const triageRaw = data.triage_counts ?? inp.dashboardHealthTriage;
    const ov = summarizeHealthOverview(data.suites, triageRaw, data.open_triage_count);
    this._bM = ov.active.length;

    this._dA(doc, ov);

    for (const [fid, btn] of this._cM) {
      const active = fid === this._x;
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(btn, 'active', active ? 'true' : null);
    }

    const runDue = this._cf!;
    runDue.disabled = !canRun || ov.active.length === 0;
    setTxt(runDue, inp.runningSuite === '__due__' ? 'Running…' : 'Run Due');
    runDue.title = inp.offline ? 'Needs connection' : 'Run overdue and path-triggered health suites';

    const runAll = this._ci!;
    runAll.disabled = !canRun || ov.active.length === 0;
    if (!canRun) this._T = false;
    setTxt(
      runAll,
      inp.runningSuite === '__all__'
        ? 'Running…'
        : this._T
          ? 'Confirm Run All'
          : 'Run All',
    );
    setData(runAll, 'armed', this._T ? 'true' : null);
    runAll.title = inp.offline ? 'Needs connection' : 'Force re-run all active health suites';

    this._bO!.hidden = isMobile && ov.active.length <= MOBILE_FILTER_THRESHOLD && this._x === 'all';
    const collapsePassing = isMobile && this._x === 'all';
    const visible = ov.active.filter((s) => matchesQuickFilter(presentHealthSuite(s).status, this._x));
    const primarySuites: FlywheelHealthSuite[] = [];
    const foldedPassing: FlywheelHealthSuite[] = [];
    for (const suite of visible) {
      if (collapsePassing && presentHealthSuite(suite).status === 'passing') {
        foldedPassing.push(suite);
      } else {
        primarySuites.push(suite);
      }
    }

    const seen = new Set<string>();
    const mapRows = (arr: readonly FlywheelHealthSuite[]): HTMLElement[] =>
      arr.map((suite) => {
        seen.add(suite.suite_id);
        const refs = this._do(doc, suite.suite_id);
        this._dx(refs, suite, inp, promotedRev, busyAll);
        return refs.row;
      });
    const nextRows = mapRows(primarySuites);
    syncKids(this._aM!, nextRows);
    this._aM!.hidden = nextRows.length === 0;

    const passWrap = this._be!;
    const passList = this._aD!;
    const hasFolded = foldedPassing.length > 0;
    passWrap.hidden = !hasFolded;
    passList.hidden = !(hasFolded && this._P);
    if (hasFolded) {
      setTxt(
        this._cE!,
        primarySuites.length === 0
          ? (foldedPassing.length === 1 ? '1 suite passing' : `All ${foldedPassing.length} suites passing`)
          : `Passing suites (${foldedPassing.length})`,
      );
      this._de!.setAttribute('aria-expanded', String(this._P));
      this._cP!.setAttribute('name', this._P ? 'chevron-down' : 'chevron-right');
    }
    syncKids(passList, hasFolded && this._P ? mapRows(foldedPassing) : []);

    for (const sid of [...this._ag.keys()]) {
      if (!seen.has(sid)) this._ag.delete(sid);
    }

    if (nextRows.length === 0 && foldedPassing.length === 0) {
      const isFiltered = this._x !== 'all';
      const label = QUICK_FILTERS.find((f) => f.id === this._x)?.label ?? this._x;
      let sc = this._cA;
      if (!sc) {
        sc = doc.createElement('imp-state-card');
        this._cA = sc;
      }
      sc.setAttribute('kind', 'empty');
      setData(sc, 'filtered', isFiltered ? 'true' : 'false');
      sc.title = isFiltered ? 'No matching health suites' : 'No active health suites';
      sc.setAttribute(
        'description',
        isFiltered ? `No suites matching "${label}".` : 'No active health suites configured.',
      );
      if (isFiltered) {
        let acts = this._aU;
        if (!acts) {
          acts = hEl(doc, 'div');
          acts.dataset['slot'] = 'actions';
          const clearBtn = hBtn(doc, 'fw-btn', 'Clear filter');
          clearBtn.dataset['healthAction'] = 'clear-filter';
          clearBtn.dataset['action'] = 'clear-filter';
          clearBtn.addEventListener('click', () => this._cU('all'));
          acts.append(clearBtn);
          this._aU = acts;
        }
        if (acts.parentElement !== sc) sc.append(acts);
      } else if (this._aU?.parentElement === sc) {
        this._aU.remove();
      }
      syncKids(this._ai!, [sc]);
      this._ai!.hidden = false;
    } else {
      syncKids(this._ai!, []);
      this._ai!.hidden = true;
    }

    this._dm(doc, ov, inp, busyAll);
  }

  private _by(card: HTMLElement, doc: Document): void {
    defineSkeleton();
    defineStateCard();
    this._g = true;
    card.classList.add('fw-health-card');
    card.dataset['band'] = 'health';

    const head = hEl(doc, 'div', 'fw-health-head');
    const title = hEl(doc, 'h2', 'fw-section-title', 'Project Health');
    const chips = (this._bX = hEl(doc, 'div', 'fw-health-chips'));

    const ctrls = hEl(doc, 'div', 'fw-health-controls');
    const seg = (this._bO = hEl(doc, 'div', 'fw-seg'));
    seg.setAttribute('role', 'group');
    seg.setAttribute('aria-label', 'Filter health suites');
    for (const f of QUICK_FILTERS) {
      const b = hBtn(doc, 'fw-seg-btn', f.label);
      b.dataset['healthFilter'] = f.id;
      b.addEventListener('click', () => this._cU(f.id));
      this._cM.set(f.id, b);
      seg.append(b);
    }

    const runDue = (this._cf = hBtn(doc, 'fw-btn', 'Run Due'));
    runDue.dataset['healthAction'] = 'run-due';
    runDue.addEventListener('click', () => {
      this._T = false;
      this._n?.onRunHealth?.({ onlyDue: true });
    });

    const runAll = (this._ci = hBtn(doc, 'fw-btn', 'Run All'));
    runAll.dataset['healthAction'] = 'run-all';
    runAll.addEventListener('click', (ev) => {
      const cur = this._n;
      if (!cur?.onRunHealth || cur.offline) return;
      if (this._bM > RUN_ALL_CONFIRM_THRESHOLD) {
        if (!ev.isTrusted) return;
        if (!this._T) {
          this._T = true;
          this.render(cur);
          return;
        }
      }
      this._T = false;
      cur.onRunHealth({ force: true });
    });

    ctrls.append(seg, runDue, runAll);
    head.append(title, chips, ctrls);

    const body = (this._bL = hEl(doc, 'div', 'fw-health-body'));

    const errBar = (this._bD = hEl(doc, 'div', 'fw-inline-notice fw-health-notice'));
    errBar.dataset['tone'] = 'warn';
    errBar.setAttribute('role', 'status');
    errBar.hidden = true;
    const errText = (this._bf = hEl(doc, 'span', 'fw-notice-text'));
    const errDismiss = hBtn(doc, 'fw-icon-btn fw-notice-dismiss');
    errDismiss.dataset['healthAction'] = 'dismiss-error';
    errDismiss.setAttribute('aria-label', 'Dismiss health notice');
    errDismiss.append(hIcon(doc, 'x'));
    errDismiss.addEventListener('click', () => {
      if (!this._n?.error || !this._n.data) return;
      this._bg = this._n.error;
      this.render(this._n);
    });
    errBar.append(errText, errDismiss);

    const list = (this._aM = hEl(doc, 'div', 'fw-suite-list'));
    list.setAttribute('role', 'list');
    const slot = (this._aa = hEl(doc, 'div', 'fw-health-slot fw-skel-wrap'));
    slot.setAttribute('aria-hidden', 'true');
    slot.hidden = true;
    const empty = (this._ai = hEl(doc, 'div', 'fw-empty-slot'));
    empty.hidden = true;

    const mkFold = (kind: string, listCls: string, flip: () => void) => {
      const wrap = hEl(doc, 'div', `fw-${kind}-wrap`);
      const toggle = hBtn(doc, 'fw-disclosure-btn');
      toggle.dataset['healthAction'] = `toggle-${kind}`;
      toggle.setAttribute('aria-expanded', 'false');
      const icon = hIcon(doc, 'chevron-right');
      const label = hEl(doc, 'span', 'fw-disclosure-label');
      toggle.append(icon, label);
      toggle.addEventListener('click', () => {
        flip();
        this._bT();
      });
      const items = hEl(doc, 'div', listCls);
      wrap.hidden = items.hidden = true;
      wrap.append(toggle, items);
      return [wrap, toggle, icon, label, items] as const;
    };
    [this._be, this._de, this._cP, this._cE, this._aD] = mkFold(
      'passing',
      'fw-suite-list fw-passing-list',
      () => { this._P = !this._P; },
    );
    this._aD.setAttribute('role', 'list');
    [this._aW, this._cC, this._dc, this._cT, this._bE] = mkFold(
      'inactive',
      'fw-inactive-list',
      () => { this._ab = !this._ab; },
    );

    body.append(list, slot, empty, this._be, this._aW, errBar);
    card.replaceChildren(head, body);
  }

  private _dA(doc: Document, ov: HealthOverviewSummary): void {
    const specs: ReadonlyArray<readonly [number, string, HealthTone]> = [
      [ov.blockingCount, 'blocking', 'danger'],
      [ov.errorCount, 'check error', 'warn'],
      [ov.needsTriageCount, 'needs triage', 'warn'],
      [ov.fixingCount, 'fixing', 'accent'],
      [ov.advisoryCount, 'advisory', 'info'],
      [ov.passingCount, 'passing', 'ok'],
      [ov.notRunCount, 'not run', 'neutral'],
      [ov.needsTriageCount === 0 ? ov.triageCounts.pending : 0, 'to triage', 'warn'],
      [ov.triageCounts.snoozed, 'snoozed', 'neutral'],
    ];
    const nodes: HTMLElement[] = [];
    for (const [n, label, tone] of specs) {
      if (n <= 0) continue;
      const chip = (this._dk[nodes.length] ??= hChip(doc, ''));
      chip.dataset['tone'] = tone;
      setTxt(chip, `${n} ${label}`);
      nodes.push(chip);
    }
    syncKids(this._bX!, nodes);
  }

  private _do(doc: Document, suiteId: string): SuiteRowRefs {
    const hit = this._ag.get(suiteId);
    if (hit) return hit;

    const row = hEl(doc, 'div', 'fw-suite-row');
    row.setAttribute('role', 'listitem');
    row.dataset['suiteId'] = suiteId;
    row.dataset['fwNav'] = `suite:${suiteId}`;

    const badge = hEl(doc, 'span', 'fw-suite-badge');
    const icon = hIcon(doc);
    const badgeText = hEl(doc, 'span', 'fw-suite-badge-text');
    badge.append(icon, badgeText);

    const title = hBtn(doc, 'fw-suite-title');

    const gate = hEl(doc, 'span', 'fw-gate-tag');
    const summaryWrap = hEl(doc, 'div', 'fw-suite-summary-wrap');
    const summary = hEl(doc, 'span', 'fw-suite-summary');
    const recheck = hChip(doc, 'Fix landed · re-checking', 'accent');
    recheck.hidden = true;
    summaryWrap.append(summary, recheck);

    const freshness = hEl(doc, 'span', 'fw-suite-fresh');
    const meta = hEl(doc, 'div', 'fw-suite-meta');
    meta.append(summaryWrap, freshness);
    const actions = hEl(doc, 'div', 'fw-row-actions');

    const triageBtn = hBtn(doc, 'fw-btn', 'Triage');
    triageBtn.dataset['suiteAction'] = 'triage';

    const taskBtn = hBtn(doc, 'fw-btn', 'View Task');
    taskBtn.dataset['suiteAction'] = 'view-task';

    const runBtn = hBtn(doc, 'fw-btn');
    runBtn.dataset['suiteAction'] = 'run';
    const runIcon = hIcon(doc, 'play');
    runIcon.className = 'fw-suite-run-icon';
    const runLabel = hEl(doc, 'span', 'fw-suite-run-label', 'Run');
    runBtn.append(runIcon, runLabel);

    actions.append(triageBtn, taskBtn, runBtn);
    row.append(badge, title, gate, meta, actions);

    const refs: SuiteRowRefs = {
      row,
      badge,
      icon,
      badgeText,
      title,
      gate,
      summary,
      recheck,
      freshness,
      triageBtn,
      taskBtn,
      runBtn,
      runIcon,
      runLabel,
      suiteId,
      taskId: '',
    };

    row.addEventListener('click', (ev) => {
      const target = ev.target instanceof Element ? ev.target : null;
      if (target?.closest('button, a')) return;
      this._n?.onSelectSuite?.(refs.suiteId, refs.title);
    });
    title.addEventListener('click', () => {
      this._n?.onSelectSuite?.(refs.suiteId, refs.title);
    });
    triageBtn.addEventListener('click', () => {
      this._n?.onSelectSuite?.(refs.suiteId, refs.triageBtn);
    });
    taskBtn.addEventListener('click', () => {
      if (refs.taskId) {
        this._n?.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(refs.taskId)}`);
      }
    });
    runBtn.addEventListener('click', () => {
      this._n?.onRunHealth?.({ suiteId: refs.suiteId });
    });

    this._ag.set(suiteId, refs);
    return refs;
  }

  private _dx(
    refs: SuiteRowRefs,
    suite: FlywheelHealthSuite,
    inp: FlywheelHealthRenderInput,
    promotedRev: number | null | undefined,
    busyAll: boolean,
  ): void {
    const desc = describeHealthSuite(suite);
    const pres = presentHealthSuite(suite);
    const fresh = evaluateHealthFreshness(suite, inp.nowMs, promotedRev);

    const isMobile = inp.mobileLayout === true;
    refs.suiteId = suite.suite_id;
    refs.row.dataset['status'] = pres.status;
    refs.row.dataset['gate'] = desc.gate;
    refs.row.dataset['ratchetOk'] = pres.ratchetOk ? 'true' : 'false';
    refs.badge.dataset['tone'] = pres.tone;
    refs.badge.setAttribute('aria-label', pres.badgeLabel);
    refs.badge.title = pres.badgeLabel;
    if (refs.icon.getAttribute('name') !== pres.icon) refs.icon.setAttribute('name', pres.icon);
    setTxt(refs.badgeText, isMobile ? pres.badgeLabel.replace('Needs triage', 'Triage') : pres.badgeLabel);

    setTxt(refs.title, desc.title);
    refs.title.title = `${desc.title} (${suite.suite_id}) · ${desc.cadenceText}`;

    setTxt(refs.gate, desc.gateTag);
    refs.gate.dataset['gate'] = desc.gate;

    setTxt(refs.summary, pres.summary);
    refs.summary.title = pres.summary;
    refs.recheck.hidden = !fresh.fixPromotedSinceRun;

    const showInlineRecheck = fresh.fixPromotedSinceRun && fresh.label === 'Fix landed · re-checking';
    setTxt(refs.freshness, showInlineRecheck ? 'Current' : compactHealthFreshnessLabel(fresh.label, isMobile));
    refs.freshness.dataset['tone'] = fresh.state === 'stale' ? 'warn' : 'neutral';
    refs.freshness.title = fresh.detail || fresh.label;

    const hasTriageableFindings = suite.open_violations.some(
      (v) => v.baseline_capped !== true && v.resolution?.triage_status !== 'accepted',
    );
    const hasReopenable = pres.counts.snoozed > 0 || pres.counts.dismissed > 0 || Boolean(
      suite.ratchet_resolution &&
      (suite.ratchet_resolution.triage_status === 'deferred' ||
        suite.ratchet_resolution.triage_status === 'rejected'),
    );
    const hasPendingRatchet = suite.ratchet_resolution?.triage_status === 'pending';
    const showTriageBtn =
      (hasTriageableFindings || hasReopenable || hasPendingRatchet) &&
      (pres.status === 'needs_triage' ||
        pres.status === 'blocking_fail' ||
        pres.status === 'advisory' ||
        hasReopenable);
    refs.triageBtn.hidden = isMobile || !showTriageBtn;
    const isReopenOnly =
      pres.status === 'passing' && hasReopenable && !hasPendingRatchet &&
      pres.counts.unhandled_errors === 0 && pres.counts.unhandled_warnings === 0;
    setTxt(refs.triageBtn, isReopenOnly ? 'Review' : 'Triage');
    const drawerOpen = inp.activeSuiteId === suite.suite_id;
    setData(refs.row, 'drawerOpen', drawerOpen ? 'true' : null);
    refs.title.setAttribute('aria-expanded', drawerOpen ? 'true' : 'false');
    refs.triageBtn.setAttribute('aria-expanded', drawerOpen ? 'true' : 'false');

    refs.taskId = pres.linkedTasks[0] ?? '';
    refs.taskBtn.hidden = isMobile || !refs.taskId;
    if (refs.taskId) {
      refs.taskBtn.setAttribute('aria-label', `View ${refs.taskId}`);
    }

    const isRunning = busyAll || inp.runningSuite === suite.suite_id;
    const isRerun = pres.status === 'run_error';
    const runVerb = isRunning ? 'Running' : isRerun ? 'Re-run' : 'Run';
    refs.runBtn.disabled = !inp.onRunHealth || inp.offline || inp.runningSuite !== null;
    refs.runBtn.setAttribute('aria-busy', isRunning ? 'true' : 'false');
    const wantIcon = isRunning || isRerun ? 'refresh-cw' : 'play';
    if (refs.runIcon.getAttribute('name') !== wantIcon) refs.runIcon.setAttribute('name', wantIcon);
    setTxt(refs.runLabel, isRunning ? 'Running…' : runVerb);
    const runAria = `${runVerb} ${desc.title}`;
    refs.runBtn.setAttribute('aria-label', runAria);
    refs.runBtn.title = inp.offline ? 'Needs connection' : runAria;
  }

  private _dm(
    doc: Document,
    ov: HealthOverviewSummary,
    inp: FlywheelHealthRenderInput,
    busyAll: boolean,
  ): void {
    const wrap = this._aW!;
    if (ov.inactive.length === 0) {
      this._w = null;
      wrap.hidden = true;
      return;
    }
    wrap.hidden = false;
    setTxt(this._cT!, `Inactive suites (${ov.inactive.length})`);
    this._cC!.setAttribute('aria-expanded', this._ab ? 'true' : 'false');
    this._dc!.setAttribute('name', this._ab ? 'chevron-down' : 'chevron-right');
    const list = this._bE!;
    list.hidden = !this._ab;
    if (!this._ab) {
      this._w = null;
      return;
    }

    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const s of ov.inactive) {
      seen.add(s.suite_id);
      let refs = this._ak.get(s.suite_id);
      if (!refs) {
        const row = hEl(doc, 'div', 'fw-inactive-row');
        row.dataset['inactiveSuiteId'] = s.suite_id;
        row.dataset['fwNav'] = `suite:${s.suite_id}`;
        const state = hChip(doc, '', 'neutral');
        const title = hBtn(doc, 'fw-suite-title fw-inactive-title');
        const meta = hEl(doc, 'span', 'fw-inactive-meta');
        const actionBtn = hBtn(doc, 'fw-btn');
        const created: InactiveRowRefs = {
          row,
          state,
          title,
          meta,
          actionBtn,
          suiteId: s.suite_id,
          retired: !isHealthSuiteConfigured(s),
        };
        title.addEventListener('click', () => {
          this._n?.onSelectSuite?.(created.suiteId, created.title);
        });
        actionBtn.addEventListener('click', (ev) => {
          const cur = this._n;
          if (!cur || cur.offline) return;
          if (created.retired) {
            if (!cur.onArchiveSuite || !ev.isTrusted) return;
            if (this._w !== created.suiteId) {
              this._w = created.suiteId;
              this.render(cur);
              return;
            }
            this._w = null;
            cur.onArchiveSuite(created.suiteId);
          } else {
            this._w = null;
            cur.onRunHealth?.({ suiteId: created.suiteId, force: true });
          }
        });
        row.append(state, title, meta, actionBtn);
        this._ak.set(s.suite_id, created);
        refs = created;
      }
      const retired = !isHealthSuiteConfigured(s);
      const desc = describeHealthSuite(s);
      refs.suiteId = s.suite_id;
      refs.retired = retired;
      const drawerOpen = inp.activeSuiteId === s.suite_id;
      setData(refs.row, 'drawerOpen', drawerOpen ? 'true' : null);
      refs.title.setAttribute('aria-expanded', drawerOpen ? 'true' : 'false');
      setTxt(refs.state, retired ? 'Retired' : 'Disabled');
      setTxt(refs.title, desc.title);
      refs.title.title = `${desc.title} (${s.suite_id})`;
      setTxt(
        refs.meta,
        s.last_run_at_ms !== null
          ? `Last run ${compactAge(Math.max(0, inp.nowMs - s.last_run_at_ms))} ago`
          : 'No saved run',
      );
      if (retired) {
        const busy = inp.busyKey === `archive:${s.suite_id}`;
        const armed = !busy && !inp.offline && this._w === s.suite_id;
        setTxt(refs.actionBtn, busy ? 'Archiving…' : armed ? 'Confirm archive' : 'Archive snapshot');
        setData(refs.actionBtn, 'armed', armed ? 'true' : null);
        refs.actionBtn.dataset['inactiveAction'] = 'archive';
        refs.actionBtn.disabled = !inp.onArchiveSuite || inp.offline || busy;
        refs.actionBtn.hidden = !inp.onArchiveSuite;
      } else {
        const running = busyAll || inp.runningSuite === s.suite_id;
        setTxt(refs.actionBtn, running ? 'Running…' : 'Run');
        setData(refs.actionBtn, 'armed', null);
        refs.actionBtn.dataset['inactiveAction'] = 'run';
        refs.actionBtn.disabled = !inp.onRunHealth || inp.offline || inp.runningSuite !== null;
        refs.actionBtn.hidden = !inp.onRunHealth;
      }
      setOfflineHint(refs.actionBtn, inp.offline, false, '');
      nodes.push(refs.row);
    }
    if (this._w && !seen.has(this._w)) {
      this._w = null;
    }
    for (const sid of [...this._ak.keys()]) {
      if (!seen.has(sid)) this._ak.delete(sid);
    }
    syncKids(list, nodes);
  }
}

/** Renders the inline dry-run `sync_dag_edges` diff card and apply action. */
function renderInlineDagPreview(
  doc: Document,
  dag: FlywheelSuiteDrawerDagPreview,
  offline: boolean,
  busyKey: string | null,
  onApply: ((taskIds: readonly string[], ev: MouseEvent) => void) | null,
): HTMLElement {
  const box = hEl(doc, 'div', 'fw-dag-preview');
  box.dataset['dagPreview'] = dag.taskIds.join(',');
  if (dag.loading) {
    box.append(hEl(doc, 'span', 'fw-drawer-muted', 'Previewing dependency edges…'));
    return box;
  }
  if (dag.error) {
    const err = hEl(doc, 'div', 'fw-inline-notice', dag.error);
    err.dataset['tone'] = 'warn';
    box.append(err);
    return box;
  }
  box.append(hEl(doc, 'div', 'fw-dag-head', `DAG sync preview (${dag.taskIds.join(', ')})`));

  if (dag.proposedEdges.length > 0) {
    const list = hEl(doc, 'div', 'fw-dag-edges');
    for (const e of dag.proposedEdges) {
      list.append(
        hEl(
          doc,
          'div',
          'fw-dag-edge',
          `+ ${e.src} → ${e.dst}${e.dst_terminal ? ' (resolved)' : ''}`,
        ),
      );
    }
    box.append(list);
  } else {
    const msg = dag.existingEdges.length > 0
      ? `All ${dag.existingEdges.length} dependency ${dag.existingEdges.length === 1 ? 'edge is' : 'edges are'} already recorded.`
      : 'No new dependency edges proposed.';
    box.append(hEl(doc, 'div', 'fw-drawer-muted', msg));
  }

  if (dag.cycleEdges.length > 0) {
    const cyc = hEl(
      doc,
      'div',
      'fw-inline-notice',
      `Cycle blocked: ${dag.cycleEdges.map((e) => `${e.src} → ${e.dst}`).join(', ')}`,
    );
    cyc.dataset['tone'] = 'danger';
    box.append(cyc);
  }
  if (dag.unresolvedRefs.length > 0) {
    box.append(
      hEl(
        doc,
        'div',
        'fw-drawer-muted',
        `Unresolved: ${dag.unresolvedRefs.map((u) => `${u.dst} (${u.reason})`).join(', ')}`,
      ),
    );
  }
  if (dag.autoUnblockTaskIds.length > 0) {
    box.append(
      hEl(
        doc,
        'div',
        'fw-drawer-muted',
        `Auto-unblocks when resolved: ${dag.autoUnblockTaskIds.join(', ')}`,
      ),
    );
  }
  if (dag.proposedEdges.length > 0 && dag.cycleOk && onApply) {
    const applying = busyKey === 'control:sync_dag_edges';
    const applyBtn = hBtn(
      doc,
      'fw-btn fw-btn-primary',
      applying ? 'Applying…' : `Apply ${plural(dag.proposedEdges.length, 'edge')}`,
    );
    applyBtn.dataset['dagAction'] = 'apply';
    applyBtn.disabled = offline || applying;
    setOfflineHint(applyBtn, offline);
    applyBtn.addEventListener('click', (ev) => onApply(dag.taskIds, ev));
    box.append(applyBtn);
  }
  return box;
}

const FINDING_TRIAGE_ACTIONS = [
  ['accept', 'Create Task', true],
  ['defer', 'Snooze', false],
  ['reject', 'Dismiss', false],
] as const;

function appendBoundSuiteActions(
  doc: Document,
  bar: HTMLElement,
  res: FlywheelFindingResolution,
  inp: FlywheelSuiteDrawerInput,
): void {
  const busy = inp.busyKey === `triage:${res.binding_id}`;
  const onlineDisabled = !inp.onTriageFinding || inp.offline || busy;
  const canQueue = inp.offline && inp.canQueueOfflineTriage === true;
  const twoWayDisabled = !inp.onTriageFinding || (inp.offline && !canQueue) || busy;
  if (res.triage_status === 'pending') {
    for (const [act, lbl, primary] of FINDING_TRIAGE_ACTIONS) {
      const b = hBtn(doc, primary ? 'fw-btn fw-btn-tonal' : 'fw-btn', lbl);
      const isOnlineOnly = act === 'accept';
      b.disabled = isOnlineOnly ? onlineDisabled : twoWayDisabled;
      setOfflineHint(b, inp.offline, !isOnlineOnly && canQueue);
      b.dataset['findingAction'] = act;
      b.addEventListener('click', () => {
        inp.onTriageFinding?.({
          kind: 'bound',
          action: act,
          suiteId: inp.suite.suite_id,
          bindingId: res.binding_id,
          expectedRevision: res.expected_revision ?? null,
          ...(act === 'defer' ? { untilMs: inp.nowMs + 7 * DAY_MS } : {}),
          ...(act === 'reject' ? { reason: 'wont_fix' } : {}),
        });
      });
      bar.append(b);
    }
    const evBtn = hBtn(doc, 'fw-btn', 'Evidence');
    evBtn.dataset['findingAction'] = 'inspect-triage';
    evBtn.addEventListener('click', () => inp.onSelectTriage(res.binding_id, evBtn));
    bar.append(evBtn);
  } else if (res.triage_status === 'deferred' || res.triage_status === 'rejected') {
    const label = res.triage_status === 'deferred' ? 'Unsnooze' : 'Reopen';
    const b = hBtn(doc, 'fw-btn', label);
    b.disabled = twoWayDisabled;
    setOfflineHint(b, inp.offline, canQueue);
    b.dataset['findingAction'] = 'reopen';
    b.addEventListener('click', () => {
      inp.onTriageFinding?.({
        kind: 'bound',
        action: 'reopen',
        suiteId: inp.suite.suite_id,
        bindingId: res.binding_id,
        expectedRevision: res.expected_revision ?? null,
      });
    });
    bar.append(b);
  } else if (res.triage_status === 'accepted' && res.task_id) {
    const tid = res.task_id;
    const b = hBtn(doc, 'fw-btn', `View ${tid}`);
    b.dataset['findingAction'] = 'view-task';
    b.dataset['taskId'] = tid;
    b.addEventListener('click', () => inp.onSelectTask(tid, b));
    bar.append(b);
  }
}

function appendSuiteFindingRow(
  doc: Document,
  rows: HTMLElement[],
  v: FlywheelHealthViolation,
  inp: FlywheelSuiteDrawerInput,
  baselineTag: boolean,
): void {
  const { suite } = inp;
  const pv = parseHealthViolation(v);
  const fRow = hEl(doc, 'div', 'fw-finding-row');
  fRow.dataset['severity'] = pv.severity;
  if (baselineTag) fRow.dataset['baseline'] = 'true';

  const fMain = hEl(doc, 'div', 'fw-finding-main');
  const fTop = hEl(doc, 'div', 'fw-finding-top');
  fTop.append(hChip(doc, pv.severityLabel, pv.tone));
  if (baselineTag) fTop.append(hChip(doc, 'Baseline', 'neutral'));
  if (pv.gateId) fTop.append(hEl(doc, 'span', 'fw-finding-gate', pv.gateId));
  if (pv.resolution?.triage_status === 'deferred') {
    const rem = pv.resolution.deferred_until_ms
      ? `Snoozed (${compactAge(pv.resolution.deferred_until_ms - inp.nowMs)} left)`
      : 'Snoozed';
    fTop.append(hChip(doc, rem));
  } else if (pv.resolution?.triage_status === 'rejected') {
    fTop.append(hChip(doc, pv.resolution.reason ? `Dismissed (${pv.resolution.reason})` : 'Dismissed'));
  }
  const parsedLoc = pv.location && inp.diffEnabled && inp.onNavigate ? splitLocationFile(pv.location) : null;
  if (pv.location && !parsedLoc) {
    const loc = hEl(doc, 'code', 'fw-code-ref', pv.location);
    loc.title = pv.location;
    fTop.append(loc);
  }
  const fText = hEl(doc, 'span', 'fw-finding-text', pv.summary);
  fMain.append(fTop, fText);

  if (parsedLoc || pv.taskRefs.length > 0) {
    const meta = hEl(doc, 'div', 'fw-finding-meta');
    if (parsedLoc && pv.location) {
      const locBtn = hBtn(doc, 'fw-link-chip fw-code-ref', pv.location);
      locBtn.dataset['findingAction'] = 'open-diff';
      const targetUrl =
        `/?view=diff&file=${encodeURIComponent(parsedLoc.file)}` +
        (parsedLoc.line !== null ? `&line=${parsedLoc.line}` : '');
      locBtn.addEventListener('click', () => inp.onNavigate?.(targetUrl));
      meta.append(locBtn);
    }
    for (const tid of pv.taskRefs) {
      const tb = hBtn(doc, 'fw-link-chip', tid);
      tb.dataset['findingAction'] = 'inspect-task-ref';
      tb.dataset['taskId'] = tid;
      tb.addEventListener('click', () => inp.onSelectTask(tid, tb));
      meta.append(tb);
    }
    fMain.append(meta);
  }

  const fActs = hEl(doc, 'div', 'fw-row-actions');
  const isDagFinding =
    !baselineTag &&
    (suite.suite_id === 'coordination-axioms' ||
      (pv.gateId !== null && pv.gateId.toLowerCase().includes('dag')));
  if (isDagFinding && pv.taskRefs.length > 0 && inp.onPreviewDag) {
    // Send only the subject task (`taskRefs[0]`): target IDs are its prose dependencies and must
    // not be rewritten (and may include unresolved refs that `/control` 404s on).
    const subjectTaskId = pv.taskRefs[0]!;
    const dagBtn = hBtn(doc, 'fw-btn', 'Sync DAG');
    dagBtn.disabled = inp.offline || inp.busyKey === 'control:sync_dag_edges';
    setOfflineHint(dagBtn, inp.offline);
    dagBtn.dataset['findingAction'] = 'sync-dag';
    dagBtn.addEventListener('click', () => inp.onPreviewDag?.([subjectTaskId]));
    fActs.append(dagBtn);
  }
  if (pv.resolution) {
    appendBoundSuiteActions(doc, fActs, pv.resolution, inp);
  } else if (!baselineTag) {
    // Unbound finding -> atomic `POST /api/flywheel/health/findings` (`M2.1`).
    const busy = inp.busyKey === `finding:${suite.suite_id}:${v.fingerprint}`;
    const disabled = !inp.onTriageFinding || inp.offline || busy;
    for (const [act, lbl, primary] of FINDING_TRIAGE_ACTIONS) {
      const b = hBtn(doc, primary ? 'fw-btn fw-btn-tonal' : 'fw-btn', lbl);
      b.disabled = disabled;
      setOfflineHint(b, inp.offline);
      b.dataset['findingAction'] = `unbound-${act}`;
      b.addEventListener('click', () => {
        inp.onTriageFinding?.({
          kind: 'unbound',
          action: act,
          suiteId: suite.suite_id,
          gateId: pv.gateId,
          fingerprints: [v.fingerprint],
          expectedVersion: suite.snapshot_version ?? null,
          ...(act === 'defer' ? { untilMs: inp.nowMs + 7 * DAY_MS } : {}),
          ...(act === 'reject' ? { reason: 'wont_fix' } : {}),
        });
      });
      fActs.append(b);
    }
  }
  fRow.append(fMain);
  if (fActs.childElementCount > 0) fRow.append(fActs);
  rows.push(fRow);

  const dag = inp.dagPreview;
  if (
    isDagFinding &&
    dag &&
    pv.taskRefs.length > 0 &&
    dag.taskIds.length === 1 &&
    dag.taskIds[0] === pv.taskRefs[0]
  ) {
    rows.push(renderInlineDagPreview(doc, dag, inp.offline, inp.busyKey, inp.onApplyDag));
  }
}

function suiteFindingTotals(suite: FlywheelHealthSuite, baselineCapped: number) {
  const activeViolations = suite.open_violations.filter((v) => v.baseline_capped !== true);
  const baselineViolations = suite.open_violations.filter((v) => v.baseline_capped === true);
  const totalOpen = clampCount(suite.open_violations_count);
  const cappedTotal = Math.max(baselineViolations.length, baselineCapped);
  const activeTotal =
    Math.max(activeViolations.length, totalOpen - cappedTotal) +
    (suite.ratchet_resolution && suite.ratchet_resolution.triage_status !== 'accepted' ? 1 : 0);
  return { activeViolations, baselineViolations, totalOpen, cappedTotal, activeTotal };
}

/** Picks the initial suite drawer tab: `checks` for clean executed suites with metrics, else `findings`. */
export function defaultSuiteDrawerTab(suite: FlywheelHealthSuite): FlywheelSuiteDrawerTab {
  if (suite.metrics.length === 0 || suite.last_run_at_ms === null || (suite.last_error ?? '').trim()) {
    return 'findings';
  }
  const pres = presentHealthSuite(suite);
  if (suiteFindingTotals(suite, pres.counts.baseline_capped).activeTotal > 0) return 'findings';
  return suite.metrics.some((m) => classifyHealthMetric(m).state === 'over_limit') ? 'findings' : 'checks';
}

/** Builds the concise suite drawer metadata line, omitting `@rev` when already shown in `freshLabel`. */
export function buildSuiteDrawerSubline(
  suite: FlywheelHealthSuite,
  cadenceText: string,
  freshLabel: string,
): string {
  const parts = [suite.suite_id, cadenceText];
  if (suite.last_promoted_rev != null) {
    const rev = `@${suite.last_promoted_rev}`;
    if (!freshLabel.match(/@\d+/g)?.includes(rev)) parts.push(`run ${rev}`);
  } else if (suite.last_revision) {
    parts.push(`rev ${suite.last_revision.slice(0, 12)}`);
  }
  if (typeof suite.last_duration_ms === 'number' && suite.last_duration_ms > 0) {
    parts.push(formatDuration(suite.last_duration_ms));
  }
  return parts.join(' · ');
}

/** Pure DOM renderer for the 3-tab (`Findings | Checks | Runs`) Suite inspection drawer (`specs/flywheel.md` §4.2). */
function renderSuiteDrawerContent(inp: FlywheelSuiteDrawerInput): void {
  const { doc, body, suite } = inp;
  const configured = isHealthSuiteConfigured(suite);
  const active = isHealthSuiteActive(suite);
  const desc = describeHealthSuite(suite);
  const pres = presentHealthSuite(suite);
  const fresh = evaluateHealthFreshness(suite, inp.nowMs, inp.promotedRev);

  const metaStrip = hEl(doc, 'div', 'fw-drawer-strip');
  const statusChip = hChip(
    doc,
    !configured ? 'Retired' : !active ? 'Disabled' : pres.badgeLabel,
    !active ? 'neutral' : pres.tone,
  );
  const gateChip = hChip(doc, desc.gateTag, desc.blocksLanding ? 'danger' : 'neutral', 'fw-chip fw-drawer-gate');
  gateChip.dataset['gate'] = desc.gate;
  const freshLabel = compactHealthFreshnessLabel(fresh.label);
  const freshChip = hChip(doc, freshLabel, fresh.tone);
  freshChip.title = fresh.detail;
  metaStrip.append(statusChip, gateChip, freshChip);
  if (fresh.fixPromotedSinceRun && fresh.label !== 'Fix landed · re-checking') {
    metaStrip.append(hChip(doc, 'Fix landed · re-checking', 'accent'));
  }

  const subText = buildSuiteDrawerSubline(suite, desc.cadenceText, freshLabel);
  const subLine = hEl(doc, 'div', 'fw-drawer-sub', subText);
  subLine.title = subText;

  const actRow = hEl(doc, 'div', 'fw-drawer-actions');
  if (configured && inp.onRunHealth) {
    const isRunning =
      inp.runningSuite === suite.suite_id ||
      inp.runningSuite === '__all__' ||
      inp.runningSuite === '__due__';
    const runVerb = isRunning ? 'Running' : inp.mobileLayout || pres.status === 'run_error' ? 'Re-run' : 'Run';
    const runBtn = hBtn(doc, 'fw-btn fw-btn-primary', isRunning ? 'Running…' : runVerb);
    runBtn.dataset['drawerAction'] = 'run-suite';
    runBtn.setAttribute('aria-label', `${runVerb} suite`);
    runBtn.disabled = inp.offline || inp.runningSuite !== null;
    setOfflineHint(runBtn, inp.offline);
    runBtn.addEventListener('click', () => {
      inp.onRunHealth?.(active ? { suiteId: suite.suite_id } : { suiteId: suite.suite_id, force: true });
    });
    actRow.append(runBtn);
  }
  if (!configured && inp.onArchiveSuite) {
    const busy = inp.busyKey === `archive:${suite.suite_id}`;
    const armed = !busy && !inp.offline && inp.armedArchive;
    const archBtn = hBtn(doc, 'fw-btn', busy ? 'Archiving…' : armed ? 'Confirm archive' : 'Archive snapshot');
    archBtn.dataset['drawerAction'] = 'archive-suite';
    setData(archBtn, 'armed', armed ? 'true' : null);
    archBtn.disabled = inp.offline || busy;
    setOfflineHint(archBtn, inp.offline);
    archBtn.addEventListener('click', (ev) => inp.onArchiveSuite?.(suite.suite_id, ev));
    actRow.append(archBtn);
  }
  for (const tid of pres.linkedTasks.slice(0, 3)) {
    const tb = hBtn(doc, 'fw-btn', `View ${tid}`);
    tb.dataset['drawerAction'] = 'inspect-task';
    tb.addEventListener('click', () => inp.onSelectTask(tid, tb));
    actRow.append(tb);
  }

  const { activeViolations, baselineViolations, totalOpen, cappedTotal, activeTotal } =
    suiteFindingTotals(suite, pres.counts.baseline_capped);

  const tabCounts: Readonly<Record<FlywheelSuiteDrawerTab, number>> = {
    findings: activeTotal,
    checks: suite.metrics.length,
    runs: Math.min(suite.history.length, FLYWHEEL_HEALTH_RUNS_LIMIT),
  };

  const tablist = hEl(doc, 'div', 'fw-drawer-tabs');
  tablist.setAttribute('role', 'tablist');
  tablist.setAttribute('aria-label', 'Suite inspection sections');
  for (const t of SUITE_DRAWER_TABS) {
    const selected = inp.tab === t.id;
    const count = tabCounts[t.id];
    const btn = hBtn(doc, 'fw-drawer-tab', count > 0 ? `${t.label} (${count})` : t.label);
    btn.id = `fw-suite-tab-${t.id}`;
    btn.dataset['suiteTab'] = t.id;
    btn.setAttribute('role', 'tab');
    btn.setAttribute('aria-selected', selected ? 'true' : 'false');
    btn.setAttribute('aria-controls', `fw-suite-panel-${t.id}`);
    btn.tabIndex = selected ? 0 : -1;
    btn.addEventListener('click', () => inp.onSelectTab(t.id));
    tablist.append(btn);
  }
  tablist.addEventListener('keydown', (ev) => {
    const curIdx = SUITE_DRAWER_TABS.findIndex((t) => t.id === inp.tab);
    let nextIdx = -1;
    if (ev.key === 'ArrowRight') nextIdx = (curIdx + 1) % SUITE_DRAWER_TABS.length;
    else if (ev.key === 'ArrowLeft') nextIdx = (curIdx - 1 + SUITE_DRAWER_TABS.length) % SUITE_DRAWER_TABS.length;
    else if (ev.key === 'Home') nextIdx = 0;
    else if (ev.key === 'End') nextIdx = SUITE_DRAWER_TABS.length - 1;
    if (nextIdx >= 0) {
      ev.preventDefault();
      const target = SUITE_DRAWER_TABS[nextIdx]!;
      inp.onSelectTab(target.id);
      body.querySelector<HTMLButtonElement>(`button[data-suite-tab="${target.id}"]`)?.focus();
    }
  });

  const panel = hEl(doc, 'div', 'fw-drawer-tabpanel');
  panel.id = `fw-suite-panel-${inp.tab}`;
  panel.setAttribute('role', 'tabpanel');
  panel.setAttribute('aria-labelledby', `fw-suite-tab-${inp.tab}`);

  if (inp.tab === 'findings') {
    const rows: HTMLElement[] = [];
    if (suite.ratchet_resolution && suite.ratchet_resolution.triage_status !== 'accepted') {
      const rRow = hEl(doc, 'div', 'fw-finding-row');
      const rMain = hEl(doc, 'div', 'fw-finding-main');
      const rTop = hEl(doc, 'div', 'fw-finding-top');
      rTop.append(hChip(doc, 'Limit', 'danger'));
      rMain.append(
        rTop,
        hEl(
          doc,
          'span',
          'fw-finding-text',
          suite.ratchet_failures?.[0] ?? `Ratchet ceiling (${suite.ratchet_resolution.triage_status})`,
        ),
      );
      const rActs = hEl(doc, 'div', 'fw-row-actions');
      appendBoundSuiteActions(doc, rActs, suite.ratchet_resolution, inp);
      rRow.append(rMain, rActs);
      rows.push(rRow);
    }

    const ordered = [...activeViolations].sort((a, b) => {
      const rankOf = (v: FlywheelHealthViolation): number => {
        const st = v.resolution?.triage_status;
        if (!st || st === 'pending') return 0;
        if (st === 'accepted') return 1;
        return 2;
      };
      const sevOf = (v: FlywheelHealthViolation): number => {
        const s = v.severity.trim().toLowerCase();
        return s === 'error' ? 0 : s === 'warning' ? 1 : 2;
      };
      return rankOf(a) - rankOf(b) || sevOf(a) - sevOf(b);
    });
    const limit = Math.max(1, inp.findingsPage) * FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE;
    for (const v of ordered.slice(0, limit)) {
      appendSuiteFindingRow(doc, rows, v, inp, false);
    }

    if (rows.length > 0) {
      const list = hEl(doc, 'div', 'fw-finding-list');
      list.append(...rows);
      panel.append(list);
    } else {
      const overMetrics = suite.metrics.map(classifyHealthMetric).filter((cm) => cm.state === 'over_limit');
      if (overMetrics.length > 0) {
        const mList = hEl(doc, 'div', 'fw-metric-list');
        for (const cm of overMetrics) {
          const mRow = hEl(doc, 'div', 'fw-metric-row');
          mRow.dataset['state'] = cm.state;
          mRow.append(
            hEl(doc, 'span', 'fw-metric-name', cm.metric.label || cm.metric.id),
            hEl(doc, 'span', 'fw-metric-val', cm.valueText),
            hEl(doc, 'span', 'fw-metric-bounds', cm.boundsText || cm.statusText),
            hChip(doc, cm.statusText, cm.tone),
          );
          mList.append(mRow);
        }
        panel.append(mList);
      } else {
        const emptyMsg =
          (suite.last_error ?? '').trim() ||
          (suite.last_run_at_ms === null
            ? 'Suite has not run yet.'
            : 'No unhandled findings on this suite.');
        panel.append(hEl(doc, 'div', 'fw-empty-line', emptyMsg));
      }
    }

    const hasMoreLocal = ordered.length > limit;
    const serverTruncated = !inp.detailFull && totalOpen > suite.open_violations.length;
    if (hasMoreLocal || (serverTruncated && inp.onLoadFullHealth)) {
      const foot = hEl(doc, 'div', 'fw-drawer-foot');
      if (hasMoreLocal) {
        const nextBtn = hBtn(doc, 'fw-btn', `Show more (${ordered.length - limit} remaining)`);
        nextBtn.dataset['healthAction'] = 'more-findings';
        nextBtn.addEventListener('click', () => inp.onShowMoreFindings());
        foot.append(nextBtn);
      }
      if (serverTruncated && inp.onLoadFullHealth) {
        const more = hBtn(doc, 'fw-btn', inp.detailLoading ? 'Loading…' : `Load all ${totalOpen}`);
        more.disabled = inp.detailLoading;
        more.dataset['healthAction'] = 'load-full';
        more.addEventListener('click', () => inp.onLoadFullHealth?.());
        foot.append(more);
      }
      panel.append(foot);
    }

    if (cappedTotal > 0) {
      const disc = hEl(doc, 'div', 'fw-baseline-wrap');
      const toggle = hBtn(doc, 'fw-disclosure-btn');
      toggle.dataset['healthAction'] = 'toggle-baseline';
      toggle.setAttribute('aria-expanded', String(inp.baselineOpen));
      toggle.append(
        hIcon(doc, inp.baselineOpen ? 'chevron-down' : 'chevron-right'),
        hEl(
          doc,
          'span',
          'fw-disclosure-label',
          `Baseline-capped (${cappedTotal} within ratchet ceiling)`,
        ),
      );
      toggle.addEventListener('click', () => {
        if (!inp.baselineOpen && !inp.detailFull && baselineViolations.length < cappedTotal) {
          inp.onLoadFullHealth?.();
        }
        inp.onToggleBaseline();
      });
      disc.append(toggle);
      if (inp.baselineOpen) {
        const bList = hEl(doc, 'div', 'fw-finding-list fw-baseline-list');
        if (baselineViolations.length > 0) {
          const bRows: HTMLElement[] = [];
          for (const bv of baselineViolations) {
            appendSuiteFindingRow(doc, bRows, bv, inp, true);
          }
          bList.append(...bRows);
        } else {
          bList.append(
            hEl(
              doc,
              'div',
              'fw-drawer-muted',
              inp.detailLoading
                ? 'Loading baseline findings…'
                : `${cappedTotal} findings covered by ratchet ceiling.`,
            ),
          );
        }
        disc.append(bList);
      }
      panel.append(disc);
    }
  } else if (inp.tab === 'checks') {
    if (suite.metrics.length === 0) {
      panel.append(hEl(doc, 'div', 'fw-empty-line', 'No metric checks reported for this suite.'));
    } else {
      const classified = suite.metrics
        .map(classifyHealthMetric)
        .sort((a, b) => METRIC_STATE_ORDER[a.state] - METRIC_STATE_ORDER[b.state]);
      const list = hEl(doc, 'div', 'fw-metric-list');
      for (const cm of classified) {
        const m = cm.metric;
        const mRow = hEl(doc, 'div', 'fw-check-row');
        mRow.dataset['state'] = cm.state;
        mRow.dataset['metricId'] = m.id;
        const top = hEl(doc, 'div', 'fw-check-top');
        const nameEl = hEl(doc, 'span', 'fw-metric-name', m.label || m.id);
        nameEl.title = nameEl.textContent!;
        top.append(nameEl, hEl(doc, 'span', 'fw-metric-val', cm.valueText), hChip(doc, cm.statusText, cm.tone));
        mRow.append(top);

        const bound = isNum(m.baseline) && m.baseline > 0 ? m.baseline : isNum(m.target) && m.target > 0 ? m.target : null;
        const bText = [cm.boundsText, formatMetricDelta(m, suite.history)].filter(Boolean).join(' · ');
        const hasBar = bound !== null && isNum(m.value) && m.value >= 0;
        if (bText || hasBar) {
          const sub = hEl(doc, 'div', 'fw-check-sub');
          if (bText) {
            const bEl = hEl(doc, 'span', 'fw-metric-bounds', bText);
            bEl.title = bText;
            sub.append(bEl);
          }
          if (hasBar) {
            const pct = Math.min(100, Math.max(0, Math.round((m.value / bound) * 100)));
            const bar = hEl(doc, 'div', 'fw-check-meter');
            const fill = hEl(doc, 'div', 'fw-check-meter-fill');
            fill.dataset['tone'] = cm.tone;
            fill.style.width = `${pct}%`;
            bar.append(fill);
            sub.append(bar);
          }
          mRow.append(sub);
        }
        list.append(mRow);
      }
      panel.append(list);
    }
  } else {
    const runs = [...suite.history]
      .sort((a, b) => b.ts_ms - a.ts_ms)
      .slice(0, FLYWHEEL_HEALTH_RUNS_LIMIT);
    if (runs.length === 0) {
      panel.append(hEl(doc, 'div', 'fw-empty-line', 'No recorded runs for this suite yet.'));
    } else {
      const list = hEl(doc, 'div', 'fw-run-list');
      for (const run of runs) {
        const runPassed =
          (run.status === 'pass' || run.status === 'ok' || run.status === 'passed') &&
          run.ratchet_ok !== false;
        const rRow = hEl(doc, 'div', 'fw-run-row');
        rRow.dataset['passed'] = runPassed ? 'true' : 'false';
        const line = hEl(doc, 'div', 'fw-run-line');
        const chip = hChip(doc, runPassed ? 'Passed' : 'Failed', runPassed ? 'ok' : desc.blocksLanding ? 'danger' : 'warn');
        const metaParts: string[] = [`${compactAge(inp.nowMs - run.ts_ms)} ago`];
        if (isNum(run.duration_ms) && run.duration_ms >= 0) metaParts.push(formatDuration(run.duration_ms));
        if (run.promoted_rev != null) metaParts.push(`@${run.promoted_rev}`);
        else if (run.revision) metaParts.push(run.revision.slice(0, 10));
        if (run.trigger) metaParts.push(run.trigger.replace(/_/g, ' '));
        const vCount = clampCount(run.violation_count);
        const metaEl = hEl(doc, 'span', 'fw-run-meta', metaParts.join(' · '));
        metaEl.title = metaEl.textContent!;
        line.append(chip, metaEl, hEl(doc, 'span', 'fw-run-count', vCount > 0 ? plural(vCount, 'finding') : 'Clean'));

        const errText = (run.error_summary ?? '').trim();
        if (errText) {
          const open = inp.expandedRunTs === run.ts_ms;
          const errBtn = hBtn(doc, 'fw-btn', open ? 'Hide error' : 'Error');
          errBtn.dataset['runAction'] = 'toggle-error';
          errBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
          errBtn.addEventListener('click', () => inp.onToggleRunError(run.ts_ms));
          line.append(errBtn);
          rRow.append(line);
          if (open) {
            rRow.append(hEl(doc, 'pre', 'fw-run-error', errText));
          }
        } else {
          rRow.append(line);
        }
        list.append(rRow);
      }
      panel.append(list);
    }
  }

  const head = hEl(doc, 'div', 'fw-suite-head');
  head.append(metaStrip, subLine);
  if (actRow.childElementCount > 0) head.append(actRow);
  const out: HTMLElement[] = [head];
  const lastErr = (suite.last_error ?? '').trim();
  if (lastErr && inp.tab !== 'findings') {
    const notice = hEl(doc, 'div', 'fw-inline-notice', lastErr);
    notice.dataset['tone'] = 'warn';
    out.push(notice);
  }
  out.push(tablist, panel);
  body.replaceChildren(...out);
}

export const IMP_FLYWHEEL_VIEW_TAG = 'imp-flywheel-view' as const;

const EXTERNAL_EXECUTOR_RE = /^(external|github|gitlab|pr|remote)[:_-]/i;

/** True iff `executor` identifies an external repo/PR executor whose accept/reject is `one-way`. */
export function isFlywheelExternalExecutor(executor: string | null | undefined): boolean {
  if (typeof executor !== 'string') return false;
  const trimmed = executor.trim();
  return trimmed.length > 0 && EXTERNAL_EXECUTOR_RE.test(trimmed);
}
/** Viewport width (px) strictly below which Flywheel activates mobile layout and `<imp-sheet>`. */
export const FLYWHEEL_MOBILE_BREAKPOINT_PX = 768;
const FLYWHEEL_NEEDS_YOU_CAP = 5;
/** Maximum `Needs You` cards shown before expanding on mobile (`specs/flywheel.md` §4.3 #2). */
export const FLYWHEEL_MOBILE_NEEDS_YOU_CAP = 3;
/** Default reversible snooze duration (24 h) for mobile swipe-to-snooze and quick Snooze CTA. */
export const FLYWHEEL_MOBILE_SNOOZE_MS = 24 * 3_600_000;
/** Horizontal right-swipe distance (px) required to commit a mobile 24 h triage snooze. */
export const FLYWHEEL_SWIPE_THRESHOLD_PX = 88;
/** Half and full snap detents for the mobile `<imp-sheet>` detail and auxiliary surface. */
export const FLYWHEEL_MOBILE_SHEET_DETENTS: readonly number[] = Object.freeze([0.55, 0.92]);
export const FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD = 3;

const DEFAULT_STALE_AFTER_MS = 5 * 60 * 1_000;

export type FlywheelWindowId = '6h' | '24h' | '4d' | '7d';
export type FlywheelVerdictState = 'needs_you' | 'swarm_working' | 'healthy_idle';
export type FlywheelVerdictSeverity = 'blocking' | 'action_needed' | 'none';
export type FlywheelAttentionKind = 'breaker' | 'train' | 'parked' | 'triage' | 'stranded' | 'gate';
export type FlywheelKpiExplainId = 'revision';
export type FlywheelTrainLane = 'submit' | 'promote' | 'both';
export type FlywheelSectionId = '' | 'attention' | 'sources' | 'auto-fixing' | 'health';
export type FlywheelLoadState = 'content' | 'quiet' | 'skeleton' | 'error' | 'empty' | 'empty_filtered';

export interface FlywheelFilterState {
  readonly executor?: string;
  readonly source?: string;
  readonly searchText?: string;
}

/** Returns true strictly when at least one non-empty Flywheel filter is active. */
export function hasActiveFlywheelFilter(state: FlywheelFilterState): boolean {
  return (
    normalizeFlywheelFacet(state.executor) !== 'all' ||
    normalizeFlywheelFacet(state.source) !== 'all' ||
    (typeof state.searchText === 'string' && state.searchText.trim().length > 0)
  );
}

/** Resolves strict 4-way SWR/loading/empty state (cached content suppresses loading & empty chrome). */
export function resolveFlywheelLoadState(input: {
  readonly hasData: boolean;
  readonly isEmpty?: boolean;
  readonly loading: boolean;
  readonly loadingVisible: boolean;
  readonly hasError: boolean;
  readonly filtered: boolean;
}): FlywheelLoadState {
  if (input.hasData) {
    if (input.isEmpty) return input.filtered ? 'empty_filtered' : 'empty';
    return 'content';
  }
  if (input.hasError) return 'error';
  if (input.loading) return input.loadingVisible ? 'skeleton' : 'quiet';
  return input.filtered ? 'empty_filtered' : 'empty';
}

/** Unified right-drawer detail targets owned by Flywheel (`specs/flywheel.md`). */
export type FlywheelDrawerTarget =
  | { readonly kind: 'triage'; readonly id: string }
  | { readonly kind: 'suite'; readonly id: string }
  | { readonly kind: 'task'; readonly id: string }
  | { readonly kind: 'kpi'; readonly id: FlywheelKpiExplainId };

const FOCUS_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$/;

/** Fail-closed parser for URL `focus=` into a typed {@link FlywheelDrawerTarget}. */
export function parseFlywheelDrawerTarget(raw: string | null | undefined): FlywheelDrawerTarget | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim();
  if (!clean || clean.length > 208 || clean.includes('..')) return null;
  const sep = clean.indexOf(':');
  if (sep <= 0) return null;
  const prefix = clean.slice(0, sep).toLowerCase();
  const id = clean.slice(sep + 1).trim();
  if (!id || !FOCUS_ID_RE.test(id)) return null;
  switch (prefix) {
    case 'triage':
    case 'binding':
      return { kind: 'triage', id };
    case 'suite':
      return { kind: 'suite', id };
    case 'task':
      return { kind: 'task', id };
    case 'kpi':
      return id === 'revision' ? { kind: 'kpi', id: 'revision' } : null;
    default:
      return null;
  }
}

/** Canonical URL `focus=` serializer (round-trips through {@link parseFlywheelDrawerTarget}). */
export function serializeFlywheelDrawerTarget(target: FlywheelDrawerTarget | null): string {
  if (!target) return '';
  return `${target.kind}:${target.id}`;
}

/** Compares two canonical drawer focus targets by their serialized `focus=` key. */
export function sameFlywheelDrawerTarget(
  a: FlywheelDrawerTarget | null,
  b: FlywheelDrawerTarget | null,
): boolean {
  return serializeFlywheelDrawerTarget(a) === serializeFlywheelDrawerTarget(b);
}

/** Extracts `task-<N>` references from prose that are missing from typed `depends_on` edges. */
export function computeProseMissingDeps(
  taskId: string,
  proseParts: ReadonlyArray<string | null | undefined>,
  typedDependsOn: readonly string[],
): readonly string[] {
  const self = taskId.trim().toLowerCase();
  const known = new Set(typedDependsOn.map((id) => id.trim().toLowerCase()).filter(Boolean));
  if (self) known.add(self);
  const out: string[] = [];
  for (const part of proseParts) {
    if (!part) continue;
    for (const ref of extractTaskRefs(part)) {
      if (!known.has(ref)) {
        known.add(ref);
        out.push(ref);
      }
    }
  }
  return out;
}

/** Canonical dismissal reason options shown in the Triage Finding drawer. */
const FLYWHEEL_DISMISS_REASONS: ReadonlyArray<{ readonly id: string; readonly label: string }> =
  Object.freeze([
    { id: 'wont_fix', label: "Won't fix" },
    { id: 'false_positive', label: 'False positive' },
    { id: 'accepted_debt', label: 'Accepted debt' },
    { id: 'duplicate', label: 'Duplicate' },
    { id: 'already_fixed', label: 'Already fixed' },
    { id: 'out_of_scope', label: 'Out of scope' },
    { id: 'not_actionable', label: 'Not actionable' },
  ]);

export const FLYWHEEL_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'needs_you', description: 'Items awaiting human action', icon: 'shield-alert', alwaysShow: true },
  { tag: 'triage', description: 'Findings and bindings needing triage', icon: 'inbox', alwaysShow: true },
  { tag: 'source', description: 'Configured intake sources', icon: 'link', alwaysShow: true },
  { tag: 'executor', description: 'Configured execution backends', icon: 'bot', alwaysShow: true },
  { tag: 'auto_fixing', description: 'Accepted items actively being fixed', icon: 'pinwheel', alwaysShow: true },
  { tag: 'suite', description: 'Project Health suites', icon: 'check-circle', alwaysShow: true },
  { tag: 'command', description: 'Flywheel operator actions', icon: 'refresh-cw', alwaysShow: true },
]);

export function normalizeFlywheelFacet(raw: unknown): string {
  if (typeof raw !== 'string') return 'all';
  const v = raw.trim().toLowerCase();
  if (!v || v === 'all' || v === '*') return 'all';
  return /^[a-z0-9._:/-]{1,128}$/.test(v) ? v : 'all';
}

export function toggleFlywheelFacet(current: string, next: string): string {
  const n = normalizeFlywheelFacet(next);
  return normalizeFlywheelFacet(current) === n ? 'all' : n;
}

export interface FlywheelVerdict {
  readonly state: FlywheelVerdictState;
  readonly severity: FlywheelVerdictSeverity;
  readonly headline: string;
  readonly needs_you_count: number;
  readonly blocking_count: number;
  readonly action_needed_count: number;
  readonly auto_fixing_count: number;
  readonly by_kind?: Partial<Record<FlywheelAttentionKind, number>>;
  readonly oldest_waiting_age_ms?: number | null;
  readonly active_suites_count?: number;
  readonly clean_suites_count?: number;
  readonly live_promoted_rev?: number | null;
  readonly last_promoted_binary_rev?: number | null;
}

export interface FlywheelAttentionItem {
  readonly subject: string;
  readonly kind: FlywheelAttentionKind;
  readonly severity: 'blocking' | 'action_needed';
  readonly priority: number;
  readonly title: string;
  readonly detail: string;
  readonly blocks_count: number;
  readonly age_ms: number;
  readonly primary_action: string;
  readonly task_id?: string | null;
  readonly binding_id?: string | null;
  readonly suite_id?: string | null;
  readonly source_id?: string | null;
  readonly executor_id?: string | null;
  readonly expected_revision?: string | null;
}

export interface FlywheelAutoFixingItem {
  readonly subject: string;
  readonly kind: string;
  readonly title: string;
  readonly binding_id?: string | null;
  readonly source_id?: string | null;
  readonly suite_id?: string | null;
  readonly task_id?: string | null;
  readonly task_title?: string | null;
  readonly task_stage?: string | null;
  readonly task_status?: string | null;
  readonly task_owner?: string | null;
  readonly change_ref?: string | null;
  readonly age_ms: number;
}

export interface FlywheelExecutorInfo {
  readonly id: string;
  readonly label: string;
  readonly kind?: string;
  readonly enabled?: boolean;
  readonly stack_layer?: string | null;
  readonly shadowed_layers?: readonly string[];
  readonly available: boolean;
  readonly stale?: boolean;
  readonly pending_count?: number | null;
  readonly active_count: number;
  readonly landed_count: number;
  readonly changes_per_hr: number;
}

export interface FlywheelSourceInfo {
  readonly id: string;
  readonly label: string;
  readonly kind?: string;
  readonly triage?: string;
  readonly executor?: string;
  readonly enabled?: boolean;
  readonly stack_layer?: string | null;
  readonly shadowed_layers?: readonly string[];
  readonly pending_count?: number | null;
  readonly active_count: number;
  readonly landed_count: number;
}

export interface FlywheelConfiguredExecutor {
  readonly id: string;
  readonly label?: string;
  readonly kind?: string;
  readonly enabled?: boolean;
  readonly stack_layer?: string | null;
  readonly shadowed_layers?: readonly string[];
}

export interface FlywheelConfiguredSource {
  readonly id: string;
  readonly label?: string;
  readonly kind?: string;
  readonly triage?: string;
  readonly executor?: string;
  readonly enabled?: boolean;
  readonly stack_layer?: string | null;
  readonly shadowed_layers?: readonly string[];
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
  readonly total: number;
  readonly by_stage: Readonly<Record<string, number>>;
  readonly by_executor?: Readonly<Record<string, number>>;
}

export interface FlywheelThroughputBucket {
  readonly ts_ms: number;
  readonly landed: number;
  readonly rate_per_hr: number;
  readonly rolling_rate_per_hr?: number;
  readonly partial?: boolean;
  readonly by_tier?: Readonly<Record<string, number>>;
  readonly by_executor?: Readonly<Record<string, number>>;
}

export type FlywheelBlockerCategory = 'waiting' | 'dependency' | 'parked' | 'failure' | 'other';

export interface FlywheelItemBlocker {
  readonly category: FlywheelBlockerCategory;
  readonly label?: string;
  readonly summary: string;
  readonly blocking_task_ids?: readonly string[];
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
  readonly batch_tier?: string;
  readonly change_ref: string | null;
  readonly url: string | null;
  readonly updated_at_ms: number;
  readonly queued_bucket?: 'ready' | 'dag_waiting' | 'attention_blocked' | 'stopped' | null;
  readonly blocks_count?: number;
  readonly blocker?: FlywheelItemBlocker | null;
}

export interface FlywheelParkedItem {
  readonly task_id: string;
  readonly title: string;
  readonly priority: number;
  readonly parked_stage?: string | null;
  readonly reason?: string | null;
  readonly parked_at_ms?: number | null;
  readonly blocks_count?: number;
}

export interface FlywheelActivePrep {
  readonly batch_id?: string | null;
  readonly phase?: string | null;
  readonly size?: number | null;
  readonly target_rev?: number | null;
  readonly task_ids?: readonly string[] | null;
  readonly elapsed_ms?: number | null;
}

export interface FlywheelMergeTrainMetrics {
  readonly window?: string;
  readonly batches_assembled: number;
  readonly batches_submitted: number;
  readonly batches_promoted: number;
  readonly pass_pct: number | null;
  readonly tasks_peeled?: number;
  readonly tasks_peeled_unit?: string;
  readonly peeled_conflicts?: number;
  readonly last_batch_id?: string | null;
  readonly last_prep_ms?: number | null;
  readonly last_verify_ms?: number | null;
  readonly last_submit_ms?: number | null;
  readonly last_promote_ms?: number | null;
  readonly last_overlap_ms?: number | null;
  readonly total_overlap_ms?: number | null;
}

export interface FlywheelDashboardSummary {
  readonly needs_you_count?: number;
  readonly blocking_count?: number;
  readonly action_needed_count?: number;
  readonly auto_fixing_count?: number;
  readonly pending_triage_count?: number;
  readonly triage_counts?: Partial<FlywheelTriageCounts>;
  readonly active_wip: number;
  readonly queued: number;
  readonly ready?: number;
  readonly dag_waiting?: number;
  readonly attention_blocked?: number;
  readonly stopped?: number;
  readonly oldest_ready_age_ms?: number | null;
  readonly todo_count?: number;
  readonly blocked_count?: number;
  readonly working?: number;
  readonly in_review?: number;
  readonly in_flight?: number;
  readonly workers_active?: number;
  readonly workers_max?: number;
  readonly reviewers_active?: number;
  readonly approved: number;
  readonly approved_in_batch?: number;
  readonly approved_waiting_batch?: number;
  readonly submitted: number;
  readonly promoting_targets?: number | readonly (string | number)[];
  readonly promoting_target_tip?: number | string | null;
  readonly promoting_refs?: string | readonly string[];
  readonly live_promoted_rev?: number | null;
  readonly last_promoted_binary_rev?: number | null;
  readonly landed_in_window: number;
  readonly landed_by_tier?: Readonly<Record<string, number>>;
  readonly landed_today?: number;
  readonly landed_today_local?: number;
  readonly landed_today_utc?: number;
  readonly landed_last_1h?: number;
  readonly landed_all_time?: number;
  readonly closed_no_change_in_window?: number;
  readonly closed_no_change_all_time?: number;
  readonly closed_no_change_by_reason?: Readonly<Record<string, number>>;
  readonly total_done?: number;
  readonly changes_per_hr: number;
  readonly rolling_changes_per_hr: number;
  readonly bottleneck_stage: string | null;
  readonly bottleneck_reason: string | null;
  readonly cycle_sample_count?: number;
  readonly median_cycle_ms: number | null;
  readonly p90_cycle_ms: number | null;
  readonly post_recovery_cycle?: {
    readonly recovery_at_ms?: number;
    readonly sample_count?: number;
    readonly median_ms?: number | null;
    readonly p90_ms?: number | null;
  } | null;
}

export interface FlywheelDashboardData {
  readonly window: FlywheelWindowId;
  readonly executor: string;
  readonly source: string;
  readonly tz_offset_min?: number;
  readonly today_start_ms?: number;
  readonly now_ms: number;
  readonly compute_ms?: number;
  readonly warming?: boolean;
  readonly truncated?: boolean;
  readonly snapshot_gen?: number;
  readonly stale_after_ms?: number;
  readonly verdict?: FlywheelVerdict | null;
  readonly triage_counts?: Partial<FlywheelTriageCounts> | null;
  readonly health_triage_counts?: Partial<FlywheelTriageCounts> | null;
  readonly attention_items_total?: number;
  readonly attention_items_truncated?: boolean;
  readonly attention_items?: readonly FlywheelAttentionItem[];
  readonly auto_fixing_total?: number;
  readonly auto_fixing_truncated?: boolean;
  readonly auto_fixing?: readonly FlywheelAutoFixingItem[];
  readonly executors: readonly FlywheelExecutorInfo[];
  readonly sources: readonly FlywheelSourceInfo[];
  readonly configured_executors?: readonly FlywheelConfiguredExecutor[];
  readonly configured_sources?: readonly FlywheelConfiguredSource[];
  readonly summary: FlywheelDashboardSummary;
  readonly stages: readonly FlywheelStageSummary[];
  readonly pressure_series: {
    readonly bucket_ms: number;
    readonly buckets: readonly FlywheelPressureBucket[];
  };
  readonly throughput_series: {
    readonly bucket_ms: number;
    readonly buckets: readonly FlywheelThroughputBucket[];
  };
  readonly lane_health?: {
    readonly submit_lane?: {
      readonly state: string;
      readonly paused?: boolean;
      readonly pause_reason?: string | null;
      readonly paused_by?: string | null;
      readonly queued: number;
      readonly in_batch?: number;
      readonly waiting_batch?: number;
      readonly active?: number;
      readonly active_prep?: FlywheelActivePrep | null;
      readonly baseline_red?: unknown;
      readonly backoff_until_ms?: number | null;
      readonly consecutive_errors?: number;
      readonly last_error?: string | null;
    };
    readonly promote_lane?: {
      readonly state: string;
      readonly paused?: boolean;
      readonly pause_reason?: string | null;
      readonly paused_by?: string | null;
      readonly promoting: number;
      readonly promoting_targets?: number | readonly (string | number)[];
      readonly target_tip?: number | string | null;
      readonly live_promoted_rev?: number | null;
      readonly last_promoted_rev?: number | null;
      readonly last_promoted_binary_rev?: number | null;
      readonly blocked_culprit_rev?: number | null;
      readonly last_error?: string | null;
    };
    readonly merge_train?: FlywheelMergeTrainMetrics;
    readonly circuit_breaker?: {
      readonly state: string;
      readonly label: string;
      readonly parked_count: number;
      readonly parked_items?: readonly FlywheelParkedItem[];
      readonly stopped_count?: number;
      readonly circuit_open?: boolean;
      readonly external_pause_active?: boolean;
    };
  };
  readonly items_total: number;
  readonly items_truncated: boolean;
  readonly items: readonly FlywheelQueueItem[];
}

export interface FlywheelControlRequest {
  readonly action:
    | 'unpark_task'
    | 'repark_task'
    | 'unpark_all'
    | 'pause_dispatch'
    | 'resume_dispatch'
    | 'reset_breaker'
    | 'pause_train'
    | 'resume_train'
    | 'kick_train'
    | 'sync_dag_edges'
    | 'archive_retired_suite';
  readonly task_id?: string;
  readonly task_ids?: readonly string[];
  readonly expected_version?: number;
  readonly lane?: FlywheelTrainLane;
  readonly override_culprit_rev?: number;
  readonly dry_run?: boolean;
  readonly suite_id?: string;
  readonly restore?: boolean;
  readonly reason?: string;
  readonly confirmed?: boolean;
}

export interface FlywheelTriageMutation {
  readonly bindingId: string;
  readonly action: 'accept' | 'defer' | 'reject' | 'reopen';
  readonly expectedRevision?: string | null;
  readonly executor?: string;
  readonly priority?: number;
  readonly reason?: string;
  readonly untilMs?: number;
}

export interface FlywheelResolvedTriageItem {
  readonly binding_id: string;
  readonly title: string;
  readonly source_label?: string;
  readonly source_name?: string;
  readonly triage_status: 'deferred' | 'rejected';
  readonly revision_fingerprint?: string | null;
  readonly deferred_until_ms?: number | null;
  readonly reason?: string | null;
}

export interface FlywheelDagPreview {
  readonly taskIds: readonly string[];
  readonly loading: boolean;
  readonly error: string | null;
  readonly cycleOk: boolean;
  readonly proposedEdges: readonly { readonly src: string; readonly dst: string; readonly dst_terminal: boolean }[];
  readonly existingEdges: readonly { readonly src: string; readonly dst: string; readonly dst_terminal: boolean }[];
  readonly cycleEdges: readonly { readonly src: string; readonly dst: string }[];
  readonly unresolvedRefs: readonly { readonly src: string; readonly dst: string; readonly reason: string }[];
  readonly autoUnblockTaskIds: readonly string[];
}

export interface FlywheelBadgeIndicator {
  readonly tone: 'danger' | 'warn';
  readonly count: number;
  readonly cap: number;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface KpiExplainRow {
  readonly label: string;
  readonly value: string;
}

export interface KpiExplainContent {
  readonly title: string;
  readonly headline: string;
  readonly definition: string;
  readonly scope: string;
  readonly rows: readonly KpiExplainRow[];
}

/** Typed task dependency/blocker neighbor rendered in the Task drawer mini-DAG. */
export interface FlywheelTaskEdgeEntry {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly terminal: boolean;
}

/** Hydrated task payload and mini-DAG projection for the Task Detail drawer. */
export interface FlywheelTaskDetail {
  readonly taskId: string;
  readonly loading: boolean;
  readonly error: string | null;
  readonly title: string | null;
  readonly description: string | null;
  readonly status: string | null;
  readonly priority: number | null;
  readonly owner: string | null;
  readonly parkedReason: string | null;
  readonly blockerSummary: string | null;
  readonly blockerCategory: string | null;
  readonly waitingOnViewer: boolean;
  readonly ready: boolean | null;
  readonly unblocksCount: number;
  readonly dependsOn: readonly FlywheelTaskEdgeEntry[];
  readonly unblocks: readonly FlywheelTaskEdgeEntry[];
  readonly proseMissingDeps: readonly string[];
  readonly reviewCount: number;
  readonly latestVerdict: string | null;
  readonly threadId: string | null;
  readonly changeRef: string | null;
  readonly timeline: ReadonlyArray<{ readonly ts_ms: number; readonly label: string }>;
}

/** Hydrated triage binding payload for the Triage Finding Detail drawer. */
export interface FlywheelTriageDetail {
  readonly bindingId: string;
  readonly loading: boolean;
  readonly error: string | null;
  readonly title: string | null;
  readonly body: string | null;
  readonly sourceName: string | null;
  readonly itemKind: string | null;
  readonly author: string | null;
  readonly url: string | null;
  readonly labels: readonly string[];
  readonly fileScopes: readonly string[];
  readonly priority: number | null;
  readonly revisionFingerprint: string | null;
  readonly triageStatus:
    | 'pending'
    | 'accepted'
    | 'deferred'
    | 'rejected'
    | 'auto_resolved'
    | null;
  readonly decisionReason: string | null;
  readonly deferredUntilMs: number | null;
  readonly executorName: string | null;
  readonly externalExecutor: boolean;
  readonly taskId: string | null;
  readonly suiteId: string | null;
  readonly updatedAtMs: number | null;
}

export interface FlywheelViewCallbacks {
  readonly onSelectWindow?: (windowId: FlywheelWindowId) => void;
  readonly onSelectExecutor?: (executor: string) => void;
  readonly onSelectSource?: (source: string) => void;
  readonly onResetFilters?: () => void;
  readonly onRefresh?: () => void;
  readonly onControl?: (req: FlywheelControlRequest) => void;
  readonly onTriage?: (req: FlywheelTriageMutation) => void;
  readonly onTriageFinding?: (req: FlywheelHealthFindingAction) => void;
  readonly onUndoQueuedTriage?: (clientOpId: string) => void;
  readonly onDismissQueuedTriage?: (clientOpId: string) => void;
  readonly onResolveTriageConflict?: (
    entry: FlywheelQueuedTriageEntry,
    choice: 'take-server' | 'apply-latest',
  ) => void;
  readonly onOpenResolvedTriage?: () => void;
  readonly onPreviewDagSync?: (taskIds: readonly string[]) => void;
  readonly onRunHealth?: (opts: { suiteId?: string; onlyDue?: boolean; force?: boolean }) => void;
  readonly onLoadFullHealth?: () => void;
  readonly onSectionChange?: (section: FlywheelSectionId) => void;
  readonly onSelectSuite?: (suiteId: string) => void;
  readonly onDrawerChange?: (target: FlywheelDrawerTarget | null) => void;
  readonly onRequestSearch?: () => void;
  readonly onNavigate?: (url: string) => void;
}

export interface FlywheelViewStatePatch {
  readonly data?: FlywheelDashboardData | null;
  readonly loading?: boolean;
  readonly loadingVisible?: boolean;
  readonly revalidating?: boolean;
  readonly revalidatingVisible?: boolean;
  readonly error?: string | null;
  readonly actionError?: string | null;
  readonly actionErrorCode?: string | null;
  readonly busyKey?: string | null;
  readonly offline?: boolean;
  readonly connectionState?: FlywheelConnectionState;
  readonly fromCache?: boolean;
  readonly fetchedAtMs?: number | null;
  readonly lastSyncedAtMs?: number | null;
  readonly canQueueOfflineTriage?: boolean;
  readonly queuedTriage?: readonly FlywheelQueuedTriageEntry[];
  readonly windowId?: FlywheelWindowId;
  readonly executor?: string;
  readonly source?: string;
  readonly section?: FlywheelSectionId;
  readonly focusTarget?: string | null;
  readonly drawerTarget?: FlywheelDrawerTarget | null;
  readonly drawerDocked?: boolean;
  readonly mobileLayout?: boolean;
  readonly health?: FlywheelHealthData | null;
  readonly healthUnavailable?: boolean;
  readonly healthError?: string | null;
  readonly healthLoadingVisible?: boolean;
  readonly healthRunningSuite?: string | null;
  readonly healthDetailLoading?: boolean;
  readonly resolvedTriage?: readonly FlywheelResolvedTriageItem[] | null;
  readonly resolvedTriageLoading?: boolean;
  readonly dagPreview?: FlywheelDagPreview | null;
  readonly taskDetail?: FlywheelTaskDetail | null;
  readonly triageDetail?: FlywheelTriageDetail | null;
  readonly triageConflict?: {
    readonly bindingId: string;
    readonly currentRevision: string;
    readonly title: string;
    readonly retry: FlywheelTriageMutation;
  } | null;
}

/** Canonical short display labels for Flywheel attention item kinds. */
const ATTENTION_KIND_LABELS: Readonly<Record<FlywheelAttentionKind, string>> = Object.freeze({
  breaker: 'Breaker',
  train: 'Train',
  parked: 'Parked',
  triage: 'Triage',
  stranded: 'Blocked',
  gate: 'Decision',
});

let popUid = 0;

/** Single plain-text or inline-code token produced by {@link splitInlineCodeSpans}. */
export interface InlineCodeSpan {
  readonly code: boolean;
  readonly text: string;
}

/** Splits single-backtick inline code spans into safe plain/code segments (no HTML parsing). */
export function splitInlineCodeSpans(text: string): readonly InlineCodeSpan[] {
  if (!text.includes('`')) return [{ code: false, text }];
  const out: InlineCodeSpan[] = [];
  const pushPlain = (chunk: string): void => {
    if (!chunk) return;
    const prev = out[out.length - 1];
    if (prev && !prev.code) out[out.length - 1] = { code: false, text: prev.text + chunk };
    else out.push({ code: false, text: chunk });
  };
  let i = 0;
  while (i < text.length) {
    const open = text.indexOf('`', i);
    if (open < 0) {
      pushPlain(text.slice(i));
      break;
    }
    const close = text.indexOf('`', open + 1);
    if (close < 0) {
      pushPlain(text.slice(i));
      break;
    }
    if (close === open + 1) {
      pushPlain(text.slice(i, close + 1));
      i = close + 1;
      continue;
    }
    pushPlain(text.slice(i, open));
    out.push({ code: true, text: text.slice(open + 1, close) });
    i = close + 1;
  }
  return out.length > 0 ? out : [{ code: false, text }];
}

const rawInlineCodeText = new WeakMap<HTMLElement, string>();

function setInlineCodeText(doc: Document, target: HTMLElement, text: string): void {
  if (rawInlineCodeText.get(target) === text) return;
  rawInlineCodeText.set(target, text);
  const spans = splitInlineCodeSpans(text);
  if (spans.length === 1 && !spans[0]!.code) {
    target.textContent = spans[0]!.text;
    return;
  }
  const nodes: Node[] = spans.map((sp) =>
    sp.code ? el(doc, 'code', 'fw-inline-code', sp.text) : doc.createTextNode(sp.text),
  );
  target.replaceChildren(...nodes);
}

/** Normalizes colon-joined source labels like `Health:runtime Efficiency` while preserving `::` and URLs. */
export function formatFlywheelSourceLabel(label: string): string {
  const clean = label.trim();
  if (!clean || clean.includes('::')) return clean;
  return clean.replace(
    /^([A-Za-z][A-Za-z0-9 _-]*):([A-Za-z0-9])/,
    (_m, prefix: string, ch: string) => `${prefix}: ${ch.toUpperCase()}`,
  );
}

/** Shortens long generated hex task IDs (`task-fw-<16hex>`) for compact row metadata. */
export function formatCompactTaskId(taskId: string): string {
  const clean = taskId.trim();
  const m = /^(task-[a-z]+-)([0-9a-f]{12,})$/i.exec(clean);
  return m?.[1] && m[2] ? `${m[1]}${m[2].slice(0, 8)}` : clean;
}

/** Aligns stage labels with the 5-stage pipeline strip (`submitted` -> `Promoting`). */
export function formatFlywheelStageLabel(stage: string, fallback?: string | null): string {
  const norm = stage.trim().toLowerCase();
  const fb = (fallback ?? '').trim();
  if (norm === 'submitted' && (!fb || fb.toLowerCase() === 'submitted')) return 'Promoting';
  if (fb) return fb;
  if (!norm) return '';
  const spaced = norm.replace(/_/g, ' ');
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

const SECTION_CRUMB_LABELS: Readonly<Record<Exclude<FlywheelSectionId, ''>, string>> = Object.freeze({
  attention: 'Triaging',
  sources: 'Sources & Executors',
  'auto-fixing': 'Auto-Fixing',
  health: 'Project Health',
});

const KPI_CRUMB_LABELS: Readonly<Record<FlywheelKpiExplainId, string>> = Object.freeze({
  revision: 'Live Revision',
});

function formatDur(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return '—';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < MINUTE_MS) return `${Math.floor(ms / 1000)}s`;
  if (ms < HOUR_MS) {
    const m = Math.floor(ms / MINUTE_MS);
    const s = Math.floor((ms % MINUTE_MS) / 1000);
    return m < 10 && s > 0 ? `${m}m ${s}s` : `${m}m`;
  }
  if (ms < DAY_MS) {
    const h = Math.floor(ms / HOUR_MS);
    const m = Math.floor((ms % HOUR_MS) / MINUTE_MS);
    return m > 0 ? `${h}h ${m}m` : `${h}h`;
  }
  const d = Math.floor(ms / DAY_MS);
  const h = Math.floor((ms % DAY_MS) / HOUR_MS);
  return h > 0 ? `${d}d ${h}h` : `${d}d`;
}

/** Projects canonical 3-state verdict (`needs_you` | `swarm_working` | `healthy_idle`, §2.1). */
export function resolveFlywheelVerdict(data: FlywheelDashboardData): FlywheelVerdict {
  const v = data.verdict;
  const s = data.summary;
  const revs = readPromoteRevs(data);
  const liveRev = v?.live_promoted_rev ?? revs.live;
  const binRev = v?.last_promoted_binary_rev ?? revs.bin;
  if (v && typeof v.state === 'string' && typeof v.headline === 'string') {
    const needs = intCount(v.needs_you_count);
    const blocking = intCount(v.blocking_count);
    const action = intCount(v.action_needed_count);
    const autoFix = intCount(v.auto_fixing_count);
    const rawHead = v.headline.trim();
    const headline =
      needs === 0 && (rawHead === '' || rawHead === 'All clear' || rawHead === 'Swarm working')
        ? v.state === 'swarm_working' && autoFix > 0
          ? `Healthy · nothing needs you · ${autoFix} auto-fixing`
          : 'Healthy · nothing needs you'
        : v.headline;
    return {
      ...v,
      headline,
      needs_you_count: needs,
      blocking_count: blocking,
      action_needed_count: action,
      auto_fixing_count: autoFix,
      live_promoted_rev: liveRev,
      last_promoted_binary_rev: binRev,
    };
  }
  const items = data.attention_items ?? [];
  const cb = data.lane_health?.circuit_breaker;
  const circuitBlocking = cb?.circuit_open === true || cb?.external_pause_active === true ? 1 : 0;
  const blocking = s.blocking_count !== undefined
    ? intCount(s.blocking_count)
    : items.filter((it) => it.severity === 'blocking').length + (items.length === 0 ? circuitBlocking : 0);
  const needs = s.needs_you_count !== undefined
    ? intCount(s.needs_you_count)
    : Math.max(
        items.length,
        blocking + intCount(s.attention_blocked ?? cb?.parked_count) + intCount(s.pending_triage_count),
      );
  const action = Math.max(0, needs - blocking);
  const autoFix = intCount(s.auto_fixing_count ?? data.auto_fixing_total ?? data.auto_fixing?.length);
  const working = intCount(s.active_wip) > 0 || intCount(s.submitted) > 0;
  const state: FlywheelVerdictState =
    needs > 0 ? 'needs_you' : working || autoFix > 0 ? 'swarm_working' : 'healthy_idle';
  const severity: FlywheelVerdictSeverity =
    blocking > 0 ? 'blocking' : needs > 0 ? 'action_needed' : 'none';
  const headline =
    state === 'needs_you'
      ? `${needs} ${needs === 1 ? 'needs' : 'need'} you`
      : state === 'swarm_working' && autoFix > 0
        ? `Healthy · nothing needs you · ${autoFix} auto-fixing`
        : 'Healthy · nothing needs you';
  return {
    state,
    severity,
    headline,
    needs_you_count: needs,
    blocking_count: blocking,
    action_needed_count: action,
    auto_fixing_count: autoFix,
    live_promoted_rev: liveRev,
    last_promoted_binary_rev: binRev,
  };
}

/** Pure swipe-right-to-snooze threshold gate (`true` strictly at/past `thresholdPx`, default 88 px). */
export function computeFlywheelSwipeCommit(
  inlineDx: number,
  thresholdPx: number = FLYWHEEL_SWIPE_THRESHOLD_PX,
): boolean {
  return Number.isFinite(inlineDx) && Number.isFinite(thresholdPx) && thresholdPx > 0 && inlineDx >= thresholdPx;
}

/** Compact verdict label for the single-line 48 px mobile status strip (`specs/flywheel.md` §4.3 #1). */
export function formatMobileVerdictLabel(verdict: FlywheelVerdict): string {
  if (verdict.state === 'needs_you') {
    if (verdict.blocking_count > 0 || verdict.severity === 'blocking') {
      return verdict.blocking_count > 1 ? `${verdict.blocking_count} Blocked` : 'Blocked';
    }
    const n = Math.max(1, verdict.needs_you_count);
    return `${n} ${n === 1 ? 'Needs' : 'Need'} You`;
  }
  return 'Healthy';
}

/** Calm 1-card summary rendered on mobile when `needs_you == 0` (`specs/flywheel.md` §4.3 #2). */
export function formatMobileCalmSummary(data: FlywheelDashboardData): string {
  const v = resolveFlywheelVerdict(data);
  const autoFix = intCount(
    data.verdict?.auto_fixing_count ?? data.summary.auto_fixing_count ?? data.auto_fixing_total ?? data.auto_fixing?.length,
  );
  const activeSuites = intCount(v.active_suites_count);
  const cleanSuites = Math.min(activeSuites, intCount(v.clean_suites_count));
  const parts: string[] = [];
  if (autoFix > 0) parts.push(`${autoFix} auto-fixing`);
  if (activeSuites > 0) parts.push(`${cleanSuites}/${activeSuites} suites clean`);
  if (parts.length > 0) return `Nothing needs you · ${parts.join(' · ')}`;
  return 'Healthy · nothing needs you';
}

/**
 * Bottom-nav badge indicator (`specs/flywheel.md` §2.1, M2.2 AC #1 & Edge Case #2):
 * driven strictly by `needs_you_count`; MUST return `null` (completely hidden) when count is `0`.
 */
export function computeFlywheelBadgeIndicator(
  data: FlywheelDashboardData | null | undefined,
): FlywheelBadgeIndicator | null {
  if (!data) return null;
  const verdict = resolveFlywheelVerdict(data);
  if (verdict.needs_you_count <= 0) return null;
  const tone: 'danger' | 'warn' =
    verdict.blocking_count > 0 || verdict.severity === 'blocking' ? 'danger' : 'warn';
  const noun = verdict.needs_you_count === 1 ? 'item needs you' : 'items need you';
  return {
    tone,
    count: verdict.needs_you_count,
    cap: 99,
    tooltip: `Flywheel: ${verdict.headline}`,
    ariaLabel: `Flywheel — ${verdict.needs_you_count} ${noun}`,
  };
}

export const FLYWHEEL_PIPELINE_MOVED_MSG =
  'Pipeline moved to Tasks. Enable the Tasks page to view pipeline stages, lanes, items, and trends.' as const;

export interface FlywheelStackSourceRow {
  readonly id: string;
  readonly filterId: string;
  readonly label: string;
  readonly kind: string;
  readonly triage: string;
  readonly executor: string;
  readonly executorLabel: string;
  readonly enabled: boolean;
  readonly stackLayer: string | null;
  readonly shadowedLayers: readonly string[];
  readonly pendingCount: number | null;
  readonly activeCount: number;
}

export interface FlywheelStackExecutorRow {
  readonly id: string;
  readonly label: string;
  readonly kind: string;
  readonly enabled: boolean;
  readonly available: boolean;
  readonly stale: boolean;
  readonly stackLayer: string | null;
  readonly shadowedLayers: readonly string[];
  readonly pendingCount: number | null;
  readonly activeCount: number;
}

export interface FlywheelStackModel {
  readonly sources: readonly FlywheelStackSourceRow[];
  readonly executors: readonly FlywheelStackExecutorRow[];
  readonly enabledSourceCount: number;
  readonly enabledExecutorCount: number;
  readonly disabledCount: number;
}

function isSelfSourceId(raw: string | null | undefined, hasSuite = false): boolean {
  const lc = (raw ?? '').trim().toLowerCase();
  return hasSuite || lc === 'self' || lc === 'health' || lc === 'shift_left' || lc.startsWith('health:');
}

function cleanShadowedLayers(raw: readonly string[] | undefined): readonly string[] {
  if (!Array.isArray(raw) || raw.length === 0) return Object.freeze([]);
  const seen = new Set<string>();
  const out: string[] = [];
  for (const entry of raw) {
    if (typeof entry !== 'string') continue;
    const t = entry.trim();
    if (!t || seen.has(t)) continue;
    seen.add(t);
    out.push(t);
  }
  return Object.freeze(out);
}

function formatSourceKindLabel(kind: string): string {
  switch (kind) {
    case 'store_channel':
      return 'channel';
    case 'github_issues':
      return 'github issues';
    case 'github_prs':
      return 'github PRs';
    default:
      return kind ? kind.replace(/_/g, ' ') : 'source';
  }
}

function formatTriagePolicy(policy: string): {
  readonly label: string;
  readonly tone: 'ok' | 'info' | 'neutral';
} | null {
  if (!policy) return null;
  if (policy === 'auto') return { label: 'auto', tone: 'ok' };
  if (policy === 'trusted_owners') return { label: 'trusted owners', tone: 'info' };
  if (policy === 'manual') return { label: 'manual', tone: 'neutral' };
  return { label: policy.replace(/_/g, ' '), tone: 'neutral' };
}

/** True iff `executor` is an external adapter by ID convention or configured `kind === 'external'`. */
export function isFlywheelExternalExecutorInData(
  executor: string | null | undefined,
  data: FlywheelDashboardData | null | undefined,
): boolean {
  if (isFlywheelExternalExecutor(executor)) return true;
  if (!data || typeof executor !== 'string') return false;
  const lc = executor.trim().toLowerCase();
  if (!lc) return false;
  const cfg = data.configured_executors?.find((e) => e.id.trim().toLowerCase() === lc);
  if (cfg?.kind) return cfg.kind.trim().toLowerCase() === 'external';
  const live = data.executors.find((e) => e.id.trim().toLowerCase() === lc);
  return live?.kind?.trim().toLowerCase() === 'external';
}

/** Projects configured `[[stack]]` sources and executors with layer provenance and honest counts. */
export function projectFlywheelStackModel(d: FlywheelDashboardData): FlywheelStackModel {
  const liveExecById = new Map<string, FlywheelExecutorInfo>();
  for (const ex of d.executors ?? []) {
    const lc = ex.id.trim().toLowerCase();
    if (lc) liveExecById.set(lc, ex);
  }
  const execBase: ReadonlyArray<FlywheelConfiguredExecutor | FlywheelExecutorInfo> =
    d.configured_executors && d.configured_executors.length > 0 ? d.configured_executors : (d.executors ?? []);
  const execDrafts: Array<{
    id: string;
    lc: string;
    label: string;
    kind: string;
    enabled: boolean;
    available: boolean;
    stale: boolean;
    stackLayer: string | null;
    shadowedLayers: readonly string[];
    live: FlywheelExecutorInfo | undefined;
  }> = [];
  const execLabelById = new Map<string, string>();
  const seenExec = new Set<string>();
  for (const ce of execBase) {
    const id = ce.id.trim();
    const lc = id.toLowerCase();
    if (!lc || seenExec.has(lc)) continue;
    seenExec.add(lc);
    const live = liveExecById.get(lc);
    const label = (ce.label ?? live?.label ?? id).trim() || id;
    const kind = (ce.kind ?? live?.kind ?? (lc === 'impromptu' ? 'impromptu' : 'external')).trim().toLowerCase() || 'impromptu';
    const enabled = ce.enabled !== undefined ? ce.enabled !== false : live?.enabled !== false;
    const available = live ? live.available !== false : enabled;
    const stale = live?.stale === true;
    const stackLayer = (ce.stack_layer ?? live?.stack_layer ?? '').trim() || null;
    const shadowedLayers = cleanShadowedLayers(ce.shadowed_layers ?? live?.shadowed_layers);
    execLabelById.set(lc, label);
    execDrafts.push({ id, lc, label, kind, enabled, available, stale, stackLayer, shadowedLayers, live });
  }
  const defaultExec =
    execDrafts.find((e) => e.enabled && e.kind === 'impromptu') ??
    execDrafts.find((e) => e.enabled) ??
    execDrafts[0] ??
    null;
  const defaultExecId = defaultExec?.id ?? 'impromptu';

  const liveSrcById = new Map<string, FlywheelSourceInfo>();
  for (const s of d.sources ?? []) {
    const lc = s.id.trim().toLowerCase();
    if (lc) liveSrcById.set(lc, s);
  }
  const srcBase: ReadonlyArray<FlywheelConfiguredSource | FlywheelSourceInfo> =
    d.configured_sources && d.configured_sources.length > 0 ? d.configured_sources : (d.sources ?? []);
  const srcDrafts: Array<{
    id: string;
    lc: string;
    filterId: string;
    label: string;
    kind: string;
    triage: string;
    executor: string;
    executorLabel: string;
    enabled: boolean;
    stackLayer: string | null;
    shadowedLayers: readonly string[];
    live: FlywheelSourceInfo | undefined;
  }> = [];
  const srcByLc = new Map<string, (typeof srcDrafts)[number]>();
  for (const cs of srcBase) {
    const id = cs.id.trim();
    const lc = id.toLowerCase();
    if (!lc || srcByLc.has(lc)) continue;
    const live = liveSrcById.get(lc);
    const label = formatFlywheelSourceLabel((cs.label ?? live?.label ?? id).trim() || id);
    const kind = (cs.kind ?? live?.kind ?? '').trim().toLowerCase();
    const triage = (cs.triage ?? live?.triage ?? (kind === 'self' ? 'manual' : '')).trim().toLowerCase();
    const executor = (cs.executor ?? live?.executor ?? '').trim() || (defaultExec ? defaultExec.id : '');
    const execLc = executor.toLowerCase();
    const executorLabel = executor ? (execLabelById.get(execLc) ?? liveExecById.get(execLc)?.label ?? executor) : '—';
    const enabled = cs.enabled !== undefined ? cs.enabled !== false : live?.enabled !== false;
    const stackLayer = (cs.stack_layer ?? live?.stack_layer ?? '').trim() || null;
    const shadowedLayers = cleanShadowedLayers(cs.shadowed_layers ?? live?.shadowed_layers);
    const filterId = kind === 'self' ? 'self' : lc;
    const draft = { id, lc, filterId, label, kind, triage, executor, executorLabel, enabled, stackLayer, shadowedLayers, live };
    srcByLc.set(lc, draft);
    srcDrafts.push(draft);
  }

  const selfSourceLc =
    srcDrafts.find((s) => s.enabled && s.kind === 'self')?.lc ??
    srcDrafts.find((s) => s.kind === 'self')?.lc ??
    null;
  const mapSourceLc = (raw: string | null | undefined, hasSuite = false): string | null => {
    const lc = (raw ?? '').trim().toLowerCase();
    if (lc && srcByLc.has(lc)) return lc;
    if (selfSourceLc && isSelfSourceId(lc, hasSuite)) return selfSourceLc;
    return null;
  };

  const liveActiveBySrc = new Map<string, number>();
  for (const s of d.sources ?? []) {
    const mapped = mapSourceLc(s.id);
    if (!mapped) continue;
    liveActiveBySrc.set(mapped, (liveActiveBySrc.get(mapped) ?? 0) + intCount(s.active_count));
  }
  const autoFixBySrc = new Map<string, number>();
  for (const af of d.auto_fixing ?? []) {
    const mapped = mapSourceLc(af.source_id, Boolean(af.suite_id));
    if (!mapped) continue;
    autoFixBySrc.set(mapped, (autoFixBySrc.get(mapped) ?? 0) + 1);
  }

  const pendingBySrc = new Map<string, number>();
  const pendingByExec = new Map<string, number>();
  for (const it of d.attention_items ?? []) {
    if (it.kind !== 'triage' && !it.binding_id) continue;
    const mappedSrc = mapSourceLc(it.source_id, Boolean(it.suite_id));
    if (mappedSrc) pendingBySrc.set(mappedSrc, (pendingBySrc.get(mappedSrc) ?? 0) + 1);
    const srcExec = mappedSrc ? srcByLc.get(mappedSrc)?.executor : '';
    const execLc = (it.executor_id?.trim() || srcExec || defaultExecId).toLowerCase();
    if (execLc) pendingByExec.set(execLc, (pendingByExec.get(execLc) ?? 0) + 1);
  }

  const activeSrcFilter = normalizeFlywheelFacet(d.source);
  const activeExecFilter = normalizeFlywheelFacet(d.executor);
  const truncated = d.attention_items_truncated === true;
  const tcPending = d.triage_counts?.pending ?? d.summary.triage_counts?.pending ?? d.summary.pending_triage_count;

  const sources: FlywheelStackSourceRow[] = srcDrafts.map((s) => {
    let pendingCount: number | null;
    if (s.live && isNum(s.live.pending_count) && s.live.pending_count >= 0) {
      pendingCount = Math.floor(s.live.pending_count);
    } else if (activeSrcFilter !== 'all' && activeSrcFilter !== s.lc && activeSrcFilter !== s.filterId) {
      pendingCount = null;
    } else if (activeExecFilter !== 'all' && s.executor && s.executor.toLowerCase() !== activeExecFilter) {
      pendingCount = null;
    } else if (truncated) {
      pendingCount = activeSrcFilter !== 'all' && isNum(tcPending) ? intCount(tcPending) : null;
    } else {
      pendingCount = pendingBySrc.get(s.lc) ?? 0;
    }
    return Object.freeze({
      id: s.id,
      filterId: s.filterId,
      label: s.label,
      kind: s.kind,
      triage: s.triage,
      executor: s.executor,
      executorLabel: s.executorLabel,
      enabled: s.enabled,
      stackLayer: s.stackLayer,
      shadowedLayers: s.shadowedLayers,
      pendingCount,
      activeCount: Math.max(liveActiveBySrc.get(s.lc) ?? 0, autoFixBySrc.get(s.lc) ?? 0),
    });
  });

  const executors: FlywheelStackExecutorRow[] = execDrafts.map((e) => {
    let pendingCount: number | null;
    if (e.live && isNum(e.live.pending_count) && e.live.pending_count >= 0) {
      pendingCount = Math.floor(e.live.pending_count);
    } else if (activeExecFilter !== 'all' && activeExecFilter !== e.lc) {
      pendingCount = null;
    } else if (activeSrcFilter !== 'all') {
      pendingCount = null;
    } else if (truncated) {
      pendingCount = activeExecFilter !== 'all' && isNum(tcPending) ? intCount(tcPending) : null;
    } else {
      pendingCount = pendingByExec.get(e.lc) ?? 0;
    }
    return Object.freeze({
      id: e.id,
      label: e.label,
      kind: e.kind,
      enabled: e.enabled,
      available: e.available,
      stale: e.stale,
      stackLayer: e.stackLayer,
      shadowedLayers: e.shadowedLayers,
      pendingCount,
      activeCount: intCount(e.live?.active_count),
    });
  });

  const enabledSourceCount = sources.filter((s) => s.enabled).length;
  const enabledExecutorCount = executors.filter((e) => e.enabled).length;
  const disabledCount = (sources.length - enabledSourceCount) + (executors.length - enabledExecutorCount);
  return Object.freeze({
    sources: Object.freeze(sources),
    executors: Object.freeze(executors),
    enabledSourceCount,
    enabledExecutorCount,
    disabledCount,
  });
}

function findStackSource(
  stack: FlywheelStackModel,
  sourceId: string | null | undefined,
  hasSuite = false,
): FlywheelStackSourceRow | null {
  const lc = (sourceId ?? '').trim().toLowerCase();
  if (lc) {
    const exact = stack.sources.find((s) => s.id.toLowerCase() === lc);
    if (exact) return exact;
  }
  if (isSelfSourceId(lc, hasSuite)) {
    return stack.sources.find((s) => s.enabled && s.kind === 'self') ?? stack.sources.find((s) => s.kind === 'self') ?? null;
  }
  return null;
}

function syncProvenanceBadge(
  badge: ImpBadge,
  stackLayer: string | null,
  shadowedLayers: readonly string[],
): void {
  if (!stackLayer) {
    badge.hidden = true;
    setText(badge, '');
    badge.title = '';
    setData(badge, 'stackLayer', null);
    setData(badge, 'shadowedLayers', null);
    return;
  }
  badge.hidden = false;
  badge.size = 'sm';
  badge.tone = shadowedLayers.length > 0 ? 'info' : 'neutral';
  setData(badge, 'part', 'provenance');
  setData(badge, 'stackLayer', stackLayer);
  setData(badge, 'shadowedLayers', shadowedLayers.length > 0 ? shadowedLayers.join(',') : null);
  setText(badge, stackLayer);
  badge.title =
    shadowedLayers.length > 0
      ? `Stack layer: ${stackLayer} (overrides ${shadowedLayers.join(', ')})`
      : `Stack layer: ${stackLayer}`;
}

function readPromoteRevs(
  d: FlywheelDashboardData | null | undefined,
  s = d?.summary,
  pl = d?.lane_health?.promote_lane,
) {
  return {
    tip: s?.promoting_target_tip ?? pl?.target_tip ?? null,
    live: s?.live_promoted_rev ?? pl?.live_promoted_rev ?? pl?.last_promoted_rev ?? null,
    bin: s?.last_promoted_binary_rev ?? pl?.last_promoted_binary_rev ?? null,
  };
}

/** Builds live promoted revision provenance content for the `@rev` popover and drawer. */
export function buildKpiExplainContent(
  data: FlywheelDashboardData,
  id: FlywheelKpiExplainId,
): KpiExplainContent {
  const s = data.summary;
  const v = resolveFlywheelVerdict(data);
  const live = v.live_promoted_rev ?? s.live_promoted_rev ?? null;
  const bin = v.last_promoted_binary_rev ?? s.last_promoted_binary_rev ?? null;
  const { tip } = readPromoteRevs(data);
  const rows: KpiExplainRow[] = [
    { label: 'Live promoted revision', value: live ? `@${live}` : '—' },
    { label: 'Live compiled binary', value: bin ? `@${bin}` : '—' },
    { label: 'Next promoting tip', value: tip ? `@${tip}` : 'None queued' },
  ];
  if (live && bin && live > bin) {
    rows.push({ label: 'Fast-path delta', value: `Docs/UI @${live} ahead of binary @${bin}` });
  }
  return {
    title: KPI_CRUMB_LABELS[id],
    headline: live ? `Live @${live}` : 'No promoted revision recorded',
    definition:
      'Highest revision promoted to the running environment, tracking docs/UI fast-path promotions alongside full binary promotions.',
    scope: 'Live runtime provenance',
    rows,
  };
}

/** Formats the compact snoozed/dismissed triage summary label (empty when both are zero). */
export function formatResolvedTriageLabel(
  counts: Pick<FlywheelTriageCounts, 'snoozed' | 'dismissed'>,
): string {
  const parts: string[] = [];
  if (counts.snoozed > 0) parts.push(`${counts.snoozed} snoozed`);
  if (counts.dismissed > 0) parts.push(`${counts.dismissed} dismissed`);
  return parts.join(' · ');
}

type MobileAuxSheetKind = 'filters' | 'resolved';

interface AttentionRowRefs {
  readonly row: HTMLElement;
  readonly reveal: HTMLElement;
  readonly revealLabel: HTMLElement;
  readonly surface: HTMLElement;
  readonly kindChip: HTMLElement;
  readonly title: HTMLElement;
  readonly detail: HTMLElement;
  readonly meta: HTMLElement;
  readonly actions: HTMLElement;
  readonly conflictBar: HTMLElement;
  actionSig: string;
}

interface StackRowRefs {
  readonly btn: HTMLButtonElement;
  readonly name: HTMLElement;
  readonly statusBadge: ImpBadge;
  readonly layerBadge: ImpBadge;
  readonly meta: HTMLElement;
  readonly counts: HTMLElement;
  filterId: string;
}

interface AutoFixRowRefs {
  readonly row: HTMLElement;
  readonly title: HTMLElement;
  readonly meta: HTMLElement;
  readonly actions: HTMLElement;
  readonly changeBtn: HTMLButtonElement;
  readonly taskBtn: HTMLButtonElement;
  taskId: string;
  changeRef: string;
}

function isDiffViewAvailable(doc: Document): boolean {
  return Boolean(doc.querySelector?.('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
}

/** True when the host shell registers an enabled `tasks` page (or outside a multi-page shell). */
export function isTasksViewAvailable(doc: Document): boolean {
  if (!doc.querySelector?.('[data-wb-view]')) return true;
  return Boolean(doc.querySelector('[data-wb-view="tasks"]:not([data-wb-disabled="true"])'));
}

function formatCacheAge(ms: number): string {
  if (!Number.isFinite(ms) || ms < 1_000) return 'just now';
  return `${formatDur(ms)} ago`;
}

function queuedActionLabel(action: FlywheelQueuedTriageEntry['action']): string {
  if (action === 'defer') return 'Snooze';
  if (action === 'reject') return 'Dismiss';
  return 'Reopen';
}

function attentionPipelineFocus(it: FlywheelAttentionItem): string | null {
  if (it.subject === 'lane:promote') return 'lane:promote';
  if (it.subject === 'lane:submit' || it.kind === 'train') return 'lane:submit';
  if (it.kind === 'breaker' || it.primary_action === 'reset_breaker' || it.primary_action === 'resume_dispatch') {
    return 'lane:breaker';
  }
  return null;
}

function attentionDrawerTarget(it: FlywheelAttentionItem): FlywheelDrawerTarget | null {
  if (it.binding_id) return { kind: 'triage', id: it.binding_id };
  if (it.suite_id) return { kind: 'suite', id: it.suite_id };
  if (attentionPipelineFocus(it)) return null;
  if (it.task_id) return { kind: 'task', id: it.task_id };
  return parseFlywheelDrawerTarget(it.subject);
}

/** Flywheel page custom element (`<imp-flywheel-view>`). */
export class ImpFlywheelView extends HTMLElement {
  private _a: FlywheelViewCallbacks = {};
  private _data: FlywheelDashboardData | null = null;
  private _ad = true;
  private _ck = false;
  private _N = false;
  private _aN = false;
  private _E: string | null = null;
  private _as: string | null = null;
  private _aT: string | null = null;
  private _cm: string | null = null;
  private _aA: string | null = null;
  private _aK: 'offline' | 'reconnecting' | 'stale' | null = null;
  private _aV: 'offline' | 'reconnecting' | 'stale' | null = null;
  private _o: string | null = null;
  private _b = false;
  private _bo: FlywheelConnectionState = 'live';
  private _am = false;
  private _cr: number | null = null;
  private _bJ: number | null = null;
  private _I = false;
  private _M: readonly FlywheelQueuedTriageEntry[] = [];
  private _i = 'all';
  private _h = 'all';
  private _s = false;
  private _bd: FlywheelSectionId = '';
  private _bQ = '';
  private _ao = false;
  private _av: boolean | null = null;
  private _p: string | null = null;
  private _t: FlywheelHealthData | null = null;
  private _bA = false;
  private _bn: string | null = null;
  private _cn = false;
  private _Y: string | null = null;
  private _bw = false;
  private _S: readonly FlywheelResolvedTriageItem[] | null = null;
  private _bq = false;
  private _X: FlywheelDagPreview | null = null;
  private _bt: FlywheelTaskDetail | null = null;
  private _A: FlywheelTriageDetail | null = null;
  private _aI: FlywheelViewStatePatch['triageConflict'] = null;
  private _e: FlywheelDrawerTarget | null = null;
  private _C = true;
  private _c = false;
  private _k: MobileAuxSheetKind | null = null;
  private _U: HTMLElement | null = null;
  private _br = 0;
  private _ar: HTMLElement | null = null;
  private _bH = false;
  private _z = '';
  private _aY = 0;
  private _Z: FlywheelSuiteDrawerTab | null = null;
  private _bk = false;
  private _bV = 1;
  private _ba: number | null = null;
  private _bu: number | null = null;
  private _au: string | null = null;
  private _bx = 'wont_fix';
  private _u: string | null = null;

  private _g = false;
  declare private _bY: HTMLElement | null;
  declare private _aF: HTMLElement | null;
  declare private _ae: HTMLButtonElement | null;
  declare private _Q: HTMLElement | null;

  declare private _R: HTMLButtonElement | null;
  declare private _bU: HTMLElement | undefined;
  declare private _bc: HTMLElement | undefined;
  declare private _ay: HTMLButtonElement | null;
  declare private _v: HTMLElement | null;
  declare private _al: HTMLElement | null;
  private _ct: HTMLButtonElement | null = null;
  declare private _aQ: HTMLElement | undefined;
  private _aB = '';
  declare private _aq: HTMLElement | undefined;
  declare private _cj: HTMLElement | undefined;
  declare private _K: HTMLElement | undefined;
  declare private _bP: HTMLElement | undefined;
  declare private _an: HTMLElement | undefined;
  declare private _bZ: HTMLElement | undefined;
  declare private _H: HTMLElement | undefined;
  declare private _y: HTMLElement | undefined;
  declare private _cp: HTMLElement | undefined;
  declare private _aL: HTMLElement | undefined;
  declare private _aj: HTMLElement | undefined;
  declare private _cy: HTMLElement | undefined;
  declare private _L: HTMLButtonElement | undefined;
  declare private _B: HTMLButtonElement | undefined;
  declare private _aP: HTMLElement | undefined;
  declare private _bm: HTMLButtonElement | undefined;
  private _r = new Map<string, AttentionRowRefs>();
  declare private _dd: HTMLElement | undefined;
  declare private _bb: HTMLButtonElement | undefined;
  declare private _cF: HTMLElement | undefined;
  declare private _cg: HTMLElement | undefined;
  declare private _cG: HTMLElement | undefined;
  declare private _ac: HTMLElement | undefined;
  declare private _bI: HTMLElement | undefined;
  declare private _da: HTMLElement | undefined;
  declare private _ce: HTMLElement | undefined;
  declare private _cW: HTMLElement | undefined;
  declare private _bF: HTMLElement | undefined;
  declare private _ah: HTMLElement | undefined;
  declare private _cx: HTMLElement | undefined;
  declare private _bv: HTMLElement | undefined;
  private _ax = new Map<string, StackRowRefs>();
  private _az = new Map<string, StackRowRefs>();
  declare private _aR: HTMLElement | undefined;
  declare private _cl: HTMLButtonElement | undefined;
  declare private _cY: HTMLElement | undefined;
  declare private _cV: HTMLElement | undefined;
  declare private _aJ: HTMLElement | undefined;
  private _D = new Map<string, AutoFixRowRefs>();
  declare private _at: HTMLElement | undefined;
  private _G = new FlywheelHealthRenderer();
  declare private _aE: HTMLButtonElement | undefined;
  declare private _cJ: HTMLElement | undefined;
  private _cq: HTMLElement | null = null;
  declare private _q: ImpDrawer | null;
  declare private _d: ImpSheet | null;
  declare private _F: HTMLElement | null;
  private _V: StableScrollBodyHandle | null = null;
  declare private _l: ImpPopover | undefined;
  declare private _aH: HTMLElement | undefined;
  private _J:
    | { readonly type: 'filters' }
    | { readonly type: 'kpi'; readonly id: FlywheelKpiExplainId }
    | { readonly type: 'resolved' }
    | null = null;

  private _j = '';
  private _bC = signal('');
  private _bi = signal(false);
  private _bS = signal(0);
  private _aX: (() => void) | null = null;
  private _aZ: AbortController | null = null;

  connectedCallback(): void {
    if (!this._g) this._by();
    this._dt();
    this._aX?.();
    this._aX = registerPageSearch(this, {
      id: 'flywheel.dashboard',
      label: 'Search Flywheel',
      placeholder: 'Search flywheel or #tag…',
      version: this._bS,
      filterActive: this._bi,
      getTags: () => FLYWHEEL_SEARCH_TAGS,
      getFilter: () => this._bC.value,
      applyFilter: (q) => this._bh(q),
      clearFilter: () => this._bh(''),
      getItems: () => this._dz(),
    });
    withHydrating(() => this._f());
  }

  connectedMoveCallback(): void {
    // Preserve mounted DOM, keyed maps, and anchored popovers across moveBefore().
  }

  disconnectedCallback(): void {
    this._aZ?.abort();
    this._aZ = null;
    this._aX?.();
    this._aX = null;
    this._bQ = '';
    this.closeFilters();
    this._O(() => {
      if (this._q?.open) this._q.close('programmatic', undefined, { restoreFocus: false });
      if (this._d?.open) this._d.close('programmatic');
    });
  }

  private _O(fn: () => void): void {
    this._bH = true;
    try {
      fn();
    } finally {
      this._bH = false;
    }
  }

  private _dt(): void {
    this._aZ?.abort();
    const ac = new AbortController();
    this._aZ = ac;
    this._V?.bind(ac.signal);
    const list = this._aP;
    if (!list) return;
    let active: {
      ref: AttentionRowRefs;
      bindingId: string;
      armed: boolean;
      reduced: boolean;
    } | null = null;
    const resetActive = (): void => {
      if (!active) return;
      const { ref } = active;
      ref.surface.style.transform = '';
      setData(ref.row, 'swiping', null);
      setData(ref.row, 'swipeArmed', null);
      setData(ref.row, 'swipeReduced', null);
      setText(ref.revealLabel, 'Snooze 24h');
      active = null;
    };
    attachDrag(list, {
      signal: ac.signal,
      role: 'swipe-row',
      axis: 'x',
      canStart: (ev) => {
        if (
          !this._c ||
          (this._b && !this._I) ||
          !this._a.onTriage ||
          !this._data
        ) {
          return false;
        }
        const t = ev.target instanceof Element ? ev.target : null;
        if (!t || t.closest('button, a, input, select, textarea')) return false;
        const row = t.closest<HTMLElement>('.fw-attention-row[data-swipe-snooze]');
        const bindingId = row?.dataset['swipeSnooze']?.trim() ?? '';
        const subject = row?.dataset['subject'] ?? '';
        const ref = subject ? this._r.get(subject) : undefined;
        if (!row || !bindingId || !ref) return false;
        active = {
          ref,
          bindingId,
          armed: false,
          reduced: getMotionScale(this) === 0,
        };
        return true;
      },
      onFrame: (f) => {
        if (!active) return;
        const { ref, bindingId, reduced } = active;
        if (f.phase === 'start' || f.phase === 'move') {
          const raw = f.inlineDx;
          const pos = raw > 0 ? (raw <= 132 ? raw : 132 + rubberBand(raw - 132, 160)) : 0;
          const armed = computeFlywheelSwipeCommit(raw, FLYWHEEL_SWIPE_THRESHOLD_PX);
          if (armed && !active.armed && !reduced) hapticTick('threshold');
          active.armed = armed;
          setData(ref.row, 'swiping', pos > 0 ? 'true' : null);
          setData(ref.row, 'swipeArmed', armed ? 'true' : null);
          setData(ref.row, 'swipeReduced', reduced && pos > 0 ? 'true' : null);
          setText(ref.revealLabel, armed ? 'Release to snooze 24h' : 'Snooze 24h');
          ref.surface.style.transform =
            !reduced && pos > 0 ? `translate3d(${Math.round(pos)}px, 0, 0)` : '';
          return;
        }
        this._br = Date.now() + 260;
        const commit =
          f.phase === 'end' &&
          computeFlywheelSwipeCommit(f.inlineDx, FLYWHEEL_SWIPE_THRESHOLD_PX) &&
          this._c &&
          (!this._b || this._I) &&
          Boolean(this._a.onTriage) &&
          this._o !== `triage:${bindingId}`;
        resetActive();
        const d = this._data;
        if (!commit || !d) return;
        const item = (d.attention_items ?? []).find(
          (it) => it.binding_id === bindingId && it.primary_action === 'accept_triage',
        );
        if (!item) return;
        if (!reduced) hapticTick('confirm');
        this._a.onTriage?.({
          bindingId,
          action: 'defer',
          expectedRevision: this._aS(bindingId, item.expected_revision),
          untilMs: d.now_ms + FLYWHEEL_MOBILE_SNOOZE_MS,
        });
      },
    });
  }

  private _bp(): void {
    const parts: string[] = [];
    if (this._i !== 'all') {
      const ex = sanitizeNodeSearchTag(`executor:${this._i}`);
      if (ex) parts.push(`#${ex}`);
    }
    if (this._h !== 'all') {
      const src = sanitizeNodeSearchTag(`source:${this._h}`);
      if (src) parts.push(`#${src}`);
    }
    if (this._j) parts.push(this._j);
    const q = parts.join(' ');
    const active = q.length > 0 || this._i !== 'all' || this._h !== 'all';
    if (this._bC.peek() !== q) this._bC.value = q;
    if (this._bi.peek() !== active) this._bi.value = active;
    this._bS.value = this._bS.peek() + 1;
  }

  private _bh(raw: string): void {
    const { tags, rest } = splitSearchTagTokens(raw);
    let nextExec = 'all';
    let nextSrc = 'all';
    for (const t of tags) {
      if (t === 'source' || t === 'executor') {
        this._s = true;
      } else if (t === 'auto_fixing') {
        this._av = true;
      } else if (t.startsWith('executor:')) {
        nextExec = normalizeFlywheelFacet(t.slice('executor:'.length));
      } else if (t.startsWith('source:')) {
        nextSrc = normalizeFlywheelFacet(t.slice('source:'.length));
      }
    }
    const prevExec = this._i;
    const prevSrc = this._h;
    this._j = rest.trim();
    this._i = nextExec;
    this._h = nextSrc;
    this._f();
    this._bp();
    if (
      nextExec === 'all' &&
      nextSrc === 'all' &&
      (nextExec !== prevExec || nextSrc !== prevSrc) &&
      this._a.onResetFilters
    ) {
      this._a.onResetFilters();
    } else {
      if (nextExec !== prevExec) this._a.onSelectExecutor?.(nextExec);
      if (nextSrc !== prevSrc) this._a.onSelectSource?.(nextSrc);
    }
  }

  private _aO(): boolean {
    return hasActiveFlywheelFilter({
      executor: this._i,
      source: this._h,
      searchText: this._j,
    });
  }

  private _dj(): void {
    const hadFacet = this._i !== 'all' || this._h !== 'all';
    const prevExec = this._i;
    const prevSrc = this._h;
    this._j = '';
    this._i = 'all';
    this._h = 'all';
    if (this._g) this._f();
    this._bp();
    if (hadFacet) {
      if (this._a.onResetFilters) {
        this._a.onResetFilters();
      } else {
        if (prevExec !== 'all') this._a.onSelectExecutor?.('all');
        if (prevSrc !== 'all') this._a.onSelectSource?.('all');
      }
    }
  }

  private _aw(focus?: string | null): void {
    if (isTasksViewAvailable(this.ownerDocument) && this._a.onNavigate) {
      const qs = new URLSearchParams({ view: 'tasks', tab: 'pipeline' });
      if (focus) qs.set('focus', focus);
      this._a.onNavigate(`/?${qs.toString()}`);
      return;
    }
    this._as = FLYWHEEL_PIPELINE_MOVED_MSG;
    this._aT = null;
    this._aA = null;
    if (this._g) this._f();
  }

  private _ap(taskId: string, opener?: HTMLElement | null): void {
    if (!taskId) return;
    if (isTasksViewAvailable(this.ownerDocument) && this._a.onNavigate) {
      this._a.onNavigate(`/?view=tasks&task=${encodeURIComponent(taskId)}`);
      return;
    }
    this.openDrawer({ kind: 'task', id: taskId }, opener ?? null, { focusDrawer: true });
  }

  private _dz(): readonly PageSearchItem[] {
    const d = this._data;
    if (!d) return [];
    const needle = this._j.toLowerCase();
    const matches = (hay: string): boolean => !needle || hay.toLowerCase().includes(needle);
    const out: PageSearchItem[] = [];

    // 1. Active `Needs You` items (`specs/flywheel.md` Keyboard & Omnibox Ergonomics)
    for (const att of d.attention_items ?? []) {
      const target = attentionDrawerTarget(att);
      const pipeFocus = target ? null : attentionPipelineFocus(att);
      if (!matches(`${att.subject} ${att.title} ${att.detail} ${att.kind} ${att.source_id ?? ''} ${att.executor_id ?? ''}`)) continue;
      const tags: string[] = ['needs_you'];
      if (att.kind === 'triage' || att.binding_id) tags.push('triage');
      if (att.suite_id) tags.push('suite');
      const srcTag = att.source_id ? sanitizeNodeSearchTag(`source:${att.source_id}`) : null;
      if (srcTag) tags.push(srcTag);
      const exTag = att.executor_id ? sanitizeNodeSearchTag(`executor:${att.executor_id}`) : null;
      if (exTag) tags.push(exTag);
      out.push({
        id: `flywheel:attention:${att.subject}`,
        label: att.title,
        description: att.detail,
        category: 'Triaging',
        icon: att.severity === 'blocking' ? 'shield-alert' : 'alert-triangle',
        badge: ATTENTION_KIND_LABELS[att.kind] ?? att.kind,
        keywords: [
          att.subject,
          att.kind,
          ...(att.task_id ? [att.task_id] : []),
          ...(att.binding_id ? [att.binding_id] : []),
          ...(att.suite_id ? [att.suite_id] : []),
          ...(att.source_id ? [att.source_id] : []),
        ],
        tags,
        scoreBoost: att.severity === 'blocking' ? 60 : 40,
        ...(target
          ? {
              onSelect: () => {
                const row = this._r.get(att.subject)?.row ?? null;
                this.openDrawer(target, row);
              },
            }
          : pipeFocus
            ? { onSelect: () => this._aw(pipeFocus) }
            : {}),
        resolveTarget: () => {
          this._ao = true;
          this._f();
          return this._r.get(att.subject)?.row ?? this._aj ?? null;
        },
      });
    }

    // 2. `Project Health` suites + open rule/gate findings
    for (const suite of this._t?.suites ?? []) {
      const desc = describeHealthSuite(suite);
      const pres = presentHealthSuite(suite);
      const ruleIds = new Set<string>();
      for (const v of suite.open_violations) {
        const pv = parseHealthViolation(v);
        if (pv.gateId) ruleIds.add(pv.gateId);
      }
      if (matches(`${suite.suite_id} ${desc.title} ${pres.summary} ${[...ruleIds].join(' ')}`)) {
        const stags: string[] = ['suite'];
        if (pres.status === 'blocking_fail') stags.push('needs_you');
        else if (pres.status === 'needs_triage') stags.push('triage', 'needs_you');
        out.push({
          id: `flywheel:suite:${suite.suite_id}`,
          label: desc.title,
          description: `${suite.suite_id} · ${pres.summary}`,
          category: 'Project Health',
          icon: pres.icon,
          badge: pres.badgeLabel,
          keywords: [suite.suite_id, desc.gateTag, ...ruleIds],
          tags: stags,
          onSelect: () => {
            const row = this._G.focusSuite(suite.suite_id);
            this.openDrawer({ kind: 'suite', id: suite.suite_id }, row);
          },
          resolveTarget: () => this._G.focusSuite(suite.suite_id) ?? this._at ?? null,
        });
      }
      for (const v of suite.open_violations.slice(0, 6)) {
        if (v.baseline_capped === true) continue;
        const pv = parseHealthViolation(v);
        if (pv.resolution?.triage_status === 'accepted') continue;
        if (!matches(`${suite.suite_id} ${pv.gateId ?? ''} ${pv.summary} ${pv.location ?? ''}`)) {
          continue;
        }
        const fTarget: FlywheelDrawerTarget = pv.resolution?.binding_id
          ? { kind: 'triage', id: pv.resolution.binding_id }
          : { kind: 'suite', id: suite.suite_id };
        out.push({
          id: `flywheel:finding:${suite.suite_id}:${v.fingerprint}`,
          label: pv.summary,
          description: [desc.title, pv.gateId ?? '', pv.location ?? ''].filter(Boolean).join(' · '),
          category: 'Findings',
          icon: 'alert-triangle',
          badge: pv.severityLabel,
          keywords: [
            suite.suite_id,
            ...(pv.gateId ? [pv.gateId] : []),
            ...(pv.location ? [pv.location] : []),
            ...pv.taskRefs,
          ],
          tags: ['triage', 'suite'],
          onSelect: () => this.openDrawer(fTarget, this._G.focusSuite(suite.suite_id)),
        });
      }
    }

    // 3. Configured Sources & Executors
    const stack = projectFlywheelStackModel(d);
    for (const s of stack.sources) {
      if (!matches(`${s.id} ${s.label} ${s.kind} ${s.triage} ${s.executorLabel} ${s.stackLayer ?? ''}`)) continue;
      const tags = ['source'];
      const st = sanitizeNodeSearchTag(`source:${s.filterId}`);
      if (st) tags.push(st);
      out.push({
        id: `flywheel:source:${s.id}`,
        label: s.label,
        description: [formatSourceKindLabel(s.kind), s.triage || '', `→ ${s.executorLabel}`, s.stackLayer ?? ''].filter(Boolean).join(' · '),
        category: 'Sources & Executors',
        icon: 'link',
        badge: s.enabled ? (s.stackLayer ?? 'Source') : 'Disabled',
        keywords: [s.id, s.kind, s.triage, s.executor, ...(s.stackLayer ? [s.stackLayer] : [])],
        tags,
        onSelect: () => {
          this._s = true;
          this._f();
          this._a.onSelectSource?.(toggleFlywheelFacet(this._h, s.filterId));
        },
        resolveTarget: () => {
          this._s = true;
          this._f();
          return this._ax.get(s.id.toLowerCase())?.btn ?? this._bb ?? null;
        },
      });
    }
    for (const ex of stack.executors) {
      if (!matches(`${ex.id} ${ex.label} ${ex.kind} ${ex.stackLayer ?? ''}`)) continue;
      const tags = ['executor'];
      const et = sanitizeNodeSearchTag(`executor:${ex.id}`);
      if (et) tags.push(et);
      out.push({
        id: `flywheel:executor:${ex.id}`,
        label: ex.label,
        description: [ex.kind, ex.stackLayer ?? '', ex.enabled ? 'enabled' : 'disabled'].filter(Boolean).join(' · '),
        category: 'Sources & Executors',
        icon: 'bot',
        badge: ex.enabled ? (ex.stackLayer ?? 'Executor') : 'Disabled',
        keywords: [ex.id, ex.kind, ...(ex.stackLayer ? [ex.stackLayer] : [])],
        tags,
        onSelect: () => {
          this._s = true;
          this._f();
          this._a.onSelectExecutor?.(toggleFlywheelFacet(this._i, ex.id));
        },
        resolveTarget: () => {
          this._s = true;
          this._f();
          return this._az.get(ex.id.toLowerCase())?.btn ?? this._bb ?? null;
        },
      });
    }

    // 4. Auto-Fixing items
    for (const af of d.auto_fixing ?? []) {
      if (!matches(`${af.subject} ${af.title} ${af.task_id ?? ''} ${af.source_id ?? ''} ${af.change_ref ?? ''}`)) continue;
      const tags = ['auto_fixing'];
      const st = af.source_id ? sanitizeNodeSearchTag(`source:${af.source_id}`) : null;
      if (st) tags.push(st);
      out.push({
        id: `flywheel:autofix:${af.subject}`,
        label: af.title,
        description: [af.task_id ?? '', af.source_id ?? '', af.change_ref ?? ''].filter(Boolean).join(' · '),
        category: 'Auto-Fixing',
        icon: 'pinwheel',
        badge: af.task_stage ? formatFlywheelStageLabel(af.task_stage) : 'Fixing',
        keywords: [af.subject, ...(af.task_id ? [af.task_id] : []), ...(af.change_ref ? [af.change_ref] : [])],
        tags,
        ...(af.task_id
          ? { onSelect: () => this._ap(af.task_id!, this._D.get(af.subject)?.row ?? null) }
          : {}),
        resolveTarget: () => {
          this._av = true;
          this._f();
          return this._D.get(af.subject)?.row ?? this._cl ?? null;
        },
      });
    }

    // 5. Flywheel actions
    if (
      this._a.onRunHealth &&
      !this._b &&
      this._Y === null &&
      matches('run due health suites check')
    ) {
      out.push({
        id: 'flywheel:cmd:run_due_health',
        label: 'Run due health suites',
        description: 'Execute overdue and path-triggered Project Health suites',
        category: 'Commands',
        icon: 'refresh-cw',
        badge: 'Action',
        keywords: ['health', 'run_due', 'suites'],
        tags: ['command', 'suite'],
        onSelect: () => this._a.onRunHealth?.({ onlyDue: true }),
      });
    }
    if (this._a.onOpenResolvedTriage) {
      const resolvedLabel = formatResolvedTriageLabel(
        normalizeTriageCounts(d.triage_counts ?? d.summary.triage_counts, d.summary.pending_triage_count),
      );
      if (resolvedLabel && matches(`open_resolved snoozed dismissed triage reopen ${resolvedLabel}`)) {
        out.push({
          id: 'flywheel:cmd:open_resolved',
          label: 'Snoozed & dismissed triage',
          description: `${resolvedLabel} — review or reopen`,
          category: 'Commands',
          icon: 'inbox',
          badge: 'View',
          keywords: ['open_resolved', 'snoozed', 'dismissed', 'triage', 'reopen'],
          tags: ['command', 'triage'],
          onSelect: () => this._cZ(null, false),
        });
      }
    }
    if (
      this._a.onNavigate &&
      isTasksViewAvailable(this.ownerDocument) &&
      matches('open tasks pipeline lanes items trends dwell')
    ) {
      out.push({
        id: 'flywheel:cmd:open_pipeline',
        label: 'Open Tasks Pipeline',
        description: 'Inspect pipeline stages, lanes, queue items, and trends in Tasks',
        category: 'Commands',
        icon: 'pinwheel',
        badge: 'Tasks',
        keywords: ['pipeline', 'lanes', 'items', 'trends', 'dwell'],
        tags: ['command'],
        onSelect: () => this._aw(),
      });
    }
    return out;
  }

  setCallbacks(cb: FlywheelViewCallbacks): void {
    this._a = cb;
    this._aY += 1;
    if (this._g) this._f();
  }

  setState(patch: FlywheelViewStatePatch): void {
    let hydrate = !this._data && Boolean(patch.data);
    if (patch.data !== undefined) {
      const nextData = patch.data;
      if (nextData && nextData.sources.some((src) => formatFlywheelSourceLabel(src.label) !== src.label)) {
        this._data = {
          ...nextData,
          sources: nextData.sources.map((src) => ({ ...src, label: formatFlywheelSourceLabel(src.label) })),
        };
      } else {
        this._data = nextData;
      }
    }
    if (patch.loading !== undefined) this._ad = patch.loading;
    if (patch.loadingVisible !== undefined) this._ck = patch.loadingVisible;
    if (patch.revalidating !== undefined) {
      this._N = patch.revalidating;
      if (patch.revalidatingVisible === undefined) this._aN = patch.revalidating;
    }
    if (patch.revalidatingVisible !== undefined) this._aN = patch.revalidatingVisible;
    if (patch.error !== undefined) this._E = patch.error;
    if (patch.actionError !== undefined) {
      this._as = patch.actionError;
      if (patch.actionError === null && patch.actionErrorCode === undefined) {
        this._aT = null;
      }
    }
    if (patch.actionErrorCode !== undefined) this._aT = patch.actionErrorCode;
    if (patch.busyKey !== undefined) this._o = patch.busyKey;
    if (patch.offline !== undefined) {
      this._b = patch.offline;
      if (patch.connectionState === undefined) {
        this._bo = patch.offline ? 'offline' : 'live';
      }
    }
    if (patch.connectionState !== undefined) {
      this._bo = patch.connectionState;
      if (patch.offline === undefined) {
        this._b = patch.connectionState !== 'live';
      }
    }
    if (patch.fromCache !== undefined) this._am = patch.fromCache;
    if (patch.fetchedAtMs !== undefined) this._cr = patch.fetchedAtMs;
    if (patch.lastSyncedAtMs !== undefined) this._bJ = patch.lastSyncedAtMs;
    if (patch.canQueueOfflineTriage !== undefined) {
      this._I = patch.canQueueOfflineTriage;
    }
    if (patch.queuedTriage !== undefined) this._M = patch.queuedTriage;
    if (patch.executor !== undefined) this._i = normalizeFlywheelFacet(patch.executor);
    if (patch.source !== undefined) this._h = normalizeFlywheelFacet(patch.source);
    if (patch.section !== undefined) {
      this._bd = patch.section;
      if (patch.section === 'sources') this._s = true;
      else if (patch.section === 'auto-fixing') this._av = true;
      else if (patch.section === 'attention') this._ao = true;
    }
    if (patch.health !== undefined) this._t = patch.health;
    if (patch.healthUnavailable !== undefined) this._bA = patch.healthUnavailable;
    if (patch.healthError !== undefined) this._bn = patch.healthError;
    if (patch.healthLoadingVisible !== undefined) {
      this._cn = patch.healthLoadingVisible;
    }
    if (patch.healthRunningSuite !== undefined) this._Y = patch.healthRunningSuite;
    if (patch.healthDetailLoading !== undefined) this._bw = patch.healthDetailLoading;
    if (patch.resolvedTriage !== undefined) this._S = patch.resolvedTriage;
    if (patch.resolvedTriageLoading !== undefined) {
      this._bq = patch.resolvedTriageLoading;
    }
    if (patch.dagPreview !== undefined) this._X = patch.dagPreview;
    if (patch.taskDetail !== undefined) this._bt = patch.taskDetail;
    if (patch.triageDetail !== undefined) this._A = patch.triageDetail;
    if (patch.triageConflict !== undefined) this._aI = patch.triageConflict;
    if (patch.drawerDocked !== undefined && patch.drawerDocked !== this._C) {
      this._C = patch.drawerDocked;
      hydrate = true;
    }
    if (patch.mobileLayout !== undefined && patch.mobileLayout !== this._c) {
      hydrate = true;
      this._c = patch.mobileLayout;
      this._z = '';
      if (this._c) {
        this._J = null;
        if (this._l?.open) this._l.hide();
      } else {
        this._k = null;
        this._U = null;
      }
    }
    if (patch.drawerTarget !== undefined) {
      this._bN(patch.drawerTarget, null, false);
    } else if (patch.focusTarget !== undefined && patch.focusTarget !== null) {
      const parsed = parseFlywheelDrawerTarget(patch.focusTarget);
      if (parsed) this._bN(parsed, null, false);
    }

    if (!this._g && this.isConnected) this._by();
    if (this._g) {
      if (hydrate) withHydrating(() => this._f());
      else this._f();
    }

    if (patch.focusTarget) this.resolveFocusElement(patch.focusTarget);
  }

  get drawerTarget(): FlywheelDrawerTarget | null {
    return this._e;
  }

  get drawerOpen(): boolean {
    return Boolean(
      (this._e && (this._q?.open || this._d?.open)) ||
        (this._k && this._d?.open),
    );
  }

  get sheetOpen(): boolean {
    return Boolean(this._d?.open && (this._e !== null || this._k !== null));
  }

  get mobileLayout(): boolean {
    return this._c;
  }

  get selectedRowKey(): string | null {
    return this._u;
  }

  setDrawerDocked(docked: boolean): void {
    if (this._C === docked) return;
    this._C = docked;
    if (this._g) withHydrating(() => this._cc());
  }

  setMobileLayout(mobile: boolean): void {
    if (this._c === mobile) return;
    this.setState({ mobileLayout: mobile });
  }

  /** Opens or updates the unified detail surface (`<imp-drawer>` on desktop/tablet, `<imp-sheet>` on mobile). */
  openDrawer(
    target: FlywheelDrawerTarget,
    opener?: HTMLElement | null,
    opts?: { readonly emit?: boolean; readonly focusDrawer?: boolean },
  ): void {
    this.closeFilters();
    this._k = null;
    this._U = null;
    const changed = this._bN(target, opener ?? null, opts?.emit !== false);
    if (this._g) this._f();
    if (opts?.focusDrawer && (changed || opener)) {
      const host = this._c
        ? (this._d?.open ? this._d : null)
        : (this._q?.open && this._C ? this._q : null);
      host
        ?.querySelector<HTMLElement>(
          '[data-initial-focus], .fw-drawer-tab[aria-selected="true"], .fw-drawer-body button:not([disabled]), .imp-drawer-close, .imp-sheet-close',
        )
        ?.focus({ preventScroll: true });
    }
  }

  /** Closes the active detail `<imp-drawer>` or `<imp-sheet>`, clears `focus=`, and restores opener focus. */
  closeDrawer(opts?: { readonly emit?: boolean; readonly restoreFocus?: boolean }): boolean {
    return this._cQ(opts?.emit !== false, opts?.restoreFocus !== false);
  }

  private _cQ(emit: boolean, restore: boolean, fromSheet = false): boolean {
    const hadAux = this._k !== null;
    const hadTarget = this._e !== null;
    if (!hadAux && !hadTarget && !this._q?.open && !this._d?.open) return false;
    if (hadAux && !hadTarget) {
      const auxOpener = this._U;
      this._k = null;
      this._U = null;
      this._z = '';
      this._p = null;
      if (this._d?.open) this._O(() => this._d!.close('programmatic'));
      if (this._g) this._f();
      if (restore) this._cX(auxOpener, null);
      return true;
    }
    const prevTarget = this._e;
    const opener = this._ar;
    const wasDocked = !fromSheet && !this._c && this._C;
    const wasSheet = fromSheet || this._c || Boolean(this._d?.open);
    this._k = null;
    this._U = null;
    this._e = null;
    this._ar = null;
    this._z = '';
    if (this._p?.startsWith('drawer_')) this._p = null;
    this._X = null;
    this._O(() => {
      if (this._q?.open) this._q.close('programmatic', undefined, { restoreFocus: restore && !wasDocked });
      if (this._d?.open) this._d.close('programmatic');
    });
    if (this._g) this._f();
    if (emit) this._a.onDrawerChange?.(null);
    if (restore) {
      if (wasDocked) this._cs(opener, prevTarget);
      else if (wasSheet) this._cX(opener, prevTarget);
    }
    return true;
  }

  private _ca(kind: MobileAuxSheetKind, opener: HTMLElement): void {
    if (this._k === kind && this._d?.open) {
      this.closeDrawer({ emit: false, restoreFocus: true });
      return;
    }
    const hadCanonical = this._e !== null;
    if (hadCanonical) {
      this._e = null;
      this._ar = null;
      this._X = null;
      this._a.onDrawerChange?.(null);
    }
    this._p = null;
    this._k = kind;
    this._U = opener;
    this._z = '';
    if (this._g) this._f();
    if (this._d?.open) {
      const initial =
        (kind === 'filters'
          ? this._d.querySelector<HTMLElement>('.fw-drawer-body button[data-active="true"]:not([disabled])')
          : null) ??
        this._d.querySelector<HTMLElement>('.fw-drawer-body button:not([disabled])') ??
        this._d.querySelector<HTMLElement>('.imp-sheet-close') ??
        null;
      initial?.focus({ preventScroll: true });
    }
  }

  private _cX(
    opener: HTMLElement | null,
    prevTarget: FlywheelDrawerTarget | null,
  ): void {
    const doc = this.ownerDocument;
    const active = doc.activeElement;
    if (opener && opener.isConnected && !this._af(opener)) {
      if (active === opener || (active instanceof HTMLElement && opener.contains(active))) return;
      this._cs(opener, prevTarget);
      return;
    }
    if (
      active instanceof HTMLElement &&
      active !== doc.body &&
      active !== doc.documentElement &&
      active.isConnected &&
      !this._af(active) &&
      !this._d?.contains(active) &&
      !this._q?.contains(active)
    ) {
      return;
    }
    this._cs(opener, prevTarget);
  }

  private _bN(
    rawNext: FlywheelDrawerTarget | null,
    opener: HTMLElement | null,
    emit: boolean,
  ): boolean {
    const next = rawNext;
    const same = sameFlywheelDrawerTarget(this._e, next);
    if (opener && !this._q?.contains(opener) && !this._d?.contains(opener)) {
      this._ar = opener;
    } else if (next && !this._ar && this._g) {
      this._ar = this._cN(next);
    }
    if (same) return false;
    this._e = next;
    this._z = '';
    this._p = null;
    this._X = null;
    this._Z = null;
    this._bk = false;
    this._bV = 1;
    this._ba = null;
    this._bu = null;
    this._au = null;
    this._bx = 'wont_fix';
    if (emit) {
      if (next?.kind === 'suite') this._a.onSelectSuite?.(next.id);
      this._a.onDrawerChange?.(next);
    }
    return true;
  }

  private _cN(target: FlywheelDrawerTarget | null): HTMLElement | null {
    if (!target || !this._g) return null;
    switch (target.kind) {
      case 'suite': {
        const row = this._G.focusSuite(target.id);
        return row?.querySelector<HTMLElement>('.fw-suite-title, button') ?? row;
      }
      case 'kpi':
        return this._ae;
      case 'triage': {
        for (const ref of this._r.values()) {
          if (ref.row.dataset['fwNav'] === `triage:${target.id}`) return ref.row;
        }
        return null;
      }
      case 'task': {
        for (const ref of this._r.values()) {
          if (ref.row.dataset['fwNav'] === `task:${target.id}`) return ref.row;
        }
        for (const ref of this._D.values()) {
          if (ref.taskId === target.id) return ref.row;
        }
        return null;
      }
      default:
        return null;
    }
  }

  private _cs(
    opener: HTMLElement | null,
    prevTarget: FlywheelDrawerTarget | null,
  ): void {
    const usable = (node: HTMLElement | null | undefined): node is HTMLElement =>
      Boolean(
        node &&
          node.isConnected &&
          !this._af(node) &&
          !('disabled' in node && node.disabled === true),
      );
    const headerOrder = this._c
      ? [this._R, this._ay]
      : [this._ay, this._R];
    const candidate = [
      opener,
      this._cN(prevTarget),
      this._bK()[0],
      ...headerOrder,
    ].find(usable);
    if (!candidate) return;
    if (
      candidate.tabIndex < 0 &&
      candidate.tagName !== 'BUTTON' &&
      candidate.tagName !== 'A' &&
      candidate.tagName !== 'INPUT'
    ) {
      candidate.tabIndex = -1;
    }
    candidate.focus({ preventScroll: true });
  }

  private _af(node: HTMLElement): boolean {
    for (let cur: HTMLElement | null = node; cur && cur !== this; cur = cur.parentElement) {
      if (cur.hidden || cur.hasAttribute('hidden')) return true;
    }
    return false;
  }

  private _bK(): HTMLElement[] {
    if (!this._H || this._H.hidden) return [];
    const out: HTMLElement[] = [];
    for (const row of this._H.querySelectorAll<HTMLElement>('[data-fw-nav]')) {
      if (!row.dataset['fwNav']) continue;
      if (this._af(row)) continue;
      out.push(row);
    }
    return out;
  }

  private _bB(rows?: readonly HTMLElement[]): void {
    if (!this._H) return;
    const key = this._u;
    const all = rows ?? this._H.querySelectorAll<HTMLElement>('[data-fw-nav]');
    let found = false;
    for (const row of all) {
      const sel = key !== null && !found && row.dataset['fwNav'] === key && !this._af(row);
      if (sel) found = true;
      setData(row, 'fwSelected', sel ? 'true' : null);
    }
    if (key !== null && !found) this._u = null;
  }

  /** Moves `j`/`k` row selection across visible Triaging, Auto-Fixing, and Project Health rows. */
  moveRowCursor(delta: 1 | -1): boolean {
    if (!this._g) return false;
    const rows = this._bK();
    if (rows.length === 0) {
      this._u = null;
      return false;
    }
    const curIdx = this._u
      ? rows.findIndex((r) => r.dataset['fwNav'] === this._u)
      : -1;
    const nextIdx =
      curIdx < 0
        ? delta > 0
          ? 0
          : rows.length - 1
        : Math.max(0, Math.min(rows.length - 1, curIdx + delta));
    const target = rows[nextIdx]!;
    this._u = target.dataset['fwNav'] ?? null;
    this._bB(rows);
    if (target.tabIndex < 0) target.tabIndex = -1;
    target.focus();
    return true;
  }

  /** Opens or updates the right `<imp-drawer>` for the active `j`/`k` row (`Enter`). */
  activateRowCursor(): boolean {
    if (!this._g || !this._u) return false;
    const rows = this._bK();
    const row = rows.find((r) => r.dataset['fwNav'] === this._u) ?? null;
    if (!row) return false;
    const pipeFocus = row.dataset['fwPipeline'];
    if (pipeFocus) {
      this._aw(pipeFocus);
      return true;
    }
    const target = parseFlywheelDrawerTarget(row.dataset['fwNav']);
    if (!target) return false;
    if (target.kind === 'task' && row.classList.contains('fw-autofix-row')) {
      this._ap(target.id, row);
      return true;
    }
    const focusEl =
      row.querySelector<HTMLElement>('.fw-suite-title') ?? row;
    this.openDrawer(target, focusEl, { focusDrawer: true });
    return true;
  }

  /** `r` shortcut: re-runs focused suite when idle & online, else refreshes Flywheel snapshot. */
  runFocusedOrRefresh(): boolean {
    const focused =
      (this._u ? parseFlywheelDrawerTarget(this._u) : null) ??
      (this._e?.kind === 'suite' ? this._e : null);
    if (
      focused?.kind === 'suite' &&
      this._a.onRunHealth &&
      !this._b &&
      this._Y === null
    ) {
      const suite = this._t?.suites.find((s) => s.suite_id === focused.id);
      if (suite && suite.configured !== false && suite.enabled !== false) {
        this._a.onRunHealth({ suiteId: suite.suite_id });
        return true;
      }
    }
    if (this._a.onRefresh) {
      this._a.onRefresh();
      return true;
    }
    return false;
  }

  /** Fallback `/` search focus when no enclosing Workbench `PageSearchHost` is mounted. */
  focusInlineSearch(): boolean {
    if (!this._g) return false;
    const anchor = this._R;
    if (!anchor) return false;
    if (this._c) {
      if (this._k !== 'filters' || !this._d?.open) this._ca('filters', anchor);
    } else if (!this._l?.open || this._J?.type !== 'filters') {
      this._cd({ type: 'filters' }, anchor);
    }
    const host = this._c ? this._F : this._aH;
    const inp = host?.querySelector<HTMLInputElement>('input[data-fw-search="true"]');
    if (!inp) return false;
    inp.focus({ preventScroll: true });
    inp.select();
    return true;
  }

  /** Returns true when a double-tap confirmation is currently armed (disarmed first on `Escape`). */
  disarmPendingConfirm(): boolean {
    let disarmed = false;
    if (this._p !== null) {
      this._p = null;
      disarmed = true;
    }
    if (this._G.disarmActions()) disarmed = true;
    if (disarmed && this._g) this._f();
    return disarmed;
  }

  /** Ordered `Escape` ladder: armed double-tap -> popover -> drawer -> active filter -> row cursor. */
  stepEscape(opts?: { readonly overlayOnly?: boolean }): boolean {
    if (!this._g) return false;
    if (this.disarmPendingConfirm()) return true;
    if (this._l?.open) {
      const anchor = this._l.anchor instanceof HTMLElement ? this._l.anchor : null;
      this._aC();
      anchor?.focus({ preventScroll: true });
      return true;
    }
    if (this.drawerOpen) {
      return this.closeDrawer({ emit: true, restoreFocus: true });
    }
    if (opts?.overlayOnly) return false;
    if (!hasPageSearchHost(this) && (this._bi.peek() || this._aO())) {
      const prev = this.ownerDocument.activeElement;
      this._bh('');
      recoverFilterFocus(this.ownerDocument, prev, this);
      return true;
    }
    if (this._u !== null) {
      this._u = null;
      this._bB();
      return true;
    }
    return false;
  }

  /** Resolves a target element for URL `focus=` or `section=` (controller handles scrolling). */
  resolveFocusElement(raw: string): HTMLElement | null {
    const clean = raw.trim();
    if (!clean || !this._g) return null;
    if (clean === 'section:health') return this._at!;
    if (clean === 'section:sources') return this._dd!;
    if (clean === 'section:auto-fixing') return this._aR!;
    if (clean === 'section:attention') return this._aj!;
    if (clean.startsWith('suite:')) {
      return this._G.focusSuite(clean.slice('suite:'.length));
    }
    const att =
      this._r.get(clean) ??
      this._r.get(`task:${clean}`) ??
      this._r.get(`binding:${clean}`);
    if (att) return att.row;
    const itemId = clean.startsWith('task:') ? clean.slice('task:'.length) : clean;
    for (const ref of this._D.values()) {
      if (ref.taskId === itemId) return ref.row;
    }
    return null;
  }

  closeFilters(): void {
    this._p = null;
    this._aC();
    this._G.closePopovers();
  }

  /** Drops all cached snapshot references and rendered row DOM on unmount, store change, or sign-out. */
  clearSnapshot(): void {
    this._data = null;
    this._t = null;
    this._bA = false;
    this._bn = null;
    this._cn = false;
    this._bw = false;
    this._S = null;
    this._bq = false;
    this._bt = null;
    this._A = null;
    this._X = null;
    this._aI = null;

    this._E = null;
    this._as = null;
    this._aT = null;
    this._cm = null;
    this._aA = null;
    this._aK = null;
    this._aV = null;
    this._k = null;
    this._U = null;
    this._am = false;
    this._cr = null;
    this._bJ = null;
    this._M = [];
    this._ad = true;
    this._ck = false;
    this._N = false;
    this._aN = false;
    this._cu();
    if (this._g) this._f();
  }

  private _cu(): void {
    this.closeFilters();
    this._r.clear();
    this._ax.clear();
    this._az.clear();
    this._D.clear();
    this._G.reset();
    if (!this._g) return;
    syncChildren(this._aP!, []);
    syncChildren(this._ce!, []);
    syncChildren(this._bF!, []);
    syncChildren(this._ac!, []);
    this._ac!.hidden = true;
    syncChildren(this._ah!, []);
    this._ah!.hidden = true;
    setText(this._cg!, '');
    syncChildren(this._aJ!, []);
    this._aj!.hidden = true;
    if (this._B) {
      this._B.hidden = true;
      setText(this._B, '');
    }
    if (this._y) this._y.hidden = true;
    if (this._aQ) {
      syncChildren(this._aQ, []);
      this._aQ.hidden = true;
      this._aB = '';
    }
    if (this._aL) setText(this._aL, '');
    if (this._v) this._v.hidden = true;
    if (this._al) setText(this._al, '');
    this._aR!.hidden = true;
    this._at!.hidden = true;
    if (this._aH) syncChildren(this._aH, []);
    this._z = '';
    this._V?.reset();
    if (this._F) syncChildren(this._F, []);
    if (this._q && this._q.title !== '') this._q.title = '';
    if (this._d && this._d.title !== '') this._d.title = '';

  }

  private _cv(key: string, ev: MouseEvent, run: () => void): void {
    if (!ev.isTrusted) return;
    if (this._p !== key) {
      this._p = key;
      this._f();
      return;
    }
    this._p = null;
    run();
  }

  private _by(): void {
    defineBadge();
    defineIcon();
    defineSkeleton();
    defineStateCard();
    this._g = true;
    const doc = this.ownerDocument;

    const scroll = el(doc, 'div', 'fw-scroll');
    const wrap = el(doc, 'div', 'fw-wrap');

    // Band 0 — Verdict & Global Control Bar (`specs/flywheel.md`)
    const band0 = el(doc, 'header', 'fw-band0');
    band0.dataset['band'] = 'verdict';
    const b0Start = el(doc, 'div', 'fw-band0-start');
    const b0Title = el(doc, 'div', 'fw-band0-title');
    const dot = el(doc, 'span', 'fw-verdict-dot');
    dot.setAttribute('aria-hidden', 'true');
    const headline = el(doc, 'h1', 'fw-verdict-headline', 'Flywheel');
    b0Title.append(dot, headline);
    const b0Meta = el(doc, 'div', 'fw-band0-meta');
    const revBtn = el(doc, 'button', 'fw-rev-pill');
    revBtn.dataset['kpiExplain'] = 'revision';
    revBtn.hidden = true;
    revBtn.addEventListener('click', () => this._bW({ type: 'kpi', id: 'revision' }, revBtn));
    const syncChip = el(doc, 'span', 'fw-sync-chip');
    syncChip.setAttribute('role', 'status');
    syncChip.setAttribute('aria-live', 'polite');
    b0Meta.append(revBtn, syncChip);
    b0Start.append(b0Title, b0Meta);

    const b0End = el(doc, 'div', 'fw-band0-end');
    const searchClearChip = el(doc, 'button', 'fw-filter-pill');
    searchClearChip.dataset['action'] = 'clear-search-filter';
    searchClearChip.hidden = true;
    const searchClearText = (this._cJ = el(doc, 'span', 'fw-filter-pill-text'));
    const searchClearX = el(doc, 'span', 'fw-filter-pill-x', '×');
    searchClearX.setAttribute('aria-hidden', 'true');
    searchClearChip.append(searchClearText, searchClearX);
    searchClearChip.addEventListener('click', () => {
      this._j = '';
      this._f();
    });

    const filterBtn = el(doc, 'button', 'fw-btn');
    filterBtn.dataset['action'] = 'filters';
    filterBtn.setAttribute('aria-haspopup', 'dialog');
    const filterIcon = (this._bU = iconEl(doc, 'filter', true));
    const filterLabel = (this._bc = el(doc, 'span', undefined, 'Filters'));
    filterBtn.append(filterIcon, filterLabel);
    filterBtn.addEventListener('click', () => this._bW({ type: 'filters' }, filterBtn));

    const refreshBtn = el(doc, 'button', 'fw-icon-btn');
    refreshBtn.dataset['action'] = 'refresh';
    refreshBtn.setAttribute('aria-label', 'Refresh Flywheel');
    refreshBtn.title = 'Refresh Flywheel';
    refreshBtn.append(iconEl(doc, 'refresh-cw'));
    refreshBtn.addEventListener('click', () => this._a.onRefresh?.());

    b0End.append(searchClearChip, filterBtn, refreshBtn);
    band0.append(b0Start, b0End);

    const statusStrip = el(doc, 'div', 'fw-status-strip');
    statusStrip.dataset['band'] = 'status-strip';
    statusStrip.setAttribute('role', 'status');
    statusStrip.setAttribute('aria-live', 'polite');
    statusStrip.hidden = true;
    const statusStripText = el(doc, 'span', 'fw-status-strip-text');
    const statusStripRetry = el(doc, 'button', 'fw-btn', 'Retry');
    statusStripRetry.dataset['action'] = 'status-retry';
    statusStripRetry.addEventListener('click', () => this._a.onRefresh?.());
    const statusStripDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    statusStripDismiss.dataset['action'] = 'dismiss-status';
    statusStripDismiss.setAttribute('aria-label', 'Dismiss status');
    statusStripDismiss.append(iconEl(doc, 'x'));
    statusStripDismiss.addEventListener('click', () => {
      if (!this._aK) return;
      this._aV = this._aK;
      this._f();
    });
    statusStrip.append(statusStripText, statusStripRetry, statusStripDismiss);

    const outboxBanner = (this._aQ = el(doc, 'div', 'fw-outbox-banner'));
    outboxBanner.dataset['band'] = 'outbox';
    outboxBanner.setAttribute('role', 'region');
    outboxBanner.setAttribute('aria-label', 'Offline triage queue and conflicts');
    outboxBanner.hidden = true;

    const noticeBar = (this._aq = el(doc, 'div', 'fw-inline-notice fw-notice-banner'));
    noticeBar.setAttribute('role', 'status');
    noticeBar.hidden = true;
    const noticeText = (this._cj = el(doc, 'span', 'fw-notice-text'));
    const noticeDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    noticeDismiss.dataset['action'] = 'dismiss-notice';
    noticeDismiss.setAttribute('aria-label', 'Dismiss notice');
    noticeDismiss.append(iconEl(doc, 'x'));
    noticeDismiss.addEventListener('click', () => {
      const cur = this._as ?? (this._data ? this._E : null);
      if (!cur) return;
      this._aA = cur;
      this._f();
    });
    noticeBar.append(noticeText, noticeDismiss);

    const stateWrap = (this._K = el(doc, 'div', 'fw-state-wrap'));
    stateWrap.hidden = true;

    const mainStack = (this._H = el(doc, 'div', 'fw-main'));

    // Mobile calm summary card (`specs/flywheel.md` — shown on `< 768 px` when `K == 0`)
    const calmCard = (this._y = el(doc, 'section', 'fw-card fw-calm-card'));
    calmCard.dataset['band'] = 'calm-status';
    calmCard.setAttribute('aria-label', 'Flywheel status');
    calmCard.hidden = true;
    const calmDot = (this._cp = el(doc, 'span', 'fw-verdict-dot'));
    calmDot.dataset['tone'] = 'ok';
    calmDot.setAttribute('aria-hidden', 'true');
    const calmText = (this._aL = el(doc, 'span', 'fw-calm-text'));
    calmCard.append(calmDot, calmText);

    // Band 1 — Triaging queue (0 px / hidden when nothing needs human action)
    const band1 = (this._aj = el(doc, 'section', 'fw-card fw-band1'));
    band1.dataset['band'] = 'needs-you';
    band1.setAttribute('aria-label', 'Triaging');
    band1.hidden = true;
    const b1Head = el(doc, 'div', 'fw-band1-head');
    const b1Title = (this._cy = el(doc, 'h2', 'fw-section-title', 'Triaging'));
    const b1Acts = el(doc, 'div', 'fw-row-actions');
    const resolvedBtn = (this._B = el(doc, 'button', 'fw-link-btn'));
    resolvedBtn.dataset['action'] = 'resolved-triage';
    resolvedBtn.setAttribute('aria-haspopup', 'dialog');
    resolvedBtn.hidden = true;
    resolvedBtn.addEventListener('click', () => this._cZ(resolvedBtn, true));
    const unparkAllBtn = (this._L = el(doc, 'button', 'fw-btn'));
    unparkAllBtn.dataset['action'] = 'unpark-all';
    unparkAllBtn.hidden = true;
    unparkAllBtn.addEventListener('click', (ev) => this._ds(ev));
    b1Acts.append(resolvedBtn, unparkAllBtn);
    b1Head.append(b1Title, b1Acts);
    const attentionList = (this._aP = el(doc, 'div', 'fw-attention-list'));
    attentionList.setAttribute('role', 'list');
    const attentionMore = (this._bm = el(doc, 'button', 'fw-disclosure-btn fw-more-btn'));
    attentionMore.dataset['action'] = 'toggle-all-attention';
    attentionMore.hidden = true;
    attentionMore.addEventListener('click', () => {
      this._ao = !this._ao;
      this._f();
    });
    band1.append(b1Head, attentionList, attentionMore);

    // Band 2 — Compact `Sources & Executors` disclosure ([[stack]] layer provenance & filter)
    const sourcesCard = (this._dd = el(doc, 'section', 'fw-card fw-fold-card fw-sources-card'));
    sourcesCard.dataset['band'] = 'sources';
    sourcesCard.setAttribute('aria-label', 'Sources and Executors');
    const sourcesToggle = (this._bb = el(doc, 'button', 'fw-fold-toggle'));
    sourcesToggle.dataset['action'] = 'toggle-sources';
    sourcesToggle.setAttribute('aria-expanded', 'false');
    sourcesToggle.append(
      (this._cF = iconEl(doc, 'chevron-right')),
      el(doc, 'span', 'fw-fold-title', 'Sources & Executors'),
      (this._cg = el(doc, 'span', 'fw-fold-meta')),
    );
    sourcesToggle.addEventListener('click', () => {
      this._s = !this._s;
      this._bd = this._s ? 'sources' : '';
      this._a.onSectionChange?.(this._bd);
      this._f();
    });
    const sourcesBody = (this._cG = el(doc, 'div', 'fw-fold-body fw-sources-body'));
    sourcesBody.hidden = true;
    const sourcesFilterBar = (this._ac = el(doc, 'div', 'fw-sources-filter-bar'));
    sourcesFilterBar.hidden = true;
    this._bI = el(doc, 'span', 'fw-sources-filter-text');
    const sourcesGroup = (this._da = el(doc, 'div', 'fw-stack-group'));
    sourcesGroup.dataset['stackGroup'] = 'sources';
    sourcesGroup.append(el(doc, 'h3', 'fw-stack-heading', 'Sources'));
    const sourcesList = (this._ce = el(doc, 'div', 'fw-stack-list'));
    sourcesList.setAttribute('role', 'group');
    sourcesList.setAttribute('aria-label', 'Filter by intake source');
    sourcesGroup.append(sourcesList);
    const executorsGroup = (this._cW = el(doc, 'div', 'fw-stack-group'));
    executorsGroup.dataset['stackGroup'] = 'executors';
    executorsGroup.append(el(doc, 'h3', 'fw-stack-heading', 'Executors'));
    const executorsList = (this._bF = el(doc, 'div', 'fw-stack-list'));
    executorsList.setAttribute('role', 'group');
    executorsList.setAttribute('aria-label', 'Filter by executor');
    executorsGroup.append(executorsList);
    const sourcesEmpty = (this._ah = el(doc, 'div', 'fw-empty-slot'));
    sourcesEmpty.hidden = true;
    sourcesBody.append(sourcesFilterBar, sourcesGroup, executorsGroup, sourcesEmpty);
    sourcesCard.append(sourcesToggle, sourcesBody);

    // Band 3 — `Auto-Fixing` strip (disjoint from Triaging; hidden when 0)
    const autoFixCard = (this._aR = el(doc, 'section', 'fw-card fw-autofix-card'));
    autoFixCard.dataset['band'] = 'auto-fixing';
    autoFixCard.setAttribute('aria-label', 'Auto-Fixing');
    autoFixCard.hidden = true;
    const afToggle = (this._cl = el(doc, 'button', 'fw-disclosure-btn fw-autofix-head'));
    afToggle.dataset['action'] = 'toggle-autofix';
    afToggle.append(
      (this._cY = iconEl(doc, 'chevron-right')),
      (this._cV = el(doc, 'span', 'fw-disclosure-label', 'Auto-Fixing')),
    );
    afToggle.addEventListener('click', () => {
      const count = this._data?.auto_fixing?.length ?? 0;
      const cur = this._av ?? (!this._c && count <= 2);
      this._av = !cur;
      this._f();
    });
    autoFixCard.append(afToggle, (this._aJ = el(doc, 'div', 'fw-autofix-list')));

    // Band 4 — Compact 1-Row-Per-Suite `Project Health` Scorecard
    const healthCard = (this._at = el(doc, 'section', 'fw-card'));
    healthCard.setAttribute('aria-label', 'Project Health');
    healthCard.hidden = true;

    mainStack.append(calmCard, band1, sourcesCard, autoFixCard, healthCard);

    const pop = (this._l = doc.createElement('imp-popover') as ImpPopover);
    pop.id = `fw-pop-${++popUid}`;
    pop.className = 'fw-popover';
    pop.setAttribute('trigger', 'manual');
    pop.setAttribute('placement', 'bottom-end');
    pop.append((this._aH = el(doc, 'div', 'fw-popover-body')));
    pop.addEventListener('imp-close', () => this._aC(false));

    // Unified Right Detail Drawer (`specs/flywheel.md`: docked 420 px at >= 1200 px,
    // modal overlay at < 1200 px, single keyed surface switching in place across Flywheel focus kinds).
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.id = `fw-drawer-${popUid}`;
    drawer.className = 'fw-detail-drawer';
    drawer.side = 'end';
    drawer.width = '420';
    drawer.pin = this._C ? 'docked' : 'none';
    drawer.modal = !this._C;
    drawer.hidden = true;
    const drawerBody = el(doc, 'div', 'fw-drawer-body');
    drawer.append(drawerBody);
    const onDetailEsc = (ev: KeyboardEvent): void => {
      if (ev.key === 'Escape' && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey && this._p !== null) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        this.disarmPendingConfirm();
      }
    };
    const onDetailClose = (fromSheet: boolean): void => {
      if (
        this._bH ||
        (this._e === null && (!fromSheet || this._k === null))
      ) {
        return;
      }
      this._p = null;
      this._cQ(true, true, fromSheet);
    };
    drawer.addEventListener('keydown', onDetailEsc, { capture: true });
    drawer.addEventListener('imp-close', () => onDetailClose(false));

    // Unified Mobile Bottom Sheet (`specs/flywheel.md`: `< 768 px` replacement for
    // `<imp-drawer>` across Flywheel `focus=` targets + mobile Filters/Resolved).
    const sheet = doc.createElement('imp-sheet') as ImpSheet;
    sheet.id = `fw-sheet-${popUid}`;
    sheet.className = 'fw-detail-sheet';
    sheet.side = 'bottom';
    sheet.detents = FLYWHEEL_MOBILE_SHEET_DETENTS;
    sheet.modal = true;
    sheet.dismissible = true;
    sheet.hidden = true;
    sheet.addEventListener('keydown', onDetailEsc, { capture: true });
    sheet.addEventListener('imp-close', () => onDetailClose(true));

    const workspace = el(doc, 'div', 'fw-workspace');
    wrap.append(band0, outboxBanner, stateWrap, mainStack, pop);
    scroll.append(wrap);
    workspace.append(scroll, drawer);
    // Keep the fixed mobile sheet outside `.fw-scroll` so scrolled snapshot transforms never clip it.
    this.replaceChildren(workspace, statusStrip, noticeBar, sheet);

    this._bY = dot;
    this._aF = headline;
    this._ae = revBtn;
    this._Q = syncChip;
    this._R = filterBtn;
    this._ay = refreshBtn;
    this._v = statusStrip;
    this._al = statusStripText;
    this._ct = statusStripRetry;
    this._aE = searchClearChip;
    this._cq = workspace;
    this._q = drawer;
    this._d = sheet;
    this._F = drawerBody;
    this._V = createStableScrollBody({
      body: drawerBody,
      getScroller: () => (this._c ? this._F : this._q),
    });
  }

  private _ds(ev: MouseEvent): void {
    if (!ev.isTrusted) return;
    const parked = this._data?.lane_health?.circuit_breaker?.parked_items ?? [];
    const ids = parked.map((p) => p.task_id).filter(Boolean).slice(0, 100);
    if (ids.length === 0 || !this._a.onControl || this._b) return;
    // `specs/flywheel.md`: `2..=3` -> `inline_double_tap`; `> 3` -> modal `<imp-confirm-gate>`.
    if (ids.length >= 2 && ids.length <= FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD) {
      this._cv('unpark_all', ev, () => {
        this._a.onControl?.({ action: 'unpark_all', task_ids: ids, confirmed: true });
      });
      return;
    }
    this._p = null;
    this._a.onControl({ action: 'unpark_all', task_ids: ids, confirmed: true });
  }

  private _bW(
    kind: NonNullable<ImpFlywheelView['_J']>,
    anchor: HTMLElement,
  ): void {
    if (this._c) {
      if (kind.type === 'kpi') {
        const target: FlywheelDrawerTarget = { kind: 'kpi', id: kind.id };
        if (this.sheetOpen && sameFlywheelDrawerTarget(this._e, target)) {
          this.closeDrawer({ emit: true, restoreFocus: true });
        } else {
          this.openDrawer(target, anchor, { focusDrawer: true });
        }
        return;
      }
      this._ca(kind.type, anchor);
      return;
    }
    const cur = this._J;
    const same =
      Boolean(this._l?.open) &&
      cur !== null &&
      cur.type === kind.type &&
      (!('id' in kind) || ('id' in cur && cur.id === kind.id));
    if (same) {
      this._aC();
      return;
    }
    this._cd(kind, anchor);
  }

  private _aC(hide = true): void {
    this._J = null;
    if (hide && this._l?.open) this._l.hide();
    this._bj();
  }

  private _cd(
    kind: NonNullable<ImpFlywheelView['_J']>,
    anchor: HTMLElement,
  ): void {
    const pop = this._l;
    if (!pop) return;
    this._G.closePopovers();
    this._J = kind;
    this._cS();
    pop.anchor = anchor;
    pop.show();
    this._bj();
  }

  private _cZ(anchor: HTMLElement | null, toggle: boolean): void {
    if (this._S === null && this._a.onOpenResolvedTriage) {
      this._bq = true;
    }
    this._a.onOpenResolvedTriage?.();
    const target =
      (anchor && anchor.isConnected && !this._af(anchor) ? anchor : null) ??
      (this._B && !this._af(this._B) ? this._B : null) ??
      this._R!;
    if (toggle) {
      this._bW({ type: 'resolved' }, target);
      return;
    }
    if (this._c) {
      if (this._k === 'resolved' && this._d?.open) this._ch();
      else this._ca('resolved', target);
    } else {
      this._cd({ type: 'resolved' }, target);
    }
  }

  private _bj(): void {
    const popOpen = !this._c && Boolean(this._l?.open);
    const sheetOpen = this._c && Boolean(this._d?.open);
    const isAuxOpen = (kind: 'filters' | 'resolved'): boolean =>
      this._c ? sheetOpen && this._k === kind : popOpen && this._J?.type === kind;
    this._R?.setAttribute('aria-expanded', String(isAuxOpen('filters')));
    this._B?.setAttribute('aria-expanded', String(isAuxOpen('resolved')));
  }

  private _f(): void {
    const doc = this.ownerDocument;
    const d = this._data;
    const mobile = this._c;
    setData(this, 'mobile', mobile ? 'true' : null);

    const activeFilterCount = (this._i !== 'all' ? 1 : 0) + (this._h !== 'all' ? 1 : 0);
    const filterText = activeFilterCount > 0 ? `Filters (${activeFilterCount})` : 'Filters';
    if (this._bU) this._bU.hidden = !mobile;
    if (this._bc) {
      const shortText = mobile ? (activeFilterCount > 0 ? String(activeFilterCount) : '') : filterText;
      this._bc.hidden = shortText === '';
      setText(this._bc, shortText);
    }
    this._R!.setAttribute('aria-label', filterText);
    this._R!.title = filterText;
    setData(this._R!, 'active', activeFilterCount > 0 ? 'true' : null);
    this._bj();
    if (this._aE) {
      this._aE.hidden = !this._j;
      if (this._j) {
        const clearLabel = `Clear search "${this._j}"`;
        setText(this._cJ!, `"${this._j.slice(0, 24)}"`);
        this._aE.setAttribute('aria-label', clearLabel);
        this._aE.title = clearLabel;
      }
    }
    const refreshBusy = this._ad || (this._N && this._aN);
    this._ay!.disabled = this._ad || this._N;
    if (refreshBusy) this._ay!.setAttribute('aria-busy', 'true');
    else this._ay!.removeAttribute('aria-busy');

    const conn: FlywheelConnectionState =
      this._bo === 'reconnecting'
        ? 'reconnecting'
        : this._b
          ? 'offline'
          : this._bo;
    const isOffline = conn === 'offline';
    const isReconnecting = conn === 'reconnecting';
    setData(this, 'connection', conn);
    setData(this, 'fromCache', this._am ? 'true' : null);

    const notice = this._as ?? (d ? this._E : null);
    if (notice !== this._cm) {
      this._cm = notice;
      this._aA = null;
    }
    if (notice && notice !== this._aA) {
      this._aq!.hidden = false;
      this._aq!.dataset['tone'] = 'warn';
      setData(this._aq!, 'errorCode', this._as ? this._aT : null);
      setText(this._cj!, notice);
    } else {
      this._aq!.hidden = true;
      setData(this._aq!, 'errorCode', null);
      setText(this._cj!, '');
    }

    if (!d) {
      if (
        this._r.size > 0 ||
        this._ax.size > 0 ||
        this._az.size > 0 ||
        this._D.size > 0 ||
        !this._at!.hidden ||
        (this._y && !this._y.hidden) ||
        (this._B && !this._B.hidden) ||
        this._z !== ''
      ) {
        this._cu();
      }
      this._cc();
      if (this._c && this._k !== null) this._ch();
      const isFiltered = this._aO();
      const loadState = resolveFlywheelLoadState({
        hasData: false,
        loading: this._ad,
        loadingVisible: this._ck,
        hasError: Boolean(this._E),
        filtered: isFiltered,
      });
      setData(this, 'loadState', loadState);
      setData(this, 'verdict', null);
      this._H!.hidden = true;
      this._ae!.hidden = true;
      if (this._v) this._v.hidden = true;
      this._db(doc, null);
      this._bY!.dataset['tone'] = isOffline || isReconnecting || this._E ? 'warn' : 'neutral';
      setText(this._aF!, 'Flywheel');
      this._aF!.title = '';
      setText(
        this._Q!,
        isOffline
          ? 'Offline'
          : isReconnecting
            ? 'Reconnecting…'
            : this._E
              ? 'Error'
              : loadState === 'skeleton'
                ? 'Loading…'
                : '',
      );
      setData(this._ae!, 'live', null);
      setData(this._ae!, 'sizer', null);
      this._ae!.title = '';
      this._Q!.title = '';
      setData(this._Q!, 'tone', isOffline || isReconnecting || this._E ? 'warn' : 'neutral');
      setData(this._Q!, 'connection', conn);
      setData(this._Q!, 'live', 'false');
      setData(this._Q!, 'quiet', null);
      this._Q!.removeAttribute('aria-hidden');
      this._K!.hidden = false;
      setData(this._K!, 'state', loadState);
      if (loadState === 'quiet') {
        syncChildren(this._K!, []);
      } else if (loadState === 'skeleton') {
        syncChildren(this._K!, [this._dh(doc)]);
      } else {
        defineStateCard();
        const sc = this._dn(doc);
        const isOfflineEmpty = isOffline && !this._ad;
        let retryBtn = sc.querySelector<HTMLButtonElement>('button[data-action="state-retry"]');
        if (isOfflineEmpty || loadState === 'error') {
          sc.setAttribute('kind', isOfflineEmpty || this._b ? 'offline' : 'error');
          setData(sc, 'filtered', null);
          const cardTitle = isOfflineEmpty
            ? 'Offline — no cached snapshot'
            : this._b
              ? 'Flywheel offline'
              : 'Flywheel unavailable';
          const cardDesc = isOfflineEmpty
            ? (this._E ??
              'No Flywheel snapshot is cached yet. Reconnect and retry to load triage, sources, and health state.')
            : (this._E ?? 'Unable to read live Flywheel state.');
          sc.title = cardTitle;
          sc.setAttribute('title', cardTitle);
          sc.setAttribute('description', cardDesc);
          if (this._an?.parentElement === sc) this._an.remove();
          if (!retryBtn) {
            retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Retry');
            retryBtn.slot = 'actions';
            retryBtn.dataset['action'] = 'state-retry';
            retryBtn.addEventListener('click', () => this._a.onRefresh?.());
            sc.append(retryBtn);
          }
          retryBtn.hidden = false;
          retryBtn.disabled = this._ad || this._N;
        } else {
          if (retryBtn) retryBtn.remove();
          const filtered = loadState === 'empty_filtered';
          sc.setAttribute('kind', 'empty');
          setData(sc, 'filtered', filtered ? 'true' : 'false');
          sc.title = filtered ? 'No matching Flywheel data' : 'No Flywheel activity yet';
          sc.setAttribute(
            'description',
            filtered
              ? 'No Flywheel data matches the active filter.'
              : 'No triage, source, or health snapshots are recorded yet.',
          );
          if (filtered) {
            const acts = this._bR(doc, 'root');
            if (acts.parentElement !== sc) sc.append(acts);
          } else if (this._an?.parentElement === sc) {
            this._an.remove();
          }
        }
        syncChildren(this._K!, [sc]);
      }
      this._cO(null);
      this._bp();
      return;
    }

    setData(this, 'loadState', 'content');
    setData(this._K!, 'state', null);
    syncChildren(this._K!, []);
    this._K!.hidden = true;
    this._H!.hidden = false;

    const verdict = resolveFlywheelVerdict(d);
    const vTone =
      verdict.state === 'needs_you'
        ? (verdict.blocking_count > 0 || verdict.severity === 'blocking' ? 'danger' : 'warn')
        : verdict.state === 'swarm_working'
          ? 'accent'
          : 'ok';
    const notLive = isOffline || isReconnecting || this._am;
    this._bY!.dataset['tone'] = notLive && vTone === 'ok' ? 'neutral' : vTone;
    if (this._cp) this._cp.dataset['tone'] = notLive ? 'neutral' : 'ok';
    setData(this, 'verdict', verdict.state);
    setText(
      this._aF!,
      mobile ? formatMobileVerdictLabel(verdict) : verdict.headline,
    );
    this._aF!.title = verdict.headline;

    const liveRev = verdict.live_promoted_rev ?? null;
    const hasLiveRev = Boolean(liveRev && liveRev > 0);
    const revBtn = this._ae!;
    const syncChip = this._Q!;
    const revLabel = hasLiveRev ? `${isOffline ? 'Cached' : 'Live'} revision @${liveRev}` : '';
    revBtn.hidden = !hasLiveRev;
    if (hasLiveRev) {
      setText(revBtn, mobile ? `@${liveRev}` : `${isOffline ? 'Cached' : 'Live'} @${liveRev}`);
      setData(revBtn, 'sizer', mobile ? null : `Cached @${liveRev}`);
      revBtn.setAttribute('aria-label', revLabel);
    }

    const staleAfter = d.stale_after_ms ?? DEFAULT_STALE_AFTER_MS;
    const snapRefMs = this._cr ?? this._bJ;
    const snapAge = snapRefMs !== null ? Math.max(0, Date.now() - snapRefMs) : 0;
    const ageLabel = snapRefMs !== null ? formatCacheAge(snapAge) : null;
    const isStale = !isOffline && snapRefMs !== null && snapAge > staleAfter;
    const statusKind: 'offline' | 'reconnecting' | 'stale' | null = isOffline
      ? 'offline'
      : isReconnecting
        ? 'reconnecting'
        : isStale
          ? 'stale'
          : null;
    const cachedAge = ageLabel ? ` · cached ${ageLabel}` : '';
    const reconnLabel = ageLabel ? `Reconnecting${cachedAge}` : 'Reconnecting…';
    const staleLabel = `Stale${cachedAge}`;
    const showReval = this._N && this._aN;
    const syncText = isOffline
      ? `Offline${cachedAge}`
      : isReconnecting
        ? reconnLabel
        : d.warming
          ? 'Warming…'
          : showReval
            ? 'Syncing…'
            : isStale
              ? staleLabel
              : this._am
                ? (ageLabel ? `Cached · ${ageLabel}` : 'Cached')
                : 'Live';
    const isLiveChip = syncText === 'Live';
    setText(syncChip, syncText);
    setData(syncChip, 'tone', statusKind ? 'warn' : isLiveChip ? 'ok' : 'neutral');
    setData(syncChip, 'connection', conn);
    setData(syncChip, 'live', isLiveChip ? 'true' : 'false');
    const quietSync = isLiveChip && hasLiveRev;
    const syncTip = this._N && isLiveChip ? 'Syncing…' : syncText;
    setData(syncChip, 'quiet', quietSync ? 'true' : null);
    syncChip.title = quietSync ? '' : syncTip;
    if (quietSync) syncChip.setAttribute('aria-hidden', 'true');
    else syncChip.removeAttribute('aria-hidden');
    setData(
      revBtn,
      'live',
      !hasLiveRev
        ? null
        : statusKind
          ? 'warn'
          : this._am
            ? 'cached'
            : isLiveChip && !this._N
              ? 'ok'
              : 'syncing',
    );
    revBtn.title = hasLiveRev ? `${revLabel} · ${syncTip}` : '';

    if (statusKind !== this._aK) {
      this._aK = statusKind;
      this._aV = null;
    }
    if (this._v && this._al && this._ct) {
      if (statusKind !== null && statusKind !== this._aV) {
        this._v.hidden = false;
        this._v.dataset['tone'] = 'warn';
        this._v.dataset['state'] = statusKind;
        this._v.dataset['stale'] = isStale ? 'true' : 'false';
        const stripLabel = isOffline
          ? (ageLabel ? `Offline${cachedAge}` : 'Offline · live actions need connection')
          : isReconnecting
            ? reconnLabel
            : staleLabel;
        setText(this._al, stripLabel);
        this._al.title = stripLabel;
        this._ct.disabled = this._ad || this._N;
      } else {
        this._v.hidden = true;
        setData(this._v, 'state', null);
        setData(this._v, 'stale', null);
      }
    }

    const stack = projectFlywheelStackModel(d);
    this._db(doc, d);
    this._dq(doc, d, verdict, stack);
    this._dl(doc, stack);
    this._du(doc, d, stack);
    this._G.render({
      card: this._at!,
      doc,
      nowMs: this._t?.now_ms ?? d.now_ms,
      data: this._t,
      dashboardHealthTriage: d.health_triage_counts
        ? normalizeTriageCounts(d.health_triage_counts)
        : null,
      unavailable: this._bA,
      error: this._bn,
      offline: this._b,
      runningSuite: this._Y,
      busyKey: this._o,
      detailLoading: this._bw,
      loadingVisible: this._cn,
      expectedSuiteCount: verdict.active_suites_count ?? null,
      fallbackPromotedRev: liveRev,
      activeSuiteId: this._e?.kind === 'suite' ? this._e.id : null,
      mobileLayout: mobile,
      onRunHealth: this._a.onRunHealth ?? null,
      onLoadFullHealth: this._a.onLoadFullHealth ?? null,
      onTriageFinding: this._a.onTriageFinding ?? null,
      onArchiveSuite: this._a.onControl
        ? (suiteId) => this._a.onControl?.({ action: 'archive_retired_suite', suite_id: suiteId })
        : null,
      onSyncDag: this._a.onPreviewDagSync ?? null,
      onSelectSuite: (suiteId, opener) => {
        const target: FlywheelDrawerTarget = { kind: 'suite', id: suiteId };
        if (this.drawerOpen && sameFlywheelDrawerTarget(this._e, target)) {
          this.closeDrawer({ emit: true, restoreFocus: true });
        } else {
          this.openDrawer(target, opener ?? null, { focusDrawer: true });
        }
      },
      onSelectTriage: (bindingId, opener) =>
        this.openDrawer({ kind: 'triage', id: bindingId }, opener ?? null, { focusDrawer: true }),
      onSelectTask: (taskId, opener) =>
        this.openDrawer({ kind: 'task', id: taskId }, opener ?? null, { focusDrawer: true }),
      onNavigate: this._a.onNavigate ?? null,
    });
    this._aG(doc, d);
    this._bB();

    if (this._l?.open && this._J) this._cS();
    this._cO(d);
    this._bp();
  }

  private _cO(d: FlywheelDashboardData | null): void {
    const target = d ? this._e : null;
    const sec = d ? this._bd : '';
    let keys: string[] = [];
    let segments: Array<{ readonly label: string; readonly title?: string; readonly patch?: Record<string, string> }> = [];
    if (target) {
      const focusKey = serializeFlywheelDrawerTarget(target);
      keys = [focusKey];
      let label = target.id;
      let title: string | undefined;
      if (target.kind === 'suite') {
        const suite = this._t?.suites.find((s) => s.suite_id === target.id);
        label = suite ? describeHealthSuite(suite).title : target.id;
      } else if (target.kind === 'task') {
        label = formatCompactTaskId(target.id);
        if (label !== target.id) title = target.id;
      } else if (target.kind === 'triage') {
        const att = (d?.attention_items ?? []).find((a) => a.binding_id === target.id);
        const td = this._A?.bindingId === target.id ? this._A : null;
        label = td?.title || att?.title || 'Triage Finding';
      } else if (target.kind === 'kpi') {
        label = KPI_CRUMB_LABELS[target.id];
      }
      const tail = title ? { label, title } : { label };
      segments = [tail];
    } else if (sec) {
      keys = [sec];
      segments = [{ label: SECTION_CRUMB_LABELS[sec] }];
    }
    const model = !target && sec ? '' : undefined;
    const sig = `${keys.join('\0')}\x01${model ?? '*'}\x01${segments.map((s) => `${s.label}\x02${s.title ?? ''}`).join('\0')}`;
    if (sig === this._bQ) return;
    this._bQ = sig;
    this.dispatchEvent(
      new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: keys.length > 0
          ? { view: 'flywheel', keys, ...(model !== undefined ? { model } : {}), segments }
          : { view: 'flywheel', segments: [] },
      }),
    );
  }

  private _dn(doc: Document): HTMLElement {
    if (!this._bP) this._bP = doc.createElement('imp-state-card');
    return this._bP;
  }

  private _bR(doc: Document, slot: 'root' | 'sources'): HTMLElement {
    const existing = slot === 'root' ? this._an : this._bv;
    if (existing) return existing;
    const acts = el(doc, 'div');
    acts.dataset['slot'] = 'actions';
    const btn = el(doc, 'button', 'fw-btn', 'Clear filter');
    btn.dataset['action'] = 'clear-filter';
    btn.addEventListener('click', () => this._dj());
    acts.append(btn);
    if (slot === 'root') this._an = acts;
    else this._bv = acts;
    return acts;
  }

  private _dh(doc: Document): HTMLElement {
    if (this._bZ) return this._bZ;
    const mkSkel = (cls: string): HTMLElement => {
      const sk = doc.createElement('imp-skeleton');
      sk.className = `fw-skel ${cls}`;
      sk.setAttribute('variant', 'rect');
      sk.setAttribute('delay', '0');
      return sk;
    };
    const stack = el(doc, 'div', 'fw-skel-stack');
    stack.dataset['part'] = 'loading';
    stack.setAttribute('aria-hidden', 'true');

    const sf = el(doc, 'div', 'fw-card fw-skel-fold');
    sf.append(mkSkel('fw-skel-fill'));

    const hc = el(doc, 'div', 'fw-card fw-skel-health');
    const hh = el(doc, 'div', 'fw-skel-head');
    hh.append(mkSkel('fw-skel-bar'));
    const hb = el(doc, 'div', 'fw-health-slot fw-skel-wrap');
    for (let i = 0; i < 5; i++) {
      const r = el(doc, 'div', 'fw-health-skel-row');
      r.append(mkSkel('fw-skel-fill'));
      hb.append(r);
    }
    hc.append(hh, hb);

    stack.append(sf, hc);
    this._bZ = stack;
    return stack;
  }

  private _dq(
    doc: Document,
    d: FlywheelDashboardData,
    verdict: FlywheelVerdict,
    stack: FlywheelStackModel,
  ): void {
    const allItems = d.attention_items ?? [];
    const needle = this._j.toLowerCase();
    const items = needle
      ? allItems.filter((it) =>
          `${it.subject} ${it.title} ${it.detail} ${it.kind} ${it.source_id ?? ''} ${it.executor_id ?? ''}`
            .toLowerCase()
            .includes(needle),
        )
      : allItems;
    const triage = normalizeTriageCounts(
      d.triage_counts ?? d.summary.triage_counts,
      d.summary.pending_triage_count,
    );
    const resolvedLabel = this._a.onOpenResolvedTriage ? formatResolvedTriageLabel(triage) : '';
    const resolvedBtn = this._B!;
    resolvedBtn.hidden = resolvedLabel === '';
    setText(resolvedBtn, resolvedLabel);
    const total = Math.max(allItems.length, intCount(d.attention_items_total));

    const mobile = this._c;
    if (allItems.length === 0 && verdict.needs_you_count === 0) {
      this._aj!.hidden = true;
      syncChildren(this._aP!, []);
      this._r.clear();
      if (this._y && this._aL) {
        this._y.hidden = !mobile;
        if (mobile) setText(this._aL, formatMobileCalmSummary(d));
      }
      if (mobile && this._y) {
        if (resolvedBtn.parentElement !== this._y) this._y.append(resolvedBtn);
      } else if (resolvedBtn.parentElement !== this._H) {
        this._H!.insertBefore(resolvedBtn, this._aj!);
      }
      return;
    }

    if (this._y) this._y.hidden = true;
    this._aj!.hidden = false;
    const headlineTotal = Math.max(verdict.needs_you_count, total);
    setText(
      this._cy!,
      needle ? `Triaging (${items.length} of ${headlineTotal})` : `Triaging (${headlineTotal})`,
    );
    const b1Acts = this._L!.parentElement!;
    if (resolvedBtn.parentElement !== b1Acts) b1Acts.insertBefore(resolvedBtn, this._L!);

    const parked = d.lane_health?.circuit_breaker?.parked_items ?? [];
    const batchCount = Math.min(parked.length, 100);
    if (batchCount >= 2 && this._a.onControl) {
      const busy = this._o === 'control:unpark_all';
      this._L!.hidden = false;
      this._L!.disabled = this._b || busy;
      setOfflineHint(this._L!, this._b, false, '');
      const armed = this._p === 'unpark_all';
      setData(this._L!, 'armed', armed ? 'true' : null);
      setText(
        this._L!,
        busy
          ? 'Unparking…'
          : armed
            ? `Confirm Unpark All (${batchCount})`
            : `Unpark All (${batchCount})`,
      );
    } else {
      this._L!.hidden = true;
    }

    const cap = mobile ? FLYWHEEL_MOBILE_NEEDS_YOU_CAP : FLYWHEEL_NEEDS_YOU_CAP;
    const shown = this._ao ? items : items.slice(0, cap);
    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const it of shown) {
      seen.add(it.subject);
      let ref = this._r.get(it.subject);
      if (!ref) {
        const row = el(doc, 'div', 'fw-attention-row');
        row.setAttribute('role', 'listitem');
        row.dataset['subject'] = it.subject;
        const reveal = el(doc, 'div', 'fw-swipe-reveal');
        reveal.setAttribute('aria-hidden', 'true');
        const revealLabel = el(doc, 'span', 'fw-swipe-reveal-label', 'Snooze 24h');
        reveal.append(revealLabel);
        const surface = el(doc, 'div', 'fw-attention-surface');
        const main = el(doc, 'div', 'fw-attention-main');
        const kindChip = el(doc, 'span', 'fw-chip');
        const textWrap = el(doc, 'div', 'fw-attention-copy');
        const title = el(doc, 'span', 'fw-attention-title');
        const detail = el(doc, 'span', 'fw-attention-detail');
        textWrap.append(title, detail);
        main.append(kindChip, textWrap);
        const meta = el(doc, 'span', 'fw-attention-meta');
        const actions = el(doc, 'div', 'fw-row-actions');
        const conflictBar = el(doc, 'div', 'fw-conflict-bar');
        conflictBar.hidden = true;
        surface.append(main, meta, actions, conflictBar);
        row.append(reveal, surface);
        row.addEventListener('pointerdown', () => {
          this._br = 0;
        });
        row.addEventListener('click', (ev) => {
          if (Date.now() < this._br) {
            this._br = 0;
            return;
          }
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a, input, select')) return;
          const pipeFocus = row.dataset['fwPipeline'];
          if (pipeFocus) {
            this._aw(pipeFocus);
            return;
          }
          const nav = parseFlywheelDrawerTarget(row.dataset['fwNav']);
          if (nav) this.openDrawer(nav, row, { focusDrawer: true });
        });
        ref = {
          row,
          reveal,
          revealLabel,
          surface,
          kindChip,
          title,
          detail,
          meta,
          actions,
          conflictBar,
          actionSig: '',
        };
        this._r.set(it.subject, ref);
      }
      const attTarget = attentionDrawerTarget(it);
      const attPipe = attTarget ? null : attentionPipelineFocus(it);
      const attKey = serializeFlywheelDrawerTarget(attTarget) || (attPipe ?? '');
      const queuedForRow = it.binding_id ? this._bs(it.binding_id) : null;
      const rowPending =
        queuedForRow !== null &&
        (queuedForRow.status === 'queued' || queuedForRow.status === 'inflight');
      const swipeBindingId =
        mobile &&
        it.primary_action === 'accept_triage' &&
        Boolean(it.binding_id) &&
        !rowPending &&
        (!this._b || this._I) &&
        Boolean(this._a.onTriage) &&
        this._o !== `triage:${it.binding_id}`
          ? it.binding_id!
          : null;
      setData(ref.row, 'fwNav', attKey || null);
      setData(ref.row, 'fwPipeline', attPipe);
      setData(ref.row, 'swipeSnooze', swipeBindingId);
      const rowBadge = queuedForRow
        ? resolveCommitBadge(queuedForRow.status, {
            offline: this._b,
            attempts: queuedForRow.attempts,
            needsProbe: queuedForRow.needsProbe,
          })
        : null;
      setData(ref.row, 'queuedOffline', rowPending ? 'true' : null);
      setData(ref.row, 'commitState', rowBadge?.state ?? null);
      setData(
        ref.row,
        'drawerOpen',
        attTarget && sameFlywheelDrawerTarget(this._e, attTarget) ? 'true' : null,
      );
      ref.row.dataset['severity'] = it.severity;
      ref.row.dataset['kind'] = it.kind;
      ref.kindChip.dataset['tone'] = it.severity === 'blocking' ? 'danger' : 'warn';
      const baseKind = ATTENTION_KIND_LABELS[it.kind] ?? it.kind;
      const hasPrio = it.priority >= 0 && it.priority <= 4;
      setText(ref.kindChip, mobile && hasPrio ? `${baseKind} · P${it.priority}` : baseKind);
      setInlineCodeText(doc, ref.title, it.title);
      ref.title.title = it.title;
      const tid = (it.task_id ?? '').trim();
      const showTid =
        tid.length > 0 &&
        !it.detail.toLowerCase().includes(tid.toLowerCase()) &&
        !it.title.toLowerCase().includes(tid.toLowerCase());
      let rawDetail = it.detail;
      if (it.kind === 'triage' || it.binding_id) {
        const srcRow = findStackSource(stack, it.source_id, Boolean(it.suite_id));
        const srcLabel = srcRow?.label || (it.source_id ? formatFlywheelSourceLabel(it.source_id) : '');
        const execId = (it.executor_id ?? srcRow?.executor ?? '').trim();
        const execLabel = execId
          ? (stack.executors.find((e) => e.id.toLowerCase() === execId.toLowerCase())?.label ?? execId)
          : '';
        const route = srcLabel && execLabel ? `${srcLabel} → ${execLabel}` : srcLabel || execLabel;
        if (route) {
          rawDetail = /^awaiting triage from\b/i.test(rawDetail.trim()) || !rawDetail.trim()
            ? route
            : `${route} · ${rawDetail}`;
        }
      }
      const baseDetail = showTid
        ? (rawDetail ? `${formatCompactTaskId(tid)} · ${rawDetail}` : formatCompactTaskId(tid))
        : rawDetail;
      const fullDetail = showTid ? (rawDetail ? `${tid} · ${rawDetail}` : tid) : rawDetail;
      const blocksLabel =
        it.blocks_count > 0 ? `blocks ${it.blocks_count} ${it.blocks_count === 1 ? 'task' : 'tasks'}` : '';
      if (mobile) {
        const detailText =
          blocksLabel && !baseDetail.toLowerCase().includes('blocks ')
            ? (baseDetail ? `${baseDetail} · ${blocksLabel}` : blocksLabel)
            : baseDetail;
        setText(ref.detail, detailText);
        ref.detail.title = fullDetail;
        setText(ref.meta, it.age_ms > 0 ? formatDur(it.age_ms) : '');
      } else {
        setText(ref.detail, baseDetail);
        ref.detail.title = fullDetail;
        const metaParts: string[] = [];
        if (hasPrio) metaParts.push(`P${it.priority}`);
        if (blocksLabel) metaParts.push(blocksLabel);
        if (it.age_ms > 0) metaParts.push(formatDur(it.age_ms));
        setText(ref.meta, metaParts.join(' · '));
      }

      this._dw(doc, d, ref, it);
      this._di(doc, ref, it);
      nodes.push(ref.row);
    }
    for (const k of [...this._r.keys()]) {
      if (!seen.has(k)) this._r.delete(k);
    }
    if (nodes.length === 0 && needle) {
      nodes.push(el(doc, 'div', 'fw-empty-line', `No triage items match "${this._j}".`));
    }
    syncChildren(this._aP!, nodes);

    if (items.length > cap) {
      this._bm!.hidden = false;
      const allCount = d.attention_items_truncated ? total : items.length;
      setText(
        this._bm!,
        this._ao
          ? `Show top ${cap}`
          : mobile
            ? `Show all ${allCount} items`
            : `Show all ${allCount}`,
      );
    } else {
      this._bm!.hidden = true;
    }
  }

  private _dw(
    doc: Document,
    d: FlywheelDashboardData,
    ref: AttentionRowRefs,
    it: FlywheelAttentionItem,
  ): void {
    const pl = d.lane_health?.promote_lane;
    const sl = d.lane_health?.submit_lane;
    const isPromote = it.subject === 'lane:promote';
    const lanePaused = isPromote ? pl?.paused === true : sl?.paused === true;
    const culprit = isPromote ? (pl?.blocked_culprit_rev ?? null) : null;
    const queued = it.binding_id ? this._bs(it.binding_id) : null;
    const queuedSig =
      queued && (queued.status === 'queued' || queued.status === 'inflight')
        ? `${queued.clientOpId}:${queued.action}:${queued.status}:${queued.attempts ?? 0}:${queued.needsProbe ? 1 : 0}`
        : '';
    const isExternalBinding =
      isFlywheelExternalExecutorInData(it.executor_id, d) ||
      Boolean(
        it.binding_id &&
          this._A?.bindingId === it.binding_id &&
          (this._A.externalExecutor ||
            isFlywheelExternalExecutorInData(this._A.executorName, d)),
      );
    const tasksAvail = isTasksViewAvailable(doc);
    const sig = [
      it.primary_action,
      it.task_id ?? '',
      it.binding_id ?? '',
      it.suite_id ?? '',
      it.executor_id ?? '',
      it.expected_revision ?? '',
      String(isExternalBinding),
      String(lanePaused),
      String(culprit ?? ''),
      String(this._b),
      String(this._I),
      queuedSig,
      this._o ?? '',
      this._Y ?? '',
      this._p ?? '',
      String(this._c),
      String(tasksAvail),
      String(this._aY),
    ].join('|');
    if (ref.actionSig === sig) return;
    ref.actionSig = sig;

    const btns: HTMLElement[] = [];
    const mkBtn = (
      label: string,
      actionTag: string,
      onClick: (ev: MouseEvent) => void,
      opts?: {
        primary?: boolean;
        disabled?: boolean;
        armed?: boolean;
        offlineQueueable?: boolean;
        navOnly?: boolean;
      },
    ): HTMLButtonElement => {
      const b = el(doc, 'button', opts?.primary ? 'fw-btn fw-btn-primary' : 'fw-btn', label);
      b.dataset['attentionAction'] = actionTag;
      b.disabled = Boolean(opts?.disabled);
      if (opts?.armed) b.dataset['armed'] = 'true';
      if (this._b && !opts?.navOnly) {
        setOfflineHint(b, true, opts?.offlineQueueable === true);
      }
      b.addEventListener('click', onClick);
      return b;
    };

    if (it.primary_action === 'unpark_task' && it.task_id) {
      const tid = it.task_id;
      const busy = this._o === `control:unpark_task:${tid}`;
      btns.push(
        mkBtn(
          busy ? 'Unparking…' : 'Unpark & Retry',
          'unpark_task',
          () => this._a.onControl?.({ action: 'unpark_task', task_id: tid }),
          { primary: true, disabled: !this._a.onControl || this._b || busy },
        ),
        mkBtn('Open', 'open_task', () => {
          this._ap(tid, ref.row);
        }, { navOnly: true }),
      );
    } else if (it.primary_action === 'reset_breaker') {
      const busy = this._o === 'control:reset_breaker';
      btns.push(
        mkBtn(
          busy ? 'Resetting…' : 'Reset Breaker',
          'reset_breaker',
          (ev) => {
            if (!ev.isTrusted) return;
            this._a.onControl?.({ action: 'reset_breaker', confirmed: true });
          },
          { primary: true, disabled: !this._a.onControl || this._b || busy },
        ),
      );
    } else if (it.primary_action === 'resume_dispatch') {
      const busy = this._o === 'control:resume_dispatch';
      btns.push(
        mkBtn(
          busy ? 'Resuming…' : 'Resume',
          'resume_dispatch',
          () => this._a.onControl?.({ action: 'resume_dispatch' }),
          { primary: true, disabled: !this._a.onControl || this._b || busy },
        ),
      );
    } else if (it.primary_action === 'kick_train') {
      const lane: FlywheelTrainLane = isPromote ? 'promote' : 'submit';
      const act = lanePaused ? 'resume_train' : 'kick_train';
      const busy = this._o === `control:${act}:${lane}`;
      btns.push(
        mkBtn(
          busy ? 'Working…' : lanePaused ? 'Resume' : 'Kick Lane',
          act,
          () => this._a.onControl?.({ action: act, lane }),
          { primary: true, disabled: !this._a.onControl || this._b || busy },
        ),
      );
      if (culprit && !lanePaused) {
        const ovBtn = mkBtn(
          `Override @${culprit}`,
          'override_culprit',
          () => this._aw('lane:promote'),
          { disabled: !tasksAvail || !this._a.onNavigate, navOnly: true },
        );
        ovBtn.title = tasksAvail
          ? `Open Promote lane in Tasks Pipeline to override @${culprit}`
          : FLYWHEEL_PIPELINE_MOVED_MSG;
        btns.push(ovBtn);
      }
    } else if (it.primary_action === 'accept_triage' && it.binding_id) {
      const bid = it.binding_id;
      const fallbackRev = it.expected_revision;
      const prio = it.priority;
      if (queued && (queued.status === 'queued' || queued.status === 'inflight')) {
        btns.push(this._bl(doc, queued));
      } else {
        const busy = this._o === `triage:${bid}`;
        const acceptDisabled = !this._a.onTriage || this._b || busy;
        const canQueue = this._b && this._I;
        const twoWayDisabled = !this._a.onTriage || (this._b && !canQueue) || busy;
        const snoozeMs = this._c ? FLYWHEEL_MOBILE_SNOOZE_MS : 7 * DAY_MS;
        const snoozeBtn = mkBtn(
          this._c ? 'Snooze 24h' : 'Snooze',
          'defer',
          () =>
            this._a.onTriage?.({
              bindingId: bid,
              action: 'defer',
              expectedRevision: this._aS(bid, fallbackRev),
              untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs,
            }),
          { disabled: twoWayDisabled, offlineQueueable: canQueue },
        );
        if (this._c) {
          snoozeBtn.setAttribute('aria-label', `Snooze ${it.title} for 24 hours`);
        }
        btns.push(
          mkBtn(
            busy ? 'Saving…' : 'Accept',
            'accept',
            () =>
              this._a.onTriage?.({
                bindingId: bid,
                action: 'accept',
                expectedRevision: this._aS(bid, fallbackRev),
                priority: prio,
              }),
            { primary: true, disabled: acceptDisabled },
          ),
          snoozeBtn,
        );
        if (!this._c) {
          const canQueueReject = canQueue && !isExternalBinding;
          const rejectDisabled = !this._a.onTriage || (this._b && !canQueueReject) || busy;
          btns.push(
            mkBtn(
              'Dismiss',
              'reject',
              () =>
                this._a.onTriage?.({
                  bindingId: bid,
                  action: 'reject',
                  expectedRevision: this._aS(bid, fallbackRev),
                  reason: 'wont_fix',
                }),
              { disabled: rejectDisabled, offlineQueueable: canQueueReject },
            ),
          );
        }
      }
    } else if (it.primary_action === 'run_health_suite' && it.suite_id) {
      const sid = it.suite_id;
      const running = this._Y !== null;
      btns.push(
        mkBtn(
          this._Y === sid ? 'Running…' : 'Re-run',
          'run_health_suite',
          () => this._a.onRunHealth?.({ suiteId: sid }),
          { primary: true, disabled: !this._a.onRunHealth || this._b || running },
        ),
      );
    } else if (it.task_id) {
      const tid = it.task_id;
      const proseDeps = extractTaskRefs(it.detail).filter((r) => r !== tid.toLowerCase());
      if (proseDeps.length > 0 && this._a.onPreviewDagSync) {
        const dagBtn = mkBtn(
          'Sync DAG',
          'sync_dag_edges',
          () => {
            this.openDrawer({ kind: 'task', id: tid }, dagBtn, { focusDrawer: true });
            this._a.onPreviewDagSync?.([tid]);
          },
          { primary: true, disabled: this._b || this._o === 'control:sync_dag_edges' },
        );
        btns.push(dagBtn);
      }
      btns.push(
        mkBtn(
          it.kind === 'gate' ? 'Decide' : 'Open Task',
          'open_task',
          () => this._ap(tid, ref.row),
          { primary: proseDeps.length === 0, navOnly: true },
        ),
      );
    }

    ref.actions.replaceChildren(...btns);
  }

  private _aS(bindingId: string, direct?: string | null): string | null {
    if (direct) return direct;
    if (!this._t) return null;
    for (const s of this._t.suites) {
      if (s.ratchet_resolution?.binding_id === bindingId) {
        return s.ratchet_resolution.expected_revision ?? null;
      }
      for (const v of s.open_violations) {
        if (v.resolution?.binding_id === bindingId) {
          return v.resolution.expected_revision ?? null;
        }
      }
    }
    return null;
  }

  private _bs(bindingId: string): FlywheelQueuedTriageEntry | null {
    for (let i = this._M.length - 1; i >= 0; i -= 1) {
      const entry = this._M[i]!;
      if (entry.bindingId === bindingId) return entry;
    }
    return null;
  }

  private _bl(
    doc: Document,
    entry: FlywheelQueuedTriageEntry,
    includeBinding = false,
  ): HTMLElement {
    const chip = el(doc, 'span', 'fw-queued-chip');
    chip.dataset['queuedTriage'] = entry.action;
    chip.dataset['bindingId'] = entry.bindingId;
    chip.dataset['clientOpId'] = entry.clientOpId;
    chip.dataset['status'] = entry.status;
    const bi = resolveCommitBadge(entry.status, {
      offline: this._b,
      attempts: entry.attempts,
      needsProbe: entry.needsProbe,
    }) ?? { state: 'pending' as const, label: 'Pending' as const, tone: 'neutral' as const };
    chip.dataset['commitState'] = bi.state;
    const prefix = includeBinding ? `${queuedActionLabel(entry.action)} ${entry.bindingId} · ` : '';
    const queuedText = `${prefix}Queued offline ·`;
    const stateText = bi.state === 'queued' && this._b ? 'Queued offline' : bi.label;
    const inflight = entry.status === 'inflight';
    const label = el(doc, 'span', 'fw-queued-chip-label', inflight ? `${prefix}${stateText}` : `${prefix}${stateText} ·`);
    label.dataset['sizer'] = queuedText;
    chip.append(label);
    if ((entry.status === 'queued' || inflight) && this._a.onUndoQueuedTriage) {
      const undoBtn = el(doc, 'button', 'fw-btn fw-queued-undo', 'Undo');
      undoBtn.dataset['attentionAction'] = 'undo-queued';
      undoBtn.dataset['clientOpId'] = entry.clientOpId;
      undoBtn.disabled = inflight;
      if (inflight) undoBtn.setAttribute('aria-hidden', 'true');
      undoBtn.setAttribute(
        'aria-label',
        `Undo queued ${queuedActionLabel(entry.action).toLowerCase()} for ${entry.bindingId}`,
      );
      undoBtn.addEventListener('click', () => {
        this._a.onUndoQueuedTriage?.(entry.clientOpId);
      });
      chip.append(undoBtn);
    }
    return chip;
  }

  private _db(doc: Document, d: FlywheelDashboardData | null): void {
    const host = this._aQ;
    if (!host) return;
    const inlineBindings = new Set<string>();
    if (d?.attention_items) {
      for (const it of d.attention_items) {
        if (it.primary_action === 'accept_triage' && it.binding_id) {
          inlineBindings.add(it.binding_id);
        }
      }
    }
    const conflicts = this._M.filter((e) => e.status === 'conflict');
    const unresolved = this._M.filter(
      (e) => e.status === 'failed' || e.status === 'unknown',
    );
    const detachedQueued = this._M.filter(
      (e) => (e.status === 'queued' || e.status === 'inflight') && !inlineBindings.has(e.bindingId),
    );
    const sig = [
      String(this._b),
      ...conflicts.map(
        (e) => `c:${e.clientOpId}:${e.bindingId}:${e.action}:${e.currentRevision ?? ''}:${e.conflictReason ?? ''}`,
      ),
      ...unresolved.map(
        (e) => `u:${e.clientOpId}:${e.bindingId}:${e.action}:${e.status}:${e.errorMessage ?? ''}`,
      ),
      ...detachedQueued.map((e) => `q:${e.clientOpId}:${e.bindingId}:${e.action}:${e.status}:${e.attempts ?? 0}:${e.needsProbe ? 1 : 0}`),
    ].join('|');
    if (conflicts.length === 0 && unresolved.length === 0 && detachedQueued.length === 0) {
      host.hidden = true;
      if (this._aB !== '') {
        this._aB = '';
        host.replaceChildren();
      }
      return;
    }
    host.hidden = false;
    if (this._aB === sig) return;
    this._aB = sig;

    const nodes: HTMLElement[] = [];
    const mkCard = (key: string, val: string, opId: string, text: string): HTMLElement => {
      const card = el(doc, 'div', 'fw-conflict-card');
      card.dataset[key] = val;
      card.dataset['clientOpId'] = opId;
      card.dataset['tone'] = 'warn';
      card.setAttribute('role', 'alert');
      const acts = el(doc, 'div', 'fw-row-actions');
      card.append(el(doc, 'span', 'fw-conflict-msg', text), acts);
      nodes.push(card);
      return acts;
    };
    const mkAct = (cls: string, label: string, key: string, val: string, opId: string, fn: () => void): HTMLButtonElement => {
      const b = el(doc, 'button', cls, label);
      b.dataset[key] = val;
      b.dataset['clientOpId'] = opId;
      b.addEventListener('click', fn);
      return b;
    };
    for (const c of conflicts) {
      const revHint = c.currentRevision ? ` (latest ${c.currentRevision.slice(0, 12)})` : '';
      const acts = mkCard(
        'outboxConflict', c.bindingId, c.clientOpId,
        `Needs review · ${queuedActionLabel(c.action)} ${c.bindingId} conflicted (409)${revHint}. Server state was kept.`,
      );
      if (this._a.onResolveTriageConflict) {
        if (c.currentRevision) {
          acts.append(mkAct('fw-btn fw-btn-primary', 'Confirm latest', 'conflictAction', 'apply-latest', c.clientOpId, () => this._a.onResolveTriageConflict?.(c, 'apply-latest')));
        }
        acts.append(mkAct('fw-btn', 'Keep server', 'conflictAction', 'take-server', c.clientOpId, () => this._a.onResolveTriageConflict?.(c, 'take-server')));
      }
    }
    for (const u of unresolved) {
      const acts = mkCard(
        'outboxStatus', u.status, u.clientOpId,
        u.status === 'unknown'
          ? `Needs review · ${queuedActionLabel(u.action)} ${u.bindingId} outcome unknown — inspect state before retrying.`
          : `Needs review · ${queuedActionLabel(u.action)} ${u.bindingId} failed${u.errorMessage ? `: ${u.errorMessage}` : ''}.`,
      );
      if (this._a.onDismissQueuedTriage) {
        acts.append(mkAct('fw-btn', 'Dismiss', 'outboxAction', 'dismiss', u.clientOpId, () => this._a.onDismissQueuedTriage?.(u.clientOpId)));
      }
    }
    if (detachedQueued.length > 0) {
      const row = el(doc, 'div', 'fw-outbox-queued-row');
      for (const q of detachedQueued) {
        row.append(this._bl(doc, q, true));
      }
      nodes.push(row);
    }
    host.replaceChildren(...nodes);
  }

  private _dv(retry: FlywheelTriageMutation, externalBinding: boolean): boolean {
    if (!this._b || !this._I) return false;
    if (retry.action === 'accept') return false;
    if (
      retry.action === 'reject' &&
      (externalBinding || isFlywheelExternalExecutorInData(retry.executor, this._data))
    ) {
      return false;
    }
    return true;
  }

  private _cI(
    doc: Document,
    attr: 'attentionAction' | 'triageAction',
    oc: FlywheelQueuedTriageEntry | null,
    direct: NonNullable<FlywheelViewStatePatch['triageConflict']> | null,
    isExt: boolean,
    prefix = '',
  ): HTMLElement[] {
    if (oc) {
      const revText = oc.currentRevision ? ` (${oc.currentRevision.slice(0, 12)})` : '';
      const out: HTMLElement[] = [
        el(doc, 'span', 'fw-conflict-msg', `Needs review · Source updated${revText} — server state kept.`),
      ];
      const add = (cls: string, label: string, act: string, res: 'apply-latest' | 'take-server'): void => {
        const b = el(doc, 'button', cls, label);
        b.dataset[attr] = act;
        b.addEventListener('click', () => this._a.onResolveTriageConflict?.(oc, res));
        out.push(b);
      };
      if (this._a.onResolveTriageConflict) {
        if (oc.currentRevision) add('fw-btn fw-btn-primary', 'Confirm latest', 'confirm-conflict', 'apply-latest');
        add('fw-btn', 'Keep server', 'dismiss-conflict', 'take-server');
      }
      return out;
    }
    const c = direct!;
    const msg = el(
      doc,
      'span',
      'fw-conflict-msg',
      `${prefix}Source updated (${c.currentRevision.slice(0, 12)}) — confirm on latest revision?`,
    );
    const canQueueRetry = this._dv(c.retry, isExt);
    const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
    retryBtn.dataset[attr] = 'confirm-conflict';
    retryBtn.disabled = !this._a.onTriage || (this._b && !canQueueRetry);
    setOfflineHint(retryBtn, this._b, canQueueRetry);
    retryBtn.addEventListener('click', () => {
      this._a.onTriage?.({ ...c.retry, expectedRevision: c.currentRevision });
    });
    return [msg, retryBtn];
  }

  private _di(
    doc: Document,
    ref: AttentionRowRefs,
    it: FlywheelAttentionItem,
  ): void {
    const outboxC = it.binding_id
      ? (this._M.find(
          (e) => e.bindingId === it.binding_id && e.status === 'conflict',
        ) ?? null)
      : null;
    const c = this._aI;
    const direct = !outboxC && c && it.binding_id && c.bindingId === it.binding_id ? c : null;
    if (!direct && !outboxC) {
      ref.conflictBar.hidden = true;
      return;
    }
    ref.conflictBar.hidden = false;
    const isExt = Boolean(
      direct &&
        (isFlywheelExternalExecutorInData(it.executor_id, this._data) ||
          (this._A?.bindingId === direct.bindingId &&
            (this._A.externalExecutor ||
              isFlywheelExternalExecutorInData(this._A.executorName, this._data)))),
    );
    ref.conflictBar.replaceChildren(
      ...this._cI(doc, 'attentionAction', outboxC, direct, isExt, 'Needs review · '),
    );
  }

  private _dl(doc: Document, stack: FlywheelStackModel): void {
    const summaryParts = [
      plural(stack.enabledSourceCount, 'source'),
      plural(stack.enabledExecutorCount, 'executor'),
    ];
    if (stack.disabledCount > 0) summaryParts.push(`${stack.disabledCount} disabled`);
    if (this._h !== 'all' || this._i !== 'all') summaryParts.push('filtered');
    setText(this._cg!, summaryParts.join(' · '));
    this._bb!.setAttribute('aria-expanded', this._s ? 'true' : 'false');
    this._cF!.setAttribute('name', this._s ? 'chevron-down' : 'chevron-right');
    this._cG!.hidden = !this._s;
    if (!this._s) {
      if (!this._aO()) {
        this._ac!.hidden = true;
        syncChildren(this._ac!, []);
      }
      return;
    }

    const needle = this._j.toLowerCase();
    const matchText = (hay: string): boolean => !needle || hay.toLowerCase().includes(needle);
    const visSources = stack.sources.filter((s) =>
      matchText(`${s.id} ${s.label} ${s.kind} ${s.triage} ${s.executor} ${s.executorLabel} ${s.stackLayer ?? ''} ${s.shadowedLayers.join(' ')}`),
    );
    const visExecs = stack.executors.filter((e) =>
      matchText(`${e.id} ${e.label} ${e.kind} ${e.stackLayer ?? ''} ${e.shadowedLayers.join(' ')}`),
    );

    const activeParts: string[] = [];
    if (this._h !== 'all') {
      const s = stack.sources.find((r) => r.filterId === this._h || r.id.toLowerCase() === this._h);
      activeParts.push(`Source: ${s?.label ?? this._h}`);
    }
    if (this._i !== 'all') {
      const e = stack.executors.find((r) => r.id.toLowerCase() === this._i);
      activeParts.push(`Executor: ${e?.label ?? this._i}`);
    }
    if (this._j) activeParts.push(`Search: "${this._j}"`);
    const hasFilter = activeParts.length > 0;
    const isEmpty = visSources.length === 0 && visExecs.length === 0;
    const showFilterBar = hasFilter && !isEmpty;
    this._ac!.hidden = !showFilterBar;
    if (showFilterBar) {
      setText(this._bI!, activeParts.join(' · '));
      syncChildren(this._ac!, [
        this._bI!,
        this._bR(doc, 'sources'),
      ]);
    } else {
      syncChildren(this._ac!, []);
    }

    const ensureRow = (
      map: Map<string, StackRowRefs>,
      key: string,
      onPick: (filterId: string) => void,
    ): StackRowRefs => {
      const existing = map.get(key);
      if (existing) return existing;
      const btn = el(doc, 'button', 'fw-stack-row');
      const name = el(doc, 'span', 'fw-stack-name');
      const badges = el(doc, 'span', 'fw-stack-badges');
      const statusBadge = doc.createElement('imp-badge') as ImpBadge;
      statusBadge.size = 'sm';
      const layerBadge = doc.createElement('imp-badge') as ImpBadge;
      layerBadge.size = 'sm';
      layerBadge.dataset['part'] = 'provenance';
      badges.append(statusBadge, layerBadge);
      const meta = el(doc, 'span', 'fw-stack-meta');
      const counts = el(doc, 'span', 'fw-stack-counts');
      btn.append(name, meta, badges, counts);
      const created: StackRowRefs = { btn, name, statusBadge, layerBadge, meta, counts, filterId: key };
      btn.addEventListener('click', () => onPick(created.filterId));
      map.set(key, created);
      return created;
    };

    const fmtCounts = (pending: number | null, active: number): string =>
      `${pending === null ? '—' : formatNumber(pending)} pending · ${formatNumber(active)} active`;

    const srcNodes: HTMLElement[] = [];
    const seenSrc = new Set<string>();
    for (const s of visSources) {
      const key = s.id.toLowerCase();
      seenSrc.add(key);
      const ref = ensureRow(this._ax, key, (fid) =>
        this._a.onSelectSource?.(toggleFlywheelFacet(this._h, fid)),
      );
      ref.filterId = s.filterId;
      const active = this._h !== 'all' && (this._h === s.filterId || this._h === key);
      ref.btn.dataset['sourceId'] = s.id;
      setData(ref.btn, 'sourceKind', s.kind || null);
      setData(ref.btn, 'triagePolicy', s.triage || null);
      ref.btn.dataset['enabled'] = s.enabled ? 'true' : 'false';
      ref.btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(ref.btn, 'active', active ? 'true' : null);
      setText(ref.name, s.label);
      ref.name.title = s.label;

      const policy = formatTriagePolicy(s.triage);
      if (!s.enabled) {
        ref.statusBadge.hidden = false;
        ref.statusBadge.tone = 'neutral';
        ref.statusBadge.dataset['part'] = 'status';
        setText(ref.statusBadge, 'disabled');
      } else if (policy) {
        ref.statusBadge.hidden = false;
        ref.statusBadge.tone = policy.tone;
        ref.statusBadge.dataset['part'] = 'policy';
        setText(ref.statusBadge, policy.label);
      } else {
        ref.statusBadge.hidden = true;
        setText(ref.statusBadge, '');
      }
      syncProvenanceBadge(ref.layerBadge, s.stackLayer, s.shadowedLayers);

      const kindLabel = formatSourceKindLabel(s.kind);
      const metaText = !s.enabled && policy
        ? `${kindLabel} · ${policy.label} → ${s.executorLabel}`
        : `${kindLabel} → ${s.executorLabel}`;
      setText(ref.meta, metaText);
      ref.meta.title = `${s.id} (${s.kind || 'source'}${s.triage ? `, ${s.triage}` : ''}) → ${s.executorLabel}`;
      setText(ref.counts, fmtCounts(s.pendingCount, s.activeCount));
      srcNodes.push(ref.btn);
    }
    for (const k of [...this._ax.keys()]) {
      if (!seenSrc.has(k)) this._ax.delete(k);
    }
    syncChildren(this._ce!, srcNodes);
    this._da!.hidden = srcNodes.length === 0;

    const execNodes: HTMLElement[] = [];
    const seenExec = new Set<string>();
    for (const ex of visExecs) {
      const key = ex.id.toLowerCase();
      seenExec.add(key);
      const ref = ensureRow(this._az, key, (fid) =>
        this._a.onSelectExecutor?.(toggleFlywheelFacet(this._i, fid)),
      );
      ref.filterId = key;
      const active = this._i !== 'all' && this._i === key;
      ref.btn.dataset['executorId'] = ex.id;
      setData(ref.btn, 'executorKind', ex.kind || null);
      ref.btn.dataset['enabled'] = ex.enabled ? 'true' : 'false';
      ref.btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(ref.btn, 'active', active ? 'true' : null);
      setText(ref.name, ex.label);
      ref.name.title = ex.label;

      const stateLabel = !ex.enabled
        ? 'disabled'
        : !ex.available
          ? 'unavailable'
          : ex.stale
            ? 'stale'
            : 'ready';
      ref.statusBadge.hidden = false;
      ref.statusBadge.dataset['part'] = 'status';
      ref.statusBadge.tone = !ex.enabled ? 'neutral' : !ex.available || ex.stale ? 'warn' : 'ok';
      setText(ref.statusBadge, stateLabel);
      syncProvenanceBadge(ref.layerBadge, ex.stackLayer, ex.shadowedLayers);

      const metaText = ex.kind.replace(/_/g, ' ');
      setText(ref.meta, metaText);
      ref.meta.title = `${ex.id} (${ex.kind})`;
      setText(ref.counts, fmtCounts(ex.pendingCount, ex.activeCount));
      execNodes.push(ref.btn);
    }
    for (const k of [...this._az.keys()]) {
      if (!seenExec.has(k)) this._az.delete(k);
    }
    syncChildren(this._bF!, execNodes);
    this._cW!.hidden = execNodes.length === 0;

    if (isEmpty) {
      defineStateCard();
      const sc = this._cx ?? (this._cx = doc.createElement('imp-state-card'));
      const filtered = this._aO();
      sc.setAttribute('kind', 'empty');
      setData(sc, 'filtered', filtered ? 'true' : 'false');
      sc.title = filtered ? 'No matching sources or executors' : 'No sources or executors configured';
      sc.setAttribute(
        'description',
        filtered
          ? 'No configured source or executor matches the active filter.'
          : 'Configure [[plugins.flywheel.sources]] and [[plugins.flywheel.executors]] to enable intake.',
      );
      if (filtered) {
        const acts = this._bR(doc, 'sources');
        if (acts.parentElement !== sc) sc.append(acts);
      } else if (this._bv?.parentElement === sc) {
        this._bv.remove();
      }
      this._ah!.hidden = false;
      syncChildren(this._ah!, [sc]);
    } else {
      this._ah!.hidden = true;
      syncChildren(this._ah!, []);
    }
  }

  private _du(doc: Document, d: FlywheelDashboardData, stack: FlywheelStackModel): void {
    const allItems = d.auto_fixing ?? [];
    const total = Math.max(allItems.length, intCount(d.auto_fixing_total));
    if (allItems.length === 0) {
      this._aR!.hidden = true;
      syncChildren(this._aJ!, []);
      this._D.clear();
      return;
    }
    const needle = this._j.toLowerCase();
    const items = needle
      ? allItems.filter((af) =>
          `${af.subject} ${af.title} ${af.task_id ?? ''} ${af.source_id ?? ''} ${af.change_ref ?? ''}`
            .toLowerCase()
            .includes(needle),
        )
      : allItems;
    this._aR!.hidden = false;
    const expanded = this._av ?? (!this._c && allItems.length <= 2);
    setText(
      this._cV!,
      this._c
        ? `Auto-fixing ${plural(total, 'item')}`
        : needle
          ? `Auto-Fixing (${items.length} of ${total})`
          : `Auto-Fixing (${total})`,
    );
    this._cl!.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    this._cY!.setAttribute('name', expanded ? 'chevron-down' : 'chevron-right');
    this._aJ!.hidden = !expanded;
    if (!expanded) return;

    const diffAvail = isDiffViewAvailable(doc) && Boolean(this._a.onNavigate);
    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const af of items) {
      seen.add(af.subject);
      let ref = this._D.get(af.subject);
      if (!ref) {
        const row = el(doc, 'div', 'fw-autofix-row');
        row.dataset['autofixSubject'] = af.subject;
        const title = el(doc, 'span', 'fw-autofix-title');
        const meta = el(doc, 'span', 'fw-autofix-meta');
        const actions = el(doc, 'div', 'fw-row-actions');
        const changeBtn = el(doc, 'button', 'fw-btn');
        changeBtn.dataset['autofixAction'] = 'open-diff';
        changeBtn.hidden = true;
        const taskBtn = el(doc, 'button', 'fw-btn', 'View Task');
        taskBtn.dataset['autofixAction'] = 'open-task';
        const created: AutoFixRowRefs = { row, title, meta, actions, changeBtn, taskBtn, taskId: '', changeRef: '' };
        changeBtn.addEventListener('click', () => {
          if (!created.changeRef) return;
          const qs = new URLSearchParams({ view: 'diff', change: created.changeRef });
          if (created.taskId) qs.set('task', created.taskId);
          this._a.onNavigate?.(`/?${qs.toString()}`);
        });
        taskBtn.addEventListener('click', () => {
          if (created.taskId) this._ap(created.taskId, taskBtn);
        });
        actions.append(changeBtn, taskBtn);
        row.append(title, meta, actions);
        row.addEventListener('click', (ev) => {
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a')) return;
          if (created.taskId) this._ap(created.taskId, row);
        });
        this._D.set(af.subject, created);
        ref = created;
      }
      setInlineCodeText(doc, ref.title, af.title);
      ref.title.title = af.title;
      const mp: string[] = [];
      const mpFull: string[] = [];
      const srcRow = findStackSource(stack, af.source_id, Boolean(af.suite_id));
      const srcLabel = srcRow?.label || (af.source_id ? formatFlywheelSourceLabel(af.source_id) : '');
      if (srcLabel) {
        mp.push(srcLabel);
        mpFull.push(srcLabel);
      }
      if (af.task_id) {
        mp.push(formatCompactTaskId(af.task_id));
        mpFull.push(af.task_id);
      }
      const afStage = af.task_stage
        ? formatFlywheelStageLabel(af.task_stage).toLowerCase()
        : af.task_status
          ? af.task_status.replace(/_/g, ' ')
          : '';
      if (afStage) {
        mp.push(afStage);
        mpFull.push(afStage);
      }
      const changeRef = (af.change_ref ?? '').trim();
      const showChangeBtn = Boolean(changeRef && diffAvail);
      if (changeRef && !showChangeBtn) {
        mp.push(changeRef);
        mpFull.push(changeRef);
      }
      if (af.age_ms > 0) {
        const age = formatDur(af.age_ms);
        mp.push(age);
        mpFull.push(age);
      }
      setText(ref.meta, mp.join(' · '));
      ref.meta.title = mpFull.join(' · ');
      ref.taskId = af.task_id ?? '';
      ref.changeRef = changeRef;
      ref.changeBtn.hidden = !showChangeBtn;
      if (showChangeBtn) {
        setText(ref.changeBtn, changeRef);
        ref.changeBtn.setAttribute('aria-label', `Open diff ${changeRef}`);
      }
      setData(ref.row, 'fwNav', ref.taskId ? `task:${ref.taskId}` : null);
      setData(
        ref.row,
        'drawerOpen',
        ref.taskId && this._e?.kind === 'task' && this._e.id === ref.taskId
          ? 'true'
          : null,
      );
      ref.taskBtn.hidden = !ref.taskId;
      ref.actions.hidden = !ref.taskId && !showChangeBtn;
      nodes.push(ref.row);
    }
    for (const k of [...this._D.keys()]) {
      if (!seen.has(k)) this._D.delete(k);
    }
    if (nodes.length === 0 && needle) {
      nodes.push(el(doc, 'div', 'fw-empty-line', `No auto-fixing items match "${this._j}".`));
    }
    syncChildren(this._aJ!, nodes);
  }

  private _cS(): void {
    const kind = this._J;
    const body = this._aH;
    if (!kind || !body) return;
    const doc = this.ownerDocument;
    const d = this._data;
    if (this._l) setData(this._l, 'popKind', kind.type);

    const mkHead = (title: string): HTMLElement => {
      this._l?.setAttribute('aria-label', title);
      const h = el(doc, 'div', 'fw-pop-head');
      h.append(el(doc, 'span', 'fw-pop-title', title));
      const close = el(doc, 'button', 'fw-icon-btn');
      close.setAttribute('aria-label', 'Close popover');
      close.append(iconEl(doc, 'x'));
      close.addEventListener('click', () => this._aC());
      h.append(close);
      return h;
    };

    if (kind.type === 'kpi' && d) {
      const info = buildKpiExplainContent(d, kind.id);
      const list = this._bz(doc, info.rows.map((r) => [r.label, r.value]));
      const foot = el(doc, 'div', 'fw-pop-foot');
      foot.append(el(doc, 'span', 'fw-pop-scope', info.scope));
      const pinBtn = el(doc, 'button', 'fw-btn', 'Open in drawer');
      pinBtn.dataset['kpiAction'] = 'open-drawer';
      pinBtn.addEventListener('click', () => {
        const anchor = this._l?.anchor instanceof HTMLElement ? this._l.anchor : null;
        this.openDrawer({ kind: 'kpi', id: kind.id }, anchor, { focusDrawer: true });
      });
      foot.append(pinBtn);
      body.replaceChildren(
        mkHead(info.title),
        el(doc, 'div', 'fw-pop-headline', info.headline),
        el(doc, 'p', 'fw-pop-def', info.definition),
        list,
        foot,
      );
      return;
    }

    if (kind.type === 'filters') {
      const active = doc.activeElement;
      if (active instanceof HTMLInputElement && body.contains(active) && active.dataset['fwSearch'] === 'true') {
        return;
      }
      this._cH(doc, body, () =>
        body.replaceChildren(mkHead('Filters'), ...this._cw(doc, d)),
      );
      return;
    }

    if (kind.type === 'resolved') {
      body.replaceChildren(mkHead('Snoozed & Dismissed Triage'), ...this._cz(doc));
    }
  }

  private _cw(doc: Document, d: FlywheelDashboardData | null): HTMLElement[] {
    const parts: HTMLElement[] = [];
    const inp = el(doc, 'input', 'fw-search');
    inp.type = 'search';
    inp.dataset['fwSearch'] = 'true';
    inp.placeholder = 'Filter triage, sources, fixes…';
    inp.maxLength = 160;
    inp.value = this._j;
    inp.setAttribute('aria-label', 'Filter Flywheel');
    inp.addEventListener('input', () => {
      this._j = inp.value.trim();
      this._f();
    });
    let composing = false;
    inp.addEventListener('compositionstart', () => { composing = true; });
    inp.addEventListener('compositionend', () => { composing = false; });
    inp.addEventListener('keydown', (ev) => {
      if (isPlainEscape(ev, composing) && (inp.value.length > 0 || this._aO())) {
        ev.preventDefault();
        ev.stopPropagation();
        inp.value = '';
        this._bh('');
      }
    });
    parts.push(inp);
    const mkFacetGroup = (
      key: string,
      label: string,
      items: readonly { readonly id: string; readonly label: string }[],
      current: string,
      onPick: (id: string) => void,
    ): HTMLElement => {
      const g = el(doc, 'div', 'fw-facet-group');
      g.append(el(doc, 'span', 'fw-facet-label', label));
      const chips = el(doc, 'div', 'fw-facet-chips');
      for (const it of [{ id: 'all', label: 'All' }, ...items]) {
        const b = el(doc, 'button', 'fw-btn', it.label);
        b.dataset['facetSlot'] = `facet:${key}:${it.id}`;
        const act = normalizeFlywheelFacet(it.id) === current;
        b.setAttribute('aria-pressed', String(act));
        setData(b, 'active', act ? 'true' : null);
        b.addEventListener('click', () => onPick(toggleFlywheelFacet(current, it.id)));
        chips.append(b);
      }
      g.append(chips);
      return g;
    };
    const stack = d ? projectFlywheelStackModel(d) : null;
    parts.push(
      mkFacetGroup('executor', 'Executor', stack?.executors ?? [], this._i, (id) => this._a.onSelectExecutor?.(id)),
      mkFacetGroup(
        'source',
        'Source',
        (stack?.sources ?? []).map((s) => ({ id: s.filterId, label: s.label })),
        this._h,
        (id) => this._a.onSelectSource?.(id),
      ),
    );
    if (this._i !== 'all' || this._h !== 'all') {
      const foot = el(doc, 'div', 'fw-pop-foot');
      const reset = el(doc, 'button', 'fw-btn', 'Reset filters');
      reset.dataset['action'] = 'reset-filters';
      reset.dataset['facetSlot'] = 'facet:reset';
      reset.addEventListener('click', () => this._a.onResetFilters?.());
      foot.append(reset);
      parts.push(foot);
    }
    return parts;
  }

  private _cH(doc: Document, body: HTMLElement, update: () => void): void {
    const active = doc.activeElement;
    const slot =
      active instanceof HTMLElement && body.contains(active) ? (active.dataset['facetSlot'] ?? null) : null;
    update();
    if (!slot || (doc.activeElement === active && active?.isConnected)) return;
    const btns = [...body.querySelectorAll<HTMLButtonElement>('button[data-facet-slot]')];
    const next = btns.find((b) => b.dataset['facetSlot'] === slot) ?? btns[0];
    next?.focus({ preventScroll: true });
  }

  private _cz(doc: Document): HTMLElement[] {
    if (this._bq && !this._S) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('lines', '2');
      sk.setAttribute('delay', '120');
      return [sk];
    }
    if (!this._S) {
      return [el(doc, 'div', 'fw-empty-line', 'Unable to load resolved triage.')];
    }
    if (this._S.length === 0) {
      return [el(doc, 'div', 'fw-empty-line', 'No snoozed or dismissed items.')];
    }
    const list = el(doc, 'div', 'fw-finding-list');
    for (const it of this._S) {
      const r = el(doc, 'div', 'fw-finding-row');
      const m = el(doc, 'div', 'fw-finding-main');
      const st = el(doc, 'span', 'fw-chip', it.triage_status === 'deferred' ? 'Snoozed' : 'Dismissed');
      const titleBtn = el(doc, 'button', 'fw-suite-title', it.title);
      titleBtn.addEventListener('click', () => {
        const anchor = this._c
          ? this._U
          : this._l?.anchor instanceof HTMLElement
            ? this._l.anchor
            : null;
        this.openDrawer({ kind: 'triage', id: it.binding_id }, anchor, { focusDrawer: true });
      });
      m.append(st, titleBtn);
      const queued = this._bs(it.binding_id);
      if (queued && (queued.status === 'queued' || queued.status === 'inflight')) {
        r.append(m, this._bl(doc, queued));
      } else {
        const busy = this._o === `triage:${it.binding_id}`;
        const canQueue = this._b && this._I;
        const btn = el(
          doc,
          'button',
          'fw-btn',
          busy ? 'Reopening…' : it.triage_status === 'deferred' ? 'Unsnooze' : 'Reopen',
        );
        btn.dataset['triageAction'] = 'reopen';
        btn.disabled = !this._a.onTriage || (this._b && !canQueue) || busy;
        setOfflineHint(btn, this._b, canQueue);
        btn.addEventListener('click', () => {
          this._a.onTriage?.({
            bindingId: it.binding_id,
            action: 'reopen',
            expectedRevision: it.revision_fingerprint ?? null,
          });
        });
        r.append(m, btn);
      }
      list.append(r);
    }
    return [list];
  }

  private _ch(): void {
    const aux = this._k;
    const body = this._F;
    if (!aux || !body) return;
    const doc = this.ownerDocument;
    const d = this._data;
    const prevKey = this._z;
    const auxKey = `aux:${aux}`;
    this._z = auxKey;
    if (aux === 'filters' && prevKey === auxKey) {
      const active = doc.activeElement;
      if (active instanceof HTMLInputElement && body.contains(active) && active.dataset['fwSearch'] === 'true') {
        return;
      }
    }
    if (prevKey === '') this._V?.reset();
    this._cH(doc, body, () => {
      this._V?.commit({ key: auxKey, token: String(this._aY) }, (t) => {
        if (aux === 'filters') {
          this._W('Filters');
          t.replaceChildren(...this._cw(doc, d));
          return;
        }
        this._W('Snoozed & Dismissed');
        t.replaceChildren(...this._cz(doc));
        return (this._S ?? []).map((r) => `${r.binding_id}:${r.revision_fingerprint ?? ''}`).join('|');
      });
    });
  }

  private _bz(
    doc: Document,
    rows: ReadonlyArray<readonly [string, string] | null | false | undefined>,
  ): HTMLElement {
    const kv = el(doc, 'div', 'fw-kv-list');
    for (const r of rows) {
      if (!r) continue;
      const row = el(doc, 'div', 'fw-kv-row');
      row.append(el(doc, 'span', 'fw-kv-key', r[0]), el(doc, 'span', 'fw-kv-val', r[1]));
      kv.append(row);
    }
    return kv;
  }

  private _cR(host: HTMLElement): void {
    if (this._F && this._F.parentElement !== host) {
      host.append(this._F);
    }
  }

  private _cc(): void {
    const drawer = this._q;
    const sheet = this._d;
    if (!drawer) return;

    if (this._c) {
      setData(this._cq!, 'drawerOpen', null);
      delete drawer.dataset['drawerKind'];
      delete drawer.dataset['drawerFocus'];
      if (drawer.open) this._O(() => drawer.close('programmatic', undefined, { restoreFocus: false }));
      if (!sheet) return;
      this._cR(sheet);
      const hasAux = this._k !== null;
      const hasDetail = !hasAux && this._e !== null && this._data !== null;
      if (hasAux || hasDetail) {
        setData(sheet, 'drawerKind', hasDetail ? this._e!.kind : null);
        setData(sheet, 'drawerFocus', hasDetail ? serializeFlywheelDrawerTarget(this._e) : null);
        setData(sheet, 'sheetAux', hasAux ? this._k : null);
        if (!sheet.open) {
          this._O(() => {
            sheet.snapTo(FLYWHEEL_MOBILE_SHEET_DETENTS[0]!);
            sheet.show();
          });
        }
      } else {
        delete sheet.dataset['drawerKind'];
        delete sheet.dataset['drawerFocus'];
        delete sheet.dataset['sheetAux'];
        this._V?.reset();
        if (sheet.open) this._O(() => sheet.close('programmatic'));
      }
      this._bj();
      return;
    }

    if (sheet) {
      delete sheet.dataset['drawerKind'];
      delete sheet.dataset['drawerFocus'];
      delete sheet.dataset['sheetAux'];
      if (sheet.open) this._O(() => sheet.close('programmatic'));
    }
    this._k = null;
    this._U = null;
    this._cR(drawer);

    const wantPin = this._C ? 'docked' : 'none';
    if (drawer.pin !== wantPin) drawer.pin = wantPin;
    const wantModal = !this._C;
    if (drawer.modal !== wantModal) drawer.modal = wantModal;
    const open = this._e !== null && this._data !== null;
    setData(this._cq!, 'drawerOpen', open && this._C ? 'true' : null);
    setData(drawer, 'drawerKind', open ? this._e!.kind : null);
    setData(drawer, 'drawerFocus', open ? serializeFlywheelDrawerTarget(this._e) : null);
    if (open) {
      if (!drawer.open) this._O(() => drawer.show());
    } else {
      this._V?.reset();
      if (drawer.open) this._O(() => drawer.close('programmatic', undefined, { restoreFocus: false }));
    }
  }

  private _W(title: string): void {
    const host = this._c ? this._d : this._q;
    if (host && host.title !== title) host.title = title;
  }

  private _aG(doc: Document, d: FlywheelDashboardData, immediate = false): void {
    this._cc();
    if (this._c && this._k !== null) {
      this._ch();
      return;
    }
    const target = this._e;
    const body = this._F;
    if (!target || !body) return;

    // Preserve active typing or open select inside a drawer/sheet across background SSE refreshes.
    const ser = serializeFlywheelDrawerTarget(target);
    const mode = this._c ? 'm' : 'd';
    const focusKey = `${mode}:${this._b ? 'off' : 'on'}:${ser}`;
    const activeEl = doc.activeElement;
    if (
      this._z === focusKey &&
      ((activeEl instanceof HTMLElement &&
        body.contains(activeEl) &&
        (activeEl.tagName === 'INPUT' || activeEl.tagName === 'TEXTAREA' || activeEl.tagName === 'SELECT')) ||
        body.querySelector('imp-select[open]') !== null)
    ) {
      return;
    }
    if (this._z === '') this._V?.reset();
    this._z = focusKey;

    if (target.kind === 'suite' && this._Z === null) {
      const suite = this._t?.suites.find((s) => s.suite_id === target.id);
      if (suite) this._Z = defaultSuiteDrawerTab(suite);
    }
    const key = `${mode}:${ser}${target.kind === 'suite' ? `:${this._Z}` : ''}`;
    this._V?.commit(
      { key, token: String(this._aY), immediate },
      (t) => {
        switch (target.kind) {
          case 'suite':
            return this._dr(doc, d, target.id, t);
          case 'task':
            return this._dp(doc, d, target.id, t);
          case 'triage':
            return this._dy(doc, d, target.id, t);
          case 'kpi':
            return this._dg(doc, d, target.id, t);
        }
      },
    );
  }

  private _dr(
    doc: Document,
    d: FlywheelDashboardData,
    suiteId: string,
    body: HTMLElement,
  ): string | void {
    const h = this._t;
    if (!h) {
      this._W(suiteId);
      body.replaceChildren(
        el(
          doc,
          'div',
          'fw-empty-line',
          this._bA
            ? 'Project Health is not configured.'
            : this._bn ?? 'Loading suite details…',
        ),
      );
      return;
    }
    const suite = h.suites.find((s) => s.suite_id === suiteId);
    if (!suite) {
      this._W(suiteId);
      body.replaceChildren(el(doc, 'div', 'fw-empty-line', `Suite "${suiteId}" was not found.`));
      return;
    }
    const desc = describeHealthSuite(suite);
    this._W(desc.title);
    const promotedRev =
      h.live_promoted_rev ??
      h.current_promoted_rev ??
      d.summary.live_promoted_rev ??
      d.lane_health?.promote_lane?.live_promoted_rev ??
      null;
    const archiveKey = `drawer_archive:${suite.suite_id}`;
    const tab = (this._Z ??= defaultSuiteDrawerTab(suite));
    renderSuiteDrawerContent({
      doc,
      body,
      suite,
      tab,
      baselineOpen: this._bk,
      findingsPage: this._bV,
      expandedRunTs: this._ba,
      detailFull: h.detail_full === true,
      detailLoading: this._bw,
      nowMs: h.now_ms ?? d.now_ms,
      promotedRev,
      offline: this._b,
      canQueueOfflineTriage: this._I,
      runningSuite: this._Y,
      busyKey: this._o,
      armedArchive: this._p === archiveKey,
      dagPreview: this._X,
      diffEnabled: isDiffViewAvailable(doc),
      mobileLayout: this._c,
      onSelectTab: (tab) => {
        if (this._Z === tab) return;
        this._Z = tab;
        this._aG(doc, this._data ?? d, true);
      },
      onToggleBaseline: () => {
        this._bk = !this._bk;
        this._aG(doc, this._data ?? d, true);
      },
      onShowMoreFindings: () => {
        this._bV += 1;
        this._aG(doc, this._data ?? d, true);
      },
      onToggleRunError: (tsMs) => {
        this._ba = this._ba === tsMs ? null : tsMs;
        this._aG(doc, this._data ?? d, true);
      },
      onRunHealth: this._a.onRunHealth ?? null,
      onLoadFullHealth: this._a.onLoadFullHealth ?? null,
      onTriageFinding: this._a.onTriageFinding
        ? (req) =>
            this._a.onTriageFinding?.(
              req.action === 'defer'
                ? { ...req, untilMs: (this._t?.now_ms ?? this._data?.now_ms ?? d.now_ms) + 7 * DAY_MS }
                : req,
            )
        : null,
      onArchiveSuite: this._a.onControl
        ? (sid, ev) =>
            this._cv(archiveKey, ev, () => {
              this._a.onControl?.({ action: 'archive_retired_suite', suite_id: sid });
            })
        : null,
      onPreviewDag: this._a.onPreviewDagSync ?? null,
      onApplyDag: this._a.onControl
        ? (taskIds, ev) => {
            if (!ev.isTrusted || taskIds.length === 0) return;
            this._a.onControl?.({
              action: 'sync_dag_edges',
              task_ids: [taskIds[0]!],
              dry_run: false,
            });
          }
        : null,
      onSelectTask: (tid, opener) => this.openDrawer({ kind: 'task', id: tid }, opener),
      onSelectTriage: (bid, opener) => this.openDrawer({ kind: 'triage', id: bid }, opener),
      onNavigate: this._a.onNavigate ?? null,
    });
    const rr = suite.ratchet_resolution;
    return [
      suite.snapshot_version ?? '',
      h.detail_full ? 1 : 0,
      rr?.binding_id ?? '',
      rr?.expected_revision ?? '',
      this._X?.taskIds.join(',') ?? '',
      this._Z === 'runs' ? suite.history.map((r) => r.ts_ms).join(',') : '',
      ...suite.open_violations.map(
        (v) => `${v.fingerprint}:${v.resolution?.binding_id ?? ''}:${v.resolution?.expected_revision ?? ''}`,
      ),
    ].join('|');
  }

  private _dp(
    doc: Document,
    d: FlywheelDashboardData,
    taskId: string,
    body: HTMLElement,
  ): void {
    const qItem = d.items.find((i) => i.id === taskId) ?? null;
    const att = (d.attention_items ?? []).find((a) => a.task_id === taskId) ?? null;
    const parked =
      (d.lane_health?.circuit_breaker?.parked_items ?? []).find((p) => p.task_id === taskId) ?? null;
    const td = this._bt?.taskId === taskId ? this._bt : null;

    const title = td?.title ?? qItem?.title ?? parked?.title ?? att?.title ?? taskId;
    this._W(title);

    const strip = el(doc, 'div', 'fw-drawer-strip');
    const stageLabel =
      qItem?.queued_bucket === 'dag_waiting'
        ? 'On deps'
        : qItem
          ? formatFlywheelStageLabel(qItem.stage, qItem.stage_label)
          : td?.status
            ? formatFlywheelStageLabel(td.status)
            : (parked ? 'Parked' : 'Task');
    const stChip = el(doc, 'span', 'fw-chip', stageLabel);
    stChip.dataset['tone'] =
      parked || qItem?.queued_bucket === 'attention_blocked'
        ? 'warn'
        : qItem?.stage === 'landed' || td?.status === 'done'
          ? 'ok'
          : 'info';
    strip.append(el(doc, 'code', 'fw-code-ref', taskId), stChip);
    const prio = td?.priority ?? qItem?.priority ?? parked?.priority ?? att?.priority ?? null;
    if (prio !== null && prio >= 0 && prio <= 4) {
      strip.append(el(doc, 'span', 'fw-chip', `P${prio}`));
    }
    if (td?.owner) strip.append(el(doc, 'span', 'fw-chip', `@${td.owner}`));
    const changeRef = td?.changeRef ?? qItem?.change_ref ?? null;
    if (changeRef) strip.append(el(doc, 'code', 'fw-code-ref', changeRef));

    const isParked =
      Boolean(parked) ||
      Boolean(td?.parkedReason) ||
      qItem?.blocker?.category === 'parked' ||
      qItem?.blocker?.category === 'failure' ||
      att?.primary_action === 'unpark_task';
    const isDecision = Boolean(td?.waitingOnViewer) || att?.kind === 'gate';
    const tasksUrl =
      qItem?.url && isSafeUrl(qItem.url) && qItem.url.startsWith('/?')
        ? qItem.url
        : `/?view=tasks&task=${encodeURIComponent(taskId)}`;
    const diffUrl =
      changeRef && isDiffViewAvailable(doc)
        ? `/?view=diff&change=${encodeURIComponent(changeRef)}&task=${encodeURIComponent(taskId)}`
        : '';

    const acts = el(doc, 'div', 'fw-drawer-actions');
    if (isParked && this._a.onControl) {
      const busy = this._o === `control:unpark_task:${taskId}`;
      const ub = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Unparking…' : 'Unpark & Retry');
      ub.dataset['taskAction'] = 'unpark_task';
      ub.disabled = this._b || busy;
      setOfflineHint(ub, this._b);
      ub.addEventListener('click', () => {
        this._a.onControl?.({ action: 'unpark_task', task_id: taskId });
      });
      acts.append(ub);
    }
    const openBtn = el(
      doc,
      'button',
      isParked ? 'fw-btn' : 'fw-btn fw-btn-primary',
      isDecision ? 'Decide in Tasks' : 'Open in Tasks',
    );
    openBtn.dataset['taskAction'] = 'open_tasks';
    openBtn.addEventListener('click', () => this._a.onNavigate?.(tasksUrl));
    acts.append(openBtn);
    if (diffUrl) {
      const dBtn = el(doc, 'button', 'fw-btn', 'Open Diff');
      dBtn.dataset['taskAction'] = 'open_diff';
      dBtn.addEventListener('click', () => this._a.onNavigate?.(diffUrl));
      acts.append(dBtn);
    }

    const parts: HTMLElement[] = [strip, acts];

    const readyToUnblock =
      !isParked &&
      !isDecision &&
      td?.status === 'blocked' &&
      td.ready === true &&
      !td.parkedReason &&
      (!td.blockerCategory || td.blockerCategory === 'dependency') &&
      td.dependsOn.length > 0 &&
      td.dependsOn.every((e) => e.terminal);
    const blockerText = readyToUnblock
      ? 'All prerequisites finished — ready to unblock in Tasks.'
      : td?.blockerSummary ??
        td?.parkedReason ??
        qItem?.blocker?.summary ??
        parked?.reason ??
        att?.detail ??
        null;
    if (blockerText) {
      const bNotice = el(doc, 'div', 'fw-inline-notice', blockerText);
      bNotice.dataset['tone'] = isParked ? 'warn' : 'info';
      parts.push(bNotice);
    }

    const unblocksN = Math.max(
      intCount(td?.unblocksCount),
      intCount(qItem?.blocks_count),
      intCount(parked?.blocks_count),
      intCount(att?.blocks_count),
      td?.unblocks.length ?? 0,
    );
    const kv = this._bz(doc, [
      qItem && ['Stage age', formatDur(qItem.stage_age_ms)],
      qItem && ['Total age', formatDur(qItem.total_age_ms)],
      qItem && ['Executor / Source', `${qItem.executor_label} · ${formatFlywheelSourceLabel(qItem.source_label)}`],
      (unblocksN > 0 || (td && td.dependsOn.length > 0)) && [
        'DAG readiness',
        `waiting on ${(td?.dependsOn ?? []).filter((e) => !e.terminal).length} · blocks ${unblocksN}`,
      ],
      td && td.reviewCount > 0 && [
        'Reviews',
        `${td.reviewCount}${td.latestVerdict ? ` (latest: ${td.latestVerdict})` : ''}`,
      ],
    ]);
    if (kv.childElementCount > 0) parts.push(kv);

    // Typed `depends_on` mini-DAG + prose-only missing dependency detection (`specs/flywheel.md`)
    const typedDeps: readonly FlywheelTaskEdgeEntry[] =
      td?.dependsOn ??
      (qItem?.blocker?.blocking_task_ids ?? []).map((id) => ({
        id,
        title: id,
        status: 'open',
        terminal: false,
      }));
    const downstream = td?.unblocks ?? [];
    const proseMissing =
      td?.proseMissingDeps ??
      computeProseMissingDeps(
        taskId,
        [blockerText, att?.detail],
        typedDeps.map((e) => e.id),
      );

    if (typedDeps.length > 0 || downstream.length > 0 || proseMissing.length > 0) {
      const dagSec = el(doc, 'div', 'fw-drawer-section');
      dagSec.dataset['section'] = 'mini-dag';
      dagSec.append(el(doc, 'h3', 'fw-subhead', 'Dependency Graph'));

      const renderEdgeGroup = (
        heading: string,
        edges: readonly FlywheelTaskEdgeEntry[],
      ): HTMLElement => {
        const g = el(doc, 'div', 'fw-dag-group');
        g.append(el(doc, 'span', 'fw-facet-label', heading));
        const chips = el(doc, 'div', 'fw-facet-chips');
        for (const e of edges.slice(0, 12)) {
          const b = el(
            doc,
            'button',
            'fw-link-chip',
            `${e.id}${e.status ? ` (${e.status})` : ''}`,
          );
          b.dataset['dagNode'] = e.id;
          b.dataset['terminal'] = e.terminal ? 'true' : 'false';
          b.title = e.title || e.id;
          b.addEventListener('click', () => this.openDrawer({ kind: 'task', id: e.id }, b));
          chips.append(b);
        }
        g.append(chips);
        return g;
      };

      if (typedDeps.length > 0) {
        dagSec.append(renderEdgeGroup(`Depends on (${typedDeps.length})`, typedDeps));
      }
      if (downstream.length > 0) {
        dagSec.append(renderEdgeGroup(`Blocks (${downstream.length})`, downstream));
      }
      if (proseMissing.length > 0) {
        const missBox = el(doc, 'div', 'fw-dag-missing');
        missBox.append(
          el(
            doc,
            'span',
            'fw-drawer-muted',
            `Prose-only refs missing typed depends_on: ${proseMissing.join(', ')}`,
          ),
        );
        if (this._a.onPreviewDagSync) {
          const syncBtn = el(doc, 'button', 'fw-btn', 'Sync DAG Edges');
          syncBtn.dataset['taskAction'] = 'sync_dag_edges';
          syncBtn.disabled = this._b || this._o === 'control:sync_dag_edges';
          setOfflineHint(syncBtn, this._b);
          // Subject-only `[taskId]`: never rewrite target tasks (`specs/flywheel.md`).
          syncBtn.addEventListener('click', () => this._a.onPreviewDagSync?.([taskId]));
          missBox.append(syncBtn);
        }
        dagSec.append(missBox);
      }

      const dp = this._X;
      if (dp && dp.taskIds.length === 1 && dp.taskIds[0] === taskId) {
        dagSec.append(
          renderInlineDagPreview(
            doc,
            dp,
            this._b,
            this._o,
            this._a.onControl
              ? (_ids, ev) => {
                  if (!ev.isTrusted) return;
                  this._a.onControl?.({
                    action: 'sync_dag_edges',
                    task_ids: [taskId],
                    dry_run: false,
                  });
                }
              : null,
          ),
        );
      }
      parts.push(dagSec);
    }

    if (td?.loading) {
      parts.push(el(doc, 'div', 'fw-drawer-muted', 'Loading task graph & history…'));
    } else if (td?.error && !qItem && !att && !parked) {
      parts.push(el(doc, 'div', 'fw-empty-line', td.error));
    } else {
      if (td?.description) {
        const descSec = el(doc, 'div', 'fw-drawer-section');
        descSec.append(
          el(doc, 'h3', 'fw-subhead', 'Summary'),
          el(
            doc,
            'p',
            'fw-drawer-prose',
            td.description.length > 600 ? `${td.description.slice(0, 600)}…` : td.description,
          ),
        );
        parts.push(descSec);
      }
      if (td && td.timeline.length > 0) {
        const tSec = el(doc, 'div', 'fw-drawer-section');
        tSec.append(el(doc, 'h3', 'fw-subhead', 'Recent Activity'));
        const list = el(doc, 'div', 'fw-run-list');
        for (const ev of td.timeline.slice(0, 6)) {
          const r = el(doc, 'div', 'fw-run-line');
          r.append(
            el(doc, 'span', 'fw-run-meta', ev.label),
            el(doc, 'span', 'fw-run-count', ev.ts_ms > 0 ? formatCacheAge(d.now_ms - ev.ts_ms) : ''),
          );
          list.append(r);
        }
        tSec.append(list);
        parts.push(tSec);
      }
    }

    body.replaceChildren(...parts);
  }

  private _dy(
    doc: Document,
    d: FlywheelDashboardData,
    bindingId: string,
    body: HTMLElement,
  ): string {
    const att = (d.attention_items ?? []).find((a) => a.binding_id === bindingId) ?? null;
    const resolved = (this._S ?? []).find((r) => r.binding_id === bindingId) ?? null;
    const td = this._A?.bindingId === bindingId ? this._A : null;

    // Cross-reference any suite finding attached to this binding for instant display before hydration.
    let suiteMatch: { suiteId: string; suiteTitle: string; summaries: string[]; locs: string[]; status: string | null; rev: string | null; taskId: string | null } | null = null;
    for (const s of this._t?.suites ?? []) {
      const sTitle = describeHealthSuite(s).title;
      if (s.ratchet_resolution?.binding_id === bindingId) {
        suiteMatch = {
          suiteId: s.suite_id,
          suiteTitle: sTitle,
          summaries: [...(s.ratchet_failures ?? [])],
          locs: [],
          status: s.ratchet_resolution.triage_status,
          rev: s.ratchet_resolution.expected_revision ?? null,
          taskId: s.ratchet_resolution.task_id ?? null,
        };
        break;
      }
      const matched = s.open_violations.filter((v) => v.resolution?.binding_id === bindingId);
      if (matched.length > 0) {
        const res = matched[0]!.resolution!;
        const summaries: string[] = [];
        const locs: string[] = [];
        for (const mv of matched) {
          const pv = parseHealthViolation(mv);
          summaries.push(pv.summary);
          if (pv.location) locs.push(pv.location);
        }
        suiteMatch = {
          suiteId: s.suite_id,
          suiteTitle: sTitle,
          summaries,
          locs,
          status: res.triage_status,
          rev: res.expected_revision ?? null,
          taskId: res.task_id ?? null,
        };
        break;
      }
    }

    const title =
      td?.title ?? att?.title ?? resolved?.title ?? suiteMatch?.summaries[0] ?? bindingId;
    this._W(title);

    const status =
      td?.triageStatus ??
      resolved?.triage_status ??
      (suiteMatch?.status as FlywheelTriageDetail['triageStatus']) ??
      (att ? 'pending' : null);
    const rev = this._aS(
      bindingId,
      td?.revisionFingerprint ?? att?.expected_revision ?? resolved?.revision_fingerprint ?? suiteMatch?.rev ?? null,
    );
    const prio =
      this._bu ?? td?.priority ?? att?.priority ?? 2;
    const stack = projectFlywheelStackModel(d);
    const enabledExecutors = stack.executors.filter((ex) => ex.enabled);
    const rawSourceId = td?.sourceName ?? att?.source_id ?? resolved?.source_name ?? null;
    const suiteId = td?.suiteId ?? suiteMatch?.suiteId ?? att?.suite_id ?? null;
    const srcRow = findStackSource(stack, rawSourceId, Boolean(suiteId));
    const configuredExec = td?.executorName ?? att?.executor_id ?? srcRow?.executor ?? '';
    const defaultExec = this._au !== null ? this._au : configuredExec;
    const taskId = td?.taskId ?? suiteMatch?.taskId ?? att?.task_id ?? null;

    const strip = el(doc, 'div', 'fw-drawer-strip');
    if (status) {
      const label =
        status === 'deferred'
          ? 'Snoozed'
          : status === 'rejected'
            ? 'Dismissed'
            : status === 'accepted'
              ? 'Accepted'
              : status === 'auto_resolved'
                ? 'Auto-resolved'
                : 'Pending triage';
      const chip = el(doc, 'span', 'fw-chip', label);
      chip.dataset['tone'] =
        status === 'pending' ? 'warn' : status === 'accepted' || status === 'auto_resolved' ? 'ok' : 'neutral';
      strip.append(chip);
    }
    const sourceChipLabel = srcRow?.label || (rawSourceId ? formatFlywheelSourceLabel(rawSourceId) : '');
    if (sourceChipLabel) strip.append(el(doc, 'span', 'fw-chip', sourceChipLabel));
    if (srcRow?.stackLayer) {
      const lb = doc.createElement('imp-badge') as ImpBadge;
      syncProvenanceBadge(lb, srcRow.stackLayer, srcRow.shadowedLayers);
      strip.append(lb);
    }
    const isExternalBinding =
      td?.externalExecutor === true ||
      isFlywheelExternalExecutorInData(td?.executorName, d) ||
      isFlywheelExternalExecutorInData(att?.executor_id, d);
    if (isExternalBinding) {
      const extChip = el(doc, 'span', 'fw-chip', 'External executor');
      extChip.dataset['tone'] = 'warn';
      strip.append(extChip);
    }

    const parts: HTMLElement[] = [strip];

    // Inline 409 revision-conflict confirmation inside drawer (outbox conflict takes precedence).
    const outboxConflict =
      this._M.find((e) => e.bindingId === bindingId && e.status === 'conflict') ?? null;
    const conflict = this._aI?.bindingId === bindingId ? this._aI : null;
    if (outboxConflict || conflict) {
      const cbar = el(doc, 'div', 'fw-conflict-bar');
      cbar.append(...this._cI(doc, 'triageAction', outboxConflict, conflict, isExternalBinding));
      parts.push(cbar);
    }

    const busy = this._o === `triage:${bindingId}`;
    const canAccept = Boolean(this._a.onTriage) && !this._b && !busy;
    const canQueue = this._b && this._I;
    const canTwoWay = Boolean(this._a.onTriage) && (!this._b || canQueue) && !busy;
    const queuedEntry = this._bs(bindingId);
    if (queuedEntry && (queuedEntry.status === 'queued' || queuedEntry.status === 'inflight')) {
      parts.push(this._bl(doc, queuedEntry));
    }

    if (status === 'pending') {
      defineSelect();
      const controls = el(doc, 'div', 'fw-triage-controls');
      const canQueueReject = canQueue && !isExternalBinding;
      const canReject = Boolean(this._a.onTriage) && (!this._b || canQueueReject) && !busy;
      const addSel = (
        input: string,
        label: string,
        options: ImpSelect['options'],
        value: string,
        onChange: (v: string) => void,
        disabled: boolean,
      ): void => {
        const s = doc.createElement('imp-select') as ImpSelect;
        s.dataset['triageInput'] = input;
        s.setAttribute('size', 'sm');
        s.setAttribute('aria-label', label);
        s.disabled = disabled;
        s.options = options;
        s.value = value;
        s.addEventListener('imp-change', () => onChange(s.value));
        controls.append(s);
      };
      addSel(
        'priority',
        'Fix task priority',
        [0, 1, 2, 3, 4].map((p) => ({ value: String(p), label: `P${p}` })),
        String(Math.max(0, Math.min(4, prio))),
        (v) => {
          const parsed = Number(v);
          if (Number.isInteger(parsed)) this._bu = parsed;
        },
        !canAccept,
      );
      if (enabledExecutors.length > 1) {
        const selectedExec = enabledExecutors.some((ex) => ex.id === defaultExec) ? defaultExec : '';
        addSel(
          'executor',
          'Target executor',
          [{ value: '', label: 'Default executor' }, ...enabledExecutors.map((ex) => ({ value: ex.id, label: ex.label }))],
          selectedExec,
          (v) => { this._au = v; },
          !canAccept,
        );
      }
      addSel(
        'reason',
        'Dismiss reason',
        FLYWHEEL_DISMISS_REASONS.map((rr) => ({ value: rr.id, label: rr.label })),
        this._bx,
        (v) => { if (v) this._bx = v; },
        !canReject,
      );
      parts.push(controls);

      const acts = el(doc, 'div', 'fw-drawer-actions');
      const acceptBtn = el(
        doc,
        'button',
        'fw-btn fw-btn-primary',
        busy ? 'Saving…' : 'Accept',
      );
      acceptBtn.dataset['triageAction'] = 'accept';
      acceptBtn.disabled = !canAccept;
      setOfflineHint(acceptBtn, this._b);
      acceptBtn.addEventListener('click', (ev) => {
        const chosenExec =
          this._au !== null ? this._au : (td?.executorName ?? '');
        const isExt =
          td?.externalExecutor === true || isFlywheelExternalExecutorInData(chosenExec, d);
        if (isExt && !ev.isTrusted) return;
        this._a.onTriage?.({
          bindingId,
          action: 'accept',
          expectedRevision: rev,
          priority: this._bu ?? prio,
          ...(chosenExec ? { executor: chosenExec } : {}),
        });
      });

      const snoozeMs = this._c ? FLYWHEEL_MOBILE_SNOOZE_MS : 7 * DAY_MS;
      const snoozeBtn = el(doc, 'button', 'fw-btn', this._c ? 'Snooze 24h' : 'Snooze 7d');
      snoozeBtn.dataset['triageAction'] = 'defer';
      snoozeBtn.disabled = !canTwoWay;
      setOfflineHint(snoozeBtn, this._b, canQueue);
      snoozeBtn.addEventListener('click', () => {
        this._a.onTriage?.({
          bindingId,
          action: 'defer',
          expectedRevision: rev,
          untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs,
        });
      });

      const dismissBtn = el(doc, 'button', 'fw-btn', 'Dismiss');
      dismissBtn.dataset['triageAction'] = 'reject';
      dismissBtn.disabled = !canReject;
      setOfflineHint(dismissBtn, this._b, canQueueReject);
      dismissBtn.addEventListener('click', () => {
        this._a.onTriage?.({
          bindingId,
          action: 'reject',
          expectedRevision: rev,
          reason: this._bx || 'wont_fix',
        });
      });
      acts.append(acceptBtn, snoozeBtn, dismissBtn);
      parts.push(acts);
    } else if (status === 'deferred' || status === 'rejected') {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const reopenBtn = el(
        doc,
        'button',
        'fw-btn fw-btn-primary',
        busy ? 'Reopening…' : status === 'deferred' ? 'Unsnooze' : 'Reopen',
      );
      reopenBtn.dataset['triageAction'] = 'reopen';
      reopenBtn.disabled = !canTwoWay;
      setOfflineHint(reopenBtn, this._b, canQueue);
      reopenBtn.addEventListener('click', () => {
        this._a.onTriage?.({ bindingId, action: 'reopen', expectedRevision: rev });
      });
      acts.append(reopenBtn);
      parts.push(acts);
    } else if (taskId) {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const tb = el(doc, 'button', 'fw-btn fw-btn-primary', `Inspect ${taskId}`);
      tb.dataset['triageAction'] = 'inspect-task';
      tb.addEventListener('click', () => this.openDrawer({ kind: 'task', id: taskId }, tb));
      const ob = el(doc, 'button', 'fw-btn', 'Open in Tasks');
      ob.addEventListener('click', () =>
        this._a.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(taskId)}`),
      );
      acts.append(tb, ob);
      parts.push(acts);
    }

    const summaryText = td?.body ?? att?.detail ?? suiteMatch?.summaries.join('\n') ?? null;
    if (summaryText) {
      const sec = el(doc, 'div', 'fw-drawer-section');
      sec.append(
        el(doc, 'h3', 'fw-subhead', 'Problem & Evidence'),
        el(
          doc,
          'p',
          'fw-drawer-prose',
          summaryText.length > 900 ? `${summaryText.slice(0, 900)}…` : summaryText,
        ),
      );
      const taskRefs = extractTaskRefs(summaryText);
      const files = [...new Set([...(td?.fileScopes ?? []), ...(suiteMatch?.locs ?? [])])];
      if (files.length > 0 || taskRefs.length > 0) {
        const chips = el(doc, 'div', 'fw-facet-chips');
        for (const f of files.slice(0, 10)) {
          chips.append(el(doc, 'code', 'fw-code-ref', f));
        }
        for (const tr of taskRefs.slice(0, 8)) {
          const b = el(doc, 'button', 'fw-link-chip', tr);
          b.addEventListener('click', () => this.openDrawer({ kind: 'task', id: tr }, b));
          chips.append(b);
        }
        sec.append(chips);
      }
      parts.push(sec);
    }

    const reason = td?.decisionReason || resolved?.reason;
    parts.push(
      this._bz(doc, [
        ['Binding ID', bindingId],
        configuredExec
          ? ['Executor', stack.executors.find((e) => e.id.toLowerCase() === configuredExec.toLowerCase())?.label ?? configuredExec]
          : null,
        rev ? ['Revision', rev.slice(0, 16)] : null,
        td?.author ? ['Author', td.author] : null,
        reason ? ['Reason', reason] : null,
        td?.deferredUntilMs && td.deferredUntilMs > d.now_ms
          ? ['Snoozed for', formatDur(td.deferredUntilMs - d.now_ms)]
          : null,
      ]),
    );

    if (suiteId || (td?.url && isSafeUrl(td.url))) {
      const links = el(doc, 'div', 'fw-drawer-actions');
      if (suiteId) {
        const sb = el(doc, 'button', 'fw-btn', `Open suite (${suiteId})`);
        sb.dataset['triageAction'] = 'open-suite';
        sb.addEventListener('click', () => this.openDrawer({ kind: 'suite', id: suiteId }, sb));
        links.append(sb);
      }
      if (td?.url && isSafeUrl(td.url)) {
        const link = el(doc, 'a', 'fw-btn', 'Source link');
        link.href = td.url;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        links.append(link);
      }
      parts.push(links);
    }

    if (td?.loading) {
      parts.push(el(doc, 'div', 'fw-drawer-muted', 'Loading binding evidence…'));
    } else if (td?.error && !att && !resolved && !suiteMatch) {
      parts.push(el(doc, 'div', 'fw-empty-line', td.error));
    }

    body.replaceChildren(...parts);
    return [
      rev ?? '',
      td?.executorName ?? '',
      td?.externalExecutor ? 1 : 0,
      queuedEntry ? `${queuedEntry.clientOpId}:${queuedEntry.status}:${queuedEntry.attempts ?? 0}:${queuedEntry.needsProbe ? 1 : 0}` : '',
      outboxConflict?.clientOpId ?? '',
      outboxConflict?.currentRevision ?? '',
      conflict
        ? `${conflict.currentRevision}:${conflict.retry.action}:${conflict.retry.priority ?? ''}:${conflict.retry.executor ?? ''}:${conflict.retry.reason ?? ''}`
        : '',
    ].join('|');
  }

  private _dg(
    doc: Document,
    d: FlywheelDashboardData,
    kpiId: FlywheelKpiExplainId,
    body: HTMLElement,
  ): void {
    const info = buildKpiExplainContent(d, kpiId);
    this._W(info.title);
    const list = this._bz(doc, info.rows.map((r) => [r.label, r.value]));
    const parts: HTMLElement[] = [
      el(doc, 'div', 'fw-pop-headline', info.headline),
      el(doc, 'p', 'fw-pop-def', info.definition),
      list,
      el(doc, 'div', 'fw-pop-scope', info.scope),
    ];
    if (this._a.onNavigate && isTasksViewAvailable(doc)) {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const pipeBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Open in Tasks Pipeline');
      pipeBtn.dataset['kpiAction'] = 'open-pipeline';
      pipeBtn.addEventListener('click', () => this._aw('lane:promote'));
      acts.append(pipeBtn);
      parts.push(acts);
    }
    body.replaceChildren(...parts);
  }
}

export function defineFlywheelView(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_VIEW_TAG)) {
    customElements.define(IMP_FLYWHEEL_VIEW_TAG, ImpFlywheelView);
  }
}

const intCount = clampCount;
const safeCount = clampCount;
const el = hEl;
const gEl = hEl;
const iconEl = hIcon;
const setText = setTxt;
const syncChildren = syncKids;
const KIND_LABELS = ATTENTION_KIND_LABELS;


const FLYWHEEL_GLANCE_PARADIGM = 'imp.view@1' as const;
const FLYWHEEL_GLANCE_BLOCK_KIND = 'flywheel.dashboard' as const;
export const FLYWHEEL_GLANCE_SPEC_ID = 'flywheel-dashboard-glance' as const;
const FLYWHEEL_GLANCE_SPEC_REF = 'ui/glance.view.json' as const;
const FLYWHEEL_GLANCE_OFFLINE_MODE = 'snapshot' as const;
const FLYWHEEL_GLANCE_PRIVACY_REDACTED = 'redact_locked' as const;
const FLYWHEEL_GLANCE_REDACTED_LABEL = 'Unlock to view item' as const;
const FLYWHEEL_GLANCE_REDACTED_SUMMARY = 'Unlock to view items' as const;
const FLYWHEEL_GLANCE_MAX_ITEMS_MD = 3;
const IMP_FLYWHEEL_GLANCE_TAG = 'imp-flywheel-glance' as const;

export type FlywheelGlanceDisplayMode = 'inline' | 'glance';
export type FlywheelGlanceSizeSlot = 'sm' | 'md';
export type FlywheelGlancePrivacy = 'public' | 'redact_locked';
export type FlywheelGlanceTone = 'ok' | 'warn' | 'danger' | 'accent' | 'neutral';

export const FLYWHEEL_GLANCE_DISPLAY_MODES: readonly FlywheelGlanceDisplayMode[] = Object.freeze([
  'inline',
  'glance',
]);
export const FLYWHEEL_GLANCE_SIZE_SLOTS: readonly FlywheelGlanceSizeSlot[] = Object.freeze([
  'sm',
  'md',
]);

export interface FlywheelGlanceAtom {
  readonly id: string;
  readonly label: string;
  readonly value: string;
  readonly privacy: FlywheelGlancePrivacy;
  readonly redacted: boolean;
  readonly tone?: FlywheelGlanceTone;
}

export interface FlywheelGlanceItem {
  readonly privacy: 'redact_locked';
  readonly redacted: boolean;
  readonly kind: FlywheelAttentionKind;
  readonly severity: 'blocking' | 'action_needed';
  readonly title: string;
  readonly focus: string | null;
  readonly deepLink: string;
}

export interface FlywheelGlanceSummary {
  readonly paradigm: typeof FLYWHEEL_GLANCE_PARADIGM;
  readonly blockKind: typeof FLYWHEEL_GLANCE_BLOCK_KIND;
  readonly specRef: typeof FLYWHEEL_GLANCE_SPEC_REF;
  readonly displayMode: FlywheelGlanceDisplayMode;
  readonly sizeSlot: FlywheelGlanceSizeSlot;
  readonly offline: typeof FLYWHEEL_GLANCE_OFFLINE_MODE;
  readonly locked: boolean;
  readonly verdict: FlywheelVerdictState;
  readonly verdictHeadline: string;
  readonly verdictTone: FlywheelGlanceTone;
  readonly needs_you_count: number;
  readonly auto_fixing_count: number;
  readonly health_suites: string;
  readonly sources_count: number;
  readonly live_promoted_rev: number | null;
  readonly connection: FlywheelConnectionState;
  readonly cachedAtMs: number | null;
  readonly deepLink: string;
  readonly atoms: readonly FlywheelGlanceAtom[];
  readonly items: readonly FlywheelGlanceItem[];
}

export interface FlywheelGlanceOptions {
  readonly displayMode?: FlywheelGlanceDisplayMode;
  readonly sizeSlot?: FlywheelGlanceSizeSlot;
  readonly locked?: boolean;
  readonly connection?: FlywheelConnectionState;
  readonly cachedAtMs?: number | null;
}

export interface FlywheelGlanceViewSpecAtom {
  readonly kind: 'text';
  readonly id: string;
  readonly variant: 'heading' | 'body' | 'muted';
  readonly title: string;
  readonly template: string;
}

export interface FlywheelGlanceViewSpec {
  readonly v: 1;
  readonly id: typeof FLYWHEEL_GLANCE_SPEC_ID;
  readonly title: string;
  readonly layout: 'stack';
  readonly params: Readonly<
    Record<string, { readonly type: 'string' | 'number' | 'boolean'; readonly default: string | number | boolean }>
  >;
  readonly capabilities: readonly ['ui.read', 'state.read:flywheel'];
  readonly atoms: readonly FlywheelGlanceViewSpecAtom[];
}

function formatAge(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1_000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h`;
  return `${Math.floor(h / 24)}d`;
}

function summarizeHealthSuites(
  activeRaw: number | undefined,
  cleanRaw: number | undefined,
): { readonly label: string; readonly tone: FlywheelGlanceTone } {
  const active = safeCount(activeRaw);
  if (active <= 0) return { label: '—', tone: 'neutral' };
  const clean = Math.min(active, safeCount(cleanRaw));
  return {
    label: `${formatNumber(clean)}/${formatNumber(active)} clean`,
    tone: clean >= active ? 'ok' : 'warn',
  };
}

/** Builds a canonical `/?view=flywheel` deep link (with optional `focus=` drawer/sheet target). */
function buildFlywheelDeepLink(focus?: string | null): string {
  const clean = typeof focus === 'string' ? focus.trim() : '';
  if (!clean) return '/?view=flywheel';
  return `/?view=flywheel&focus=${encodeURIComponent(clean)}`;
}

/**
 * Projects a deterministic, 0-token glanceable summary from a `FlywheelDashboardData` snapshot.
 * When `locked` is true, every `redact_locked` attention item strips its title, detail, and
 * target IDs/focus deep-link, and `verdictHeadline` falls back to count-only
 * canonical strings so zero sensitive text can leak on a locked surface.
 */
export function projectFlywheelGlanceSummary(
  data: FlywheelDashboardData,
  opts?: FlywheelGlanceOptions,
): FlywheelGlanceSummary {
  const displayMode: FlywheelGlanceDisplayMode = opts?.displayMode === 'inline' ? 'inline' : 'glance';
  const sizeSlot: FlywheelGlanceSizeSlot = opts?.sizeSlot === 'md' ? 'md' : 'sm';
  const locked = opts?.locked === true;
  const connection: FlywheelConnectionState = opts?.connection ?? 'live';
  const cachedAtMs =
    typeof opts?.cachedAtMs === 'number' && Number.isFinite(opts.cachedAtMs)
      ? opts.cachedAtMs
      : null;

  const verdict = resolveFlywheelVerdict(data);
  const rawTone: FlywheelGlanceTone =
    verdict.state === 'needs_you'
      ? verdict.blocking_count > 0 || verdict.severity === 'blocking'
        ? 'danger'
        : 'warn'
      : verdict.state === 'swarm_working'
        ? 'accent'
        : 'ok';
  // Never display a green `ok` live dot on offline/cached data (`specs/flywheel.md`).
  const verdictTone: FlywheelGlanceTone =
    connection !== 'live' && rawTone === 'ok' ? 'neutral' : rawTone;
  const verdictHeadline = locked ? formatMobileVerdictLabel(verdict) : verdict.headline;

  const s = data.summary;
  const needsYou = safeCount(verdict.needs_you_count);
  const autoFixing = safeCount(
    data.verdict?.auto_fixing_count ?? s.auto_fixing_count ?? data.auto_fixing_total ?? data.auto_fixing?.length,
  );
  const suites = summarizeHealthSuites(verdict.active_suites_count, verdict.clean_suites_count);
  const sourcesCount = projectFlywheelStackModel(data).enabledSourceCount;
  const rawRev =
    verdict.live_promoted_rev ??
    s.live_promoted_rev ??
    data.lane_health?.promote_lane?.live_promoted_rev ??
    null;
  const liveRev = typeof rawRev === 'number' && Number.isFinite(rawRev) && rawRev > 0
    ? Math.trunc(rawRev)
    : null;
  const revLabel = liveRev !== null ? `@${liveRev}` : '—';

  const rawItems = sizeSlot === 'md' ? (data.attention_items ?? []).slice(0, FLYWHEEL_GLANCE_MAX_ITEMS_MD) : [];
  const items: FlywheelGlanceItem[] = rawItems.map((it) => {
    const focus = locked ? null : (serializeFlywheelDrawerTarget(attentionDrawerTarget(it)) || null);
    return Object.freeze({
      privacy: FLYWHEEL_GLANCE_PRIVACY_REDACTED,
      redacted: locked,
      kind: it.kind,
      severity: it.severity,
      title: locked ? FLYWHEEL_GLANCE_REDACTED_LABEL : it.title,
      focus,
      deepLink: buildFlywheelDeepLink(focus),
    });
  });

  const pubAtom = (id: string, label: string, value: string, tone: FlywheelGlanceTone = 'neutral'): FlywheelGlanceAtom =>
    Object.freeze({ id, label, value, privacy: 'public', redacted: false, tone });
  const atoms: FlywheelGlanceAtom[] = [
    pubAtom('verdict', 'Verdict', verdictHeadline, verdictTone),
    pubAtom('needs_you_count', 'Needs triage', formatNumber(needsYou), needsYou > 0 ? (verdict.blocking_count > 0 ? 'danger' : 'warn') : 'neutral'),
    pubAtom('auto_fixing_count', 'Auto-fixing', formatNumber(autoFixing), autoFixing > 0 ? 'accent' : 'neutral'),
    pubAtom('health_suites', 'Suites', suites.label, connection !== 'live' && suites.tone === 'ok' ? 'neutral' : suites.tone),
  ];

  if (sizeSlot === 'md') {
    atoms.push(
      pubAtom('sources_count', 'Sources', formatNumber(sourcesCount)),
      pubAtom('live_promoted_rev', 'Promoted', revLabel),
    );
    for (let i = 0; i < items.length; i += 1) {
      const it = items[i]!;
      atoms.push(
        Object.freeze({
          id: `attention_item_${i}`,
          label: KIND_LABELS[it.kind] ?? 'Item',
          value: it.title,
          privacy: FLYWHEEL_GLANCE_PRIVACY_REDACTED,
          redacted: it.redacted,
          tone: it.severity === 'blocking' ? 'danger' : 'warn',
        }),
      );
    }
  }

  return Object.freeze({
    paradigm: FLYWHEEL_GLANCE_PARADIGM,
    blockKind: FLYWHEEL_GLANCE_BLOCK_KIND,
    specRef: FLYWHEEL_GLANCE_SPEC_REF,
    displayMode,
    sizeSlot,
    offline: FLYWHEEL_GLANCE_OFFLINE_MODE,
    locked,
    verdict: verdict.state,
    verdictHeadline,
    verdictTone,
    needs_you_count: needsYou,
    auto_fixing_count: autoFixing,
    health_suites: suites.label,
    sources_count: sourcesCount,
    live_promoted_rev: liveRev,
    connection,
    cachedAtMs,
    deepLink: buildFlywheelDeepLink(null),
    atoms: Object.freeze(atoms),
    items: Object.freeze(items),
  });
}

function stripTemplateBraces(text: string): string {
  return text.replace(/[\u0000-\u001f\u007f]/g, ' ').replaceAll('{', '(').replaceAll('}', ')').trim();
}

/**
 * Emits a strictly valid `imp.view@1` `ViewSpec` document matching `ui/glance.view.json`
 * (zero unknown fields, zero item-title leakage when `summary.locked` is true).
 */
export function buildFlywheelGlanceViewSpec(
  summary: FlywheelGlanceSummary,
): FlywheelGlanceViewSpec {
  const revLabel = summary.live_promoted_rev !== null ? `@${summary.live_promoted_rev}` : '—';
  const headline = stripTemplateBraces(summary.verdictHeadline).slice(0, 240) || 'Flywheel';
  const suitesLabel = stripTemplateBraces(summary.health_suites).slice(0, 240) || '—';
  const attentionSummary =
    summary.needs_you_count === 0
      ? 'No items need attention'
      : summary.locked
        ? `${summary.needs_you_count} ${summary.needs_you_count === 1 ? 'item' : 'items'} — ${FLYWHEEL_GLANCE_REDACTED_SUMMARY}`
        : summary.items.length > 0
          ? summary.items.map((it) => stripTemplateBraces(it.title)).join(' · ').slice(0, 240)
          : `${summary.needs_you_count} needing attention`;

  const textAtom = (
    id: string,
    variant: FlywheelGlanceViewSpecAtom['variant'],
    title: string,
    template: string,
  ): FlywheelGlanceViewSpecAtom => ({ kind: 'text', id, variant, title, template });
  const atoms: FlywheelGlanceViewSpecAtom[] = [
    textAtom('verdict', 'heading', 'Flywheel status', `${headline} · ${summary.needs_you_count} need triage · ${summary.auto_fixing_count} auto-fixing`),
    textAtom('needs_you_count', 'body', 'Needs triage', `${summary.needs_you_count} needing triage`),
    textAtom('auto_fixing_count', 'body', 'Auto-fixing', `${summary.auto_fixing_count} auto-fixing`),
    textAtom('health_suites', 'muted', 'Project health', `Suites: ${suitesLabel}`),
  ];
  if (summary.sizeSlot === 'md') {
    atoms.push(
      textAtom('sources_count', 'body', 'Sources', `${summary.sources_count} ${summary.sources_count === 1 ? 'source' : 'sources'} enabled`),
      textAtom('live_promoted_rev', 'muted', 'Promoted revision', `Promoted: ${revLabel}`),
      textAtom('attention_items', 'muted', 'Attention items', attentionSummary),
    );
  }

  return Object.freeze({
    v: 1,
    id: FLYWHEEL_GLANCE_SPEC_ID,
    title: 'Flywheel',
    layout: 'stack',
    params: Object.freeze<FlywheelGlanceViewSpec['params']>({
      verdict: { type: 'string', default: headline },
      needs_you_count: { type: 'number', default: summary.needs_you_count },
      auto_fixing_count: { type: 'number', default: summary.auto_fixing_count },
      health_suites: { type: 'string', default: suitesLabel },
      sources_count: { type: 'number', default: summary.sources_count },
      live_promoted_rev: { type: 'string', default: revLabel },
      attention_summary: { type: 'string', default: attentionSummary },
      item_title_privacy: { type: 'string', default: FLYWHEEL_GLANCE_PRIVACY_REDACTED },
      locked: { type: 'boolean', default: summary.locked },
      size_slot: { type: 'string', default: summary.sizeSlot },
    }),
    capabilities: Object.freeze(['ui.read', 'state.read:flywheel'] as const),
    atoms: Object.freeze(atoms),
  });
}

/** Renders a `FlywheelGlanceSummary` card synchronously using pure `textContent` DOM nodes. */
function renderFlywheelGlance(
  root: HTMLElement,
  summary: FlywheelGlanceSummary,
  opts?: { readonly onNavigate?: (url: string) => void; readonly nowMs?: number },
): void {
  const doc = root.ownerDocument;
  const nav = opts?.onNavigate;
  const mkLink = (cls: string, href: string, text?: string): HTMLAnchorElement => {
    const a = gEl(doc, 'a', cls, text);
    a.href = href;
    if (nav) a.addEventListener('click', (ev) => { ev.preventDefault(); nav(href); });
    return a;
  };
  const card = gEl(doc, 'section', 'fw-glance');
  card.dataset['paradigm'] = summary.paradigm;
  card.dataset['blockKind'] = summary.blockKind;
  card.dataset['displayMode'] = summary.displayMode;
  card.dataset['sizeSlot'] = summary.sizeSlot;
  card.dataset['offlineMode'] = summary.offline;
  card.dataset['locked'] = summary.locked ? 'true' : 'false';
  card.dataset['verdict'] = summary.verdict;
  card.dataset['connection'] = summary.connection;
  card.setAttribute('aria-label', `Flywheel: ${summary.verdictHeadline}`);

  const head = gEl(doc, 'div', 'fw-glance-head');
  const titleLink = mkLink('fw-glance-title', summary.deepLink);
  titleLink.dataset['glanceLink'] = 'root';
  const dot = gEl(doc, 'span', 'fw-verdict-dot');
  dot.dataset['tone'] = summary.verdictTone;
  dot.setAttribute('aria-hidden', 'true');
  const headline = gEl(doc, 'span', 'fw-glance-headline', summary.verdictHeadline);
  headline.dataset['atom'] = 'verdict';
  headline.dataset['privacy'] = 'public';
  titleLink.append(dot, headline);
  head.append(titleLink);

  const nowMs = typeof opts?.nowMs === 'number' ? opts.nowMs : Date.now();
  const ageSuffix =
    summary.cachedAtMs !== null ? ` · cached ${formatAge(nowMs - summary.cachedAtMs)} ago` : '';
  const statusText =
    summary.connection === 'offline'
      ? `Offline${ageSuffix}`
      : summary.connection === 'reconnecting'
        ? `Reconnecting${ageSuffix}`
        : summary.live_promoted_rev !== null && summary.sizeSlot === 'sm'
          ? `@${summary.live_promoted_rev}`
          : 'Live';
  const statusChip = gEl(doc, 'span', 'fw-sync-chip fw-glance-status', statusText);
  statusChip.dataset['tone'] = summary.connection === 'live' ? 'ok' : 'warn';
  head.append(statusChip);
  card.append(head);

  const grid = gEl(doc, 'dl', 'fw-glance-metrics');
  for (const atom of summary.atoms) {
    if (atom.id === 'verdict' || atom.privacy === FLYWHEEL_GLANCE_PRIVACY_REDACTED) continue;
    const cell = gEl(doc, 'div', 'fw-glance-metric');
    cell.dataset['atom'] = atom.id;
    cell.dataset['privacy'] = atom.privacy;
    if (atom.tone) cell.dataset['tone'] = atom.tone;
    const dt = gEl(doc, 'dt', 'fw-glance-label', atom.label);
    const dd = gEl(doc, 'dd', 'fw-glance-value', atom.value);
    cell.append(dt, dd);
    grid.append(cell);
  }
  card.append(grid);

  if (summary.sizeSlot === 'md' && summary.items.length > 0) {
    const list = gEl(doc, 'ul', 'fw-glance-items');
    list.setAttribute('aria-label', summary.locked ? 'Attention items (locked)' : 'Attention items');
    for (const it of summary.items) {
      const li = gEl(doc, 'li', 'fw-glance-item');
      li.dataset['privacy'] = it.privacy;
      li.dataset['redacted'] = it.redacted ? 'true' : 'false';
      li.dataset['kind'] = it.kind;
      li.dataset['severity'] = it.severity;
      const badge = gEl(doc, 'span', 'fw-glance-item-kind', KIND_LABELS[it.kind] ?? 'Item');
      badge.dataset['tone'] = it.severity === 'blocking' ? 'danger' : 'warn';
      if (it.redacted) {
        const placeholder = gEl(doc, 'span', 'fw-glance-item-title', FLYWHEEL_GLANCE_REDACTED_LABEL);
        placeholder.dataset['redacted'] = 'true';
        li.append(badge, placeholder);
      } else {
        const link = mkLink('fw-glance-item-title', it.deepLink, it.title);
        if (it.focus) link.dataset['focus'] = it.focus;
        li.append(badge, link);
      }
      list.append(li);
    }
    card.append(list);
  }

  root.replaceChildren(card);
}

/** Lightweight custom element hosting the 0-token `imp.view@1` Flywheel glanceable card. */
export class ImpFlywheelGlance extends HTMLElement {
  declare private _bG: FlywheelGlanceSummary | undefined;
  declare private _df: { readonly onNavigate?: (url: string) => void; readonly nowMs?: number } | undefined;

  setSummary(
    summary: FlywheelGlanceSummary,
    opts?: { readonly onNavigate?: (url: string) => void; readonly nowMs?: number },
  ): void {
    this._bG = summary;
    this._df = opts;
    if (this.isConnected) this._cK();
  }

  connectedCallback(): void {
    this._cK();
  }

  connectedMoveCallback(): void {
    /* moveBefore() safe */
  }

  private _cK(): void {
    if (this._bG) renderFlywheelGlance(this, this._bG, this._df);
  }
}

export function defineFlywheelGlance(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_GLANCE_TAG)) {
    customElements.define(IMP_FLYWHEEL_GLANCE_TAG, ImpFlywheelGlance);
  }
}

