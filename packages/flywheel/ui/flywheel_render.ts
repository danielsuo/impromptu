import '@imp/components/drawer';
import '@imp/components/popover';
import '@imp/components/sheet';
import { escapeApprovalText, formatDuration, formatNumber, isSafeUrl } from '@imp/core/format';
import { withHydrating } from '@imp/core/motion';
import { signal } from '@imp/core/reactive';
import { resolveCommitBadge } from '@imp/core/state';
import { defineBadge } from '@imp/components/badge';
import type { ImpBadge } from '@imp/components/badge';
import { setDecisionLine } from '@imp/components/decision_card';
import type { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import { defineSelect } from '@imp/components/select';
import type { ImpSelect } from '@imp/components/select';
import { hasPageSearchHost, isPlainEscape, recoverFilterFocus, registerPageSearch, sanitizeNodeSearchTag, splitSearchTagTokens } from '@imp/components/omnibox_search';
import type { PageSearchItem, PageSearchTag } from '@imp/components/omnibox_search';
import type { ImpPopover } from '@imp/components/popover';
import { createStableScrollBody } from '@imp/components/scroll_helpers';
import type { StableScrollBodyHandle } from '@imp/components/scroll_helpers';
import { type StickySectionsHandle, anchorCollapsedStickyHeader, attachStickySections } from '@imp/components/section';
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

// packages/flywheel/ui/flywheel_render.ts — Unified pure synchronous, dirty-gated, keyed DOM
// renderer for Flywheel page, Project Health scorecard, Suite drawer, and Glance summary.
// Enforced by `tools/verify/doctor.sh` (`*_f.ts`): zero network/storage I/O, zero raw-HTML wipes,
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

export interface FlywheelLinkedOpenTask {
  readonly id: string;
  readonly title?: string | null;
  readonly status?: string | null;
  readonly priority?: number | null;
  readonly owner?: string | null;
  readonly change_ref?: string | null;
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
  readonly linked_task_ids?: readonly string[];
  readonly linked_open_tasks?: readonly FlywheelLinkedOpenTask[];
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
  readonly retired?: boolean;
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
  readonly linked_task_ids?: readonly string[];
  readonly linked_open_tasks?: readonly FlywheelLinkedOpenTask[];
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
  readonly include_retired?: boolean;
  readonly retired_count?: number;
  readonly retired_suite_ids?: readonly string[];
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
  readonly detail: string | null;
  readonly location: string | null;
  readonly baselineCapped: boolean;
  readonly taskRefs: readonly string[];
  readonly linkedOpenTasks: readonly FlywheelLinkedOpenTask[];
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
  readonly includeRetired?: boolean;
  readonly retiredLoading?: boolean;
  readonly loadingVisible?: boolean;
  readonly expectedSuiteCount?: number | null;
  readonly fallbackPromotedRev: number | null;
  readonly activeSuiteId?: string | null;
  readonly mobileLayout?: boolean;
  readonly onRunHealth: ((opts: { suiteId?: string; onlyDue?: boolean; force?: boolean }) => void) | null;
  readonly onLoadFullHealth: (() => void) | null;
  readonly onToggleIncludeRetired?: ((include: boolean) => void) | null;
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

/** Formats raw `store.db` / `store.db:<scope>` (and path-prefixed) labels as `Store` / `Store · <scope>`. */
export function formatFlywheelStoreLabel(raw: string): string {
  if (!raw.includes('store.db')) return raw;
  return raw.replace(
    /(^|[^A-Za-z0-9_./~-])(?:(?:[A-Za-z][A-Za-z0-9+.-]*:\/\/)?[A-Za-z0-9_./~-]*\/)?store\.db(?![A-Za-z0-9_-]|\.[A-Za-z0-9])(?::([A-Za-z0-9_./-]+))?/g,
    (_m, pfx: string, scope: string | undefined) => pfx + (scope ? `Store · ${scope}` : 'Store'),
  );
}

function isHealthSuiteConfigured(suite: Pick<FlywheelHealthSuite, 'configured' | 'retired'>): boolean {
  return suite.configured !== false && suite.retired !== true;
}

function isHealthSuiteActive(
  suite: Pick<FlywheelHealthSuite, 'enabled' | 'configured' | 'retired'>,
): boolean {
  return isHealthSuiteConfigured(suite) && suite.enabled !== false;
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
  const setC = <K extends keyof FlywheelHealthSuiteCounts>(k: K, v: unknown) => { counts[k] = clampCount(v); };
  if (!sc && suite.open_violations.length === 0 && suite.violation_counts) {
    setC('unhandled_errors', suite.violation_counts.error);
    setC('unhandled_warnings', suite.violation_counts.warning);
    uInfo = clampCount(suite.violation_counts.info);
  }
  const ratchetBreachUnhandled = !ratchetOk && !tallyRes(suite.ratchet_resolution, !sc);
  if (sc) {
    for (const k of Object.keys(counts) as Array<keyof FlywheelHealthSuiteCounts>) if (sc[k] !== undefined) setC(k, sc[k]);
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

/** Escapes control, bidi, and invisible format characters while preserving `\n` line breaks. */
export function escapeFwTriageText(raw: string): string {
  return raw.split('\n').map(escapeApprovalText).join('\n');
}

function extractTaskRefs(text: string): readonly string[] {
  const out: string[] = [];
  for (const m of text.matchAll(TASK_REF_RE)) {
    const id = m[0].toLowerCase();
    if (!out.includes(id)) out.push(id);
  }
  return out;
}

function collectLinkedOpenTasks(
  rows: readonly FlywheelLinkedOpenTask[] | undefined,
  ids: readonly string[] | undefined,
): readonly FlywheelLinkedOpenTask[] {
  const out: FlywheelLinkedOpenTask[] = [];
  const seen = new Set<string>();
  for (const r of rows ?? []) {
    const id = (r?.id ?? '').trim();
    if (!id || id.includes('..') || !FOCUS_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    const title = r.title ? formatFlywheelStoreLabel(r.title.trim()) : null;
    out.push({ ...r, id, title });
  }
  for (const raw of ids ?? []) {
    const id = (raw ?? '').trim();
    if (!id || id.includes('..') || !FOCUS_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    out.push({ id });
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
  const summary = formatFlywheelStoreLabel(
    ((v.summary ?? v.title ?? '').replace(/\s+/g, ' ').trim()) || gateId || v.fingerprint,
  );
  const rawDetail = formatFlywheelStoreLabel((v.detail ?? '').trim());
  const detail = rawDetail && rawDetail.replace(/\s+/g, ' ').trim() !== summary ? rawDetail : null;
  const path = formatFlywheelStoreLabel((v.path ?? '').trim());
  const location = path
    ? isNum(v.line) && v.line > 0
      ? `${path}:${Math.floor(v.line)}`
      : path
    : null;
  const linkedOpenTasks = collectLinkedOpenTasks(v.linked_open_tasks, v.linked_task_ids);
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
    detail,
    location,
    baselineCapped,
    taskRefs: [...refs],
    linkedOpenTasks,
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
function markFwSticky(sec: HTMLElement, head: HTMLElement, open = true): void {
  sec.dataset['impStickySection'] = head.dataset['impStickyHead'] = '1';
  head.classList.add('imp-section-sticky-head');
  head.dataset['impStickyCollapsed'] = open ? 'false' : 'true';
}

function mkFwStickyHead(doc: Document, sec: HTMLElement, cls: string, text: string): HTMLElement {
  const h = el(doc, 'h3', cls, text);
  markFwSticky(sec, h, true);
  sec.append(h);
  return h;
}

function setFwStickyOpen(head: HTMLElement, open: boolean): void {
  const e = String(open), c = String(!open);
  if (head.getAttribute('aria-expanded') !== e) head.setAttribute('aria-expanded', e);
  if (head.dataset['impStickyCollapsed'] !== c) head.dataset['impStickyCollapsed'] = c;
}

function collapseFwSticky(head: HTMLElement): void {
  const a = anchorCollapsedStickyHeader(head);
  if (head.ownerDocument.activeElement === head) head.focus({ preventScroll: a });
}

class FlywheelHealthRenderer {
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
  declare private _rtBtn: HTMLButtonElement | undefined;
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
    for (const n of [this._aM!, this._ai!, this._aD!, this._be!, this._aW!, this._rtBtn!]) {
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
      setData(card, 'loadingMulti', !error && isMobile && slots >= 2 ? 'true' : null);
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

    setData(card, 'loadingMulti', null);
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
      setFwStickyOpen(this._de!, this._P);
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
    markFwSticky(card, head, true);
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

    const mkFold = (kind: string, listCls: string, flip: () => void, isOpen: () => boolean) => {
      const wrap = hEl(doc, 'div', `fw-${kind}-wrap`);
      const toggle = hBtn(doc, 'fw-disclosure-btn');
      toggle.dataset['healthAction'] = `toggle-${kind}`;
      toggle.setAttribute('aria-expanded', 'false');
      markFwSticky(wrap, toggle, false);
      const icon = hIcon(doc, 'chevron-right');
      const label = hEl(doc, 'span', 'fw-disclosure-label');
      toggle.append(icon, label);
      toggle.addEventListener('click', () => {
        const wasOpen = isOpen();
        if (wasOpen) collapseFwSticky(toggle);
        flip();
        this._bT();
        toggle.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: !wasOpen } }));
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
      () => this._P,
    );
    this._aD.setAttribute('role', 'list');
    [this._aW, this._cC, this._dc, this._cT, this._bE] = mkFold(
      'inactive',
      'fw-inactive-list',
      () => { this._ab = !this._ab; },
      () => this._ab,
    );

    const rtBtn = (this._rtBtn = hBtn(doc, 'fw-disclosure-btn fw-retired-toggle'));
    rtBtn.dataset['healthAction'] = 'toggle-retired';
    rtBtn.setAttribute('aria-pressed', 'false');
    rtBtn.hidden = true;
    rtBtn.addEventListener('click', () => {
      const cur = this._n;
      if (!cur || cur.retiredLoading) return;
      const next = !(cur.includeRetired === true);
      if (next) this._ab = true;
      else this._w = null;
      cur.onToggleIncludeRetired?.(next);
    });
    body.append(list, slot, empty, this._be, this._aW, rtBtn, errBar);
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

    refs.taskId = pres.linkedTasks[0] ?? collectLinkedOpenTasks(suite.linked_open_tasks, suite.linked_task_ids)[0]?.id ?? '';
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
    const showRetired = inp.includeRetired === true;
    const totalRetired = Math.max(clampCount(inp.data?.retired_count), ov.retiredCount);
    const rtBtn = this._rtBtn!;
    const canToggleRetired = Boolean(inp.onToggleIncludeRetired) && (totalRetired > 0 || showRetired);
    rtBtn.hidden = !canToggleRetired;
    if (canToggleRetired) {
      rtBtn.setAttribute('aria-pressed', showRetired ? 'true' : 'false');
      rtBtn.disabled = inp.retiredLoading === true;
      setTxt(
        rtBtn,
        inp.retiredLoading
          ? 'Loading retired suites…'
          : showRetired
            ? `Hide retired (${totalRetired})`
            : `Show retired (${totalRetired})`,
      );
    }
    const visInactive = showRetired
      ? ov.inactive
      : ov.inactive.filter((s) => isHealthSuiteConfigured(s));
    const wrap = this._aW!;
    if (visInactive.length === 0) {
      this._w = null;
      wrap.hidden = true;
      return;
    }
    wrap.hidden = false;
    setTxt(this._cT!, `Inactive suites (${visInactive.length})`);
    setFwStickyOpen(this._cC!, this._ab);
    this._dc!.setAttribute('name', this._ab ? 'chevron-down' : 'chevron-right');
    const list = this._bE!;
    list.hidden = !this._ab;
    if (!this._ab) {
      this._w = null;
      return;
    }

    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const s of visInactive) {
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

function buildLinkedTaskButton(
  doc: Document,
  t: FlywheelLinkedOpenTask,
  action: string,
  onSelectTask: (taskId: string, opener?: HTMLElement | null) => void,
): HTMLButtonElement {
  const shortId = formatCompactTaskId(t.id);
  const title = (t.title ?? '').trim();
  const status = (t.status ?? '').trim();
  const btn = hBtn(doc, 'fw-link-chip fw-linked-task-btn', title ? `${shortId} · ${title}` : shortId);
  btn.dataset['findingAction'] = action;
  btn.dataset['taskId'] = t.id;
  if (status) btn.dataset['taskStatus'] = status;
  const tipParts = [t.id, status ? status.replace(/_/g, ' ') : '', title].filter(Boolean);
  btn.title = tipParts.join(' · ');
  btn.addEventListener('click', () => onSelectTask(t.id, btn));
  return btn;
}

function appendBoundSuiteActions(
  doc: Document,
  bar: HTMLElement,
  res: FlywheelFindingResolution,
  inp: FlywheelSuiteDrawerInput,
  hasLinkedOpen = false,
): void {
  const busy = inp.busyKey === `triage:${res.binding_id}`;
  const onlineDisabled = !inp.onTriageFinding || inp.offline || busy;
  const canQueue = inp.offline && inp.canQueueOfflineTriage === true;
  const twoWayDisabled = !inp.onTriageFinding || (inp.offline && !canQueue) || busy;
  if (res.triage_status === 'pending') {
    for (const [act, lbl, primary] of FINDING_TRIAGE_ACTIONS) {
      const b = hBtn(doc, primary && !hasLinkedOpen ? 'fw-btn fw-btn-tonal' : 'fw-btn', lbl);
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
  if (pv.detail) {
    const fDetail = hEl(doc, 'div', 'fw-finding-detail');
    fDetail.dataset['part'] = 'finding-detail';
    if (setDecisionLine(doc, fDetail, null, pv.detail)) fMain.append(fDetail);
  }

  const linkedIds = new Set(pv.linkedOpenTasks.map((t) => t.id));
  if (pv.linkedOpenTasks.length > 0) {
    const linkedBar = hEl(doc, 'div', 'fw-finding-linked');
    linkedBar.dataset['part'] = 'linked-open-tasks';
    linkedBar.append(
      hEl(doc, 'span', 'fw-finding-linked-label', plural(pv.linkedOpenTasks.length, 'open task')),
    );
    for (const t of pv.linkedOpenTasks) {
      linkedBar.append(buildLinkedTaskButton(doc, t, 'open-linked-task', inp.onSelectTask));
    }
    fMain.append(linkedBar);
  }

  const extraRefs = pv.taskRefs.filter((tid) => !linkedIds.has(tid));
  if (parsedLoc || extraRefs.length > 0) {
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
    for (const tid of extraRefs) {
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
  const hasLinkedOpen = pv.linkedOpenTasks.length > 0;
  if (pv.resolution) {
    appendBoundSuiteActions(doc, fActs, pv.resolution, inp, hasLinkedOpen);
  } else if (!baselineTag && pv.severity !== 'info') {
    // Unbound finding -> atomic `POST /api/flywheel/health/findings` (`M2.1`).
    const busy = inp.busyKey === `finding:${suite.suite_id}:${v.fingerprint}`;
    const disabled = !inp.onTriageFinding || inp.offline || busy;
    for (const [act, lbl, primary] of FINDING_TRIAGE_ACTIONS) {
      const b = hBtn(doc, primary && !hasLinkedOpen ? 'fw-btn fw-btn-tonal' : 'fw-btn', lbl);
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
    const suiteLinked = collectLinkedOpenTasks(suite.linked_open_tasks, suite.linked_task_ids);
    if (suiteLinked.length > 0) {
      const sBar = hEl(doc, 'div', 'fw-finding-linked fw-suite-linked');
      sBar.dataset['part'] = 'suite-linked-open-tasks';
      sBar.append(hEl(doc, 'span', 'fw-finding-linked-label', plural(suiteLinked.length, 'open task')));
      for (const t of suiteLinked) {
        sBar.append(buildLinkedTaskButton(doc, t, 'open-linked-task', inp.onSelectTask));
      }
      panel.append(sBar);
    }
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
      markFwSticky(disc, toggle, inp.baselineOpen);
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
        if (inp.baselineOpen) collapseFwSticky(toggle);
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

  const sec = hEl(doc, 'div', 'fw-suite-sec');
  const head = hEl(doc, 'div', 'fw-suite-head');
  head.dataset['impStickyLabel'] = desc.title;
  head.append(metaStrip, subLine);
  if (actRow.childElementCount > 0) head.append(actRow);
  markFwSticky(sec, head, true);
  sec.append(head);
  const lastErr = (suite.last_error ?? '').trim();
  if (lastErr && inp.tab !== 'findings') {
    const notice = hEl(doc, 'div', 'fw-inline-notice', lastErr);
    notice.dataset['tone'] = 'warn';
    sec.append(notice);
  }
  sec.append(tablist, panel);
  body.replaceChildren(sec);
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
/** Default reversible snooze duration (24 h) for mobile swipe-to-snooze and quick Snooze CTA. */
export const FLYWHEEL_MOBILE_SNOOZE_MS = 24 * 3_600_000;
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
export type FlywheelSectionId = '' | 'sources' | 'health';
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
  { tag: 'triage', description: 'Findings and suites needing triage', icon: 'inbox', alwaysShow: true },
  { tag: 'source', description: 'Configured intake sources', icon: 'link', alwaysShow: true },
  { tag: 'executor', description: 'Configured execution backends', icon: 'bot', alwaysShow: true },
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

export type FlywheelDecisionKind = 'question' | 'choice' | 'approval' | 'escalation';

export interface FlywheelAttentionDecision {
  readonly id: string;
  readonly kind: FlywheelDecisionKind;
  readonly question: string;
  readonly why_blocked?: string | null;
  readonly options: readonly string[];
  readonly recommendation?: string | null;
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
  readonly kind_label?: string | null;
  readonly blocks_landing?: boolean | null;
  readonly why_it_matters?: string | null;
  readonly recommendation?: string | null;
  readonly why_recommended?: string | null;
  readonly downsides?: string | null;
  readonly source_label?: string | null;
  readonly blocker_kind?: string | null;
  readonly raw_status?: string | null;
  readonly task_version?: number | null;
  readonly thread_id?: string | null;
  readonly decision?: FlywheelAttentionDecision | null;
}

export type FlywheelTaskActionRequest =
  | { readonly action: 'nudge'; readonly taskId: string; readonly title?: string }
  | {
      readonly action: 'snooze';
      readonly taskId: string;
      readonly untilMs: number;
      readonly expectedVersion?: number | null;
      readonly title?: string;
    }
  | {
      readonly action: 'unblock';
      readonly taskId: string;
      readonly priorStatus?: string | null;
      readonly expectedVersion?: number | null;
      readonly title?: string;
    }
  | {
      readonly action: 'decide';
      readonly taskId: string;
      readonly decisionId: string;
      readonly decisionKind?: FlywheelDecisionKind | null;
      readonly answer: string;
      readonly expectedVersion?: number | null;
      readonly title?: string;
      readonly confirmed?: boolean;
    };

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

/** One bounded finding entry inside {@link FlywheelTriageContext}. */
export interface FlywheelTriageFinding {
  readonly summary: string;
  readonly location?: string | null;
  readonly detail?: string | null;
}

/** Structured decision context projected from `GET /api/flywheel/triage` `context`. */
export interface FlywheelTriageContext {
  readonly headline: string | null;
  readonly summary: string | null;
  readonly whyItMatters: string | null;
  readonly recommendation: string | null;
  readonly downsides: string | null;
  readonly caveat: string | null;
  readonly detail: string | null;
  readonly scopeLabel: string | null;
  readonly findingCount: number | null;
  readonly findings: readonly FlywheelTriageFinding[];
  readonly relatedTaskIds: readonly string[];
  readonly acceptHint: string | null;
}

/** Structured provenance linking a `feature_map` triage binding back to its manifest entry. */
export interface FlywheelFeatureMapRef {
  readonly featureId: string;
  readonly surface: string | null;
  readonly gapKind: string | null;
  readonly status: string | null;
  readonly tier: string | null;
  readonly category: string | null;
  readonly manifestRef: string | null;
  readonly paths: readonly string[];
  readonly stalePaths: readonly string[];
  readonly missingLayers: readonly string[];
  readonly route: string | null;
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
  readonly rawItemKind?: string | null;
  readonly sourceId?: string | null;
  readonly trusted?: boolean;
  readonly context?: FlywheelTriageContext | null;
  readonly featureMap?: FlywheelFeatureMapRef | null;
}

export interface FlywheelViewCallbacks {
  readonly onSelectWindow?: (windowId: FlywheelWindowId) => void;
  readonly onSelectExecutor?: (executor: string) => void;
  readonly onSelectSource?: (source: string) => void;
  readonly onResetFilters?: () => void;
  readonly onRefresh?: () => void;
  readonly onControl?: (req: FlywheelControlRequest) => void;
  readonly onTaskAction?: (req: FlywheelTaskActionRequest) => void;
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
  readonly onToggleIncludeRetired?: (include: boolean) => void;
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
  readonly healthIncludeRetired?: boolean;
  readonly healthRetiredLoading?: boolean;
  readonly resolvedTriage?: readonly FlywheelResolvedTriageItem[] | null;
  readonly resolvedTriageLoading?: boolean;
  readonly dagPreview?: FlywheelDagPreview | null;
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

/** Normalizes colon-joined source labels like `Health:runtime Efficiency` while preserving `::` and URLs. */
export function formatFlywheelSourceLabel(label: string): string {
  const clean = formatFlywheelStoreLabel(label.trim());
  if (!clean || clean.includes('::')) return clean;
  if (clean.toLowerCase() === 'feature_map') return 'Feature Map';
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
  sources: 'Sources & Executors',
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

export interface FlywheelHealthHeadline {
  readonly state: 'blocking' | 'attention' | 'working' | 'healthy';
  readonly tone: 'danger' | 'warn' | 'accent' | 'ok';
  readonly headline: string;
  readonly mobileLabel: string;
}

/** Summarizes Project Health and circuit-breaker state for the Health header without duplicating Brief/Tasks queues. */
export function formatFlywheelHealthHeadline(
  data: FlywheelDashboardData,
  health: FlywheelHealthData | null | undefined,
): FlywheelHealthHeadline {
  const cb = data.lane_health?.circuit_breaker;
  if (cb?.circuit_open) {
    return { state: 'blocking', tone: 'danger', headline: 'Circuit breaker open', mobileLabel: 'Breaker open' };
  }
  if (cb?.external_pause_active) {
    return { state: 'attention', tone: 'warn', headline: 'Dispatch paused', mobileLabel: 'Paused' };
  }
  if (health) {
    const ov = summarizeHealthOverview(health.suites, health.triage_counts ?? data.health_triage_counts, health.open_triage_count);
    const total = ov.active.length;
    if (total > 0) {
      const ratio = `${ov.passingCount}/${total} suites passing`;
      if (ov.blockingCount > 0) {
        return {
          state: 'blocking',
          tone: 'danger',
          headline: `${ov.blockingCount} blocking · ${ratio}`,
          mobileLabel: `${ov.blockingCount} blocking`,
        };
      }
      const warnParts: string[] = [];
      if (ov.errorCount > 0) warnParts.push(plural(ov.errorCount, 'check error'));
      if (ov.needsTriageCount > 0) warnParts.push(`${ov.needsTriageCount} needs triage`);
      if (warnParts.length > 0) {
        const n = ov.errorCount + ov.needsTriageCount;
        return {
          state: 'attention',
          tone: 'warn',
          headline: `${warnParts.join(' · ')} · ${ratio}`,
          mobileLabel: `${n} to review`,
        };
      }
      if (ov.fixingCount > 0) {
        return {
          state: 'working',
          tone: 'accent',
          headline: `${ratio} · ${ov.fixingCount} fixing`,
          mobileLabel: `${ov.passingCount}/${total} passing`,
        };
      }
      return { state: 'healthy', tone: 'ok', headline: `Healthy · ${ratio}`, mobileLabel: 'Healthy' };
    }
  }
  return { state: 'healthy', tone: 'ok', headline: 'Project Health', mobileLabel: 'Health' };
}

export const FLYWHEEL_PIPELINE_MOVED_MSG =
  'Pipeline moved to Tasks. Enable the Tasks page to view pipeline stages, lanes, items, and trends.' as const;

export const FLYWHEEL_TASK_MOVED_MSG =
  'Task details moved to Tasks. Enable the Tasks page to inspect this task.' as const;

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

/** True iff `raw` identifies the canonical `feature_map` intake source. */
export function isFeatureMapSourceId(raw: string | null | undefined): boolean {
  const lc = (raw ?? '').trim().toLowerCase();
  return lc === 'feature_map' || lc.startsWith('feature_map:');
}

/** Validates a safe same-origin relative route (e.g. `/?view=diff` or `/pair`) from a Feature Map entry. */
export function sanitizeFeatureMapRoute(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const s = raw.trim();
  if (!s.startsWith('/') || s.startsWith('//') || s.includes('\\') || /[\s\u0000-\u001f\u007f]/.test(s)) return null;
  const pathPart = s.split(/[?#]/, 1)[0] ?? '';
  if (pathPart.split('/').includes('..')) return null;
  return s;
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
    case 'feature_map':
      return 'feature map';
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
    const triage = (cs.triage ?? live?.triage ?? (kind === 'self' || kind === 'feature_map' ? 'manual' : '')).trim().toLowerCase();
    const executor = (cs.executor ?? live?.executor ?? '').trim() || (defaultExec ? defaultExec.id : '');
    const execLc = executor.toLowerCase();
    const executorLabel = executor ? (execLabelById.get(execLc) ?? liveExecById.get(execLc)?.label ?? executor) : '—';
    const enabled = cs.enabled !== undefined ? cs.enabled !== false : live?.enabled !== false;
    const stackLayer = (cs.stack_layer ?? live?.stack_layer ?? '').trim() || null;
    const shadowedLayers = cleanShadowedLayers(cs.shadowed_layers ?? live?.shadowed_layers);
    const filterId = kind === 'self' ? 'self' : kind === 'feature_map' ? 'feature_map' : lc;
    const draft = { id, lc, filterId, label, kind, triage, executor, executorLabel, enabled, stackLayer, shadowedLayers, live };
    srcByLc.set(lc, draft);
    srcDrafts.push(draft);
  }

  const selfSourceLc =
    srcDrafts.find((s) => s.enabled && s.kind === 'self')?.lc ??
    srcDrafts.find((s) => s.kind === 'self')?.lc ??
    null;
  const fmSourceLc =
    srcDrafts.find((s) => s.enabled && s.kind === 'feature_map')?.lc ??
    srcDrafts.find((s) => s.kind === 'feature_map')?.lc ??
    null;
  const mapSourceLc = (raw: string | null | undefined, hasSuite = false): string | null => {
    const lc = (raw ?? '').trim().toLowerCase();
    if (lc && srcByLc.has(lc)) return lc;
    if (fmSourceLc && isFeatureMapSourceId(lc)) return fmSourceLc;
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

  const resolvePending = (
    live: { readonly pending_count?: number | null } | undefined,
    excluded: boolean,
    truncatedMatch: boolean,
    fallback: number,
  ): number | null => {
    if (live && isNum(live.pending_count) && live.pending_count >= 0) return Math.floor(live.pending_count);
    if (excluded) return null;
    if (truncated) return truncatedMatch && isNum(tcPending) ? intCount(tcPending) : null;
    return fallback;
  };
  const sources: FlywheelStackSourceRow[] = srcDrafts.map((s) => ({
    id: s.id, filterId: s.filterId, label: s.label, kind: s.kind, triage: s.triage,
    executor: s.executor, executorLabel: s.executorLabel, enabled: s.enabled,
    stackLayer: s.stackLayer, shadowedLayers: s.shadowedLayers,
    pendingCount: resolvePending(
      s.live,
      (activeSrcFilter !== 'all' && activeSrcFilter !== s.lc && activeSrcFilter !== s.filterId) ||
        (activeExecFilter !== 'all' && Boolean(s.executor) && s.executor.toLowerCase() !== activeExecFilter),
      activeSrcFilter !== 'all',
      pendingBySrc.get(s.lc) ?? 0,
    ),
    activeCount: Math.max(liveActiveBySrc.get(s.lc) ?? 0, autoFixBySrc.get(s.lc) ?? 0),
  }));
  const executors: FlywheelStackExecutorRow[] = execDrafts.map((e) => ({
    id: e.id, label: e.label, kind: e.kind, enabled: e.enabled, available: e.available, stale: e.stale,
    stackLayer: e.stackLayer, shadowedLayers: e.shadowedLayers,
    pendingCount: resolvePending(
      e.live,
      (activeExecFilter !== 'all' && activeExecFilter !== e.lc) || activeSrcFilter !== 'all',
      activeExecFilter !== 'all',
      pendingByExec.get(e.lc) ?? 0,
    ),
    activeCount: intCount(e.live?.active_count),
  }));

  const enabledSourceCount = sources.filter((s) => s.enabled).length;
  const enabledExecutorCount = executors.filter((e) => e.enabled).length;
  return {
    sources, executors, enabledSourceCount, enabledExecutorCount,
    disabledCount: sources.length - enabledSourceCount + (executors.length - enabledExecutorCount),
  };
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
  if (isFeatureMapSourceId(lc)) {
    return stack.sources.find((s) => s.enabled && s.kind === 'feature_map') ?? stack.sources.find((s) => s.kind === 'feature_map') ?? null;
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

interface StackRowRefs {
  readonly btn: HTMLButtonElement;
  readonly name: HTMLElement;
  readonly statusBadge: ImpBadge;
  readonly layerBadge: ImpBadge;
  readonly meta: HTMLElement;
  readonly counts: HTMLElement;
  filterId: string;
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
  private _hRet = false;
  private _hRetLoad = false;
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
  private _A: FlywheelTriageDetail | null = null;
  private _aI: FlywheelViewStatePatch['triageConflict'] = null;
  private _e: FlywheelDrawerTarget | null = null;
  private _C = true;
  private _c = false;
  private _k: MobileAuxSheetKind | null = null;
  private _U: HTMLElement | null = null;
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
  declare private _rS: string;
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
  declare private _L: HTMLButtonElement | undefined;
  declare private _B: HTMLButtonElement | undefined;
  declare private _opsBar: HTMLElement | undefined;
  declare private _opsChip: HTMLElement | undefined;
  declare private _opsText: HTMLElement | undefined;
  declare private _opsActs: HTMLElement | undefined;
  declare private _rstBtn: HTMLButtonElement | undefined;
  declare private _resBtn: HTMLButtonElement | undefined;
  declare private _pipeBtn: HTMLButtonElement | undefined;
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
  declare private _at: HTMLElement | undefined;
  private _G = new FlywheelHealthRenderer();
  declare private _aE: HTMLButtonElement | undefined;
  declare private _cJ: HTMLElement | undefined;
  private _cq: HTMLElement | null = null;
  declare private _q: ImpDrawer | null;
  declare private _d: ImpSheet | null;
  declare private _F: HTMLElement | null;
  private _V: StableScrollBodyHandle | null = null;
  declare private _sc: HTMLElement | undefined;
  declare private _b0: HTMLElement | undefined;
  private _stM: StickySectionsHandle | null = null;
  private _stD: StickySectionsHandle | null = null;
  private _stS: StickySectionsHandle | null = null;
  private _b0H = 0;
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
    this._rS = '';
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

  private _sV(): boolean {
    return !this.closest?.('[hidden], [data-pane-inactive="true"]');
  }

  private _sB(): void {
    const sc = this._sc; if (!sc) return;
    const v = `${Math.round((this._c ? this._b0H : 0) * 10) / 10}px`;
    if (sc.style.getPropertyValue('--_sticky-base') !== v) sc.style.setProperty('--_sticky-base', v);
  }

  private _sS(): void {
    const v = this._sV();
    if (v) this._sB();
    this._stM?.setActive(v);
    this._stD?.setActive(v && !this._c && Boolean(this._q?.open));
    this._stS?.setActive(v && this._c && Boolean(this._d?.open));
  }

  private _dt(): void {
    this._aZ?.abort();
    const ac = new AbortController();
    this._aZ = ac;
    this._V?.bind(ac.signal);
    const mkSt = (s: HTMLElement | null | undefined): StickySectionsHandle | null =>
      s ? attachStickySections(s, { signal: ac.signal, observeResize: false, maxMobileLevels: 1 }) : null;
    this._stM = mkSt(this._sc);
    this._stD = mkSt(this._q);
    this._stS = mkSt(this._F);
    if (this._sc && this._b0 && typeof ResizeObserver === 'function') {
      const b0Ro = new ResizeObserver((es) => {
        const e = es[0];
        const h = Math.round((e?.borderBoxSize?.[0]?.blockSize ?? e?.contentRect?.height ?? 0) * 10) / 10;
        if (h > 0 && this._sc && this._sV()) {
          this._b0H = h;
          this._sB();
          this._stM?.measure();
        }
      });
      b0Ro.observe(this._b0);
      ac.signal.addEventListener('abort', () => b0Ro.disconnect(), { once: true });
    }
    this._sS();
    ac.signal.addEventListener('abort', () => { this._stM = null; this._stD = null; this._stS = null; }, { once: true });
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

  private _oT(kind: 'triage' | 'suite' | 'task', id: string, opener?: HTMLElement | null, focus = false): void {
    this.openDrawer({ kind, id }, opener, focus ? { focusDrawer: true } : undefined);
  }

  private _ap(taskId: string, _opener?: HTMLElement | null): void {
    const clean = taskId.trim();
    if (!clean || clean.includes('..') || !FOCUS_ID_RE.test(clean)) return;
    if (isTasksViewAvailable(this.ownerDocument) && this._a.onNavigate) {
      this._a.onNavigate(`/?view=tasks&task=${encodeURIComponent(clean)}`);
      return;
    }
    this._as = FLYWHEEL_TASK_MOVED_MSG;
    this._aT = null;
    this._aA = null;
    if (this._g) this._f();
  }

  private _dz(): readonly PageSearchItem[] {
    const d = this._data;
    if (!d) return [];
    const needle = this._j.toLowerCase();
    const matches = (hay: string): boolean => !needle || hay.toLowerCase().includes(needle);
    const out: PageSearchItem[] = [];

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
        if (pres.status === 'needs_triage') stags.push('triage');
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
    const p = patch;
    const set = <T>(v: T | undefined, cur: T): T => (v !== undefined ? v : cur);
    this._ad = set(p.loading, this._ad);
    this._ck = set(p.loadingVisible, this._ck);
    if (p.revalidating !== undefined) {
      this._N = p.revalidating;
      if (p.revalidatingVisible === undefined) this._aN = p.revalidating;
    }
    this._aN = set(p.revalidatingVisible, this._aN);
    this._E = set(p.error, this._E);
    if (p.actionError !== undefined) {
      this._as = p.actionError;
      if (p.actionError === null && p.actionErrorCode === undefined) this._aT = null;
    }
    this._aT = set(p.actionErrorCode, this._aT);
    this._o = set(p.busyKey, this._o);
    if (p.offline !== undefined) {
      this._b = p.offline;
      if (p.connectionState === undefined) this._bo = p.offline ? 'offline' : 'live';
    }
    if (p.connectionState !== undefined) {
      this._bo = p.connectionState;
      if (p.offline === undefined) this._b = p.connectionState !== 'live';
    }
    this._am = set(p.fromCache, this._am);
    this._cr = set(p.fetchedAtMs, this._cr);
    this._bJ = set(p.lastSyncedAtMs, this._bJ);
    this._I = set(p.canQueueOfflineTriage, this._I);
    this._M = set(p.queuedTriage, this._M);
    if (p.executor !== undefined) this._i = normalizeFlywheelFacet(p.executor);
    if (p.source !== undefined) this._h = normalizeFlywheelFacet(p.source);
    if (p.section !== undefined) {
      this._bd = p.section;
      if (p.section === 'sources') this._s = true;
    }
    this._hRet = set(p.healthIncludeRetired, this._hRet);
    this._hRetLoad = set(p.healthRetiredLoading, this._hRetLoad);
    this._t = set(p.health, this._t);
    this._bA = set(p.healthUnavailable, this._bA);
    this._bn = set(p.healthError, this._bn);
    this._cn = set(p.healthLoadingVisible, this._cn);
    this._Y = set(p.healthRunningSuite, this._Y);
    this._bw = set(p.healthDetailLoading, this._bw);
    this._S = set(p.resolvedTriage, this._S);
    this._bq = set(p.resolvedTriageLoading, this._bq);
    this._X = set(p.dagPreview, this._X);
    this._A = set(p.triageDetail, this._A);
    this._aI = set(p.triageConflict, this._aI);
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
    if (target.kind === 'task') {
      this._ap(target.id, opener);
      return;
    }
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
    const next = rawNext?.kind === 'task' ? null : rawNext;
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

  /** Moves `j`/`k` row selection across visible Project Health rows. */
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
    if (clean.startsWith('suite:')) {
      return this._G.focusSuite(clean.slice('suite:'.length));
    }
    return this._G.focusSuite(clean);
  }

  closeFilters(): void {
    this._p = null;
    this._aC();
    this._G.closePopovers();
  }

  /** Drops all cached snapshot references and rendered row DOM on unmount, store change, or sign-out. */
  clearSnapshot(): void {
    this._data = this._t = this._bn = this._S = this._A = this._X = this._aI =
      this._E = this._as = this._aT = this._cm = this._aA = this._aK = this._aV =
      this._k = this._U = this._cr = this._bJ = null;
    this._bA = this._cn = this._bw = this._hRet = this._hRetLoad = this._bq = this._am = this._ck = this._N = this._aN = false;
    this._ad = true;
    this._M = [];
    this._cu();
    if (this._g) this._f();
  }

  private _cu(): void {
    this.closeFilters();
    this._ax.clear(); this._az.clear();
    this._G.reset();
    if (!this._g) return;
    for (const n of [this._ce!, this._bF!, this._ac!, this._ah!]) syncChildren(n, []);
    for (const n of [this._ac!, this._ah!, this._at!, this._opsBar!]) n.hidden = true;
    setText(this._cg!, '');
    if (this._B) { this._B.hidden = true; setText(this._B, ''); }
    if (this._aQ) { syncChildren(this._aQ, []); this._aQ.hidden = true; this._aB = ''; }
    if (this._v) this._v.hidden = true;
    if (this._al) setText(this._al, '');
    if (this._aH) syncChildren(this._aH, []);
    this._z = '';
    this._V?.reset();
    if (this._F) syncChildren(this._F, []);
    if (this._q && this._q.title) this._q.title = '';
    if (this._d && this._d.title) this._d.title = '';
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
    const headline = el(doc, 'h1', 'fw-verdict-headline', 'Project Health');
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

    const resolvedBtn = (this._B = el(doc, 'button', 'fw-link-btn'));
    resolvedBtn.dataset['action'] = 'resolved-triage';
    resolvedBtn.setAttribute('aria-haspopup', 'dialog');
    resolvedBtn.hidden = true;
    resolvedBtn.addEventListener('click', () => this._cZ(resolvedBtn, true));

    // Band 2 — Compact `Sources & Executors` disclosure ([[stack]] layer provenance & filter)
    const sourcesCard = (this._dd = el(doc, 'section', 'fw-card fw-fold-card fw-sources-card'));
    sourcesCard.dataset['band'] = 'sources';
    sourcesCard.setAttribute('aria-label', 'Sources and Executors');
    const sourcesToggle = (this._bb = el(doc, 'button', 'fw-fold-toggle'));
    sourcesToggle.dataset['action'] = 'toggle-sources';
    sourcesToggle.setAttribute('aria-expanded', 'false');
    sourcesToggle.dataset['impStickyLabel'] = 'Sources & Executors';
    markFwSticky(sourcesCard, sourcesToggle, false);
    sourcesToggle.append(
      (this._cF = iconEl(doc, 'chevron-right')),
      el(doc, 'span', 'fw-fold-title', 'Sources & Executors'),
      (this._cg = el(doc, 'span', 'fw-fold-meta')),
    );
    sourcesToggle.addEventListener('click', () => {
      if (this._s) collapseFwSticky(sourcesToggle);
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
    mkFwStickyHead(doc, sourcesGroup, 'fw-stack-heading', 'Sources');
    const sourcesList = (this._ce = el(doc, 'div', 'fw-stack-list'));
    sourcesList.setAttribute('role', 'group');
    sourcesList.setAttribute('aria-label', 'Filter by intake source');
    sourcesGroup.append(sourcesList);
    const executorsGroup = (this._cW = el(doc, 'div', 'fw-stack-group'));
    executorsGroup.dataset['stackGroup'] = 'executors';
    mkFwStickyHead(doc, executorsGroup, 'fw-stack-heading', 'Executors');
    const executorsList = (this._bF = el(doc, 'div', 'fw-stack-list'));
    executorsList.setAttribute('role', 'group');
    executorsList.setAttribute('aria-label', 'Filter by executor');
    executorsGroup.append(executorsList);
    const sourcesEmpty = (this._ah = el(doc, 'div', 'fw-empty-slot'));
    sourcesEmpty.hidden = true;
    sourcesBody.append(sourcesFilterBar, sourcesGroup, executorsGroup, sourcesEmpty);
    const opsBar = (this._opsBar = el(doc, 'div', 'fw-sources-ops'));
    opsBar.dataset['part'] = 'circuit-breaker';
    opsBar.hidden = true;
    const opsInfo = el(doc, 'div', 'fw-sources-ops-info');
    const opsChip = (this._opsChip = hChip(doc, '', 'ok'));
    const opsText = (this._opsText = el(doc, 'span', 'fw-sources-ops-text'));
    opsInfo.append(opsChip, opsText);
    const opsActs = (this._opsActs = el(doc, 'div', 'fw-row-actions'));
    const rstBtn = (this._rstBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Reset Breaker'));
    rstBtn.dataset['action'] = 'reset-breaker';
    rstBtn.dataset['controlAction'] = 'reset_breaker';
    rstBtn.hidden = true;
    rstBtn.addEventListener('click', (ev) => {
      if (ev.isTrusted && !this._b) this._a.onControl?.({ action: 'reset_breaker', confirmed: true });
    });
    const resBtn = (this._resBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Resume'));
    resBtn.dataset['action'] = 'resume-dispatch';
    resBtn.dataset['controlAction'] = 'resume_dispatch';
    resBtn.hidden = true;
    resBtn.addEventListener('click', () => {
      if (!this._b) this._a.onControl?.({ action: 'resume_dispatch' });
    });
    const unparkAllBtn = (this._L = el(doc, 'button', 'fw-btn'));
    unparkAllBtn.dataset['action'] = 'unpark-all';
    unparkAllBtn.hidden = true;
    unparkAllBtn.addEventListener('click', (ev) => this._ds(ev));
    const pipeBtn = (this._pipeBtn = el(doc, 'button', 'fw-btn', 'Pipeline'));
    pipeBtn.dataset['action'] = 'open-breaker-pipeline';
    pipeBtn.hidden = true;
    pipeBtn.addEventListener('click', () => this._aw('lane:breaker'));
    opsActs.append(rstBtn, resBtn, unparkAllBtn, pipeBtn);
    opsBar.append(opsInfo, opsActs);
    sourcesCard.append(sourcesToggle, opsBar, sourcesBody);

    // Compact 1-Row-Per-Suite `Project Health` Scorecard
    const healthCard = (this._at = el(doc, 'section', 'fw-card'));
    healthCard.setAttribute('aria-label', 'Project Health');
    healthCard.hidden = true;

    mainStack.append(healthCard, resolvedBtn, sourcesCard);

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
    this._sc = scroll;
    this._b0 = band0;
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
    this._rA(Boolean(refreshBusy), this._ay!.disabled);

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
        this._ax.size > 0 ||
        this._az.size > 0 ||
        !this._at!.hidden ||
        (this._opsBar && !this._opsBar.hidden) ||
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
    const head = formatFlywheelHealthHeadline(d, this._t);
    const notLive = isOffline || isReconnecting || this._am;
    this._bY!.dataset['tone'] = notLive && head.tone === 'ok' ? 'neutral' : head.tone;
    setData(this, 'verdict', head.state);
    setText(this._aF!, mobile ? head.mobileLabel : head.headline);
    this._aF!.title = head.headline;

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
    const triage = normalizeTriageCounts(
      d.triage_counts ?? d.summary.triage_counts,
      d.summary.pending_triage_count,
    );
    const resolvedLabel = this._a.onOpenResolvedTriage ? formatResolvedTriageLabel(triage) : '';
    this._B!.hidden = resolvedLabel === '';
    setText(this._B!, resolvedLabel);
    this._dl(doc, d, stack);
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
      includeRetired: this._hRet,
      retiredLoading: this._hRetLoad,
      loadingVisible: this._cn,
      expectedSuiteCount:
        mobile && isNum(verdict.active_suites_count) && isNum(verdict.clean_suites_count)
          ? Math.max(0, verdict.active_suites_count - verdict.clean_suites_count) +
            (verdict.clean_suites_count > 0 ? 1 : 0)
          : (verdict.active_suites_count ?? null),
      fallbackPromotedRev: liveRev,
      activeSuiteId: this._e?.kind === 'suite' ? this._e.id : null,
      mobileLayout: mobile,
      onRunHealth: this._a.onRunHealth ?? null,
      onLoadFullHealth: this._a.onLoadFullHealth ?? null,
      onToggleIncludeRetired: this._a.onToggleIncludeRetired ?? null,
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
      onSelectTriage: (bindingId, opener) => this._oT('triage', bindingId, opener ?? null, true),
      onSelectTask: (taskId, opener) => this._oT('task', taskId, opener ?? null, true),
      onNavigate: this._a.onNavigate ?? null,
    });
    this._aG(doc, d);
    this._bB();

    if (this._l?.open && this._J) this._cS();
    this._cO(d);
    this._bp();
    this._sS();
  }

  /** In the Workbench, the top bar owns Refresh; the in-page button is for standalone mounts. */
  private _rA(loading: boolean, disabled: boolean): void {
    const inShell = Boolean(this.closest('[data-widget="workbench.shell"]'));
    this._ay!.hidden = inShell;
    const sig = inShell ? `${loading}:${disabled}` : '';
    if (sig === this._rS) return;
    this._rS = sig;
    if (!inShell) return;
    const label = loading ? 'Refreshing Flywheel…' : 'Refresh Flywheel';
    this.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
      bubbles: true,
      detail: {
        view: 'flywheel',
        actions: [{
          id: 'refresh', role: 'refresh', icon: 'refresh-cw', action: 'refresh-flywheel',
          ariaLabel: label, title: label, loading, disabled: disabled && !loading, onActivate: () => this._a.onRefresh?.(),
        }],
        tabs: null,
      },
    }));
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
        label = escapeFwTriageText(td?.context?.headline || td?.title || att?.title || 'Triage Finding');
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

    stack.append(hc, sf);
    this._bZ = stack;
    return stack;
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

  private _db(doc: Document, _d: FlywheelDashboardData | null): void {
    const host = this._aQ;
    if (!host) return;
    const conflicts = this._M.filter((e) => e.status === 'conflict');
    const unresolved = this._M.filter(
      (e) => e.status === 'failed' || e.status === 'unknown',
    );
    const detachedQueued = this._M.filter(
      (e) => e.status === 'queued' || e.status === 'inflight',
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

  private _dl(doc: Document, d: FlywheelDashboardData, stack: FlywheelStackModel): void {
    const cb = d.lane_health?.circuit_breaker;
    const cbOpen = cb?.circuit_open === true;
    const cbPaused = cb?.external_pause_active === true;
    const parked = cb?.parked_items ?? [];
    const parkedCount = Math.max(intCount(cb?.parked_count), parked.length);
    const cbAlert = cbOpen || cbPaused || parkedCount > 0;
    const summaryParts = [
      plural(stack.enabledSourceCount, 'source'),
      plural(stack.enabledExecutorCount, 'executor'),
    ];
    if (stack.disabledCount > 0) summaryParts.push(`${stack.disabledCount} disabled`);
    if (cbOpen) summaryParts.push('breaker open');
    else if (cbPaused) summaryParts.push('dispatch paused');
    if (this._h !== 'all' || this._i !== 'all') summaryParts.push('filtered');
    setText(this._cg!, summaryParts.join(' · '));
    setFwStickyOpen(this._bb!, this._s);
    this._cF!.setAttribute('name', this._s ? 'chevron-down' : 'chevron-right');

    const opsBar = this._opsBar!;
    const showOps = Boolean(cb) && (cbAlert || this._s);
    opsBar.hidden = !showOps;
    if (showOps && cb) {
      const tone: HealthTone = cbOpen ? 'danger' : cbPaused || parkedCount > 0 ? 'warn' : 'ok';
      const chipText = cbOpen
        ? 'Breaker open'
        : cbPaused
          ? 'Dispatch paused'
          : parkedCount > 0
            ? `${parkedCount} parked`
            : 'Breaker OK';
      this._opsChip!.dataset['tone'] = tone;
      setText(this._opsChip!, chipText);
      const rawLbl = formatFlywheelStoreLabel((cb.label ?? '').trim());
      setText(this._opsText!, rawLbl && rawLbl.toLowerCase() !== chipText.toLowerCase() ? rawLbl : '');
      const hasCtrl = Boolean(this._a.onControl);
      const rstBusy = this._o === 'control:reset_breaker';
      this._rstBtn!.hidden = !(cbOpen && hasCtrl);
      this._rstBtn!.disabled = this._b || rstBusy;
      setText(this._rstBtn!, rstBusy ? 'Resetting…' : 'Reset Breaker');
      setOfflineHint(this._rstBtn!, this._b, false, '');
      const resBusy = this._o === 'control:resume_dispatch';
      this._resBtn!.hidden = !(cbPaused && hasCtrl);
      this._resBtn!.disabled = this._b || resBusy;
      setText(this._resBtn!, resBusy ? 'Resuming…' : 'Resume');
      setOfflineHint(this._resBtn!, this._b, false, '');
      const batchCount = Math.min(parked.length, 100);
      if (batchCount >= 2 && hasCtrl) {
        const busy = this._o === 'control:unpark_all';
        this._L!.hidden = false;
        this._L!.disabled = this._b || busy;
        setOfflineHint(this._L!, this._b, false, '');
        const armed = this._p === 'unpark_all';
        setData(this._L!, 'armed', armed ? 'true' : null);
        setText(
          this._L!,
          busy ? 'Unparking…' : armed ? `Confirm Unpark All (${batchCount})` : `Unpark All (${batchCount})`,
        );
      } else {
        this._L!.hidden = true;
      }
      this._pipeBtn!.hidden = !(cbAlert && this._a.onNavigate && isTasksViewAvailable(doc));
      this._opsActs!.hidden =
        this._rstBtn!.hidden && this._resBtn!.hidden && this._L!.hidden && this._pipeBtn!.hidden;
    }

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
      const sLabel = formatFlywheelStoreLabel(s.label);
      const sExecLabel = formatFlywheelStoreLabel(s.executorLabel);
      setText(ref.name, sLabel);
      ref.name.title = sLabel;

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
        ? `${kindLabel} · ${policy.label} → ${sExecLabel}`
        : `${kindLabel} → ${sExecLabel}`;
      setText(ref.meta, metaText);
      ref.meta.title = `${formatFlywheelStoreLabel(s.id)} (${s.kind || 'source'}${s.triage ? `, ${s.triage}` : ''}) → ${sExecLabel}`;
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
      const exLabel = formatFlywheelStoreLabel(ex.label);
      setText(ref.name, exLabel);
      ref.name.title = exLabel;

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
      m.append(st);
      if (isFeatureMapSourceId(it.source_name)) {
        const fb = doc.createElement('imp-badge') as ImpBadge;
        fb.size = 'sm';
        fb.tone = 'info';
        fb.dataset['part'] = 'feature-map-badge';
        fb.dataset['sourceKind'] = 'feature_map';
        setText(fb, 'Feature Map');
        m.append(fb);
      }
      m.append(titleBtn);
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
      const clearSheetMeta = (s: HTMLElement): void => {
        delete s.dataset['drawerKind']; delete s.dataset['drawerFocus']; delete s.dataset['sheetAux'];
      };
      if (!sheet) return;
      this._cR(sheet);
      const hasAux = this._k !== null;
      const hasDetail = !hasAux && this._e !== null && this._data !== null;
      if (hasAux || hasDetail) {
        setData(sheet, 'drawerKind', hasDetail ? this._e!.kind : null);
        setData(sheet, 'drawerFocus', hasDetail ? serializeFlywheelDrawerTarget(this._e) : null);
        setData(sheet, 'sheetAux', hasAux ? this._k : null);
        if (!sheet.open) this._O(() => { sheet.snapTo(FLYWHEEL_MOBILE_SHEET_DETENTS[0]!); sheet.show(); });
      } else {
        clearSheetMeta(sheet);
        this._V?.reset();
        if (sheet.open) this._O(() => sheet.close('programmatic'));
      }
      this._bj();
      return;
    }

    if (sheet) {
      delete sheet.dataset['drawerKind']; delete sheet.dataset['drawerFocus']; delete sheet.dataset['sheetAux'];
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
            return;
          case 'triage':
            return this._dy(doc, d, target.id, t);
          case 'kpi':
            return this._dg(doc, d, target.id, t);
        }
      },
    );
    if (this._sV()) (this._c ? this._stS : this._stD)?.measure();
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
      onSelectTask: (tid, opener) => this._oT('task', tid, opener),
      onSelectTriage: (bid, opener) => this._oT('triage', bid, opener),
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

    const title = escapeFwTriageText(
      td?.context?.headline ?? td?.title ?? att?.title ?? resolved?.title ?? suiteMatch?.summaries[0] ?? bindingId,
    );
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
    const rawSourceId = td?.sourceId ?? td?.sourceName ?? att?.source_id ?? resolved?.source_name ?? null;
    const rawSourceLabel = td?.sourceName ?? rawSourceId;
    const suiteId = td?.suiteId ?? suiteMatch?.suiteId ?? att?.suite_id ?? null;
    const srcRow = findStackSource(stack, rawSourceId, Boolean(suiteId));
    const fm = td?.featureMap ?? null;
    const isFeatureMap = Boolean(fm)
      || srcRow?.kind === 'feature_map'
      || isFeatureMapSourceId(rawSourceId)
      || (td?.rawItemKind ?? '').toLowerCase() === 'feature_map_gap';
    const configuredExec = td?.executorName ?? att?.executor_id ?? srcRow?.executor ?? '';
    const defaultExec = this._au !== null ? this._au : configuredExec;
    const taskId = td?.taskId ?? suiteMatch?.taskId ?? att?.task_id ?? null;

    const strip = el(doc, 'div', 'fw-drawer-strip');
    if (status) {
      const chip = el(doc, 'span', 'fw-chip', ({ deferred: 'Snoozed', rejected: 'Dismissed', accepted: 'Accepted', auto_resolved: 'Auto-resolved', pending: 'Pending triage' })[status] ?? 'Pending triage');
      chip.dataset['tone'] = status === 'pending' ? 'warn' : status === 'accepted' || status === 'auto_resolved' ? 'ok' : 'neutral';
      strip.append(chip);
    }
    const sourceChipLabel = srcRow?.label || (rawSourceLabel ? formatFlywheelSourceLabel(rawSourceLabel) : '');
    if (isFeatureMap) {
      const fb = doc.createElement('imp-badge') as ImpBadge;
      fb.size = 'sm';
      fb.tone = 'info';
      fb.dataset['part'] = 'feature-map-badge';
      fb.dataset['sourceKind'] = 'feature_map';
      setText(fb, 'Feature Map');
      fb.title = fm?.manifestRef ? escapeFwTriageText(fm.manifestRef) : 'Feature Map source';
      strip.append(fb);
    }
    if (sourceChipLabel && !(isFeatureMap && sourceChipLabel.toLowerCase() === 'feature map')) {
      strip.append(el(doc, 'span', 'fw-chip', sourceChipLabel));
    }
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
      const addTriageAct = (
        label: string,
        act: string,
        disabled: boolean,
        onClick: (ev: MouseEvent) => void,
        primary = false,
        queueable = false,
      ): void => {
        const b = el(doc, 'button', primary ? 'fw-btn fw-btn-primary' : 'fw-btn', label);
        b.dataset['triageAction'] = act;
        b.disabled = disabled;
        setOfflineHint(b, this._b, queueable);
        b.addEventListener('click', onClick);
        acts.append(b);
      };
      addTriageAct(
        busy ? 'Saving…' : 'Accept',
        'accept',
        !canAccept,
        (ev) => {
          const chosenExec = this._au !== null ? this._au : (td?.executorName ?? '');
          if ((td?.externalExecutor === true || isFlywheelExternalExecutorInData(chosenExec, d)) && !ev.isTrusted) return;
          this._a.onTriage?.({
            bindingId,
            action: 'accept',
            expectedRevision: rev,
            priority: this._bu ?? prio,
            ...(chosenExec ? { executor: chosenExec } : {}),
          });
        },
        true,
      );
      const snoozeMs = this._c ? FLYWHEEL_MOBILE_SNOOZE_MS : 7 * DAY_MS;
      addTriageAct(
        this._c ? 'Snooze 24h' : 'Snooze 7d',
        'defer',
        !canTwoWay,
        () => this._a.onTriage?.({ bindingId, action: 'defer', expectedRevision: rev, untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs }),
        false,
        canQueue,
      );
      addTriageAct(
        'Dismiss',
        'reject',
        !canReject,
        () => this._a.onTriage?.({ bindingId, action: 'reject', expectedRevision: rev, reason: this._bx || 'wont_fix' }),
        false,
        canQueueReject,
      );
      parts.push(acts);
    } else if (status === 'deferred' || status === 'rejected') {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const reopenBtn = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Reopening…' : status === 'deferred' ? 'Unsnooze' : 'Reopen');
      reopenBtn.dataset['triageAction'] = 'reopen';
      reopenBtn.disabled = !canTwoWay;
      setOfflineHint(reopenBtn, this._b, canQueue);
      reopenBtn.addEventListener('click', () => this._a.onTriage?.({ bindingId, action: 'reopen', expectedRevision: rev }));
      acts.append(reopenBtn);
      parts.push(acts);
    } else if (taskId) {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const tb = el(doc, 'button', 'fw-btn fw-btn-primary', 'Open in Tasks');
      tb.dataset['triageAction'] = 'inspect-task';
      tb.disabled = !isTasksViewAvailable(doc) || !this._a.onNavigate;
      tb.title = tb.disabled ? FLYWHEEL_TASK_MOVED_MSG : `Open ${taskId} in Tasks`;
      tb.addEventListener('click', () => this._ap(taskId, tb));
      acts.append(tb);
      parts.push(acts);
    }

    const tc = td?.context ?? null;
    const isTrusted = td ? td.trusted !== false : true;
    const isShiftLeft = (td?.rawItemKind ?? '').toLowerCase() === 'shift_left_ratchet';
    const hasCtx = Boolean(
      tc && (tc.summary || tc.whyItMatters || tc.findings.length > 0 || tc.detail || tc.recommendation || tc.downsides || tc.caveat),
    );
    const clipProse = (s: string): string => escapeFwTriageText(s.length > 900 ? `${s.slice(0, 900)}…` : s);
    const appendRefs = (sec: HTMLElement, taskRefs: readonly string[], scopeLabel: string | null = null): void => {
      const files = [...new Set([...(td?.fileScopes ?? []), ...(suiteMatch?.locs ?? [])])]
        .filter((f) => !scopeLabel || !scopeLabel.includes(f));
      if (files.length === 0 && taskRefs.length === 0) return;
      const chips = el(doc, 'div', 'fw-facet-chips');
      for (const f of files.slice(0, 10)) chips.append(el(doc, 'code', 'fw-code-ref', escapeFwTriageText(f)));
      for (const tr of taskRefs.slice(0, 8)) {
        const b = el(doc, 'button', 'fw-link-chip', tr);
        b.addEventListener('click', () => this.openDrawer({ kind: 'task', id: tr }, b));
        chips.append(b);
      }
      sec.append(chips);
    };
    const summaryText = td?.body ?? att?.detail ?? suiteMatch?.summaries.join('\n') ?? null;
    if (hasCtx && tc) {
      const taskRefs = isTrusted ? tc.relatedTaskIds : [];
      const hasFiles = (td?.fileScopes.length ?? 0) > 0 || (suiteMatch?.locs.length ?? 0) > 0;
      const pfx = (s: string) => escapeFwTriageText(s);
      const secWith = (part: string, heading: string): HTMLElement => {
        const s = el(doc, 'div', 'fw-drawer-section');
        if (part) s.dataset['part'] = part;
        mkFwStickyHead(doc, s, 'fw-subhead', heading);
        return s;
      };
      if (tc.summary || tc.whyItMatters || tc.findings.length > 0 || tc.detail || tc.scopeLabel || hasFiles || taskRefs.length > 0) {
        const sec = secWith('fw-triage-problem', 'Problem & Evidence');
        if (tc.summary) sec.append(el(doc, 'div', 'fw-finding-text', pfx(tc.summary)));
        if (tc.whyItMatters) sec.append(el(doc, 'div', 'fw-drawer-muted', `Why it matters: ${pfx(tc.whyItMatters)}`));
        if (tc.findings.length > 0) {
          const total = Math.max(tc.findingCount ?? 0, tc.findings.length);
          sec.append(el(doc, 'div', 'fw-facet-label', total > tc.findings.length ? `Showing ${tc.findings.length} of ${total} findings` : `Findings (${tc.findings.length})`));
          const list = el(doc, 'div', 'fw-finding-list');
          list.dataset['part'] = 'fw-triage-findings';
          for (const f of tc.findings) {
            const row = el(doc, 'div', 'fw-finding-row');
            row.append(el(doc, 'div', 'fw-finding-text', pfx(f.summary)));
            if (f.location) row.append(el(doc, 'div', 'fw-drawer-muted', pfx(f.location)));
            if (f.detail) {
              for (const ln of f.detail.split(/\r?\n/)) {
                if (ln.trim()) row.append(el(doc, 'div', 'fw-drawer-muted', pfx(ln)));
              }
            }
            list.append(row);
          }
          sec.append(list);
        }
        if (tc.detail) sec.append(el(doc, 'p', 'fw-drawer-prose', clipProse(tc.detail)));
        if (tc.scopeLabel) sec.append(el(doc, 'div', 'fw-drawer-muted', pfx(tc.scopeLabel)));
        appendRefs(sec, taskRefs, tc.scopeLabel);
        parts.push(sec);
      }
      if (tc.recommendation) {
        const sec = secWith('fw-triage-recommendation', isShiftLeft ? 'Proposed guard' : 'Suggested fix');
        sec.append(el(doc, 'p', 'fw-drawer-prose', clipProse(tc.recommendation)));
        if (tc.acceptHint) sec.append(el(doc, 'div', 'fw-drawer-muted', `Accept: ${pfx(tc.acceptHint)}`));
        parts.push(sec);
      }
      if (tc.downsides || tc.caveat) {
        const sec = secWith('fw-triage-downsides', tc.downsides ? 'Downsides & trade-offs' : 'Caveat');
        if (tc.downsides) sec.append(el(doc, 'p', 'fw-drawer-prose', clipProse(tc.downsides)));
        if (tc.caveat) sec.append(el(doc, 'div', 'fw-drawer-muted', `Note: ${pfx(tc.caveat)}`));
        parts.push(sec);
      }
    } else if (summaryText) {
      const sec = el(doc, 'div', 'fw-drawer-section');
      mkFwStickyHead(doc, sec, 'fw-subhead', 'Problem & Evidence');
      sec.append(el(doc, 'p', 'fw-drawer-prose', clipProse(summaryText)));
      appendRefs(sec, isTrusted ? extractTaskRefs(summaryText) : []);
      parts.push(sec);
    }

    if (fm) {
      const esc = (s: string) => escapeFwTriageText(s);
      const fmSec = el(doc, 'div', 'fw-drawer-section');
      fmSec.dataset['part'] = 'fw-feature-map-provenance';
      mkFwStickyHead(doc, fmSec, 'fw-subhead', 'Feature Map entry');
      fmSec.append(
        this._bz(doc, [
          ['Feature ID', esc(fm.featureId)],
          fm.surface ? ['Surface', esc(fm.surface)] : null,
          fm.gapKind ? ['Gap kind', esc(fm.gapKind)] : null,
          fm.status ? ['Status', esc(fm.status)] : null,
          fm.manifestRef ? ['Entry', esc(fm.manifestRef)] : null,
          fm.missingLayers.length > 0 ? ['Missing layers', esc(fm.missingLayers.join(', '))] : null,
          fm.stalePaths.length > 0 ? ['Stale paths', esc(fm.stalePaths.join(', '))] : null,
        ]),
      );
      if (fm.paths.length > 0) {
        const chips = el(doc, 'div', 'fw-facet-chips');
        chips.dataset['part'] = 'fw-feature-map-paths';
        for (const p of fm.paths.slice(0, 10)) chips.append(el(doc, 'code', 'fw-code-ref', esc(p)));
        fmSec.append(chips);
      }
      parts.push(fmSec);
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

    const fmRoute = sanitizeFeatureMapRoute(fm?.route);
    const canFilterFm = isFeatureMap && Boolean(this._a.onSelectSource);
    if (suiteId || fmRoute || canFilterFm || (td?.url && isSafeUrl(td.url))) {
      const links = el(doc, 'div', 'fw-drawer-actions');
      if (suiteId) {
        const sb = el(doc, 'button', 'fw-btn', `Open suite (${suiteId})`);
        sb.dataset['triageAction'] = 'open-suite';
        sb.addEventListener('click', () => this.openDrawer({ kind: 'suite', id: suiteId }, sb));
        links.append(sb);
      }
      if (fmRoute) {
        if (fmRoute.startsWith('/?view=') && this._a.onNavigate) {
          const rb = el(doc, 'button', 'fw-btn', 'Open feature view');
          rb.dataset['triageAction'] = 'open-feature-route';
          rb.dataset['featureRoute'] = fmRoute;
          rb.addEventListener('click', () => this._a.onNavigate?.(fmRoute));
          links.append(rb);
        } else {
          const rl = el(doc, 'a', 'fw-btn', 'Open feature route');
          rl.dataset['triageAction'] = 'open-feature-route';
          rl.href = fmRoute;
          links.append(rl);
        }
      }
      if (canFilterFm) {
        const fb = el(doc, 'button', 'fw-btn', 'Filter Feature Map');
        fb.dataset['triageAction'] = 'filter-feature-map';
        fb.addEventListener('click', () => this._a.onSelectSource?.('feature_map'));
        links.append(fb);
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
      hasCtx && tc ? `${tc.headline ?? ''}:${tc.findings.length}:${tc.recommendation ?? ''}:${tc.downsides ?? ''}:${tc.caveat ?? ''}` : '',
      fm ? `${fm.featureId}:${fm.gapKind ?? ''}:${fm.manifestRef ?? ''}:${fm.paths.length}` : '',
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
  const parsed = parseFlywheelDrawerTarget(clean);
  if (parsed?.kind === 'task') return `/?view=tasks&task=${encodeURIComponent(parsed.id)}`;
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
  const verdictHeadline = locked
    ? (verdict.state === 'needs_you'
        ? (verdict.blocking_count > 0 || verdict.severity === 'blocking'
            ? (verdict.blocking_count > 1 ? `${verdict.blocking_count} Blocked` : 'Blocked')
            : `${Math.max(1, verdict.needs_you_count)} to review`)
        : 'Healthy')
    : verdict.headline;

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
    summary.cachedAtMs !== null ? ` · cached ${compactAge(nowMs - summary.cachedAtMs)} ago` : '';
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

