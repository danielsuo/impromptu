// plugins/flywheel/ui/flywheel_render.ts — Pure synchronous, dirty-gated, keyed DOM
// renderer for the Flywheel page (`/?view=flywheel`, `specs/flywheel.md`):
// verdict + Triaging, Sources & Executors, Auto-Fixing, and Project Health.
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O, zero raw-HTML wipes,
// zero timers/frame scheduling, and zero forced sync layout reads. Zero cross-plugin imports.

import { formatNumber, isSafeUrl } from '@imp/core/format';
import { attachDrag, rubberBand } from '@imp/core/gesture';
import { getMotionScale, hapticTick, withHydrating } from '@imp/core/motion';
import { signal } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import { defineIcon } from '@imp/components/icon';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import {
  type PageSearchItem,
  type PageSearchTag,
  hasPageSearchHost,
  isPlainEscape,
  recoverFilterFocus,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_search';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import { type StableScrollBodyHandle, createStableScrollBody } from '@imp/components/scroll_helpers';
import '@imp/components/sheet';
import type { ImpSheet } from '@imp/components/sheet';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import {
  FlywheelHealthRenderer,
  clampCount as intCount,
  defaultSuiteDrawerTab,
  describeHealthSuite,
  extractTaskRefs,
  hEl as el,
  hIcon as iconEl,
  isNum,
  normalizeTriageCounts,
  parseHealthViolation,
  plural,
  presentHealthSuite,
  renderInlineDagPreview,
  renderSuiteDrawerContent,
  setData,
  setOfflineHint,
  setTxt as setText,
  syncKids as syncChildren,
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
/** Half and full snap detents for the mobile `<imp-sheet>` detail and auxiliary surface. */
export const FLYWHEEL_MOBILE_SHEET_DETENTS: readonly number[] = Object.freeze([0.55, 0.92]);
export const FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD = 3;

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;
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
export const ATTENTION_KIND_LABELS: Readonly<Record<FlywheelAttentionKind, string>> = Object.freeze({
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

export function attentionDrawerTarget(it: FlywheelAttentionItem): FlywheelDrawerTarget | null {
  if (it.binding_id) return { kind: 'triage', id: it.binding_id };
  if (it.suite_id) return { kind: 'suite', id: it.suite_id };
  if (attentionPipelineFocus(it)) return null;
  if (it.task_id) return { kind: 'task', id: it.task_id };
  return parseFlywheelDrawerTarget(it.subject);
}

/** Flywheel page custom element (`<imp-flywheel-view>`). */
export class ImpFlywheelView extends HTMLElement {
  private _cb: FlywheelViewCallbacks = {};
  private _data: FlywheelDashboardData | null = null;
  private _loading = true;
  private _loadingVisible = false;
  private _revalidating = false;
  private _revalidatingVisible = false;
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
  private _executor = 'all';
  private _source = 'all';
  private _sourcesOpen = false;
  private _section: FlywheelSectionId = '';
  private _lastCrumbSig = '';
  private _showAllNeedsYou = false;
  private _autoFixOpen: boolean | null = null;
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
  private _cbGen = 0;
  private _suiteTab: FlywheelSuiteDrawerTab | null = null;
  private _suiteBaselineOpen = false;
  private _suiteFindingsPage = 1;
  private _suiteExpandedRunTs: number | null = null;
  private _triageDraftPriority: number | null = null;
  private _triageDraftExecutor: string | null = null;
  private _triageDraftReason = 'wont_fix';
  private _selectedNavKey: string | null = null;

  private _built = false;
  declare private _verdictDot: HTMLElement | null;
  declare private _verdictHeadline: HTMLElement | null;
  declare private _revBtn: HTMLButtonElement | null;
  declare private _syncChip: HTMLElement | null;

  declare private _filterBtn: HTMLButtonElement | null;
  declare private _filterIcon: HTMLElement | undefined;
  declare private _filterLabel: HTMLElement | undefined;
  declare private _refreshBtn: HTMLButtonElement | null;
  declare private _statusStrip: HTMLElement | null;
  declare private _statusStripText: HTMLElement | null;
  private _statusStripRetry: HTMLButtonElement | null = null;
  declare private _outboxBanner: HTMLElement | undefined;
  private _outboxBannerSig = '';
  declare private _noticeBar: HTMLElement | undefined;
  declare private _noticeText: HTMLElement | undefined;
  declare private _stateWrap: HTMLElement | undefined;
  declare private _stateCard: HTMLElement | undefined;
  declare private _stateCardActions: HTMLElement | undefined;
  declare private _skeletonStack: HTMLElement | undefined;
  declare private _mainStack: HTMLElement | undefined;
  declare private _calmCard: HTMLElement | undefined;
  declare private _calmDot: HTMLElement | undefined;
  declare private _calmText: HTMLElement | undefined;
  declare private _band1: HTMLElement | undefined;
  declare private _band1Title: HTMLElement | undefined;
  declare private _unparkAllBtn: HTMLButtonElement | undefined;
  declare private _resolvedBtn: HTMLButtonElement | undefined;
  declare private _attentionList: HTMLElement | undefined;
  declare private _attentionMoreBtn: HTMLButtonElement | undefined;
  private _attentionRefs = new Map<string, AttentionRowRefs>();
  declare private _sourcesCard: HTMLElement | undefined;
  declare private _sourcesToggle: HTMLButtonElement | undefined;
  declare private _sourcesIcon: HTMLElement | undefined;
  declare private _sourcesSummary: HTMLElement | undefined;
  declare private _sourcesBody: HTMLElement | undefined;
  declare private _sourcesFilterBar: HTMLElement | undefined;
  declare private _sourcesFilterText: HTMLElement | undefined;
  declare private _sourcesGroup: HTMLElement | undefined;
  declare private _sourcesList: HTMLElement | undefined;
  declare private _executorsGroup: HTMLElement | undefined;
  declare private _executorsList: HTMLElement | undefined;
  declare private _sourcesEmpty: HTMLElement | undefined;
  declare private _sourcesEmptyCard: HTMLElement | undefined;
  declare private _sourcesEmptyActions: HTMLElement | undefined;
  private _sourceRefs = new Map<string, StackRowRefs>();
  private _executorRefs = new Map<string, StackRowRefs>();
  declare private _autoFixCard: HTMLElement | undefined;
  declare private _autoFixToggle: HTMLButtonElement | undefined;
  declare private _autoFixIcon: HTMLElement | undefined;
  declare private _autoFixLabel: HTMLElement | undefined;
  declare private _autoFixList: HTMLElement | undefined;
  private _autoFixRefs = new Map<string, AutoFixRowRefs>();
  declare private _healthCard: HTMLElement | undefined;
  private _healthRenderer = new FlywheelHealthRenderer();
  declare private _searchClearChip: HTMLButtonElement | undefined;
  declare private _searchClearText: HTMLElement | undefined;
  private _workspace: HTMLElement | null = null;
  declare private _drawer: ImpDrawer | null;
  declare private _sheet: ImpSheet | null;
  declare private _drawerBody: HTMLElement | null;
  private _drawerStable: StableScrollBodyHandle | null = null;
  declare private _pop: ImpPopover | undefined;
  declare private _popBody: HTMLElement | undefined;
  private _popKind:
    | { readonly type: 'filters' }
    | { readonly type: 'kpi'; readonly id: FlywheelKpiExplainId }
    | { readonly type: 'resolved' }
    | null = null;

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
    withHydrating(() => this._render());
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
    this._withDrawerSync(() => {
      if (this._drawer?.open) this._drawer.close('programmatic', undefined, { restoreFocus: false });
      if (this._sheet?.open) this._sheet.close('programmatic');
    });
  }

  private _withDrawerSync(fn: () => void): void {
    this._drawerClosingSync = true;
    try {
      fn();
    } finally {
      this._drawerClosingSync = false;
    }
  }

  private _bindAttentionSwipe(): void {
    this._gestureAc?.abort();
    const ac = new AbortController();
    this._gestureAc = ac;
    this._drawerStable?.bind(ac.signal);
    const list = this._attentionList;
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
    const active = q.length > 0 || this._executor !== 'all' || this._source !== 'all';
    if (this._searchFilter.peek() !== q) this._searchFilter.value = q;
    if (this._searchActive.peek() !== active) this._searchActive.value = active;
    this._searchVersion.value = this._searchVersion.peek() + 1;
  }

  private _applySearchFilter(raw: string): void {
    const { tags, rest } = splitSearchTagTokens(raw);
    let nextExec = 'all';
    let nextSrc = 'all';
    for (const t of tags) {
      if (t === 'source' || t === 'executor') {
        this._sourcesOpen = true;
      } else if (t === 'auto_fixing') {
        this._autoFixOpen = true;
      } else if (t.startsWith('executor:')) {
        nextExec = normalizeFlywheelFacet(t.slice('executor:'.length));
      } else if (t.startsWith('source:')) {
        nextSrc = normalizeFlywheelFacet(t.slice('source:'.length));
      }
    }
    const prevExec = this._executor;
    const prevSrc = this._source;
    this._searchText = rest.trim();
    this._executor = nextExec;
    this._source = nextSrc;
    this._render();
    this._syncSearchState();
    if (
      nextExec === 'all' &&
      nextSrc === 'all' &&
      (nextExec !== prevExec || nextSrc !== prevSrc) &&
      this._cb.onResetFilters
    ) {
      this._cb.onResetFilters();
    } else {
      if (nextExec !== prevExec) this._cb.onSelectExecutor?.(nextExec);
      if (nextSrc !== prevSrc) this._cb.onSelectSource?.(nextSrc);
    }
  }

  private _hasActiveFilter(): boolean {
    return hasActiveFlywheelFilter({
      executor: this._executor,
      source: this._source,
      searchText: this._searchText,
    });
  }

  private _clearActiveFilters(): void {
    const hadFacet = this._executor !== 'all' || this._source !== 'all';
    const prevExec = this._executor;
    const prevSrc = this._source;
    this._searchText = '';
    this._executor = 'all';
    this._source = 'all';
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

  private _openPipeline(focus?: string | null): void {
    if (isTasksViewAvailable(this.ownerDocument) && this._cb.onNavigate) {
      const qs = new URLSearchParams({ view: 'tasks', tab: 'pipeline' });
      if (focus) qs.set('focus', focus);
      this._cb.onNavigate(`/?${qs.toString()}`);
      return;
    }
    this._actionError = FLYWHEEL_PIPELINE_MOVED_MSG;
    this._actionErrorCode = null;
    this._dismissedNotice = null;
    if (this._built) this._render();
  }

  private _openTask(taskId: string, opener?: HTMLElement | null): void {
    if (!taskId) return;
    if (isTasksViewAvailable(this.ownerDocument) && this._cb.onNavigate) {
      this._cb.onNavigate(`/?view=tasks&task=${encodeURIComponent(taskId)}`);
      return;
    }
    this.openDrawer({ kind: 'task', id: taskId }, opener ?? null, { focusDrawer: true });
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
                const row = this._attentionRefs.get(att.subject)?.row ?? null;
                this.openDrawer(target, row);
              },
            }
          : pipeFocus
            ? { onSelect: () => this._openPipeline(pipeFocus) }
            : {}),
        resolveTarget: () => {
          this._showAllNeedsYou = true;
          this._render();
          return this._attentionRefs.get(att.subject)?.row ?? this._band1 ?? null;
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
            const row = this._healthRenderer.focusSuite(suite.suite_id);
            this.openDrawer({ kind: 'suite', id: suite.suite_id }, row);
          },
          resolveTarget: () => this._healthRenderer.focusSuite(suite.suite_id) ?? this._healthCard ?? null,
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
          this._sourcesOpen = true;
          this._render();
          this._cb.onSelectSource?.(toggleFlywheelFacet(this._source, s.filterId));
        },
        resolveTarget: () => {
          this._sourcesOpen = true;
          this._render();
          return this._sourceRefs.get(s.id.toLowerCase())?.btn ?? this._sourcesToggle ?? null;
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
          this._sourcesOpen = true;
          this._render();
          this._cb.onSelectExecutor?.(toggleFlywheelFacet(this._executor, ex.id));
        },
        resolveTarget: () => {
          this._sourcesOpen = true;
          this._render();
          return this._executorRefs.get(ex.id.toLowerCase())?.btn ?? this._sourcesToggle ?? null;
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
          ? { onSelect: () => this._openTask(af.task_id!, this._autoFixRefs.get(af.subject)?.row ?? null) }
          : {}),
        resolveTarget: () => {
          this._autoFixOpen = true;
          this._render();
          return this._autoFixRefs.get(af.subject)?.row ?? this._autoFixToggle ?? null;
        },
      });
    }

    // 5. Flywheel actions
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
    if (this._cb.onOpenResolvedTriage) {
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
          onSelect: () => this._openResolvedTriage(null, false),
        });
      }
    }
    if (
      this._cb.onNavigate &&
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
        onSelect: () => this._openPipeline(),
      });
    }
    return out;
  }

  setCallbacks(cb: FlywheelViewCallbacks): void {
    this._cb = cb;
    this._cbGen += 1;
    if (this._built) this._render();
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
    if (patch.loading !== undefined) this._loading = patch.loading;
    if (patch.loadingVisible !== undefined) this._loadingVisible = patch.loadingVisible;
    if (patch.revalidating !== undefined) {
      this._revalidating = patch.revalidating;
      if (patch.revalidatingVisible === undefined) this._revalidatingVisible = patch.revalidating;
    }
    if (patch.revalidatingVisible !== undefined) this._revalidatingVisible = patch.revalidatingVisible;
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
    if (patch.executor !== undefined) this._executor = normalizeFlywheelFacet(patch.executor);
    if (patch.source !== undefined) this._source = normalizeFlywheelFacet(patch.source);
    if (patch.section !== undefined) {
      this._section = patch.section;
      if (patch.section === 'sources') this._sourcesOpen = true;
      else if (patch.section === 'auto-fixing') this._autoFixOpen = true;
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
    if (patch.drawerDocked !== undefined && patch.drawerDocked !== this._drawerDocked) {
      this._drawerDocked = patch.drawerDocked;
      hydrate = true;
    }
    if (patch.mobileLayout !== undefined && patch.mobileLayout !== this._mobileLayout) {
      hydrate = true;
      this._mobileLayout = patch.mobileLayout;
      this._drawerRenderKey = '';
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
    if (this._built) {
      if (hydrate) withHydrating(() => this._render());
      else this._render();
    }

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
    if (this._built) withHydrating(() => this._syncDrawerChrome());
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
      const host = this._mobileLayout
        ? (this._sheet?.open ? this._sheet : null)
        : (this._drawer?.open && this._drawerDocked ? this._drawer : null);
      host
        ?.querySelector<HTMLElement>(
          '[data-initial-focus], .fw-drawer-tab[aria-selected="true"], .fw-drawer-body button:not([disabled]), .imp-drawer-close, .imp-sheet-close',
        )
        ?.focus({ preventScroll: true });
    }
  }

  /** Closes the active detail `<imp-drawer>` or `<imp-sheet>`, clears `focus=`, and restores opener focus. */
  closeDrawer(opts?: { readonly emit?: boolean; readonly restoreFocus?: boolean }): boolean {
    return this._closeDrawer(opts?.emit !== false, opts?.restoreFocus !== false);
  }

  private _closeDrawer(emit: boolean, restore: boolean, fromSheet = false): boolean {
    const hadAux = this._mobileAuxSheet !== null;
    const hadTarget = this._drawerTarget !== null;
    if (!hadAux && !hadTarget && !this._drawer?.open && !this._sheet?.open) return false;
    if (hadAux && !hadTarget) {
      const auxOpener = this._mobileAuxOpener;
      this._mobileAuxSheet = null;
      this._mobileAuxOpener = null;
      this._drawerRenderKey = '';
      this._armedKey = null;
      if (this._sheet?.open) this._withDrawerSync(() => this._sheet!.close('programmatic'));
      if (this._built) this._render();
      if (restore) this._ensureRestoredFocus(auxOpener, null);
      return true;
    }
    const prevTarget = this._drawerTarget;
    const opener = this._drawerOpener;
    const wasDocked = !fromSheet && !this._mobileLayout && this._drawerDocked;
    const wasSheet = fromSheet || this._mobileLayout || Boolean(this._sheet?.open);
    this._mobileAuxSheet = null;
    this._mobileAuxOpener = null;
    this._drawerTarget = null;
    this._drawerOpener = null;
    this._drawerRenderKey = '';
    if (this._armedKey?.startsWith('drawer_')) this._armedKey = null;
    this._dagPreview = null;
    this._withDrawerSync(() => {
      if (this._drawer?.open) this._drawer.close('programmatic', undefined, { restoreFocus: restore && !wasDocked });
      if (this._sheet?.open) this._sheet.close('programmatic');
    });
    if (this._built) this._render();
    if (emit) this._cb.onDrawerChange?.(null);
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
      this._dagPreview = null;
      this._cb.onDrawerChange?.(null);
    }
    this._armedKey = null;
    this._mobileAuxSheet = kind;
    this._mobileAuxOpener = opener;
    this._drawerRenderKey = '';
    if (this._built) this._render();
    if (this._sheet?.open) {
      const initial =
        (kind === 'filters'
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
    rawNext: FlywheelDrawerTarget | null,
    opener: HTMLElement | null,
    emit: boolean,
  ): boolean {
    const next = rawNext;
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
    this._suiteTab = null;
    this._suiteBaselineOpen = false;
    this._suiteFindingsPage = 1;
    this._suiteExpandedRunTs = null;
    this._triageDraftPriority = null;
    this._triageDraftExecutor = null;
    this._triageDraftReason = 'wont_fix';
    if (emit) {
      if (next?.kind === 'suite') this._cb.onSelectSuite?.(next.id);
      this._cb.onDrawerChange?.(next);
    }
    return true;
  }

  private _resolveOpenerForTarget(target: FlywheelDrawerTarget | null): HTMLElement | null {
    if (!target || !this._built) return null;
    switch (target.kind) {
      case 'suite': {
        const row = this._healthRenderer.focusSuite(target.id);
        return row?.querySelector<HTMLElement>('.fw-suite-title, button') ?? row;
      }
      case 'kpi':
        return this._revBtn;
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
        for (const ref of this._autoFixRefs.values()) {
          if (ref.taskId === target.id) return ref.row;
        }
        return null;
      }
      default:
        return null;
    }
  }

  private _restoreOpenerFocus(
    opener: HTMLElement | null,
    prevTarget: FlywheelDrawerTarget | null,
  ): void {
    const usable = (node: HTMLElement | null | undefined): node is HTMLElement =>
      Boolean(
        node &&
          node.isConnected &&
          !this._isHiddenInView(node) &&
          !('disabled' in node && node.disabled === true),
      );
    const headerOrder = this._mobileLayout
      ? [this._filterBtn, this._refreshBtn]
      : [this._refreshBtn, this._filterBtn];
    const candidate = [
      opener,
      this._resolveOpenerForTarget(prevTarget),
      this._collectNavigableRows()[0],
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

  /** Moves `j`/`k` row selection across visible Triaging, Auto-Fixing, and Project Health rows. */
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
    const pipeFocus = row.dataset['fwPipeline'];
    if (pipeFocus) {
      this._openPipeline(pipeFocus);
      return true;
    }
    const target = parseFlywheelDrawerTarget(row.dataset['fwNav']);
    if (!target) return false;
    if (target.kind === 'task' && row.classList.contains('fw-autofix-row')) {
      this._openTask(target.id, row);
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
    if (!this._built) return false;
    const anchor = this._filterBtn;
    if (!anchor) return false;
    if (this._mobileLayout) {
      if (this._mobileAuxSheet !== 'filters' || !this._sheet?.open) this._openAuxSheet('filters', anchor);
    } else if (!this._pop?.open || this._popKind?.type !== 'filters') {
      this._openPopover({ type: 'filters' }, anchor);
    }
    const host = this._mobileLayout ? this._drawerBody : this._popBody;
    const inp = host?.querySelector<HTMLInputElement>('input[data-fw-search="true"]');
    if (!inp) return false;
    inp.focus({ preventScroll: true });
    inp.select();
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
  stepEscape(opts?: { readonly overlayOnly?: boolean }): boolean {
    if (!this._built) return false;
    if (this.disarmPendingConfirm()) return true;
    if (this._pop?.open) {
      const anchor = this._pop.anchor instanceof HTMLElement ? this._pop.anchor : null;
      this._hidePopover();
      anchor?.focus({ preventScroll: true });
      return true;
    }
    if (this.drawerOpen) {
      return this.closeDrawer({ emit: true, restoreFocus: true });
    }
    if (opts?.overlayOnly) return false;
    if (!hasPageSearchHost(this) && (this._searchActive.peek() || this._hasActiveFilter())) {
      const prev = this.ownerDocument.activeElement;
      this._applySearchFilter('');
      recoverFilterFocus(this.ownerDocument, prev, this);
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
    if (clean === 'section:health') return this._healthCard!;
    if (clean === 'section:sources') return this._sourcesCard!;
    if (clean === 'section:auto-fixing') return this._autoFixCard!;
    if (clean === 'section:attention') return this._band1!;
    if (clean.startsWith('suite:')) {
      return this._healthRenderer.focusSuite(clean.slice('suite:'.length));
    }
    const att =
      this._attentionRefs.get(clean) ??
      this._attentionRefs.get(`task:${clean}`) ??
      this._attentionRefs.get(`binding:${clean}`);
    if (att) return att.row;
    const itemId = clean.startsWith('task:') ? clean.slice('task:'.length) : clean;
    for (const ref of this._autoFixRefs.values()) {
      if (ref.taskId === itemId) return ref.row;
    }
    return null;
  }

  closeFilters(): void {
    this._armedKey = null;
    this._hidePopover();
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
    this._revalidatingVisible = false;
    this._purgeRenderedRows();
    if (this._built) this._render();
  }

  private _purgeRenderedRows(): void {
    this.closeFilters();
    this._attentionRefs.clear();
    this._sourceRefs.clear();
    this._executorRefs.clear();
    this._autoFixRefs.clear();
    this._healthRenderer.reset();
    if (!this._built) return;
    syncChildren(this._attentionList!, []);
    syncChildren(this._sourcesList!, []);
    syncChildren(this._executorsList!, []);
    syncChildren(this._sourcesFilterBar!, []);
    this._sourcesFilterBar!.hidden = true;
    syncChildren(this._sourcesEmpty!, []);
    this._sourcesEmpty!.hidden = true;
    setText(this._sourcesSummary!, '');
    syncChildren(this._autoFixList!, []);
    this._band1!.hidden = true;
    if (this._resolvedBtn) {
      this._resolvedBtn.hidden = true;
      setText(this._resolvedBtn, '');
    }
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
    this._drawerStable?.reset();
    if (this._drawerBody) syncChildren(this._drawerBody, []);
    if (this._drawer && this._drawer.title !== '') this._drawer.title = '';
    if (this._sheet && this._sheet.title !== '') this._sheet.title = '';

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
    defineBadge();
    defineIcon();
    defineSkeleton();
    defineStateCard();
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
    revBtn.dataset['kpiExplain'] = 'revision';
    revBtn.hidden = true;
    revBtn.addEventListener('click', () => this._togglePopover({ type: 'kpi', id: 'revision' }, revBtn));
    const syncChip = el(doc, 'span', 'fw-sync-chip');
    syncChip.setAttribute('role', 'status');
    syncChip.setAttribute('aria-live', 'polite');
    b0Meta.append(revBtn, syncChip);
    b0Start.append(b0Title, b0Meta);

    const b0End = el(doc, 'div', 'fw-band0-end');
    const searchClearChip = el(doc, 'button', 'fw-filter-pill');
    searchClearChip.dataset['action'] = 'clear-search-filter';
    searchClearChip.hidden = true;
    const searchClearText = (this._searchClearText = el(doc, 'span', 'fw-filter-pill-text'));
    const searchClearX = el(doc, 'span', 'fw-filter-pill-x', '×');
    searchClearX.setAttribute('aria-hidden', 'true');
    searchClearChip.append(searchClearText, searchClearX);
    searchClearChip.addEventListener('click', () => {
      this._searchText = '';
      this._render();
    });

    const filterBtn = el(doc, 'button', 'fw-btn');
    filterBtn.dataset['action'] = 'filters';
    filterBtn.setAttribute('aria-haspopup', 'dialog');
    const filterIcon = (this._filterIcon = iconEl(doc, 'filter', true));
    const filterLabel = (this._filterLabel = el(doc, 'span', undefined, 'Filters'));
    filterBtn.append(filterIcon, filterLabel);
    filterBtn.addEventListener('click', () => this._togglePopover({ type: 'filters' }, filterBtn));

    const refreshBtn = el(doc, 'button', 'fw-icon-btn');
    refreshBtn.dataset['action'] = 'refresh';
    refreshBtn.setAttribute('aria-label', 'Refresh Flywheel');
    refreshBtn.title = 'Refresh Flywheel';
    refreshBtn.append(iconEl(doc, 'refresh-cw'));
    refreshBtn.addEventListener('click', () => this._cb.onRefresh?.());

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
    statusStripRetry.addEventListener('click', () => this._cb.onRefresh?.());
    const statusStripDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    statusStripDismiss.dataset['action'] = 'dismiss-status';
    statusStripDismiss.setAttribute('aria-label', 'Dismiss status');
    statusStripDismiss.append(iconEl(doc, 'x'));
    statusStripDismiss.addEventListener('click', () => {
      if (!this._lastStatusKind) return;
      this._dismissedStatusKind = this._lastStatusKind;
      this._render();
    });
    statusStrip.append(statusStripText, statusStripRetry, statusStripDismiss);

    const outboxBanner = (this._outboxBanner = el(doc, 'div', 'fw-outbox-banner'));
    outboxBanner.dataset['band'] = 'outbox';
    outboxBanner.setAttribute('role', 'region');
    outboxBanner.setAttribute('aria-label', 'Offline triage queue and conflicts');
    outboxBanner.hidden = true;

    const noticeBar = (this._noticeBar = el(doc, 'div', 'fw-inline-notice fw-notice-banner'));
    noticeBar.setAttribute('role', 'status');
    noticeBar.hidden = true;
    const noticeText = (this._noticeText = el(doc, 'span', 'fw-notice-text'));
    const noticeDismiss = el(doc, 'button', 'fw-icon-btn fw-notice-dismiss');
    noticeDismiss.dataset['action'] = 'dismiss-notice';
    noticeDismiss.setAttribute('aria-label', 'Dismiss notice');
    noticeDismiss.append(iconEl(doc, 'x'));
    noticeDismiss.addEventListener('click', () => {
      const cur = this._actionError ?? (this._data ? this._error : null);
      if (!cur) return;
      this._dismissedNotice = cur;
      this._render();
    });
    noticeBar.append(noticeText, noticeDismiss);

    const stateWrap = (this._stateWrap = el(doc, 'div', 'fw-state-wrap'));
    stateWrap.hidden = true;

    const mainStack = (this._mainStack = el(doc, 'div', 'fw-main'));

    // Mobile calm summary card (`specs/flywheel.md` — shown on `< 768 px` when `K == 0`)
    const calmCard = (this._calmCard = el(doc, 'section', 'fw-card fw-calm-card'));
    calmCard.dataset['band'] = 'calm-status';
    calmCard.setAttribute('aria-label', 'Flywheel status');
    calmCard.hidden = true;
    const calmDot = (this._calmDot = el(doc, 'span', 'fw-verdict-dot'));
    calmDot.dataset['tone'] = 'ok';
    calmDot.setAttribute('aria-hidden', 'true');
    const calmText = (this._calmText = el(doc, 'span', 'fw-calm-text'));
    calmCard.append(calmDot, calmText);

    // Band 1 — Triaging queue (0 px / hidden when nothing needs human action)
    const band1 = (this._band1 = el(doc, 'section', 'fw-card fw-band1'));
    band1.dataset['band'] = 'needs-you';
    band1.setAttribute('aria-label', 'Triaging');
    band1.hidden = true;
    const b1Head = el(doc, 'div', 'fw-band1-head');
    const b1Title = (this._band1Title = el(doc, 'h2', 'fw-section-title', 'Triaging'));
    const b1Acts = el(doc, 'div', 'fw-row-actions');
    const resolvedBtn = (this._resolvedBtn = el(doc, 'button', 'fw-link-btn'));
    resolvedBtn.dataset['action'] = 'resolved-triage';
    resolvedBtn.setAttribute('aria-haspopup', 'dialog');
    resolvedBtn.hidden = true;
    resolvedBtn.addEventListener('click', () => this._openResolvedTriage(resolvedBtn, true));
    const unparkAllBtn = (this._unparkAllBtn = el(doc, 'button', 'fw-btn'));
    unparkAllBtn.dataset['action'] = 'unpark-all';
    unparkAllBtn.hidden = true;
    unparkAllBtn.addEventListener('click', (ev) => this._handleUnparkAll(ev));
    b1Acts.append(resolvedBtn, unparkAllBtn);
    b1Head.append(b1Title, b1Acts);
    const attentionList = (this._attentionList = el(doc, 'div', 'fw-attention-list'));
    attentionList.setAttribute('role', 'list');
    const attentionMore = (this._attentionMoreBtn = el(doc, 'button', 'fw-disclosure-btn fw-more-btn'));
    attentionMore.dataset['action'] = 'toggle-all-attention';
    attentionMore.hidden = true;
    attentionMore.addEventListener('click', () => {
      this._showAllNeedsYou = !this._showAllNeedsYou;
      this._render();
    });
    band1.append(b1Head, attentionList, attentionMore);

    // Band 2 — Compact `Sources & Executors` disclosure ([[stack]] layer provenance & filter)
    const sourcesCard = (this._sourcesCard = el(doc, 'section', 'fw-card fw-fold-card fw-sources-card'));
    sourcesCard.dataset['band'] = 'sources';
    sourcesCard.setAttribute('aria-label', 'Sources and Executors');
    const sourcesToggle = (this._sourcesToggle = el(doc, 'button', 'fw-fold-toggle'));
    sourcesToggle.dataset['action'] = 'toggle-sources';
    sourcesToggle.setAttribute('aria-expanded', 'false');
    sourcesToggle.append(
      (this._sourcesIcon = iconEl(doc, 'chevron-right')),
      el(doc, 'span', 'fw-fold-title', 'Sources & Executors'),
      (this._sourcesSummary = el(doc, 'span', 'fw-fold-meta')),
    );
    sourcesToggle.addEventListener('click', () => {
      this._sourcesOpen = !this._sourcesOpen;
      this._section = this._sourcesOpen ? 'sources' : '';
      this._cb.onSectionChange?.(this._section);
      this._render();
    });
    const sourcesBody = (this._sourcesBody = el(doc, 'div', 'fw-fold-body fw-sources-body'));
    sourcesBody.hidden = true;
    const sourcesFilterBar = (this._sourcesFilterBar = el(doc, 'div', 'fw-sources-filter-bar'));
    sourcesFilterBar.hidden = true;
    this._sourcesFilterText = el(doc, 'span', 'fw-sources-filter-text');
    const sourcesGroup = (this._sourcesGroup = el(doc, 'div', 'fw-stack-group'));
    sourcesGroup.dataset['stackGroup'] = 'sources';
    sourcesGroup.append(el(doc, 'h3', 'fw-stack-heading', 'Sources'));
    const sourcesList = (this._sourcesList = el(doc, 'div', 'fw-stack-list'));
    sourcesList.setAttribute('role', 'group');
    sourcesList.setAttribute('aria-label', 'Filter by intake source');
    sourcesGroup.append(sourcesList);
    const executorsGroup = (this._executorsGroup = el(doc, 'div', 'fw-stack-group'));
    executorsGroup.dataset['stackGroup'] = 'executors';
    executorsGroup.append(el(doc, 'h3', 'fw-stack-heading', 'Executors'));
    const executorsList = (this._executorsList = el(doc, 'div', 'fw-stack-list'));
    executorsList.setAttribute('role', 'group');
    executorsList.setAttribute('aria-label', 'Filter by executor');
    executorsGroup.append(executorsList);
    const sourcesEmpty = (this._sourcesEmpty = el(doc, 'div', 'fw-empty-slot'));
    sourcesEmpty.hidden = true;
    sourcesBody.append(sourcesFilterBar, sourcesGroup, executorsGroup, sourcesEmpty);
    sourcesCard.append(sourcesToggle, sourcesBody);

    // Band 3 — `Auto-Fixing` strip (disjoint from Triaging; hidden when 0)
    const autoFixCard = (this._autoFixCard = el(doc, 'section', 'fw-card fw-autofix-card'));
    autoFixCard.dataset['band'] = 'auto-fixing';
    autoFixCard.setAttribute('aria-label', 'Auto-Fixing');
    autoFixCard.hidden = true;
    const afToggle = (this._autoFixToggle = el(doc, 'button', 'fw-disclosure-btn fw-autofix-head'));
    afToggle.dataset['action'] = 'toggle-autofix';
    afToggle.append(
      (this._autoFixIcon = iconEl(doc, 'chevron-right')),
      (this._autoFixLabel = el(doc, 'span', 'fw-disclosure-label', 'Auto-Fixing')),
    );
    afToggle.addEventListener('click', () => {
      const count = this._data?.auto_fixing?.length ?? 0;
      const cur = this._autoFixOpen ?? (!this._mobileLayout && count <= 2);
      this._autoFixOpen = !cur;
      this._render();
    });
    autoFixCard.append(afToggle, (this._autoFixList = el(doc, 'div', 'fw-autofix-list')));

    // Band 4 — Compact 1-Row-Per-Suite `Project Health` Scorecard
    const healthCard = (this._healthCard = el(doc, 'section', 'fw-card'));
    healthCard.setAttribute('aria-label', 'Project Health');
    healthCard.hidden = true;

    mainStack.append(calmCard, band1, sourcesCard, autoFixCard, healthCard);

    const pop = (this._pop = doc.createElement('imp-popover') as ImpPopover);
    pop.id = `fw-pop-${++popUid}`;
    pop.className = 'fw-popover';
    pop.setAttribute('trigger', 'manual');
    pop.setAttribute('placement', 'bottom-end');
    pop.append((this._popBody = el(doc, 'div', 'fw-popover-body')));
    pop.addEventListener('imp-close', () => this._hidePopover(false));

    // Unified Right Detail Drawer (`specs/flywheel.md`: docked 420 px at >= 1200 px,
    // modal overlay at < 1200 px, single keyed surface switching in place across Flywheel focus kinds).
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.id = `fw-drawer-${popUid}`;
    drawer.className = 'fw-detail-drawer';
    drawer.side = 'end';
    drawer.width = '420';
    drawer.pin = this._drawerDocked ? 'docked' : 'none';
    drawer.modal = !this._drawerDocked;
    drawer.hidden = true;
    const drawerBody = el(doc, 'div', 'fw-drawer-body');
    drawer.append(drawerBody);
    const onDetailEsc = (ev: KeyboardEvent): void => {
      if (ev.key === 'Escape' && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey && this._armedKey !== null) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        this.disarmPendingConfirm();
      }
    };
    const onDetailClose = (fromSheet: boolean): void => {
      if (
        this._drawerClosingSync ||
        (this._drawerTarget === null && (!fromSheet || this._mobileAuxSheet === null))
      ) {
        return;
      }
      this._armedKey = null;
      this._closeDrawer(true, true, fromSheet);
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

    this._verdictDot = dot;
    this._verdictHeadline = headline;
    this._revBtn = revBtn;
    this._syncChip = syncChip;
    this._filterBtn = filterBtn;
    this._refreshBtn = refreshBtn;
    this._statusStrip = statusStrip;
    this._statusStripText = statusStripText;
    this._statusStripRetry = statusStripRetry;
    this._searchClearChip = searchClearChip;
    this._workspace = workspace;
    this._drawer = drawer;
    this._sheet = sheet;
    this._drawerBody = drawerBody;
    this._drawerStable = createStableScrollBody({
      body: drawerBody,
      getScroller: () => (this._mobileLayout ? this._drawerBody : this._drawer),
    });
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
      this._hidePopover();
      return;
    }
    this._openPopover(kind, anchor);
  }

  private _hidePopover(hide = true): void {
    this._popKind = null;
    if (hide && this._pop?.open) this._pop.hide();
    this._syncPopoverExpanded();
  }

  private _openPopover(
    kind: NonNullable<ImpFlywheelView['_popKind']>,
    anchor: HTMLElement,
  ): void {
    const pop = this._pop;
    if (!pop) return;
    this._healthRenderer.closePopovers();
    this._popKind = kind;
    this._renderPopover();
    pop.anchor = anchor;
    pop.show();
    this._syncPopoverExpanded();
  }

  private _openResolvedTriage(anchor: HTMLElement | null, toggle: boolean): void {
    if (this._resolvedTriage === null && this._cb.onOpenResolvedTriage) {
      this._resolvedTriageLoading = true;
    }
    this._cb.onOpenResolvedTriage?.();
    const target =
      (anchor && anchor.isConnected && !this._isHiddenInView(anchor) ? anchor : null) ??
      (this._resolvedBtn && !this._isHiddenInView(this._resolvedBtn) ? this._resolvedBtn : null) ??
      this._filterBtn!;
    if (toggle) {
      this._togglePopover({ type: 'resolved' }, target);
      return;
    }
    if (this._mobileLayout) {
      if (this._mobileAuxSheet === 'resolved' && this._sheet?.open) this._renderAuxSheet();
      else this._openAuxSheet('resolved', target);
    } else {
      this._openPopover({ type: 'resolved' }, target);
    }
  }

  private _syncPopoverExpanded(): void {
    const popOpen = !this._mobileLayout && Boolean(this._pop?.open);
    const sheetOpen = this._mobileLayout && Boolean(this._sheet?.open);
    const isAuxOpen = (kind: 'filters' | 'resolved'): boolean =>
      this._mobileLayout ? sheetOpen && this._mobileAuxSheet === kind : popOpen && this._popKind?.type === kind;
    this._filterBtn?.setAttribute('aria-expanded', String(isAuxOpen('filters')));
    this._resolvedBtn?.setAttribute('aria-expanded', String(isAuxOpen('resolved')));
  }

  private _render(): void {
    const doc = this.ownerDocument;
    const d = this._data;
    const mobile = this._mobileLayout;
    setData(this, 'mobile', mobile ? 'true' : null);

    const activeFilterCount = (this._executor !== 'all' ? 1 : 0) + (this._source !== 'all' ? 1 : 0);
    const filterText = activeFilterCount > 0 ? `Filters (${activeFilterCount})` : 'Filters';
    if (this._filterIcon) this._filterIcon.hidden = !mobile;
    if (this._filterLabel) {
      const shortText = mobile ? (activeFilterCount > 0 ? String(activeFilterCount) : '') : filterText;
      this._filterLabel.hidden = shortText === '';
      setText(this._filterLabel, shortText);
    }
    this._filterBtn!.setAttribute('aria-label', filterText);
    this._filterBtn!.title = filterText;
    setData(this._filterBtn!, 'active', activeFilterCount > 0 ? 'true' : null);
    this._syncPopoverExpanded();
    if (this._searchClearChip) {
      this._searchClearChip.hidden = !this._searchText;
      if (this._searchText) {
        const clearLabel = `Clear search "${this._searchText}"`;
        setText(this._searchClearText!, `"${this._searchText.slice(0, 24)}"`);
        this._searchClearChip.setAttribute('aria-label', clearLabel);
        this._searchClearChip.title = clearLabel;
      }
    }
    const refreshBusy = this._loading || (this._revalidating && this._revalidatingVisible);
    this._refreshBtn!.disabled = this._loading || this._revalidating;
    if (refreshBusy) this._refreshBtn!.setAttribute('aria-busy', 'true');
    else this._refreshBtn!.removeAttribute('aria-busy');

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
        this._sourceRefs.size > 0 ||
        this._executorRefs.size > 0 ||
        this._autoFixRefs.size > 0 ||
        !this._healthCard!.hidden ||
        (this._calmCard && !this._calmCard.hidden) ||
        (this._resolvedBtn && !this._resolvedBtn.hidden) ||
        this._drawerRenderKey !== ''
      ) {
        this._purgeRenderedRows();
      }
      this._syncDrawerChrome();
      if (this._mobileLayout && this._mobileAuxSheet !== null) this._renderAuxSheet();
      const isFiltered = this._hasActiveFilter();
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
      setData(this._revBtn!, 'sizer', null);
      this._revBtn!.title = '';
      this._syncChip!.title = '';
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
              'No Flywheel snapshot is cached yet. Reconnect and retry to load triage, sources, and health state.')
            : (this._error ?? 'Unable to read live Flywheel state.');
          sc.title = cardTitle;
          sc.setAttribute('title', cardTitle);
          sc.setAttribute('description', cardDesc);
          if (this._stateCardActions?.parentElement === sc) this._stateCardActions.remove();
          if (!retryBtn) {
            retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Retry');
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
              ? 'No Flywheel data matches the active filter.'
              : 'No triage, source, or health snapshots are recorded yet.',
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
    const hasLiveRev = Boolean(liveRev && liveRev > 0);
    const revBtn = this._revBtn!;
    const syncChip = this._syncChip!;
    const revLabel = hasLiveRev ? `${isOffline ? 'Cached' : 'Live'} revision @${liveRev}` : '';
    revBtn.hidden = !hasLiveRev;
    if (hasLiveRev) {
      setText(revBtn, mobile ? `@${liveRev}` : `${isOffline ? 'Cached' : 'Live'} @${liveRev}`);
      setData(revBtn, 'sizer', mobile ? null : `Cached @${liveRev}`);
      revBtn.setAttribute('aria-label', revLabel);
    }

    const staleAfter = d.stale_after_ms ?? DEFAULT_STALE_AFTER_MS;
    const snapRefMs = this._fetchedAtMs ?? this._lastSyncedAtMs;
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
    const showReval = this._revalidating && this._revalidatingVisible;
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
              : this._fromCache
                ? (ageLabel ? `Cached · ${ageLabel}` : 'Cached')
                : 'Live';
    const isLiveChip = syncText === 'Live';
    setText(syncChip, syncText);
    setData(syncChip, 'tone', statusKind ? 'warn' : isLiveChip ? 'ok' : 'neutral');
    setData(syncChip, 'connection', conn);
    setData(syncChip, 'live', isLiveChip ? 'true' : 'false');
    const quietSync = isLiveChip && hasLiveRev;
    const syncTip = this._revalidating && isLiveChip ? 'Syncing…' : syncText;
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
          : this._fromCache
            ? 'cached'
            : isLiveChip && !this._revalidating
              ? 'ok'
              : 'syncing',
    );
    revBtn.title = hasLiveRev ? `${revLabel} · ${syncTip}` : '';

    if (statusKind !== this._lastStatusKind) {
      this._lastStatusKind = statusKind;
      this._dismissedStatusKind = null;
    }
    if (this._statusStrip && this._statusStripText && this._statusStripRetry) {
      if (statusKind !== null && statusKind !== this._dismissedStatusKind) {
        this._statusStrip.hidden = false;
        this._statusStrip.dataset['tone'] = 'warn';
        this._statusStrip.dataset['state'] = statusKind;
        this._statusStrip.dataset['stale'] = isStale ? 'true' : 'false';
        const stripLabel = isOffline
          ? (ageLabel ? `Offline${cachedAge}` : 'Offline · live actions need connection')
          : isReconnecting
            ? reconnLabel
            : staleLabel;
        setText(this._statusStripText, stripLabel);
        this._statusStripText.title = stripLabel;
        this._statusStripRetry.disabled = this._loading || this._revalidating;
      } else {
        this._statusStrip.hidden = true;
        setData(this._statusStrip, 'state', null);
        setData(this._statusStrip, 'stale', null);
      }
    }

    const stack = projectFlywheelStackModel(d);
    this._renderOutboxBanner(doc, d);
    this._renderBand1(doc, d, verdict, stack);
    this._renderSourcesBand(doc, stack);
    this._renderAutoFixing(doc, d, stack);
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
      segments = [tail];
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

  private _ensureClearFilterActions(doc: Document, slot: 'root' | 'sources'): HTMLElement {
    const existing = slot === 'root' ? this._stateCardActions : this._sourcesEmptyActions;
    if (existing) return existing;
    const acts = el(doc, 'div');
    acts.dataset['slot'] = 'actions';
    const btn = el(doc, 'button', 'fw-btn', 'Clear filter');
    btn.dataset['action'] = 'clear-filter';
    btn.addEventListener('click', () => this._clearActiveFilters());
    acts.append(btn);
    if (slot === 'root') this._stateCardActions = acts;
    else this._sourcesEmptyActions = acts;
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
    this._skeletonStack = stack;
    return stack;
  }

  private _renderBand1(
    doc: Document,
    d: FlywheelDashboardData,
    verdict: FlywheelVerdict,
    stack: FlywheelStackModel,
  ): void {
    const allItems = d.attention_items ?? [];
    const needle = this._searchText.toLowerCase();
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
    const resolvedLabel = this._cb.onOpenResolvedTriage ? formatResolvedTriageLabel(triage) : '';
    const resolvedBtn = this._resolvedBtn!;
    resolvedBtn.hidden = resolvedLabel === '';
    setText(resolvedBtn, resolvedLabel);
    const total = Math.max(allItems.length, intCount(d.attention_items_total));

    const mobile = this._mobileLayout;
    if (allItems.length === 0 && verdict.needs_you_count === 0) {
      this._band1!.hidden = true;
      syncChildren(this._attentionList!, []);
      this._attentionRefs.clear();
      if (this._calmCard && this._calmText) {
        this._calmCard.hidden = !mobile;
        if (mobile) setText(this._calmText, formatMobileCalmSummary(d));
      }
      if (mobile && this._calmCard) {
        if (resolvedBtn.parentElement !== this._calmCard) this._calmCard.append(resolvedBtn);
      } else if (resolvedBtn.parentElement !== this._mainStack) {
        this._mainStack!.insertBefore(resolvedBtn, this._band1!);
      }
      return;
    }

    if (this._calmCard) this._calmCard.hidden = true;
    this._band1!.hidden = false;
    const headlineTotal = Math.max(verdict.needs_you_count, total);
    setText(
      this._band1Title!,
      needle ? `Triaging (${items.length} of ${headlineTotal})` : `Triaging (${headlineTotal})`,
    );
    const b1Acts = this._unparkAllBtn!.parentElement!;
    if (resolvedBtn.parentElement !== b1Acts) b1Acts.insertBefore(resolvedBtn, this._unparkAllBtn!);

    const parked = d.lane_health?.circuit_breaker?.parked_items ?? [];
    const batchCount = Math.min(parked.length, 100);
    if (batchCount >= 2 && this._cb.onControl) {
      const busy = this._busyKey === 'control:unpark_all';
      this._unparkAllBtn!.hidden = false;
      this._unparkAllBtn!.disabled = this._offline || busy;
      setOfflineHint(this._unparkAllBtn!, this._offline, false, '');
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
          const pipeFocus = row.dataset['fwPipeline'];
          if (pipeFocus) {
            this._openPipeline(pipeFocus);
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
        this._attentionRefs.set(it.subject, ref);
      }
      const attTarget = attentionDrawerTarget(it);
      const attPipe = attTarget ? null : attentionPipelineFocus(it);
      const attKey = serializeFlywheelDrawerTarget(attTarget) || (attPipe ?? '');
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
      setData(ref.row, 'fwPipeline', attPipe);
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

      this._syncAttentionActions(doc, d, ref, it);
      this._syncAttentionConflict(doc, ref, it);
      nodes.push(ref.row);
    }
    for (const k of [...this._attentionRefs.keys()]) {
      if (!seen.has(k)) this._attentionRefs.delete(k);
    }
    if (nodes.length === 0 && needle) {
      nodes.push(el(doc, 'div', 'fw-empty-line', `No triage items match "${this._searchText}".`));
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
      isFlywheelExternalExecutorInData(it.executor_id, d) ||
      Boolean(
        it.binding_id &&
          this._triageDetail?.bindingId === it.binding_id &&
          (this._triageDetail.externalExecutor ||
            isFlywheelExternalExecutorInData(this._triageDetail.executorName, d)),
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
      String(this._offline),
      String(this._canQueueOfflineTriage),
      queuedSig,
      this._busyKey ?? '',
      this._healthRunningSuite ?? '',
      this._armedKey ?? '',
      String(this._mobileLayout),
      String(tasksAvail),
      String(this._cbGen),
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
      if (this._offline && !opts?.navOnly) {
        setOfflineHint(b, true, opts?.offlineQueueable === true);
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
          this._openTask(tid, ref.row);
        }, { navOnly: true }),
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
          () => this._openPipeline('lane:promote'),
          { disabled: !tasksAvail || !this._cb.onNavigate, navOnly: true },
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
            busy ? 'Saving…' : 'Accept',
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
          () => this._openTask(tid, ref.row),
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
    const queuedText = `${prefix}Queued offline ·`;
    const inflight = entry.status === 'inflight';
    const label = el(doc, 'span', 'fw-queued-chip-label', inflight ? `${prefix}Syncing…` : queuedText);
    label.dataset['sizer'] = queuedText;
    chip.append(label);
    if ((entry.status === 'queued' || inflight) && this._cb.onUndoQueuedTriage) {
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
      if (this._cb.onResolveTriageConflict) {
        if (c.currentRevision) {
          acts.append(mkAct('fw-btn fw-btn-primary', 'Confirm latest', 'conflictAction', 'apply-latest', c.clientOpId, () => this._cb.onResolveTriageConflict?.(c, 'apply-latest')));
        }
        acts.append(mkAct('fw-btn', 'Keep server', 'conflictAction', 'take-server', c.clientOpId, () => this._cb.onResolveTriageConflict?.(c, 'take-server')));
      }
    }
    for (const u of unresolved) {
      const acts = mkCard(
        'outboxStatus', u.status, u.clientOpId,
        u.status === 'unknown'
          ? `Outcome unknown · ${queuedActionLabel(u.action)} ${u.bindingId} may have applied — inspect state before retrying.`
          : `Failed · ${queuedActionLabel(u.action)} ${u.bindingId}${u.errorMessage ? `: ${u.errorMessage}` : ''}.`,
      );
      if (this._cb.onDismissQueuedTriage) {
        acts.append(mkAct('fw-btn', 'Dismiss', 'outboxAction', 'dismiss', u.clientOpId, () => this._cb.onDismissQueuedTriage?.(u.clientOpId)));
      }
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
      (externalBinding || isFlywheelExternalExecutorInData(retry.executor, this._data))
    ) {
      return false;
    }
    return true;
  }

  private _buildConflictNodes(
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
        b.addEventListener('click', () => this._cb.onResolveTriageConflict?.(oc, res));
        out.push(b);
      };
      if (this._cb.onResolveTriageConflict) {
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
    const canQueueRetry = this._canQueueTriageRetry(c.retry, isExt);
    const retryBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Confirm latest');
    retryBtn.dataset[attr] = 'confirm-conflict';
    retryBtn.disabled = !this._cb.onTriage || (this._offline && !canQueueRetry);
    setOfflineHint(retryBtn, this._offline, canQueueRetry);
    retryBtn.addEventListener('click', () => {
      this._cb.onTriage?.({ ...c.retry, expectedRevision: c.currentRevision });
    });
    return [msg, retryBtn];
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
    const isExt = Boolean(
      direct &&
        (isFlywheelExternalExecutorInData(it.executor_id, this._data) ||
          (this._triageDetail?.bindingId === direct.bindingId &&
            (this._triageDetail.externalExecutor ||
              isFlywheelExternalExecutorInData(this._triageDetail.executorName, this._data)))),
    );
    ref.conflictBar.replaceChildren(
      ...this._buildConflictNodes(doc, 'attentionAction', outboxC, direct, isExt, 'Needs review · '),
    );
  }

  private _renderSourcesBand(doc: Document, stack: FlywheelStackModel): void {
    const summaryParts = [
      plural(stack.enabledSourceCount, 'source'),
      plural(stack.enabledExecutorCount, 'executor'),
    ];
    if (stack.disabledCount > 0) summaryParts.push(`${stack.disabledCount} disabled`);
    if (this._source !== 'all' || this._executor !== 'all') summaryParts.push('filtered');
    setText(this._sourcesSummary!, summaryParts.join(' · '));
    this._sourcesToggle!.setAttribute('aria-expanded', this._sourcesOpen ? 'true' : 'false');
    this._sourcesIcon!.setAttribute('name', this._sourcesOpen ? 'chevron-down' : 'chevron-right');
    this._sourcesBody!.hidden = !this._sourcesOpen;
    if (!this._sourcesOpen) {
      if (!this._hasActiveFilter()) {
        this._sourcesFilterBar!.hidden = true;
        syncChildren(this._sourcesFilterBar!, []);
      }
      return;
    }

    const needle = this._searchText.toLowerCase();
    const matchText = (hay: string): boolean => !needle || hay.toLowerCase().includes(needle);
    const visSources = stack.sources.filter((s) =>
      matchText(`${s.id} ${s.label} ${s.kind} ${s.triage} ${s.executor} ${s.executorLabel} ${s.stackLayer ?? ''} ${s.shadowedLayers.join(' ')}`),
    );
    const visExecs = stack.executors.filter((e) =>
      matchText(`${e.id} ${e.label} ${e.kind} ${e.stackLayer ?? ''} ${e.shadowedLayers.join(' ')}`),
    );

    const activeParts: string[] = [];
    if (this._source !== 'all') {
      const s = stack.sources.find((r) => r.filterId === this._source || r.id.toLowerCase() === this._source);
      activeParts.push(`Source: ${s?.label ?? this._source}`);
    }
    if (this._executor !== 'all') {
      const e = stack.executors.find((r) => r.id.toLowerCase() === this._executor);
      activeParts.push(`Executor: ${e?.label ?? this._executor}`);
    }
    if (this._searchText) activeParts.push(`Search: "${this._searchText}"`);
    const hasFilter = activeParts.length > 0;
    const isEmpty = visSources.length === 0 && visExecs.length === 0;
    const showFilterBar = hasFilter && !isEmpty;
    this._sourcesFilterBar!.hidden = !showFilterBar;
    if (showFilterBar) {
      setText(this._sourcesFilterText!, activeParts.join(' · '));
      syncChildren(this._sourcesFilterBar!, [
        this._sourcesFilterText!,
        this._ensureClearFilterActions(doc, 'sources'),
      ]);
    } else {
      syncChildren(this._sourcesFilterBar!, []);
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
      const ref = ensureRow(this._sourceRefs, key, (fid) =>
        this._cb.onSelectSource?.(toggleFlywheelFacet(this._source, fid)),
      );
      ref.filterId = s.filterId;
      const active = this._source !== 'all' && (this._source === s.filterId || this._source === key);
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
    for (const k of [...this._sourceRefs.keys()]) {
      if (!seenSrc.has(k)) this._sourceRefs.delete(k);
    }
    syncChildren(this._sourcesList!, srcNodes);
    this._sourcesGroup!.hidden = srcNodes.length === 0;

    const execNodes: HTMLElement[] = [];
    const seenExec = new Set<string>();
    for (const ex of visExecs) {
      const key = ex.id.toLowerCase();
      seenExec.add(key);
      const ref = ensureRow(this._executorRefs, key, (fid) =>
        this._cb.onSelectExecutor?.(toggleFlywheelFacet(this._executor, fid)),
      );
      ref.filterId = key;
      const active = this._executor !== 'all' && this._executor === key;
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
    for (const k of [...this._executorRefs.keys()]) {
      if (!seenExec.has(k)) this._executorRefs.delete(k);
    }
    syncChildren(this._executorsList!, execNodes);
    this._executorsGroup!.hidden = execNodes.length === 0;

    if (isEmpty) {
      defineStateCard();
      const sc = this._sourcesEmptyCard ?? (this._sourcesEmptyCard = doc.createElement('imp-state-card'));
      const filtered = this._hasActiveFilter();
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
        const acts = this._ensureClearFilterActions(doc, 'sources');
        if (acts.parentElement !== sc) sc.append(acts);
      } else if (this._sourcesEmptyActions?.parentElement === sc) {
        this._sourcesEmptyActions.remove();
      }
      this._sourcesEmpty!.hidden = false;
      syncChildren(this._sourcesEmpty!, [sc]);
    } else {
      this._sourcesEmpty!.hidden = true;
      syncChildren(this._sourcesEmpty!, []);
    }
  }

  private _renderAutoFixing(doc: Document, d: FlywheelDashboardData, stack: FlywheelStackModel): void {
    const allItems = d.auto_fixing ?? [];
    const total = Math.max(allItems.length, intCount(d.auto_fixing_total));
    if (allItems.length === 0) {
      this._autoFixCard!.hidden = true;
      syncChildren(this._autoFixList!, []);
      this._autoFixRefs.clear();
      return;
    }
    const needle = this._searchText.toLowerCase();
    const items = needle
      ? allItems.filter((af) =>
          `${af.subject} ${af.title} ${af.task_id ?? ''} ${af.source_id ?? ''} ${af.change_ref ?? ''}`
            .toLowerCase()
            .includes(needle),
        )
      : allItems;
    this._autoFixCard!.hidden = false;
    const expanded = this._autoFixOpen ?? (!this._mobileLayout && allItems.length <= 2);
    setText(
      this._autoFixLabel!,
      this._mobileLayout
        ? `Auto-fixing ${plural(total, 'item')}`
        : needle
          ? `Auto-Fixing (${items.length} of ${total})`
          : `Auto-Fixing (${total})`,
    );
    this._autoFixToggle!.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    this._autoFixIcon!.setAttribute('name', expanded ? 'chevron-down' : 'chevron-right');
    this._autoFixList!.hidden = !expanded;
    if (!expanded) return;

    const diffAvail = isDiffViewAvailable(doc) && Boolean(this._cb.onNavigate);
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
          this._cb.onNavigate?.(`/?${qs.toString()}`);
        });
        taskBtn.addEventListener('click', () => {
          if (created.taskId) this._openTask(created.taskId, taskBtn);
        });
        actions.append(changeBtn, taskBtn);
        row.append(title, meta, actions);
        row.addEventListener('click', (ev) => {
          const t = ev.target instanceof Element ? ev.target : null;
          if (t?.closest('button, a')) return;
          if (created.taskId) this._openTask(created.taskId, row);
        });
        this._autoFixRefs.set(af.subject, created);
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
        ref.taskId && this._drawerTarget?.kind === 'task' && this._drawerTarget.id === ref.taskId
          ? 'true'
          : null,
      );
      ref.taskBtn.hidden = !ref.taskId;
      ref.actions.hidden = !ref.taskId && !showChangeBtn;
      nodes.push(ref.row);
    }
    for (const k of [...this._autoFixRefs.keys()]) {
      if (!seen.has(k)) this._autoFixRefs.delete(k);
    }
    if (nodes.length === 0 && needle) {
      nodes.push(el(doc, 'div', 'fw-empty-line', `No auto-fixing items match "${this._searchText}".`));
    }
    syncChildren(this._autoFixList!, nodes);
  }

  private _renderPopover(): void {
    const kind = this._popKind;
    const body = this._popBody;
    if (!kind || !body) return;
    const doc = this.ownerDocument;
    const d = this._data;
    if (this._pop) setData(this._pop, 'popKind', kind.type);

    const mkHead = (title: string): HTMLElement => {
      this._pop?.setAttribute('aria-label', title);
      const h = el(doc, 'div', 'fw-pop-head');
      h.append(el(doc, 'span', 'fw-pop-title', title));
      const close = el(doc, 'button', 'fw-icon-btn');
      close.setAttribute('aria-label', 'Close popover');
      close.append(iconEl(doc, 'x'));
      close.addEventListener('click', () => this._hidePopover());
      h.append(close);
      return h;
    };

    if (kind.type === 'kpi' && d) {
      const info = buildKpiExplainContent(d, kind.id);
      const list = this._kvList(doc, info.rows.map((r) => [r.label, r.value]));
      const foot = el(doc, 'div', 'fw-pop-foot');
      foot.append(el(doc, 'span', 'fw-pop-scope', info.scope));
      const pinBtn = el(doc, 'button', 'fw-btn', 'Open in drawer');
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
      const active = doc.activeElement;
      if (active instanceof HTMLInputElement && body.contains(active) && active.dataset['fwSearch'] === 'true') {
        return;
      }
      this._withFacetFocus(doc, body, () =>
        body.replaceChildren(mkHead('Filters'), ...this._buildFiltersNodes(doc, d)),
      );
      return;
    }

    if (kind.type === 'resolved') {
      body.replaceChildren(mkHead('Snoozed & Dismissed Triage'), ...this._buildResolvedNodes(doc));
    }
  }

  private _buildFiltersNodes(doc: Document, d: FlywheelDashboardData | null): HTMLElement[] {
    const parts: HTMLElement[] = [];
    const inp = el(doc, 'input', 'fw-search');
    inp.type = 'search';
    inp.dataset['fwSearch'] = 'true';
    inp.placeholder = 'Filter triage, sources, fixes…';
    inp.maxLength = 160;
    inp.value = this._searchText;
    inp.setAttribute('aria-label', 'Filter Flywheel');
    inp.addEventListener('input', () => {
      this._searchText = inp.value.trim();
      this._render();
    });
    let composing = false;
    inp.addEventListener('compositionstart', () => { composing = true; });
    inp.addEventListener('compositionend', () => { composing = false; });
    inp.addEventListener('keydown', (ev) => {
      if (isPlainEscape(ev, composing) && (inp.value.length > 0 || this._hasActiveFilter())) {
        ev.preventDefault();
        ev.stopPropagation();
        inp.value = '';
        this._applySearchFilter('');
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
      mkFacetGroup('executor', 'Executor', stack?.executors ?? [], this._executor, (id) => this._cb.onSelectExecutor?.(id)),
      mkFacetGroup(
        'source',
        'Source',
        (stack?.sources ?? []).map((s) => ({ id: s.filterId, label: s.label })),
        this._source,
        (id) => this._cb.onSelectSource?.(id),
      ),
    );
    if (this._executor !== 'all' || this._source !== 'all') {
      const foot = el(doc, 'div', 'fw-pop-foot');
      const reset = el(doc, 'button', 'fw-btn', 'Reset filters');
      reset.dataset['action'] = 'reset-filters';
      reset.dataset['facetSlot'] = 'facet:reset';
      reset.addEventListener('click', () => this._cb.onResetFilters?.());
      foot.append(reset);
      parts.push(foot);
    }
    return parts;
  }

  private _withFacetFocus(doc: Document, body: HTMLElement, update: () => void): void {
    const active = doc.activeElement;
    const slot =
      active instanceof HTMLElement && body.contains(active) ? (active.dataset['facetSlot'] ?? null) : null;
    update();
    if (!slot || (doc.activeElement === active && active?.isConnected)) return;
    const btns = [...body.querySelectorAll<HTMLButtonElement>('button[data-facet-slot]')];
    const next = btns.find((b) => b.dataset['facetSlot'] === slot) ?? btns[0];
    next?.focus({ preventScroll: true });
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
        btn.dataset['triageAction'] = 'reopen';
        btn.disabled = !this._cb.onTriage || (this._offline && !canQueue) || busy;
        setOfflineHint(btn, this._offline, canQueue);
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
    const auxKey = `aux:${aux}`;
    this._drawerRenderKey = auxKey;
    if (aux === 'filters' && prevKey === auxKey) {
      const active = doc.activeElement;
      if (active instanceof HTMLInputElement && body.contains(active) && active.dataset['fwSearch'] === 'true') {
        return;
      }
    }
    if (prevKey === '') this._drawerStable?.reset();
    this._withFacetFocus(doc, body, () => {
      this._drawerStable?.commit({ key: auxKey, token: String(this._cbGen) }, (t) => {
        if (aux === 'filters') {
          this._setDrawerHeader('Filters');
          t.replaceChildren(...this._buildFiltersNodes(doc, d));
          return;
        }
        this._setDrawerHeader('Snoozed & Dismissed');
        t.replaceChildren(...this._buildResolvedNodes(doc));
        return (this._resolvedTriage ?? []).map((r) => `${r.binding_id}:${r.revision_fingerprint ?? ''}`).join('|');
      });
    });
  }

  private _kvList(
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

  private _mountDetailHost(host: HTMLElement): void {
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
      if (drawer.open) this._withDrawerSync(() => drawer.close('programmatic', undefined, { restoreFocus: false }));
      if (!sheet) return;
      this._mountDetailHost(sheet);
      const hasAux = this._mobileAuxSheet !== null;
      const hasDetail = !hasAux && this._drawerTarget !== null && this._data !== null;
      if (hasAux || hasDetail) {
        setData(sheet, 'drawerKind', hasDetail ? this._drawerTarget!.kind : null);
        setData(sheet, 'drawerFocus', hasDetail ? serializeFlywheelDrawerTarget(this._drawerTarget) : null);
        setData(sheet, 'sheetAux', hasAux ? this._mobileAuxSheet : null);
        if (!sheet.open) {
          this._withDrawerSync(() => {
            sheet.snapTo(FLYWHEEL_MOBILE_SHEET_DETENTS[0]!);
            sheet.show();
          });
        }
      } else {
        delete sheet.dataset['drawerKind'];
        delete sheet.dataset['drawerFocus'];
        delete sheet.dataset['sheetAux'];
        this._drawerStable?.reset();
        if (sheet.open) this._withDrawerSync(() => sheet.close('programmatic'));
      }
      this._syncPopoverExpanded();
      return;
    }

    if (sheet) {
      delete sheet.dataset['drawerKind'];
      delete sheet.dataset['drawerFocus'];
      delete sheet.dataset['sheetAux'];
      if (sheet.open) this._withDrawerSync(() => sheet.close('programmatic'));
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
    setData(drawer, 'drawerKind', open ? this._drawerTarget!.kind : null);
    setData(drawer, 'drawerFocus', open ? serializeFlywheelDrawerTarget(this._drawerTarget) : null);
    if (open) {
      if (!drawer.open) this._withDrawerSync(() => drawer.show());
    } else {
      this._drawerStable?.reset();
      if (drawer.open) this._withDrawerSync(() => drawer.close('programmatic', undefined, { restoreFocus: false }));
    }
  }

  private _setDrawerHeader(title: string): void {
    const host = this._mobileLayout ? this._sheet : this._drawer;
    if (host && host.title !== title) host.title = title;
  }

  private _renderDrawer(doc: Document, d: FlywheelDashboardData, immediate = false): void {
    this._syncDrawerChrome();
    if (this._mobileLayout && this._mobileAuxSheet !== null) {
      this._renderAuxSheet();
      return;
    }
    const target = this._drawerTarget;
    const body = this._drawerBody;
    if (!target || !body) return;

    // Preserve active typing or open select inside a drawer/sheet across background SSE refreshes.
    const ser = serializeFlywheelDrawerTarget(target);
    const mode = this._mobileLayout ? 'm' : 'd';
    const focusKey = `${mode}:${this._offline ? 'off' : 'on'}:${ser}`;
    const activeEl = doc.activeElement;
    if (
      this._drawerRenderKey === focusKey &&
      ((activeEl instanceof HTMLElement &&
        body.contains(activeEl) &&
        (activeEl.tagName === 'INPUT' || activeEl.tagName === 'TEXTAREA' || activeEl.tagName === 'SELECT')) ||
        body.querySelector('imp-select[open]') !== null)
    ) {
      return;
    }
    if (this._drawerRenderKey === '') this._drawerStable?.reset();
    this._drawerRenderKey = focusKey;

    if (target.kind === 'suite' && this._suiteTab === null) {
      const suite = this._health?.suites.find((s) => s.suite_id === target.id);
      if (suite) this._suiteTab = defaultSuiteDrawerTab(suite);
    }
    const key = `${mode}:${ser}${target.kind === 'suite' ? `:${this._suiteTab}` : ''}`;
    this._drawerStable?.commit(
      { key, token: String(this._cbGen), immediate },
      (t) => {
        switch (target.kind) {
          case 'suite':
            return this._renderSuiteDrawer(doc, d, target.id, t);
          case 'task':
            return this._renderTaskDrawer(doc, d, target.id, t);
          case 'triage':
            return this._renderTriageDrawer(doc, d, target.id, t);
          case 'kpi':
            return this._renderKpiDrawer(doc, d, target.id, t);
        }
      },
    );
  }

  private _renderSuiteDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    suiteId: string,
    body: HTMLElement,
  ): string | void {
    const h = this._health;
    if (!h) {
      this._setDrawerHeader(suiteId);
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
      this._setDrawerHeader(suiteId);
      body.replaceChildren(el(doc, 'div', 'fw-empty-line', `Suite "${suiteId}" was not found.`));
      return;
    }
    const desc = describeHealthSuite(suite);
    this._setDrawerHeader(desc.title);
    const promotedRev =
      h.live_promoted_rev ??
      h.current_promoted_rev ??
      d.summary.live_promoted_rev ??
      d.lane_health?.promote_lane?.live_promoted_rev ??
      null;
    const archiveKey = `drawer_archive:${suite.suite_id}`;
    const tab = (this._suiteTab ??= defaultSuiteDrawerTab(suite));
    renderSuiteDrawerContent({
      doc,
      body,
      suite,
      tab,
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
        this._renderDrawer(doc, this._data ?? d, true);
      },
      onToggleBaseline: () => {
        this._suiteBaselineOpen = !this._suiteBaselineOpen;
        this._renderDrawer(doc, this._data ?? d, true);
      },
      onShowMoreFindings: () => {
        this._suiteFindingsPage += 1;
        this._renderDrawer(doc, this._data ?? d, true);
      },
      onToggleRunError: (tsMs) => {
        this._suiteExpandedRunTs = this._suiteExpandedRunTs === tsMs ? null : tsMs;
        this._renderDrawer(doc, this._data ?? d, true);
      },
      onRunHealth: this._cb.onRunHealth ?? null,
      onLoadFullHealth: this._cb.onLoadFullHealth ?? null,
      onTriageFinding: this._cb.onTriageFinding
        ? (req) =>
            this._cb.onTriageFinding?.(
              req.action === 'defer'
                ? { ...req, untilMs: (this._health?.now_ms ?? this._data?.now_ms ?? d.now_ms) + 7 * DAY_MS }
                : req,
            )
        : null,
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
    const rr = suite.ratchet_resolution;
    return [
      suite.snapshot_version ?? '',
      h.detail_full ? 1 : 0,
      rr?.binding_id ?? '',
      rr?.expected_revision ?? '',
      this._dagPreview?.taskIds.join(',') ?? '',
      this._suiteTab === 'runs' ? suite.history.map((r) => r.ts_ms).join(',') : '',
      ...suite.open_violations.map(
        (v) => `${v.fingerprint}:${v.resolution?.binding_id ?? ''}:${v.resolution?.expected_revision ?? ''}`,
      ),
    ].join('|');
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
    this._setDrawerHeader(title);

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
    if (isParked && this._cb.onControl) {
      const busy = this._busyKey === `control:unpark_task:${taskId}`;
      const ub = el(doc, 'button', 'fw-btn fw-btn-primary', busy ? 'Unparking…' : 'Unpark & Retry');
      ub.dataset['taskAction'] = 'unpark_task';
      ub.disabled = this._offline || busy;
      setOfflineHint(ub, this._offline);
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
    openBtn.dataset['taskAction'] = 'open_tasks';
    openBtn.addEventListener('click', () => this._cb.onNavigate?.(tasksUrl));
    acts.append(openBtn);
    if (diffUrl) {
      const dBtn = el(doc, 'button', 'fw-btn', 'Open Diff');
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

    const unblocksN = Math.max(
      intCount(td?.unblocksCount),
      intCount(qItem?.blocks_count),
      intCount(parked?.blocks_count),
      intCount(att?.blocks_count),
      td?.unblocks.length ?? 0,
    );
    const kv = this._kvList(doc, [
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
        if (this._cb.onPreviewDagSync) {
          const syncBtn = el(doc, 'button', 'fw-btn', 'Sync DAG Edges');
          syncBtn.dataset['taskAction'] = 'sync_dag_edges';
          syncBtn.disabled = this._offline || this._busyKey === 'control:sync_dag_edges';
          setOfflineHint(syncBtn, this._offline);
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

  private _renderTriageDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    bindingId: string,
    body: HTMLElement,
  ): string {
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
    this._setDrawerHeader(title);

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
    const stack = projectFlywheelStackModel(d);
    const enabledExecutors = stack.executors.filter((ex) => ex.enabled);
    const rawSourceId = td?.sourceName ?? att?.source_id ?? resolved?.source_name ?? null;
    const suiteId = td?.suiteId ?? suiteMatch?.suiteId ?? att?.suite_id ?? null;
    const srcRow = findStackSource(stack, rawSourceId, Boolean(suiteId));
    const configuredExec = td?.executorName ?? att?.executor_id ?? srcRow?.executor ?? '';
    const defaultExec = this._triageDraftExecutor !== null ? this._triageDraftExecutor : configuredExec;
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
      this._queuedTriage.find((e) => e.bindingId === bindingId && e.status === 'conflict') ?? null;
    const conflict = this._triageConflict?.bindingId === bindingId ? this._triageConflict : null;
    if (outboxConflict || conflict) {
      const cbar = el(doc, 'div', 'fw-conflict-bar');
      cbar.append(...this._buildConflictNodes(doc, 'triageAction', outboxConflict, conflict, isExternalBinding));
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
      const canQueueReject = canQueue && !isExternalBinding;
      const canReject = Boolean(this._cb.onTriage) && (!this._offline || canQueueReject) && !busy;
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
          if (Number.isInteger(parsed)) this._triageDraftPriority = parsed;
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
          (v) => { this._triageDraftExecutor = v; },
          !canAccept,
        );
      }
      addSel(
        'reason',
        'Dismiss reason',
        FLYWHEEL_DISMISS_REASONS.map((rr) => ({ value: rr.id, label: rr.label })),
        this._triageDraftReason,
        (v) => { if (v) this._triageDraftReason = v; },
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
      setOfflineHint(acceptBtn, this._offline);
      acceptBtn.addEventListener('click', (ev) => {
        const chosenExec =
          this._triageDraftExecutor !== null ? this._triageDraftExecutor : (td?.executorName ?? '');
        const isExt =
          td?.externalExecutor === true || isFlywheelExternalExecutorInData(chosenExec, d);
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
      snoozeBtn.dataset['triageAction'] = 'defer';
      snoozeBtn.disabled = !canTwoWay;
      setOfflineHint(snoozeBtn, this._offline, canQueue);
      snoozeBtn.addEventListener('click', () => {
        this._cb.onTriage?.({
          bindingId,
          action: 'defer',
          expectedRevision: rev,
          untilMs: (this._data?.now_ms ?? d.now_ms) + snoozeMs,
        });
      });

      const dismissBtn = el(doc, 'button', 'fw-btn', 'Dismiss');
      dismissBtn.dataset['triageAction'] = 'reject';
      dismissBtn.disabled = !canReject;
      setOfflineHint(dismissBtn, this._offline, canQueueReject);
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
      reopenBtn.dataset['triageAction'] = 'reopen';
      reopenBtn.disabled = !canTwoWay;
      setOfflineHint(reopenBtn, this._offline, canQueue);
      reopenBtn.addEventListener('click', () => {
        this._cb.onTriage?.({ bindingId, action: 'reopen', expectedRevision: rev });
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
          b.addEventListener('click', () => this.openDrawer({ kind: 'task', id: tr }, b));
          chips.append(b);
        }
        sec.append(chips);
      }
      parts.push(sec);
    }

    const reason = td?.decisionReason || resolved?.reason;
    parts.push(
      this._kvList(doc, [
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
      queuedEntry?.clientOpId ?? '',
      outboxConflict?.clientOpId ?? '',
      outboxConflict?.currentRevision ?? '',
      conflict
        ? `${conflict.currentRevision}:${conflict.retry.action}:${conflict.retry.priority ?? ''}:${conflict.retry.executor ?? ''}:${conflict.retry.reason ?? ''}`
        : '',
    ].join('|');
  }

  private _renderKpiDrawer(
    doc: Document,
    d: FlywheelDashboardData,
    kpiId: FlywheelKpiExplainId,
    body: HTMLElement,
  ): void {
    const info = buildKpiExplainContent(d, kpiId);
    this._setDrawerHeader(info.title);
    const list = this._kvList(doc, info.rows.map((r) => [r.label, r.value]));
    const parts: HTMLElement[] = [
      el(doc, 'div', 'fw-pop-headline', info.headline),
      el(doc, 'p', 'fw-pop-def', info.definition),
      list,
      el(doc, 'div', 'fw-pop-scope', info.scope),
    ];
    if (this._cb.onNavigate && isTasksViewAvailable(doc)) {
      const acts = el(doc, 'div', 'fw-drawer-actions');
      const pipeBtn = el(doc, 'button', 'fw-btn fw-btn-primary', 'Open in Tasks Pipeline');
      pipeBtn.dataset['kpiAction'] = 'open-pipeline';
      pipeBtn.addEventListener('click', () => this._openPipeline('lane:promote'));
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
