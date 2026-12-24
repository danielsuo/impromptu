// plugins/flywheel/ui/flywheel_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer for the 4-band Flywheel Desktop Control Plane (`/?view=flywheel`, `specs/flywheel.md` M2.2).
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O, zero raw-HTML wipes,
// zero timers/frame scheduling, and zero forced sync layout reads. Zero cross-plugin imports.

import { formatNumber, isSafeUrl } from '@imp/core/format';
import { attachDrag, rubberBand } from '@imp/core/gesture';
import { getMotionScale, hapticTick } from '@imp/core/motion';
import { signal } from '@imp/core/reactive';
import { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import {
  type PageSearchItem,
  type PageSearchTag,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_search';
import { type AxisSpec, type ImpPlot, type PlotMark, definePlot } from '@imp/components/plot';
import { ImpPopover } from '@imp/components/popover';
import { ImpSheet } from '@imp/components/sheet';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import {
  FlywheelHealthRenderer,
  describeHealthSuite,
  evaluateHealthFreshness,
  extractTaskRefs,
  isHealthSuiteActive,
  normalizeTriageCounts,
  parseHealthViolation,
  presentHealthSuite,
  renderInlineDagPreview,
  renderSuiteDrawerContent,
  type FlywheelHealthData,
  type FlywheelHealthFindingAction,
  type FlywheelHealthGateSummary,
  type FlywheelHealthHistoryPoint,
  type FlywheelHealthMetric,
  type FlywheelHealthSeverityCounts,
  type FlywheelHealthSuite,
  type FlywheelHealthViolation,
  type FlywheelSuiteDrawerTab,
  type FlywheelTriageCounts,
} from './flywheel_health_render.js';
import type { FlywheelConnectionState, FlywheelQueuedTriageEntry } from './flywheel_offline.js';

export type {
  FlywheelHealthData,
  FlywheelHealthFindingAction,
  FlywheelHealthGateSummary,
  FlywheelHealthHistoryPoint,
  FlywheelHealthMetric,
  FlywheelHealthSeverityCounts,
  FlywheelHealthSuite,
  FlywheelHealthViolation,
  FlywheelSuiteDrawerTab,
  FlywheelTriageCounts,
};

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
export const FLYWHEEL_NEEDS_YOU_CAP = 5;
/** Maximum `Needs You` cards shown before expanding on mobile (`specs/flywheel.md` §4.3 #2). */
export const FLYWHEEL_MOBILE_NEEDS_YOU_CAP = 3;
/** Default reversible snooze duration (24 h) for mobile swipe-to-snooze and quick Snooze CTA. */
export const FLYWHEEL_MOBILE_SNOOZE_MS = 24 * 3_600_000;
/** Horizontal right-swipe distance (px) required to commit a mobile 24 h triage snooze. */
export const FLYWHEEL_SWIPE_THRESHOLD_PX = 88;
/** Half and full snap detents for the mobile `<imp-sheet>` detail and controls surface. */
export const FLYWHEEL_MOBILE_SHEET_DETENTS: readonly number[] = Object.freeze([0.55, 0.92]);
export const FLYWHEEL_ITEMS_PAGE_SIZE = 10;
export const FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD = 3;

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;
const DEFAULT_STALE_AFTER_MS = 5 * 60 * 1_000;
const WINDOWS: readonly FlywheelWindowId[] = Object.freeze(['6h', '24h', '4d', '7d']);
const WINDOW_MS: Readonly<Record<FlywheelWindowId, number>> = Object.freeze({
  '6h': 6 * HOUR_MS,
  '24h': 24 * HOUR_MS,
  '4d': 4 * DAY_MS,
  '7d': 7 * DAY_MS,
});

export type FlywheelWindowId = '6h' | '24h' | '4d' | '7d';
export type FlywheelVerdictState = 'needs_you' | 'swarm_working' | 'healthy_idle';
export type FlywheelVerdictSeverity = 'blocking' | 'action_needed' | 'none';
export type FlywheelAttentionKind = 'breaker' | 'train' | 'parked' | 'triage' | 'stranded' | 'gate';
export type FlywheelStageTileId = 'queued' | 'in_flight' | 'approved' | 'promoting' | 'landed';
export type FlywheelItemsTabId = 'action' | 'active' | 'deps' | 'landed';
export type FlywheelLaneId = 'submit' | 'promote' | 'breaker' | 'train';
export type FlywheelKpiExplainId = FlywheelStageTileId | 'cycle' | 'revision';
export type FlywheelTrainLane = 'submit' | 'promote' | 'both';
export type FlywheelSectionId = '' | 'attention' | 'health' | 'items' | 'trends';
export type FlywheelLoadState = 'content' | 'quiet' | 'skeleton' | 'error' | 'empty' | 'empty_filtered';

export interface FlywheelFilterState {
  readonly executor?: string;
  readonly source?: string;
  readonly stageFilter?: FlywheelStageTileId | null;
  readonly searchText?: string;
}

/** Returns true strictly when at least one non-empty Flywheel filter is active. */
export function hasActiveFlywheelFilter(state: FlywheelFilterState): boolean {
  return (
    normalizeFlywheelFacet(state.executor) !== 'all' ||
    normalizeFlywheelFacet(state.source) !== 'all' ||
    state.stageFilter != null ||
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

/** Unified right-drawer detail targets (`specs/flywheel.md` §4.2 — all 5 kinds + `batch:` alias). */
export type FlywheelDrawerTarget =
  | { readonly kind: 'triage'; readonly id: string }
  | { readonly kind: 'suite'; readonly id: string }
  | { readonly kind: 'lane'; readonly id: FlywheelLaneId; readonly batchId?: string | null }
  | { readonly kind: 'task'; readonly id: string }
  | { readonly kind: 'kpi'; readonly id: FlywheelKpiExplainId };

const VALID_LANE_IDS: ReadonlySet<string> = new Set<FlywheelLaneId>([
  'submit',
  'promote',
  'breaker',
  'train',
]);
const VALID_KPI_IDS: ReadonlySet<string> = new Set<FlywheelKpiExplainId>([
  'queued',
  'in_flight',
  'approved',
  'promoting',
  'landed',
  'cycle',
  'revision',
]);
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
    case 'lane':
      return VALID_LANE_IDS.has(id) ? { kind: 'lane', id: id as FlywheelLaneId } : null;
    case 'batch':
      return { kind: 'lane', id: 'submit', batchId: id };
    case 'task':
      return { kind: 'task', id };
    case 'kpi':
      return VALID_KPI_IDS.has(id) ? { kind: 'kpi', id: id as FlywheelKpiExplainId } : null;
    default:
      return null;
  }
}

/** Canonical URL `focus=` serializer (round-trips through {@link parseFlywheelDrawerTarget}). */
export function serializeFlywheelDrawerTarget(target: FlywheelDrawerTarget | null): string {
  if (!target) return '';
  if (target.kind === 'lane' && target.batchId) return `batch:${target.batchId}`;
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
export const FLYWHEEL_DISMISS_REASONS: ReadonlyArray<{ readonly id: string; readonly label: string }> =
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
  { tag: 'queued', description: 'Queued stage items', icon: 'inbox', alwaysShow: true },
  { tag: 'in_flight', description: 'Working or in-review items', icon: 'bot', alwaysShow: true },
  { tag: 'approved', description: 'Approved awaiting submit', icon: 'check', alwaysShow: true },
  { tag: 'promoting', description: 'Promoting in merge/canary train', icon: 'arrow-up', alwaysShow: true },
  { tag: 'landed', description: 'Landed in active window', icon: 'check-circle', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked queue items', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'on_deps', description: 'Queued waiting on DAG dependencies', icon: 'link', alwaysShow: true },
  { tag: 'needs_you', description: 'Items awaiting human action', icon: 'shield-alert', alwaysShow: true },
  { tag: 'triage', description: 'Findings and bindings needing triage', icon: 'inbox', alwaysShow: true },
  { tag: 'suite', description: 'Project Health suites', icon: 'check-circle', alwaysShow: true },
  { tag: 'lane', description: 'Submit, promote, breaker & merge train lanes', icon: 'pinwheel', alwaysShow: true },
  { tag: 'kpi', description: 'Pipeline & cycle KPI breakdowns', icon: 'info', alwaysShow: true },
  { tag: 'command', description: 'Flywheel operator actions', icon: 'refresh-cw', alwaysShow: true },
]);

export function collectFlywheelItemSearchTags(item: FlywheelQueueItem): readonly string[] {
  const out = new Set<string>();
  if (item.stage === 'working' || item.stage === 'in_review') out.add('in_flight');
  else if (item.stage === 'submitted') out.add('promoting');
  else if (item.stage === 'queued' || item.stage === 'approved' || item.stage === 'landed') {
    out.add(item.stage);
  }
  if (item.queued_bucket === 'dag_waiting') out.add('on_deps');
  if (
    item.is_active &&
    (item.queued_bucket === 'attention_blocked' ||
      item.raw_status === 'blocked' ||
      Boolean(item.blocker && item.blocker.category !== 'dependency'))
  ) {
    out.add('blocked');
  }
  const ex = item.executor_id ? sanitizeNodeSearchTag(`executor:${item.executor_id}`) : null;
  if (ex) out.add(ex);
  const src = item.source_id ? sanitizeNodeSearchTag(`source:${item.source_id}`) : null;
  if (src) out.add(src);
  return [...out];
}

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
  readonly available: boolean;
  readonly stale?: boolean;
  readonly active_count: number;
  readonly landed_count: number;
  readonly changes_per_hr: number;
}

export interface FlywheelSourceInfo {
  readonly id: string;
  readonly label: string;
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
  readonly stageFilter?: FlywheelStageTileId | null;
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

const PRESSURE_STAGES: readonly {
  readonly key: string;
  readonly label: string;
  readonly tone: 'warn' | 'accent' | 'info' | 'ok' | 'muted';
}[] = Object.freeze([
  { key: 'queued', label: 'Queued', tone: 'muted' },
  { key: 'working', label: 'Working', tone: 'accent' },
  { key: 'in_review', label: 'In Review', tone: 'info' },
  { key: 'approved', label: 'Approved', tone: 'ok' },
  { key: 'submitted', label: 'Promoting', tone: 'warn' },
]);

const ATTENTION_KIND_LABELS: Readonly<Record<FlywheelAttentionKind, string>> = Object.freeze({
  breaker: 'Breaker',
  train: 'Train',
  parked: 'Parked',
  triage: 'Triage',
  stranded: 'Blocked',
  gate: 'Decision',
});

let popUid = 0;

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

function setText(n: Node, text: string): void {
  if (n.textContent !== text) n.textContent = text;
}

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

function countPromotingTargets(v: unknown): number {
  if (Array.isArray(v)) {
    const uniq = new Set<string>();
    for (const item of v) {
      if (typeof item === 'string' && item.trim()) uniq.add(item.trim());
      else if (typeof item === 'number' && Number.isFinite(item)) uniq.add(String(item));
    }
    return uniq.size;
  }
  return intCount(v);
}

const SECTION_CRUMB_LABELS: Readonly<Record<Exclude<FlywheelSectionId, ''>, string>> = Object.freeze({
  attention: 'Needs You',
  health: 'Project Health',
  items: 'Pipeline Items',
  trends: 'Trends & Dwell',
});

const LANE_CRUMB_LABELS: Readonly<Record<FlywheelLaneId, string>> = Object.freeze({
  submit: 'Submit Lane',
  promote: 'Promote Lane',
  breaker: 'Circuit Breaker',
  train: 'Merge Train',
});

const KPI_CRUMB_LABELS: Readonly<Record<FlywheelKpiExplainId, string>> = Object.freeze({
  queued: 'Queued',
  in_flight: 'In Flight',
  approved: 'Approved',
  promoting: 'Promoting',
  landed: 'Landed',
  cycle: 'Cycle Time',
  revision: 'Live Revision',
});

function setData(n: HTMLElement, key: string, val: string | null): void {
  if (val === null) {
    if (key in n.dataset) delete n.dataset[key];
  } else if (n.dataset[key] !== val) {
    n.dataset[key] = val;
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

function intCount(v: unknown): number {
  return typeof v === 'number' && Number.isFinite(v) && v > 0 ? Math.floor(v) : 0;
}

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

function formatRate(v: number | null | undefined): string {
  if (v === null || v === undefined || !Number.isFinite(v) || v <= 0) return '0';
  return formatNumber(v, { maxDecimals: v >= 10 ? 1 : 2 });
}

export function formatFlywheelTimeTick(tsMs: number, windowId: FlywheelWindowId): string {
  const dt = new Date(tsMs);
  if (!Number.isFinite(dt.getTime())) return '';
  const hh = String(dt.getHours()).padStart(2, '0');
  const mm = String(dt.getMinutes()).padStart(2, '0');
  if (windowId === '6h' || windowId === '24h') return `${hh}:${mm}`;
  return `${dt.getMonth() + 1}/${dt.getDate()} ${hh}:${mm}`;
}

export function formatFlywheelCountTick(v: number): string {
  return Number.isFinite(v) ? String(Math.round(v)) : '';
}

export function formatFlywheelRateTick(v: number): string {
  return Number.isFinite(v) ? formatNumber(v, { maxDecimals: 1 }) : '';
}

export function computeFlywheelYDomain(peak: number, kind: 'count' | 'rate'): [number, number] {
  const safe = Number.isFinite(peak) && peak > 0 ? peak : 0;
  if (kind === 'count') return [0, Math.max(4, Math.ceil(safe * 1.15))];
  return [0, safe <= 0 ? 1 : Math.ceil(safe * 1.2 * 10) / 10];
}

export function computeFlywheelXDomain(
  windowId: FlywheelWindowId,
  nowMs: number,
): [number, number] {
  const span = WINDOW_MS[windowId] ?? WINDOW_MS['24h'];
  const end = Number.isFinite(nowMs) && nowMs > 0 ? nowMs : Date.now();
  return [end - span, end];
}

/** Projects canonical 3-state verdict (`needs_you` | `swarm_working` | `healthy_idle`, §2.1). */
export function resolveFlywheelVerdict(data: FlywheelDashboardData): FlywheelVerdict {
  const v = data.verdict;
  const s = data.summary;
  const liveRev =
    v?.live_promoted_rev ??
    s.live_promoted_rev ??
    data.lane_health?.promote_lane?.live_promoted_rev ??
    data.lane_health?.promote_lane?.last_promoted_rev ??
    null;
  const binRev =
    v?.last_promoted_binary_rev ??
    s.last_promoted_binary_rev ??
    data.lane_health?.promote_lane?.last_promoted_binary_rev ??
    null;
  if (v && typeof v.state === 'string' && typeof v.headline === 'string') {
    const needs = intCount(v.needs_you_count);
    const blocking = intCount(v.blocking_count);
    const action = intCount(v.action_needed_count);
    return {
      ...v,
      needs_you_count: needs,
      blocking_count: blocking,
      action_needed_count: action,
      auto_fixing_count: intCount(v.auto_fixing_count),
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
  const ratePart = s.changes_per_hr > 0 ? ` · Shipping ${formatRate(s.changes_per_hr)}/hr` : '';
  const headline =
    state === 'needs_you'
      ? `${needs} ${needs === 1 ? 'needs' : 'need'} you${ratePart}`
      : state === 'swarm_working'
        ? `Swarm working · ${intCount(s.active_wip)} active${autoFix > 0 ? ` · ${autoFix} auto-fixing` : ''}${ratePart}`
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
  const s = data.summary;
  const working = intCount(s.working);
  const review = intCount(s.in_review);
  const approved = intCount(s.approved);
  const promoting = intCount(s.submitted);
  const active: string[] = [];
  if (working > 0) active.push(`${working} working`);
  if (review > 0) active.push(`${review} in review`);
  if (approved > 0) active.push(`${approved} approved`);
  if (promoting > 0) active.push(`${promoting} promoting`);
  const rate = Number.isFinite(s.changes_per_hr) && s.changes_per_hr > 0 ? formatRate(s.changes_per_hr) : '';
  if (active.length > 0) {
    return `Nothing needs you · ${active.join(', ')}${rate ? ` (${rate}/hr)` : ''}`;
  }
  const landed = intCount(s.landed_in_window);
  if (landed > 0) {
    return `Nothing needs you · ${landed} landed (${data.window}${rate ? `, ${rate}/hr` : ''})`;
  }
  return 'Nothing needs you · pipeline idle';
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

/** Algebraic `Queued` partition: `queued == ready + dag_waiting + attention_blocked + stopped` (§2.2). */
export function reconcileQueuedPartition(s: FlywheelDashboardSummary): {
  readonly total: number;
  readonly ready: number;
  readonly dagWaiting: number;
  readonly attentionBlocked: number;
  readonly stopped: number;
} {
  const total = intCount(s.queued);
  if (
    s.ready !== undefined ||
    s.dag_waiting !== undefined ||
    s.attention_blocked !== undefined ||
    s.stopped !== undefined
  ) {
    const ready = intCount(s.ready);
    const dagWaiting = intCount(s.dag_waiting);
    const attentionBlocked = intCount(s.attention_blocked);
    const stopped = intCount(s.stopped);
    const sum = ready + dagWaiting + attentionBlocked + stopped;
    return { total: sum > 0 || total === 0 ? sum : total, ready, dagWaiting, attentionBlocked, stopped };
  }
  const blocked = Math.min(total, intCount(s.blocked_count));
  return { total, ready: Math.max(0, total - blocked), dagWaiting: 0, attentionBlocked: blocked, stopped: 0 };
}

/** Builds exact algebraic KPI explain popover content (`explain-the-number.md`, §2.2, Edge Case #3). */
export function buildKpiExplainContent(
  data: FlywheelDashboardData,
  id: FlywheelKpiExplainId,
  health?: FlywheelHealthData | null,
): KpiExplainContent {
  const s = data.summary;
  const win = data.window;
  const scopeParts = [`Window: ${win}`];
  if (data.executor && data.executor !== 'all') scopeParts.push(`Executor: ${data.executor}`);
  if (data.source && data.source !== 'all') scopeParts.push(`Source: ${data.source}`);
  const scope = scopeParts.join(' · ');

  switch (id) {
    case 'queued': {
      const q = reconcileQueuedPartition(s);
      const triage = normalizeTriageCounts(data.triage_counts ?? s.triage_counts, s.pending_triage_count);
      const hTriage = normalizeTriageCounts(
        health?.triage_counts ?? data.health_triage_counts,
        health?.open_triage_count ?? 0,
      );
      const rows: KpiExplainRow[] = [
        { label: 'Ready to dispatch', value: String(q.ready) },
        { label: 'Waiting on dependencies (DAG)', value: String(q.dagWaiting) },
        { label: 'Needs attention / parked', value: String(q.attentionBlocked) },
        { label: 'Stopped', value: String(q.stopped) },
        { label: 'Partition sum', value: `${q.ready} + ${q.dagWaiting} + ${q.attentionBlocked} + ${q.stopped} = ${q.total}` },
      ];
      if (s.oldest_ready_age_ms != null) {
        rows.push({ label: 'Oldest runnable wait', value: formatDur(s.oldest_ready_age_ms) });
      }
      if (triage.pending + triage.fixing + triage.snoozed + triage.dismissed > 0) {
        rows.push({
          label: 'Triage bindings',
          value: `${triage.pending} pending · ${triage.fixing} fixing · ${triage.snoozed} snoozed · ${triage.dismissed} dismissed`,
        });
      }
      if (hTriage.pending + hTriage.fixing > 0) {
        rows.push({
          label: 'From health suites',
          value: `${hTriage.pending} pending · ${hTriage.fixing} fixing`,
        });
      }
      return {
        title: 'Queued',
        headline: `${q.total} queued tasks`,
        definition: 'Disjoint 4-way partition of live pre-work tasks. Healthy dependency waits never count as blockers.',
        scope: `Live snapshot · ${scope}`,
        rows,
      };
    }
    case 'in_flight': {
      const working = intCount(s.working);
      const review = intCount(s.in_review);
      const total = s.in_flight !== undefined ? intCount(s.in_flight) : working + review;
      const rows: KpiExplainRow[] = [
        { label: 'Working', value: String(working) },
        { label: 'In review', value: String(review) },
        { label: 'In Flight sum', value: `${working} + ${review} = ${total}` },
        { label: 'Total active WIP (all open stages)', value: String(intCount(s.active_wip)) },
      ];
      if (intCount(s.workers_max) > 0) {
        rows.push({
          label: 'Workers active / capacity',
          value: `${intCount(s.workers_active)} / ${intCount(s.workers_max)}`,
        });
      }
      if (s.reviewers_active !== undefined) {
        rows.push({ label: 'Reviewers active', value: String(intCount(s.reviewers_active)) });
      }
      return {
        title: 'In Flight',
        headline: `${total} tasks executing or in review`,
        definition: 'Live tasks actively assigned to workers (`in_progress`) plus tasks awaiting review (`in_review`).',
        scope: `Live snapshot · ${scope}`,
        rows,
      };
    }
    case 'approved': {
      const total = intCount(s.approved);
      const inBatch = intCount(s.approved_in_batch);
      const waiting = s.approved_waiting_batch !== undefined
        ? intCount(s.approved_waiting_batch)
        : Math.max(0, total - inBatch);
      const sl = data.lane_health?.submit_lane;
      const rows: KpiExplainRow[] = [
        { label: 'Assembled in active batch', value: String(inBatch) },
        { label: 'Waiting for next batch', value: String(waiting) },
        { label: 'Approved sum', value: `${inBatch} + ${waiting} = ${total}` },
        { label: 'Submit lane state', value: sl?.state ?? 'idle' },
      ];
      if (sl?.active_prep?.batch_id) {
        rows.push({
          label: 'Active batch',
          value: `#${sl.active_prep.batch_id} (${sl.active_prep.phase ?? 'preparing'})`,
        });
      }
      return {
        title: 'Approved',
        headline: `${total} approved awaiting submit`,
        definition: 'Reviewed tasks cleared to enter the merge-train submit lane.',
        scope: `Live snapshot · ${scope}`,
        rows,
      };
    }
    case 'promoting': {
      const total = intCount(s.submitted);
      const pl = data.lane_health?.promote_lane;
      const targets = countPromotingTargets(s.promoting_targets ?? pl?.promoting_targets);
      const tip = s.promoting_target_tip ?? pl?.target_tip ?? null;
      const live = s.live_promoted_rev ?? pl?.live_promoted_rev ?? pl?.last_promoted_rev ?? null;
      const bin = s.last_promoted_binary_rev ?? pl?.last_promoted_binary_rev ?? null;
      const rows: KpiExplainRow[] = [
        { label: 'Submitted tasks promoting', value: String(total) },
        { label: 'Distinct target revisions', value: String(targets) },
        { label: 'Target tip', value: tip ? `@${tip}` : '—' },
        { label: 'Live promoted revision', value: live ? `@${live}` : '—' },
        { label: 'Live binary revision', value: bin ? `@${bin}` : '—' },
      ];
      if (pl?.blocked_culprit_rev) {
        rows.push({ label: 'Blocked culprit revision', value: `@${pl.blocked_culprit_rev}` });
      }
      return {
        title: 'Promoting',
        headline: `${total} submitted in canary promotion`,
        definition: 'Submitted changes awaiting canary verification and promotion to the live runtime.',
        scope: `Live snapshot · ${scope}`,
        rows,
      };
    }
    case 'landed': {
      const landed = intCount(s.landed_in_window);
      const winHrs = (WINDOW_MS[win] ?? WINDOW_MS['24h']) / HOUR_MS;
      const tiers = s.landed_by_tier ?? {};
      const todayLocal = intCount(s.landed_today_local ?? s.landed_today);
      const noChange = intCount(s.closed_no_change_in_window);
      const rows: KpiExplainRow[] = [
        { label: `Landed in ${win} (numerator)`, value: String(landed) },
        { label: 'Window duration (denominator)', value: `${winHrs}h` },
        { label: `Average rate (${landed} / ${winHrs}h)`, value: `${formatRate(s.changes_per_hr)}/hr` },
        { label: 'Rolling rate (recent buckets)', value: `${formatRate(s.rolling_changes_per_hr)}/hr` },
        { label: 'Landed today (local midnight)', value: String(todayLocal) },
      ];
      if (s.landed_last_1h !== undefined) {
        rows.push({ label: 'Landed last 1h', value: String(intCount(s.landed_last_1h)) });
      }
      if (s.landed_all_time !== undefined) {
        rows.push({ label: 'Landed all-time', value: String(intCount(s.landed_all_time)) });
      }
      const tierSum =
        intCount(tiers['docs']) +
        intCount(tiers['ui']) +
        intCount(tiers['binary']) +
        intCount(tiers['other']);
      if (tierSum > 0) {
        rows.push({
          label: 'By tier',
          value: `Docs ${intCount(tiers['docs'])} · UI ${intCount(tiers['ui'])} · Binary ${intCount(tiers['binary'])}${intCount(tiers['other']) > 0 ? ` · Other ${intCount(tiers['other'])}` : ''}`,
        });
      }
      rows.push({ label: `Closed no-change in ${win} (excluded)`, value: String(noChange) });
      return {
        title: `Landed (${win})`,
        headline: `${landed} landed · ${formatRate(s.changes_per_hr)}/hr`,
        definition: 'Tasks that produced a verified landed change in the selected window. Duplicate/superseded no-change closures are tracked separately and never inflate throughput.',
        scope,
        rows,
      };
    }
    case 'cycle': {
      const n = intCount(s.cycle_sample_count ?? s.landed_in_window);
      const rows: KpiExplainRow[] = [
        { label: 'Median (p50)', value: n > 0 ? formatDur(s.median_cycle_ms) : '—' },
        { label: '90th percentile (p90)', value: n > 0 ? formatDur(s.p90_cycle_ms) : '—' },
        { label: `Sample count (N in ${win})`, value: String(n) },
      ];
      const post = s.post_recovery_cycle;
      if (post && intCount(post.sample_count) > 0) {
        rows.push({
          label: `Since recovery (N=${intCount(post.sample_count)})`,
          value: `p50 ${formatDur(post.median_ms)} · p90 ${formatDur(post.p90_ms)}`,
        });
      }
      return {
        title: `Cycle Time (${win})`,
        headline: n > 0 ? `p50 ${formatDur(s.median_cycle_ms)} · p90 ${formatDur(s.p90_cycle_ms)}` : 'No completed cycles in window',
        definition: 'End-to-end elapsed time from task creation to landed promotion over the N changes landed in the active window.',
        scope,
        rows,
      };
    }
    case 'revision': {
      const v = resolveFlywheelVerdict(data);
      const live = v.live_promoted_rev ?? s.live_promoted_rev ?? null;
      const bin = v.last_promoted_binary_rev ?? s.last_promoted_binary_rev ?? null;
      const tip = s.promoting_target_tip ?? data.lane_health?.promote_lane?.target_tip ?? null;
      const rows: KpiExplainRow[] = [
        { label: 'Live promoted revision', value: live ? `@${live}` : '—' },
        { label: 'Live compiled binary', value: bin ? `@${bin}` : '—' },
        { label: 'Next promoting tip', value: tip ? `@${tip}` : 'None queued' },
      ];
      if (live && bin && live > bin) {
        rows.push({ label: 'Fast-path delta', value: `Docs/UI @${live} ahead of binary @${bin}` });
      }
      return {
        title: 'Live Revision',
        headline: live ? `Live @${live}` : 'No promoted revision recorded',
        definition: 'Highest revision promoted to the running environment, tracking docs/UI fast-path promotions alongside full binary promotions.',
        scope: 'Live runtime provenance',
        rows,
      };
    }
  }
}

export type FlywheelControlTone = 'ok' | 'warn' | 'danger' | 'accent' | 'neutral';
export type FlywheelControlCmdId =
  | 'pause_dispatch'
  | 'resume_dispatch'
  | 'reset_breaker'
  | 'pause_submit'
  | 'resume_submit'
  | 'kick_submit'
  | 'pause_promote'
  | 'resume_promote'
  | 'kick_promote'
  | 'run_due_health'
  | 'open_resolved'
  | 'refresh';
export type FlywheelControlVariant = 'default' | 'primary' | 'danger';

export interface FlywheelControlActionSpec {
  readonly cmd: FlywheelControlCmdId;
  readonly slot: string;
  readonly label: string;
  readonly ariaLabel: string;
  readonly title: string;
  readonly disabled: boolean;
  readonly busy: boolean;
  readonly variant: FlywheelControlVariant;
  readonly icon?: 'refresh-cw';
}

export interface FlywheelControlNotice {
  readonly kind: 'offline' | 'readonly' | 'error';
  readonly tone: 'warn' | 'danger' | 'neutral';
  readonly text: string;
}

export interface FlywheelControlBreakerSpec {
  readonly title: string;
  readonly description: string;
  readonly action: FlywheelControlActionSpec;
}

export interface FlywheelControlStageSpec {
  readonly id: 'dispatch' | 'submit' | 'promote';
  readonly step: 1 | 2 | 3;
  readonly title: string;
  readonly statusLabel: string;
  readonly statusTone: FlywheelControlTone;
  readonly description: string;
  readonly actions: readonly FlywheelControlActionSpec[];
}

export interface FlywheelControlRowSpec {
  readonly id: 'health' | 'resolved' | 'refresh';
  readonly title: string;
  readonly description: string;
  readonly action: FlywheelControlActionSpec;
}

export interface FlywheelControlsModelInput {
  readonly data: FlywheelDashboardData | null;
  readonly health: FlywheelHealthData | null;
  readonly healthUnavailable: boolean;
  readonly healthRunningSuite: string | null;
  readonly hasControl: boolean;
  readonly hasRunHealth: boolean;
  readonly hasOpenResolved: boolean;
  readonly offline: boolean;
  readonly busyKey: string | null;
  readonly actionError: string | null;
  readonly loading: boolean;
  readonly revalidating: boolean;
  readonly fetchedAtMs: number | null;
  readonly nowMs: number;
  readonly includeView: boolean;
  readonly executor: string;
  readonly source: string;
}

export interface FlywheelControlsModel {
  readonly notices: readonly FlywheelControlNotice[];
  readonly breaker: FlywheelControlBreakerSpec | null;
  readonly stages: readonly FlywheelControlStageSpec[];
  readonly pipelineNote: string;
  readonly checks: readonly FlywheelControlRowSpec[];
  readonly refresh: FlywheelControlRowSpec | null;
  readonly sig: string;
}

const SNAPSHOT_AGE_BUCKET_MS = 15_000;

function formatControlsSnapshotAge(fetchedAtMs: number | null, nowMs: number): string {
  if (fetchedAtMs === null || !Number.isFinite(fetchedAtMs) || !Number.isFinite(nowMs)) {
    return 'Not synced yet.';
  }
  const age = Math.max(0, nowMs - fetchedAtMs);
  if (age < SNAPSHOT_AGE_BUCKET_MS) return 'Updated just now.';
  if (age < MINUTE_MS) return `Updated ${Math.floor(age / SNAPSHOT_AGE_BUCKET_MS) * 15}s ago.`;
  if (age < HOUR_MS) return `Updated ${Math.floor(age / MINUTE_MS)}m ago.`;
  if (age < DAY_MS) return `Updated ${Math.floor(age / HOUR_MS)}h ago.`;
  return `Updated ${Math.floor(age / DAY_MS)}d ago.`;
}

function actionSigPart(a: FlywheelControlActionSpec): string {
  return `${a.cmd}:${a.slot}:${a.label}:${a.ariaLabel}:${a.title}:${a.disabled ? 1 : 0}:${a.busy ? 1 : 0}:${a.variant}`;
}

/** Builds the grouped, state-aware Operator Controls view model for the mobile sheet and desktop popover. */
export function buildFlywheelControlsModel(input: FlywheelControlsModelInput): FlywheelControlsModel {
  const d = input.data;
  const cb = d?.lane_health?.circuit_breaker;
  const sl = d?.lane_health?.submit_lane;
  const pl = d?.lane_health?.promote_lane;
  const canCtrl = input.hasControl && !input.offline;
  const busyKey = input.busyKey;
  const gateReason = input.offline
    ? 'Needs connection'
    : !input.hasControl
      ? 'Read-only view'
      : null;

  const notices: FlywheelControlNotice[] = [];
  if (input.offline) {
    notices.push({
      kind: 'offline',
      tone: 'warn',
      text: 'Offline — live controls disabled. Needs connection.',
    });
  } else if (!input.hasControl) {
    notices.push({
      kind: 'readonly',
      tone: 'neutral',
      text: 'Read-only view — operator actions unavailable.',
    });
  }
  const errText = input.actionError?.trim() ?? '';
  if (errText) {
    notices.push({ kind: 'error', tone: 'danger', text: errText });
  }

  // Manual operator pauses set `circuit_open = true` with `state = "paused"` on the backend;
  // only surface the one-way breaker reset when a real failure breaker is open.
  const dispPaused =
    cb?.external_pause_active === true ||
    cb?.state === 'paused' ||
    cb?.state === 'paused_breaker_open';
  const breakerTripped = cb?.circuit_open === true && cb.state !== 'paused';
  const parkedN = intCount(cb?.parked_count ?? cb?.parked_items?.length);
  const resetBusy = busyKey === 'control:reset_breaker';
  const parkedPart = parkedN > 0 ? ` (${parkedN} parked)` : '';
  const breaker: FlywheelControlBreakerSpec | null = breakerTripped
    ? {
        title: 'Circuit breaker open',
        description: dispPaused
          ? `Tripped after repeated failures${parkedPart}. Reset clears the failure lock and resumes dispatch (asks to confirm).`
          : `Only P0 tasks start while tripped${parkedPart}. Reset clears the failure lock and resumes dispatch (asks to confirm).`,
        action: {
          cmd: 'reset_breaker',
          slot: 'breaker-reset',
          label: resetBusy ? 'Resetting…' : 'Reset breaker…',
          ariaLabel: 'Reset circuit breaker',
          title: gateReason ?? 'Confirm and clear the open circuit breaker',
          disabled: !canCtrl || resetBusy,
          busy: resetBusy,
          variant: 'danger',
        },
      }
    : null;

  // Stage 1: Dispatch
  const workingN = intCount(d?.summary.working);
  const readyN = d ? reconcileQueuedPartition(d.summary).ready : 0;
  const dispStatus: readonly [string, FlywheelControlTone] = !d
    ? ['Unknown', 'neutral']
    : breakerTripped && dispPaused
      ? ['Paused · Open', 'danger']
      : breakerTripped
        ? ['Breaker open', 'danger']
        : dispPaused
          ? ['Paused', 'warn']
          : parkedN > 0
            ? [`${parkedN} parked`, 'warn']
            : workingN > 0
              ? [`${workingN} working`, 'ok']
              : ['Active', 'ok'];
  const dispDesc = !d
    ? 'Starts workers on ready queued tasks.'
    : breakerTripped && dispPaused
      ? 'Paused and blocked by the open breaker above.'
      : breakerTripped
        ? 'Only P0 tasks start until the breaker above is reset.'
        : dispPaused
          ? `New dispatches are held${readyN > 0 ? ` (${readyN} ready)` : ''}.`
          : parkedN > 0 && workingN > 0
            ? `Starts workers on ready tasks (${workingN} working, ${readyN} ready).`
            : `Starts workers on ready queued tasks${readyN > 0 ? ` (${readyN} ready)` : ''}.`;
  const dispPausing = busyKey === 'control:pause_dispatch';
  const dispResuming = busyKey === 'control:resume_dispatch';
  const dispBusy = dispPausing || dispResuming;

  // Stage 2: Submit
  const subPaused = sl?.paused === true;
  const subQueued = intCount(sl?.queued ?? d?.summary.approved);
  const subBackoffMs =
    d && typeof sl?.backoff_until_ms === 'number' && sl.backoff_until_ms > d.now_ms
      ? sl.backoff_until_ms - d.now_ms
      : null;
  const subBackoff = !subPaused && !sl?.baseline_red && (sl?.state === 'backoff' || subBackoffMs !== null);
  const subPrep = sl?.active_prep ?? null;
  const subErrs = intCount(sl?.consecutive_errors);
  const subStatus: readonly [string, FlywheelControlTone] = !d
    ? ['Unknown', 'neutral']
    : subPaused
      ? ['Paused', 'warn']
      : sl?.baseline_red
        ? ['Baseline red', 'danger']
        : subBackoff
          ? ['Backoff', 'warn']
          : subPrep?.batch_id
            ? [`Batch #${subPrep.batch_id}`, subErrs > 0 ? 'warn' : 'accent']
            : subQueued > 0
              ? [`${subQueued} queued`, subErrs > 0 ? 'warn' : 'accent']
              : ['Idle', subErrs > 0 ? 'warn' : 'ok'];
  const subDesc = !d
    ? 'Batches, verifies, and lands approved changes.'
    : subPaused
      ? `Holding approved changes${subQueued > 0 ? ` (${subQueued} waiting)` : ''}. Resume to enable Run now.`
      : sl?.baseline_red
        ? 'Baseline checks are failing; new batches wait until green.'
        : subBackoff
          ? subBackoffMs !== null
            ? `Waiting ${formatDur(subBackoffMs)} after an error. Retry now clears the wait.`
            : 'Waiting after an error. Retry now clears the wait.'
          : subPrep?.batch_id
            ? `Batches and lands approved changes (${subPrep.phase ?? 'active'}${subQueued > 0 ? `, ${subQueued} queued` : ''}).`
            : 'Batches, verifies, and lands approved changes.';
  const subPausing = busyKey === 'control:pause_train:submit';
  const subResuming = busyKey === 'control:resume_train:submit';
  const subKicking = busyKey === 'control:kick_train:submit';
  const subBusy = subPausing || subResuming || subKicking;

  // Stage 3: Promote
  const promPaused = pl?.paused === true;
  const promCount = intCount(pl?.promoting ?? d?.summary.submitted);
  const promTip = d?.summary.promoting_target_tip ?? pl?.target_tip ?? null;
  const promLive = d?.summary.live_promoted_rev ?? pl?.live_promoted_rev ?? pl?.last_promoted_rev ?? null;
  const culprit = pl?.blocked_culprit_rev ?? null;
  const promStatus: readonly [string, FlywheelControlTone] = !d
    ? ['Unknown', 'neutral']
    : promPaused
      ? ['Paused', 'warn']
      : culprit
        ? ['Blocked', 'danger']
        : promCount > 0 && promTip
          ? [`To @${promTip}`, 'accent']
          : promCount > 0
            ? [`${promCount} active`, 'accent']
            : promLive
              ? [`Live @${promLive}`, 'ok']
              : ['Idle', 'ok'];
  const promDesc = !d
    ? 'Canary-checks landed changes and rolls them out live.'
    : promPaused
      ? `Holding live rollouts${promCount > 0 ? ` (${promCount} waiting)` : ''}. Resume to enable Run now.`
      : culprit
        ? `Blocked on @${culprit}. Open the Promote lane to override with a reason.`
        : promCount > 0 && promLive
          ? `Canary-checks and rolls out live (now @${promLive}).`
          : 'Canary-checks landed changes and rolls them out live.';
  const promPausing = busyKey === 'control:pause_train:promote';
  const promResuming = busyKey === 'control:resume_train:promote';
  const promKicking = busyKey === 'control:kick_train:promote';
  const promBusy = promPausing || promResuming || promKicking;

  const stages: readonly FlywheelControlStageSpec[] = [
    {
      id: 'dispatch',
      step: 1,
      title: 'Dispatch',
      statusLabel: dispStatus[0],
      statusTone: dispStatus[1],
      description: dispDesc,
      actions: [
        {
          cmd: dispPaused ? 'resume_dispatch' : 'pause_dispatch',
          slot: 'dispatch-toggle',
          label: dispPausing ? 'Pausing…' : dispResuming ? 'Resuming…' : dispPaused ? 'Resume' : 'Pause',
          ariaLabel: dispPaused ? 'Resume dispatch' : 'Pause dispatch',
          title:
            gateReason ??
            (dispPaused
              ? 'Resume starting workers on ready tasks'
              : 'Stop starting new tasks; active workers keep running'),
          disabled: !canCtrl || dispBusy,
          busy: dispBusy,
          variant: dispPaused ? 'primary' : 'default',
        },
      ],
    },
    {
      id: 'submit',
      step: 2,
      title: 'Submit',
      statusLabel: subStatus[0],
      statusTone: subStatus[1],
      description: subDesc,
      actions: [
        {
          cmd: 'kick_submit',
          slot: 'submit-kick',
          label: subKicking ? 'Starting…' : subBackoff ? 'Retry now' : 'Run now',
          ariaLabel: subBackoff ? 'Retry submit lane now' : 'Run submit lane now',
          title:
            gateReason ??
            (subPaused
              ? 'Resume Submit before running now'
              : 'Clear retry backoff and check approved changes now'),
          disabled: !canCtrl || subPaused || subBusy,
          busy: subKicking,
          variant: subBackoff ? 'primary' : 'default',
        },
        {
          cmd: subPaused ? 'resume_submit' : 'pause_submit',
          slot: 'submit-toggle',
          label: subPausing ? 'Pausing…' : subResuming ? 'Resuming…' : subPaused ? 'Resume' : 'Pause',
          ariaLabel: subPaused ? 'Resume submit lane' : 'Pause submit lane',
          title:
            gateReason ??
            (subPaused
              ? 'Resume landing approved changes'
              : 'Hold new submits after the current safe checkpoint'),
          disabled: !canCtrl || subBusy,
          busy: subPausing || subResuming,
          variant: subPaused ? 'primary' : 'default',
        },
      ],
    },
    {
      id: 'promote',
      step: 3,
      title: 'Promote',
      statusLabel: promStatus[0],
      statusTone: promStatus[1],
      description: promDesc,
      actions: [
        {
          cmd: 'kick_promote',
          slot: 'promote-kick',
          label: promKicking ? 'Starting…' : 'Run now',
          ariaLabel: 'Run promote lane now',
          title:
            gateReason ??
            (promPaused
              ? 'Resume Promote before running now'
              : 'Check and run the next live promotion step now'),
          disabled: !canCtrl || promPaused || promBusy,
          busy: promKicking,
          variant: 'default',
        },
        {
          cmd: promPaused ? 'resume_promote' : 'pause_promote',
          slot: 'promote-toggle',
          label: promPausing ? 'Pausing…' : promResuming ? 'Resuming…' : promPaused ? 'Resume' : 'Pause',
          ariaLabel: promPaused ? 'Resume promote lane' : 'Pause promote lane',
          title:
            gateReason ??
            (promPaused
              ? 'Resume rolling out landed changes'
              : 'Hold new rollouts after the current safe checkpoint'),
          disabled: !canCtrl || promBusy,
          busy: promPausing || promResuming,
          variant: promPaused ? 'primary' : 'default',
        },
      ],
    },
  ];

  const pipelineNote =
    'Pause stops new steps and lets active work finish. Run now skips wait timers and checks the queue immediately.';

  // Checks & Triage
  const h = input.health;
  let activeSuites = 0;
  let dueSuites = 0;
  if (h && !input.healthUnavailable && h.enabled !== false) {
    const hRev = h.live_promoted_rev ?? h.current_promoted_rev ?? promLive;
    const hNow = Number.isFinite(h.now_ms) ? h.now_ms : (d?.now_ms ?? input.nowMs);
    for (const suite of h.suites) {
      if (!isHealthSuiteActive(suite)) continue;
      activeSuites += 1;
      const fresh = evaluateHealthFreshness(suite, hNow, hRev);
      if (fresh.state === 'stale' || fresh.state === 'never' || fresh.fixPromotedSinceRun) {
        dueSuites += 1;
      }
    }
  }
  const noActiveSuites = h !== null && !input.healthUnavailable && (h.enabled === false || activeSuites === 0);
  const healthRunning = input.healthRunningSuite !== null;
  const healthDesc = healthRunning
    ? input.healthRunningSuite === '__due__'
      ? 'Running due checks now.'
      : 'A health check is running now.'
    : input.healthUnavailable
      ? 'Project Health is currently unavailable.'
      : noActiveSuites
        ? 'No active health suites configured.'
        : h !== null && dueSuites > 0
          ? `Runs overdue or changed suites (${dueSuites} of ${activeSuites} ${dueSuites === 1 ? 'needs' : 'need'} a run).`
          : h !== null
            ? `Runs overdue or changed suites (${activeSuites} active, current).`
            : 'Runs overdue or recently changed health suites.';
  const healthTitle = input.offline
    ? 'Needs connection'
    : !input.hasRunHealth
      ? 'Read-only view'
      : input.healthUnavailable
        ? 'Project Health unavailable'
        : noActiveSuites
          ? 'No active health suites'
          : healthRunning
            ? 'A health check is already running'
            : 'Run overdue and path-triggered health suites';

  const checks: FlywheelControlRowSpec[] = [
    {
      id: 'health',
      title: 'Health checks',
      description: healthDesc,
      action: {
        cmd: 'run_due_health',
        slot: 'health-run-due',
        label: healthRunning ? 'Running…' : 'Run due',
        ariaLabel: 'Run due health suites',
        title: healthTitle,
        disabled: !input.hasRunHealth || input.offline || input.healthUnavailable || noActiveSuites || healthRunning,
        busy: healthRunning,
        variant: 'default',
      },
    },
  ];

  if (d && input.hasOpenResolved) {
    const tc = normalizeTriageCounts(
      d.triage_counts ?? d.summary.triage_counts,
      d.summary.pending_triage_count,
    );
    const resolvedCount = tc.snoozed + tc.dismissed;
    if (resolvedCount > 0) {
      const parts: string[] = [];
      if (tc.snoozed > 0) parts.push(`${tc.snoozed} snoozed`);
      if (tc.dismissed > 0) parts.push(`${tc.dismissed} dismissed`);
      checks.push({
        id: 'resolved',
        title: 'Snoozed & dismissed',
        description: `${parts.join(' · ')} — review or reopen.`,
        action: {
          cmd: 'open_resolved',
          slot: 'triage-resolved',
          label: `View (${resolvedCount})`,
          ariaLabel: `View ${resolvedCount} snoozed and dismissed triage items`,
          title: 'Review and reopen snoozed or dismissed findings',
          disabled: false,
          busy: false,
          variant: 'default',
        },
      });
    }
  }

  const refreshing = input.loading || input.revalidating;
  const refresh: FlywheelControlRowSpec | null = input.includeView
    ? {
        id: 'refresh',
        title: 'Dashboard data',
        description: refreshing
          ? 'Syncing latest pipeline and health data…'
          : formatControlsSnapshotAge(input.fetchedAtMs, input.nowMs),
        action: {
          cmd: 'refresh',
          slot: 'view-refresh',
          label: refreshing ? 'Refreshing…' : 'Refresh',
          ariaLabel: 'Refresh Flywheel snapshot',
          title: 'Reload pipeline and health data',
          disabled: refreshing,
          busy: refreshing,
          variant: 'default',
          icon: 'refresh-cw',
        },
      }
    : null;

  const sigParts: string[] = [
    input.includeView ? 'v1' : 'v0',
    notices.map((n) => `${n.kind}:${n.tone}:${n.text}`).join('\x1f'),
    breaker ? `${breaker.title}:${breaker.description}:${actionSigPart(breaker.action)}` : '',
    ...stages.map(
      (s) => `${s.id}:${s.statusLabel}:${s.statusTone}:${s.description}:${s.actions.map(actionSigPart).join(',')}`,
    ),
    ...checks.map((c) => `${c.id}:${c.description}:${actionSigPart(c.action)}`),
    refresh ? `${refresh.description}:${actionSigPart(refresh.action)}` : '',
  ];
  if (input.includeView) {
    sigParts.push(
      input.executor,
      input.source,
      (d?.executors ?? []).map((e) => `${e.id}=${e.label}`).join('\x1f'),
      (d?.sources ?? []).map((s) => `${s.id}=${s.label}`).join('\x1f'),
    );
  }

  return {
    notices,
    breaker,
    stages,
    pipelineNote,
    checks,
    refresh,
    sig: sigParts.join('\x1e'),
  };
}

type MobileAuxSheetKind = 'controls' | 'window' | 'filters' | 'resolved';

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

interface AutoFixRowRefs {
  readonly row: HTMLElement;
  readonly title: HTMLElement;
  readonly meta: HTMLElement;
  readonly taskBtn: HTMLButtonElement;
  taskId: string;
}

interface ItemRowRefs {
  readonly row: HTMLElement;
  readonly prio: HTMLElement;
  readonly title: HTMLElement;
  readonly sub: HTMLElement;
  readonly stage: HTMLElement;
  readonly age: HTMLElement;
  readonly actions: HTMLElement;
  actionSig: string;
}

interface StageTileRefs {
  readonly wrap: HTMLElement;
  readonly btn: HTMLButtonElement;
  readonly label: HTMLElement;
  readonly count: HTMLElement;
  readonly sub: HTMLElement;
  readonly infoBtn: HTMLButtonElement;
}

interface LanePillRefs {
  readonly btn: HTMLButtonElement;
  readonly dot: HTMLElement;
  readonly name: HTMLElement;
  readonly val: HTMLElement;
}

interface LazyTrendsRefs {
  readonly body: HTMLElement;
  readonly pMeta: HTMLElement;
  readonly pPlot: ImpPlot;
  readonly tMeta: HTMLElement;
  readonly tPlot: ImpPlot;
  readonly dwellList: HTMLElement;
  readonly execList: HTMLElement;
  readonly sourceList: HTMLElement;
  pressureSig: string;
  throughputSig: string;
  tablesSig: string;
}

function ensureElements(): void {
  defineIcon();
  defineSkeleton();
  defineStateCard();
  if (typeof customElements !== 'undefined') {
    if (!customElements.get('imp-popover')) customElements.define('imp-popover', ImpPopover);
    if (!customElements.get('imp-drawer')) customElements.define('imp-drawer', ImpDrawer);
    if (!customElements.get('imp-sheet')) customElements.define('imp-sheet', ImpSheet);
  }
}

function isDiffViewAvailable(doc: Document): boolean {
  return Boolean(doc.querySelector?.('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
}

function formatCacheAge(ms: number): string {
  if (!Number.isFinite(ms) || ms < 1_000) return 'just now';
  return `${formatDur(ms)} ago`;
}

function markNeedsConnection(btn: HTMLButtonElement, offline: boolean, onlineTitle = ''): void {
  btn.title = offline ? 'Needs connection' : onlineTitle;
  setData(btn, 'offlineReason', offline ? 'Needs connection' : null);
}

function markOfflineTriageButton(
  btn: HTMLButtonElement,
  offline: boolean,
  queueable: boolean,
): void {
  if (!offline) {
    setData(btn, 'offlineReason', null);
    setData(btn, 'offlineQueueable', null);
    return;
  }
  if (queueable) {
    btn.title = 'Queues offline until reconnected';
    setData(btn, 'offlineReason', null);
    setData(btn, 'offlineQueueable', 'true');
  } else {
    markNeedsConnection(btn, true);
    setData(btn, 'offlineQueueable', null);
  }
}

function queuedActionLabel(action: FlywheelQueuedTriageEntry['action']): string {
  if (action === 'defer') return 'Snooze';
  if (action === 'reject') return 'Dismiss';
  return 'Reopen';
}

export function attentionDrawerTarget(it: FlywheelAttentionItem): FlywheelDrawerTarget | null {
  if (it.binding_id) return { kind: 'triage', id: it.binding_id };
  if (it.suite_id) return { kind: 'suite', id: it.suite_id };
  if (it.subject === 'lane:submit') return { kind: 'lane', id: 'submit' };
  if (it.subject === 'lane:promote') return { kind: 'lane', id: 'promote' };
  if (it.kind === 'breaker' || it.primary_action === 'reset_breaker' || it.primary_action === 'resume_dispatch') {
    return { kind: 'lane', id: 'breaker' };
  }
  if (it.kind === 'train') return { kind: 'lane', id: 'submit' };
  if (it.task_id) return { kind: 'task', id: it.task_id };
  return parseFlywheelDrawerTarget(it.subject);
}

/** 4-band Flywheel Desktop Control Plane custom element (`<imp-flywheel-view>`). */
export class ImpFlywheelView extends HTMLElement {
  private _cb: FlywheelViewCallbacks = {};
  private _data: FlywheelDashboardData | null = null;
  private _loading = true;
  private _loadingVisible = false;
  private _revalidating = false;
  private _error: string | null = null;
  private _actionError: string | null = null;
  private _actionErrorCode: string | null = null;
  private _lastNotice: string | null = null;
  private _dismissedNotice: string | null = null;
  private _lastStatusKind: 'offline' | 'reconnecting' | 'stale' | null = null;
  private _dismissedStatusKind: 'offline' | 'reconnecting' | 'stale' | null = null;
  private _busyKey: string | null = null;
  private _offline = false;
  private _connectionState: FlywheelConnectionState = 'live';
  private _fromCache = false;
  private _fetchedAtMs: number | null = null;
  private _lastSyncedAtMs: number | null = null;
  private _canQueueOfflineTriage = false;
  private _queuedTriage: readonly FlywheelQueuedTriageEntry[] = [];
  private _windowId: FlywheelWindowId = '24h';
  private _executor = 'all';
  private _source = 'all';
  private _stageFilter: FlywheelStageTileId | null = null;
  private _itemsTab: FlywheelItemsTabId = 'active';
  private _itemsOpen = false;
  private _itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
  private _trendsOpen = false;
  private _section: FlywheelSectionId = '';
  private _lastCrumbSig = '';
  private _showAllNeedsYou = false;
  private _autoFixOpen = false;
  private _armedKey: string | null = null;
  private _health: FlywheelHealthData | null = null;
  private _healthUnavailable = false;
  private _healthError: string | null = null;
  private _healthLoadingVisible = false;
  private _healthRunningSuite: string | null = null;
  private _healthDetailLoading = false;
  private _resolvedTriage: readonly FlywheelResolvedTriageItem[] | null = null;
  private _resolvedTriageLoading = false;
  private _dagPreview: FlywheelDagPreview | null = null;
  private _taskDetail: FlywheelTaskDetail | null = null;
  private _triageDetail: FlywheelTriageDetail | null = null;
  private _triageConflict: FlywheelViewStatePatch['triageConflict'] = null;
  private _drawerTarget: FlywheelDrawerTarget | null = null;
  private _drawerDocked = true;
  private _mobileLayout = false;
  private _mobileAuxSheet: MobileAuxSheetKind | null = null;
  private _mobileAuxOpener: HTMLElement | null = null;
  private _suppressAttentionClickUntilMs = 0;
  private _drawerOpener: HTMLElement | null = null;
  private _drawerClosingSync = false;
  private _drawerRenderKey = '';
  private _suiteTab: FlywheelSuiteDrawerTab = 'findings';
  private _suiteBaselineOpen = false;
  private _suiteFindingsPage = 1;
  private _suiteExpandedRunTs: number | null = null;
  private _triageDraftPriority: number | null = null;
  private _triageDraftExecutor = '';
  private _triageDraftReason = 'wont_fix';
  private _overrideDraftReason = '';
  private _overrideFocusPending = false;
  private _selectedNavKey: string | null = null;

  private _built = false;
  private _verdictDot: HTMLElement | null = null;
  private _verdictHeadline: HTMLElement | null = null;
  private _revBtn: HTMLButtonElement | null = null;
  private _syncChip: HTMLElement | null = null;
  private _winBtns = new Map<FlywheelWindowId, HTMLButtonElement>();
  private _mobileWinBtn: HTMLButtonElement | null = null;
  private _filterBtn: HTMLButtonElement | null = null;
  private _controlsBtn: HTMLButtonElement | null = null;
  private _refreshBtn: HTMLButtonElement | null = null;
  private _statusStrip: HTMLElement | null = null;
  private _statusStripText: HTMLElement | null = null;
  private _statusStripRetry: HTMLButtonElement | null = null;
  private _outboxBanner: HTMLElement | null = null;
  private _outboxBannerSig = '';
  private _noticeBar: HTMLElement | null = null;
  private _noticeText: HTMLElement | null = null;
  private _stateWrap: HTMLElement | null = null;
  private _stateCard: HTMLElement | null = null;
  private _stateCardActions: HTMLElement | null = null;
  private _skeletonStack: HTMLElement | null = null;
  private _mainStack: HTMLElement | null = null;
  private _calmCard: HTMLElement | null = null;
  private _calmDot: HTMLElement | null = null;
  private _calmText: HTMLElement | null = null;
  private _band1: HTMLElement | null = null;
  private _band1Title: HTMLElement | null = null;
  private _unparkAllBtn: HTMLButtonElement | null = null;
  private _resolvedBtn: HTMLButtonElement | null = null;
  private _attentionList: HTMLElement | null = null;
  private _attentionMoreBtn: HTMLButtonElement | null = null;
  private _attentionRefs = new Map<string, AttentionRowRefs>();
  private _stageRefs = new Map<FlywheelStageTileId, StageTileRefs>();
  private _laneRefs = new Map<FlywheelLaneId, LanePillRefs>();
  private _cycleName: HTMLElement | null = null;
  private _cycleText: HTMLElement | null = null;
  private _autoFixCard: HTMLElement | null = null;
  private _autoFixToggle: HTMLButtonElement | null = null;
  private _autoFixIcon: HTMLElement | null = null;
  private _autoFixLabel: HTMLElement | null = null;
  private _autoFixList: HTMLElement | null = null;
  private _autoFixRefs = new Map<string, AutoFixRowRefs>();
  private _healthCard: HTMLElement | null = null;
  private _healthRenderer = new FlywheelHealthRenderer();
  private _itemsCard: HTMLElement | null = null;
  private _itemsToggle: HTMLButtonElement | null = null;
  private _itemsIcon: HTMLElement | null = null;
  private _itemsSummary: HTMLElement | null = null;
  private _itemsBody: HTMLElement | null = null;
  private _itemsTabBtns = new Map<FlywheelItemsTabId, HTMLButtonElement>();
  private _itemsStageChip: HTMLButtonElement | null = null;
  private _itemsSearchInput: HTMLInputElement | null = null;
  private _searchClearChip: HTMLButtonElement | null = null;
  private _itemsList: HTMLElement | null = null;
  private _itemsEmpty: HTMLElement | null = null;
  private _itemsEmptyCard: HTMLElement | null = null;
  private _itemsEmptyActions: HTMLElement | null = null;
  private _itemsMoreBtn: HTMLButtonElement | null = null;
  private _itemRefs = new Map<string, ItemRowRefs>();
  private _trendsCard: HTMLElement | null = null;
  private _trendsToggle: HTMLButtonElement | null = null;
  private _trendsIcon: HTMLElement | null = null;
  private _trendsSummary: HTMLElement | null = null;
  private _lazyTrends: LazyTrendsRefs | null = null;
  private _workspace: HTMLElement | null = null;
  private _drawer: ImpDrawer | null = null;
  private _sheet: ImpSheet | null = null;
  private _drawerKicker: HTMLElement | null = null;
  private _drawerBody: HTMLElement | null = null;
  private _pop: ImpPopover | null = null;
  private _popBody: HTMLElement | null = null;
  private _popKind:
    | { readonly type: 'filters' }
    | { readonly type: 'controls' }
    | { readonly type: 'kpi'; readonly id: FlywheelKpiExplainId }
    | { readonly type: 'resolved' }
    | null = null;
  private _popControlsSig = '';
  private _sheetControlsSig = '';
  private _pendingControlFocusSlot: string | null = null;

  private _searchText = '';
  private _searchFilter = signal('');
  private _searchActive = signal(false);
  private _searchVersion = signal(0);
  private _disposeSearch: (() => void) | null = null;
  private _gestureAc: AbortController | null = null;

  connectedCallback(): void {
    if (!this._built) this._build();
    this._bindAttentionSwipe();
    this._disposeSearch?.();
    this._disposeSearch = registerPageSearch(this, {
      id: 'flywheel.dashboard',
      label: 'Search Flywheel',
      placeholder: 'Search flywheel or #tag…',
      version: this._searchVersion,
      filterActive: this._searchActive,
      getTags: () => FLYWHEEL_SEARCH_TAGS,
      getFilter: () => this._searchFilter.value,
      applyFilter: (q) => this._applySearchFilter(q),
      clearFilter: () => this._applySearchFilter(''),
      getItems: () => this._buildSearchItems(),
    });
    this._render();
  }

  connectedMoveCallback(): void {
    // Preserve mounted DOM, keyed maps, and anchored popovers across moveBefore().
  }

  disconnectedCallback(): void {
    this._gestureAc?.abort();
    this._gestureAc = null;
    this._disposeSearch?.();
    this._disposeSearch = null;
    this._lastCrumbSig = '';
    this.closeFilters();
    if (this._drawer?.open) {
      this._drawerClosingSync = true;
      this._drawer.close('programmatic', undefined, { restoreFocus: false });
      this._drawerClosingSync = false;
    }
    if (this._sheet?.open) {
      this._drawerClosingSync = true;
      this._sheet.close('programmatic');
      this._drawerClosingSync = false;
    }
  }

  private _bindAttentionSwipe(): void {
    this._gestureAc?.abort();
    this._gestureAc = null;
    const list = this._attentionList;
    if (!list) return;
    const ac = new AbortController();
    this._gestureAc = ac;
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
          !this._mobileLayout ||
          (this._offline && !this._canQueueOfflineTriage) ||
          !this._cb.onTriage ||
          !this._data
        ) {
          return false;
        }
        const t = ev.target instanceof Element ? ev.target : null;
        if (!t || t.closest('button, a, input, select, textarea')) return false;
        const row = t.closest<HTMLElement>('.fw-attention-row[data-swipe-snooze]');
        const bindingId = row?.dataset['swipeSnooze']?.trim() ?? '';
        const subject = row?.dataset['subject'] ?? '';
        const ref = subject ? this._attentionRefs.get(subject) : undefined;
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
        this._suppressAttentionClickUntilMs = Date.now() + 260;
        const commit =
          f.phase === 'end' &&
          computeFlywheelSwipeCommit(f.inlineDx, FLYWHEEL_SWIPE_THRESHOLD_PX) &&
          this._mobileLayout &&
          (!this._offline || this._canQueueOfflineTriage) &&
          Boolean(this._cb.onTriage) &&
          this._busyKey !== `triage:${bindingId}`;
        resetActive();
        const d = this._data;
        if (!commit || !d) return;
        const item = (d.attention_items ?? []).find(
          (it) => it.binding_id === bindingId && it.primary_action === 'accept_triage',
        );
        if (!item) return;
        if (!reduced) hapticTick('confirm');
        this._cb.onTriage?.({
          bindingId,
          action: 'defer',
          expectedRevision: this._lookupBindingRevision(bindingId, item.expected_revision),
          untilMs: d.now_ms + FLYWHEEL_MOBILE_SNOOZE_MS,
        });
      },
    });
  }

  private _syncSearchState(): void {
    const parts: string[] = [];
    if (this._stageFilter) parts.push(`#${this._stageFilter}`);
    else if (this._itemsTab === 'action') parts.push('#blocked');
    else if (this._itemsTab === 'deps') parts.push('#on_deps');
    else if (this._itemsTab === 'landed') parts.push('#landed');
    if (this._executor !== 'all') {
      const ex = sanitizeNodeSearchTag(`executor:${this._executor}`);
      if (ex) parts.push(`#${ex}`);
    }
    if (this._source !== 'all') {
      const src = sanitizeNodeSearchTag(`source:${this._source}`);
      if (src) parts.push(`#${src}`);
    }
    if (this._searchText) parts.push(this._searchText);
    const q = parts.join(' ');
    const active = q.length > 0;
    if (this._searchFilter.peek() !== q) this._searchFilter.value = q;
    if (this._searchActive.peek() !== active) this._searchActive.value = active;
    this._searchVersion.value = this._searchVersion.peek() + 1;
  }

  private _applySearchFilter(raw: string): void {
    const { tags, rest } = splitSearchTagTokens(raw);
    let nextStage: FlywheelStageTileId | null = null;
    let nextTab: FlywheelItemsTabId = 'active';
    let nextExec = 'all';
    let nextSrc = 'all';
    for (const t of tags) {
      if (
        t === 'queued' ||
        t === 'in_flight' ||
        t === 'approved' ||
        t === 'promoting' ||
        t === 'landed'
      ) {
        nextStage = t;
        nextTab = t === 'landed' ? 'landed' : 'active';
      } else if (t === 'submitted') {
        nextStage = 'promoting';
        nextTab = 'active';
      } else if (t === 'blocked') {
        nextStage = null;
        nextTab = 'action';
      } else if (t === 'on_deps') {
        nextStage = null;
        nextTab = 'deps';
      } else if (t.startsWith('executor:')) {
        nextExec = normalizeFlywheelFacet(t.slice('executor:'.length));
      } else if (t.startsWith('source:')) {
        nextSrc = normalizeFlywheelFacet(t.slice('source:'.length));
      }
    }
    const prevExec = this._executor;
    const prevSrc = this._source;
    this._stageFilter = nextStage;
    this._itemsTab = nextTab;
    this._searchText = rest.trim();
    this._executor = nextExec;
    this._source = nextSrc;
    this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
    if (nextStage || nextTab !== 'active' || this._searchText) this._itemsOpen = true;
    this._render();
    this._syncSearchState();
    if (
      nextExec === 'all' &&
      nextSrc === 'all' &&
      nextExec !== prevExec &&
      nextSrc !== prevSrc &&
      this._cb.onResetFilters
    ) {
      this._cb.onResetFilters();
    } else {
      if (nextExec !== prevExec) this._cb.onSelectExecutor?.(nextExec);
      if (nextSrc !== prevSrc) this._cb.onSelectSource?.(nextSrc);
    }
  }

  private _hasActiveItemsFilter(): boolean {
    return hasActiveFlywheelFilter({
      executor: this._executor,
      source: this._source,
      stageFilter: this._stageFilter,
      searchText: this._searchText,
    });
  }

  private _clearActiveFilters(): void {
    const hadFacet = this._executor !== 'all' || this._source !== 'all';
    const prevExec = this._executor;
    const prevSrc = this._source;
    this._stageFilter = null;
    this._searchText = '';
    if (this._itemsSearchInput) this._itemsSearchInput.value = '';
    this._executor = 'all';
    this._source = 'all';
    this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
    if (this._built) this._render();
    this._syncSearchState();
    if (hadFacet) {
      if (this._cb.onResetFilters) {
        this._cb.onResetFilters();
      } else {
        if (prevExec !== 'all') this._cb.onSelectExecutor?.('all');
        if (prevSrc !== 'all') this._cb.onSelectSource?.('all');
      }
    }
  }

  private _buildSearchItems(): readonly PageSearchItem[] {
    const d = this._data;
    if (!d) return [];
    const needle = this._searchText.toLowerCase();
    const matches = (hay: string): boolean => !needle || hay.toLowerCase().includes(needle);
    const out: PageSearchItem[] = [];

    // 1. Active `Needs You` items (`specs/flywheel.md` Keyboard & Omnibox Ergonomics)
    for (const att of d.attention_items ?? []) {
      const target = attentionDrawerTarget(att);
      if (!matches(`${att.subject} ${att.title} ${att.detail} ${att.kind}`)) continue;
      const tags: string[] = ['needs_you'];
      if (att.severity === 'blocking') tags.push('blocked');
      if (att.kind === 'triage' || att.binding_id) tags.push('triage');
      if (att.suite_id) tags.push('suite');
      if (att.kind === 'breaker' || att.kind === 'train') tags.push('lane');
      out.push({
        id: `flywheel:attention:${att.subject}`,
        label: att.title,
        description: att.detail,
        category: 'Needs You',
        icon: att.severity === 'blocking' ? 'shield-alert' : 'alert-triangle',
        badge: ATTENTION_KIND_LABELS[att.kind] ?? att.kind,
        keywords: [
          att.subject,
          att.kind,
          ...(att.task_id ? [att.task_id] : []),
          ...(att.binding_id ? [att.binding_id] : []),
          ...(att.suite_id ? [att.suite_id] : []),
        ],
        tags,
        scoreBoost: att.severity === 'blocking' ? 60 : 40,
        ...(target
          ? {
              onSelect: () => {
                const row = this._attentionRefs.get(att.subject)?.row ?? null;
                this.openDrawer(target, row);
              },
            }
          : {}),
        resolveTarget: () => {
          this._showAllNeedsYou = true;
          this._render();
          return this._attentionRefs.get(att.subject)?.row ?? this._band1;
        },
      });
    }

    // 2. `Project Health` suites + open rule/gate findings
    for (const suite of this._health?.suites ?? []) {
      const desc = describeHealthSuite(suite);
      const pres = presentHealthSuite(suite);
      const ruleIds = new Set<string>();
      for (const v of suite.open_violations) {
        const pv = parseHealthViolation(v);
        if (pv.gateId) ruleIds.add(pv.gateId);
      }
      if (matches(`${suite.suite_id} ${desc.title} ${pres.summary} ${[...ruleIds].join(' ')}`)) {
        const stags: string[] = ['suite'];
        if (pres.status === 'blocking_fail') stags.push('blocked', 'needs_you');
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
            const row = this._healthRenderer.focusSuite(suite.suite_id);
            this.openDrawer({ kind: 'suite', id: suite.suite_id }, row);
          },
          resolveTarget: () => this._healthRenderer.focusSuite(suite.suite_id) ?? this._healthCard,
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
          onSelect: () => this.openDrawer(fTarget, this._healthRenderer.focusSuite(suite.suite_id)),
        });
      }
    }

    // 3. Lanes & active merge-train batch
    const sl = d.lane_health?.submit_lane;
    const pl = d.lane_health?.promote_lane;
    const cb = d.lane_health?.circuit_breaker;
    const laneEntries: ReadonlyArray<{ id: FlywheelLaneId; label: string; sub: string }> = [
      { id: 'submit', label: 'Submit Lane', sub: sl?.state ?? 'idle' },
      { id: 'promote', label: 'Promote Lane', sub: pl?.state ?? 'idle' },
      { id: 'breaker', label: 'Dispatch & Circuit Breaker', sub: cb?.label ?? cb?.state ?? 'OK' },
      { id: 'train', label: `Merge Train (${d.window})`, sub: 'Batch pass rate & timings' },
    ];
    for (const le of laneEntries) {
      if (!matches(`${le.id} ${le.label} ${le.sub}`)) continue;
      out.push({
        id: `flywheel:lane:${le.id}`,
        label: le.label,
        description: le.sub,
        category: 'Lanes',
        icon: 'pinwheel',
        badge: 'Lane',
        keywords: [le.id, `lane:${le.id}`],
        tags: ['lane'],
        onSelect: () => this.openDrawer({ kind: 'lane', id: le.id }, this._laneRefs.get(le.id)?.btn),
        resolveTarget: () => this._laneRefs.get(le.id)?.btn ?? null,
      });
    }
    if (sl?.active_prep?.batch_id && matches(`batch ${sl.active_prep.batch_id} ${sl.active_prep.phase ?? ''}`)) {
      const bid = sl.active_prep.batch_id;
      out.push({
        id: `flywheel:batch:${bid}`,
        label: `Batch #${bid}`,
        description: `Submit lane · ${sl.active_prep.phase ?? 'active'}`,
        category: 'Lanes',
        icon: 'pinwheel',
        badge: 'Batch',
        keywords: [bid, `batch:${bid}`, 'merge-train'],
        tags: ['lane'],
        onSelect: () =>
          this.openDrawer({ kind: 'lane', id: 'submit', batchId: bid }, this._laneRefs.get('submit')?.btn),
      });
    }

    // 4. KPI reconciliation breakdowns
    const kpiEntries: ReadonlyArray<{ id: FlywheelKpiExplainId; label: string }> = [
      { id: 'queued', label: 'Queued KPI' },
      { id: 'in_flight', label: 'In Flight KPI' },
      { id: 'approved', label: 'Approved KPI' },
      { id: 'promoting', label: 'Promoting KPI' },
      { id: 'landed', label: `Landed (${d.window}) KPI` },
      { id: 'cycle', label: `Cycle Time (${d.window}) KPI` },
    ];
    for (const ke of kpiEntries) {
      if (!matches(`${ke.id} ${ke.label} kpi explain`)) continue;
      out.push({
        id: `flywheel:kpi:${ke.id}`,
        label: ke.label,
        description: `Reconciled breakdown (${ke.id})`,
        category: 'Metrics',
        icon: 'info',
        badge: 'KPI',
        keywords: [ke.id, `kpi:${ke.id}`, 'explain'],
        tags: ['kpi'],
        onSelect: () => this.openDrawer({ kind: 'kpi', id: ke.id }, this._resolveOpenerForTarget({ kind: 'kpi', id: ke.id })),
      });
    }

    // 5. Pipeline items
    for (const it of d.items.slice(0, 200)) {
      if (!matches(`${it.id} ${it.title} ${it.executor_label} ${it.source_label} ${it.change_ref ?? ''}`)) {
        continue;
      }
      out.push({
        id: `flywheel:item:${it.id}`,
        label: it.title || it.id,
        description: [it.id, it.executor_label, it.change_ref ?? ''].filter(Boolean).join(' · '),
        category: 'Pipeline Items',
        icon: it.queued_bucket === 'attention_blocked' ? 'alert-triangle' : 'pinwheel',
        badge: formatFlywheelStageLabel(it.stage, it.stage_label),
        keywords: [
          it.id,
          it.executor_id,
          it.source_id,
          it.stage,
          ...(it.change_ref ? [it.change_ref] : []),
        ],
        tags: collectFlywheelItemSearchTags(it),
        onSelect: () => {
          this._itemsOpen = true;
          this._render();
          this.openDrawer({ kind: 'task', id: it.id }, this._itemRefs.get(it.id)?.row ?? this._itemsToggle);
        },
        resolveTarget: () => {
          this._itemsOpen = true;
          this._render();
          return this._itemRefs.get(it.id)?.row ?? this._itemsToggle;
        },
      });
    }

    // 6. Capability-gated operator commands
    if (this._cb.onControl && !this._offline) {
      const dispPaused = cb?.external_pause_active === true;
      const subPaused = sl?.paused === true;
      const promPaused = pl?.paused === true;
      const cmds: Array<{ id: string; label: string; desc: string; run: () => void }> = [
        {
          id: dispPaused ? 'resume_dispatch' : 'pause_dispatch',
          label: dispPaused ? 'Resume dispatch' : 'Pause dispatch',
          desc: dispPaused ? 'Re-enable automated task dispatch' : 'Pause new automated task dispatch',
          run: () => this._cb.onControl?.({ action: dispPaused ? 'resume_dispatch' : 'pause_dispatch' }),
        },
        {
          id: subPaused ? 'resume_submit' : 'pause_submit',
          label: subPaused ? 'Resume submit lane' : 'Pause submit lane',
          desc: 'Toggle merge-train submit lane',
          run: () => this._cb.onControl?.({ action: subPaused ? 'resume_train' : 'pause_train', lane: 'submit' }),
        },
        {
          id: promPaused ? 'resume_promote' : 'pause_promote',
          label: promPaused ? 'Resume promote lane' : 'Pause promote lane',
          desc: 'Toggle live promotion lane',
          run: () => this._cb.onControl?.({ action: promPaused ? 'resume_train' : 'pause_train', lane: 'promote' }),
        },
      ];
      if (!subPaused) {
        cmds.push({
          id: 'kick_submit',
          label: 'Kick merge train (submit)',
          desc: 'Trigger immediate submit-lane evaluation',
          run: () => this._cb.onControl?.({ action: 'kick_train', lane: 'submit' }),
        });
      }
      if (!promPaused) {
        cmds.push({
          id: 'kick_promote',
          label: 'Kick promote lane',
          desc: 'Trigger immediate promote-lane evaluation',
          run: () => this._cb.onControl?.({ action: 'kick_train', lane: 'promote' }),
        });
      }
      if (cb?.circuit_open) {
        cmds.push({
          id: 'reset_breaker',
          label: 'Reset circuit breaker',
          desc: 'Confirm & clear open global circuit breaker',
          run: () => this._cb.onControl?.({ action: 'reset_breaker', confirmed: true }),
        });
      }
      for (const c of cmds) {
        if (!matches(`${c.id} ${c.label} ${c.desc}`)) continue;
        out.push({
          id: `flywheel:cmd:${c.id}`,
          label: c.label,
          description: c.desc,
          category: 'Commands',
          icon: 'pinwheel',
          badge: 'Action',
          keywords: [c.id, 'control'],
          tags: ['command'],
          onSelect: c.run,
        });
      }
    }
    if (
      this._cb.onRunHealth &&
      !this._offline &&
      this._healthRunningSuite === null &&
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
        onSelect: () => this._cb.onRunHealth?.({ onlyDue: true }),
      });
    }
    return out;
  }

  setCallbacks(cb: FlywheelViewCallbacks): void {
    this._cb = cb;
    if (this._built) this._render();
  }

  setState(patch: FlywheelViewStatePatch): void {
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
    if (patch.loading !== undefined) this._loading = patch.loading;
    if (patch.loadingVisible !== undefined) this._loadingVisible = patch.loadingVisible;
    if (patch.revalidating !== undefined) this._revalidating = patch.revalidating;
    if (patch.error !== undefined) this._error = patch.error;
    if (patch.actionError !== undefined) {
      this._actionError = patch.actionError;
      if (patch.actionError === null && patch.actionErrorCode === undefined) {
        this._actionErrorCode = null;
      }
    }
    if (patch.actionErrorCode !== undefined) this._actionErrorCode = patch.actionErrorCode;
    if (patch.busyKey !== undefined) this._busyKey = patch.busyKey;
    if (patch.offline !== undefined) {
      this._offline = patch.offline;
      if (patch.connectionState === undefined) {
        this._connectionState = patch.offline ? 'offline' : 'live';
      }
    }
    if (patch.connectionState !== undefined) {
      this._connectionState = patch.connectionState;
      if (patch.offline === undefined) {
        this._offline = patch.connectionState !== 'live';
      }
    }
    if (patch.fromCache !== undefined) this._fromCache = patch.fromCache;
    if (patch.fetchedAtMs !== undefined) this._fetchedAtMs = patch.fetchedAtMs;
    if (patch.lastSyncedAtMs !== undefined) this._lastSyncedAtMs = patch.lastSyncedAtMs;
    if (patch.canQueueOfflineTriage !== undefined) {
      this._canQueueOfflineTriage = patch.canQueueOfflineTriage;
    }
    if (patch.queuedTriage !== undefined) this._queuedTriage = patch.queuedTriage;
    if (patch.windowId !== undefined) this._windowId = patch.windowId;
    if (patch.executor !== undefined) this._executor = normalizeFlywheelFacet(patch.executor);
    if (patch.source !== undefined) this._source = normalizeFlywheelFacet(patch.source);
    if (patch.stageFilter !== undefined) {
      this._stageFilter = patch.stageFilter;
      if (patch.stageFilter) {
        this._itemsOpen = true;
        this._itemsTab = patch.stageFilter === 'landed' ? 'landed' : 'active';
      }
    }
    if (patch.section !== undefined) {
      this._section = patch.section;
      if (patch.section === 'trends') this._trendsOpen = true;
      else if (patch.section === 'items') this._itemsOpen = true;
      else if (patch.section === 'attention') this._showAllNeedsYou = true;
    }
    if (patch.health !== undefined) this._health = patch.health;
    if (patch.healthUnavailable !== undefined) this._healthUnavailable = patch.healthUnavailable;
    if (patch.healthError !== undefined) this._healthError = patch.healthError;
    if (patch.healthLoadingVisible !== undefined) {
      this._healthLoadingVisible = patch.healthLoadingVisible;
    }
    if (patch.healthRunningSuite !== undefined) this._healthRunningSuite = patch.healthRunningSuite;
    if (patch.healthDetailLoading !== undefined) this._healthDetailLoading = patch.healthDetailLoading;
    if (patch.resolvedTriage !== undefined) this._resolvedTriage = patch.resolvedTriage;
    if (patch.resolvedTriageLoading !== undefined) {
      this._resolvedTriageLoading = patch.resolvedTriageLoading;
    }
    if (patch.dagPreview !== undefined) this._dagPreview = patch.dagPreview;
    if (patch.taskDetail !== undefined) this._taskDetail = patch.taskDetail;
    if (patch.triageDetail !== undefined) this._triageDetail = patch.triageDetail;
    if (patch.triageConflict !== undefined) this._triageConflict = patch.triageConflict;
    if (patch.drawerDocked !== undefined) this._drawerDocked = patch.drawerDocked;
    if (patch.mobileLayout !== undefined && patch.mobileLayout !== this._mobileLayout) {
      this._mobileLayout = patch.mobileLayout;
      this._drawerRenderKey = '';
      this._popControlsSig = '';
      this._sheetControlsSig = '';
      this._pendingControlFocusSlot = null;
      if (this._mobileLayout) {
        this._popKind = null;
        if (this._pop?.open) this._pop.hide();
      } else {
        this._mobileAuxSheet = null;
        this._mobileAuxOpener = null;
      }
    }
    if (patch.drawerTarget !== undefined) {
      this._setDrawerTargetInternal(patch.drawerTarget, null, false);
    } else if (patch.focusTarget !== undefined && patch.focusTarget !== null) {
      const parsed = parseFlywheelDrawerTarget(patch.focusTarget);
      if (parsed) this._setDrawerTargetInternal(parsed, null, false);
    }

    if (!this._built && this.isConnected) this._build();
    if (this._built) this._render();

    if (patch.focusTarget) this.resolveFocusElement(patch.focusTarget);
  }

  get drawerTarget(): FlywheelDrawerTarget | null {
    return this._drawerTarget;
  }

  get drawerOpen(): boolean {
    return Boolean(
      (this._drawerTarget && (this._drawer?.open || this._sheet?.open)) ||
        (this._mobileAuxSheet && this._sheet?.open),
    );
  }

  get sheetOpen(): boolean {
    return Boolean(this._sheet?.open && (this._drawerTarget !== null || this._mobileAuxSheet !== null));
  }

  get mobileLayout(): boolean {
    return this._mobileLayout;
  }

  get selectedRowKey(): string | null {
    return this._selectedNavKey;
  }

  setDrawerDocked(docked: boolean): void {
    if (this._drawerDocked === docked) return;
    this._drawerDocked = docked;
    if (this._built) this._syncDrawerChrome();
  }

  setMobileLayout(mobile: boolean): void {
    if (this._mobileLayout === mobile) return;
    this.setState({ mobileLayout: mobile });
  }

  /** Opens or updates the unified detail surface (`<imp-drawer>` on desktop/tablet, `<imp-sheet>` on mobile). */
  openDrawer(
    target: FlywheelDrawerTarget,
    opener?: HTMLElement | null,
    opts?: { readonly emit?: boolean; readonly focusDrawer?: boolean },
  ): void {
    this.closeFilters();
    this._mobileAuxSheet = null;
    this._mobileAuxOpener = null;
    const changed = this._setDrawerTargetInternal(target, opener ?? null, opts?.emit !== false);
    if (this._built) this._render();
    if (opts?.focusDrawer && (changed || opener)) {
      if (!this._mobileLayout && this._drawer?.open && this._drawerDocked) {
        const initial =
          this._drawer.querySelector<HTMLElement>(
            '[data-initial-focus], .fw-drawer-tab[aria-selected="true"], .fw-drawer-body button:not([disabled]), .imp-drawer-close',
          ) ?? null;
        initial?.focus({ preventScroll: true });
      } else if (this._mobileLayout && this._sheet?.open) {
        const initial =
          this._sheet.querySelector<HTMLElement>(
            '[data-initial-focus], .fw-drawer-tab[aria-selected="true"], .fw-drawer-body button:not([disabled]), .imp-sheet-close',
          ) ?? null;
        initial?.focus({ preventScroll: true });
      }
    }
  }

  /** Closes the active detail `<imp-drawer>` or `<imp-sheet>`, clears `focus=`, and restores opener focus. */
  closeDrawer(opts?: { readonly emit?: boolean; readonly restoreFocus?: boolean }): boolean {
    const hadAux = this._mobileAuxSheet !== null;
    const hadTarget = this._drawerTarget !== null;
    const had = hadAux || hadTarget || Boolean(this._drawer?.open) || Boolean(this._sheet?.open);
    if (!had) return false;
    const restore = opts?.restoreFocus !== false;
    if (hadAux && !hadTarget) {
      const auxOpener = this._mobileAuxOpener;
      this._mobileAuxSheet = null;
      this._mobileAuxOpener = null;
      this._drawerRenderKey = '';
      this._sheetControlsSig = '';
      this._pendingControlFocusSlot = null;
      this._armedKey = null;
      if (this._sheet?.open) {
        this._drawerClosingSync = true;
        this._sheet.close('programmatic');
        this._drawerClosingSync = false;
      }
      if (this._built) this._render();
      if (restore) this._ensureRestoredFocus(auxOpener, null);
      return true;
    }
    const prevTarget = this._drawerTarget;
    const opener = this._drawerOpener;
    const wasDocked = !this._mobileLayout && this._drawerDocked;
    const wasSheet = Boolean(this._sheet?.open);
    this._mobileAuxSheet = null;
    this._mobileAuxOpener = null;
    this._drawerTarget = null;
    this._drawerOpener = null;
    this._drawerRenderKey = '';
    this._overrideDraftReason = '';
    this._overrideFocusPending = false;
    if (this._armedKey?.startsWith('drawer_')) this._armedKey = null;
    if (this._dagPreview) this._dagPreview = null;
    if (this._drawer?.open) {
      this._drawerClosingSync = true;
      this._drawer.close('programmatic', undefined, { restoreFocus: restore && !wasDocked });
      this._drawerClosingSync = false;
    }
    if (this._sheet?.open) {
      this._drawerClosingSync = true;
      this._sheet.close('programmatic');
      this._drawerClosingSync = false;
    }
    if (this._built) this._render();
    if (opts?.emit !== false) this._cb.onDrawerChange?.(null);
    if (restore) {
      if (wasDocked) this._restoreOpenerFocus(opener, prevTarget);
      else if (wasSheet) this._ensureRestoredFocus(opener, prevTarget);
    }
    return true;
  }

  private _openAuxSheet(kind: MobileAuxSheetKind, opener: HTMLElement): void {
    if (this._mobileAuxSheet === kind && this._sheet?.open) {
      this.closeDrawer({ emit: false, restoreFocus: true });
      return;
    }
    const hadCanonical = this._drawerTarget !== null;
    if (hadCanonical) {
      this._drawerTarget = null;
      this._drawerOpener = null;
      this._overrideDraftReason = '';
      this._overrideFocusPending = false;
      this._dagPreview = null;
      this._cb.onDrawerChange?.(null);
    }
    this._armedKey = null;
    this._mobileAuxSheet = kind;
    this._mobileAuxOpener = opener;
    this._drawerRenderKey = '';
    this._sheetControlsSig = '';
    this._pendingControlFocusSlot = null;
    const wasOpen = Boolean(this._sheet?.open);
    if (this._built) this._render();
    if (this._sheet?.open) {
      if (wasOpen && kind === 'controls') {
        this._sheet.snapTo(FLYWHEEL_MOBILE_SHEET_DETENTS[1] ?? FLYWHEEL_MOBILE_SHEET_DETENTS[0]!);
      }
      const initial =
        (kind === 'window' || kind === 'filters'
          ? this._sheet.querySelector<HTMLElement>('.fw-drawer-body button[data-active="true"]:not([disabled])')
          : null) ??
        this._sheet.querySelector<HTMLElement>('.fw-drawer-body button:not([disabled])') ??
        this._sheet.querySelector<HTMLElement>('.imp-sheet-close') ??
        null;
      initial?.focus({ preventScroll: true });
    }
  }

  private _ensureRestoredFocus(
    opener: HTMLElement | null,
    prevTarget: FlywheelDrawerTarget | null,
  ): void {
    const doc = this.ownerDocument;
    const active = doc.activeElement;
    if (opener && opener.isConnected && !this._isHiddenInView(opener)) {
      if (active === opener || (active instanceof HTMLElement && opener.contains(active))) return;
      this._restoreOpenerFocus(opener, prevTarget);
      return;
    }
    if (
      active instanceof HTMLElement &&
      active !== doc.body &&
      active !== doc.documentElement &&
      active.isConnected &&
      !this._isHiddenInView(active) &&
      !this._sheet?.contains(active) &&
      !this._drawer?.contains(active)
    ) {
      return;
    }
    this._restoreOpenerFocus(opener, prevTarget);
  }

  private _setDrawerTargetInternal(
    next: FlywheelDrawerTarget | null,
    opener: HTMLElement | null,
    emit: boolean,
  ): boolean {
    const same = sameFlywheelDrawerTarget(this._drawerTarget, next);
    if (opener && !this._drawer?.contains(opener) && !this._sheet?.contains(opener)) {
      this._drawerOpener = opener;
    } else if (next && !this._drawerOpener && this._built) {
      this._drawerOpener = this._resolveOpenerForTarget(next);
    }
    if (same) return false;
    this._drawerTarget = next;
    this._drawerRenderKey = '';
    this._armedKey = null;
    this._dagPreview = null;
    this._suiteTab = 'findings';
    this._suiteBaselineOpen = false;
    this._suiteFindingsPage = 1;
    this._suiteExpandedRunTs = null;
    this._triageDraftPriority = null;
    this._triageDraftExecutor = '';
    this._triageDraftReason = 'wont_fix';
    this._overrideDraftReason = '';
    if (!next) this._overrideFocusPending = false;
    if (emit) {
      if (next?.kind === 'suite') this._cb.onSelectSuite?.(next.id);
      this._cb.onDrawerChange?.(next);
    }
    return true;
  }

  private _resolveOpenerForTarget(target: FlywheelDrawerTarget | null): HTMLElement | null {
    if (!target || !this._built) return null;
    switch (target.kind) {
      case 'lane':
        return this._laneRefs.get(target.id)?.btn ?? null;
      case 'suite': {
        const row = this._healthRenderer.focusSuite(target.id);
        return row?.querySelector<HTMLElement>('.fw-suite-title, button') ?? row;
      }
      case 'kpi': {
        if (target.id === 'revision') return this._revBtn;
        if (target.id === 'cycle') return this.querySelector<HTMLElement>('.fw-cycle-pill');
        const stRef = this._stageRefs.get(target.id);
        return (this._mobileLayout ? stRef?.btn : stRef?.infoBtn) ?? null;
      }
      case 'triage': {
        for (const ref of this._attentionRefs.values()) {
          if (ref.row.dataset['fwNav'] === `triage:${target.id}`) return ref.row;
        }
        return null;
      }
      case 'task': {
        for (const ref of this._attentionRefs.values()) {
          if (ref.row.dataset['fwNav'] === `task:${target.id}`) return ref.row;
        }
        return this._itemRefs.get(target.id)?.row ?? null;
      }
      default:
        return null;
    }
  }

  private _restoreOpenerFocus(
    opener: HTMLElement | null,
    prevTarget: FlywheelDrawerTarget | null,
  ): void {
    const candidate =
      (opener && opener.isConnected && !this._isHiddenInView(opener) ? opener : null) ??
      this._resolveOpenerForTarget(prevTarget) ??
      this._collectNavigableRows()[0] ??
      (this._mobileLayout ? this._controlsBtn : this._refreshBtn) ??
      this._controlsBtn ??
      this._refreshBtn;
    if (!candidate || !candidate.isConnected) return;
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

  private _isHiddenInView(node: HTMLElement): boolean {
    for (let cur: HTMLElement | null = node; cur && cur !== this; cur = cur.parentElement) {
      if (cur.hidden || cur.hasAttribute('hidden')) return true;
    }
    return false;
  }

  private _collectNavigableRows(): HTMLElement[] {
    if (!this._mainStack || this._mainStack.hidden) return [];
    const out: HTMLElement[] = [];
    for (const row of this._mainStack.querySelectorAll<HTMLElement>('[data-fw-nav]')) {
      if (!row.dataset['fwNav']) continue;
      if (this._isHiddenInView(row)) continue;
      out.push(row);
    }
    return out;
  }

  private _syncNavSelection(rows?: readonly HTMLElement[]): void {
    if (!this._mainStack) return;
    const key = this._selectedNavKey;
    const all = rows ?? this._mainStack.querySelectorAll<HTMLElement>('[data-fw-nav]');
    let found = false;
    for (const row of all) {
      const sel = key !== null && !found && row.dataset['fwNav'] === key && !this._isHiddenInView(row);
      if (sel) found = true;
      setData(row, 'fwSelected', sel ? 'true' : null);
    }
    if (key !== null && !found) this._selectedNavKey = null;
  }

  /** Moves `j`/`k` row selection across visible rows in Bands 1, 3, and open Band 4a. */
  moveRowCursor(delta: 1 | -1): boolean {
    if (!this._built) return false;
    const rows = this._collectNavigableRows();
    if (rows.length === 0) {
      this._selectedNavKey = null;
      return false;
    }
    const curIdx = this._selectedNavKey
      ? rows.findIndex((r) => r.dataset['fwNav'] === this._selectedNavKey)
      : -1;
    const nextIdx =
      curIdx < 0
        ? delta > 0
          ? 0
          : rows.length - 1
        : Math.max(0, Math.min(rows.length - 1, curIdx + delta));
    const target = rows[nextIdx]!;
    this._selectedNavKey = target.dataset['fwNav'] ?? null;
    this._syncNavSelection(rows);
    if (target.tabIndex < 0) target.tabIndex = -1;
    target.focus();
    return true;
  }

  /** Opens or updates the right `<imp-drawer>` for the active `j`/`k` row (`Enter`). */
  activateRowCursor(): boolean {
    if (!this._built || !this._selectedNavKey) return false;
    const rows = this._collectNavigableRows();
    const row = rows.find((r) => r.dataset['fwNav'] === this._selectedNavKey) ?? null;
    if (!row) return false;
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
      (this._selectedNavKey ? parseFlywheelDrawerTarget(this._selectedNavKey) : null) ??
      (this._drawerTarget?.kind === 'suite' ? this._drawerTarget : null);
    if (
      focused?.kind === 'suite' &&
      this._cb.onRunHealth &&
      !this._offline &&
      this._healthRunningSuite === null
    ) {
      const suite = this._health?.suites.find((s) => s.suite_id === focused.id);
      if (suite && suite.configured !== false && suite.enabled !== false) {
        this._cb.onRunHealth({ suiteId: suite.suite_id });
        return true;
      }
    }
    if (this._cb.onRefresh) {
      this._cb.onRefresh();
      return true;
    }
    return false;
  }

  /** Fallback `/` search focus when no enclosing Workbench `PageSearchHost` is mounted. */
  focusInlineSearch(): boolean {
    if (!this._built || !this._itemsSearchInput) return false;
    this.closeFilters();
    if (!this._itemsOpen) {
      this._itemsOpen = true;
      this._render();
    }
    this._itemsSearchInput.focus({ preventScroll: true });
    this._itemsSearchInput.select();
    return true;
  }

  /** Returns true when a double-tap confirmation is currently armed (disarmed first on `Escape`). */
  disarmPendingConfirm(): boolean {
    let disarmed = false;
    if (this._armedKey !== null) {
      this._armedKey = null;
      disarmed = true;
    }
    if (this._healthRenderer.disarmActions()) disarmed = true;
    if (disarmed && this._built) this._render();
    return disarmed;
  }

  /** Ordered `Escape` ladder: armed double-tap -> popover -> drawer -> active filter -> row cursor. */
  stepEscape(): boolean {
    if (!this._built) return false;
    if (this.disarmPendingConfirm()) return true;
    if (this._pop?.open) {
      const anchor = this._pop.anchor instanceof HTMLElement ? this._pop.anchor : null;
      this._popKind = null;
      this._pop.hide();
      anchor?.focus({ preventScroll: true });
      return true;
    }
    if (this.drawerOpen) {
      return this.closeDrawer({ emit: true, restoreFocus: true });
    }
    if (this._searchText || this._stageFilter) {
      this._searchText = '';
      this._stageFilter = null;
      if (this._itemsSearchInput) this._itemsSearchInput.value = '';
      this._render();
      this._syncSearchState();
      return true;
    }
    if (this._selectedNavKey !== null) {
      this._selectedNavKey = null;
      this._syncNavSelection();
      return true;
    }
    return false;
  }

  /** Resolves a target element for URL `focus=` or `section=` (controller handles scrolling). */
  resolveFocusElement(raw: string): HTMLElement | null {
    const clean = raw.trim();
    if (!clean || !this._built) return null;
    if (clean === 'section:health') return this._healthCard;
    if (clean === 'section:trends') return this._trendsCard;
    if (clean === 'section:items') return this._itemsCard;
    if (clean === 'section:attention') return this._band1;
    if (clean.startsWith('suite:')) {
      return this._healthRenderer.focusSuite(clean.slice('suite:'.length));
    }
    const att =
      this._attentionRefs.get(clean) ??
      this._attentionRefs.get(`task:${clean}`) ??
      this._attentionRefs.get(`binding:${clean}`);
    if (att) return att.row;
    const itemId = clean.startsWith('task:') ? clean.slice('task:'.length) : clean;
    return this._itemRefs.get(itemId)?.row ?? null;
  }

  setTrendsOpen(open: boolean): void {
    if (this._trendsOpen === open) return;
    this._trendsOpen = open;
    if (this._built) this._render();
  }

  get trendsOpen(): boolean {
    return this._trendsOpen;
  }

  closeFilters(): void {
    this._popKind = null;
    this._popControlsSig = '';
    this._pendingControlFocusSlot = null;
    this._armedKey = null;
    if (this._pop?.open) this._pop.hide();
    this._syncControlsExpanded();
    this._healthRenderer.closePopovers();
  }

  /** Drops all cached snapshot references and rendered row DOM on unmount, store change, or sign-out. */
  clearSnapshot(): void {
    this._data = null;
    this._health = null;
    this._healthUnavailable = false;
    this._healthError = null;
    this._healthLoadingVisible = false;
    this._healthDetailLoading = false;
    this._resolvedTriage = null;
    this._resolvedTriageLoading = false;
    this._taskDetail = null;
    this._triageDetail = null;
    this._dagPreview = null;
    this._triageConflict = null;
    this._overrideDraftReason = '';
    this._overrideFocusPending = false;
    this._error = null;
    this._actionError = null;
    this._actionErrorCode = null;
    this._lastNotice = null;
    this._dismissedNotice = null;
    this._lastStatusKind = null;
    this._dismissedStatusKind = null;
    this._mobileAuxSheet = null;
    this._mobileAuxOpener = null;
    this._fromCache = false;
    this._fetchedAtMs = null;
    this._lastSyncedAtMs = null;
    this._queuedTriage = [];
    this._loading = true;
    this._loadingVisible = false;
    this._revalidating = false;
    this._purgeRenderedRows();
    if (this._built) this._render();
  }

  private _purgeRenderedRows(): void {
    this.closeFilters();
    this._attentionRefs.clear();
    this._autoFixRefs.clear();
    this._itemRefs.clear();
    this._healthRenderer.reset();
    if (!this._built) return;
    syncChildren(this._attentionList!, []);
    syncChildren(this._autoFixList!, []);
    syncChildren(this._itemsList!, []);
    syncChildren(this._itemsEmpty!, []);
    this._itemsEmpty!.hidden = true;
    this._band1!.hidden = true;
    if (this._calmCard) this._calmCard.hidden = true;
    if (this._outboxBanner) {
      syncChildren(this._outboxBanner, []);
      this._outboxBanner.hidden = true;
      this._outboxBannerSig = '';
    }
    if (this._calmText) setText(this._calmText, '');
    if (this._statusStrip) this._statusStrip.hidden = true;
    if (this._statusStripText) setText(this._statusStripText, '');
    this._autoFixCard!.hidden = true;
    this._healthCard!.hidden = true;
    if (this._popBody) syncChildren(this._popBody, []);
    this._drawerRenderKey = '';
    this._sheetControlsSig = '';
    if (this._drawerBody) syncChildren(this._drawerBody, []);
    if (this._drawerKicker) setText(this._drawerKicker, '');
    if (this._drawer && this._drawer.title !== '') this._drawer.title = '';
    if (this._sheet && this._sheet.title !== '') this._sheet.title = '';
    if (this._lazyTrends) {
      syncChildren(this._lazyTrends.dwellList, []);
      syncChildren(this._lazyTrends.execList, []);
      syncChildren(this._lazyTrends.sourceList, []);
      this._lazyTrends.pressureSig = '';
      this._lazyTrends.throughputSig = '';
      this._lazyTrends.tablesSig = '';
    }
  }

  private _armOrRun(key: string, ev: MouseEvent, run: () => void): void {
    if (!ev.isTrusted) return;
    if (this._armedKey !== key) {
      this._armedKey = key;
      this._render();
      return;
    }
    this._armedKey = null;
    run();
  }

  private _build(): void {
    ensureElements();
    this._built = true;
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
    revBtn.type = 'button';
    revBtn.dataset['kpiExplain'] = 'revision';
    revBtn.hidden = true;
    revBtn.addEventListener('click', () => this._togglePopover({ type: 'kpi', id: 'revision' }, revBtn));
    const syncChip = el(doc, 'span', 'fw-sync-chip');
    syncChip.setAttribute('role', 'status');
    syncChip.setAttribute('aria-live', 'polite');
    b0Meta.append(revBtn, syncChip);
    b0Start.append(b0Title, b0Meta);

    const b0End = el(doc, 'div', 'fw-band0-end');
    const winSeg = el(doc, 'div', 'fw-seg');
    winSeg.setAttribute('role', 'group');
    winSeg.setAttribute('aria-label', 'Observation window');
    for (const wid of WINDOWS) {
      const b = el(doc, 'button', 'fw-seg-btn', wid);
      b.type = 'button';
      b.dataset['window'] = wid;
      b.addEventListener('click', () => {
        if (this._windowId === wid) return;
        this._cb.onSelectWindow?.(wid);
      });
      this._winBtns.set(wid, b);
      winSeg.append(b);
    }

    const searchClearChip = el(doc, 'button', 'fw-filter-pill');
    searchClearChip.type = 'button';
    searchClearChip.dataset['action'] = 'clear-search-filter';
    searchClearChip.hidden = true;
    searchClearChip.addEventListener('click', () => {
      this._searchText = '';
      if (this._itemsSearchInput) this._itemsSearchInput.value = '';
      this._render();
    });

    const filterBtn = el(doc, 'button', 'fw-btn', 'Filters');
    filterBtn.type = 'button';
    filterBtn.dataset['action'] = 'filters';
    filterBtn.setAttribute('aria-haspopup', 'dialog');
    filterBtn.addEventListener('click', () => this._togglePopover({ type: 'filters' }, filterBtn));

    const mobileWinBtn = el(doc, 'button', 'fw-btn fw-mobile-win-btn', this._windowId);
    mobileWinBtn.type = 'button';
    mobileWinBtn.dataset['action'] = 'mobile-window';
    mobileWinBtn.setAttribute('aria-haspopup', 'dialog');
    mobileWinBtn.hidden = true;
    mobileWinBtn.addEventListener('click', () => this._openAuxSheet('window', mobileWinBtn));

    const controlsBtn = el(doc, 'button', 'fw-btn', 'Controls');
    controlsBtn.type = 'button';
    controlsBtn.dataset['action'] = 'controls';
    controlsBtn.setAttribute('aria-haspopup', 'dialog');
    controlsBtn.addEventListener('click', () => this._togglePopover({ type: 'controls' }, controlsBtn));

    const refreshBtn = el(doc, 'button', 'fw-icon-btn');
    refreshBtn.type = 'button';
    refreshBtn.dataset['action'] = 'refresh';
    refreshBtn.setAttribute('aria-label', 'Refresh Flywheel');
    refreshBtn.title = 'Refresh Flywheel';
    const rIcon = doc.createElement('imp-icon');
    rIcon.setAttribute('name', 'refresh-cw');
    rIcon.setAttribute('size', 'sm');
    refreshBtn.append(rIcon);
    refreshBtn.addEventListener('click', () => this._cb.onRefresh?.());

    b0End.append(searchClearChip, winSeg, mobileWinBtn, filterBtn, controlsBtn, refreshBtn);
    band0.append(b0Start, b0End);

    const statusStrip = el(doc, 'div', 'fw-status-strip');
    statusStrip.dataset['band'] = 'status-strip';
    statusStrip.setAttribute('role', 'status');
    statusStrip.setAttribute('aria-live', 'polite');
    statusStrip.hidden = true;
    const statusStripText = el(doc, 'span', 'fw-status-strip-text');
    const statusStripRetry = el(doc, 'button', 'fw-btn', 'Retry');
    statusStripRetry.type = 'button';
    statusStripRetry.dataset['action'] = 'status-retry';
    statusStripRetry.addEventListener('click', () => this._cb.onRefresh?.());
    const statusStripDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    statusStripDismiss.type = 'button';
    statusStripDismiss.dataset['action'] = 'dismiss-status';
    statusStripDismiss.setAttribute('aria-label', 'Dismiss status');
    const sIcon = doc.createElement('imp-icon');
    sIcon.setAttribute('name', 'x');
    sIcon.setAttribute('size', 'sm');
    statusStripDismiss.append(sIcon);
    statusStripDismiss.addEventListener('click', () => {
      if (!this._lastStatusKind) return;
      this._dismissedStatusKind = this._lastStatusKind;
      this._render();
    });
    statusStrip.append(statusStripText, statusStripRetry, statusStripDismiss);

    const outboxBanner = el(doc, 'div', 'fw-outbox-banner');
    outboxBanner.dataset['band'] = 'outbox';
    outboxBanner.setAttribute('role', 'region');
    outboxBanner.setAttribute('aria-label', 'Offline triage queue and conflicts');
    outboxBanner.hidden = true;

    const noticeBar = el(doc, 'div', 'fw-inline-notice fw-notice-banner');
    noticeBar.setAttribute('role', 'status');
    noticeBar.hidden = true;
    const noticeText = el(doc, 'span', 'fw-notice-text');
    const noticeDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    noticeDismiss.type = 'button';
    noticeDismiss.dataset['action'] = 'dismiss-notice';
    noticeDismiss.setAttribute('aria-label', 'Dismiss notice');
    const nIcon = doc.createElement('imp-icon');
    nIcon.setAttribute('name', 'x');
    nIcon.setAttribute('size', 'sm');
    noticeDismiss.append(nIcon);
    noticeDismiss.addEventListener('click', () => {
      const cur = this._actionError ?? (this._data ? this._error : null);
      if (!cur) return;
      this._dismissedNotice = cur;
      this._render();
    });
    noticeBar.append(noticeText, noticeDismiss);

    const stateWrap = el(doc, 'div', 'fw-state-wrap');
    stateWrap.hidden = true;

    const mainStack = el(doc, 'div', 'fw-main');

    // Mobile calm summary card (`specs/flywheel.md` — shown on `< 768 px` when `K == 0`)
    const calmCard = el(doc, 'section', 'fw-card fw-calm-card');
    calmCard.dataset['band'] = 'calm-status';
    calmCard.setAttribute('aria-label', 'Flywheel status');
    calmCard.hidden = true;
    const calmDot = el(doc, 'span', 'fw-lane-dot');
    calmDot.dataset['tone'] = 'ok';
    calmDot.setAttribute('aria-hidden', 'true');
    const calmText = el(doc, 'span', 'fw-calm-text');
    calmCard.append(calmDot, calmText);

    // Band 1 — `Needs You` Action Queue (0 px / hidden when `K == 0`)
    const band1 = el(doc, 'section', 'fw-card fw-band1');
    band1.dataset['band'] = 'needs-you';
    band1.setAttribute('aria-label', 'Needs You');
    band1.hidden = true;
    const b1Head = el(doc, 'div', 'fw-band1-head');
    const b1Title = el(doc, 'h2', 'fw-section-title', 'Needs You');
    const b1Acts = el(doc, 'div', 'fw-row-actions');
    const resolvedBtn = el(doc, 'button', 'fw-link-btn');
    resolvedBtn.type = 'button';
    resolvedBtn.dataset['action'] = 'resolved-triage';
    resolvedBtn.hidden = true;
    resolvedBtn.addEventListener('click', () => {
      if (this._resolvedTriage === null && this._cb.onOpenResolvedTriage) {
        this._resolvedTriageLoading = true;
      }
      this._cb.onOpenResolvedTriage?.();
      this._togglePopover({ type: 'resolved' }, resolvedBtn);
    });
    const unparkAllBtn = el(doc, 'button', 'fw-btn');
    unparkAllBtn.type = 'button';
    unparkAllBtn.dataset['action'] = 'unpark-all';
    unparkAllBtn.hidden = true;
    unparkAllBtn.addEventListener('click', (ev) => this._handleUnparkAll(ev));
    b1Acts.append(resolvedBtn, unparkAllBtn);
    b1Head.append(b1Title, b1Acts);
    const attentionList = el(doc, 'div', 'fw-attention-list');
    attentionList.setAttribute('role', 'list');
    const attentionMore = el(doc, 'button', 'fw-disclosure-btn fw-more-btn');
    attentionMore.type = 'button';
    attentionMore.dataset['action'] = 'toggle-all-attention';
    attentionMore.hidden = true;
    attentionMore.addEventListener('click', () => {
      this._showAllNeedsYou = !this._showAllNeedsYou;
      this._render();
    });
    band1.append(b1Head, attentionList, attentionMore);

    // Band 2 — 5-box Live Pipeline Strip + 4 Interactive Lane Pills + Cycle KPI Pill
    const band2 = el(doc, 'section', 'fw-card fw-band2');
    band2.dataset['band'] = 'pipeline';
    band2.setAttribute('aria-label', 'Live Pipeline');
    const stageGrid = el(doc, 'div', 'fw-stage-grid');
    const stageSpecs: readonly { readonly id: FlywheelStageTileId; readonly label: string }[] = [
      { id: 'queued', label: 'Queued' },
      { id: 'in_flight', label: 'In Flight' },
      { id: 'approved', label: 'Approved' },
      { id: 'promoting', label: 'Promoting' },
      { id: 'landed', label: 'Landed' },
    ];
    for (const sp of stageSpecs) {
      const tile = el(doc, 'div', 'fw-stage-tile');
      tile.dataset['stage'] = sp.id;
      const btn = el(doc, 'button', 'fw-stage-btn');
      btn.type = 'button';
      btn.dataset['stageSelect'] = sp.id;
      const label = el(doc, 'span', 'fw-stage-label', sp.label);
      const count = el(doc, 'span', 'fw-stage-count', '0');
      const sub = el(doc, 'span', 'fw-stage-sub', '—');
      btn.append(label, count, sub);
      btn.addEventListener('click', () => {
        if (this._mobileLayout) {
          const target: FlywheelDrawerTarget = { kind: 'kpi', id: sp.id };
          if (this.sheetOpen && sameFlywheelDrawerTarget(this._drawerTarget, target)) {
            this.closeDrawer({ emit: true, restoreFocus: true });
          } else {
            this.openDrawer(target, btn, { focusDrawer: true });
          }
          return;
        }
        if (this._stageFilter === sp.id && this._itemsOpen) {
          this._stageFilter = null;
        } else {
          this._stageFilter = sp.id;
          this._itemsOpen = true;
          this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
          this._itemsTab = this._defaultTabForStage(sp.id);
        }
        this._render();
      });
      const infoBtn = el(doc, 'button', 'fw-kpi-info-btn');
      infoBtn.type = 'button';
      infoBtn.dataset['kpiExplain'] = sp.id;
      infoBtn.setAttribute('aria-label', `Explain ${sp.label}`);
      infoBtn.title = `Explain ${sp.label}`;
      const iIcon = doc.createElement('imp-icon');
      iIcon.setAttribute('name', 'info');
      iIcon.setAttribute('size', 'sm');
      infoBtn.append(iIcon);
      infoBtn.addEventListener('click', () => this._togglePopover({ type: 'kpi', id: sp.id }, infoBtn));
      tile.append(btn, infoBtn);
      this._stageRefs.set(sp.id, { wrap: tile, btn, label, count, sub, infoBtn });
      stageGrid.append(tile);
    }

    const laneBar = el(doc, 'div', 'fw-lane-bar');
    const laneSpecs: readonly { readonly id: FlywheelLaneId; readonly label: string }[] = [
      { id: 'submit', label: 'Submit' },
      { id: 'promote', label: 'Promote' },
      { id: 'breaker', label: 'Breaker' },
      { id: 'train', label: 'Train' },
    ];
    for (const ls of laneSpecs) {
      const btn = el(doc, 'button', 'fw-lane-pill');
      btn.type = 'button';
      btn.dataset['lane'] = ls.id;
      btn.setAttribute('aria-haspopup', 'dialog');
      const lDot = el(doc, 'span', 'fw-lane-dot');
      lDot.setAttribute('aria-hidden', 'true');
      const name = el(doc, 'span', 'fw-lane-name', ls.label);
      const val = el(doc, 'span', 'fw-lane-val', '—');
      btn.append(lDot, name, val);
      btn.addEventListener('click', () => {
        const target: FlywheelDrawerTarget = { kind: 'lane', id: ls.id };
        if (this.drawerOpen && sameFlywheelDrawerTarget(this._drawerTarget, target)) {
          this.closeDrawer({ emit: true, restoreFocus: true });
        } else {
          this.openDrawer(target, btn, { focusDrawer: true });
        }
      });
      this._laneRefs.set(ls.id, { btn, dot: lDot, name, val });
      laneBar.append(btn);
    }
    const cycleBtn = el(doc, 'button', 'fw-lane-pill fw-cycle-pill');
    cycleBtn.type = 'button';
    cycleBtn.dataset['kpiExplain'] = 'cycle';
    cycleBtn.setAttribute('aria-haspopup', 'dialog');
    const cycleName = el(doc, 'span', 'fw-lane-name', 'Cycle');
    const cycleText = el(doc, 'span', 'fw-lane-val', '—');
    cycleBtn.append(cycleName, cycleText);
    this._cycleName = cycleName;
    cycleBtn.addEventListener('click', () => this._togglePopover({ type: 'kpi', id: 'cycle' }, cycleBtn));
    laneBar.append(cycleBtn);
    band2.append(stageGrid, laneBar);

    // Band 3a — `Swarm Auto-Fixing` Strip (disjoint from Needs You; hidden when 0)
    const autoFixCard = el(doc, 'section', 'fw-card fw-autofix-card');
    autoFixCard.dataset['band'] = 'auto-fixing';
    autoFixCard.setAttribute('aria-label', 'Swarm Auto-Fixing');
    autoFixCard.hidden = true;
    const afToggle = el(doc, 'button', 'fw-disclosure-btn fw-autofix-head');
    afToggle.type = 'button';
    afToggle.dataset['action'] = 'toggle-autofix';
    const afIcon = doc.createElement('imp-icon');
    afIcon.setAttribute('name', 'chevron-right');
    afIcon.setAttribute('size', 'sm');
    const afLabel = el(doc, 'span', 'fw-disclosure-label', 'Swarm Auto-Fixing');
    afToggle.append(afIcon, afLabel);
    afToggle.addEventListener('click', () => {
      this._autoFixOpen = !this._autoFixOpen;
      this._render();
    });
    const afList = el(doc, 'div', 'fw-autofix-list');
    autoFixCard.append(afToggle, afList);

    // Band 3b — Compact 1-Row-Per-Suite `Project Health` Scorecard
    const healthCard = el(doc, 'section', 'fw-card');
    healthCard.setAttribute('aria-label', 'Project Health');
    healthCard.hidden = true;

    // Band 4a — Progressive Disclosure: `Pipeline Items`
    const itemsCard = el(doc, 'section', 'fw-card fw-fold-card');
    itemsCard.dataset['band'] = 'items';
    itemsCard.setAttribute('aria-label', 'Pipeline Items');
    const itemsToggle = el(doc, 'button', 'fw-fold-toggle');
    itemsToggle.type = 'button';
    itemsToggle.dataset['action'] = 'toggle-items';
    itemsToggle.setAttribute('aria-expanded', 'false');
    const itemsIcon = doc.createElement('imp-icon');
    itemsIcon.setAttribute('name', 'chevron-right');
    itemsIcon.setAttribute('size', 'sm');
    const itemsTitle = el(doc, 'span', 'fw-fold-title', 'Pipeline Items');
    const itemsSummary = el(doc, 'span', 'fw-fold-meta');
    itemsToggle.append(itemsIcon, itemsTitle, itemsSummary);
    itemsToggle.addEventListener('click', () => {
      this._itemsOpen = !this._itemsOpen;
      this._section = this._itemsOpen ? 'items' : '';
      this._cb.onSectionChange?.(this._section);
      this._render();
    });
    const itemsBody = el(doc, 'div', 'fw-fold-body');
    itemsBody.hidden = true;
    const itemsToolbar = el(doc, 'div', 'fw-items-toolbar');
    const itemsSeg = el(doc, 'div', 'fw-seg');
    itemsSeg.setAttribute('role', 'group');
    itemsSeg.setAttribute('aria-label', 'Pipeline item category');
    for (const tab of ['action', 'active', 'deps', 'landed'] as const) {
      const b = el(doc, 'button', 'fw-seg-btn');
      b.type = 'button';
      b.dataset['itemsTab'] = tab;
      b.addEventListener('click', () => {
        this._itemsTab = tab;
        this._stageFilter = null;
        this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
        this._render();
      });
      this._itemsTabBtns.set(tab, b);
      itemsSeg.append(b);
    }
    const stageChip = el(doc, 'button', 'fw-filter-pill');
    stageChip.type = 'button';
    stageChip.dataset['action'] = 'clear-stage-filter';
    stageChip.hidden = true;
    stageChip.addEventListener('click', () => {
      this._stageFilter = null;
      this._render();
    });
    const itemsSearch = doc.createElement('input');
    itemsSearch.type = 'search';
    itemsSearch.className = 'fw-search fw-items-search';
    itemsSearch.dataset['fwSearch'] = 'true';
    itemsSearch.placeholder = 'Filter items…';
    itemsSearch.maxLength = 160;
    itemsSearch.setAttribute('aria-label', 'Filter pipeline items');
    itemsSearch.addEventListener('input', () => {
      this._searchText = itemsSearch.value.trim();
      this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
      this._render();
    });
    itemsSearch.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape' && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey) {
        ev.preventDefault();
        ev.stopPropagation();
        if (itemsSearch.value.length > 0 || this._searchText.length > 0) {
          itemsSearch.value = '';
          this._searchText = '';
          this._render();
        } else {
          itemsSearch.blur();
        }
      }
    });
    itemsToolbar.append(itemsSeg, stageChip, itemsSearch);
    const itemsList = el(doc, 'div', 'fw-items-list');
    itemsList.setAttribute('role', 'list');
    const itemsEmpty = el(doc, 'div', 'fw-empty-slot');
    itemsEmpty.hidden = true;
    const itemsMore = el(doc, 'button', 'fw-disclosure-btn fw-more-btn');
    itemsMore.type = 'button';
    itemsMore.dataset['action'] = 'more-items';
    itemsMore.hidden = true;
    itemsMore.addEventListener('click', () => {
      this._itemsLimit += FLYWHEEL_ITEMS_PAGE_SIZE;
      this._render();
    });
    itemsBody.append(itemsToolbar, itemsList, itemsEmpty, itemsMore);
    itemsCard.append(itemsToggle, itemsBody);

    // Band 4b — Lazy Collapsed `Trends & Dwell (<window>)` (`OD-6`, Edge Case #4)
    const trendsCard = el(doc, 'section', 'fw-card fw-fold-card');
    trendsCard.dataset['band'] = 'trends';
    trendsCard.setAttribute('aria-label', 'Trends and Dwell');
    const trendsToggle = el(doc, 'button', 'fw-fold-toggle');
    trendsToggle.type = 'button';
    trendsToggle.dataset['action'] = 'toggle-trends';
    trendsToggle.setAttribute('aria-expanded', 'false');
    const trendsIcon = doc.createElement('imp-icon');
    trendsIcon.setAttribute('name', 'chevron-right');
    trendsIcon.setAttribute('size', 'sm');
    const trendsTitle = el(doc, 'span', 'fw-fold-title', 'Trends & Dwell');
    const trendsSummary = el(doc, 'span', 'fw-fold-meta');
    trendsToggle.append(trendsIcon, trendsTitle, trendsSummary);
    trendsToggle.addEventListener('click', () => {
      this._trendsOpen = !this._trendsOpen;
      this._section = this._trendsOpen ? 'trends' : '';
      this._cb.onSectionChange?.(this._section);
      this._render();
    });
    trendsCard.append(trendsToggle);

    mainStack.append(calmCard, band1, band2, autoFixCard, healthCard, itemsCard, trendsCard);

    const pop = doc.createElement('imp-popover') as ImpPopover;
    pop.id = `fw-pop-${++popUid}`;
    pop.className = 'fw-popover';
    pop.setAttribute('trigger', 'manual');
    pop.setAttribute('placement', 'bottom-end');
    const popBody = el(doc, 'div', 'fw-popover-body');
    pop.append(popBody);
    pop.addEventListener('imp-close', () => {
      this._popKind = null;
      this._popControlsSig = '';
      this._pendingControlFocusSlot = null;
      this._syncControlsExpanded();
    });

    // Unified Right Detail Drawer (`specs/flywheel.md`: docked 420 px at >= 1200 px,
    // modal overlay at < 1200 px, single keyed surface switching in place across all 5 focus kinds).
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.id = `fw-drawer-${popUid}`;
    drawer.className = 'fw-detail-drawer';
    drawer.side = 'end';
    drawer.width = '420';
    drawer.pin = this._drawerDocked ? 'docked' : 'none';
    drawer.modal = !this._drawerDocked;
    drawer.hidden = true;
    const drawerKicker = el(doc, 'div', 'fw-drawer-kicker');
    const drawerBody = el(doc, 'div', 'fw-drawer-body');
    drawer.append(drawerKicker, drawerBody);
    drawer.addEventListener(
      'keydown',
      (ev) => {
        if (
          ev.key === 'Escape' &&
          !ev.metaKey &&
          !ev.ctrlKey &&
          !ev.altKey &&
          !ev.shiftKey &&
          this._armedKey !== null
        ) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          this.disarmPendingConfirm();
        }
      },
      { capture: true },
    );
    drawer.addEventListener('imp-close', () => {
      if (this._drawerClosingSync || this._drawerTarget === null) return;
      const prevTarget = this._drawerTarget;
      const opener = this._drawerOpener;
      const wasDocked = this._drawerDocked;
      this._drawerTarget = null;
      this._drawerOpener = null;
      this._drawerRenderKey = '';
      this._overrideDraftReason = '';
      this._overrideFocusPending = false;
      this._armedKey = null;
      this._dagPreview = null;
      this._render();
      this._cb.onDrawerChange?.(null);
      if (wasDocked) this._restoreOpenerFocus(opener, prevTarget);
    });

    // Unified Mobile Bottom Sheet (`specs/flywheel.md`: `< 768 px` replacement for
    // `<imp-drawer>` across all 5 canonical `focus=` targets + mobile Controls/Window/Filters).
    const sheet = doc.createElement('imp-sheet') as ImpSheet;
    sheet.id = `fw-sheet-${popUid}`;
    sheet.className = 'fw-detail-sheet';
    sheet.side = 'bottom';
    sheet.detents = FLYWHEEL_MOBILE_SHEET_DETENTS;
    sheet.modal = true;
    sheet.dismissible = true;
    sheet.hidden = true;
    sheet.addEventListener(
      'keydown',
      (ev) => {
        if (
          ev.key === 'Escape' &&
          !ev.metaKey &&
          !ev.ctrlKey &&
          !ev.altKey &&
          !ev.shiftKey &&
          this._armedKey !== null
        ) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          this.disarmPendingConfirm();
        }
      },
      { capture: true },
    );
    sheet.addEventListener('imp-close', () => {
      if (this._drawerClosingSync) return;
      if (this._mobileAuxSheet !== null && this._drawerTarget === null) {
        const auxOpener = this._mobileAuxOpener;
        this._mobileAuxSheet = null;
        this._mobileAuxOpener = null;
        this._drawerRenderKey = '';
        this._sheetControlsSig = '';
        this._pendingControlFocusSlot = null;
        this._armedKey = null;
        this._render();
        this._ensureRestoredFocus(auxOpener, null);
        return;
      }
      if (this._drawerTarget === null) return;
      const prevTarget = this._drawerTarget;
      const opener = this._drawerOpener;
      this._drawerTarget = null;
      this._drawerOpener = null;
      this._drawerRenderKey = '';
      this._overrideDraftReason = '';
      this._overrideFocusPending = false;
      this._armedKey = null;
      this._dagPreview = null;
      this._render();
      this._cb.onDrawerChange?.(null);
      this._ensureRestoredFocus(opener, prevTarget);
    });

    const workspace = el(doc, 'div', 'fw-workspace');
    wrap.append(band0, outboxBanner, stateWrap, mainStack, pop);
    workspace.append(wrap, drawer);
    scroll.append(workspace);
    // Keep the fixed mobile sheet outside `.fw-scroll` so scrolled snapshot transforms never clip it.
    this.replaceChildren(scroll, statusStrip, noticeBar, sheet);

    this._verdictDot = dot;
    this._verdictHeadline = headline;
    this._revBtn = revBtn;
    this._syncChip = syncChip;
    this._mobileWinBtn = mobileWinBtn;
    this._filterBtn = filterBtn;
    this._controlsBtn = controlsBtn;
    this._refreshBtn = refreshBtn;
    this._statusStrip = statusStrip;
    this._statusStripText = statusStripText;
    this._statusStripRetry = statusStripRetry;
    this._outboxBanner = outboxBanner;
    this._noticeBar = noticeBar;
    this._noticeText = noticeText;
    this._stateWrap = stateWrap;
    this._mainStack = mainStack;
    this._calmCard = calmCard;
    this._calmDot = calmDot;
    this._calmText = calmText;
    this._band1 = band1;
    this._band1Title = b1Title;
    this._unparkAllBtn = unparkAllBtn;
    this._resolvedBtn = resolvedBtn;
    this._attentionList = attentionList;
    this._attentionMoreBtn = attentionMore;
    this._cycleText = cycleText;
    this._autoFixCard = autoFixCard;
    this._autoFixToggle = afToggle;
    this._autoFixIcon = afIcon;
    this._autoFixLabel = afLabel;
    this._autoFixList = afList;
    this._healthCard = healthCard;
    this._itemsCard = itemsCard;
    this._itemsToggle = itemsToggle;
    this._itemsIcon = itemsIcon;
    this._itemsSummary = itemsSummary;
    this._itemsBody = itemsBody;
    this._itemsStageChip = stageChip;
    this._itemsSearchInput = itemsSearch;
    this._searchClearChip = searchClearChip;
    this._itemsList = itemsList;
    this._itemsEmpty = itemsEmpty;
    this._itemsMoreBtn = itemsMore;
    this._trendsCard = trendsCard;
    this._trendsToggle = trendsToggle;
    this._trendsIcon = trendsIcon;
    this._trendsSummary = trendsSummary;
    this._workspace = workspace;
    this._drawer = drawer;
    this._sheet = sheet;
    this._drawerKicker = drawerKicker;
    this._drawerBody = drawerBody;
    this._pop = pop;
    this._popBody = popBody;
  }

  private _defaultTabForStage(stage: FlywheelStageTileId): FlywheelItemsTabId {
    if (stage === 'landed') return 'landed';
    if (stage === 'queued') {
      const q = this._data ? reconcileQueuedPartition(this._data.summary) : null;
      if (q && q.attentionBlocked > 0 && q.ready === 0) return 'action';
      if (q && q.dagWaiting > 0 && q.ready === 0) return 'deps';
    }
    return 'active';
  }

  private _handleUnparkAll(ev: MouseEvent): void {
    if (!ev.isTrusted) return;
    const parked = this._data?.lane_health?.circuit_breaker?.parked_items ?? [];
    const ids = parked.map((p) => p.task_id).filter(Boolean).slice(0, 100);
    if (ids.length === 0 || !this._cb.onControl || this._offline) return;
    // `specs/flywheel.md`: `2..=3` -> `inline_double_tap`; `> 3` -> modal `<imp-confirm-gate>`.
    if (ids.length >= 2 && ids.length <= FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD) {
      this._armOrRun('unpark_all', ev, () => {
        this._cb.onControl?.({ action: 'unpark_all', task_ids: ids, confirmed: true });
      });
      return;
    }
    this._armedKey = null;
    this._cb.onControl({ action: 'unpark_all', task_ids: ids, confirmed: true });
  }

  private _togglePopover(
    kind: NonNullable<ImpFlywheelView['_popKind']>,
    anchor: HTMLElement,
  ): void {
    if (this._mobileLayout) {
      if (kind.type === 'kpi') {
        const target: FlywheelDrawerTarget = { kind: 'kpi', id: kind.id };
        if (this.sheetOpen && sameFlywheelDrawerTarget(this._drawerTarget, target)) {
          this.closeDrawer({ emit: true, restoreFocus: true });
        } else {
          this.openDrawer(target, anchor, { focusDrawer: true });
        }
        return;
      }
      this._openAuxSheet(kind.type, anchor);
      return;
    }
    const cur = this._popKind;
    const same =
      Boolean(this._pop?.open) &&
      cur !== null &&
      cur.type === kind.type &&
      (!('id' in kind) || ('id' in cur && cur.id === kind.id));
    if (same) {
      this._popKind = null;
      this._popControlsSig = '';
      this._pendingControlFocusSlot = null;
      this._pop?.hide();
      this._syncControlsExpanded();
      return;
    }
    this._openPopover(kind, anchor);
  }

  private _openPopover(
    kind: NonNullable<ImpFlywheelView['_popKind']>,
    anchor: HTMLElement,
  ): void {
    const pop = this._pop;
    if (!pop) return;
    this._healthRenderer.closePopovers();
    this._popKind = kind;
    this._popControlsSig = '';
    this._pendingControlFocusSlot = null;
    this._renderPopover();
    pop.anchor = anchor;
    pop.show();
    this._syncControlsExpanded();
  }

  private _syncControlsExpanded(): void {
    if (!this._controlsBtn) return;
    const open = this._mobileLayout
      ? this._mobileAuxSheet === 'controls' && Boolean(this._sheet?.open)
      : this._popKind?.type === 'controls' && Boolean(this._pop?.open);
    this._controlsBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
  }

  private _render(): void {
    const doc = this.ownerDocument;
    const d = this._data;
    const mobile = this._mobileLayout;
    setData(this, 'mobile', mobile ? 'true' : null);

    for (const [wid, btn] of this._winBtns) {
      const active = wid === this._windowId;
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(btn, 'active', active ? 'true' : null);
    }
    const activeFilterCount = (this._executor !== 'all' ? 1 : 0) + (this._source !== 'all' ? 1 : 0);
    if (this._mobileWinBtn) {
      this._mobileWinBtn.hidden = !mobile;
      setText(this._mobileWinBtn, this._windowId);
      this._mobileWinBtn.setAttribute('aria-label', `Observation window: ${this._windowId}`);
      this._mobileWinBtn.setAttribute(
        'aria-expanded',
        mobile && this._mobileAuxSheet === 'window' && Boolean(this._sheet?.open) ? 'true' : 'false',
      );
    }
    if (this._controlsBtn) {
      setText(
        this._controlsBtn,
        mobile && activeFilterCount > 0 ? `Controls (${activeFilterCount})` : 'Controls',
      );
      setData(this._controlsBtn, 'active', mobile && activeFilterCount > 0 ? 'true' : null);
      this._syncControlsExpanded();
    }
    setText(this._filterBtn!, activeFilterCount > 0 ? `Filters (${activeFilterCount})` : 'Filters');
    setData(this._filterBtn!, 'active', activeFilterCount > 0 ? 'true' : null);
    if (this._searchClearChip) {
      this._searchClearChip.hidden = !this._searchText;
      if (this._searchText) setText(this._searchClearChip, `"${this._searchText.slice(0, 24)}" ×`);
    }
    if (
      this._itemsSearchInput &&
      doc.activeElement !== this._itemsSearchInput &&
      this._itemsSearchInput.value !== this._searchText
    ) {
      this._itemsSearchInput.value = this._searchText;
    }
    this._refreshBtn!.disabled = this._loading || this._revalidating;

    const conn: FlywheelConnectionState =
      this._connectionState === 'reconnecting'
        ? 'reconnecting'
        : this._offline
          ? 'offline'
          : this._connectionState;
    const isOffline = conn === 'offline';
    const isReconnecting = conn === 'reconnecting';
    setData(this, 'connection', conn);
    setData(this, 'fromCache', this._fromCache ? 'true' : null);

    const notice = this._actionError ?? (d ? this._error : null);
    if (notice !== this._lastNotice) {
      this._lastNotice = notice;
      this._dismissedNotice = null;
    }
    if (notice && notice !== this._dismissedNotice) {
      this._noticeBar!.hidden = false;
      this._noticeBar!.dataset['tone'] = 'warn';
      setData(this._noticeBar!, 'errorCode', this._actionError ? this._actionErrorCode : null);
      setText(this._noticeText!, notice);
    } else {
      this._noticeBar!.hidden = true;
      setData(this._noticeBar!, 'errorCode', null);
      setText(this._noticeText!, '');
    }

    if (!d) {
      if (
        this._attentionRefs.size > 0 ||
        this._autoFixRefs.size > 0 ||
        this._itemRefs.size > 0 ||
        !this._healthCard!.hidden ||
        (this._calmCard !== null && !this._calmCard.hidden) ||
        this._drawerRenderKey !== ''
      ) {
        this._purgeRenderedRows();
      }
      this._syncDrawerChrome();
      if (this._mobileLayout && this._mobileAuxSheet !== null) this._renderAuxSheet();
      const isFiltered = this._hasActiveItemsFilter();
      const loadState = resolveFlywheelLoadState({
        hasData: false,
        loading: this._loading,
        loadingVisible: this._loadingVisible,
        hasError: Boolean(this._error),
        filtered: isFiltered,
      });
      setData(this, 'loadState', loadState);
      setData(this, 'verdict', null);
      this._mainStack!.hidden = true;
      this._revBtn!.hidden = true;
      if (this._statusStrip) this._statusStrip.hidden = true;
      this._renderOutboxBanner(doc, null);
      this._verdictDot!.dataset['tone'] = isOffline || isReconnecting || this._error ? 'warn' : 'neutral';
      setText(this._verdictHeadline!, 'Flywheel');
      this._verdictHeadline!.title = '';
      setText(
        this._syncChip!,
        isOffline
          ? 'Offline'
          : isReconnecting
            ? 'Reconnecting…'
            : this._error
              ? 'Error'
              : loadState === 'skeleton'
                ? 'Loading…'
                : '',
      );
      setData(this._revBtn!, 'live', null);
      this._revBtn!.title = '';
      setData(this._syncChip!, 'tone', isOffline || isReconnecting || this._error ? 'warn' : 'neutral');
      setData(this._syncChip!, 'connection', conn);
      setData(this._syncChip!, 'live', 'false');
      setData(this._syncChip!, 'quiet', null);
      this._syncChip!.removeAttribute('aria-hidden');
      this._stateWrap!.hidden = false;
      setData(this._stateWrap!, 'state', loadState);
      if (loadState === 'quiet') {
        syncChildren(this._stateWrap!, []);
      } else if (loadState === 'skeleton') {
        syncChildren(this._stateWrap!, [this._ensureSkeletonStack(doc)]);
      } else {
        defineStateCard();
        const sc = this._ensureStateCard(doc);
        const isOfflineEmpty = isOffline && !this._loading;
        let retryBtn = sc.querySelector<HTMLButtonElement>('button[data-action="state-retry"]');
        if (isOfflineEmpty || loadState === 'error') {
          sc.setAttribute('kind', isOfflineEmpty || this._offline ? 'offline' : 'error');
          setData(sc, 'filtered', null);
          const cardTitle = isOfflineEmpty
            ? 'Offline — no cached snapshot'
            : this._offline
              ? 'Flywheel offline'
              : 'Flywheel unavailable';
          const cardDesc = isOfflineEmpty
            ? (this._error ??
              'No Flywheel snapshot is cached yet. Reconnect and retry to load pipeline and health state.')
            : (this._error ?? 'Unable to read live pipeline state.');
          sc.title = cardTitle;
          sc.setAttribute('title', cardTitle);
          sc.setAttribute('description', cardDesc);
          if (this._stateCardActions?.parentElement === sc) this._stateCardActions.remove();
          if (!retryBtn) {
            retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Retry');
            retryBtn.type = 'button';
            retryBtn.slot = 'actions';
            retryBtn.dataset['action'] = 'state-retry';
            retryBtn.addEventListener('click', () => this._cb.onRefresh?.());
            sc.append(retryBtn);
          }
          retryBtn.hidden = false;
          retryBtn.disabled = this._loading || this._revalidating;
        } else {
          if (retryBtn) retryBtn.remove();
          const filtered = loadState === 'empty_filtered';
          sc.setAttribute('kind', 'empty');
          setData(sc, 'filtered', filtered ? 'true' : 'false');
          sc.title = filtered ? 'No matching Flywheel data' : 'No Flywheel activity yet';
          sc.setAttribute(
            'description',
            filtered
              ? 'No pipeline data matches the active filter.'
              : 'No pipeline or health snapshots are recorded yet.',
          );
          if (filtered) {
            const acts = this._ensureClearFilterActions(doc, 'root');
            if (acts.parentElement !== sc) sc.append(acts);
          } else if (this._stateCardActions?.parentElement === sc) {
            this._stateCardActions.remove();
          }
        }
        syncChildren(this._stateWrap!, [sc]);
      }
      this._emitDetailBreadcrumb(null);
      this._syncSearchState();
      return;
    }

    setData(this, 'loadState', 'content');
    setData(this._stateWrap!, 'state', null);
    syncChildren(this._stateWrap!, []);
    this._stateWrap!.hidden = true;
    this._mainStack!.hidden = false;

    const verdict = resolveFlywheelVerdict(d);
    const vTone =
      verdict.state === 'needs_you'
        ? (verdict.blocking_count > 0 || verdict.severity === 'blocking' ? 'danger' : 'warn')
        : verdict.state === 'swarm_working'
          ? 'accent'
          : 'ok';
    const notLive = isOffline || isReconnecting || this._fromCache;
    this._verdictDot!.dataset['tone'] = notLive && vTone === 'ok' ? 'neutral' : vTone;
    if (this._calmDot) this._calmDot.dataset['tone'] = notLive ? 'neutral' : 'ok';
    setData(this, 'verdict', verdict.state);
    setText(
      this._verdictHeadline!,
      mobile ? formatMobileVerdictLabel(verdict) : verdict.headline,
    );
    this._verdictHeadline!.title = verdict.headline;

    const liveRev = verdict.live_promoted_rev ?? null;
    if (liveRev && liveRev > 0) {
      this._revBtn!.hidden = false;
      setText(
        this._revBtn!,
        mobile ? `@${liveRev}` : isOffline ? `Cached @${liveRev}` : `Live @${liveRev}`,
      );
      this._revBtn!.setAttribute(
        'aria-label',
        isOffline ? `Cached revision @${liveRev}` : `Live revision @${liveRev}`,
      );
    } else {
      this._revBtn!.hidden = true;
    }

    const staleAfter = d.stale_after_ms ?? DEFAULT_STALE_AFTER_MS;
    const snapRefMs = this._fetchedAtMs ?? this._lastSyncedAtMs;
    const snapAge = snapRefMs !== null ? Math.max(0, Date.now() - snapRefMs) : 0;
    const ageLabel = snapRefMs !== null ? formatCacheAge(snapAge) : null;
    const isStale = !isOffline && snapRefMs !== null && snapAge > staleAfter;
    const syncText = isOffline
      ? (ageLabel ? `Offline · cached ${ageLabel}` : 'Offline')
      : isReconnecting
        ? (ageLabel ? `Reconnecting · cached ${ageLabel}` : 'Reconnecting…')
        : d.warming
          ? 'Warming…'
          : this._revalidating
            ? 'Syncing…'
            : isStale
              ? `Stale · cached ${ageLabel}`
              : this._fromCache
                ? (ageLabel ? `Cached · ${ageLabel}` : 'Cached')
                : 'Live';
    const isLiveChip = syncText === 'Live';
    setText(this._syncChip!, syncText);
    setData(
      this._syncChip!,
      'tone',
      isOffline || isReconnecting || isStale
        ? 'warn'
        : this._fromCache || this._revalidating || d.warming
          ? 'neutral'
          : 'ok',
    );
    setData(this._syncChip!, 'connection', conn);
    setData(this._syncChip!, 'live', isLiveChip ? 'true' : 'false');
    const hasLiveRev = Boolean(liveRev && liveRev > 0);
    const quietSync = isLiveChip && hasLiveRev;
    setData(this._syncChip!, 'quiet', quietSync ? 'true' : null);
    if (quietSync) this._syncChip!.setAttribute('aria-hidden', 'true');
    else this._syncChip!.removeAttribute('aria-hidden');
    setData(
      this._revBtn!,
      'live',
      !hasLiveRev
        ? null
        : isOffline || isReconnecting || isStale
          ? 'warn'
          : isLiveChip
            ? 'ok'
            : this._fromCache
              ? 'cached'
              : 'syncing',
    );
    this._revBtn!.title = hasLiveRev
      ? `${isOffline ? 'Cached revision' : 'Live revision'} @${liveRev} · ${syncText}`
      : '';

    const statusKind: 'offline' | 'reconnecting' | 'stale' | null = isOffline
      ? 'offline'
      : isReconnecting
        ? 'reconnecting'
        : isStale
          ? 'stale'
          : null;
    if (statusKind !== this._lastStatusKind) {
      this._lastStatusKind = statusKind;
      this._dismissedStatusKind = null;
    }
    if (this._statusStrip && this._statusStripText && this._statusStripRetry) {
      if (statusKind !== null && statusKind !== this._dismissedStatusKind) {
        this._statusStrip.hidden = false;
        this._statusStrip.dataset['tone'] = 'warn';
        this._statusStrip.dataset['state'] = isOffline
          ? 'offline'
          : isReconnecting
            ? 'reconnecting'
            : 'stale';
        this._statusStrip.dataset['stale'] = isStale ? 'true' : 'false';
        const stripLabel = isOffline
          ? (ageLabel
              ? `Offline · cached ${ageLabel}`
              : 'Offline · live actions need connection')
          : isReconnecting
            ? (ageLabel ? `Reconnecting · cached ${ageLabel}` : 'Reconnecting…')
            : `Stale · cached ${ageLabel}`;
        setText(this._statusStripText, stripLabel);
        this._statusStripRetry.disabled = this._loading || this._revalidating;
      } else {
        this._statusStrip.hidden = true;
        setData(this._statusStrip, 'state', null);
        setData(this._statusStrip, 'stale', null);
      }
    }

    this._renderOutboxBanner(doc, d);
    this._renderBand1(doc, d, verdict);
    this._renderBand2(d);
    this._renderAutoFixing(doc, d);
    this._healthRenderer.render({
      card: this._healthCard!,
      doc,
      nowMs: this._health?.now_ms ?? d.now_ms,
      data: this._health,
      dashboardHealthTriage: d.health_triage_counts
        ? normalizeTriageCounts(d.health_triage_counts)
        : null,
      unavailable: this._healthUnavailable,
      error: this._healthError,
      offline: this._offline,
      runningSuite: this._healthRunningSuite,
      busyKey: this._busyKey,
      detailLoading: this._healthDetailLoading,
      loadingVisible: this._healthLoadingVisible,
      expectedSuiteCount: verdict.active_suites_count ?? null,
      fallbackPromotedRev: liveRev,
      activeSuiteId: this._drawerTarget?.kind === 'suite' ? this._drawerTarget.id : null,
      mobileLayout: mobile,
      onRunHealth: this._cb.onRunHealth ?? null,
      onLoadFullHealth: this._cb.onLoadFullHealth ?? null,
      onTriageFinding: this._cb.onTriageFinding ?? null,
      onArchiveSuite: this._cb.onControl
        ? (suiteId) => this._cb.onControl?.({ action: 'archive_retired_suite', suite_id: suiteId })
        : null,
      onSyncDag: this._cb.onPreviewDagSync ?? null,
      onSelectSuite: (suiteId, opener) => {
        const target: FlywheelDrawerTarget = { kind: 'suite', id: suiteId };
        if (this.drawerOpen && sameFlywheelDrawerTarget(this._drawerTarget, target)) {
          this.closeDrawer({ emit: true, restoreFocus: true });
        } else {
          this.openDrawer(target, opener ?? null, { focusDrawer: true });
        }
      },
      onSelectTriage: (bindingId, opener) =>
        this.openDrawer({ kind: 'triage', id: bindingId }, opener ?? null, { focusDrawer: true }),
      onSelectTask: (taskId, opener) =>
        this.openDrawer({ kind: 'task', id: taskId }, opener ?? null, { focusDrawer: true }),
      onNavigate: this._cb.onNavigate ?? null,
    });
    this._renderBand4Items(doc, d);
    this._renderBand4Trends(doc, d);
    this._renderDrawer(doc, d);
    this._syncNavSelection();

    if (this._pop?.open && this._popKind) this._renderPopover();
    this._emitDetailBreadcrumb(d);
    this._syncSearchState();
  }

  private _emitDetailBreadcrumb(d: FlywheelDashboardData | null): void {
    const target = d ? this._drawerTarget : null;
    const sec = d ? this._section : '';
    let keys: string[] = [];
    let segments: Array<{ readonly label: string; readonly title?: string; readonly patch?: Record<string, string> }> = [];
    if (target) {
      const focusKey = serializeFlywheelDrawerTarget(target);
      keys = [focusKey];
      let label = target.id;
      let title: string | undefined;
      if (target.kind === 'suite') {
        const suite = this._health?.suites.find((s) => s.suite_id === target.id);
        label = suite ? describeHealthSuite(suite).title : target.id;
      } else if (target.kind === 'lane') {
        label = target.batchId ? `Batch #${target.batchId}` : LANE_CRUMB_LABELS[target.id];
      } else if (target.kind === 'task') {
        label = formatCompactTaskId(target.id);
        if (label !== target.id) title = target.id;
      } else if (target.kind === 'triage') {
        const att = (d?.attention_items ?? []).find((a) => a.binding_id === target.id);
        const td = this._triageDetail?.bindingId === target.id ? this._triageDetail : null;
        label = td?.title || att?.title || 'Triage Finding';
      } else if (target.kind === 'kpi') {
        label = KPI_CRUMB_LABELS[target.id];
      }
      const tail = title ? { label, title } : { label };
      if (target.kind === 'task' && sec === 'items') {
        segments = [{ label: SECTION_CRUMB_LABELS.items, patch: { focus: '' } }, tail];
      } else {
        segments = [tail];
      }
    } else if (sec) {
      keys = [sec];
      segments = [{ label: SECTION_CRUMB_LABELS[sec] }];
    }
    const model = !target && sec ? '' : undefined;
    const sig = `${keys.join('\0')}\x01${model ?? '*'}\x01${segments.map((s) => `${s.label}\x02${s.title ?? ''}`).join('\0')}`;
    if (sig === this._lastCrumbSig) return;
    this._lastCrumbSig = sig;
    this.dispatchEvent(
      new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: keys.length > 0
          ? { view: 'flywheel', keys, ...(model !== undefined ? { model } : {}), segments }
          : { view: 'flywheel', segments: [] },
      }),
    );
  }

  private _ensureStateCard(doc: Document): HTMLElement {
    if (!this._stateCard) this._stateCard = doc.createElement('imp-state-card');
    return this._stateCard;
  }

  private _ensureClearFilterActions(doc: Document, slot: 'root' | 'items'): HTMLElement {
    const existing = slot === 'root' ? this._stateCardActions : this._itemsEmptyActions;
    if (existing) return existing;
    const acts = el(doc, 'div');
    acts.dataset['slot'] = 'actions';
    const btn = el(doc, 'button', 'fw-btn', 'Clear filter');
    btn.type = 'button';
    btn.dataset['action'] = 'clear-filter';
    btn.addEventListener('click', () => this._clearActiveFilters());
    acts.append(btn);
    if (slot === 'root') this._stateCardActions = acts;
    else this._itemsEmptyActions = acts;
    return acts;
  }

  private _ensureSkeletonStack(doc: Document): HTMLElement {
    if (this._skeletonStack) return this._skeletonStack;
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

    const b2 = el(doc, 'div', 'fw-card fw-skel-band2');
    const sg = el(doc, 'div', 'fw-stage-grid');
    for (let i = 0; i < 5; i++) {
      const tile = el(doc, 'div', 'fw-stage-tile fw-skel-tile');
      tile.append(mkSkel('fw-skel-fill'));
      sg.append(tile);
    }
    const lb = el(doc, 'div', 'fw-lane-bar');
    for (let i = 0; i < 5; i++) {
      lb.append(mkSkel(i === 4 ? 'fw-skel-lane fw-cycle-pill' : 'fw-skel-lane'));
    }
    b2.append(sg, lb);

    const hc = el(doc, 'div', 'fw-card fw-skel-health');
    const hh = el(doc, 'div', 'fw-skel-head');
    hh.append(mkSkel('fw-skel-lane'));
    const hb = el(doc, 'div', 'fw-health-slot fw-skel-wrap');
    for (let i = 0; i < 5; i++) {
      const r = el(doc, 'div', 'fw-health-skel-row');
      r.append(mkSkel('fw-skel-fill'));
      hb.append(r);
    }
    hc.append(hh, hb);

    const f1 = el(doc, 'div', 'fw-card fw-skel-fold');
    f1.append(mkSkel('fw-skel-fill'));
    const f2 = el(doc, 'div', 'fw-card fw-skel-fold');
    f2.append(mkSkel('fw-skel-fill'));

    stack.append(b2, hc, f1, f2);
    this._skeletonStack = stack;
    return stack;
  }

  private _renderBand1(doc: Document, d: FlywheelDashboardData, verdict: FlywheelVerdict): void {
    const items = d.attention_items ?? [];
    const triage = normalizeTriageCounts(
      d.triage_counts ?? d.summary.triage_counts,
      d.summary.pending_triage_count,
    );
    const resolvedTotal = triage.snoozed + triage.dismissed;
    const total = Math.max(items.length, intCount(d.attention_items_total));

    const mobile = this._mobileLayout;
    if (items.length === 0 && verdict.needs_you_count === 0) {
      this._band1!.hidden = true;
      syncChildren(this._attentionList!, []);
      this._attentionRefs.clear();
      if (this._calmCard && this._calmText) {
        this._calmCard.hidden = !mobile;
        if (mobile) setText(this._calmText, formatMobileCalmSummary(d));
      }
      return;
    }

    if (this._calmCard) this._calmCard.hidden = true;
    this._band1!.hidden = false;
    setText(this._band1Title!, `Needs You (${Math.max(verdict.needs_you_count, total)})`);

    if (resolvedTotal > 0 && this._cb.onOpenResolvedTriage) {
      const parts: string[] = [];
      if (triage.snoozed > 0) parts.push(`${triage.snoozed} snoozed`);
      if (triage.dismissed > 0) parts.push(`${triage.dismissed} dismissed`);
      this._resolvedBtn!.hidden = false;
      setText(this._resolvedBtn!, parts.join(' · '));
    } else {
      this._resolvedBtn!.hidden = true;
    }

    const parked = d.lane_health?.circuit_breaker?.parked_items ?? [];
    const batchCount = Math.min(parked.length, 100);
    if (batchCount >= 2 && this._cb.onControl) {
      const busy = this._busyKey === 'control:unpark_all';
      this._unparkAllBtn!.hidden = false;
      this._unparkAllBtn!.disabled = this._offline || busy;
      markNeedsConnection(this._unparkAllBtn!, this._offline);
      const armed = this._armedKey === 'unpark_all';
      setData(this._unparkAllBtn!, 'armed', armed ? 'true' : null);
      setText(
        this._unparkAllBtn!,
        busy
          ? 'Unparking…'
          : armed
            ? `Confirm Unpark All (${batchCount})`
            : `Unpark All (${batchCount})`,
      );
    } else {
      this._unparkAllBtn!.hidden = true;
    }

    const cap = mobile ? FLYWHEEL_MOBILE_NEEDS_YOU_CAP : FLYWHEEL_NEEDS_YOU_CAP;
    const shown = this._showAllNeedsYou ? items : items.slice(0, cap);
    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const it of shown) {
      seen.add(it.subject);
      let ref = this._attentionRefs.get(it.subject);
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
          this._suppressAttentionClickUntilMs = 0;
        });
        row.addEventListener('click', (ev) => {
          if (Date.now() < this._suppressAttentionClickUntilMs) {
            this._suppressAttentionClickUntilMs = 0;
            return;
          }
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a, input, select')) return;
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
        this._attentionRefs.set(it.subject, ref);
      }
      const attTarget = attentionDrawerTarget(it);
      const attKey = serializeFlywheelDrawerTarget(attTarget);
      const queuedForRow = it.binding_id ? this._findQueuedTriage(it.binding_id) : null;
      const rowPending =
        queuedForRow !== null &&
        (queuedForRow.status === 'queued' || queuedForRow.status === 'inflight');
      const swipeBindingId =
        mobile &&
        it.primary_action === 'accept_triage' &&
        Boolean(it.binding_id) &&
        !rowPending &&
        (!this._offline || this._canQueueOfflineTriage) &&
        Boolean(this._cb.onTriage) &&
        this._busyKey !== `triage:${it.binding_id}`
          ? it.binding_id!
          : null;
      setData(ref.row, 'fwNav', attKey || null);
      setData(ref.row, 'swipeSnooze', swipeBindingId);
      setData(ref.row, 'queuedOffline', rowPending ? 'true' : null);
      setData(
        ref.row,
        'drawerOpen',
        attTarget && sameFlywheelDrawerTarget(this._drawerTarget, attTarget) ? 'true' : null,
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
      const baseDetail = showTid
        ? (it.detail ? `${formatCompactTaskId(tid)} · ${it.detail}` : formatCompactTaskId(tid))
        : it.detail;
      const fullDetail = showTid ? (it.detail ? `${tid} · ${it.detail}` : tid) : it.detail;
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

      this._syncAttentionActions(doc, d, ref, it);
      this._syncAttentionConflict(doc, ref, it);
      nodes.push(ref.row);
    }
    for (const k of [...this._attentionRefs.keys()]) {
      if (!seen.has(k)) this._attentionRefs.delete(k);
    }
    syncChildren(this._attentionList!, nodes);

    if (items.length > cap) {
      this._attentionMoreBtn!.hidden = false;
      const allCount = d.attention_items_truncated ? total : items.length;
      setText(
        this._attentionMoreBtn!,
        this._showAllNeedsYou
          ? `Show top ${cap}`
          : mobile
            ? `Show all ${allCount} items`
            : `Show all ${allCount}`,
      );
    } else {
      this._attentionMoreBtn!.hidden = true;
    }
  }

  private _syncAttentionActions(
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
    const queued = it.binding_id ? this._findQueuedTriage(it.binding_id) : null;
    const queuedSig =
      queued && (queued.status === 'queued' || queued.status === 'inflight')
        ? `${queued.clientOpId}:${queued.action}:${queued.status}`
        : '';
    const isExternalBinding =
      isFlywheelExternalExecutor(it.executor_id) ||
      Boolean(
        it.binding_id &&
          this._triageDetail?.bindingId === it.binding_id &&
          (this._triageDetail.externalExecutor ||
            isFlywheelExternalExecutor(this._triageDetail.executorName)),
      );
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
      String(this._offline),
      String(this._canQueueOfflineTriage),
      queuedSig,
      this._busyKey ?? '',
      this._healthRunningSuite ?? '',
      this._armedKey ?? '',
      String(this._mobileLayout),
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
      b.type = 'button';
      b.dataset['attentionAction'] = actionTag;
      b.disabled = Boolean(opts?.disabled);
      if (opts?.armed) b.dataset['armed'] = 'true';
      if (this._offline && !opts?.navOnly) {
        markOfflineTriageButton(b, true, opts?.offlineQueueable === true);
      }
      b.addEventListener('click', onClick);
      return b;
    };

    if (it.primary_action === 'unpark_task' && it.task_id) {
      const tid = it.task_id;
      const busy = this._busyKey === `control:unpark_task:${tid}`;
      btns.push(
        mkBtn(
          busy ? 'Unparking…' : 'Unpark & Retry',
          'unpark_task',
          () => this._cb.onControl?.({ action: 'unpark_task', task_id: tid }),
          { primary: true, disabled: !this._cb.onControl || this._offline || busy },
        ),
        mkBtn('Open', 'open_task', () => {
          this._cb.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(tid)}`);
        }),
      );
    } else if (it.primary_action === 'reset_breaker') {
      const busy = this._busyKey === 'control:reset_breaker';
      btns.push(
        mkBtn(
          busy ? 'Resetting…' : 'Reset Breaker',
          'reset_breaker',
          (ev) => {
            if (!ev.isTrusted) return;
            this._cb.onControl?.({ action: 'reset_breaker', confirmed: true });
          },
          { primary: true, disabled: !this._cb.onControl || this._offline || busy },
        ),
      );
    } else if (it.primary_action === 'resume_dispatch') {
      const busy = this._busyKey === 'control:resume_dispatch';
      btns.push(
        mkBtn(
          busy ? 'Resuming…' : 'Resume',
          'resume_dispatch',
          () => this._cb.onControl?.({ action: 'resume_dispatch' }),
          { primary: true, disabled: !this._cb.onControl || this._offline || busy },
        ),
      );
    } else if (it.primary_action === 'kick_train') {
      const lane: FlywheelTrainLane = isPromote ? 'promote' : 'submit';
      const act = lanePaused ? 'resume_train' : 'kick_train';
      const busy = this._busyKey === `control:${act}:${lane}`;
      btns.push(
        mkBtn(
          busy ? 'Working…' : lanePaused ? 'Resume' : 'Kick Lane',
          act,
          () => this._cb.onControl?.({ action: act, lane }),
          { primary: true, disabled: !this._cb.onControl || this._offline || busy },
        ),
      );
      if (culprit && !lanePaused) {
        const ovBtn = mkBtn(
          `Override @${culprit}`,
          'override_culprit',
          () => {
            this._overrideFocusPending = true;
            this.openDrawer({ kind: 'lane', id: 'promote' }, ovBtn, { focusDrawer: true });
          },
          { disabled: !this._cb.onControl || this._offline || busy },
        );
        btns.push(ovBtn);
      }
    } else if (it.primary_action === 'accept_triage' && it.binding_id) {
      const bid = it.binding_id;
      const fallbackRev = it.expected_revision;
      const prio = it.priority;
      if (queued && (queued.status === 'queued' || queued.status === 'inflight')) {
        btns.push(this._buildQueuedChip(doc, queued));
      } else {
        const busy = this._busyKey === `triage:${bid}`;
        const acceptDisabled = !this._cb.onTriage || this._offline || busy;
        const canQueue = this._offline && this._canQueueOfflineTriage;
        const twoWayDisabled = !this._cb.onTriage || (this._offline && !canQueue) || busy;
        const snoozeMs = this._mobileLayout ? FLYWHEEL_MOBILE_SNOOZE_MS : 7 * DAY_MS;
        const snoozeBtn = mkBtn(
          this._mobileLayout ? 'Snooze 24h' : 'Snooze',
          'defer',
          () =>
            this._cb.onTriage?.({
              bindingId: bid,
              action: 'defer',
              expectedRevision: this._lookupBindingRevision(bid, fallbackRev),
              untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs,
            }),
          { disabled: twoWayDisabled, offlineQueueable: canQueue },
        );
        if (this._mobileLayout) {
          snoozeBtn.setAttribute('aria-label', `Snooze ${it.title} for 24 hours`);
        }
        btns.push(
          mkBtn(
            busy ? 'Saving…' : 'Create Task',
            'accept',
            () =>
              this._cb.onTriage?.({
                bindingId: bid,
                action: 'accept',
                expectedRevision: this._lookupBindingRevision(bid, fallbackRev),
                priority: prio,
              }),
            { primary: true, disabled: acceptDisabled },
          ),
          snoozeBtn,
        );
        if (!this._mobileLayout) {
          const canQueueReject = canQueue && !isExternalBinding;
          const rejectDisabled = !this._cb.onTriage || (this._offline && !canQueueReject) || busy;
          btns.push(
            mkBtn(
              'Dismiss',
              'reject',
              () =>
                this._cb.onTriage?.({
                  bindingId: bid,
                  action: 'reject',
                  expectedRevision: this._lookupBindingRevision(bid, fallbackRev),
                  reason: 'wont_fix',
                }),
              { disabled: rejectDisabled, offlineQueueable: canQueueReject },
            ),
          );
        }
      }
    } else if (it.primary_action === 'run_health_suite' && it.suite_id) {
      const sid = it.suite_id;
      const running = this._healthRunningSuite !== null;
      btns.push(
        mkBtn(
          this._healthRunningSuite === sid ? 'Running…' : 'Re-run',
          'run_health_suite',
          () => this._cb.onRunHealth?.({ suiteId: sid }),
          { primary: true, disabled: !this._cb.onRunHealth || this._offline || running },
        ),
      );
    } else if (it.task_id) {
      const tid = it.task_id;
      const proseDeps = extractTaskRefs(it.detail).filter((r) => r !== tid.toLowerCase());
      if (proseDeps.length > 0 && this._cb.onPreviewDagSync) {
        const dagBtn = mkBtn(
          'Sync DAG',
          'sync_dag_edges',
          () => {
            this.openDrawer({ kind: 'task', id: tid }, dagBtn, { focusDrawer: true });
            this._cb.onPreviewDagSync?.([tid]);
          },
          { primary: true, disabled: this._offline || this._busyKey === 'control:sync_dag_edges' },
        );
        btns.push(dagBtn);
      }
      btns.push(
        mkBtn(
          it.kind === 'gate' ? 'Decide' : 'Open Task',
          'open_task',
          () => this._cb.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(tid)}`),
          { primary: proseDeps.length === 0, navOnly: true },
        ),
      );
    }

    ref.actions.replaceChildren(...btns);
  }

  private _lookupBindingRevision(bindingId: string, direct?: string | null): string | null {
    if (direct) return direct;
    if (!this._health) return null;
    for (const s of this._health.suites) {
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

  private _findQueuedTriage(bindingId: string): FlywheelQueuedTriageEntry | null {
    for (let i = this._queuedTriage.length - 1; i >= 0; i -= 1) {
      const entry = this._queuedTriage[i]!;
      if (entry.bindingId === bindingId) return entry;
    }
    return null;
  }

  private _buildQueuedChip(
    doc: Document,
    entry: FlywheelQueuedTriageEntry,
    includeBinding = false,
  ): HTMLElement {
    const chip = el(doc, 'span', 'fw-queued-chip');
    chip.dataset['queuedTriage'] = entry.action;
    chip.dataset['bindingId'] = entry.bindingId;
    chip.dataset['clientOpId'] = entry.clientOpId;
    chip.dataset['status'] = entry.status;
    const prefix = includeBinding ? `${queuedActionLabel(entry.action)} ${entry.bindingId} · ` : '';
    const label = el(
      doc,
      'span',
      'fw-queued-chip-label',
      entry.status === 'inflight' ? `${prefix}Syncing…` : `${prefix}Queued offline ·`,
    );
    chip.append(label);
    if (entry.status === 'queued' && this._cb.onUndoQueuedTriage) {
      const undoBtn = el(doc, 'button', 'fw-btn fw-queued-undo', 'Undo');
      undoBtn.type = 'button';
      undoBtn.dataset['attentionAction'] = 'undo-queued';
      undoBtn.dataset['clientOpId'] = entry.clientOpId;
      undoBtn.setAttribute(
        'aria-label',
        `Undo queued ${queuedActionLabel(entry.action).toLowerCase()} for ${entry.bindingId}`,
      );
      undoBtn.addEventListener('click', () => {
        this._cb.onUndoQueuedTriage?.(entry.clientOpId);
      });
      chip.append(undoBtn);
    }
    return chip;
  }

  private _renderOutboxBanner(doc: Document, d: FlywheelDashboardData | null): void {
    const host = this._outboxBanner;
    if (!host) return;
    const inlineBindings = new Set<string>();
    if (d?.attention_items) {
      for (const it of d.attention_items) {
        if (it.primary_action === 'accept_triage' && it.binding_id) {
          inlineBindings.add(it.binding_id);
        }
      }
    }
    const conflicts = this._queuedTriage.filter((e) => e.status === 'conflict');
    const unresolved = this._queuedTriage.filter(
      (e) => e.status === 'failed' || e.status === 'unknown',
    );
    const detachedQueued = this._queuedTriage.filter(
      (e) => (e.status === 'queued' || e.status === 'inflight') && !inlineBindings.has(e.bindingId),
    );
    const sig = [
      String(this._offline),
      ...conflicts.map(
        (e) => `c:${e.clientOpId}:${e.bindingId}:${e.action}:${e.currentRevision ?? ''}:${e.conflictReason ?? ''}`,
      ),
      ...unresolved.map(
        (e) => `u:${e.clientOpId}:${e.bindingId}:${e.action}:${e.status}:${e.errorMessage ?? ''}`,
      ),
      ...detachedQueued.map((e) => `q:${e.clientOpId}:${e.bindingId}:${e.action}:${e.status}`),
    ].join('|');
    if (conflicts.length === 0 && unresolved.length === 0 && detachedQueued.length === 0) {
      host.hidden = true;
      if (this._outboxBannerSig !== '') {
        this._outboxBannerSig = '';
        host.replaceChildren();
      }
      return;
    }
    host.hidden = false;
    if (this._outboxBannerSig === sig) return;
    this._outboxBannerSig = sig;

    const nodes: HTMLElement[] = [];
    for (const c of conflicts) {
      const card = el(doc, 'div', 'fw-conflict-card');
      card.dataset['outboxConflict'] = c.bindingId;
      card.dataset['clientOpId'] = c.clientOpId;
      card.dataset['tone'] = 'warn';
      card.setAttribute('role', 'alert');
      const revHint = c.currentRevision ? ` (latest ${c.currentRevision.slice(0, 12)})` : '';
      const msg = el(
        doc,
        'span',
        'fw-conflict-msg',
        `Needs review · ${queuedActionLabel(c.action)} ${c.bindingId} conflicted (409)${revHint}. Server state was kept.`,
      );
      const acts = el(doc, 'div', 'fw-row-actions');
      if (c.currentRevision && this._cb.onResolveTriageConflict) {
        const applyBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
        applyBtn.type = 'button';
        applyBtn.dataset['conflictAction'] = 'apply-latest';
        applyBtn.dataset['clientOpId'] = c.clientOpId;
        applyBtn.addEventListener('click', () => {
          this._cb.onResolveTriageConflict?.(c, 'apply-latest');
        });
        acts.append(applyBtn);
      }
      if (this._cb.onResolveTriageConflict) {
        const keepBtn = el(doc, 'button', 'fw-btn', 'Keep server');
        keepBtn.type = 'button';
        keepBtn.dataset['conflictAction'] = 'take-server';
        keepBtn.dataset['clientOpId'] = c.clientOpId;
        keepBtn.addEventListener('click', () => {
          this._cb.onResolveTriageConflict?.(c, 'take-server');
        });
        acts.append(keepBtn);
      }
      card.append(msg, acts);
      nodes.push(card);
    }
    for (const u of unresolved) {
      const card = el(doc, 'div', 'fw-conflict-card');
      card.dataset['outboxStatus'] = u.status;
      card.dataset['clientOpId'] = u.clientOpId;
      card.dataset['tone'] = 'warn';
      card.setAttribute('role', 'alert');
      const text =
        u.status === 'unknown'
          ? `Outcome unknown · ${queuedActionLabel(u.action)} ${u.bindingId} may have applied — inspect state before retrying.`
          : `Failed · ${queuedActionLabel(u.action)} ${u.bindingId}${u.errorMessage ? `: ${u.errorMessage}` : ''}.`;
      const msg = el(doc, 'span', 'fw-conflict-msg', text);
      const acts = el(doc, 'div', 'fw-row-actions');
      if (this._cb.onDismissQueuedTriage) {
        const dismissBtn = el(doc, 'button', 'fw-btn', 'Dismiss');
        dismissBtn.type = 'button';
        dismissBtn.dataset['outboxAction'] = 'dismiss';
        dismissBtn.dataset['clientOpId'] = u.clientOpId;
        dismissBtn.addEventListener('click', () => {
          this._cb.onDismissQueuedTriage?.(u.clientOpId);
        });
        acts.append(dismissBtn);
      }
      card.append(msg, acts);
      nodes.push(card);
    }
    if (detachedQueued.length > 0) {
      const row = el(doc, 'div', 'fw-outbox-queued-row');
      for (const q of detachedQueued) {
        row.append(this._buildQueuedChip(doc, q, true));
      }
      nodes.push(row);
    }
    host.replaceChildren(...nodes);
  }

  private _canQueueTriageRetry(retry: FlywheelTriageMutation, externalBinding: boolean): boolean {
    if (!this._offline || !this._canQueueOfflineTriage) return false;
    if (retry.action === 'accept') return false;
    if (
      retry.action === 'reject' &&
      (externalBinding || isFlywheelExternalExecutor(retry.executor))
    ) {
      return false;
    }
    return true;
  }

  private _syncAttentionConflict(
    doc: Document,
    ref: AttentionRowRefs,
    it: FlywheelAttentionItem,
  ): void {
    const outboxC = it.binding_id
      ? (this._queuedTriage.find(
          (e) => e.bindingId === it.binding_id && e.status === 'conflict',
        ) ?? null)
      : null;
    const c = this._triageConflict;
    const direct = !outboxC && c && it.binding_id && c.bindingId === it.binding_id ? c : null;
    if (!direct && !outboxC) {
      ref.conflictBar.hidden = true;
      return;
    }
    ref.conflictBar.hidden = false;
    if (direct) {
      const msg = el(
        doc,
        'span',
        'fw-conflict-msg',
        `Needs review · Source updated (${direct.currentRevision.slice(0, 12)}) — confirm on latest revision?`,
      );
      const isExt =
        isFlywheelExternalExecutor(it.executor_id) ||
        Boolean(
          this._triageDetail?.bindingId === direct.bindingId &&
            (this._triageDetail.externalExecutor ||
              isFlywheelExternalExecutor(this._triageDetail.executorName)),
        );
      const canQueueRetry = this._canQueueTriageRetry(direct.retry, isExt);
      const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
      retryBtn.type = 'button';
      retryBtn.dataset['attentionAction'] = 'confirm-conflict';
      retryBtn.disabled = !this._cb.onTriage || (this._offline && !canQueueRetry);
      markOfflineTriageButton(retryBtn, this._offline, canQueueRetry);
      retryBtn.addEventListener('click', () => {
        this._cb.onTriage?.({ ...direct.retry, expectedRevision: direct.currentRevision });
      });
      ref.conflictBar.replaceChildren(msg, retryBtn);
      return;
    }
    const oc = outboxC!;
    const revText = oc.currentRevision ? ` (${oc.currentRevision.slice(0, 12)})` : '';
    const msg = el(
      doc,
      'span',
      'fw-conflict-msg',
      `Needs review · Source updated${revText} — server state kept.`,
    );
    const children: HTMLElement[] = [msg];
    if (oc.currentRevision && this._cb.onResolveTriageConflict) {
      const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
      retryBtn.type = 'button';
      retryBtn.dataset['attentionAction'] = 'confirm-conflict';
      retryBtn.addEventListener('click', () => {
        this._cb.onResolveTriageConflict?.(oc, 'apply-latest');
      });
      children.push(retryBtn);
    }
    if (this._cb.onResolveTriageConflict) {
      const keepBtn = el(doc, 'button', 'fw-btn', 'Keep server');
      keepBtn.type = 'button';
      keepBtn.dataset['attentionAction'] = 'dismiss-conflict';
      keepBtn.addEventListener('click', () => {
        this._cb.onResolveTriageConflict?.(oc, 'take-server');
      });
      children.push(keepBtn);
    }
    ref.conflictBar.replaceChildren(...children);
  }

  private _renderBand2(d: FlywheelDashboardData): void {
    const s = d.summary;
    const win = d.window;
    const mobile = this._mobileLayout;
    const q = reconcileQueuedPartition(s);
    const qParts: string[] = [];
    if (q.ready > 0 || q.total === 0) qParts.push(`${q.ready} ready`);
    if (q.dagWaiting > 0) qParts.push(mobile ? `${q.dagWaiting} deps` : `${q.dagWaiting} on deps`);
    if (q.attentionBlocked > 0) qParts.push(`${q.attentionBlocked} blocked`);
    if (q.stopped > 0) qParts.push(`${q.stopped} stopped`);
    const qSub = (mobile ? qParts.slice(0, 2) : qParts).join(' · ');

    const working = intCount(s.working);
    const review = intCount(s.in_review);
    const inFlight = s.in_flight !== undefined ? intCount(s.in_flight) : working + review;
    const ifSub =
      inFlight > 0
        ? mobile
          ? `${working} work · ${review} rev`
          : `${working} working · ${review} review`
        : 'Idle';

    const approved = intCount(s.approved);
    const inBatch = intCount(s.approved_in_batch);
    const waitBatch = s.approved_waiting_batch !== undefined
      ? intCount(s.approved_waiting_batch)
      : Math.max(0, approved - inBatch);
    const appSub = approved === 0
      ? (mobile ? 'Clear' : 'None waiting')
      : inBatch > 0
        ? (mobile ? `${inBatch} batch · ${waitBatch} wait` : `${inBatch} in batch · ${waitBatch} waiting`)
        : (mobile ? `${waitBatch} ready` : `${waitBatch} ready to merge`);

    const promoting = intCount(s.submitted);
    const pl = d.lane_health?.promote_lane;
    const tip = s.promoting_target_tip ?? pl?.target_tip ?? null;
    const live = s.live_promoted_rev ?? pl?.live_promoted_rev ?? pl?.last_promoted_rev ?? null;
    const promSub = promoting > 0 && tip
      ? `to @${tip}`
      : live
        ? `live @${live}`
        : 'Idle';
    const promTip = promoting > 0 && tip && live ? `to @${tip} · live @${live}` : promSub;

    const landed = intCount(s.landed_in_window);
    const today = intCount(s.landed_today_local ?? s.landed_today);
    const noChange = intCount(s.closed_no_change_in_window);
    const landSub = mobile
      ? `${formatRate(s.changes_per_hr)}/hr · ${today} today`
      : `${formatRate(s.changes_per_hr)}/hr · ${today} today${noChange > 0 ? ` · +${noChange} no-change` : ''}`;

    const bn = s.bottleneck_stage;
    const updates: readonly {
      readonly id: FlywheelStageTileId;
      readonly label: string;
      readonly count: number;
      readonly sub: string;
      readonly bottleneck: boolean;
    }[] = [
      { id: 'queued', label: 'Queued', count: q.total, sub: qSub, bottleneck: bn === 'queued' },
      { id: 'in_flight', label: 'In Flight', count: inFlight, sub: ifSub, bottleneck: bn === 'working' || bn === 'in_review' },
      { id: 'approved', label: 'Approved', count: approved, sub: appSub, bottleneck: bn === 'approved' },
      { id: 'promoting', label: 'Promoting', count: promoting, sub: promSub, bottleneck: bn === 'submitted' },
      { id: 'landed', label: `Landed (${win})`, count: landed, sub: landSub, bottleneck: false },
    ];

    for (const u of updates) {
      const ref = this._stageRefs.get(u.id)!;
      const selected = this._stageFilter === u.id && this._itemsOpen;
      const kpiSheetOpen = mobile && this._drawerTarget?.kind === 'kpi' && this._drawerTarget.id === u.id;
      setText(ref.label, u.label);
      setText(ref.count, formatNumber(u.count, { maxDecimals: 0 }));
      setText(ref.sub, u.sub);
      const subFull = u.id === 'promoting' ? promTip : u.sub;
      const bnNote = u.bottleneck ? ` · Bottleneck: ${s.bottleneck_reason || 'highest stage load'}` : '';
      ref.btn.title = `${u.label}: ${u.count} (${subFull})${bnNote}`;
      if (mobile) {
        ref.btn.setAttribute('aria-haspopup', 'dialog');
        ref.btn.setAttribute('aria-expanded', kpiSheetOpen ? 'true' : 'false');
        ref.btn.removeAttribute('aria-pressed');
      } else {
        ref.btn.removeAttribute('aria-haspopup');
        ref.btn.removeAttribute('aria-expanded');
        ref.btn.setAttribute('aria-pressed', selected ? 'true' : 'false');
      }
      setData(ref.wrap, 'selected', selected || kpiSheetOpen ? 'true' : null);
      setData(ref.wrap, 'bottleneck', u.bottleneck ? 'true' : null);
    }

    const sl = d.lane_health?.submit_lane;
    const submitTone = sl?.baseline_red
      ? 'danger'
      : sl?.paused || sl?.state === 'backoff' || intCount(sl?.consecutive_errors) > 0
        ? 'warn'
        : sl?.active_prep || intCount(sl?.queued) > 0
          ? 'accent'
          : 'ok';
    const submitVal = sl?.paused
      ? 'Paused'
      : sl?.baseline_red
        ? 'Baseline red'
        : sl?.state === 'backoff'
          ? 'Backoff'
          : sl?.active_prep?.batch_id
            ? `#${sl.active_prep.batch_id} ${sl.active_prep.phase ?? 'active'} · ${intCount(sl.queued)} queued`
            : intCount(sl?.queued ?? approved) > 0
              ? `${intCount(sl?.queued ?? approved)} queued`
              : 'Idle';
    this._updateLanePill('submit', 'Submit', submitVal, submitTone);

    const promoteTone = pl?.blocked_culprit_rev
      ? 'danger'
      : pl?.paused
        ? 'warn'
        : intCount(pl?.promoting ?? promoting) > 0
          ? 'accent'
          : 'ok';
    const promoteFull = pl?.paused
      ? 'Paused'
      : pl?.blocked_culprit_rev
        ? `Blocked @${pl.blocked_culprit_rev}`
        : tip && live
          ? `live @${live} → @${tip}`
          : tip
            ? `→ @${tip}`
            : live
              ? `live @${live}`
              : 'Idle';
    const promoteVal = mobile && tip && live && !pl?.paused && !pl?.blocked_culprit_rev
      ? `→ @${tip}`
      : promoteFull;
    this._updateLanePill('promote', 'Promote', promoteVal, promoteTone, promoteFull);

    const cb = d.lane_health?.circuit_breaker;
    const parkedN = intCount(cb?.parked_count);
    const breakerTone = cb?.circuit_open
      ? 'danger'
      : cb?.external_pause_active || parkedN > 0
        ? 'warn'
        : 'ok';
    const breakerVal = cb?.circuit_open
      ? 'Open'
      : cb?.external_pause_active
        ? 'Dispatch paused'
        : parkedN > 0
          ? `${parkedN} parked`
          : 'OK';
    this._updateLanePill('breaker', 'Breaker', breakerVal, breakerTone);

    const mt = d.lane_health?.merge_train;
    const assembled = intCount(mt?.batches_assembled);
    const promoted = intCount(mt?.batches_promoted);
    const passPct = typeof mt?.pass_pct === 'number' && Number.isFinite(mt.pass_pct)
      ? Math.round(mt.pass_pct)
      : null;
    const trainTone = passPct !== null && passPct < 70 ? 'warn' : 'ok';
    const trainFull = assembled > 0 ? `${promoted} promoted · ${passPct ?? 0}% clean` : 'No batches';
    const trainVal = mobile && assembled > 0 ? `${promoted} · ${passPct ?? 0}% clean` : trainFull;
    this._updateLanePill('train', `Train (${win})`, trainVal, trainTone, trainFull);

    const cycleN = intCount(
      s.cycle_sample_count ?? (s.median_cycle_ms !== null ? s.landed_in_window : 0),
    );
    const cycleHead = `Cycle (${win})`;
    const cycleVal = cycleN > 0 && s.median_cycle_ms !== null
      ? `p50 ${formatDur(s.median_cycle_ms)} · p90 ${formatDur(s.p90_cycle_ms)} (N=${cycleN})`
      : '— (N=0)';
    if (this._cycleName) setText(this._cycleName, cycleHead);
    setText(this._cycleText!, cycleVal);
    if (this._cycleText!.parentElement) this._cycleText!.parentElement.title = `${cycleHead}: ${cycleVal}`;
  }

  private _updateLanePill(
    id: FlywheelLaneId,
    name: string,
    val: string,
    tone: 'ok' | 'warn' | 'danger' | 'accent',
    fullVal: string = val,
  ): void {
    const ref = this._laneRefs.get(id)!;
    const active = this._drawerTarget?.kind === 'lane' && this._drawerTarget.id === id;
    ref.dot.dataset['tone'] = tone;
    ref.btn.dataset['tone'] = tone;
    ref.btn.title = `${name}: ${fullVal}`;
    ref.btn.setAttribute('aria-expanded', active ? 'true' : 'false');
    setData(ref.btn, 'drawerOpen', active ? 'true' : null);
    setText(ref.name, name);
    setText(ref.val, val);
  }

  private _renderAutoFixing(doc: Document, d: FlywheelDashboardData): void {
    const items = d.auto_fixing ?? [];
    const total = Math.max(items.length, intCount(d.auto_fixing_total));
    if (items.length === 0) {
      this._autoFixCard!.hidden = true;
      syncChildren(this._autoFixList!, []);
      this._autoFixRefs.clear();
      return;
    }
    this._autoFixCard!.hidden = false;
    const expanded = (!this._mobileLayout && items.length <= 2) || this._autoFixOpen;
    setText(
      this._autoFixLabel!,
      this._mobileLayout
        ? `Swarm auto-fixing ${total} ${total === 1 ? 'item' : 'items'}`
        : `Swarm Auto-Fixing (${total})`,
    );
    this._autoFixToggle!.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    this._autoFixIcon!.setAttribute('name', expanded ? 'chevron-down' : 'chevron-right');
    this._autoFixList!.hidden = !expanded;
    if (!expanded) return;

    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const af of items) {
      seen.add(af.subject);
      let ref = this._autoFixRefs.get(af.subject);
      if (!ref) {
        const row = el(doc, 'div', 'fw-autofix-row');
        row.dataset['autofixSubject'] = af.subject;
        const title = el(doc, 'span', 'fw-autofix-title');
        const meta = el(doc, 'span', 'fw-autofix-meta');
        const taskBtn = el(doc, 'button', 'fw-btn', 'View Task');
        taskBtn.type = 'button';
        const created: AutoFixRowRefs = { row, title, meta, taskBtn, taskId: '' };
        taskBtn.addEventListener('click', () => {
          if (created.taskId) {
            this._cb.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(created.taskId)}`);
          }
        });
        row.append(title, meta, taskBtn);
        row.addEventListener('click', (ev) => {
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a')) return;
          if (created.taskId) {
            this.openDrawer({ kind: 'task', id: created.taskId }, row, { focusDrawer: true });
          }
        });
        this._autoFixRefs.set(af.subject, created);
        ref = created;
      }
      setInlineCodeText(doc, ref.title, af.title);
      ref.title.title = af.title;
      const mp: string[] = [];
      const mpFull: string[] = [];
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
      if (af.change_ref) {
        mp.push(af.change_ref);
        mpFull.push(af.change_ref);
      }
      if (af.age_ms > 0) {
        const age = formatDur(af.age_ms);
        mp.push(age);
        mpFull.push(age);
      }
      setText(ref.meta, mp.join(' · '));
      ref.meta.title = mpFull.join(' · ');
      ref.taskId = af.task_id ?? '';
      setData(ref.row, 'fwNav', ref.taskId ? `task:${ref.taskId}` : null);
      setData(
        ref.row,
        'drawerOpen',
        ref.taskId && this._drawerTarget?.kind === 'task' && this._drawerTarget.id === ref.taskId
          ? 'true'
          : null,
      );
      ref.taskBtn.hidden = !ref.taskId;
      nodes.push(ref.row);
    }
    for (const k of [...this._autoFixRefs.keys()]) {
      if (!seen.has(k)) this._autoFixRefs.delete(k);
    }
    syncChildren(this._autoFixList!, nodes);
  }

  private _classifyItemTab(it: FlywheelQueueItem): FlywheelItemsTabId {
    if (!it.is_active || it.stage === 'landed') return 'landed';
    if (it.queued_bucket === 'attention_blocked') return 'action';
    if (it.queued_bucket === 'dag_waiting') return 'deps';
    if (it.blocker) return it.blocker.category === 'dependency' ? 'deps' : 'action';
    return 'active';
  }

  private _matchesStageTile(it: FlywheelQueueItem, tile: FlywheelStageTileId): boolean {
    switch (tile) {
      case 'queued':
        return it.stage === 'queued';
      case 'in_flight':
        return it.stage === 'working' || it.stage === 'in_review';
      case 'approved':
        return it.stage === 'approved';
      case 'promoting':
        return it.stage === 'submitted';
      case 'landed':
        return it.stage === 'landed' || !it.is_active;
    }
  }

  private _renderBand4Items(doc: Document, d: FlywheelDashboardData): void {
    const counts: Record<FlywheelItemsTabId, number> = { action: 0, active: 0, deps: 0, landed: 0 };
    for (const it of d.items) counts[this._classifyItemTab(it)] += 1;

    const sumParts: string[] = [];
    if (counts.action > 0) sumParts.push(`${counts.action} ${counts.action === 1 ? 'needs' : 'need'} action`);
    sumParts.push(`${counts.active} active`);
    if (counts.deps > 0) sumParts.push(`${counts.deps} on deps`);
    sumParts.push(`${counts.landed} landed (${d.window})`);
    setText(this._itemsSummary!, sumParts.join(' · '));
    this._itemsToggle!.setAttribute('aria-expanded', this._itemsOpen ? 'true' : 'false');
    this._itemsIcon!.setAttribute('name', this._itemsOpen ? 'chevron-down' : 'chevron-right');
    this._itemsBody!.hidden = !this._itemsOpen;
    if (!this._itemsOpen) return;

    const tabLabels: Record<FlywheelItemsTabId, string> = this._mobileLayout
      ? {
          action: `Action (${counts.action})`,
          active: `Active (${counts.active})`,
          deps: `Deps (${counts.deps})`,
          landed: `Landed (${counts.landed})`,
        }
      : {
          action: `Needs Action (${counts.action})`,
          active: `Active (${counts.active})`,
          deps: `On Deps (${counts.deps})`,
          landed: `Landed ${d.window} (${counts.landed})`,
        };
    for (const [tid, btn] of this._itemsTabBtns) {
      const active = !this._stageFilter && this._itemsTab === tid;
      setText(btn, tabLabels[tid]);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      setData(btn, 'active', active ? 'true' : null);
    }

    if (this._stageFilter) {
      this._itemsStageChip!.hidden = false;
      const stageNames: Record<FlywheelStageTileId, string> = {
        queued: 'Queued',
        in_flight: 'In Flight',
        approved: 'Approved',
        promoting: 'Promoting',
        landed: `Landed (${d.window})`,
      };
      setText(this._itemsStageChip!, `Stage: ${stageNames[this._stageFilter]} ×`);
    } else {
      this._itemsStageChip!.hidden = true;
    }

    const needle = this._searchText.toLowerCase();
    const filtered = d.items.filter((it) => {
      const matchTab = this._stageFilter
        ? this._matchesStageTile(it, this._stageFilter)
        : this._classifyItemTab(it) === this._itemsTab;
      if (!matchTab) return false;
      if (!needle) return true;
      return `${it.id} ${it.title} ${it.executor_label} ${it.source_label} ${it.change_ref ?? ''}`
        .toLowerCase()
        .includes(needle);
    });
    const parkedIds = new Set(
      (d.lane_health?.circuit_breaker?.parked_items ?? []).map((p) => p.task_id),
    );
    const diffAvailable = isDiffViewAvailable(doc);
    const shown = filtered.slice(0, this._itemsLimit);
    const nodes: HTMLElement[] = [];
    const seen = new Set<string>();
    for (const it of shown) {
      seen.add(it.id);
      let ref = this._itemRefs.get(it.id);
      if (!ref) {
        const row = el(doc, 'div', 'fw-item-row');
        row.setAttribute('role', 'listitem');
        row.dataset['itemId'] = it.id;
        const prio = el(doc, 'span', 'fw-prio');
        const copy = el(doc, 'div', 'fw-item-copy');
        const title = el(doc, 'span', 'fw-item-title');
        const sub = el(doc, 'span', 'fw-item-sub');
        copy.append(title, sub);
        const stage = el(doc, 'span', 'fw-chip');
        const age = el(doc, 'span', 'fw-item-age');
        const actions = el(doc, 'div', 'fw-row-actions');
        row.append(prio, copy, stage, age, actions);
        row.addEventListener('click', (ev) => {
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a')) return;
          const id = row.dataset['itemId'];
          if (id) this.openDrawer({ kind: 'task', id }, row, { focusDrawer: true });
        });
        ref = { row, prio, title, sub, stage, age, actions, actionSig: '' };
        this._itemRefs.set(it.id, ref);
      }
      ref.row.dataset['fwNav'] = `task:${it.id}`;
      setData(
        ref.row,
        'drawerOpen',
        this._drawerTarget?.kind === 'task' && this._drawerTarget.id === it.id ? 'true' : null,
      );
      const prioNum = Math.max(0, Math.min(4, it.priority));
      setText(ref.prio, `P${prioNum}`);
      ref.prio.dataset['prio'] = String(prioNum);
      setInlineCodeText(doc, ref.title, it.title);
      ref.title.title = it.title;
      const subTail: string[] = [];
      if (it.blocker?.summary) subTail.push(it.blocker.summary);
      else if (it.change_ref) subTail.push(it.change_ref);
      if (intCount(it.blocks_count) > 0) subTail.push(`blocks ${intCount(it.blocks_count)}`);
      setText(ref.sub, [formatCompactTaskId(it.id), ...subTail].join(' · '));
      ref.sub.title = [it.id, ...subTail].join(' · ');
      setText(
        ref.stage,
        it.queued_bucket === 'dag_waiting' ? 'On deps' : formatFlywheelStageLabel(it.stage, it.stage_label),
      );
      ref.stage.dataset['tone'] =
        it.queued_bucket === 'attention_blocked'
          ? 'warn'
          : it.stage === 'landed'
            ? 'ok'
            : it.queued_bucket === 'dag_waiting' || it.stage === 'queued'
              ? 'neutral'
              : it.stage === 'submitted' || it.stage === 'approved' || it.stage === 'in_review'
                ? 'accent'
                : 'info';
      setText(ref.age, formatDur(it.is_active ? it.stage_age_ms : it.total_age_ms));

      const isParked =
        parkedIds.has(it.id) ||
        it.blocker?.category === 'parked' ||
        it.blocker?.category === 'failure';
      const diffHref =
        it.change_ref && diffAvailable
          ? `/?view=diff&change=${encodeURIComponent(it.change_ref)}&task=${encodeURIComponent(it.id)}`
          : '';
      const aSig = `${isParked}|${it.url ?? ''}|${diffHref}|${this._offline}|${this._busyKey ?? ''}`;
      if (ref.actionSig !== aSig) {
        ref.actionSig = aSig;
        const aBtns: HTMLElement[] = [];
        if (isParked && this._cb.onControl) {
          const busy = this._busyKey === `control:unpark_task:${it.id}`;
          const ub = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Unparking…' : 'Unpark & Retry');
          ub.type = 'button';
          ub.disabled = this._offline || busy;
          markNeedsConnection(ub, this._offline);
          ub.addEventListener('click', () => {
            this._cb.onControl?.({ action: 'unpark_task', task_id: it.id });
          });
          aBtns.push(ub);
        }
        if (diffHref) {
          const db = el(doc, 'a', 'fw-btn', 'Open Diff');
          db.href = diffHref;
          db.dataset['action'] = 'open-diff';
          db.setAttribute('aria-label', `Open diff for ${it.id}`);
          db.addEventListener('click', (ev) => {
            if (this._cb.onNavigate && ev.button === 0 && !ev.metaKey && !ev.ctrlKey && !ev.shiftKey && !ev.altKey) {
              ev.preventDefault();
              this._cb.onNavigate(diffHref);
            }
          });
          aBtns.push(db);
        }
        const ob = el(doc, 'button', 'fw-btn', 'Open Task');
        ob.type = 'button';
        ob.addEventListener('click', () => {
          const target =
            it.url && isSafeUrl(it.url) && it.url.startsWith('/?')
              ? it.url
              : `/?view=tasks&task=${encodeURIComponent(it.id)}`;
          this._cb.onNavigate?.(target);
        });
        aBtns.push(ob);
        ref.actions.replaceChildren(...aBtns);
      }
      nodes.push(ref.row);
    }
    for (const k of [...this._itemRefs.keys()]) {
      if (!seen.has(k)) this._itemRefs.delete(k);
    }
    syncChildren(this._itemsList!, nodes);
    if (nodes.length === 0) {
      const isFiltered = this._hasActiveItemsFilter();
      let sc = this._itemsEmptyCard;
      if (!sc) {
        sc = doc.createElement('imp-state-card');
        this._itemsEmptyCard = sc;
      }
      sc.setAttribute('kind', 'empty');
      setData(sc, 'filtered', isFiltered ? 'true' : 'false');
      sc.title = isFiltered ? 'No matching pipeline items' : 'No pipeline items';
      sc.setAttribute(
        'description',
        isFiltered ? 'No items match the active filter.' : 'No items in this slice.',
      );
      if (isFiltered) {
        const acts = this._ensureClearFilterActions(doc, 'items');
        if (acts.parentElement !== sc) sc.append(acts);
      } else if (this._itemsEmptyActions?.parentElement === sc) {
        this._itemsEmptyActions.remove();
      }
      syncChildren(this._itemsEmpty!, [sc]);
      this._itemsEmpty!.hidden = false;
    } else {
      syncChildren(this._itemsEmpty!, []);
      this._itemsEmpty!.hidden = true;
    }

    if (filtered.length > this._itemsLimit) {
      this._itemsMoreBtn!.hidden = false;
      setText(this._itemsMoreBtn!, `Show more (${filtered.length - this._itemsLimit} remaining)`);
    } else {
      this._itemsMoreBtn!.hidden = true;
    }
  }

  private _renderBand4Trends(doc: Document, d: FlywheelDashboardData): void {
    const s = d.summary;
    setText(
      this._trendsSummary!,
      `${d.window} · ${formatRate(s.changes_per_hr)}/hr avg · ${formatRate(s.rolling_changes_per_hr)}/hr rolling · ${d.executors.length} ${d.executors.length === 1 ? 'executor' : 'executors'}`,
    );
    this._trendsToggle!.setAttribute('aria-expanded', this._trendsOpen ? 'true' : 'false');
    this._trendsIcon!.setAttribute('name', this._trendsOpen ? 'chevron-down' : 'chevron-right');

    // Lazy mount: zero chart/table DOM allocated while collapsed (Edge Case #4).
    if (!this._trendsOpen) {
      if (this._lazyTrends) this._lazyTrends.body.hidden = true;
      return;
    }

    if (!this._lazyTrends) {
      definePlot();
      const body = el(doc, 'div', 'fw-fold-body fw-trends-body');
      const charts = el(doc, 'div', 'fw-charts-grid');

      const pBox = el(doc, 'div', 'fw-chart-box');
      const pHead = el(doc, 'div', 'fw-chart-head');
      pHead.append(el(doc, 'h3', 'fw-subhead', 'Queue Pressure'));
      const pMeta = el(doc, 'span', 'fw-chart-meta');
      pHead.append(pMeta);
      const pPlot = doc.createElement('imp-plot') as ImpPlot;
      pPlot.className = 'fw-plot';
      pBox.append(pHead, pPlot);

      const tBox = el(doc, 'div', 'fw-chart-box');
      const tHead = el(doc, 'div', 'fw-chart-head');
      tHead.append(el(doc, 'h3', 'fw-subhead', 'Landing Throughput'));
      const tMeta = el(doc, 'span', 'fw-chart-meta');
      tHead.append(tMeta);
      const tPlot = doc.createElement('imp-plot') as ImpPlot;
      tPlot.className = 'fw-plot';
      tBox.append(tHead, tPlot);

      charts.append(pBox, tBox);

      const tables = el(doc, 'div', 'fw-tables-grid');
      const dwellBox = el(doc, 'div', 'fw-table-box');
      dwellBox.append(el(doc, 'h3', 'fw-subhead', 'Stage Dwell'));
      const dwellList = el(doc, 'div', 'fw-mini-table fw-dwell-table');
      dwellBox.append(dwellList);

      const execBox = el(doc, 'div', 'fw-table-box');
      execBox.append(el(doc, 'h3', 'fw-subhead', 'Executors & Sources'));
      const execList = el(doc, 'div', 'fw-mini-table fw-exec-table');
      const sourceList = el(doc, 'div', 'fw-mini-table fw-source-table');
      execBox.append(execList, sourceList);

      tables.append(dwellBox, execBox);
      body.append(charts, tables);
      this._trendsCard!.append(body);
      this._lazyTrends = {
        body,
        pMeta,
        pPlot,
        tMeta,
        tPlot,
        dwellList,
        execList,
        sourceList,
        pressureSig: '',
        throughputSig: '',
        tablesSig: '',
      };
    }

    const lt = this._lazyTrends;
    lt.body.hidden = false;
    const xDomain = computeFlywheelXDomain(d.window, d.now_ms);
    const xAxis: AxisSpec = {
      domain: xDomain,
      grid: false,
      tickFormat: (v) => formatFlywheelTimeTick(v, d.window),
    };

    const pBuckets = d.pressure_series.buckets;
    const pSig = `${d.window}|${d.snapshot_gen ?? ''}|${pBuckets.length}|${pBuckets[pBuckets.length - 1]?.ts_ms ?? 0}|${pBuckets[pBuckets.length - 1]?.total ?? 0}`;
    if (lt.pressureSig !== pSig) {
      lt.pressureSig = pSig;
      let peak = 0;
      for (const b of pBuckets) if (b.total > peak) peak = b.total;
      setText(lt.pMeta, `Peak ${Math.round(peak)} · ${formatDur(d.pressure_series.bucket_ms)} buckets`);
      const xs = Float64Array.from(pBuckets, (b) => b.ts_ms);
      const pMarks: PlotMark[] = pBuckets.length > 0
        ? PRESSURE_STAGES.map((st) => ({
            type: 'area',
            curve: 'step',
            stack: true,
            tone: st.tone,
            label: st.label,
            data: {
              x: xs,
              y: Float64Array.from(pBuckets, (b) => Math.max(0, b.by_stage[st.key] ?? 0)),
            },
          }))
        : [{ type: 'line', label: 'WIP', data: { x: new Float64Array(0), y: new Float64Array(0) } }];
      lt.pPlot.setProps({
        title: 'Queue Pressure',
        x: xAxis,
        y: {
          domain: computeFlywheelYDomain(peak, 'count'),
          unit: 'items',
          label: 'items',
          grid: true,
          tickFormat: formatFlywheelCountTick,
        },
        syncKey: 'flywheel',
        brush: 'none',
        legend: pBuckets.length > 0,
        marks: pMarks,
      });
    }

    const tBuckets = d.throughput_series.buckets;
    const tBms = d.throughput_series.bucket_ms > 0 ? d.throughput_series.bucket_ms : HOUR_MS;
    const hasPartial = tBuckets.some((b) => b.partial === true);
    const avgRate = Number.isFinite(s.changes_per_hr) && s.changes_per_hr > 0 ? s.changes_per_hr : 0;
    const tSig = `${d.window}|${d.snapshot_gen ?? ''}|${tBuckets.length}|${tBuckets[tBuckets.length - 1]?.ts_ms ?? 0}|${s.landed_in_window}|${avgRate}|${hasPartial}`;
    if (lt.throughputSig !== tSig) {
      lt.throughputSig = tSig;
      let peakRate = avgRate;
      for (const b of tBuckets) if (b.rate_per_hr > peakRate) peakRate = b.rate_per_hr;
      setText(
        lt.tMeta,
        `${formatRate(s.changes_per_hr)}/hr avg · ${formatDur(tBms)} buckets${hasPartial ? ' · last partial' : ''}`,
      );
      const tMarks: PlotMark[] = tBuckets.length > 0
        ? [
            {
              type: 'bar',
              tone: 'ok',
              x: 'x',
              x2: 'x2',
              y: 'y',
              label: 'Landed/hr',
              data: {
                x: Float64Array.from(tBuckets, (b) => b.ts_ms),
                x2: Float64Array.from(tBuckets, (b) => b.ts_ms + tBms * 0.86),
                y: Float64Array.from(tBuckets, (b) => Math.max(0, b.rate_per_hr)),
              },
            },
            ...(avgRate > 0
              ? [
                  {
                    type: 'rule' as const,
                    tone: 'muted' as const,
                    y: 'y',
                    label: `${formatRate(avgRate)}/hr avg`,
                    data: { y: Float64Array.of(avgRate) },
                  },
                ]
              : []),
          ]
        : [{ type: 'line', label: 'Rate', data: { x: new Float64Array(0), y: new Float64Array(0) } }];
      lt.tPlot.setProps({
        title: 'Landing Throughput',
        x: xAxis,
        y: {
          domain: computeFlywheelYDomain(peakRate, 'rate'),
          unit: '/hr',
          label: '/hr',
          grid: true,
          tickFormat: formatFlywheelRateTick,
        },
        syncKey: 'flywheel',
        brush: 'none',
        legend: false,
        marks: tMarks,
      });
    }

    const activeSources = d.sources
      .filter((src) => src.active_count > 0 || src.landed_count > 0)
      .sort((a, b) => b.active_count - a.active_count || b.landed_count - a.landed_count || a.label.localeCompare(b.label));
    const tblSig = [
      d.window,
      d.stages.map((st) => `${st.id}:${st.count}:${st.median_dwell_ms ?? ''}:${st.p90_dwell_ms ?? ''}:${st.is_bottleneck ? 1 : 0}:${st.is_active ? 1 : 0}:${st.oldest_item_id ?? ''}`).join(','),
      d.executors.map((ex) => `${ex.id}:${ex.label}:${ex.active_count}:${ex.landed_count}:${ex.changes_per_hr}`).join(','),
      activeSources.map((src) => `${src.id}:${src.label}:${src.active_count}:${src.landed_count}`).join(','),
    ].join('|');
    if (lt.tablesSig !== tblSig) {
      lt.tablesSig = tblSig;
      const dHead = el(doc, 'div', 'fw-mini-row fw-mini-head');
      dHead.append(
        el(doc, 'span', 'fw-mini-name', 'Stage'),
        el(doc, 'span', 'fw-mini-num', 'Now'),
        el(doc, 'span', 'fw-mini-meta', 'p50'),
        el(doc, 'span', 'fw-mini-meta', 'p90'),
      );
      lt.dwellList.replaceChildren(
        dHead,
        ...d.stages.map((st) => {
          const r = el(doc, 'div', 'fw-mini-row');
          if (st.is_bottleneck) r.dataset['bottleneck'] = 'true';
          if (!st.is_active) r.dataset['terminal'] = 'true';
          const nameText = formatFlywheelStageLabel(st.id, st.label);
          const nameEl = el(doc, 'span', 'fw-mini-name', nameText);
          if (st.is_bottleneck || st.oldest_item_id) {
            const notes: string[] = [nameText];
            if (st.is_bottleneck) notes.push('Current bottleneck');
            if (st.oldest_item_id && st.oldest_age_ms !== null) {
              notes.push(`oldest ${st.oldest_item_id} (${formatDur(st.oldest_age_ms)})`);
            }
            r.title = notes.join(' · ');
          }
          r.append(nameEl, el(doc, 'span', 'fw-mini-num', String(st.count)));
          if (!st.is_active && st.median_dwell_ms === null && st.p90_dwell_ms === null) {
            r.append(el(doc, 'span', 'fw-mini-meta fw-mini-span', `Completed (${d.window})`));
          } else {
            r.append(
              el(doc, 'span', 'fw-mini-meta', formatDur(st.median_dwell_ms)),
              el(doc, 'span', 'fw-mini-meta', formatDur(st.p90_dwell_ms)),
            );
          }
          return r;
        }),
      );

      const eHead = el(doc, 'div', 'fw-mini-row fw-mini-head');
      eHead.append(
        el(doc, 'span', 'fw-mini-name', 'Executor'),
        el(doc, 'span', 'fw-mini-meta', 'Rate'),
        el(doc, 'span', 'fw-mini-num', 'Active'),
        el(doc, 'span', 'fw-mini-meta', 'Landed'),
      );
      lt.execList.replaceChildren(
        eHead,
        ...d.executors.map((ex) => {
          const r = el(doc, 'div', 'fw-mini-row');
          r.append(
            el(doc, 'span', 'fw-mini-name', ex.label),
            el(doc, 'span', 'fw-mini-meta', typeof ex.changes_per_hr === 'number' && Number.isFinite(ex.changes_per_hr) ? `${formatRate(ex.changes_per_hr)}/hr` : '—'),
            el(doc, 'span', 'fw-mini-num', typeof ex.active_count === 'number' ? String(ex.active_count) : '—'),
            el(doc, 'span', 'fw-mini-meta', typeof ex.landed_count === 'number' ? String(ex.landed_count) : '—'),
          );
          return r;
        }),
      );

      if (activeSources.length > 0) {
        const sHead = el(doc, 'div', 'fw-mini-row fw-mini-head');
        sHead.append(
          el(doc, 'span', 'fw-mini-name', 'Source'),
          el(doc, 'span', 'fw-mini-num', 'Active'),
          el(doc, 'span', 'fw-mini-meta', 'Landed'),
        );
        lt.sourceList.replaceChildren(
          sHead,
          ...activeSources.map((src) => {
            const r = el(doc, 'div', 'fw-mini-row');
            const label = formatFlywheelSourceLabel(src.label);
            const nameEl = el(doc, 'span', 'fw-mini-name', label);
            nameEl.title = label;
            r.append(
              nameEl,
              el(doc, 'span', 'fw-mini-num', String(src.active_count)),
              el(doc, 'span', 'fw-mini-meta', String(src.landed_count)),
            );
            return r;
          }),
        );
        lt.sourceList.hidden = false;
      } else {
        lt.sourceList.replaceChildren();
        lt.sourceList.hidden = true;
      }
    }
  }

  private _renderPopover(): void {
    const kind = this._popKind;
    const body = this._popBody;
    if (!kind || !body) return;
    const doc = this.ownerDocument;
    const d = this._data;
    if (this._pop) setData(this._pop, 'popKind', kind.type);
    if (kind.type !== 'controls') {
      this._popControlsSig = '';
      this._pendingControlFocusSlot = null;
    }

    const mkHead = (title: string): HTMLElement => {
      this._pop?.setAttribute('aria-label', title);
      const h = el(doc, 'div', 'fw-pop-head');
      h.append(el(doc, 'span', 'fw-pop-title', title));
      const close = el(doc, 'button', 'fw-icon-btn');
      close.type = 'button';
      close.setAttribute('aria-label', 'Close popover');
      const xi = doc.createElement('imp-icon');
      xi.setAttribute('name', 'x');
      xi.setAttribute('size', 'sm');
      close.append(xi);
      close.addEventListener('click', () => {
        this._popKind = null;
        this._popControlsSig = '';
        this._pendingControlFocusSlot = null;
        this._pop?.hide();
        this._syncControlsExpanded();
      });
      h.append(close);
      return h;
    };

    if (kind.type === 'kpi' && d) {
      const info = buildKpiExplainContent(d, kind.id, this._health);
      const list = el(doc, 'div', 'fw-kv-list');
      for (const r of info.rows) list.append(this._kvRow(doc, r.label, r.value));
      const foot = el(doc, 'div', 'fw-pop-foot');
      foot.append(el(doc, 'span', 'fw-pop-scope', info.scope));
      const pinBtn = el(doc, 'button', 'fw-btn', 'Open in drawer');
      pinBtn.type = 'button';
      pinBtn.dataset['kpiAction'] = 'open-drawer';
      pinBtn.addEventListener('click', () => {
        const anchor = this._pop?.anchor instanceof HTMLElement ? this._pop.anchor : null;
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
      body.replaceChildren(mkHead('Filters'), ...this._buildFiltersNodes(doc, d));
      return;
    }

    if (kind.type === 'controls') {
      const model = this._controlsModel(d, false);
      if (this._popControlsSig === model.sig && body.firstElementChild !== null) return;
      this._popControlsSig = model.sig;
      this._replaceControlsBody(
        doc,
        body,
        [mkHead('Operator Controls'), ...this._buildControlsNodes(doc, d, model, false)],
      );
      return;
    }

    if (kind.type === 'resolved') {
      body.replaceChildren(mkHead('Snoozed & Dismissed Triage'), ...this._buildResolvedNodes(doc));
    }
  }

  private _buildFiltersNodes(doc: Document, d: FlywheelDashboardData | null): HTMLElement[] {
    const parts: HTMLElement[] = [];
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
      const allBtn = el(doc, 'button', 'fw-btn', 'All');
      allBtn.type = 'button';
      allBtn.dataset['controlSlot'] = `facet:${key}:all`;
      allBtn.setAttribute('aria-pressed', current === 'all' ? 'true' : 'false');
      setData(allBtn, 'active', current === 'all' ? 'true' : null);
      allBtn.addEventListener('click', () => onPick('all'));
      chips.append(allBtn);
      for (const it of items) {
        const b = el(doc, 'button', 'fw-btn', it.label);
        b.type = 'button';
        b.dataset['controlSlot'] = `facet:${key}:${it.id}`;
        const act = normalizeFlywheelFacet(it.id) === current;
        b.setAttribute('aria-pressed', act ? 'true' : 'false');
        setData(b, 'active', act ? 'true' : null);
        b.addEventListener('click', () => onPick(toggleFlywheelFacet(current, it.id)));
        chips.append(b);
      }
      g.append(chips);
      return g;
    };
    parts.push(
      mkFacetGroup('executor', 'Executor', d?.executors ?? [], this._executor, (id) => this._cb.onSelectExecutor?.(id)),
      mkFacetGroup('source', 'Source', d?.sources ?? [], this._source, (id) => this._cb.onSelectSource?.(id)),
    );
    if (this._executor !== 'all' || this._source !== 'all') {
      const foot = el(doc, 'div', 'fw-pop-foot');
      const reset = el(doc, 'button', 'fw-btn', 'Reset filters');
      reset.type = 'button';
      reset.dataset['action'] = 'reset-filters';
      reset.dataset['controlSlot'] = 'facet:reset';
      reset.addEventListener('click', () => this._cb.onResetFilters?.());
      foot.append(reset);
      parts.push(foot);
    }
    return parts;
  }

  private _controlsModel(d: FlywheelDashboardData | null, includeView: boolean): FlywheelControlsModel {
    return buildFlywheelControlsModel({
      data: d,
      health: this._health,
      healthUnavailable: this._healthUnavailable,
      healthRunningSuite: this._healthRunningSuite,
      hasControl: Boolean(this._cb.onControl),
      hasRunHealth: Boolean(this._cb.onRunHealth),
      hasOpenResolved: Boolean(this._cb.onOpenResolvedTriage),
      offline: this._offline,
      busyKey: this._busyKey,
      actionError: this._actionError !== this._dismissedNotice ? this._actionError : null,
      loading: this._loading,
      revalidating: this._revalidating,
      fetchedAtMs: this._fetchedAtMs ?? this._lastSyncedAtMs,
      nowMs: Date.now(),
      includeView,
      executor: this._executor,
      source: this._source,
    });
  }

  private _replaceControlsBody(doc: Document, body: HTMLElement, nodes: readonly HTMLElement[]): void {
    const active = doc.activeElement;
    let targetSlot: string | null = null;
    if (active instanceof HTMLElement && body.contains(active) && active.dataset['controlSlot']) {
      targetSlot = active.dataset['controlSlot'];
    } else if (
      this._pendingControlFocusSlot !== null &&
      (active === null ||
        active === doc.body ||
        active === doc.documentElement ||
        active === this._sheet ||
        active === this._pop)
    ) {
      targetSlot = this._pendingControlFocusSlot;
    } else {
      this._pendingControlFocusSlot = null;
    }
    body.replaceChildren(...nodes);
    if (!targetSlot) return;
    let match: HTMLButtonElement | null = null;
    for (const btn of body.querySelectorAll<HTMLButtonElement>('button[data-control-slot]')) {
      if (btn.dataset['controlSlot'] === targetSlot) {
        match = btn;
        break;
      }
    }
    if (!match) {
      this._pendingControlFocusSlot = null;
    } else if (match.disabled) {
      // Remember the slot while an in-flight mutation disables the button, then restore once re-enabled.
      this._pendingControlFocusSlot = targetSlot;
    } else {
      this._pendingControlFocusSlot = null;
      match.focus({ preventScroll: true });
    }
  }

  private _runControlCmd(cmd: FlywheelControlCmdId, ev: MouseEvent): void {
    switch (cmd) {
      case 'pause_dispatch':
      case 'resume_dispatch':
        this._cb.onControl?.({ action: cmd });
        return;
      case 'reset_breaker':
        if (!ev.isTrusted) return;
        this.closeFilters();
        if (this._mobileAuxSheet !== null) this.closeDrawer({ emit: false, restoreFocus: false });
        this._cb.onControl?.({ action: 'reset_breaker', confirmed: true });
        return;
      case 'pause_submit':
        this._cb.onControl?.({ action: 'pause_train', lane: 'submit' });
        return;
      case 'resume_submit':
        this._cb.onControl?.({ action: 'resume_train', lane: 'submit' });
        return;
      case 'kick_submit':
        this._cb.onControl?.({ action: 'kick_train', lane: 'submit' });
        return;
      case 'pause_promote':
        this._cb.onControl?.({ action: 'pause_train', lane: 'promote' });
        return;
      case 'resume_promote':
        this._cb.onControl?.({ action: 'resume_train', lane: 'promote' });
        return;
      case 'kick_promote':
        this._cb.onControl?.({ action: 'kick_train', lane: 'promote' });
        return;
      case 'run_due_health':
        this._cb.onRunHealth?.({ onlyDue: true });
        return;
      case 'open_resolved':
        if (this._resolvedTriage === null && this._cb.onOpenResolvedTriage) {
          this._resolvedTriageLoading = true;
        }
        this._cb.onOpenResolvedTriage?.();
        if (this._mobileLayout) {
          this._openAuxSheet('resolved', this._mobileAuxOpener ?? this._controlsBtn!);
        } else {
          this._popKind = { type: 'resolved' };
          this._renderPopover();
          this._syncControlsExpanded();
        }
        return;
      case 'refresh':
        this.closeFilters();
        if (this._mobileAuxSheet !== null) this.closeDrawer({ emit: false, restoreFocus: true });
        this._cb.onRefresh?.();
        return;
    }
  }

  private _buildControlsNodes(
    doc: Document,
    d: FlywheelDashboardData | null,
    model: FlywheelControlsModel,
    includeView: boolean,
  ): HTMLElement[] {
    const mkIcon = (name: string): HTMLElement => {
      const ic = doc.createElement('imp-icon');
      ic.setAttribute('name', name);
      ic.setAttribute('size', 'sm');
      ic.setAttribute('aria-hidden', 'true');
      return ic;
    };
    const mkActionBtn = (spec: FlywheelControlActionSpec): HTMLButtonElement => {
      const cls =
        spec.variant === 'primary'
          ? 'fw-btn fw-btn-primary'
          : spec.variant === 'danger'
            ? 'fw-btn fw-btn-danger'
            : 'fw-btn';
      const b = el(doc, 'button', cls);
      b.type = 'button';
      b.dataset['controlCmd'] = spec.cmd;
      b.dataset['controlSlot'] = spec.slot;
      b.disabled = spec.disabled;
      const needsConnection =
        this._offline && spec.cmd !== 'refresh' && spec.cmd !== 'open_resolved';
      markNeedsConnection(b, needsConnection, spec.title);
      b.setAttribute('aria-label', spec.ariaLabel);
      if (spec.busy) b.setAttribute('aria-busy', 'true');
      if (spec.icon) b.append(mkIcon(spec.icon));
      b.append(el(doc, 'span', 'fw-ctrl-btn-label', spec.label));
      b.addEventListener('click', (ev) => this._runControlCmd(spec.cmd, ev));
      return b;
    };
    const mkSection = (groupId: string, heading: string): HTMLElement => {
      const sec = el(doc, 'section', 'fw-ctrl-section');
      sec.dataset['controlGroup'] = groupId;
      sec.setAttribute('aria-label', heading);
      sec.append(el(doc, 'h3', 'fw-ctrl-heading', heading));
      return sec;
    };
    const mkRow = (spec: FlywheelControlRowSpec): HTMLElement => {
      const row = el(doc, 'div', 'fw-ctrl-row');
      const copy = el(doc, 'div', 'fw-ctrl-copy');
      copy.append(
        el(doc, 'span', 'fw-ctrl-title', spec.title),
        el(doc, 'p', 'fw-ctrl-desc', spec.description),
      );
      row.append(copy, mkActionBtn(spec.action));
      return row;
    };

    const stack = el(doc, 'div', 'fw-ctrl-stack');

    for (const notice of model.notices) {
      const box = el(doc, 'div', 'fw-ctrl-notice');
      box.dataset['controlNotice'] = notice.kind;
      box.dataset['tone'] = notice.tone;
      box.setAttribute('role', notice.kind === 'error' ? 'alert' : 'status');
      const iconName =
        notice.kind === 'offline' ? 'wifi-off' : notice.kind === 'error' ? 'alert-circle' : 'lock';
      box.append(mkIcon(iconName), el(doc, 'span', 'fw-notice-text', notice.text));
      stack.append(box);
    }

    if (model.breaker) {
      const alert = el(doc, 'section', 'fw-ctrl-alert');
      alert.dataset['controlGroup'] = 'breaker';
      alert.setAttribute('aria-label', model.breaker.title);
      const head = el(doc, 'div', 'fw-ctrl-alert-head');
      head.append(mkIcon('shield-alert'), el(doc, 'span', 'fw-ctrl-title', model.breaker.title));
      alert.append(
        head,
        el(doc, 'p', 'fw-ctrl-desc', model.breaker.description),
        mkActionBtn(model.breaker.action),
      );
      stack.append(alert);
    }

    const pipeSec = mkSection('pipeline', 'Pipeline');
    const pipeCard = el(doc, 'div', 'fw-ctrl-card');
    for (const st of model.stages) {
      const row = el(doc, 'div', 'fw-ctrl-stage');
      row.dataset['controlStage'] = st.id;
      row.dataset['actionCount'] = String(st.actions.length);
      const head = el(doc, 'div', 'fw-ctrl-head');
      const ident = el(doc, 'div', 'fw-ctrl-ident');
      const step = el(doc, 'span', 'fw-ctrl-step', String(st.step));
      step.setAttribute('aria-hidden', 'true');
      ident.append(step, el(doc, 'span', 'fw-ctrl-title', st.title));
      const chip = el(doc, 'span', 'fw-chip fw-ctrl-chip');
      chip.dataset['tone'] = st.statusTone;
      chip.title = `${st.title}: ${st.statusLabel}`;
      const dot = el(doc, 'span', 'fw-lane-dot');
      dot.dataset['tone'] = st.statusTone;
      dot.setAttribute('aria-hidden', 'true');
      chip.append(dot, el(doc, 'span', 'fw-ctrl-chip-text', st.statusLabel));
      head.append(ident, chip);
      const desc = el(doc, 'p', 'fw-ctrl-desc', st.description);
      const acts = el(doc, 'div', 'fw-ctrl-actions');
      for (const act of st.actions) acts.append(mkActionBtn(act));
      row.append(head, desc, acts);
      pipeCard.append(row);
    }
    pipeSec.append(pipeCard, el(doc, 'p', 'fw-ctrl-note', model.pipelineNote));
    stack.append(pipeSec);

    const checksSec = mkSection('checks', 'Checks & Triage');
    const checksCard = el(doc, 'div', 'fw-ctrl-card');
    for (const row of model.checks) checksCard.append(mkRow(row));
    checksSec.append(checksCard);
    stack.append(checksSec);

    if (includeView && model.refresh) {
      const viewSec = mkSection('view', 'View & Filters');
      const viewCard = el(doc, 'div', 'fw-ctrl-card');
      viewCard.append(mkRow(model.refresh));
      const filters = el(doc, 'div', 'fw-ctrl-filters');
      filters.append(
        el(doc, 'p', 'fw-ctrl-note', 'Filters narrow this view only.'),
        ...this._buildFiltersNodes(doc, d),
      );
      viewCard.append(filters);
      viewSec.append(viewCard);
      stack.append(viewSec);
    }

    return [stack];
  }

  private _buildResolvedNodes(doc: Document): HTMLElement[] {
    if (this._resolvedTriageLoading && !this._resolvedTriage) {
      const sk = doc.createElement('imp-skeleton');
      sk.setAttribute('lines', '2');
      sk.setAttribute('delay', '120');
      return [sk];
    }
    if (!this._resolvedTriage) {
      return [el(doc, 'div', 'fw-empty-line', 'Unable to load resolved triage.')];
    }
    if (this._resolvedTriage.length === 0) {
      return [el(doc, 'div', 'fw-empty-line', 'No snoozed or dismissed items.')];
    }
    const list = el(doc, 'div', 'fw-finding-list');
    for (const it of this._resolvedTriage) {
      const r = el(doc, 'div', 'fw-finding-row');
      const m = el(doc, 'div', 'fw-finding-main');
      const st = el(doc, 'span', 'fw-chip', it.triage_status === 'deferred' ? 'Snoozed' : 'Dismissed');
      const titleBtn = el(doc, 'button', 'fw-suite-title', it.title);
      titleBtn.type = 'button';
      titleBtn.addEventListener('click', () => {
        const anchor = this._mobileLayout
          ? this._mobileAuxOpener
          : this._pop?.anchor instanceof HTMLElement
            ? this._pop.anchor
            : null;
        this.openDrawer({ kind: 'triage', id: it.binding_id }, anchor, { focusDrawer: true });
      });
      m.append(st, titleBtn);
      const queued = this._findQueuedTriage(it.binding_id);
      if (queued && (queued.status === 'queued' || queued.status === 'inflight')) {
        r.append(m, this._buildQueuedChip(doc, queued));
      } else {
        const busy = this._busyKey === `triage:${it.binding_id}`;
        const canQueue = this._offline && this._canQueueOfflineTriage;
        const btn = el(
          doc,
          'button',
          'fw-btn',
          busy ? 'Reopening…' : it.triage_status === 'deferred' ? 'Unsnooze' : 'Reopen',
        );
        btn.type = 'button';
        btn.dataset['triageAction'] = 'reopen';
        btn.disabled = !this._cb.onTriage || (this._offline && !canQueue) || busy;
        markOfflineTriageButton(btn, this._offline, canQueue);
        btn.addEventListener('click', () => {
          this._cb.onTriage?.({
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

  private _renderAuxSheet(): void {
    const aux = this._mobileAuxSheet;
    const body = this._drawerBody;
    if (!aux || !body) return;
    const doc = this.ownerDocument;
    const d = this._data;
    const prevKey = this._drawerRenderKey;
    this._drawerRenderKey = `aux:${aux}`;
    if (aux !== 'controls') {
      this._sheetControlsSig = '';
      this._pendingControlFocusSlot = null;
    }
    if (aux === 'window') {
      this._setDrawerHeader('Observation Window', 'Time Window');
      const winLabels: Readonly<Record<FlywheelWindowId, string>> = {
        '6h': 'Last 6 hours (6h)',
        '24h': 'Last 24 hours (24h)',
        '4d': 'Last 4 days (4d)',
        '7d': 'Last 7 days (7d)',
      };
      const note = el(
        doc,
        'p',
        'fw-drawer-muted',
        'Scopes Landed, Cycle, Train, and Trends. Live queue counts and Project Health stay current.',
      );
      const list = el(doc, 'div', 'fw-menu-list');
      for (const wid of WINDOWS) {
        const active = wid === this._windowId;
        const label = winLabels[wid];
        const b = el(doc, 'button', 'fw-menu-btn fw-win-option');
        b.append(el(doc, 'span', 'fw-win-label', label));
        if (active) {
          const chk = doc.createElement('imp-icon');
          chk.setAttribute('name', 'check');
          chk.setAttribute('size', 'sm');
          chk.setAttribute('aria-hidden', 'true');
          b.append(chk);
        }
        b.type = 'button';
        b.dataset['window'] = wid;
        b.setAttribute('aria-pressed', active ? 'true' : 'false');
        setData(b, 'active', active ? 'true' : null);
        b.addEventListener('click', () => {
          const anchor = this._mobileAuxOpener;
          this._mobileAuxSheet = null;
          this._mobileAuxOpener = null;
          this._syncDrawerChrome();
          this._cb.onSelectWindow?.(wid);
          if (anchor?.isConnected) anchor.focus({ preventScroll: true });
        });
        list.append(b);
      }
      body.replaceChildren(note, list);
      return;
    }
    if (aux === 'filters') {
      this._setDrawerHeader('Flywheel Scope', 'Filters');
      body.replaceChildren(...this._buildFiltersNodes(doc, d));
      return;
    }
    if (aux === 'controls') {
      this._setDrawerHeader('Flywheel', 'Operator Controls');
      const model = this._controlsModel(d, true);
      if (prevKey === 'aux:controls' && this._sheetControlsSig === model.sig && body.firstElementChild !== null) {
        return;
      }
      this._sheetControlsSig = model.sig;
      this._replaceControlsBody(doc, body, this._buildControlsNodes(doc, d, model, true));
      return;
    }
    this._setDrawerHeader('Triage History', 'Snoozed & Dismissed');
    body.replaceChildren(...this._buildResolvedNodes(doc));
  }

  private _kvRow(doc: Document, key: string, val: string): HTMLElement {
    const row = el(doc, 'div', 'fw-kv-row');
    row.append(el(doc, 'span', 'fw-kv-key', key), el(doc, 'span', 'fw-kv-val', val));
    return row;
  }

  private _mountDetailHost(host: HTMLElement): void {
    if (this._drawerKicker && this._drawerKicker.parentElement !== host) {
      host.append(this._drawerKicker);
    }
    if (this._drawerBody && this._drawerBody.parentElement !== host) {
      host.append(this._drawerBody);
    }
  }

  private _syncDrawerChrome(): void {
    const drawer = this._drawer;
    const sheet = this._sheet;
    if (!drawer) return;

    if (this._mobileLayout) {
      setData(this._workspace!, 'drawerOpen', null);
      delete drawer.dataset['drawerKind'];
      delete drawer.dataset['drawerFocus'];
      if (drawer.open) {
        this._drawerClosingSync = true;
        drawer.close('programmatic', undefined, { restoreFocus: false });
        this._drawerClosingSync = false;
      }
      if (!sheet) return;
      this._mountDetailHost(sheet);
      const hasAux = this._mobileAuxSheet !== null;
      const hasDetail = !hasAux && this._drawerTarget !== null && this._data !== null;
      if (hasAux) {
        delete sheet.dataset['drawerKind'];
        delete sheet.dataset['drawerFocus'];
        sheet.dataset['sheetAux'] = this._mobileAuxSheet!;
        if (!sheet.open) {
          this._drawerClosingSync = true;
          const detent =
            this._mobileAuxSheet === 'controls'
              ? (FLYWHEEL_MOBILE_SHEET_DETENTS[1] ?? FLYWHEEL_MOBILE_SHEET_DETENTS[0]!)
              : FLYWHEEL_MOBILE_SHEET_DETENTS[0]!;
          sheet.snapTo(detent);
          sheet.show();
          this._drawerClosingSync = false;
        }
      } else if (hasDetail) {
        delete sheet.dataset['sheetAux'];
        sheet.dataset['drawerKind'] = this._drawerTarget!.kind;
        sheet.dataset['drawerFocus'] = serializeFlywheelDrawerTarget(this._drawerTarget);
        if (!sheet.open) {
          this._drawerClosingSync = true;
          sheet.snapTo(FLYWHEEL_MOBILE_SHEET_DETENTS[0]!);
          sheet.show();
          this._drawerClosingSync = false;
        }
      } else {
        delete sheet.dataset['drawerKind'];
        delete sheet.dataset['drawerFocus'];
        delete sheet.dataset['sheetAux'];
        if (sheet.open) {
          this._drawerClosingSync = true;
          sheet.close('programmatic');
          this._drawerClosingSync = false;
        }
      }
      this._syncControlsExpanded();
      return;
    }

    if (sheet) {
      delete sheet.dataset['drawerKind'];
      delete sheet.dataset['drawerFocus'];
      delete sheet.dataset['sheetAux'];
      if (sheet.open) {
        this._drawerClosingSync = true;
        sheet.close('programmatic');
        this._drawerClosingSync = false;
      }
    }
    this._mobileAuxSheet = null;
    this._mobileAuxOpener = null;
    this._mountDetailHost(drawer);

    const wantPin = this._drawerDocked ? 'docked' : 'none';
    if (drawer.pin !== wantPin) drawer.pin = wantPin;
    const wantModal = !this._drawerDocked;
    if (drawer.modal !== wantModal) drawer.modal = wantModal;
    const open = this._drawerTarget !== null && this._data !== null;
    setData(this._workspace!, 'drawerOpen', open && this._drawerDocked ? 'true' : null);
    if (open) {
      const focusStr = serializeFlywheelDrawerTarget(this._drawerTarget);
      drawer.dataset['drawerKind'] = this._drawerTarget!.kind;
      drawer.dataset['drawerFocus'] = focusStr;
      if (!drawer.open) {
        this._drawerClosingSync = true;
        drawer.show();
        this._drawerClosingSync = false;
      }
    } else {
      delete drawer.dataset['drawerKind'];
      delete drawer.dataset['drawerFocus'];
      if (drawer.open) {
        this._drawerClosingSync = true;
        drawer.close('programmatic', undefined, { restoreFocus: false });
        this._drawerClosingSync = false;
      }
    }
  }

  private _setDrawerHeader(kicker: string, title: string): void {
    if (this._drawerKicker) setText(this._drawerKicker, kicker);
    if (this._mobileLayout) {
      if (this._sheet && this._sheet.title !== title) this._sheet.title = title;
      return;
    }
    if (this._drawer && this._drawer.title !== title) this._drawer.title = title;
  }

  private _renderDrawer(doc: Document, d: FlywheelDashboardData): void {
    this._syncDrawerChrome();
    if (this._mobileLayout && this._mobileAuxSheet !== null) {
      this._renderAuxSheet();
      return;
    }
    const target = this._drawerTarget;
    const body = this._drawerBody;
    if (!target || !body) return;

    // Preserve active typing inside a drawer/sheet form input across background SSE refreshes.
    const focusKey = `${this._mobileLayout ? 'm' : 'd'}:${this._offline ? 'off' : 'on'}:${serializeFlywheelDrawerTarget(target)}`;
    const activeEl = doc.activeElement;
    if (
      this._drawerRenderKey === focusKey &&
      activeEl instanceof HTMLElement &&
      body.contains(activeEl) &&
      (activeEl.tagName === 'INPUT' || activeEl.tagName === 'TEXTAREA' || activeEl.tagName === 'SELECT')
    ) {
      return;
    }
    this._drawerRenderKey = focusKey;
    this._sheetControlsSig = '';
    if (this._mobileLayout) this._pendingControlFocusSlot = null;

    switch (target.kind) {
      case 'suite':
        this._renderSuiteDrawer(doc, d, target.id, body);
        return;
      case 'lane':
        this._renderLaneDrawer(doc, d, target.id, target.batchId ?? null, body);
        return;
      case 'task':
        this._renderTaskDrawer(doc, d, target.id, body);
        return;
      case 'triage':
        this._renderTriageDrawer(doc, d, target.id, body);
        return;
      case 'kpi':
        this._renderKpiDrawer(doc, d, target.id, body);
        return;
      default:
        return;
    }
  }

  private _renderSuiteDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    suiteId: string,
    body: HTMLElement,
  ): void {
    const h = this._health;
    if (!h) {
      this._setDrawerHeader('Project Health Suite', suiteId);
      body.replaceChildren(
        el(
          doc,
          'div',
          'fw-empty-line',
          this._healthUnavailable
            ? 'Project Health is not configured.'
            : this._healthError ?? 'Loading suite details…',
        ),
      );
      return;
    }
    const suite = h.suites.find((s) => s.suite_id === suiteId);
    if (!suite) {
      this._setDrawerHeader('Project Health Suite', suiteId);
      body.replaceChildren(el(doc, 'div', 'fw-empty-line', `Suite "${suiteId}" was not found.`));
      return;
    }
    const desc = describeHealthSuite(suite);
    this._setDrawerHeader('Project Health Suite', desc.title);
    const promotedRev =
      h.live_promoted_rev ??
      h.current_promoted_rev ??
      d.summary.live_promoted_rev ??
      d.lane_health?.promote_lane?.live_promoted_rev ??
      null;
    const archiveKey = `drawer_archive:${suite.suite_id}`;
    renderSuiteDrawerContent({
      doc,
      body,
      suite,
      tab: this._suiteTab,
      baselineOpen: this._suiteBaselineOpen,
      findingsPage: this._suiteFindingsPage,
      expandedRunTs: this._suiteExpandedRunTs,
      detailFull: h.detail_full === true,
      detailLoading: this._healthDetailLoading,
      nowMs: h.now_ms ?? d.now_ms,
      promotedRev,
      offline: this._offline,
      canQueueOfflineTriage: this._canQueueOfflineTriage,
      runningSuite: this._healthRunningSuite,
      busyKey: this._busyKey,
      armedArchive: this._armedKey === archiveKey,
      dagPreview: this._dagPreview,
      diffEnabled: isDiffViewAvailable(doc),
      mobileLayout: this._mobileLayout,
      onSelectTab: (tab) => {
        if (this._suiteTab === tab) return;
        this._suiteTab = tab;
        this._renderDrawer(doc, d);
      },
      onToggleBaseline: () => {
        this._suiteBaselineOpen = !this._suiteBaselineOpen;
        this._renderDrawer(doc, d);
      },
      onShowMoreFindings: () => {
        this._suiteFindingsPage += 1;
        this._renderDrawer(doc, d);
      },
      onToggleRunError: (tsMs) => {
        this._suiteExpandedRunTs = this._suiteExpandedRunTs === tsMs ? null : tsMs;
        this._renderDrawer(doc, d);
      },
      onRunHealth: this._cb.onRunHealth ?? null,
      onLoadFullHealth: this._cb.onLoadFullHealth ?? null,
      onTriageFinding: this._cb.onTriageFinding ?? null,
      onArchiveSuite: this._cb.onControl
        ? (sid, ev) =>
            this._armOrRun(archiveKey, ev, () => {
              this._cb.onControl?.({ action: 'archive_retired_suite', suite_id: sid });
            })
        : null,
      onPreviewDag: this._cb.onPreviewDagSync ?? null,
      onApplyDag: this._cb.onControl
        ? (taskIds, ev) => {
            if (!ev.isTrusted || taskIds.length === 0) return;
            this._cb.onControl?.({
              action: 'sync_dag_edges',
              task_ids: [taskIds[0]!],
              dry_run: false,
            });
          }
        : null,
      onSelectTask: (tid, opener) => this.openDrawer({ kind: 'task', id: tid }, opener),
      onSelectTriage: (bid, opener) => this.openDrawer({ kind: 'triage', id: bid }, opener),
      onNavigate: this._cb.onNavigate ?? null,
    });
  }

  private _renderLaneDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    laneId: FlywheelLaneId,
    batchId: string | null,
    body: HTMLElement,
  ): void {
    const canCtrl = Boolean(this._cb.onControl) && !this._offline;

    if (laneId === 'submit') {
      const sl = d.lane_health?.submit_lane;
      const paused = sl?.paused === true;
      const prep = sl?.active_prep ?? null;
      const activeBatch = batchId ?? prep?.batch_id ?? null;
      this._setDrawerHeader(
        batchId ? 'Merge-Train Batch' : 'Lane Control',
        batchId ? `Batch #${batchId}` : 'Submit Lane',
      );
      const strip = el(doc, 'div', 'fw-drawer-strip');
      const stChip = el(
        doc,
        'span',
        'fw-chip',
        paused ? 'Paused' : sl?.baseline_red ? 'Baseline red' : sl?.state ?? 'idle',
      );
      stChip.dataset['tone'] = sl?.baseline_red
        ? 'danger'
        : paused || sl?.state === 'backoff' || intCount(sl?.consecutive_errors) > 0
          ? 'warn'
          : prep || intCount(sl?.queued) > 0
            ? 'accent'
            : 'ok';
      strip.append(stChip);
      if (activeBatch) {
        const bChip = el(doc, 'span', 'fw-chip', `#${activeBatch} · ${prep?.phase ?? 'active'}`);
        bChip.dataset['tone'] = 'accent';
        strip.append(bChip);
      }

      const acts = el(doc, 'div', 'fw-drawer-actions');
      const toggle = el(doc, 'button', 'fw-btn', paused ? 'Resume Submit' : 'Pause Submit');
      toggle.type = 'button';
      toggle.dataset['laneAction'] = paused ? 'resume_train' : 'pause_train';
      toggle.disabled = !canCtrl;
      markNeedsConnection(toggle, this._offline);
      toggle.addEventListener('click', () => {
        this._cb.onControl?.({ action: paused ? 'resume_train' : 'pause_train', lane: 'submit' });
      });
      const kick = el(doc, 'button', 'fw-btn fw-btn-primary', 'Run Submit Now');
      kick.type = 'button';
      kick.dataset['laneAction'] = 'kick_train';
      kick.disabled = !canCtrl || paused;
      markNeedsConnection(kick, this._offline);
      kick.addEventListener('click', () => {
        this._cb.onControl?.({ action: 'kick_train', lane: 'submit' });
      });
      acts.append(kick, toggle);

      const kv = el(doc, 'div', 'fw-kv-list');
      kv.append(
        this._kvRow(doc, 'State', sl?.state ?? 'idle'),
        this._kvRow(doc, 'Approved queued', String(intCount(sl?.queued ?? d.summary.approved))),
        this._kvRow(doc, 'In active batch', String(intCount(sl?.in_batch ?? d.summary.approved_in_batch))),
        this._kvRow(doc, 'Waiting for batch', String(intCount(sl?.waiting_batch ?? d.summary.approved_waiting_batch))),
        this._kvRow(doc, 'Consecutive errors', String(intCount(sl?.consecutive_errors))),
      );
      if (prep?.target_rev) kv.append(this._kvRow(doc, 'Batch target', `@${prep.target_rev}`));
      if (prep?.elapsed_ms != null) kv.append(this._kvRow(doc, 'Batch elapsed', formatDur(prep.elapsed_ms)));
      if (sl?.backoff_until_ms && sl.backoff_until_ms > d.now_ms) {
        kv.append(this._kvRow(doc, 'Next retry', `in ${formatDur(sl.backoff_until_ms - d.now_ms)}`));
      }
      if (sl?.pause_reason) {
        kv.append(
          this._kvRow(
            doc,
            'Pause reason',
            sl.paused_by ? `${sl.pause_reason} (${sl.paused_by})` : sl.pause_reason,
          ),
        );
      }

      const parts: HTMLElement[] = [strip, acts, kv];
      if (sl?.last_error) {
        const err = el(doc, 'pre', 'fw-run-error', sl.last_error);
        parts.push(err);
      }

      const batchTaskIds = (prep?.task_ids ?? []).filter(Boolean);
      const candidates =
        batchTaskIds.length > 0
          ? batchTaskIds.map(
              (tid) =>
                d.items.find((i) => i.id === tid) ?? {
                  id: tid,
                  title: tid,
                  stage_label: 'In batch',
                  change_ref: null,
                },
            )
          : d.items.filter((i) => i.stage === 'approved').slice(0, 8);
      if (candidates.length > 0) {
        const sec = el(doc, 'div', 'fw-drawer-section');
        sec.append(
          el(
            doc,
            'h3',
            'fw-subhead',
            batchTaskIds.length > 0 ? `Batch Candidates (${candidates.length})` : `Approved Queue (${candidates.length})`,
          ),
        );
        const list = el(doc, 'div', 'fw-finding-list');
        for (const c of candidates) {
          const r = el(doc, 'div', 'fw-finding-row');
          const btn = el(doc, 'button', 'fw-suite-title', `${c.id} · ${c.title}`);
          btn.type = 'button';
          btn.dataset['laneAction'] = 'inspect-task';
          btn.addEventListener('click', () => this.openDrawer({ kind: 'task', id: c.id }, btn));
          const tag = el(doc, 'span', 'fw-chip', c.change_ref ?? c.stage_label);
          tag.dataset['tone'] = 'info';
          r.append(btn, tag);
          list.append(r);
        }
        sec.append(list);
        parts.push(sec);
      }
      body.replaceChildren(...parts);
      return;
    }

    if (laneId === 'promote') {
      this._setDrawerHeader('Lane Control', 'Promote Lane');
      const pl = d.lane_health?.promote_lane;
      const paused = pl?.paused === true;
      const culprit = pl?.blocked_culprit_rev ?? null;
      const live = pl?.live_promoted_rev ?? pl?.last_promoted_rev ?? d.summary.live_promoted_rev ?? null;
      const bin = pl?.last_promoted_binary_rev ?? d.summary.last_promoted_binary_rev ?? null;
      const tip = pl?.target_tip ?? d.summary.promoting_target_tip ?? null;

      const strip = el(doc, 'div', 'fw-drawer-strip');
      const stChip = el(
        doc,
        'span',
        'fw-chip',
        culprit ? `Blocked @${culprit}` : paused ? 'Paused' : pl?.state ?? 'idle',
      );
      stChip.dataset['tone'] = culprit ? 'danger' : paused ? 'warn' : intCount(pl?.promoting) > 0 ? 'accent' : 'ok';
      strip.append(stChip);
      if (live) {
        const lChip = el(doc, 'span', 'fw-chip', `Live @${live}`);
        lChip.dataset['tone'] = 'ok';
        strip.append(lChip);
      }

      const acts = el(doc, 'div', 'fw-drawer-actions');
      const kick = el(doc, 'button', 'fw-btn fw-btn-primary', 'Run Promote Now');
      kick.type = 'button';
      kick.dataset['laneAction'] = 'kick_train';
      kick.disabled = !canCtrl || paused;
      markNeedsConnection(kick, this._offline);
      kick.addEventListener('click', () => {
        this._cb.onControl?.({ action: 'kick_train', lane: 'promote' });
      });
      const toggle = el(doc, 'button', 'fw-btn', paused ? 'Resume Promote' : 'Pause Promote');
      toggle.type = 'button';
      toggle.dataset['laneAction'] = paused ? 'resume_train' : 'pause_train';
      toggle.disabled = !canCtrl;
      markNeedsConnection(toggle, this._offline);
      toggle.addEventListener('click', () => {
        this._cb.onControl?.({ action: paused ? 'resume_train' : 'pause_train', lane: 'promote' });
      });
      acts.append(kick, toggle);

      const kv = el(doc, 'div', 'fw-kv-list');
      kv.append(
        this._kvRow(doc, 'State', pl?.state ?? 'idle'),
        this._kvRow(doc, 'Promoting tasks', String(intCount(pl?.promoting ?? d.summary.submitted))),
        this._kvRow(doc, 'Target tip', tip ? `@${tip}` : '—'),
        this._kvRow(doc, 'Live promoted', live ? `@${live}` : '—'),
        this._kvRow(doc, 'Live binary', bin ? `@${bin}` : '—'),
      );
      if (culprit) kv.append(this._kvRow(doc, 'Blocked culprit', `@${culprit}`));
      if (pl?.pause_reason) kv.append(this._kvRow(doc, 'Pause reason', pl.pause_reason));

      const parts: HTMLElement[] = [strip, acts, kv];
      if (pl?.last_error) {
        parts.push(el(doc, 'pre', 'fw-run-error', pl.last_error));
      }

      let overrideInput: HTMLInputElement | null = null;
      if (culprit && !paused) {
        const box = el(doc, 'div', 'fw-drawer-section fw-override-box');
        box.append(
          el(doc, 'h3', 'fw-subhead', `Override Blocked Culprit @${culprit}`),
          el(
            doc,
            'p',
            'fw-drawer-muted',
            `Requires audit reason and one-way confirmation before retrying past @${culprit}.`,
          ),
        );
        const inp = doc.createElement('input');
        inp.type = 'text';
        inp.className = 'fw-search';
        inp.value = this._overrideDraftReason;
        inp.placeholder = `Reason for overriding @${culprit}…`;
        inp.maxLength = 512;
        inp.dataset['laneInput'] = 'override-reason';
        inp.setAttribute('aria-label', `Reason for overriding @${culprit}`);
        const submit = el(doc, 'button', 'fw-btn fw-btn-primary', `Override @${culprit}…`);
        submit.type = 'button';
        submit.dataset['action'] = 'confirm_override_culprit';
        submit.disabled = !canCtrl || this._overrideDraftReason.trim().length === 0;
        markNeedsConnection(submit, this._offline);
        inp.addEventListener('input', () => {
          this._overrideDraftReason = inp.value;
          submit.disabled = !canCtrl || inp.value.trim().length === 0;
        });
        inp.addEventListener('keydown', (ev) => {
          if (ev.key === 'Escape' && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey) {
            ev.preventDefault();
            ev.stopPropagation();
            inp.blur();
          }
        });
        submit.addEventListener('click', (ev) => {
          if (!ev.isTrusted || !canCtrl) return;
          const reason = inp.value.trim();
          if (!reason) return;
          this._cb.onControl?.({
            action: 'kick_train',
            lane: 'promote',
            override_culprit_rev: culprit,
            reason,
            confirmed: true,
          });
        });
        box.append(inp, submit);
        parts.push(box);
        overrideInput = inp;
      }

      const promoting = d.items.filter((i) => i.stage === 'submitted').slice(0, 8);
      if (promoting.length > 0) {
        const sec = el(doc, 'div', 'fw-drawer-section');
        sec.append(el(doc, 'h3', 'fw-subhead', `Promoting (${promoting.length})`));
        const list = el(doc, 'div', 'fw-finding-list');
        for (const it of promoting) {
          const r = el(doc, 'div', 'fw-finding-row');
          const btn = el(doc, 'button', 'fw-suite-title', `${it.id} · ${it.title}`);
          btn.type = 'button';
          btn.addEventListener('click', () => this.openDrawer({ kind: 'task', id: it.id }, btn));
          r.append(btn, el(doc, 'span', 'fw-chip', it.change_ref ?? 'Promoting'));
          list.append(r);
        }
        sec.append(list);
        parts.push(sec);
      }

      body.replaceChildren(...parts);
      if (this._overrideFocusPending && overrideInput) {
        this._overrideFocusPending = false;
        overrideInput.focus({ preventScroll: true });
      }
      return;
    }

    if (laneId === 'breaker') {
      this._setDrawerHeader('Lane Control', 'Dispatch & Circuit Breaker');
      const cb = d.lane_health?.circuit_breaker;
      const parked = cb?.parked_items ?? [];
      const paused = cb?.external_pause_active === true;

      const strip = el(doc, 'div', 'fw-drawer-strip');
      const stChip = el(
        doc,
        'span',
        'fw-chip',
        cb?.circuit_open ? 'Circuit open' : paused ? 'Dispatch paused' : cb?.label ?? 'Closed (OK)',
      );
      stChip.dataset['tone'] = cb?.circuit_open
        ? 'danger'
        : paused || parked.length > 0
          ? 'warn'
          : 'ok';
      strip.append(stChip);

      const acts = el(doc, 'div', 'fw-drawer-actions');
      const dispBtn = el(doc, 'button', 'fw-btn', paused ? 'Resume Dispatch' : 'Pause Dispatch');
      dispBtn.type = 'button';
      dispBtn.dataset['laneAction'] = paused ? 'resume_dispatch' : 'pause_dispatch';
      dispBtn.disabled = !canCtrl;
      markNeedsConnection(dispBtn, this._offline);
      dispBtn.addEventListener('click', () => {
        this._cb.onControl?.({ action: paused ? 'resume_dispatch' : 'pause_dispatch' });
      });
      acts.append(dispBtn);

      if (cb?.circuit_open) {
        const busy = this._busyKey === 'control:reset_breaker';
        const rb = el(
          doc,
          'button',
          'fw-btn fw-btn-primary',
          busy ? 'Resetting…' : 'Reset Breaker',
        );
        rb.type = 'button';
        rb.dataset['laneAction'] = 'reset_breaker';
        rb.disabled = !canCtrl || busy;
        markNeedsConnection(rb, this._offline);
        rb.addEventListener('click', (ev) => {
          if (!ev.isTrusted) return;
          this._cb.onControl?.({ action: 'reset_breaker', confirmed: true });
        });
        acts.append(rb);
      }

      if (parked.length >= 2) {
        const armed =
          parked.length <= FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD && this._armedKey === 'unpark_all';
        const ua = el(
          doc,
          'button',
          'fw-btn',
          armed ? `Confirm Unpark All (${parked.length})` : `Unpark All (${parked.length})`,
        );
        ua.type = 'button';
        ua.dataset['laneAction'] = 'unpark_all';
        if (armed) ua.dataset['armed'] = 'true';
        ua.disabled = !canCtrl || this._busyKey === 'control:unpark_all';
        markNeedsConnection(ua, this._offline);
        ua.addEventListener('click', (ev) => this._handleUnparkAll(ev));
        acts.append(ua);
      }

      const kv = el(doc, 'div', 'fw-kv-list');
      kv.append(
        this._kvRow(doc, 'Breaker state', cb?.label ?? cb?.state ?? 'OK'),
        this._kvRow(doc, 'Parked tasks', String(intCount(cb?.parked_count ?? parked.length))),
        this._kvRow(doc, 'Stopped tasks', String(intCount(cb?.stopped_count ?? d.summary.stopped))),
      );

      const parts: HTMLElement[] = [strip, acts, kv];
      if (parked.length > 0) {
        const sec = el(doc, 'div', 'fw-drawer-section');
        sec.append(el(doc, 'h3', 'fw-subhead', `Parked Tasks (${parked.length})`));
        const list = el(doc, 'div', 'fw-finding-list');
        for (const p of parked.slice(0, 20)) {
          const r = el(doc, 'div', 'fw-finding-row');
          const m = el(doc, 'div', 'fw-finding-main');
          const tBtn = el(doc, 'button', 'fw-suite-title', `${p.task_id}: ${p.title}`);
          tBtn.type = 'button';
          tBtn.dataset['laneAction'] = 'inspect-parked';
          tBtn.addEventListener('click', () => this.openDrawer({ kind: 'task', id: p.task_id }, tBtn));
          m.append(tBtn);
          if (p.reason) m.append(el(doc, 'span', 'fw-drawer-muted', p.reason));
          const busy = this._busyKey === `control:unpark_task:${p.task_id}`;
          const ub = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Unparking…' : 'Unpark & Retry');
          ub.type = 'button';
          ub.dataset['laneAction'] = 'unpark_task';
          ub.disabled = !canCtrl || busy;
          markNeedsConnection(ub, this._offline);
          ub.addEventListener('click', () => {
            this._cb.onControl?.({ action: 'unpark_task', task_id: p.task_id });
          });
          r.append(m, ub);
          list.append(r);
        }
        sec.append(list);
        parts.push(sec);
      }
      body.replaceChildren(...parts);
      return;
    }

    // `lane:train`
    const mt = d.lane_health?.merge_train;
    const win = mt?.window ?? d.window;
    this._setDrawerHeader('Lane Telemetry', `Merge Train (${win})`);
    const assembled = intCount(mt?.batches_assembled);
    const submitted = intCount(mt?.batches_submitted);
    const promoted = intCount(mt?.batches_promoted);
    const peeled = intCount(mt?.tasks_peeled ?? mt?.peeled_conflicts);
    const passText =
      assembled > 0 && mt?.pass_pct != null
        ? `${formatNumber(mt.pass_pct, { maxDecimals: 1 })}% (${submitted} / ${assembled})`
        : '— (0 batches assembled)';
    const kv = el(doc, 'div', 'fw-kv-list');
    kv.append(
      this._kvRow(doc, 'Batch pass rate', passText),
      this._kvRow(doc, 'Batches assembled (denominator)', String(assembled)),
      this._kvRow(doc, 'Batches submitted (numerator)', String(submitted)),
      this._kvRow(doc, 'Batches promoted', String(promoted)),
      this._kvRow(doc, 'Conflict peels (tasks)', `${peeled} ${peeled === 1 ? 'task' : 'tasks'}`),
    );
    if (mt?.last_batch_id) kv.append(this._kvRow(doc, 'Last batch', `#${mt.last_batch_id}`));
    if (mt?.last_verify_ms != null || mt?.last_promote_ms != null) {
      kv.append(
        this._kvRow(
          doc,
          'Stage timings',
          `prep ${formatDur(mt?.last_prep_ms)} · verify ${formatDur(mt?.last_verify_ms)} · submit ${formatDur(mt?.last_submit_ms)} · promote ${formatDur(mt?.last_promote_ms)}`,
        ),
      );
    }

    const parts: HTMLElement[] = [
      el(
        doc,
        'p',
        'fw-drawer-muted',
        'Speculative batch assembly, verification, conflict peels, and promotion outcomes over the selected window.',
      ),
      kv,
    ];
    const recent = d.items.filter((i) => i.stage === 'submitted' || i.stage === 'landed').slice(0, 8);
    if (recent.length > 0) {
      const sec = el(doc, 'div', 'fw-drawer-section');
      sec.append(el(doc, 'h3', 'fw-subhead', `Recent Changes (${recent.length})`));
      const list = el(doc, 'div', 'fw-finding-list');
      for (const it of recent) {
        const r = el(doc, 'div', 'fw-finding-row');
        const btn = el(doc, 'button', 'fw-suite-title', `${it.id} · ${it.title}`);
        btn.type = 'button';
        btn.addEventListener('click', () => this.openDrawer({ kind: 'task', id: it.id }, btn));
        const chip = el(doc, 'span', 'fw-chip', it.change_ref ?? it.stage_label);
        chip.dataset['tone'] = it.stage === 'landed' ? 'ok' : 'accent';
        r.append(btn, chip);
        list.append(r);
      }
      sec.append(list);
      parts.push(sec);
    }
    parts.push(el(doc, 'div', 'fw-pop-scope', `Window: ${win}`));
    body.replaceChildren(...parts);
  }

  private _renderTaskDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    taskId: string,
    body: HTMLElement,
  ): void {
    const qItem = d.items.find((i) => i.id === taskId) ?? null;
    const att = (d.attention_items ?? []).find((a) => a.task_id === taskId) ?? null;
    const parked =
      (d.lane_health?.circuit_breaker?.parked_items ?? []).find((p) => p.task_id === taskId) ?? null;
    const td = this._taskDetail?.taskId === taskId ? this._taskDetail : null;

    const title = td?.title ?? qItem?.title ?? parked?.title ?? att?.title ?? taskId;
    this._setDrawerHeader(`Task · ${taskId}`, title);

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
    strip.append(stChip);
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
    if (isParked && this._cb.onControl) {
      const busy = this._busyKey === `control:unpark_task:${taskId}`;
      const ub = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Unparking…' : 'Unpark & Retry');
      ub.type = 'button';
      ub.dataset['taskAction'] = 'unpark_task';
      ub.disabled = this._offline || busy;
      markNeedsConnection(ub, this._offline);
      ub.addEventListener('click', () => {
        this._cb.onControl?.({ action: 'unpark_task', task_id: taskId });
      });
      acts.append(ub);
    }
    const openBtn = el(
      doc,
      'button',
      isParked ? 'fw-btn' : 'fw-btn fw-btn-primary',
      isDecision ? 'Decide in Tasks' : 'Open in Tasks',
    );
    openBtn.type = 'button';
    openBtn.dataset['taskAction'] = 'open_tasks';
    openBtn.addEventListener('click', () => this._cb.onNavigate?.(tasksUrl));
    acts.append(openBtn);
    if (diffUrl) {
      const dBtn = el(doc, 'button', 'fw-btn', 'Open Diff');
      dBtn.type = 'button';
      dBtn.dataset['taskAction'] = 'open_diff';
      dBtn.addEventListener('click', () => this._cb.onNavigate?.(diffUrl));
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

    const kv = el(doc, 'div', 'fw-kv-list');
    if (qItem) {
      kv.append(
        this._kvRow(doc, 'Stage age', formatDur(qItem.stage_age_ms)),
        this._kvRow(doc, 'Total age', formatDur(qItem.total_age_ms)),
        this._kvRow(doc, 'Executor / Source', `${qItem.executor_label} · ${formatFlywheelSourceLabel(qItem.source_label)}`),
      );
    }
    const unblocksN = Math.max(
      intCount(td?.unblocksCount),
      intCount(qItem?.blocks_count),
      intCount(parked?.blocks_count),
      intCount(att?.blocks_count),
      td?.unblocks.length ?? 0,
    );
    if (unblocksN > 0 || (td && td.dependsOn.length > 0)) {
      kv.append(
        this._kvRow(
          doc,
          'DAG readiness',
          `waiting on ${(td?.dependsOn ?? []).filter((e) => !e.terminal).length} · blocks ${unblocksN}`,
        ),
      );
    }
    if (td && td.reviewCount > 0) {
      kv.append(
        this._kvRow(
          doc,
          'Reviews',
          `${td.reviewCount}${td.latestVerdict ? ` (latest: ${td.latestVerdict})` : ''}`,
        ),
      );
    }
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
          b.type = 'button';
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
        if (this._cb.onPreviewDagSync) {
          const syncBtn = el(doc, 'button', 'fw-btn', 'Sync DAG Edges');
          syncBtn.type = 'button';
          syncBtn.dataset['taskAction'] = 'sync_dag_edges';
          syncBtn.disabled = this._offline || this._busyKey === 'control:sync_dag_edges';
          markNeedsConnection(syncBtn, this._offline);
          // Subject-only `[taskId]`: never rewrite target tasks (`specs/flywheel.md`).
          syncBtn.addEventListener('click', () => this._cb.onPreviewDagSync?.([taskId]));
          missBox.append(syncBtn);
        }
        dagSec.append(missBox);
      }

      const dp = this._dagPreview;
      if (dp && dp.taskIds.length === 1 && dp.taskIds[0] === taskId) {
        dagSec.append(
          renderInlineDagPreview(
            doc,
            dp,
            this._offline,
            this._busyKey,
            this._cb.onControl
              ? (_ids, ev) => {
                  if (!ev.isTrusted) return;
                  this._cb.onControl?.({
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
            el(
              doc,
              'span',
              'fw-run-count',
              ev.ts_ms > 0
                ? d.now_ms - ev.ts_ms < 1_000
                  ? 'just now'
                  : `${formatDur(d.now_ms - ev.ts_ms)} ago`
                : '',
            ),
          );
          list.append(r);
        }
        tSec.append(list);
        parts.push(tSec);
      }
    }

    body.replaceChildren(...parts);
  }

  private _renderTriageDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    bindingId: string,
    body: HTMLElement,
  ): void {
    const att = (d.attention_items ?? []).find((a) => a.binding_id === bindingId) ?? null;
    const resolved = (this._resolvedTriage ?? []).find((r) => r.binding_id === bindingId) ?? null;
    const td = this._triageDetail?.bindingId === bindingId ? this._triageDetail : null;

    // Cross-reference any suite finding attached to this binding for instant display before hydration.
    let suiteMatch: { suiteId: string; suiteTitle: string; summaries: string[]; locs: string[]; status: string | null; rev: string | null; taskId: string | null } | null = null;
    for (const s of this._health?.suites ?? []) {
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
    this._setDrawerHeader('Triage Binding', title);

    const status =
      td?.triageStatus ??
      resolved?.triage_status ??
      (suiteMatch?.status as FlywheelTriageDetail['triageStatus']) ??
      (att ? 'pending' : null);
    const rev = this._lookupBindingRevision(
      bindingId,
      td?.revisionFingerprint ?? att?.expected_revision ?? resolved?.revision_fingerprint ?? suiteMatch?.rev ?? null,
    );
    const prio =
      this._triageDraftPriority ?? td?.priority ?? att?.priority ?? 2;
    const defaultExec = td?.executorName ?? this._triageDraftExecutor;
    const taskId = td?.taskId ?? suiteMatch?.taskId ?? att?.task_id ?? null;
    const suiteId = td?.suiteId ?? suiteMatch?.suiteId ?? att?.suite_id ?? null;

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
    if (td?.sourceName) strip.append(el(doc, 'span', 'fw-chip', td.sourceName));
    if (td?.externalExecutor) {
      const extChip = el(doc, 'span', 'fw-chip', 'External executor');
      extChip.dataset['tone'] = 'warn';
      strip.append(extChip);
    }

    const parts: HTMLElement[] = [strip];

    const isExternalBinding =
      td?.externalExecutor === true ||
      isFlywheelExternalExecutor(td?.executorName) ||
      isFlywheelExternalExecutor(att?.executor_id);

    // Inline 409 revision-conflict confirmation inside drawer (outbox conflict takes precedence).
    const outboxConflict =
      this._queuedTriage.find((e) => e.bindingId === bindingId && e.status === 'conflict') ?? null;
    const conflict = this._triageConflict;
    if (outboxConflict) {
      const cbar = el(doc, 'div', 'fw-conflict-bar');
      const revText = outboxConflict.currentRevision
        ? ` (${outboxConflict.currentRevision.slice(0, 12)})`
        : '';
      cbar.append(
        el(
          doc,
          'span',
          'fw-conflict-msg',
          `Needs review · Source updated${revText} — server state kept.`,
        ),
      );
      if (outboxConflict.currentRevision && this._cb.onResolveTriageConflict) {
        const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
        retryBtn.type = 'button';
        retryBtn.dataset['triageAction'] = 'confirm-conflict';
        retryBtn.addEventListener('click', () => {
          this._cb.onResolveTriageConflict?.(outboxConflict, 'apply-latest');
        });
        cbar.append(retryBtn);
      }
      if (this._cb.onResolveTriageConflict) {
        const keepBtn = el(doc, 'button', 'fw-btn', 'Keep server');
        keepBtn.type = 'button';
        keepBtn.dataset['triageAction'] = 'dismiss-conflict';
        keepBtn.addEventListener('click', () => {
          this._cb.onResolveTriageConflict?.(outboxConflict, 'take-server');
        });
        cbar.append(keepBtn);
      }
      parts.push(cbar);
    } else if (conflict && conflict.bindingId === bindingId) {
      const cbar = el(doc, 'div', 'fw-conflict-bar');
      cbar.append(
        el(
          doc,
          'span',
          'fw-conflict-msg',
          `Source updated (${conflict.currentRevision.slice(0, 12)}) — confirm on latest revision?`,
        ),
      );
      const canQueueRetry = this._canQueueTriageRetry(conflict.retry, isExternalBinding);
      const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
      retryBtn.type = 'button';
      retryBtn.dataset['triageAction'] = 'confirm-conflict';
      retryBtn.disabled = !this._cb.onTriage || (this._offline && !canQueueRetry);
      markOfflineTriageButton(retryBtn, this._offline, canQueueRetry);
      retryBtn.addEventListener('click', () => {
        this._cb.onTriage?.({ ...conflict.retry, expectedRevision: conflict.currentRevision });
      });
      cbar.append(retryBtn);
      parts.push(cbar);
    }

    const busy = this._busyKey === `triage:${bindingId}`;
    const canAccept = Boolean(this._cb.onTriage) && !this._offline && !busy;
    const canQueue = this._offline && this._canQueueOfflineTriage;
    const canTwoWay = Boolean(this._cb.onTriage) && (!this._offline || canQueue) && !busy;
    const queuedEntry = this._findQueuedTriage(bindingId);
    if (queuedEntry && (queuedEntry.status === 'queued' || queuedEntry.status === 'inflight')) {
      parts.push(this._buildQueuedChip(doc, queuedEntry));
    }

    if (status === 'pending') {
      defineSelect();
      const controls = el(doc, 'div', 'fw-triage-controls');
      const prioSel = doc.createElement('imp-select') as ImpSelect;
      prioSel.dataset['triageInput'] = 'priority';
      prioSel.setAttribute('size', 'sm');
      prioSel.setAttribute('aria-label', 'Fix task priority');
      prioSel.options = [0, 1, 2, 3, 4].map((p) => ({ value: String(p), label: `P${p}` }));
      prioSel.value = String(Math.max(0, Math.min(4, prio)));
      prioSel.addEventListener('imp-change', () => {
        const parsed = Number(prioSel.value);
        if (Number.isInteger(parsed)) this._triageDraftPriority = parsed;
      });
      controls.append(prioSel);

      if (d.executors.length > 0) {
        const execSel = doc.createElement('imp-select') as ImpSelect;
        execSel.dataset['triageInput'] = 'executor';
        execSel.setAttribute('size', 'sm');
        execSel.setAttribute('aria-label', 'Target executor');
        execSel.options = [
          { value: '', label: 'Default executor' },
          ...d.executors.map((ex) => ({ value: ex.id, label: ex.label })),
        ];
        execSel.value = defaultExec;
        execSel.addEventListener('imp-change', () => {
          this._triageDraftExecutor = execSel.value;
        });
        controls.append(execSel);
      }

      const reasonSel = doc.createElement('imp-select') as ImpSelect;
      reasonSel.dataset['triageInput'] = 'reason';
      reasonSel.setAttribute('size', 'sm');
      reasonSel.setAttribute('aria-label', 'Dismiss reason');
      reasonSel.options = FLYWHEEL_DISMISS_REASONS.map((rr) => ({
        value: rr.id,
        label: rr.label,
      }));
      reasonSel.value = this._triageDraftReason;
      reasonSel.addEventListener('imp-change', () => {
        if (reasonSel.value) this._triageDraftReason = reasonSel.value;
      });
      controls.append(reasonSel);
      parts.push(controls);

      const acts = el(doc, 'div', 'fw-drawer-actions');
      const acceptBtn = el(
        doc,
        'button',
        'fw-btn fw-btn-primary',
        busy ? 'Saving…' : 'Create Task',
      );
      acceptBtn.type = 'button';
      acceptBtn.dataset['triageAction'] = 'accept';
      acceptBtn.disabled = !canAccept;
      markNeedsConnection(acceptBtn, this._offline);
      acceptBtn.addEventListener('click', (ev) => {
        const chosenExec = this._triageDraftExecutor || td?.executorName || '';
        const isExt =
          td?.externalExecutor === true || isFlywheelExternalExecutor(chosenExec);
        if (isExt && !ev.isTrusted) return;
        this._cb.onTriage?.({
          bindingId,
          action: 'accept',
          expectedRevision: rev,
          priority: this._triageDraftPriority ?? prio,
          ...(chosenExec ? { executor: chosenExec } : {}),
        });
      });

      const snoozeMs = this._mobileLayout ? FLYWHEEL_MOBILE_SNOOZE_MS : 7 * DAY_MS;
      const snoozeBtn = el(doc, 'button', 'fw-btn', this._mobileLayout ? 'Snooze 24h' : 'Snooze 7d');
      snoozeBtn.type = 'button';
      snoozeBtn.dataset['triageAction'] = 'defer';
      snoozeBtn.disabled = !canTwoWay;
      markOfflineTriageButton(snoozeBtn, this._offline, canQueue);
      snoozeBtn.addEventListener('click', () => {
        this._cb.onTriage?.({
          bindingId,
          action: 'defer',
          expectedRevision: rev,
          untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs,
        });
      });

      const canQueueReject = canQueue && !isExternalBinding;
      const canReject = Boolean(this._cb.onTriage) && (!this._offline || canQueueReject) && !busy;
      const dismissBtn = el(doc, 'button', 'fw-btn', 'Dismiss');
      dismissBtn.type = 'button';
      dismissBtn.dataset['triageAction'] = 'reject';
      dismissBtn.disabled = !canReject;
      markOfflineTriageButton(dismissBtn, this._offline, canQueueReject);
      dismissBtn.addEventListener('click', () => {
        this._cb.onTriage?.({
          bindingId,
          action: 'reject',
          expectedRevision: rev,
          reason: this._triageDraftReason || 'wont_fix',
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
      reopenBtn.type = 'button';
      reopenBtn.dataset['triageAction'] = 'reopen';
      reopenBtn.disabled = !canTwoWay;
      markOfflineTriageButton(reopenBtn, this._offline, canQueue);
      reopenBtn.addEventListener('click', () => {
        this._cb.onTriage?.({ bindingId, action: 'reopen', expectedRevision: rev });
      });
      acts.append(reopenBtn);
      parts.push(acts);
    } else if (taskId) {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const tb = el(doc, 'button', 'fw-btn fw-btn-primary', `Inspect ${taskId}`);
      tb.type = 'button';
      tb.dataset['triageAction'] = 'inspect-task';
      tb.addEventListener('click', () => this.openDrawer({ kind: 'task', id: taskId }, tb));
      const ob = el(doc, 'button', 'fw-btn', 'Open in Tasks');
      ob.type = 'button';
      ob.addEventListener('click', () =>
        this._cb.onNavigate?.(`/?view=tasks&task=${encodeURIComponent(taskId)}`),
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
          b.type = 'button';
          b.addEventListener('click', () => this.openDrawer({ kind: 'task', id: tr }, b));
          chips.append(b);
        }
        sec.append(chips);
      }
      parts.push(sec);
    }

    const kv = el(doc, 'div', 'fw-kv-list');
    kv.append(this._kvRow(doc, 'Binding ID', bindingId));
    if (rev) kv.append(this._kvRow(doc, 'Revision', rev.slice(0, 16)));
    if (td?.author) kv.append(this._kvRow(doc, 'Author', td.author));
    if (td?.decisionReason || resolved?.reason) {
      kv.append(this._kvRow(doc, 'Reason', td?.decisionReason ?? resolved?.reason ?? ''));
    }
    if (td?.deferredUntilMs && td.deferredUntilMs > d.now_ms) {
      kv.append(this._kvRow(doc, 'Snoozed for', formatDur(td.deferredUntilMs - d.now_ms)));
    }
    parts.push(kv);

    if (suiteId || (td?.url && isSafeUrl(td.url))) {
      const links = el(doc, 'div', 'fw-drawer-actions');
      if (suiteId) {
        const sb = el(doc, 'button', 'fw-btn', `Open suite (${suiteId})`);
        sb.type = 'button';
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
  }

  private _renderKpiDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    kpiId: FlywheelKpiExplainId,
    body: HTMLElement,
  ): void {
    const info = buildKpiExplainContent(d, kpiId, this._health);
    this._setDrawerHeader('KPI Reconciliation', info.title);
    const list = el(doc, 'div', 'fw-kv-list');
    for (const r of info.rows) list.append(this._kvRow(doc, r.label, r.value));

    const acts = el(doc, 'div', 'fw-drawer-actions');
    if (kpiId !== 'cycle' && kpiId !== 'revision') {
      const filterBtn = el(doc, 'button', 'fw-btn fw-btn-primary', `Filter Pipeline Items`);
      filterBtn.type = 'button';
      filterBtn.dataset['kpiAction'] = 'filter-items';
      filterBtn.addEventListener('click', () => {
        if (this._mobileLayout) this.closeDrawer({ emit: true, restoreFocus: false });
        this._stageFilter = kpiId;
        this._itemsOpen = true;
        this._itemsLimit = FLYWHEEL_ITEMS_PAGE_SIZE;
        this._itemsTab = this._defaultTabForStage(kpiId);
        this._render();
        this._itemsToggle?.focus();
      });
      acts.append(filterBtn);
    } else if (kpiId === 'revision') {
      const promBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Inspect Promote Lane');
      promBtn.type = 'button';
      promBtn.dataset['kpiAction'] = 'open-promote';
      promBtn.addEventListener('click', () =>
        this.openDrawer({ kind: 'lane', id: 'promote' }, promBtn),
      );
      acts.append(promBtn);
    }
    const trendsBtn = el(doc, 'button', 'fw-btn', 'Open Trends & Dwell');
    trendsBtn.type = 'button';
    trendsBtn.dataset['kpiAction'] = 'open-trends';
    trendsBtn.addEventListener('click', () => {
      if (this._mobileLayout) this.closeDrawer({ emit: true, restoreFocus: false });
      if (!this._trendsOpen) {
        this._trendsOpen = true;
        this._section = 'trends';
        this._cb.onSectionChange?.('trends');
        this._render();
      }
      this._trendsToggle?.focus();
    });
    acts.append(trendsBtn);

    body.replaceChildren(
      el(doc, 'div', 'fw-pop-headline', info.headline),
      el(doc, 'p', 'fw-pop-def', info.definition),
      list,
      el(doc, 'div', 'fw-pop-scope', info.scope),
      acts,
    );
  }
}

export function defineFlywheelView(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_VIEW_TAG)) {
    customElements.define(IMP_FLYWHEEL_VIEW_TAG, ImpFlywheelView);
  }
}
