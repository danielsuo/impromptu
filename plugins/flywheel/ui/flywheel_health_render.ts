// plugins/flywheel/ui/flywheel_health_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer and honest gate-aware projection for Band 3b `Project Health` (`specs/flywheel.md`).
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O, zero raw-HTML wipes,
// zero timers/frame scheduling, and zero forced sync layout reads. Zero cross-plugin imports.

import { formatDuration, formatNumber } from '@imp/core/format';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';

/** Active sub-tab in the docked Suite Detail drawer (`specs/flywheel.md` §4.2). */
export type FlywheelSuiteDrawerTab = 'findings' | 'checks' | 'runs';

/** Number of findings rendered per page inside the Suite Detail drawer. */
export const FLYWHEEL_HEALTH_FINDINGS_PAGE_SIZE = 12;
/** Maximum number of recent suite execution rows rendered in the Runs tab. */
export const FLYWHEEL_HEALTH_RUNS_LIMIT = 12;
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

export function hEl<K extends keyof HTMLElementTagNameMap>(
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

function hBtn(doc: Document, className: string, text?: string): HTMLButtonElement {
  const b = hEl(doc, 'button', className, text);
  b.type = 'button';
  return b;
}

function hChip(doc: Document, text: string, tone?: HealthTone, className = 'fw-chip'): HTMLSpanElement {
  const c = hEl(doc, 'span', className, text);
  if (tone) c.dataset['tone'] = tone;
  return c;
}

function hIcon(doc: Document, name?: string): HTMLElement {
  const ic = doc.createElement('imp-icon');
  if (name) ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  return ic;
}

function setOfflineHint(btn: HTMLButtonElement, offline: boolean, queueable = false): void {
  if (!offline) return;
  btn.title = queueable ? 'Queues offline until reconnected' : 'Needs connection';
  btn.dataset[queueable ? 'offlineQueueable' : 'offlineReason'] = queueable ? 'true' : 'Needs connection';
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

const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const plural = (n: number, word: string): string => `${n} ${word}${n === 1 ? '' : 's'}`;

export function clampCount(v: unknown): number {
  return isNum(v) && v > 0 ? Math.floor(v) : 0;
}

function formatMetricNum(v: number, unit: string): string {
  if (!Number.isFinite(v)) return '—';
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
  if (g === 'blocking') return 'blocking';
  if (g === 'advisory') return 'advisory';
  return 'triage';
}

export function normalizeTriageCounts(
  raw: Partial<FlywheelTriageCounts> | null | undefined,
  fallbackPending = 0,
): FlywheelTriageCounts {
  return {
    pending: raw?.pending !== undefined ? clampCount(raw.pending) : clampCount(fallbackPending),
    fixing: clampCount(raw?.fixing),
    snoozed: clampCount(raw?.snoozed),
    dismissed: clampCount(raw?.dismissed),
  };
}

export function isHealthSuiteConfigured(suite: Pick<FlywheelHealthSuite, 'configured'>): boolean {
  return suite.configured !== false;
}

export function isHealthSuiteActive(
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
  const finite = Number.isFinite(metric.value);
  const val = finite ? metric.value : NaN;
  const lim = isNum(metric.baseline) ? metric.baseline : null;
  const tgt = isNum(metric.target) ? metric.target : null;
  const valueText = formatMetricNum(val, metric.unit);

  let state: HealthMetricState = 'observed';
  let tone: HealthTone = 'neutral';
  let statusText = 'Observed';

  if (lim !== null) {
    const breached = !finite || (up ? val < lim : val > lim);
    if (breached) {
      state = 'over_limit';
      tone = 'warn';
      const delta = finite ? Math.abs(val - lim) : NaN;
      statusText = Number.isFinite(delta)
        ? `Over limit (${up ? '-' : '+'}${formatMetricNum(delta, metric.unit)})`
        : 'Over limit';
    } else {
      const metGoal = tgt !== null ? (up ? val >= tgt : val <= tgt) : !up && lim === 0 && val <= 0;
      if (metGoal) {
        state = 'at_goal';
        tone = 'ok';
        statusText = 'At goal';
      } else {
        state = 'within_limit';
        tone = 'neutral';
        statusText = 'Within limit';
      }
    }
  } else if (tgt !== null && finite) {
    const missed = up ? val < tgt : val > tgt;
    if (missed) {
      state = 'above_goal';
      tone = 'info';
      statusText = up ? 'Below goal' : 'Above goal';
    } else {
      state = 'at_goal';
      tone = 'ok';
      statusText = 'At goal';
    }
  }

  const goalGap =
    state !== 'over_limit' && tgt !== null && finite && (up ? val < tgt : val > tgt);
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

export function describeHealthSuite(suite: FlywheelHealthSuite): HealthSuiteDescriptor {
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

  const refNow = Number.isFinite(nowMs) ? nowMs : suite.last_run_at_ms;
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

  if (suite.last_run_at_ms === null || !Number.isFinite(suite.last_run_at_ms)) {
    const emptyCounts: FlywheelHealthSuiteCounts = {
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
    return {
      status: 'not_run',
      badgeLabel: 'Not run',
      tone: 'neutral',
      icon: 'target',
      hasRatchet: suite.has_ratchet ?? hasRatchetFile,
      ratchetOk: true,
      counts: emptyCounts,
      towardGoal: 0,
      actionCount: 0,
      summary: 'Awaiting first run',
      subtext: null,
      linkedTasks: [],
    };
  }

  let overLimit = 0;
  let withinLimit = 0;
  let aboveGoal = 0;
  let atGoal = 0;
  let towardGoal = 0;
  let anyBaseline = false;
  for (const m of suite.metrics) {
    if (isNum(m.baseline)) anyBaseline = true;
    const cm = classifyHealthMetric(m);
    if (cm.state === 'over_limit') overLimit += 1;
    else if (cm.state === 'within_limit') withinLimit += 1;
    else if (cm.state === 'above_goal') aboveGoal += 1;
    else if (cm.state === 'at_goal') atGoal += 1;
    if (cm.goalGap) towardGoal += 1;
  }

  const hasRatchet = suite.has_ratchet ?? (hasRatchetFile || anyBaseline);
  const hasMetricFailureText = (suite.ratchet_failures ?? []).some(
    (f) => f.includes('missing from HealthReport') || f.includes('regressed '),
  );
  // Strict hard-limit compliance: unratcheted findings and goal-only metrics never flip ratchet_ok false.
  const ratchetOk =
    overLimit === 0 &&
    !hasMetricFailureText &&
    (suite.display_status !== undefined || (hasRatchet && suite.metrics.length === 0)
      ? suite.ratchet_ok !== false
      : true);

  let uErr = 0;
  let uWarn = 0;
  let uInfo = 0;
  let fixing = 0;
  let snoozed = 0;
  let dismissed = 0;
  let capped = 0;

  for (const v of suite.open_violations) {
    if (v.baseline_capped === true) {
      capped += 1;
      continue;
    }
    const res = v.resolution;
    if (res?.triage_status === 'accepted') {
      fixing += 1;
      if (res.task_id) linked.add(res.task_id);
      continue;
    }
    if (res?.triage_status === 'deferred') {
      snoozed += 1;
      continue;
    }
    if (res?.triage_status === 'rejected') {
      dismissed += 1;
      continue;
    }
    const sev = v.severity.trim().toLowerCase();
    if (sev === 'error') uErr += 1;
    else if (sev === 'info') uInfo += 1;
    else uWarn += 1;
  }

  if (!suite.counts && suite.open_violations.length === 0 && suite.violation_counts) {
    uErr = clampCount(suite.violation_counts.error);
    uWarn = clampCount(suite.violation_counts.warning);
    uInfo = clampCount(suite.violation_counts.info);
  }

  let ratchetBreachUnhandled = !ratchetOk;
  if (!ratchetOk && suite.ratchet_resolution) {
    const rs = suite.ratchet_resolution.triage_status;
    if (rs === 'accepted') {
      ratchetBreachUnhandled = false;
      if (!suite.counts) fixing += 1;
      if (suite.ratchet_resolution.task_id) linked.add(suite.ratchet_resolution.task_id);
    } else if (rs === 'deferred') {
      ratchetBreachUnhandled = false;
      if (!suite.counts) snoozed += 1;
    } else if (rs === 'rejected') {
      ratchetBreachUnhandled = false;
      if (!suite.counts) dismissed += 1;
    }
  }

  const sc = suite.counts;
  const counts: FlywheelHealthSuiteCounts = {
    unhandled_errors: sc?.unhandled_errors !== undefined ? clampCount(sc.unhandled_errors) : uErr,
    unhandled_warnings: sc?.unhandled_warnings !== undefined ? clampCount(sc.unhandled_warnings) : uWarn,
    fixing: sc?.fixing !== undefined ? clampCount(sc.fixing) : fixing,
    snoozed: sc?.snoozed !== undefined ? clampCount(sc.snoozed) : snoozed,
    dismissed: sc?.dismissed !== undefined ? clampCount(sc.dismissed) : dismissed,
    baseline_capped: sc?.baseline_capped !== undefined ? clampCount(sc.baseline_capped) : capped,
    over_limit: sc?.over_limit !== undefined ? clampCount(sc.over_limit) : overLimit,
    within_limit: sc?.within_limit !== undefined ? clampCount(sc.within_limit) : withinLimit,
    above_goal: sc?.above_goal !== undefined ? clampCount(sc.above_goal) : aboveGoal,
    at_goal: sc?.at_goal !== undefined ? clampCount(sc.at_goal) : atGoal,
  };
  if (sc) {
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

export function extractTaskRefs(text: string): readonly string[] {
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
    ? typeof v.line === 'number' && Number.isFinite(v.line) && v.line > 0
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
  if (!clean || clean.includes('..') || clean.startsWith('http://') || clean.startsWith('https://')) {
    return null;
  }
  const m = clean.match(/^([A-Za-z0-9_./-]+\.[A-Za-z0-9]+)(?::(\d+))?(?::\d+)?$/);
  if (!m?.[1]) return null;
  const line = m[2] ? Number(m[2]) : null;
  return { file: m[1], line: line && Number.isFinite(line) && line > 0 ? line : null };
}

function formatMetricDelta(metric: FlywheelHealthMetric, history: readonly FlywheelHealthHistoryPoint[]): string | null {
  if (history.length < 2 || !Number.isFinite(metric.value)) return null;
  const sorted = [...history].sort((a, b) => b.ts_ms - a.ts_ms);
  const prev = sorted[1]?.metric_values?.[metric.id];
  if (typeof prev !== 'number' || !Number.isFinite(prev)) return null;
  const diff = metric.value - prev;
  if (Math.abs(diff) < 1e-6) return null;
  const sign = diff > 0 ? '+' : '−';
  const mag = formatNumber(Math.abs(diff), { maxDecimals: Number.isInteger(diff) ? 0 : 1 });
  return `${sign}${mag} vs prev`;
}

/** Compact Band 3b `Project Health` scorecard: 1 keyed compact row per active suite, zero card wall. */
export class FlywheelHealthRenderer {
  private _built = false;
  private _chips: HTMLElement | null = null;
  private _seg: HTMLElement | null = null;
  private _filterBtns = new Map<HealthQuickFilter, HTMLButtonElement>();
  private _runDueBtn: HTMLButtonElement | null = null;
  private _runAllBtn: HTMLButtonElement | null = null;
  private _body: HTMLElement | null = null;
  private _errBar: HTMLElement | null = null;
  private _errText: HTMLElement | null = null;
  private _list: HTMLElement | null = null;
  private _slot: HTMLElement | null = null;
  private _skelPool: HTMLElement[] = [];
  private _empty: HTMLElement | null = null;
  private _emptyCard: HTMLElement | null = null;
  private _emptyActions: HTMLElement | null = null;
  private _passingWrap: HTMLElement | null = null;
  private _passingToggle: HTMLButtonElement | null = null;
  private _passingLabel: HTMLElement | null = null;
  private _passingIcon: HTMLElement | null = null;
  private _passingList: HTMLElement | null = null;
  private _inactiveWrap: HTMLElement | null = null;
  private _inactiveToggle: HTMLButtonElement | null = null;
  private _inactiveLabel: HTMLElement | null = null;
  private _inactiveIcon: HTMLElement | null = null;
  private _inactiveList: HTMLElement | null = null;
  private _rowRefs = new Map<string, SuiteRowRefs>();
  private _inactiveRefs = new Map<string, InactiveRowRefs>();
  private _chipPool: HTMLElement[] = [];
  private _filter: HealthQuickFilter = 'all';
  private _passingOpen = false;
  private _inactiveOpen = false;
  private _armedRunAll = false;
  private _armedArchiveSuiteId: string | null = null;
  private _lastInput: FlywheelHealthRenderInput | null = null;
  private _lastError: string | null = null;
  private _dismissedError: string | null = null;
  private _activeSuiteCount = 0;

  hasArmedAction(): boolean {
    return this._armedRunAll || this._armedArchiveSuiteId !== null;
  }

  private _rerender(): void {
    if (this._lastInput) this.render(this._lastInput);
  }

  private _setFilter(next: HealthQuickFilter): void {
    if (this._filter === next) return;
    this._filter = next;
    this.disarmActions();
    this._rerender();
  }

  private _clearRows(): void {
    this._activeSuiteCount = 0;
    this._rowRefs.clear();
    this._inactiveRefs.clear();
    if (!this._built) return;
    for (const n of [this._chips!, this._list!, this._empty!, this._passingList!, this._inactiveList!]) {
      syncKids(n, []);
    }
    for (const n of [this._list!, this._empty!, this._passingList!, this._passingWrap!, this._inactiveWrap!]) {
      n.hidden = true;
    }
  }

  private _clearSlot(): void {
    syncKids(this._slot!, []);
    this._slot!.hidden = true;
    for (const k of ['loading', 'reserved', 'emptySlots']) setData(this._body!, k, null);
  }

  /** Disarms any pending `inline_double_tap` state (`specs/flywheel.md` §4.3); returns true when disarmed. */
  disarmActions(): boolean {
    if (!this.hasArmedAction()) return false;
    this._armedRunAll = false;
    this._armedArchiveSuiteId = null;
    this._rerender();
    return true;
  }

  closePopovers(): void {
    this.disarmActions();
  }

  /** Clears rendered suite DOM and cached input references on scope switch or sign-out. */
  reset(): void {
    this.disarmActions();
    this._lastInput = null;
    this._lastError = null;
    this._dismissedError = null;
    this._passingOpen = false;
    this._clearRows();
    if (!this._built) return;
    this._clearSlot();
    this._errBar!.hidden = true;
    setTxt(this._errText!, '');
  }

  /** Deep-link helper for `?section=health&focus=suite:<id>` (`specs/flywheel.md` §4.4). */
  focusSuite(suiteId: string): HTMLElement | null {
    const clean = suiteId.trim();
    if (!clean) return null;
    const active = this._rowRefs.get(clean);
    if (active) return active.row;
    const inp = this._lastInput;
    if (!inp?.data) return null;
    const target = inp.data.suites.find((s) => s.suite_id === clean);
    if (!target) return null;
    if (isHealthSuiteActive(target)) {
      let changed = false;
      if (this._filter !== 'all') {
        this._filter = 'all';
        changed = true;
      }
      if (inp.mobileLayout && !this._passingOpen && presentHealthSuite(target).status === 'passing') {
        this._passingOpen = true;
        changed = true;
      }
      if (changed) this.render(inp);
      return this._rowRefs.get(clean)?.row ?? null;
    }
    if (!isHealthSuiteActive(target) && !this._inactiveOpen) {
      this._inactiveOpen = true;
      this.render(inp);
    }
    return this._inactiveRefs.get(clean)?.row ?? null;
  }

  render(inp: FlywheelHealthRenderInput): void {
    this._lastInput = inp;
    const { card, doc, data, unavailable, error } = inp;
    if ((unavailable && !data && !error) || (data && !data.enabled && data.suites.length === 0 && !error)) {
      card.hidden = true;
      this.closePopovers();
      return;
    }
    card.hidden = false;
    if (!this._built) this._build(card, doc);

    if (error !== this._lastError) {
      this._lastError = error;
      this._dismissedError = null;
    }
    const body = this._body!;
    const errBar = this._errBar!;
    const showErr = Boolean(error) && (!data || error !== this._dismissedError);
    if (showErr && error) {
      errBar.hidden = false;
      setData(errBar, 'overlay', data ? 'true' : null);
      setTxt(this._errText!, data ? error : `Project Health unavailable: ${error}`);
    } else {
      errBar.hidden = true;
      setData(errBar, 'overlay', null);
      setTxt(this._errText!, '');
    }

    const busyAll = inp.runningSuite === '__all__' || inp.runningSuite === '__due__';
    const canRun = Boolean(inp.onRunHealth) && !inp.offline && inp.runningSuite === null;
    const isMobile = inp.mobileLayout === true;

    if (!data) {
      this._clearRows();
      const rawExpected = inp.expectedSuiteCount;
      const slots =
        isNum(rawExpected) && rawExpected >= 0
          ? Math.min(MAX_HEALTH_SUITE_SLOTS, Math.floor(rawExpected))
          : DEFAULT_HEALTH_SUITE_SLOTS;
      setData(body, 'emptySlots', slots === 0 ? 'true' : null);
      body.style.setProperty('--_fw-suite-slots', String(slots));
      this._seg!.hidden = isMobile && slots <= MOBILE_FILTER_THRESHOLD && this._filter === 'all';
      if (error) {
        setData(body, 'loading', null);
        setData(body, 'reserved', 'true');
        syncKids(this._slot!, []);
        this._slot!.hidden = true;
      } else {
        setData(body, 'loading', inp.loadingVisible ? 'skeleton' : 'quiet');
        setData(body, 'reserved', null);
        this._slot!.hidden = false;
        if (inp.loadingVisible) {
          const count = Math.max(1, slots);
          const skels: HTMLElement[] = [];
          for (let i = 0; i < count; i++) {
            let row = this._skelPool[i];
            if (!row) {
              row = hEl(doc, 'div', 'fw-health-skel-row');
              const sk = doc.createElement('imp-skeleton');
              sk.className = 'fw-skel';
              sk.setAttribute('variant', 'rect');
              sk.setAttribute('delay', '0');
              row.append(sk);
              this._skelPool.push(row);
            }
            skels.push(row);
          }
          syncKids(this._slot!, skels);
        } else {
          syncKids(this._slot!, []);
        }
      }
      this._runDueBtn!.disabled = !canRun;
      this._runAllBtn!.disabled = !canRun;
      return;
    }

    this._clearSlot();

    const promotedRev = data.live_promoted_rev ?? data.current_promoted_rev ?? inp.fallbackPromotedRev;
    // Reconcile health triage counts identically with dashboard `health_triage_counts` when supplied.
    const triageRaw = data.triage_counts ?? inp.dashboardHealthTriage;
    const ov = summarizeHealthOverview(data.suites, triageRaw, data.open_triage_count);
    this._activeSuiteCount = ov.active.length;

    this._renderSummaryChips(doc, ov);

    for (const [fid, btn] of this._filterBtns) {
      const active = fid === this._filter;
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(btn, 'active', active ? 'true' : null);
    }

    const runDue = this._runDueBtn!;
    runDue.disabled = !canRun || ov.active.length === 0;
    setTxt(runDue, inp.runningSuite === '__due__' ? 'Running…' : 'Run Due');
    runDue.title = inp.offline ? 'Needs connection' : 'Run overdue and path-triggered health suites';

    const runAll = this._runAllBtn!;
    runAll.disabled = !canRun || ov.active.length === 0;
    if (!canRun) this._armedRunAll = false;
    setTxt(
      runAll,
      inp.runningSuite === '__all__'
        ? 'Running…'
        : this._armedRunAll
          ? 'Confirm Run All'
          : 'Run All',
    );
    setData(runAll, 'armed', this._armedRunAll ? 'true' : null);
    runAll.title = inp.offline ? 'Needs connection' : 'Force re-run all active health suites';

    this._seg!.hidden = isMobile && ov.active.length <= MOBILE_FILTER_THRESHOLD && this._filter === 'all';
    const collapsePassing = isMobile && this._filter === 'all';
    const visible = ov.active.filter((s) => matchesQuickFilter(presentHealthSuite(s).status, this._filter));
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
        const refs = this._getOrCreateRow(doc, suite.suite_id);
        this._updateRow(refs, suite, inp, promotedRev, busyAll);
        return refs.row;
      });
    const nextRows = mapRows(primarySuites);
    syncKids(this._list!, nextRows);
    this._list!.hidden = nextRows.length === 0;

    const passWrap = this._passingWrap!;
    const passList = this._passingList!;
    const hasFolded = foldedPassing.length > 0;
    passWrap.hidden = !hasFolded;
    passList.hidden = !(hasFolded && this._passingOpen);
    if (hasFolded) {
      setTxt(
        this._passingLabel!,
        primarySuites.length === 0
          ? `All ${foldedPassing.length} suites passing`
          : `Passing suites (${foldedPassing.length})`,
      );
      this._passingToggle!.setAttribute('aria-expanded', String(this._passingOpen));
      this._passingIcon!.setAttribute('name', this._passingOpen ? 'chevron-down' : 'chevron-right');
    }
    syncKids(passList, hasFolded && this._passingOpen ? mapRows(foldedPassing) : []);

    for (const sid of [...this._rowRefs.keys()]) {
      if (!seen.has(sid)) this._rowRefs.delete(sid);
    }

    if (nextRows.length === 0 && foldedPassing.length === 0) {
      const isFiltered = this._filter !== 'all';
      const label = QUICK_FILTERS.find((f) => f.id === this._filter)?.label ?? this._filter;
      let sc = this._emptyCard;
      if (!sc) {
        sc = doc.createElement('imp-state-card');
        this._emptyCard = sc;
      }
      sc.setAttribute('kind', 'empty');
      setData(sc, 'filtered', isFiltered ? 'true' : 'false');
      sc.title = isFiltered ? 'No matching health suites' : 'No active health suites';
      sc.setAttribute(
        'description',
        isFiltered ? `No suites matching "${label}".` : 'No active health suites configured.',
      );
      if (isFiltered) {
        let acts = this._emptyActions;
        if (!acts) {
          acts = hEl(doc, 'div');
          acts.dataset['slot'] = 'actions';
          const clearBtn = hBtn(doc, 'fw-btn', 'Clear filter');
          clearBtn.dataset['healthAction'] = 'clear-filter';
          clearBtn.dataset['action'] = 'clear-filter';
          clearBtn.addEventListener('click', () => this._setFilter('all'));
          acts.append(clearBtn);
          this._emptyActions = acts;
        }
        if (acts.parentElement !== sc) sc.append(acts);
      } else if (this._emptyActions?.parentElement === sc) {
        this._emptyActions.remove();
      }
      syncKids(this._empty!, [sc]);
      this._empty!.hidden = false;
    } else {
      syncKids(this._empty!, []);
      this._empty!.hidden = true;
    }

    this._renderInactive(doc, ov, inp, busyAll);
  }

  private _build(card: HTMLElement, doc: Document): void {
    defineSkeleton();
    defineStateCard();
    this._built = true;
    card.classList.add('fw-health-card');
    card.dataset['band'] = 'health';

    const head = hEl(doc, 'div', 'fw-health-head');
    const title = hEl(doc, 'h2', 'fw-section-title', 'Project Health');
    const chips = hEl(doc, 'div', 'fw-health-chips');

    const ctrls = hEl(doc, 'div', 'fw-health-controls');
    const seg = hEl(doc, 'div', 'fw-seg');
    seg.setAttribute('role', 'group');
    seg.setAttribute('aria-label', 'Filter health suites');
    for (const f of QUICK_FILTERS) {
      const b = hBtn(doc, 'fw-seg-btn', f.label);
      b.dataset['healthFilter'] = f.id;
      b.addEventListener('click', () => this._setFilter(f.id));
      this._filterBtns.set(f.id, b);
      seg.append(b);
    }

    const runDue = hBtn(doc, 'fw-btn', 'Run Due');
    runDue.dataset['healthAction'] = 'run-due';
    runDue.addEventListener('click', () => {
      this._armedRunAll = false;
      this._lastInput?.onRunHealth?.({ onlyDue: true });
    });

    const runAll = hBtn(doc, 'fw-btn', 'Run All');
    runAll.dataset['healthAction'] = 'run-all';
    runAll.addEventListener('click', (ev) => {
      const cur = this._lastInput;
      if (!cur?.onRunHealth || cur.offline) return;
      if (this._activeSuiteCount > RUN_ALL_CONFIRM_THRESHOLD && !this._armedRunAll) {
        if (!ev.isTrusted) return;
        this._armedRunAll = true;
        this.render(cur);
        return;
      }
      if (this._activeSuiteCount > RUN_ALL_CONFIRM_THRESHOLD && !ev.isTrusted) return;
      this._armedRunAll = false;
      cur.onRunHealth({ force: true });
    });

    ctrls.append(seg, runDue, runAll);
    head.append(title, chips, ctrls);

    const body = hEl(doc, 'div', 'fw-health-body');

    const errBar = hEl(doc, 'div', 'fw-inline-notice fw-health-notice');
    errBar.dataset['tone'] = 'warn';
    errBar.setAttribute('role', 'status');
    errBar.hidden = true;
    const errText = hEl(doc, 'span', 'fw-notice-text');
    const errDismiss = hBtn(doc, 'fw-icon-btn fw-notice-dismiss');
    errDismiss.dataset['healthAction'] = 'dismiss-error';
    errDismiss.setAttribute('aria-label', 'Dismiss health notice');
    errDismiss.append(hIcon(doc, 'x'));
    errDismiss.addEventListener('click', () => {
      if (!this._lastInput?.error || !this._lastInput.data) return;
      this._dismissedError = this._lastInput.error;
      this.render(this._lastInput);
    });
    errBar.append(errText, errDismiss);

    const list = hEl(doc, 'div', 'fw-suite-list');
    list.setAttribute('role', 'list');
    const slot = hEl(doc, 'div', 'fw-health-slot fw-skel-wrap');
    slot.setAttribute('aria-hidden', 'true');
    slot.hidden = true;
    const empty = hEl(doc, 'div', 'fw-empty-slot');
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
        this._rerender();
      });
      const items = hEl(doc, 'div', listCls);
      wrap.hidden = items.hidden = true;
      wrap.append(toggle, items);
      return [wrap, toggle, icon, label, items] as const;
    };
    const [passingWrap, passingToggle, passingIcon, passingLabel, passingList] = mkFold(
      'passing',
      'fw-suite-list fw-passing-list',
      () => { this._passingOpen = !this._passingOpen; },
    );
    passingList.setAttribute('role', 'list');
    const [inactiveWrap, inactiveToggle, inactiveIcon, inactiveLabel, inactiveList] = mkFold(
      'inactive',
      'fw-inactive-list',
      () => { this._inactiveOpen = !this._inactiveOpen; },
    );

    this._chips = chips;
    this._seg = seg;
    this._runDueBtn = runDue;
    this._runAllBtn = runAll;
    this._body = body;
    this._errBar = errBar;
    this._errText = errText;
    this._list = list;
    this._slot = slot;
    this._empty = empty;
    this._passingWrap = passingWrap;
    this._passingToggle = passingToggle;
    this._passingIcon = passingIcon;
    this._passingLabel = passingLabel;
    this._passingList = passingList;
    this._inactiveWrap = inactiveWrap;
    this._inactiveToggle = inactiveToggle;
    this._inactiveIcon = inactiveIcon;
    this._inactiveLabel = inactiveLabel;
    this._inactiveList = inactiveList;

    body.append(list, slot, empty, passingWrap, inactiveWrap, errBar);
    card.replaceChildren(head, body);
  }

  private _renderSummaryChips(doc: Document, ov: HealthOverviewSummary): void {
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
      const chip = (this._chipPool[nodes.length] ??= hChip(doc, ''));
      chip.dataset['tone'] = tone;
      setTxt(chip, `${n} ${label}`);
      nodes.push(chip);
    }
    syncKids(this._chips!, nodes);
  }

  private _getOrCreateRow(doc: Document, suiteId: string): SuiteRowRefs {
    const hit = this._rowRefs.get(suiteId);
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
      this._lastInput?.onSelectSuite?.(refs.suiteId, refs.title);
    });
    title.addEventListener('click', () => {
      this._lastInput?.onSelectSuite?.(refs.suiteId, refs.title);
    });
    triageBtn.addEventListener('click', () => {
      this._lastInput?.onSelectSuite?.(refs.suiteId, refs.triageBtn);
    });
    taskBtn.addEventListener('click', () => {
      if (refs.taskId) {
        this._lastInput?.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(refs.taskId)}`);
      }
    });
    runBtn.addEventListener('click', () => {
      this._lastInput?.onRunHealth?.({ suiteId: refs.suiteId });
    });

    this._rowRefs.set(suiteId, refs);
    return refs;
  }

  private _updateRow(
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

  private _renderInactive(
    doc: Document,
    ov: HealthOverviewSummary,
    inp: FlywheelHealthRenderInput,
    busyAll: boolean,
  ): void {
    const wrap = this._inactiveWrap!;
    if (ov.inactive.length === 0) {
      this._armedArchiveSuiteId = null;
      wrap.hidden = true;
      return;
    }
    wrap.hidden = false;
    setTxt(this._inactiveLabel!, `Inactive suites (${ov.inactive.length})`);
    this._inactiveToggle!.setAttribute('aria-expanded', this._inactiveOpen ? 'true' : 'false');
    this._inactiveIcon!.setAttribute('name', this._inactiveOpen ? 'chevron-down' : 'chevron-right');
    const list = this._inactiveList!;
    list.hidden = !this._inactiveOpen;
    if (!this._inactiveOpen) {
      this._armedArchiveSuiteId = null;
      return;
    }

    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const s of ov.inactive) {
      seen.add(s.suite_id);
      let refs = this._inactiveRefs.get(s.suite_id);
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
          this._lastInput?.onSelectSuite?.(created.suiteId, created.title);
        });
        actionBtn.addEventListener('click', (ev) => {
          const cur = this._lastInput;
          if (!cur || cur.offline) return;
          if (created.retired) {
            if (!cur.onArchiveSuite || !ev.isTrusted) return;
            if (this._armedArchiveSuiteId !== created.suiteId) {
              this._armedArchiveSuiteId = created.suiteId;
              this.render(cur);
              return;
            }
            this._armedArchiveSuiteId = null;
            cur.onArchiveSuite(created.suiteId);
          } else {
            this._armedArchiveSuiteId = null;
            cur.onRunHealth?.({ suiteId: created.suiteId, force: true });
          }
        });
        row.append(state, title, meta, actionBtn);
        this._inactiveRefs.set(s.suite_id, created);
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
        const armed = !busy && !inp.offline && this._armedArchiveSuiteId === s.suite_id;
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
      refs.actionBtn.title = inp.offline ? 'Needs connection' : '';
      setData(refs.actionBtn, 'offlineReason', inp.offline ? 'Needs connection' : null);
      nodes.push(refs.row);
    }
    if (this._armedArchiveSuiteId && !seen.has(this._armedArchiveSuiteId)) {
      this._armedArchiveSuiteId = null;
    }
    for (const sid of [...this._inactiveRefs.keys()]) {
      if (!seen.has(sid)) this._inactiveRefs.delete(sid);
    }
    syncKids(list, nodes);
  }
}

/** Renders the inline dry-run `sync_dag_edges` diff card and apply action. */
export function renderInlineDagPreview(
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
    const count = dag.proposedEdges.length;
    const applyBtn = hBtn(
      doc,
      'fw-btn fw-btn-primary',
      applying ? 'Applying…' : `Apply ${count} ${count === 1 ? 'edge' : 'edges'}`,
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
export function renderSuiteDrawerContent(inp: FlywheelSuiteDrawerInput): void {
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
        const hasBar = bound !== null && Number.isFinite(m.value) && m.value >= 0;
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
        if (Number.isFinite(run.duration_ms) && run.duration_ms >= 0) metaParts.push(formatDuration(run.duration_ms));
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
