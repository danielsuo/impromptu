// Lazy-loaded Tasks-owned Pipeline tab (`/?view=tasks&tab=pipeline`, `specs/tasks.md`).
// Renders 5 interlocking RTL-aware stage chevrons with problem-only semantic health,
// 1:1 aligned engine lanes (Breaker, Workers, Submit + folded batch history & lane:train alias,
// Promote + reason-confirmed culprit override, Cycle) with always-visible inline action buttons,
// Pipeline Items (opening tasks.detail at ?task=<id>), and 6h|24h|4d|7d Trends & Dwell.
// Zero cross-plugin imports: depends only on @imp/core/*, @imp/components/*, and packages/tasks/ui/*.

import { attachRovingFocus } from '@imp/core/focus';
import { formatDuration, formatNumber } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import type { CommitBadge, JsonValue, OutboxEntry, PendingStatus } from '@imp/core/state';
import type { ImpBadge } from '@imp/components/badge';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import type { IconName } from '@imp/components/icon';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  isSearchTagBody,
  sanitizeNodeSearchTag,
} from '@imp/components/omnibox_helpers';
import { type ImpPlot, type PlotMark, type PlotTone, definePlot } from '@imp/components/plot';
import { type ImpSection, defineSection } from '@imp/components/section';
import type { ImpSelect } from '@imp/components/select';
import '@imp/components/sheet';
import type { ImpSheet } from '@imp/components/sheet';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { createWorkingToasts } from '@imp/components/toast';

import {
  ACTION_TASK_CREATE,
  ACTION_TASK_DECIDE,
  ACTION_TASK_UPDATE,
  ATTENTION_BUCKET_META,
  ATTENTION_REASONS,
  TASK_SEARCH_TAGS,
  TaskApiError,
  type TasksCacheScope,
  type TasksDirectStoreConfig,
  type TasksOfflineCacheLike,
  type TasksOutboxState,
  type TasksSummarySnapshot,
  applyTasksOutboxOverlay,
  buildTaskSearchItems,
  buildTasksListUrl,
  buildTasksPipelineUrl,
  buildTasksSummaryUrl,
  collectTaskSearchTags,
  createBadgeEl,
  createCommitBadgeEl,
  createSkeletonGate,
  ensureTasksComponents,
  fillSkeletonSlot,
  filterNeedsYou,
  formatTaskCompactDuration,
  getTasksCacheEpoch,
  getTasksPage,
  isTaskNetworkError,
  isTasksSyncOffline,
  mkTaskEl as mkEl,
  normalizeWorkHoldState,
  outboxStatusBadge,
  parseExternalHold,
  parseStageCounts,
  parseTaskFilterTokens,
  parseTaskRow,
  parseTasksListResponse,
  parseTasksSummaryPayload,
  parseWorkHoldCounts,
  peekTasksOutbox,
  peekTasksPage,
  priorityTone,
  putTasksPage,
  requestTaskJson,
  resolveTasksDirectStoreActive,
  setTaskInlineMarkdown,
  singleFlightTasksGet,
  stripAgentPrincipal,
  tasksPipelineCacheKey,
  tasksPipelineScopeKey,
  tasksSummaryCacheKey,
} from './index.js';
import {
  type ExternalHold,
  type NeedsYouBuckets,
  type NeedsYouEntry,
  PIPELINE_STAGE_IDS,
  PIPELINE_WINDOWS,
  type StageCounts,
  TASKS_PIPELINE_CONTROL_PATH,
  type TaskRow,
  type TasksDegradedStore,
  type TasksListResponse,
  type TasksPipelineStageId,
  type TasksPipelineWindow,
  type WorkHoldCounts,
  type WorkHoldState,
  buildTasksMutationUrl,
  formatLeafCountsSummary,
  isPipelineDrawerFocus,
  normalizePipelineStageParam,
  normalizePipelineWindow,
  reconcileTaskElements as syncKids,
  renderLeafCountsSummary,
} from './tasks_model.js';

export type PipelineActiveLaneId = 'breaker' | 'workers' | 'submit' | 'promote';
export type PipelineLaneId = PipelineActiveLaneId | 'train';
export type PipelineKpiId = TasksPipelineStageId | 'cycle';
export type PipelineTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
export type PipelineStageTone = 'neutral' | 'warn' | 'danger';
export type PipelineItemsTabId = 'all' | TasksPipelineStageId;
export type PipelineSectionId = '' | 'items' | 'trends';

export interface PipelineItemBadge {
  readonly label: string;
  readonly tone: PipelineTone;
}

export interface PipelineItemsTabProjection {
  readonly id: PipelineItemsTabId;
  readonly label: string;
  readonly shortLabel: string;
  readonly count: number;
}

export interface PipelineItemsProjection {
  readonly activeTab: PipelineItemsTabId;
  readonly heading: string;
  readonly displayCount: number;
  readonly note: string;
  readonly rows: readonly PipelineItemRow[];
  readonly tabs: readonly PipelineItemsTabProjection[];
  readonly inBatchIds: ReadonlySet<string>;
}
export type PipelineControlAction =
  | 'pause_dispatch'
  | 'resume_dispatch'
  | 'reset_breaker'
  | 'unpark_task'
  | 'repark_task'
  | 'unpark_all'
  | 'pause_train'
  | 'resume_train'
  | 'kick_train';
export type PipelineLaneCmd =
  | 'pause_dispatch'
  | 'resume_dispatch'
  | 'reset_breaker'
  | 'unpark_parked'
  | 'open_agents'
  | 'kick_submit'
  | 'pause_submit'
  | 'resume_submit'
  | 'kick_promote'
  | 'pause_promote'
  | 'resume_promote'
  | 'override_promote';

export type PipelineDrawerTarget =
  | {
      readonly kind: 'lane';
      readonly id: PipelineActiveLaneId;
      readonly batchId?: string | null;
      readonly section?: 'batches';
    }
  | { readonly kind: 'kpi'; readonly id: PipelineKpiId };

export interface PipelineCapabilities {
  readonly dispatch_control: boolean;
  readonly train_control: boolean;
  readonly swarm_enabled: boolean;
  readonly flywheel_enabled: boolean;
  readonly flywheel_running: boolean;
}

export interface PipelineParkedItem {
  readonly task_id: string;
  readonly title: string;
  readonly priority: number;
  readonly parked_stage: string | null;
  readonly reason: string | null;
  readonly parked_at_ms: number | null;
  readonly blocks_count: number;
}

export interface PipelineBatchSummary {
  readonly batch_id: string;
  readonly phase: string;
  readonly tier: string | null;
  readonly task_ids: readonly string[];
  readonly count: number;
}

export interface PipelineSubmitLane {
  readonly configured: boolean;
  readonly controls_enabled: boolean;
  readonly state: string;
  readonly paused: boolean;
  readonly pause_reason: string | null;
  readonly paused_by: string | null;
  readonly queued: number;
  readonly in_batch: number;
  readonly waiting_batch: number;
  readonly active: number;
  readonly active_prep: Readonly<Record<string, unknown>> | null;
  readonly baseline_red: unknown;
  readonly backoff_until_ms: number | null;
  readonly consecutive_errors: number;
  readonly last_error: string | null;
  readonly batches: readonly PipelineBatchSummary[];
}

export interface PipelinePromoteLane {
  readonly configured: boolean;
  readonly controls_enabled: boolean;
  readonly state: string;
  readonly paused: boolean;
  readonly pause_reason: string | null;
  readonly paused_by: string | null;
  readonly promoting: number;
  readonly promoting_targets: readonly unknown[];
  readonly target_tip: number | null;
  readonly live_promoted_rev: number | null;
  readonly last_promoted_binary_rev: number | null;
  readonly blocked_culprit_rev: number | null;
  readonly last_error: string | null;
}

export interface PipelineMergeTrainMetrics {
  readonly window: string;
  readonly batches_assembled: number;
  readonly batches_submitted: number;
  readonly batches_promoted: number;
  readonly pass_pct: number | null;
  readonly tasks_peeled: number;
  readonly last_batch_id: string | null;
  readonly last_prep_ms: number | null;
  readonly last_verify_ms: number | null;
  readonly last_submit_ms: number | null;
  readonly last_promote_ms: number | null;
}

export interface PipelineBreakerState {
  readonly configured: boolean;
  readonly state: string;
  readonly label: string;
  readonly parked_count: number;
  readonly parked_items: readonly PipelineParkedItem[];
  readonly stopped_count: number;
  readonly circuit_open: boolean;
  readonly external_pause_active: boolean;
}

export interface PipelineStageEntry {
  readonly id: string;
  readonly label: string;
  readonly count: number;
  readonly sample_count: number;
  readonly median_dwell_ms: number | null;
  readonly p90_dwell_ms: number | null;
  readonly oldest_age_ms: number | null;
  readonly oldest_item_id: string | null;
}

export interface PipelineItemRow {
  readonly id: string;
  readonly title: string;
  readonly owner: string | null;
  readonly executor: string;
  readonly executor_label: string;
  readonly source: string;
  readonly source_label: string;
  readonly stage: string;
  readonly stage_label: string;
  readonly status: string;
  readonly priority: number;
  readonly age_ms: number;
  readonly landed_ms: number | null;
  readonly queued_bucket: string | null;
  readonly dispatch_parked: boolean;
  readonly conflict_peeled: boolean;
  readonly blocks_count: number;
  readonly change_ref: string | null;
  readonly blocker_category: string | null;
  readonly blocker_summary: string | null;
  readonly block_category?: WorkHoldState | null;
  readonly external_hold?: ExternalHold | null;
  readonly tags: readonly string[];
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
  readonly optimistic?: boolean;
}

export interface PipelinePressureBucket {
  readonly ts_ms: number;
  readonly label: string;
  readonly total: number;
  readonly by_stage: Readonly<Record<string, number>>;
}

export interface PipelineThroughputBucket {
  readonly ts_ms: number;
  readonly label: string;
  readonly partial: boolean;
  readonly total: number;
  readonly rate_per_hr: number;
  readonly rolling_avg_per_hr: number;
}

export interface PipelineFacetEntry {
  readonly id: string;
  readonly label: string;
  readonly active_count: number;
  readonly landed_count: number;
  readonly stale: boolean;
}

export interface PipelineSummary {
  readonly active_wip: number;
  readonly queued: number;
  readonly ready: number;
  readonly dag_waiting: number;
  readonly attention_blocked: number;
  readonly stopped: number;
  readonly oldest_ready_age_ms: number | null;
  readonly working: number;
  readonly in_review: number;
  readonly in_flight: number;
  readonly workers_active: number | null;
  readonly workers_max: number | null;
  readonly reviewers_active: number | null;
  readonly approved: number;
  readonly approved_in_batch: number;
  readonly approved_waiting_batch: number;
  readonly submitted: number;
  readonly promoting_target_tip: number | null;
  readonly live_promoted_rev: number | null;
  readonly landed_in_window: number;
  readonly landed_today: number;
  readonly landed_last_1h: number;
  readonly closed_no_change_in_window: number;
  readonly changes_per_hr: number | null;
  readonly rolling_changes_per_hr: number | null;
  readonly bottleneck_stage: string | null;
  readonly bottleneck_reason: string | null;
  readonly cycle_sample_count: number;
  readonly median_cycle_ms: number | null;
  readonly p90_cycle_ms: number | null;
}

export interface TasksPipelineData {
  readonly window: TasksPipelineWindow;
  readonly source: string;
  readonly executor: string;
  readonly now_ms: number;
  readonly warming: boolean;
  readonly truncated: boolean;
  readonly control_endpoint: string;
  readonly capabilities: PipelineCapabilities;
  readonly summary: PipelineSummary;
  readonly stage_counts?: StageCounts | null;
  readonly hold_counts?: WorkHoldCounts | null;
  readonly todo_ready_count?: number | null;
  readonly superseded_count?: number | null;
  readonly stages: readonly PipelineStageEntry[];
  readonly lane_health: {
    readonly circuit_breaker: PipelineBreakerState | null;
    readonly submit_lane: PipelineSubmitLane | null;
    readonly promote_lane: PipelinePromoteLane | null;
    readonly merge_train: PipelineMergeTrainMetrics | null;
  };
  readonly items: readonly PipelineItemRow[];
  readonly items_total: number;
  readonly items_truncated: boolean;
  readonly sources: readonly PipelineFacetEntry[];
  readonly executors: readonly PipelineFacetEntry[];
  readonly pressure_buckets: readonly PipelinePressureBucket[];
  readonly throughput_buckets: readonly PipelineThroughputBucket[];
}

export interface PipelineStageCardModel {
  readonly id: TasksPipelineStageId;
  readonly label: string;
  readonly shortLabel: string;
  readonly count: number;
  readonly state: 'active' | 'idle';
  readonly tone: PipelineStageTone;
  readonly flagLabel: string | null;
  readonly healthDetail: string | null;
  readonly sub: string;
  readonly ariaLabel: string;
}

export interface PipelineLaneDescription {
  readonly id: PipelineActiveLaneId;
  readonly label: string;
  readonly role: string;
  readonly tone: PipelineTone;
  readonly shortVal: string;
  readonly fullVal: string;
  readonly statusLabel: string;
  readonly detail: string;
  readonly configured: boolean;
}

export interface PipelineLaneActionSpec {
  readonly cmd: PipelineLaneCmd;
  readonly slot: string;
  readonly icon: IconName;
  readonly label: string;
  readonly ariaLabel: string;
  readonly title: string;
  readonly disabled: boolean;
  readonly busy: boolean;
  readonly variant: 'default' | 'primary' | 'danger';
  readonly armed?: boolean;
  readonly opensDialog?: boolean;
}

export interface PipelineRouteInput {
  readonly window: TasksPipelineWindow;
  readonly stage: TasksPipelineStageId | '';
  readonly scope: string;
  readonly status?: string;
  readonly filter?: string;
  readonly focus: string;
  readonly q: string;
  readonly task: string;
  readonly section: string;
  readonly store?: string;
}

export interface PipelineOptimisticTask {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly priority: number;
  readonly owner?: string | null;
  readonly tags?: readonly string[];
  readonly updated_at?: number;
  readonly blocked_reason?: string | null;
  readonly queued_create?: boolean;
  readonly storeId?: string;
  readonly storeLabel?: string;
  readonly isShared?: boolean;
}

export interface PipelineOptimisticInput {
  readonly tasks: readonly TaskRow[];
  readonly outbox: TasksOutboxState | null | undefined;
  readonly recentCreatedIds: ReadonlySet<string>;
  readonly pendingById: ReadonlyMap<string, unknown>;
  readonly pendingTaskPatches: ReadonlyMap<string, unknown>;
  readonly localTaskPatches: ReadonlyMap<string, { readonly row: TaskRow }>;
}

export interface TasksPipelineMountOptions {
  readonly doc: Document;
  readonly container: HTMLElement;
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly signal: AbortSignal;
  readonly getScope: () => TasksCacheScope;
  readonly getOfflineCache: () => TasksOfflineCacheLike | null;
  readonly isOffline: () => boolean;
  readonly isAuthRequired?: () => boolean;
  readonly isMobile: () => boolean;
  readonly isActive: () => boolean;
  readonly getViewer?: () => string | undefined;
  readonly getNeedsYou?: () => NeedsYouBuckets | null;
  readonly getOptimisticTasks?: () => readonly PipelineOptimisticTask[];
  readonly getOptimisticInput?: () => PipelineOptimisticInput;
  readonly getSummary?: () => TasksSummarySnapshot | null;
  readonly hasHostSummary?: () => boolean;
  readonly ensureHostSummary?: () => Promise<TasksSummarySnapshot | null> | null;
  readonly onSummary?: (summary: TasksSummarySnapshot) => boolean;
  readonly onNeedsYouData?: (parsed: TasksListResponse | null) => void;
  readonly getStateSpaces?: () => readonly unknown[] | null | undefined;
  readonly onDegradedStores?: (
    degraded: readonly TasksDegradedStore[],
    multiMod?: typeof import('./tasks_multi_space.js'),
  ) => void;
  readonly onClearFilters?: () => void;
  readonly onRevealTask?: (taskId: string) => HTMLElement | null;
  readonly onRevealProposal?: (proposalId: string) => HTMLElement | null;
  readonly onRevealPeer?: (navKey: string) => HTMLElement | null;
  readonly onNavigatePatch: (patch: Record<string, string>, replace?: boolean) => void;
  readonly onNavigateUrl: (url: string) => void;
  readonly onOpenTask: (taskId: string, navKey?: string, storeId?: string) => void;
  readonly onStateChange?: (loadState: string) => void;
  readonly onSearchInvalidate?: () => void;
  readonly directStore?: boolean | TasksDirectStoreConfig | undefined;
}

export interface PipelineNeedsYouRenderInput {
  readonly ny: NeedsYouBuckets;
  readonly viewer: string | undefined;
  readonly deferMs: number;
  readonly renderEntry: (entry: NeedsYouEntry, viewer: string | undefined) => HTMLElement;
  readonly anchorCollapse: (el: HTMLElement) => void;
  readonly onToggle: () => void;
}

export interface TasksPipelineController {
  readonly root: HTMLElement;
  syncRoute(next: PipelineRouteInput, opts?: { readonly reload?: boolean }): void;
  renderNeedsYou(input: PipelineNeedsYouRenderInput): HTMLElement | null;
  syncOverlay(): void;
  syncNeedsYou(force?: boolean): void;
  refresh(opts?: { readonly force?: boolean; readonly bypassEtag?: boolean }): Promise<void>;
  resetForScopeChange(): void;
  stepEscape(): boolean;
  revealTask(taskId: string): HTMLElement | null;
  getLoadState(): string;
  getData(): TasksPipelineData | null;
  getSearchTags(): readonly PageSearchTag[];
  getSearchItems(query: string): readonly PageSearchItem[];
  setActive(active: boolean): void;
  syncMobile(mobile: boolean): void;
  dispose(): void;
}

const F = Object.freeze;
const DASH = '\u2014';
const NOT_CFG = 'Not configured';
const MAX_SHORT_REV = 999_999;
const MAX_PIPELINE_ITEM_TAGS = 32;
const MAX_PIPELINE_SEARCH_ITEMS = 250;

export const PIPELINE_LANE_SPECS: ReadonlyArray<
  readonly [PipelineActiveLaneId, string, TasksPipelineStageId]
> = F([
  ['breaker', 'Breaker', 'queued'],
  ['workers', 'Workers', 'in_flight'],
  ['submit', 'Submit', 'approved'],
  ['promote', 'Promote', 'promoting'],
]);

export const PIPELINE_ITEM_TABS: ReadonlyArray<
  readonly [PipelineItemsTabId, string, string]
> = F([
  ['all', 'All', 'All'],
  ['queued', 'Queued', 'Queue'],
  ['in_flight', 'In Flight', 'Flight'],
  ['approved', 'Approved', 'Appr'],
  ['promoting', 'Promoting', 'Prom'],
  ['landed', 'Landed', 'Landed'],
]);

const PHASE_LABELS: Readonly<Record<TasksPipelineStageId, string>> = F({
  queued: 'Queued',
  in_flight: 'In Flight',
  approved: 'Approved',
  promoting: 'Promoting',
  landed: 'Landed',
});

export const PIPELINE_UNPARK_ALL_CONFIRM_THRESHOLD = 3;
const ITEMS_PAGE_SIZE = 12;
const QUEUE_READY_SLA_MS = 45 * 60_000;
const MERGE_TRAIN_ERROR_THRESHOLD = 3;
const FOCUS_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$/;
const LANE_ROLES: Readonly<Record<PipelineLaneId, string>> = F({
  breaker: 'Gates worker dispatch and halts after repeated failures.',
  workers: 'Runs active workers and reviewers on in-flight tasks.',
  submit: 'Batches, verifies, and lands approved changes.',
  promote: 'Canary-checks landed changes and rolls them out live.',
  train: 'Tracks batch assembly, checks, conflict peels, and promotions.',
});
const VALID_LANES = new Set<string>(Object.keys(LANE_ROLES));
const VALID_KPIS = new Set<string>([...PIPELINE_STAGE_IDS, 'cycle']);
const PIPELINE_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['task', 'goal', 'waiting']),
  prefixes: ['waiting:', 'status:', 'priority:', 'channel:'],
};
const PIPELINE_SEARCH_TAGS: readonly PageSearchTag[] = (() => {
  const seen = new Set<string>();
  const out: PageSearchTag[] = [];
  for (const t of [
    ...TASK_SEARCH_TAGS,
    F({ tag: 'stage', label: 'Pipeline stages' }),
    F({ tag: 'lane', label: 'Engine lanes' }),
    F({ tag: 'item', label: 'Pipeline items' }),
  ]) {
    const key = t.tag.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(t);
  }
  return F(out);
})();
const STAGE_SERIES: ReadonlyArray<readonly [string, string, PlotTone]> = F([
  ['queued', 'Queued', 'muted'],
  ['working', 'Working', 'accent'],
  ['in_review', 'In Review', 'info'],
  ['approved', 'Approved', 'ok'],
  ['submitted', 'Promoting', 'warn'],
]);

let componentsReady = false;
function ensurePipelineComponents(): void {
  if (componentsReady) return;
  componentsReady = true;
  ensureTasksComponents();
  definePlot();
  defineSection();
  defineStateCard();
}

const isRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const optRec = (v: unknown): Record<string, unknown> | null => (isRec(v) ? v : null);
const recOf = (v: unknown): Record<string, unknown> => optRec(v) ?? {};
const arrOf = (v: unknown): Record<string, unknown>[] => (Array.isArray(v) ? v.filter(isRec) : []);
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const intVal = (v: unknown): number => (isNum(v) && v > 0 ? Math.floor(v) : 0);
const optCount = (v: unknown): number | null => (isNum(v) && v >= 0 ? Math.floor(v) : null);
const optPosInt = (v: unknown): number | null => (isNum(v) && v > 0 ? Math.floor(v) : null);
const optMs = (v: unknown): number | null => (isNum(v) && v >= 0 ? v : null);
const optNum = (v: unknown): number | null => (isNum(v) ? v : null);
const optStr = (v: unknown): string | null =>
  typeof v === 'string' && v.trim().length > 0 ? v.trim() : null;
const plural = (n: number, word: string): string => `${n} ${n === 1 ? word : `${word}s`}`;
const fmtCnt = (v: number | null): string => (v !== null ? String(v) : DASH);
const fmtRev = (v: number | null | undefined): string => (v ? `@${v}` : DASH);
const tokenize = (q: string): string[] => q.trim().toLowerCase().split(/\s+/).filter(Boolean);
const cleanReason = (v: unknown): string | null =>
  optStr(v)?.replace(
    /\b(\d+)((?:\s+[^\s\d]+)*)\s+item\(s\)/g,
    (_, n: string, mid: string) => `${n}${mid} ${n === '1' ? 'item' : 'items'}`,
  ) ?? null;

function fmtDur(ms: number | null | undefined, compact = false): string {
  if (!isNum(ms) || ms < 0) return DASH;
  if (ms < 1_000) return '<1s';
  return formatDuration(
    compact && ms >= 6e4 ? Math.round(ms / 6e4) * 6e4 : ms,
    compact ? { maxDecimals: 0 } : undefined,
  );
}

function mkIcon(doc: Document, name: IconName): HTMLElement {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function mkDot(doc: Document, tone?: string): HTMLElement {
  const dot = mkEl(doc, 'span', 'tp-dot');
  if (tone) dot.dataset['tone'] = tone;
  dot.setAttribute('aria-hidden', 'true');
  return dot;
}

function mkToneChip(doc: Document, cls: string, tone: string, text: string): HTMLElement {
  const el = mkEl(doc, 'div', cls);
  el.dataset['tone'] = tone;
  el.append(mkDot(doc, tone), mkEl(doc, 'span', '', text));
  return el;
}

function setTxt(node: Element, next: string): void {
  if (node.textContent !== next) node.textContent = next;
}

function setAttr(el: Element, key: string, val: string | null): void {
  if (val === null) {
    if (el.hasAttribute(key)) el.removeAttribute(key);
  } else if (el.getAttribute(key) !== val) {
    el.setAttribute(key, val);
  }
}

function setData(node: HTMLElement, key: string, val: string | null | undefined): void {
  const cur = node.dataset[key];
  if (val == null || val === '') {
    if (cur !== undefined) delete node.dataset[key];
  } else if (cur !== val) {
    node.dataset[key] = val;
  }
}

function isAgentsViewAvailable(doc: Document): boolean {
  if (!doc.querySelector?.('[data-wb-view]')) return true;
  return Boolean(doc.querySelector('[data-wb-view="agents"]:not([data-wb-disabled="true"])'));
}

/** Maps legacy `train` lane references onto the canonical `submit` lane hosting batch history. */
export function resolvePipelineLaneId(id: PipelineLaneId): PipelineActiveLaneId {
  return id === 'train' ? 'submit' : id;
}

/** Fail-closed parser for `focus=` on the Tasks Pipeline tab (`lane:*`, `lane:train`, `batch:*`, `kpi:*`). */
export function parsePipelineDrawerTarget(raw: string | null | undefined): PipelineDrawerTarget | null {
  if (typeof raw !== 'string' || !isPipelineDrawerFocus(raw)) return null;
  const clean = raw.trim();
  if (clean.length > 208 || clean.includes('..')) return null;
  const sep = clean.indexOf(':');
  if (sep <= 0) return null;
  const prefix = clean.slice(0, sep).toLowerCase();
  const id = clean.slice(sep + 1).trim();
  if (!id || !FOCUS_ID_RE.test(id)) return null;
  if (prefix === 'lane') {
    const lc = id.toLowerCase();
    if (!VALID_LANES.has(lc)) return null;
    if (lc === 'train') return { kind: 'lane', id: 'submit', section: 'batches' };
    return { kind: 'lane', id: lc as PipelineActiveLaneId };
  }
  if (prefix === 'batch') {
    return { kind: 'lane', id: 'submit', batchId: id };
  }
  if (prefix === 'kpi') {
    const lc = id.toLowerCase();
    return VALID_KPIS.has(lc) ? { kind: 'kpi', id: lc as PipelineKpiId } : null;
  }
  return null;
}

export function serializePipelineDrawerTarget(target: PipelineDrawerTarget | null): string {
  if (!target) return '';
  if (target.kind === 'lane') {
    if (target.batchId) return `batch:${target.batchId}`;
    if (target.section === 'batches') return 'lane:train';
    return `lane:${target.id}`;
  }
  return `kpi:${target.id}`;
}

function sanitizePipelineItemTags(raw: unknown): readonly string[] {
  if (!Array.isArray(raw) || raw.length === 0) return F([]);
  const seen = new Set<string>();
  for (const entry of raw) {
    if (typeof entry !== 'string') continue;
    const clean = sanitizeNodeSearchTag(entry, PIPELINE_TAG_EXCLUDE);
    if (clean) seen.add(clean);
  }
  if (seen.size === 0) return F([]);
  return F([...seen].sort().slice(0, MAX_PIPELINE_ITEM_TAGS));
}

function isClientOnlyPipelineScope(scope: string): boolean {
  const s = scope.trim().toLowerCase();
  return s.startsWith('area:') || s === 'waiting:me' || s.startsWith('tag:') || s.startsWith('channel:');
}

function serverSourceOfScope(scope: string): string {
  const s = scope.trim();
  if (!s || s.toLowerCase() === 'all' || isClientOnlyPipelineScope(s)) return '';
  return s;
}

function collectNeedsYouTaskMap(ny: NeedsYouBuckets | null | undefined): ReadonlyMap<string, { readonly reason: string; readonly task: TaskRow }> {
  const map = new Map<string, { readonly reason: string; readonly task: TaskRow }>();
  if (!ny) return map;
  for (const list of [ny.decision, ny.review, ny.triage, ny.stalled]) {
    for (const e of list) {
      if (e.kind === 'task' && !map.has(e.task.id)) {
        map.set(e.task.id, { reason: e.reason, task: e.task });
      }
    }
  }
  return map;
}

function collectPipelineItemSearchTags(
  it: PipelineItemRow,
  nyEntry: { readonly reason: string; readonly task: TaskRow } | undefined,
  viewer?: string,
): readonly string[] {
  const out = new Set<string>();
  const st = it.status.trim().toLowerCase();
  if (st) {
    out.add(st);
    out.add(`status:${st}`);
  }
  if (Number.isFinite(it.priority)) out.add(`priority:${Math.trunc(it.priority)}`);
  if (st === 'in_progress' || it.stage === 'working') out.add('working');
  if (it.stage === 'in_review') out.add('in_review');
  if (resolvePipelineItemPhase(it.stage) === 'landed') out.add('done');
  for (const t of it.tags) out.add(t);
  if (nyEntry) {
    for (const t of collectTaskSearchTags(nyEntry.task, viewer)) {
      if (!t.startsWith('channel:')) out.add(t);
    }
  }
  return [...out];
}

function matchesPipelineStatus(it: PipelineItemRow, wantRaw: string): boolean {
  const want = wantRaw.trim().toLowerCase();
  if (!want || want === 'all') return true;
  const st = it.status.trim().toLowerCase();
  const phase = resolvePipelineItemPhase(it.stage);
  if (want === 'todo') return st === 'todo';
  if (want === 'blocked') return st === 'blocked' || it.dispatch_parked || it.queued_bucket === 'attention_blocked';
  if (want === 'needs_decision') return st === 'needs_decision';
  if (want === 'in_progress' || want === 'working') return st === 'in_progress' || it.stage === 'working';
  if (want === 'in_review') return st === 'in_review' || it.stage === 'in_review';
  if (want === 'approved') return st === 'approved' || phase === 'approved' || phase === 'promoting';
  if (want === 'submitted' || want === 'promoting') return it.stage === 'submitted' || phase === 'promoting';
  if (want === 'done' || want === 'landed') return st === 'done' || phase === 'landed';
  if (want === 'cancelled' || want === 'canceled') return st === 'cancelled' || st === 'canceled' || it.stage === 'cancelled';
  return st === want;
}

function matchesPipelineOwner(it: PipelineItemRow, wantOwner: string, viewer?: string): boolean {
  const w = wantOwner.trim().toLowerCase();
  if (!w) return true;
  const target = w === 'me' ? (viewer?.trim().toLowerCase() ?? '') : stripAgentPrincipal(w).toLowerCase();
  if (!target) return false;
  const own = stripAgentPrincipal(it.owner ?? '').toLowerCase();
  const ex = stripAgentPrincipal(it.executor).toLowerCase();
  return own === target || ex === target || own.includes(target);
}

function statusToPipelineStage(status: string): { readonly stage: string; readonly stageLabel: string; readonly queuedBucket: string | null } {
  const st = status.trim().toLowerCase();
  if (st === 'in_progress') return { stage: 'working', stageLabel: 'Working', queuedBucket: null };
  if (st === 'in_review') return { stage: 'in_review', stageLabel: 'In Review', queuedBucket: null };
  if (st === 'approved') return { stage: 'approved', stageLabel: 'Approved', queuedBucket: null };
  if (st === 'done') return { stage: 'landed', stageLabel: 'Landed', queuedBucket: null };
  if (st === 'cancelled' || st === 'canceled') return { stage: 'cancelled', stageLabel: 'Cancelled', queuedBucket: null };
  if (st === 'blocked' || st === 'needs_decision') return { stage: 'queued', stageLabel: 'Queued', queuedBucket: 'attention_blocked' };
  return { stage: 'queued', stageLabel: 'Queued', queuedBucket: 'ready' };
}

function buildEmptyPipelineShell(window: TasksPipelineWindow, nowMs: number): TasksPipelineData {
  return F({
    window,
    source: 'all',
    executor: 'all',
    now_ms: nowMs,
    warming: false,
    truncated: false,
    control_endpoint: TASKS_PIPELINE_CONTROL_PATH,
    capabilities: F({
      dispatch_control: false,
      train_control: false,
      swarm_enabled: false,
      flywheel_enabled: false,
      flywheel_running: false,
    }),
    summary: F({
      active_wip: 0,
      queued: 0,
      ready: 0,
      dag_waiting: 0,
      attention_blocked: 0,
      stopped: 0,
      oldest_ready_age_ms: null,
      working: 0,
      in_review: 0,
      in_flight: 0,
      workers_active: null,
      workers_max: null,
      reviewers_active: null,
      approved: 0,
      approved_in_batch: 0,
      approved_waiting_batch: 0,
      submitted: 0,
      promoting_target_tip: null,
      live_promoted_rev: null,
      landed_in_window: 0,
      landed_today: 0,
      landed_last_1h: 0,
      closed_no_change_in_window: 0,
      changes_per_hr: null,
      rolling_changes_per_hr: null,
      bottleneck_stage: null,
      bottleneck_reason: null,
      cycle_sample_count: 0,
      median_cycle_ms: null,
      p90_cycle_ms: null,
    }),
    stages: F(
      (['queued', 'working', 'in_review', 'approved', 'submitted', 'landed'] as const).map((id) =>
        F({
          id,
          label: id,
          count: 0,
          sample_count: 0,
          median_dwell_ms: null,
          p90_dwell_ms: null,
          oldest_age_ms: null,
          oldest_item_id: null,
        }),
      ),
    ),
    lane_health: F({
      circuit_breaker: null,
      submit_lane: null,
      promote_lane: null,
      merge_train: null,
    }),
    items: F([]),
    items_total: 0,
    items_truncated: false,
    sources: F([]),
    executors: F([]),
    pressure_buckets: F([]),
    throughput_buckets: F([]),
  });
}

export interface PipelineOutboxProjection {
  readonly overlay: readonly PipelineOptimisticTask[];
  readonly pendingByKey: ReadonlyMap<string, PendingStatus>;
  readonly parkedKeys: ReadonlySet<string>;
  readonly offline: boolean;
  readonly activeStoreId: string;
}

const EMPTY_PENDING_BY_KEY: ReadonlyMap<string, PendingStatus> = new Map();
const EMPTY_PARKED_KEYS: ReadonlySet<string> = new Set();

function normalizePipelineStoreId(storeId: string | undefined, activeStoreId: string): string {
  const s = (storeId ?? '').trim();
  return s || activeStoreId;
}

function pipelineStoreTaskKey(storeId: string | undefined, taskId: string, activeStoreId: string): string {
  return `${normalizePipelineStoreId(storeId, activeStoreId)}\0${taskId}`;
}

/** Projects pending outbox entries onto Pipeline items and per-space commit badge states via `applyTasksOutboxOverlay`. */
export function projectPipelineOutboxOverlay(opts: {
  readonly input: PipelineOptimisticInput | null | undefined;
  readonly baseItems: readonly PipelineItemRow[];
  readonly nowMs: number;
  readonly activeStoreId?: string;
  readonly offline?: boolean;
  readonly authRequired?: boolean;
}): PipelineOutboxProjection {
  const activeStoreId = (opts.activeStoreId ?? '').trim() || 'default';
  const inp = opts.input;
  if (!inp) {
    return {
      overlay: [],
      pendingByKey: EMPTY_PENDING_BY_KEY,
      parkedKeys: EMPTY_PARKED_KEYS,
      offline: Boolean(opts.offline || opts.authRequired),
      activeStoreId,
    };
  }
  const obEntries = peekTasksOutbox(inp.outbox);
  let syncOffline = false;
  if (inp.outbox) {
    try {
      syncOffline = isTasksSyncOffline(inp.outbox.sync.peek());
    } catch {
      syncOffline = false;
    }
  }
  const offline = Boolean(opts.offline || opts.authRequired || syncOffline);
  if (
    obEntries.length === 0 &&
    inp.recentCreatedIds.size === 0 &&
    inp.pendingById.size === 0 &&
    inp.pendingTaskPatches.size === 0 &&
    inp.localTaskPatches.size === 0
  ) {
    return {
      overlay: [],
      pendingByKey: EMPTY_PENDING_BY_KEY,
      parkedKeys: EMPTY_PARKED_KEYS,
      offline,
      activeStoreId,
    };
  }

  const out: PipelineOptimisticTask[] = [];
  const seen = new Set<string>();
  const obByStore = new Map<string, OutboxEntry[]>();
  const createdKeys = new Set<string>();
  const refIdsByStore = new Map<string, Set<string>>();

  for (const e of obEntries) {
    const sid = normalizePipelineStoreId(e.storeId, activeStoreId);
    let bucket = obByStore.get(sid);
    if (!bucket) {
      bucket = [];
      obByStore.set(sid, bucket);
    }
    bucket.push(e);
    const kind = e.action?.kind;
    const id = typeof e.action?.payload['id'] === 'string' ? e.action.payload['id'].trim() : '';
    if (!id) continue;
    if (e.status !== 'acked' && kind === ACTION_TASK_CREATE) {
      createdKeys.add(`${sid}\0${id}`);
    }
    if (kind === ACTION_TASK_UPDATE || kind === ACTION_TASK_DECIDE) {
      let ids = refIdsByStore.get(sid);
      if (!ids) {
        ids = new Set<string>();
        refIdsByStore.set(sid, ids);
      }
      ids.add(id);
    }
  }

  const pushTaskRow = (
    r: TaskRow,
    queuedCreate: boolean,
    spaceMeta?: { readonly storeId?: string; readonly storeLabel?: string; readonly isShared?: boolean },
  ): void => {
    const storeId = spaceMeta?.storeId ?? r.storeId;
    const key = pipelineStoreTaskKey(storeId, r.id, activeStoreId);
    if (seen.has(key)) return;
    seen.add(key);
    const storeLabel = spaceMeta?.storeLabel ?? r.storeLabel;
    const isShared = spaceMeta?.isShared ?? r.isShared;
    out.push({
      id: r.id,
      title: r.title,
      status: r.status,
      priority: r.priority,
      owner: r.owner ?? null,
      tags: r.tags,
      updated_at: r.updated_at,
      blocked_reason: r.blocked_reason ?? null,
      queued_create: queuedCreate,
      ...(storeId ? { storeId } : {}),
      ...(storeLabel ? { storeLabel } : {}),
      ...(isShared !== undefined ? { isShared } : {}),
    });
  };

  if (obEntries.length === 0) {
    for (const r of inp.tasks) {
      const isCreate = inp.recentCreatedIds.has(r.id);
      if (isCreate || inp.pendingById.has(r.id) || inp.pendingTaskPatches.has(r.id) || inp.localTaskPatches.has(r.id)) {
        pushTaskRow(r, isCreate);
      }
    }
    for (const [id, lp] of inp.localTaskPatches) pushTaskRow(lp.row, inp.recentCreatedIds.has(id));
    return {
      overlay: out,
      pendingByKey: EMPTY_PENDING_BY_KEY,
      parkedKeys: EMPTY_PARKED_KEYS,
      offline,
      activeStoreId,
    };
  }

  // First evaluate per-store pending/parked state and seed only unmatched referenced baseItems.
  const pendingByKey = new Map<string, PendingStatus>();
  const parkedKeys = new Set<string>();
  const storeResults: Array<{
    readonly sid: string;
    readonly baseById: ReadonlyMap<string, PipelineItemRow>;
    readonly seedById: ReadonlyMap<string, TaskRow>;
    readonly projected: ReturnType<typeof applyTasksOutboxOverlay>;
  }> = [];

  let baseByStoreAndId: Map<string, PipelineItemRow> | null = null;
  if (refIdsByStore.size > 0 && opts.baseItems.length > 0) {
    baseByStoreAndId = new Map<string, PipelineItemRow>();
    for (const it of opts.baseItems) {
      baseByStoreAndId.set(pipelineStoreTaskKey(it.storeId, it.id, activeStoreId), it);
    }
  }

  for (const [sid, storeEntries] of obByStore) {
    const refIds = refIdsByStore.get(sid);
    const seeds: TaskRow[] = [];
    const baseById = new Map<string, PipelineItemRow>();
    const seedById = new Map<string, TaskRow>();
    if (refIds && baseByStoreAndId) {
      for (const id of refIds) {
        const cur = baseByStoreAndId.get(`${sid}\0${id}`);
        if (!cur) continue;
        const seed = parseTaskRow({
          id: cur.id,
          title: cur.title,
          status: cur.status,
          priority: cur.priority,
          owner: cur.owner,
          tags: cur.tags,
          blocked_reason: cur.blocker_summary,
          parked_reason: cur.dispatch_parked ? cur.blocker_summary : null,
          version: Number.MAX_SAFE_INTEGER,
          updated_at: Math.max(0, opts.nowMs - Math.max(0, cur.age_ms)),
        });
        if (!seed) continue;
        seeds.push(seed);
        baseById.set(id, cur);
        seedById.set(id, seed);
      }
    }
    const projected = applyTasksOutboxOverlay(seeds, [], storeEntries);
    for (const [id, st] of projected.pendingById) pendingByKey.set(`${sid}\0${id}`, st);
    for (const id of projected.parkedIds) parkedKeys.add(`${sid}\0${id}`);
    storeResults.push({ sid, baseById, seedById, projected });
  }

  for (const r of inp.tasks) {
    const key = pipelineStoreTaskKey(r.storeId, r.id, activeStoreId);
    const isCreate = createdKeys.has(key) || inp.recentCreatedIds.has(r.id);
    if (isCreate || pendingByKey.has(key) || inp.pendingTaskPatches.has(r.id) || inp.localTaskPatches.has(r.id)) {
      pushTaskRow(r, isCreate);
    }
  }
  for (const [id, lp] of inp.localTaskPatches) pushTaskRow(lp.row, inp.recentCreatedIds.has(id));

  for (const { sid, baseById, seedById, projected } of storeResults) {
    for (const patched of projected.tasks) {
      const key = `${sid}\0${patched.id}`;
      if (seen.has(key)) continue;
      const seed = seedById.get(patched.id);
      if (seed) {
        if (patched === seed) continue;
        const cur = baseById.get(patched.id)!;
        seen.add(key);
        const nextBlockedReason =
          patched.parked_reason !== seed.parked_reason
            ? (patched.parked_reason ?? null)
            : (patched.blocked_reason ?? null);
        out.push({
          id: patched.id,
          title: patched.title,
          status: patched.status,
          priority: patched.priority,
          owner: patched.owner ?? null,
          tags: patched.tags,
          updated_at: patched.updated_at,
          blocked_reason: nextBlockedReason,
          queued_create: false,
          ...(cur.storeId ? { storeId: cur.storeId } : {}),
          ...(cur.storeLabel ? { storeLabel: cur.storeLabel } : {}),
          ...(cur.isShared !== undefined ? { isShared: cur.isShared } : {}),
        });
      } else if (createdKeys.has(key)) {
        pushTaskRow(patched, true, sid !== activeStoreId ? { storeId: sid } : undefined);
      }
    }
  }

  return { overlay: out, pendingByKey, parkedKeys, offline, activeStoreId };
}

/** Resolves the per-row outbox commit badge (`Pending` | `Queued` | `Needs review`) for a Pipeline item. */
export function resolvePipelineOutboxBadge(
  item: Pick<PipelineItemRow, 'id' | 'storeId'>,
  proj: Pick<PipelineOutboxProjection, 'pendingByKey' | 'parkedKeys' | 'offline' | 'activeStoreId'> | null | undefined,
): CommitBadge | null {
  if (!proj || proj.pendingByKey.size === 0) return null;
  const key = pipelineStoreTaskKey(item.storeId, item.id, proj.activeStoreId);
  const status = proj.pendingByKey.get(key);
  if (!status) return null;
  return outboxStatusBadge(status, {
    offline: proj.offline,
    attempts: proj.parkedKeys.has(key) ? 1 : 0,
  });
}

function applyTaskOverlayToPipeline(
  base: TasksPipelineData | null,
  overlay: readonly PipelineOptimisticTask[],
  win: TasksPipelineWindow,
  activeStoreId = 'default',
): TasksPipelineData | null {
  if (overlay.length === 0) return base;
  const nowMs = base?.now_ms ?? Date.now();
  const hasQueuedCreate = overlay.some((o) => o.queued_create);
  if (!base && !hasQueuedCreate) return null;
  const seed = base ?? buildEmptyPipelineShell(win, nowMs);
  const ovKey = (sid: string | undefined, id: string): string => pipelineStoreTaskKey(sid, id, activeStoreId);
  const byId = new Map<string, PipelineOptimisticTask>();
  for (const ov of overlay) {
    if (ov.id) byId.set(ovKey(ov.storeId, ov.id), ov);
  }
  const seen = new Set<string>();
  let mutated = !base;
  const patchedItems: PipelineItemRow[] = seed.items.map((it) => {
    const k = ovKey(it.storeId, it.id);
    seen.add(k);
    const ov = byId.get(k);
    if (!ov) return it;
    mutated = true;
    const nextStatus = ov.status || it.status;
    const mapped = nextStatus !== it.status ? statusToPipelineStage(nextStatus) : null;
    const nextTags = ov.tags !== undefined ? sanitizePipelineItemTags(ov.tags) : it.tags;
    return F({
      ...it,
      title: ov.title || it.title,
      status: nextStatus,
      priority: Number.isFinite(ov.priority) ? Math.floor(ov.priority) : it.priority,
      ...(ov.owner !== undefined ? { owner: ov.owner } : {}),
      ...(mapped ? { stage: mapped.stage, stage_label: mapped.stageLabel, queued_bucket: mapped.queuedBucket } : {}),
      ...(ov.blocked_reason !== undefined ? { blocker_summary: ov.blocked_reason } : {}),
      tags: nextTags,
    });
  });
  const added: PipelineItemRow[] = [];
  for (const ov of overlay) {
    if (!ov.queued_create || !ov.id) continue;
    const k = ovKey(ov.storeId, ov.id);
    if (seen.has(k)) continue;
    seen.add(k);
    mutated = true;
    const mapped = statusToPipelineStage(ov.status || 'todo');
    added.push(
      F({
        id: ov.id,
        title: ov.title || ov.id,
        owner: ov.owner ?? null,
        executor: 'local',
        executor_label: 'Local',
        source: 'tasks',
        source_label: 'Tasks',
        stage: mapped.stage,
        stage_label: mapped.stageLabel,
        status: ov.status || 'todo',
        priority: Number.isFinite(ov.priority) ? Math.floor(ov.priority) : 2,
        age_ms: ov.updated_at ? Math.max(0, nowMs - ov.updated_at) : 0,
        landed_ms: null,
        queued_bucket: mapped.queuedBucket,
        dispatch_parked: false,
        conflict_peeled: false,
        blocks_count: 0,
        change_ref: null,
        blocker_category: null,
        blocker_summary: ov.blocked_reason ?? null,
        tags: sanitizePipelineItemTags(ov.tags),
        ...(ov.storeId ? { storeId: ov.storeId } : {}),
        ...(ov.storeLabel ? { storeLabel: ov.storeLabel } : {}),
        ...(ov.isShared !== undefined ? { isShared: ov.isShared } : {}),
        optimistic: true,
      }),
    );
  }
  if (!mutated) return base;
  const items = F([...added, ...patchedItems]);
  const addedQueued = added.filter((a) => resolvePipelineItemPhase(a.stage) === 'queued').length;
  const summary = addedQueued > 0
    ? F({
        ...seed.summary,
        queued: seed.summary.queued + addedQueued,
        ready: seed.summary.ready + addedQueued,
      })
    : seed.summary;
  const stages = addedQueued > 0
    ? F(seed.stages.map((st) => (st.id === 'queued' ? F({ ...st, count: st.count + addedQueued }) : st)))
    : seed.stages;
  return F({
    ...seed,
    summary,
    stages,
    items,
    items_total: seed.items_total + added.length,
  });
}

export function mergeMultiSpacePipelines(
  entries: ReadonlyArray<{
    readonly space: {
      readonly id: string;
      readonly displayName: string;
      readonly isShared: boolean;
      readonly isPrimary: boolean;
      readonly storeUid?: string;
    };
    readonly data: TasksPipelineData;
    readonly cached: boolean;
  }>,
  primarySpaceId: string,
): TasksPipelineData | null {
  if (entries.length === 0) return null;
  const primaryEntry = entries.find((e) => e.space.id === primarySpaceId) ?? entries[0]!;
  const base = primaryEntry.data;
  const mergedItems: PipelineItemRow[] = [];
  const seenKeys = new Set<string>();
  let queued = 0, ready = 0, dagWaiting = 0, attentionBlocked = 0, stopped = 0;
  let working = 0, inReview = 0, inFlight = 0, approved = 0, approvedInBatch = 0, approvedWaiting = 0;
  let submitted = 0, landedWin = 0, landedToday = 0, landed1h = 0, activeWip = 0, itemsTotal = 0;
  let itemsTruncated = false;
  const stageCounts = new Map<string, number>();

  for (const e of entries) {
    const s = e.data.summary;
    queued += s.queued;
    ready += s.ready;
    dagWaiting += s.dag_waiting;
    attentionBlocked += s.attention_blocked;
    stopped += s.stopped;
    working += s.working;
    inReview += s.in_review;
    inFlight += s.in_flight;
    approved += s.approved;
    approvedInBatch += s.approved_in_batch;
    approvedWaiting += s.approved_waiting_batch;
    submitted += s.submitted;
    landedWin += s.landed_in_window;
    landedToday += s.landed_today;
    landed1h += s.landed_last_1h;
    activeWip += s.active_wip;
    itemsTotal += e.data.items_total;
    if (e.data.items_truncated) itemsTruncated = true;
    for (const st of e.data.stages) {
      stageCounts.set(st.id, (stageCounts.get(st.id) ?? 0) + st.count);
    }
    for (const it of e.data.items) {
      const k = `${e.space.id}\0${it.id}`;
      if (seenKeys.has(k)) continue;
      seenKeys.add(k);
      mergedItems.push(
        F({
          ...it,
          storeId: e.space.id,
          storeLabel: e.space.displayName,
          isShared: e.space.isShared,
          ...(e.space.storeUid ? { storeUid: e.space.storeUid } : {}),
          ...(e.cached ? { cached: true } : {}),
        }),
      );
    }
  }
  mergedItems.sort((a, b) => (a.priority !== b.priority ? a.priority - b.priority : a.age_ms - b.age_ms));
  const stages = F(
    base.stages.map((st) => F({ ...st, count: stageCounts.get(st.id) ?? st.count })),
  );
  let mergedHoldCounts: WorkHoldCounts | null | undefined = base.hold_counts;
  let mergedStageCounts: StageCounts | null | undefined = base.stage_counts;
  let mergedTodoReady: number | null | undefined = base.todo_ready_count;
  let mergedSuperseded: number | null | undefined = base.superseded_count;
  if (entries.length > 1) {
    if (entries.every((e) => Boolean(e.data.hold_counts))) {
      let waitingOnDep = 0, heldExternal = 0, awaitingDecision = 0, failedParked = 0;
      for (const e of entries) {
        const hc = e.data.hold_counts!;
        waitingOnDep += hc.waiting_on_dep;
        heldExternal += hc.held_external;
        awaitingDecision += hc.awaiting_decision;
        failedParked += hc.failed_parked;
      }
      mergedHoldCounts = F({
        waiting_on_dep: waitingOnDep,
        held_external: heldExternal,
        awaiting_decision: awaitingDecision,
        failed_parked: failedParked,
      });
    } else {
      mergedHoldCounts = null;
    }
    if (entries.every((e) => Boolean(e.data.stage_counts))) {
      let blocked = 0, inProgress = 0, inRev = 0, appr = 0, sub = 0;
      let todo = 0, needsDecision = 0, done = 0, cancelled = 0;
      const allSubmitted = entries.every((e) => e.data.stage_counts!.submitted !== undefined);
      const allNeedsDecision = entries.every((e) => e.data.stage_counts!.needs_decision !== undefined);
      const allCancelled = entries.every((e) => e.data.stage_counts!.cancelled !== undefined);
      for (const e of entries) {
        const sc = e.data.stage_counts!;
        blocked += sc.blocked;
        inProgress += sc.in_progress;
        inRev += sc.in_review;
        appr += sc.approved;
        if (allSubmitted) sub += sc.submitted!;
        todo += sc.todo;
        if (allNeedsDecision) needsDecision += sc.needs_decision!;
        done += sc.done;
        if (allCancelled) cancelled += sc.cancelled!;
      }
      mergedStageCounts = F({
        blocked,
        in_progress: inProgress,
        in_review: inRev,
        approved: appr,
        ...(allSubmitted ? { submitted: sub } : {}),
        todo,
        ...(allNeedsDecision ? { needs_decision: needsDecision } : {}),
        done,
        ...(allCancelled ? { cancelled } : {}),
      });
    } else {
      mergedStageCounts = null;
    }
    mergedTodoReady = entries.every((e) => typeof e.data.todo_ready_count === 'number')
      ? entries.reduce((acc, e) => acc + (e.data.todo_ready_count as number), 0)
      : null;
    mergedSuperseded = entries.every((e) => typeof e.data.superseded_count === 'number')
      ? entries.reduce((acc, e) => acc + (e.data.superseded_count as number), 0)
      : null;
  }
  const {
    hold_counts: _dropHc,
    stage_counts: _dropSc,
    todo_ready_count: _dropTr,
    superseded_count: _dropSup,
    ...restBase
  } = base;
  return F({
    ...restBase,
    ...(mergedStageCounts ? { stage_counts: mergedStageCounts } : {}),
    ...(mergedHoldCounts ? { hold_counts: mergedHoldCounts } : {}),
    ...(typeof mergedTodoReady === 'number' ? { todo_ready_count: mergedTodoReady } : {}),
    ...(typeof mergedSuperseded === 'number' ? { superseded_count: mergedSuperseded } : {}),
    summary: F({
      ...base.summary,
      active_wip: activeWip,
      queued,
      ready,
      dag_waiting: dagWaiting,
      attention_blocked: attentionBlocked,
      stopped,
      working,
      in_review: inReview,
      in_flight: inFlight,
      approved,
      approved_in_batch: approvedInBatch,
      approved_waiting_batch: approvedWaiting,
      submitted,
      landed_in_window: landedWin,
      landed_today: landedToday,
      landed_last_1h: landed1h,
    }),
    stages,
    items: F(mergedItems),
    items_total: Math.max(itemsTotal, mergedItems.length),
    items_truncated: itemsTruncated,
  });
}

export function parseTasksPipelineResponse(raw: unknown): TasksPipelineData | null {
  if (!isRec(raw)) return null;
  const sumRaw = recOf(raw['summary']);
  const capsRaw = optRec(raw['capabilities']);
  const lhRaw = recOf(raw['lane_health']);
  const slRaw = optRec(lhRaw['submit_lane']);
  const plRaw = optRec(lhRaw['promote_lane']);
  const mtRaw = optRec(lhRaw['merge_train']);
  const cbRaw = optRec(lhRaw['circuit_breaker']);

  const fwEnabled = capsRaw ? capsRaw['flywheel_enabled'] !== false : slRaw?.['configured'] !== false;
  const fwRunning = capsRaw ? capsRaw['flywheel_running'] === true : fwEnabled;
  const swEnabled = capsRaw ? capsRaw['swarm_enabled'] !== false : true;
  const capabilities: PipelineCapabilities = F({
    dispatch_control: capsRaw ? capsRaw['dispatch_control'] === true : swEnabled,
    train_control: capsRaw ? capsRaw['train_control'] === true : fwEnabled && fwRunning,
    swarm_enabled: swEnabled,
    flywheel_enabled: fwEnabled,
    flywheel_running: fwRunning,
  });

  const rawMax = optCount(sumRaw['workers_max']);
  const working = intVal(sumRaw['working']);
  const inReview = intVal(sumRaw['in_review']);
  const summary: PipelineSummary = F({
    active_wip: intVal(sumRaw['active_wip']),
    queued: intVal(sumRaw['queued']),
    ready: intVal(sumRaw['ready']),
    dag_waiting: intVal(sumRaw['dag_waiting']),
    attention_blocked: intVal(sumRaw['attention_blocked']),
    stopped: intVal(sumRaw['stopped']),
    oldest_ready_age_ms: optMs(sumRaw['oldest_ready_age_ms']),
    working,
    in_review: inReview,
    in_flight: isNum(sumRaw['in_flight']) ? intVal(sumRaw['in_flight']) : working + inReview,
    workers_active: optCount(sumRaw['workers_active']),
    workers_max: rawMax !== null && rawMax > 0 ? rawMax : null,
    reviewers_active: optCount(sumRaw['reviewers_active']),
    approved: intVal(sumRaw['approved']),
    approved_in_batch: intVal(sumRaw['approved_in_batch']),
    approved_waiting_batch: intVal(sumRaw['approved_waiting_batch']),
    submitted: intVal(sumRaw['submitted']),
    promoting_target_tip: optPosInt(sumRaw['promoting_target_tip']),
    live_promoted_rev: optPosInt(sumRaw['live_promoted_rev']),
    landed_in_window: intVal(sumRaw['landed_in_window']),
    landed_today: intVal(sumRaw['landed_today']),
    landed_last_1h: intVal(sumRaw['landed_last_1h']),
    closed_no_change_in_window: intVal(sumRaw['closed_no_change_in_window']),
    changes_per_hr: optNum(sumRaw['changes_per_hr']),
    rolling_changes_per_hr: optNum(sumRaw['rolling_changes_per_hr']),
    bottleneck_stage: optStr(sumRaw['bottleneck_stage']),
    bottleneck_reason: cleanReason(sumRaw['bottleneck_reason']),
    cycle_sample_count: intVal(sumRaw['cycle_sample_count']),
    median_cycle_ms: optMs(sumRaw['median_cycle_ms']),
    p90_cycle_ms: optMs(sumRaw['p90_cycle_ms']),
  });

  const stages: PipelineStageEntry[] = [];
  for (const s of arrOf(raw['stages'])) {
    const id = optStr(s['id']);
    if (!id) continue;
    const med = optMs(s['median_dwell_ms']);
    const p90 = optMs(s['p90_dwell_ms']);
    const count = intVal(s['count']);
    stages.push(F({
      id,
      label: optStr(s['label']) ?? id,
      count,
      sample_count: isNum(s['sample_count'])
        ? intVal(s['sample_count'])
        : med !== null || p90 !== null
          ? Math.max(1, count)
          : 0,
      median_dwell_ms: med,
      p90_dwell_ms: p90,
      oldest_age_ms: optMs(s['oldest_age_ms']),
      oldest_item_id: optStr(s['oldest_item_id']),
    }));
  }

  const trainBase = (r: Record<string, unknown>) => ({
    configured: r['configured'] !== false && r['state'] !== 'unconfigured',
    controls_enabled:
      typeof r['controls_enabled'] === 'boolean' ? r['controls_enabled'] : capabilities.train_control,
    state: optStr(r['state']) ?? 'idle',
    paused: r['paused'] === true,
    pause_reason: optStr(r['pause_reason']),
    paused_by: optStr(r['paused_by']),
    last_error: optStr(r['last_error']),
  });

  const submit_lane: PipelineSubmitLane | null = slRaw
    ? F({
        ...trainBase(slRaw),
        queued: intVal(slRaw['queued'] ?? summary.approved),
        in_batch: intVal(slRaw['in_batch']),
        waiting_batch: intVal(slRaw['waiting_batch']),
        active: intVal(slRaw['active']),
        active_prep: optRec(slRaw['active_prep']),
        baseline_red: slRaw['baseline_red'] ?? null,
        backoff_until_ms: optPosInt(slRaw['backoff_until_ms']),
        consecutive_errors: intVal(slRaw['consecutive_errors']),
        batches: arrOf(slRaw['batches'])
          .map((b) => F({
            batch_id: optStr(b['batch_id']) ?? '',
            phase: optStr(b['phase']) ?? 'queued',
            tier: optStr(b['tier']),
            task_ids: Array.isArray(b['task_ids'])
              ? b['task_ids'].filter((x): x is string => typeof x === 'string')
              : [],
            count: intVal(b['count']),
          }))
          .filter((b) => b.batch_id.length > 0),
      })
    : null;

  const promote_lane: PipelinePromoteLane | null = plRaw
    ? F({
        ...trainBase(plRaw),
        promoting: intVal(plRaw['promoting'] ?? summary.submitted),
        promoting_targets: Array.isArray(plRaw['promoting_targets']) ? plRaw['promoting_targets'] : [],
        target_tip: optPosInt(plRaw['target_tip']),
        live_promoted_rev: optPosInt(plRaw['live_promoted_rev'] ?? plRaw['last_promoted_rev']),
        last_promoted_binary_rev: optPosInt(plRaw['last_promoted_binary_rev']),
        blocked_culprit_rev: optPosInt(plRaw['blocked_culprit_rev']),
      })
    : null;

  const merge_train: PipelineMergeTrainMetrics | null = mtRaw
    ? F({
        window: optStr(mtRaw['window']) ?? normalizePipelineWindow(raw['window']),
        batches_assembled: intVal(mtRaw['batches_assembled']),
        batches_submitted: intVal(mtRaw['batches_submitted']),
        batches_promoted: intVal(mtRaw['batches_promoted']),
        pass_pct: optNum(mtRaw['pass_pct']),
        tasks_peeled: intVal(mtRaw['tasks_peeled'] ?? mtRaw['peeled_conflicts']),
        last_batch_id: optStr(mtRaw['last_batch_id']),
        last_prep_ms: optMs(mtRaw['last_prep_ms']),
        last_verify_ms: optMs(mtRaw['last_verify_ms']),
        last_submit_ms: optMs(mtRaw['last_submit_ms']),
        last_promote_ms: optMs(mtRaw['last_promote_ms']),
      })
    : null;

  const circuit_breaker: PipelineBreakerState | null = cbRaw
    ? F({
        configured: cbRaw['configured'] !== false,
        state: optStr(cbRaw['state']) ?? 'closed',
        label: optStr(cbRaw['label']) ?? 'OK',
        parked_count: intVal(cbRaw['parked_count']),
        parked_items: arrOf(cbRaw['parked_items'])
          .map((p) => F({
            task_id: optStr(p['task_id']) ?? '',
            title: optStr(p['title']) ?? optStr(p['task_id']) ?? '',
            priority: isNum(p['priority']) ? Math.floor(p['priority']) : 2,
            parked_stage: optStr(p['parked_stage']),
            reason: optStr(p['reason']),
            parked_at_ms: optMs(p['parked_at_ms']),
            blocks_count: intVal(p['blocks_count']),
          }))
          .filter((p) => p.task_id.length > 0),
        stopped_count: intVal(cbRaw['stopped_count']),
        circuit_open: cbRaw['circuit_open'] === true,
        external_pause_active: cbRaw['external_pause_active'] === true,
      })
    : null;

  const items: PipelineItemRow[] = [];
  for (const r of arrOf(raw['items'])) {
    const id = optStr(r['id'] ?? r['task_id']);
    if (!id) continue;
    const bl = recOf(r['blocker']);
    const stage = optStr(r['stage']) ?? 'queued';
    const phase = resolvePipelineItemPhase(stage);
    const defaultLabel =
      stage === 'in_review' ? 'In Review' : stage === 'working' ? 'Working' : PHASE_LABELS[phase];
    items.push(F({
      id,
      title: optStr(r['title']) ?? id,
      owner: optStr(r['owner']),
      executor: optStr(r['executor_id'] ?? r['executor']) ?? 'default',
      executor_label: optStr(r['executor_label']) ?? 'Default',
      source: optStr(r['source_id'] ?? r['source']) ?? 'tasks',
      source_label: optStr(r['source_label']) ?? 'Tasks',
      stage,
      stage_label: optStr(r['stage_label']) ?? defaultLabel,
      status: optStr(r['raw_status'] ?? r['status']) ?? 'todo',
      priority: isNum(r['priority']) ? Math.floor(r['priority']) : 2,
      age_ms: intVal(r['stage_age_ms'] ?? r['age_ms']),
      landed_ms: optMs(r['landed_ms']),
      queued_bucket: optStr(r['queued_bucket']),
      dispatch_parked: r['dispatch_parked'] === true,
      conflict_peeled: r['conflict_peeled'] === true,
      blocks_count: intVal(r['blocks_count']),
      change_ref: optStr(r['change_ref']),
      blocker_category: optStr(bl['category'] ?? r['blocker_category']),
      blocker_summary: optStr(bl['summary'] ?? r['blocker_summary'] ?? r['waiting_reason']),
      ...(normalizeWorkHoldState(r['block_category']) ? { block_category: normalizeWorkHoldState(r['block_category']) } : {}),
      ...(parseExternalHold(r['external_hold']) ? { external_hold: parseExternalHold(r['external_hold']) } : {}),
      tags: sanitizePipelineItemTags(r['tags']),
    }));
  }

  const parseFacets = (arr: unknown): readonly PipelineFacetEntry[] =>
    arrOf(arr)
      .map((f) => F({
        id: optStr(f['id']) ?? '',
        label: optStr(f['label']) ?? optStr(f['id']) ?? '',
        active_count: intVal(f['active_count']),
        landed_count: intVal(f['landed_count']),
        stale: f['stale'] === true,
      }))
      .filter((f) => f.id.length > 0);

  const pressure_buckets: PipelinePressureBucket[] = arrOf(recOf(raw['pressure_series'])['buckets']).map((b) => {
    const bs = recOf(b['by_stage']);
    const by_stage: Record<string, number> = {};
    for (const [k] of STAGE_SERIES) by_stage[k] = intVal(bs[k]);
    return F({
      ts_ms: optNum(b['ts_ms']) ?? 0,
      label: optStr(b['label']) ?? '',
      total: intVal(b['total']),
      by_stage: F(by_stage),
    });
  });

  const throughput_buckets: PipelineThroughputBucket[] = arrOf(recOf(raw['throughput_series'])['buckets']).map((b) =>
    F({
      ts_ms: optNum(b['ts_ms']) ?? 0,
      label: optStr(b['label']) ?? '',
      partial: b['partial'] === true,
      total: intVal(b['total']),
      rate_per_hr: optNum(b['rate_per_hr']) ?? 0,
      rolling_avg_per_hr: optNum(b['rolling_avg_per_hr']) ?? 0,
    }),
  );

  const heldExtIds = new Set(
    items
      .filter((it) => it.block_category === 'held_external' || Boolean(it.external_hold))
      .map((it) => it.id),
  );
  const safeBreaker: PipelineBreakerState | null = circuit_breaker && heldExtIds.size > 0
    ? (() => {
      const kept = circuit_breaker.parked_items.filter((p) => !heldExtIds.has(p.task_id));
      const dropped = circuit_breaker.parked_items.length - kept.length;
      if (dropped === 0) return circuit_breaker;
      return F({ ...circuit_breaker, parked_items: kept, parked_count: Math.max(0, circuit_breaker.parked_count - dropped) });
    })()
    : circuit_breaker;
  const stage_counts = parseStageCounts(raw['stage_counts']);
  const hold_counts = parseWorkHoldCounts(raw['hold_counts']);
  const todoReady = optNum(raw['todo_ready_count']);
  const superseded = optNum(raw['superseded_count']);

  return F({
    window: normalizePipelineWindow(raw['window']),
    source: optStr(raw['source']) ?? 'all',
    executor: optStr(raw['executor']) ?? 'all',
    now_ms: optNum(raw['now_ms']) ?? Date.now(),
    warming: raw['warming'] === true,
    truncated: raw['truncated'] === true,
    control_endpoint: optStr(raw['control_endpoint']) ?? TASKS_PIPELINE_CONTROL_PATH,
    capabilities,
    summary,
    ...(stage_counts ? { stage_counts } : {}),
    ...(hold_counts ? { hold_counts } : {}),
    ...(todoReady !== null ? { todo_ready_count: Math.max(0, Math.floor(todoReady)) } : {}),
    ...(superseded !== null ? { superseded_count: Math.max(0, Math.floor(superseded)) } : {}),
    stages: F(stages),
    lane_health: F({ circuit_breaker: safeBreaker, submit_lane, promote_lane, merge_train }),
    items: F(items),
    items_total: isNum(raw['items_total']) ? intVal(raw['items_total']) : items.length,
    items_truncated: raw['items_truncated'] === true,
    sources: F(parseFacets(raw['sources'])),
    executors: F(parseFacets(raw['executors'])),
    pressure_buckets: F(pressure_buckets),
    throughput_buckets: F(throughput_buckets),
  });
}

const readBackoffMs = (sl: PipelineSubmitLane, nowMs: number): number | null =>
  sl.backoff_until_ms !== null && sl.backoff_until_ms > nowMs ? sl.backoff_until_ms - nowMs : null;

const parkedTaskIds = (cb: PipelineBreakerState | null | undefined): string[] =>
  (cb?.parked_items ?? []).map((p) => p.task_id).filter(Boolean).slice(0, 100);

function readBreakerFlags(cb: PipelineBreakerState | null) {
  if (!cb) return { open: false, paused: false, parked: 0, stopped: 0 };
  const st = cb.state.toLowerCase();
  const both = st === 'paused_breaker_open' || st === 'open_and_paused';
  const paused = cb.external_pause_active || st === 'paused' || both;
  const open = st === 'open' || both || (cb.circuit_open && st !== 'paused');
  return {
    open,
    paused,
    parked: Math.max(cb.parked_count, cb.parked_items.length),
    stopped: cb.stopped_count,
  };
}

function countStaleExecutors(d: TasksPipelineData): number {
  const ef = d.executor.trim().toLowerCase() || 'all';
  return d.executors.filter(
    (e) => e.stale && e.active_count > 0 && (ef === 'all' || e.id.toLowerCase() === ef),
  ).length;
}

function readTrainSummary(d: TasksPipelineData) {
  const mt = d.lane_health.merge_train;
  if (!mt) return null;
  const win = mt.window || d.window;
  const asm = mt.batches_assembled;
  const sub = mt.batches_submitted;
  const prom = mt.batches_promoted;
  const pct = asm > 0 && mt.pass_pct !== null ? Math.round(mt.pass_pct) : null;
  const low = pct !== null && pct < 70;
  const summary = !asm
    ? `No batches assembled in ${win} (\u2014).`
    : pct === null
      ? `${prom} promoted of ${asm} in ${win}; pass rate \u2014.`
      : `${pct}% clean (${sub}/${asm}), ${prom} promoted in ${win}${low ? '; below 70%' : ''}.`;
  return { mt, win, asm, sub, prom, pct, low, summary };
}

function splitQueuedDagWaiting(d: TasksPipelineData): { readonly deps: number; readonly held: number } {
  const dagWaiting = Math.max(0, d.summary.dag_waiting);
  if (d.source !== 'all' || d.executor !== 'all' || !d.hold_counts) {
    return { deps: dagWaiting, held: 0 };
  }
  const heldRaw = Math.max(0, d.hold_counts.held_external);
  if (heldRaw === 0) return { deps: dagWaiting, held: 0 };
  const held = Math.min(dagWaiting, heldRaw);
  const deps = Math.max(0, dagWaiting - held);
  return { deps, held };
}

/** Builds the key-value rows shown in the `Queued` stage inspection drawer. */
export function buildQueuedStageDrawerRows(
  d: TasksPipelineData,
): ReadonlyArray<readonly [string, string]> {
  const s = d.summary;
  const { deps, held } = splitQueuedDagWaiting(d);
  const rows: Array<readonly [string, string]> = [
    ['Ready to start', String(s.ready)],
    ['Waiting on deps', String(deps)],
  ];
  if (held > 0) rows.push(['Held externally', String(held)]);
  rows.push(
    ['Attention / blocked', String(s.attention_blocked)],
    ['Stopped', String(s.stopped)],
    ['Oldest ready wait', fmtDur(s.oldest_ready_age_ms)],
  );
  return rows;
}

/** Projects the 5 stage chevrons with calm neutral healthy styling & problem-only warn/danger tones. */
export function buildPipelineStages(d: TasksPipelineData): readonly PipelineStageCardModel[] {
  const s = d.summary;
  const cb = readBreakerFlags(d.lane_health.circuit_breaker);
  const sl = d.lane_health.submit_lane;
  const pl = d.lane_health.promote_lane;
  const tr = readTrainSummary(d);

  // 1. Queued
  let qTone: PipelineStageTone = 'neutral';
  let qFlag: string | null = null;
  let qDetail: string | null = null;
  if (cb.open) {
    qTone = 'danger';
    qFlag = 'Breaker';
    qDetail = cb.paused
      ? 'Circuit breaker open and dispatch paused; new tasks are held until reset.'
      : 'Circuit breaker open; non-P0 tasks are held until reset.';
  } else if (cb.paused) {
    qTone = 'warn';
    qFlag = 'Paused';
    qDetail = 'Worker dispatch is paused by an operator.';
  } else if (cb.parked > 0) {
    qTone = 'warn';
    qFlag = `${cb.parked} parked`;
    qDetail = `${plural(cb.parked, 'task')} parked after repeated failures.`;
  } else if (s.attention_blocked > 0) {
    qTone = 'warn';
    qFlag = `${s.attention_blocked} blocked`;
    qDetail = `${plural(s.attention_blocked, 'queued task')} waiting on attention or unblock.`;
  } else if (s.ready > 0 && (s.oldest_ready_age_ms ?? 0) > QUEUE_READY_SLA_MS) {
    qTone = 'warn';
    qFlag = `Wait ${fmtDur(s.oldest_ready_age_ms)}`;
    qDetail = `Oldest ready task has waited ${fmtDur(s.oldest_ready_age_ms)} (over 45m SLA).`;
  }
  const qParts: string[] = [];
  const qDag = splitQueuedDagWaiting(d);
  if (s.ready > 0 || s.queued === 0) qParts.push(`${s.ready} ready`);
  if (qDag.deps > 0) qParts.push(`${qDag.deps} deps`);
  if (qDag.held > 0) qParts.push(`${qDag.held} held`);
  if (s.attention_blocked > 0) qParts.push(`${s.attention_blocked} blocked`);
  if (s.stopped > 0) qParts.push(`${s.stopped} stopped`);

  // 2. In Flight
  let fTone: PipelineStageTone = 'neutral';
  let fFlag: string | null = null;
  let fDetail: string | null = null;
  const staleExecs = countStaleExecutors(d);
  if (s.in_flight > 0 && staleExecs > 0) {
    fTone = 'warn';
    fFlag = 'Stale';
    fDetail = `${plural(staleExecs, 'active executor')} has a stale snapshot.`;
  }
  const fSub = `${s.in_flight > 0 ? s.working : 0} work \u00b7 ${s.in_flight > 0 ? s.in_review : 0} in review`;

  // 3. Approved
  let aTone: PipelineStageTone = 'neutral';
  let aFlag: string | null = null;
  let aDetail: string | null = null;
  if (sl?.configured) {
    const bo = readBackoffMs(sl, d.now_ms);
    if (Boolean(sl.baseline_red)) {
      aTone = 'danger';
      aFlag = 'Baseline red';
      aDetail = 'Submit lane halted because baseline verification is failing.';
    } else if (sl.consecutive_errors >= MERGE_TRAIN_ERROR_THRESHOLD) {
      aTone = 'danger';
      aFlag = `${sl.consecutive_errors} errors`;
      aDetail = sl.last_error
        ? `Submit lane hit ${sl.consecutive_errors} errors: ${sl.last_error}`
        : `Submit lane hit ${sl.consecutive_errors} consecutive errors.`;
    } else if (sl.paused) {
      aTone = 'warn';
      aFlag = 'Paused';
      aDetail = sl.pause_reason
        ? `Submit lane paused: ${sl.pause_reason}`
        : 'Submit lane paused; approved changes are held.';
    } else if (sl.state === 'backoff' || bo !== null) {
      aTone = 'warn';
      aFlag = 'Backoff';
      aDetail = `Submit lane backing off${bo !== null ? ` for ${fmtDur(bo)}` : ''} after an error.`;
    } else if (sl.consecutive_errors > 0 || tr?.low) {
      aTone = 'warn';
      aFlag = sl.consecutive_errors > 0 ? `${sl.consecutive_errors} err` : `${tr?.pct}% clean`;
      aDetail =
        sl.last_error ?? tr?.summary ?? 'Submit lane reported recent verification failures.';
    }
  }
  const aSub =
    !sl || !sl.configured
      ? s.approved > 0
        ? `${s.approved} awaiting land`
        : 'No approved tasks'
      : s.approved_in_batch > 0
        ? `${s.approved_in_batch} batched \u00b7 ${s.approved_waiting_batch} wait`
        : s.approved > 0
          ? `${s.approved} waiting`
          : 'Idle';

  // 4. Promoting
  let pTone: PipelineStageTone = 'neutral';
  let pFlag: string | null = null;
  let pDetail: string | null = null;
  if (pl?.configured) {
    if (pl.blocked_culprit_rev !== null) {
      pTone = 'danger';
      pFlag = `Blocked @${pl.blocked_culprit_rev}`;
      pDetail = pl.last_error
        ? `Promote blocked on culprit @${pl.blocked_culprit_rev}: ${pl.last_error}`
        : `Promote blocked on culprit @${pl.blocked_culprit_rev}; override or fix required.`;
    } else if (/^(?:error|failed|blocked|rollback|rolled_back)$/i.test(pl.state)) {
      pTone = 'danger';
      pFlag = 'Failed';
      pDetail = pl.last_error ?? `Promote lane in ${pl.state} state.`;
    } else if (pl.paused) {
      pTone = 'warn';
      pFlag = 'Paused';
      pDetail = pl.pause_reason
        ? `Promote lane paused: ${pl.pause_reason}`
        : 'Promote lane paused; landed changes await rollout.';
    } else if (pl.last_error) {
      pTone = 'warn';
      pFlag = 'Warning';
      pDetail = pl.last_error;
    }
  }
  const pSub =
    !pl || !pl.configured
      ? s.submitted > 0
        ? `${s.submitted} submitted`
        : 'No active rollout'
      : s.promoting_target_tip
        ? `Target @${s.promoting_target_tip}`
        : s.live_promoted_rev
          ? `Live @${s.live_promoted_rev}`
          : 'Idle';

  // 5. Landed
  const rateText =
    s.landed_in_window > 0 && s.changes_per_hr !== null
      ? `${formatNumber(s.changes_per_hr, { maxDecimals: 1 })}/hr`
      : s.landed_today > 0
        ? `${s.landed_today} today`
        : `0 in ${d.window}`;

  const mkStage = (
    id: TasksPipelineStageId,
    label: string,
    shortLabel: string,
    count: number,
    tone: PipelineStageTone,
    flagLabel: string | null,
    healthDetail: string | null,
    sub: string,
  ): PipelineStageCardModel => {
    const state: 'active' | 'idle' = count > 0 ? 'active' : 'idle';
    const cue =
      tone === 'danger'
        ? ` (Alert: ${flagLabel ?? 'blocking issue'})`
        : tone === 'warn'
          ? ` (Warning: ${flagLabel ?? 'attention needed'})`
          : '';
    return F({
      id,
      label,
      shortLabel,
      count,
      state,
      tone,
      flagLabel,
      healthDetail,
      sub,
      ariaLabel: `${label}: ${count}${cue}. ${sub}`,
    });
  };

  const canonSc = d.source === 'all' && d.executor === 'all' ? d.stage_counts : null;
  return F([
    mkStage('queued', 'Queued', 'Queue', s.queued, qTone, qFlag, qDetail, qParts.join(' \u00b7 ')),
    mkStage('in_flight', 'In Flight', 'Flight', s.in_flight, fTone, fFlag, fDetail, fSub),
    mkStage('approved', 'Approved', 'Appr', canonSc ? canonSc.approved : s.approved, aTone, aFlag, aDetail, aSub),
    mkStage('promoting', 'Promoting', 'Prom', canonSc ? (canonSc.submitted ?? 0) : s.submitted, pTone, pFlag, pDetail, pSub),
    mkStage(
      'landed',
      `Landed (${d.window})`,
      'Landed',
      s.landed_in_window,
      'neutral',
      null,
      null,
      rateText,
    ),
  ]);
}

/** Describes one of the 4 active 1:1 engine lanes (`Breaker`, `Workers`, `Submit`, `Promote`). */
export function describePipelineLane(
  d: TasksPipelineData,
  rawId: PipelineLaneId,
): PipelineLaneDescription {
  const id = resolvePipelineLaneId(rawId);
  const label = PIPELINE_LANE_SPECS.find((sp) => sp[0] === id)?.[1] ?? id;
  const role = LANE_ROLES[rawId];
  const mk = (
    tone: PipelineTone,
    shortVal: string,
    detail: string,
    fullVal = shortVal,
    statusLabel = fullVal,
    configured = true,
  ): PipelineLaneDescription =>
    F({
      id,
      label,
      role,
      tone,
      shortVal,
      fullVal,
      statusLabel,
      detail: `${role} ${detail}`,
      configured,
    });

  if (id === 'breaker') {
    const cb = d.lane_health.circuit_breaker;
    if (!cb || !cb.configured) {
      return mk('neutral', 'Not set', 'Task dispatcher is not configured (\u2014).', NOT_CFG, NOT_CFG, false);
    }
    const { open, paused, parked } = readBreakerFlags(cb);
    const pk = parked > 0 ? `; ${plural(parked, 'task')} parked` : '';
    if (open) {
      return mk(
        'danger',
        'Open',
        `${paused ? 'Paused and open; new dispatches are held' : 'Open; only P0 tasks start'} until reset${pk}.`,
        parked > 0 ? `Open \u00b7 ${parked} parked` : 'Open',
        'Circuit open',
      );
    }
    if (paused) {
      return mk(
        'warn',
        'Paused',
        `New dispatches are held${pk}.`,
        parked > 0 ? `Paused \u00b7 ${parked} parked` : 'Dispatch paused',
        'Dispatch paused',
      );
    }
    if (parked > 0) {
      return mk('warn', `${parked} parked`, `Closed; ${plural(parked, 'task')} parked.`);
    }
    return mk('ok', 'OK', 'Closed (OK); ready tasks dispatch normally.', 'Closed (OK)');
  }

  if (id === 'workers') {
    const s = d.summary;
    if (s.workers_active === null && s.workers_max === null && s.reviewers_active === null) {
      return mk('neutral', DASH, 'Worker and reviewer telemetry unavailable (\u2014).', DASH, DASH, false);
    }
    const wTxt = `${s.workers_active ?? DASH}/${s.workers_max ?? DASH}`;
    const rCnt = s.reviewers_active ?? DASH;
    const rUnit = s.reviewers_active === 1 ? 'reviewer' : 'reviewers';
    const val = `${wTxt} \u00b7 ${rCnt} ${rUnit}`;
    const shortVal = `${wTxt}\u00b7${rCnt}r`;
    const stale = countStaleExecutors(d);
    const full = s.workers_active !== null && s.workers_max !== null && s.workers_active >= s.workers_max;
    const busy = (s.workers_active ?? 0) > 0 || (s.reviewers_active ?? 0) > 0;
    const tone: PipelineTone = stale > 0 || full ? 'warn' : busy ? 'accent' : 'ok';
    const status = stale > 0 ? 'Stale executor' : full ? `${wTxt} full` : busy ? `${wTxt} active` : 'Idle';
    const wDesc =
      s.workers_active === null
        ? 'Worker count unavailable (\u2014)'
        : s.workers_max !== null
          ? `${s.workers_active} of ${s.workers_max} workers active${full ? ' (at capacity)' : ''}`
          : `${plural(s.workers_active, 'worker')} active (capacity \u2014)`;
    const rDesc =
      s.reviewers_active === null
        ? `live reviewer telemetry unavailable (\u2014); ${plural(s.in_review, 'task')} in review`
        : `${plural(s.reviewers_active, 'live reviewer')} active (${plural(s.in_review, 'task')} in review)`;
    return mk(tone, shortVal, `${wDesc}, ${rDesc}.`, val, status);
  }

  if (id === 'submit') {
    const sl = d.lane_health.submit_lane;
    if (!sl || !sl.configured) {
      const q = d.summary.approved;
      return mk(
        'neutral',
        'Not set',
        `Automated submit train not configured${q > 0 ? `; ${plural(q, 'approved task')} waiting` : ''}. Batch history \u2014.`,
        NOT_CFG,
        NOT_CFG,
        false,
      );
    }
    const tr = readTrainSummary(d);
    const q = sl.queued;
    const bo = readBackoffMs(sl, d.now_ms);
    const pt = tr && tr.asm > 0 ? (tr.pct !== null ? `${tr.pct}%` : DASH) : '';
    const pctShort = pt ? `\u00b7${pt}` : '';
    const pctFull = pt ? ` \u00b7 ${pt} clean` : '';
    const trNote = tr ? ` ${tr.summary}` : '';
    const prepId =
      optStr(sl.active_prep?.['batch_id']) ?? sl.batches[0]?.batch_id ?? null;
    const prepPhase =
      optStr(sl.active_prep?.['phase']) ?? sl.batches[0]?.phase ?? 'running';
    const tone: PipelineTone =
      Boolean(sl.baseline_red) || sl.consecutive_errors >= MERGE_TRAIN_ERROR_THRESHOLD
        ? 'danger'
        : sl.paused || sl.state === 'backoff' || bo !== null || sl.consecutive_errors > 0 || tr?.low
          ? 'warn'
          : prepId || q > 0 || sl.active > 0
            ? 'accent'
            : 'ok';
    if (sl.paused) {
      return mk(tone, 'Paused', `Holding approved changes${q > 0 ? ` (${q} waiting)` : ''}.${trNote}`, `Paused${pctFull}`, 'Paused');
    }
    if (Boolean(sl.baseline_red)) {
      return mk('danger', 'Red', `Baseline verification failing; submissions held.${trNote}`, `Baseline red${pctFull}`, 'Baseline red');
    }
    if (sl.state === 'backoff' || bo !== null) {
      return mk('warn', 'Backoff', `Backing off${bo !== null ? ` ${fmtDur(bo)}` : ''} after error.${trNote}`, `Backoff${pctFull}`, 'Backoff');
    }
    if (prepId) {
      return mk(
        tone,
        `#${prepId}${pctShort}`,
        `Batch #${prepId} is ${prepPhase} (${q} queued).${trNote}`,
        pctFull ? `#${prepId} ${prepPhase}${pctFull}` : `#${prepId} ${prepPhase} \u00b7 ${q} queued`,
        prepPhase,
      );
    }
    if (q > 0) {
      return mk(tone, `${q} wait${pctShort}`, `${plural(q, 'change')} queued.${trNote}`, `${q} queued${pctFull}`, 'Queued');
    }
    return mk(tone, `Idle${pctShort}`, `Idle; no approved changes waiting.${trNote}`, `Idle${pctFull}`, 'Idle');
  }

  const pl = d.lane_health.promote_lane;
  if (!pl || !pl.configured) {
    return mk(
      'neutral',
      'Not set',
      'Automated promote train not configured; live revision \u2014.',
      NOT_CFG,
      NOT_CFG,
      false,
    );
  }
  const culprit = pl.blocked_culprit_rev;
  const live = pl.live_promoted_rev ?? d.summary.live_promoted_rev;
  const tip = pl.target_tip ?? d.summary.promoting_target_tip;
  if (culprit !== null) {
    return mk('danger', 'Blocked', `Blocked on culprit @${culprit}; override with a reason or land a fix.`, `Blocked @${culprit}`);
  }
  if (pl.paused) {
    return mk('warn', 'Paused', `Holding promotions${pl.promoting > 0 ? ` (${pl.promoting} waiting)` : ''}.`);
  }
  if (pl.last_error) {
    return mk('warn', 'Warning', `Promote reported: ${pl.last_error}`);
  }
  if (pl.promoting > 0) {
    const t = tip && tip <= MAX_SHORT_REV ? `@${tip}` : `${pl.promoting} active`;
    return mk('accent', t, `Canary-checking ${plural(pl.promoting, 'change')}${tip ? ` toward @${tip}` : ''}.`, `Promoting ${t}`, 'Promoting');
  }
  if (live) {
    return mk('ok', live <= MAX_SHORT_REV ? `@${live}` : 'Live', `Idle at live revision @${live}.`, `Live @${live}`);
  }
  return mk('ok', 'Idle', 'Idle; no pending promotions.');
}

/** Builds always-visible inline action button specs for all 4 active lanes. */
export function buildPipelineLaneActions(input: {
  readonly data: TasksPipelineData;
  readonly offline: boolean;
  readonly busyKey: string | null;
  readonly armedKey: string | null;
  readonly hasNavigate: boolean;
  readonly agentsAvailable: boolean;
}): Readonly<Record<PipelineActiveLaneId, readonly PipelineLaneActionSpec[]>> {
  const { data: d, offline, busyKey, armedKey, hasNavigate, agentsAvailable } = input;
  const caps = d.capabilities;
  const cb = d.lane_health.circuit_breaker;
  const bf = readBreakerFlags(cb);
  const dispGate = offline
    ? 'Needs connection'
    : !cb || !cb.configured || !caps.swarm_enabled
      ? 'Task dispatcher not configured'
      : !caps.dispatch_control
        ? 'Owner/admin permission required'
        : null;
  const canDisp = dispGate === null;

  const dispBusyText =
    busyKey === 'pause_dispatch'
      ? 'Pausing dispatch\u2026'
      : busyKey === 'resume_dispatch'
        ? 'Resuming dispatch\u2026'
        : null;
  const dispBusy = dispBusyText !== null;
  const breaker: PipelineLaneActionSpec[] = [
    {
      cmd: bf.paused ? 'resume_dispatch' : 'pause_dispatch',
      slot: 'breaker-toggle',
      icon: bf.paused ? 'play' : 'pause',
      label:
        busyKey === 'pause_dispatch'
          ? 'Pausing\u2026'
          : busyKey === 'resume_dispatch'
            ? 'Resuming\u2026'
            : bf.paused
              ? 'Resume'
              : 'Pause',
      ariaLabel: dispBusyText ?? (bf.paused ? 'Resume task dispatch' : 'Pause task dispatch'),
      title: dispGate ?? dispBusyText ?? (bf.paused ? 'Resume dispatching ready tasks' : 'Pause new task dispatches'),
      disabled: !canDisp || dispBusy,
      busy: dispBusy,
      variant: bf.paused ? 'primary' : 'default',
    },
  ];
  if (bf.open) {
    const resetBusy = busyKey === 'reset_breaker';
    // Keeps danger Reset distinct from Unpark (refresh-cw) when both appear in Breaker.
    breaker.push({
      cmd: 'reset_breaker',
      slot: 'breaker-reset',
      icon: 'shield-alert',
      label: resetBusy ? 'Resetting\u2026' : 'Reset\u2026',
      ariaLabel: resetBusy ? 'Resetting circuit breaker\u2026' : 'Reset circuit breaker',
      title: dispGate ?? (resetBusy ? 'Resetting circuit breaker\u2026' : 'Confirm and clear the open circuit breaker'),
      disabled: !canDisp || resetBusy,
      busy: resetBusy,
      variant: 'danger',
      opensDialog: true,
    });
  }
  const parkedIds = parkedTaskIds(cb);
  if (bf.parked > 0) {
    const single = parkedIds.length === 1 ? parkedIds[0]! : null;
    const uBusy =
      busyKey === 'unpark_all' || (single !== null && busyKey === `unpark_task:${single}`);
    const needsModal = parkedIds.length > PIPELINE_UNPARK_ALL_CONFIRM_THRESHOLD;
    const needsArm = parkedIds.length >= 2 && !needsModal;
    const armed = needsArm && armedKey === 'unpark_all';
    const noIds = parkedIds.length === 0;
    breaker.push({
      cmd: 'unpark_parked',
      slot: 'breaker-unpark',
      icon: armed && !uBusy ? 'check' : 'refresh-cw',
      label: uBusy ? 'Unparking\u2026' : armed ? 'Confirm' : needsModal ? 'Unpark\u2026' : 'Unpark',
      ariaLabel: uBusy
        ? 'Unparking tasks\u2026'
        : armed
          ? `Confirm unpark ${parkedIds.length} parked tasks`
          : single
            ? `Unpark and retry ${single}`
            : `Unpark ${plural(bf.parked, 'parked task')}`,
      title:
        dispGate ??
        (uBusy
          ? 'Unparking tasks\u2026'
          : noIds
            ? 'Open Breaker lane to inspect parked tasks'
            : armed
              ? `Click again to unpark ${parkedIds.length} parked tasks`
              : needsModal
                ? `Confirm and unpark ${parkedIds.length} parked tasks`
                : single
                  ? `Unpark and retry ${single}`
                  : `Unpark ${parkedIds.length} parked tasks (click twice to confirm)`),
      disabled: !canDisp || uBusy || noIds,
      busy: uBusy,
      variant: 'default',
      ...(armed ? { armed: true } : {}),
      ...(needsModal ? { opensDialog: true } : {}),
    });
  }

  const workers: readonly PipelineLaneActionSpec[] = [
    {
      cmd: 'open_agents',
      slot: 'workers-agents',
      icon: 'bot',
      label: 'Agents',
      ariaLabel: 'Open Agents view',
      title: !hasNavigate
        ? 'Navigation unavailable'
        : !agentsAvailable
          ? 'Agents view unavailable'
          : 'Open live agents and workers',
      disabled: !hasNavigate || !agentsAvailable,
      busy: false,
      variant: 'default',
    },
  ];

  const mkTrain = (
    lane: 'submit' | 'promote',
    name: 'Submit' | 'Promote',
    raw: PipelineSubmitLane | PipelinePromoteLane | null,
    retry: boolean,
    wakeTitle: string,
  ) => {
    const cfg = Boolean(raw?.configured);
    const gate = offline
      ? 'Needs connection'
      : !cfg
        ? `${name} train not configured`
        : !raw!.controls_enabled || !caps.train_control
          ? !caps.flywheel_running
            ? `${name} train not running`
            : 'Owner/admin permission required'
          : null;
    const paused = Boolean(raw?.paused);
    const kickCmd = `kick_${lane}` as const;
    const pauseCmd = `pause_${lane}` as const;
    const resumeCmd = `resume_${lane}` as const;
    const kickBusy = busyKey === kickCmd;
    const togBusy = busyKey === pauseCmd || busyKey === resumeCmd;
    const busyText = kickBusy
      ? `Starting ${name}\u2026`
      : busyKey === pauseCmd
        ? `Pausing ${name}\u2026`
        : busyKey === resumeCmd
          ? `Resuming ${name}\u2026`
          : null;
    const verb = paused ? 'Resume' : 'Pause';
    const actions: PipelineLaneActionSpec[] = [
      {
        cmd: kickCmd,
        slot: `${lane}-kick`,
        icon: retry ? 'refresh-cw' : 'play',
        label: kickBusy ? 'Starting\u2026' : retry ? 'Retry' : 'Run',
        ariaLabel: kickBusy ? `Starting ${name}\u2026` : `${retry ? 'Retry' : 'Run'} ${name} lane now`,
        title:
          gate ??
          busyText ??
          (paused
            ? `Resume ${name} lane before running`
            : retry
              ? `Retry ${name} lane immediately`
              : wakeTitle),
        disabled: gate !== null || paused || kickBusy || togBusy,
        busy: kickBusy,
        variant: 'default',
      },
      {
        cmd: paused ? resumeCmd : pauseCmd,
        slot: `${lane}-toggle`,
        icon: paused ? 'play' : 'pause',
        label: busyKey === pauseCmd ? 'Pausing\u2026' : busyKey === resumeCmd ? 'Resuming\u2026' : verb,
        ariaLabel: togBusy && busyText ? busyText : `${verb} ${name} lane`,
        title: gate ?? busyText ?? `${verb} automated ${name} lane`,
        disabled: gate !== null || kickBusy || togBusy,
        busy: togBusy,
        variant: paused ? 'primary' : 'default',
      },
    ];
    return { actions, cfg, gate, paused, busyText, busy: kickBusy || togBusy };
  };

  const sl = d.lane_health.submit_lane;
  const submit = mkTrain(
    'submit',
    'Submit',
    sl,
    Boolean(sl?.baseline_red) || sl?.state === 'backoff',
    'Wake Submit lane to verify and land approved changes',
  ).actions;

  const pl = d.lane_health.promote_lane;
  const pr = mkTrain(
    'promote',
    'Promote',
    pl,
    false,
    'Wake Promote lane to roll out submitted changes',
  );
  const promote = pr.actions;
  if (pr.cfg && pl?.blocked_culprit_rev !== null) {
    const c = pl!.blocked_culprit_rev;
    promote.push({
      cmd: 'override_promote',
      slot: 'promote-override',
      icon: 'shield-alert',
      label: 'Override\u2026',
      ariaLabel: `Override blocked promote culprit @${c}`,
      title:
        pr.gate ??
        pr.busyText ??
        (pr.paused
          ? `Resume Promote before overriding @${c}`
          : `Open Promote lane to override @${c} with a reason`),
      disabled: pr.gate !== null || pr.paused || pr.busy,
      busy: false,
      variant: 'danger',
      opensDialog: true,
    });
  }

  return F({ breaker, workers, submit, promote });
}

/** Maps raw wire or Direct-Store stage names onto one of the 5 canonical pipeline phases. */
export function resolvePipelineItemPhase(stage: string): TasksPipelineStageId {
  return normalizePipelineStageParam(stage) || 'queued';
}

/** Extracts task IDs currently staged in `submit_lane.active_prep` (or its matching active batch). */
export function extractSubmitPrepTaskIds(
  sl: PipelineSubmitLane | null | undefined,
): ReadonlySet<string> {
  const out = new Set<string>();
  if (!sl?.configured) return out;
  const prep = sl.active_prep;
  if (prep) {
    for (const key of ['candidate_task_ids', 'task_ids'] as const) {
      const arr = prep[key];
      if (!Array.isArray(arr)) continue;
      for (const v of arr) {
        const id = optStr(v);
        if (id) out.add(id);
      }
    }
    if (Array.isArray(prep['candidates'])) {
      for (const v of prep['candidates']) {
        if (!isRec(v)) continue;
        const id = optStr(v['task_id'] ?? v['id']);
        if (id) out.add(id);
      }
    }
    if (out.size === 0) {
      const prepBatchId = optStr(prep['batch_id']);
      if (prepBatchId) {
        const match = sl.batches.find((b) => b.batch_id === prepBatchId);
        if (match) {
          for (const id of match.task_ids) {
            const clean = optStr(id);
            if (clean) out.add(clean);
          }
        }
      }
    }
  }
  return out;
}

type QueuedSubKind = 'ready' | 'parked' | 'held' | 'decision' | 'blocked' | 'stopped' | 'deps';

function classifyQueuedSubKind(it: PipelineItemRow): QueuedSubKind {
  const hold = it.block_category ?? (it.external_hold ? 'held_external' : null);
  if (hold === 'awaiting_decision') return 'decision';
  if (hold === 'held_external') return 'held';
  if (hold === 'failed_parked' || it.dispatch_parked) return 'parked';
  if (hold === 'waiting_on_dep') return 'deps';
  if (it.queued_bucket === 'ready') return 'ready';
  if (it.queued_bucket === 'stopped') return 'stopped';
  if (it.queued_bucket === 'dag_waiting' || it.blocker_category === 'dependency') return 'deps';
  if (
    it.queued_bucket === 'attention_blocked' ||
    it.status === 'blocked' ||
    it.status === 'needs_decision' ||
    (it.blocker_category !== null && it.blocker_category !== 'dependency')
  ) {
    return 'blocked';
  }
  return 'ready';
}

function isInReviewItem(it: PipelineItemRow): boolean {
  return it.stage === 'in_review' || it.status === 'in_review';
}

/** Projects the trailing `.tp-item-stage` badge aligned to the 5 phases and sub-states. */
export function describePipelineItemBadge(
  it: PipelineItemRow,
  ctx: { readonly activeTab: PipelineItemsTabId; readonly inBatch?: boolean },
): PipelineItemBadge {
  const stLc = it.status.trim().toLowerCase();
  if (stLc === 'cancelled' || stLc === 'canceled' || it.stage === 'cancelled') {
    return F({ label: 'Cancelled', tone: 'neutral' });
  }
  const hold = it.block_category ?? (it.external_hold ? 'held_external' : null);
  if (hold === 'held_external') return F({ label: 'Held', tone: 'neutral' });
  if (hold === 'failed_parked') return F({ label: 'Failed', tone: 'danger' });
  if (it.dispatch_parked) return F({ label: 'Parked', tone: 'warn' });
  if (it.conflict_peeled) return F({ label: 'Peeled', tone: 'warn' });
  const phase = resolvePipelineItemPhase(it.stage);
  if (phase === 'queued') {
    const kind = classifyQueuedSubKind(it);
    if (kind === 'held') return F({ label: 'Held', tone: 'neutral' });
    if (kind === 'decision') return F({ label: 'Decision', tone: 'warn' });
    if (kind === 'stopped') return F({ label: 'Stopped', tone: 'warn' });
    if (kind === 'blocked') return F({ label: 'Blocked', tone: 'warn' });
    if (kind === 'deps') return F({ label: 'Deps', tone: 'neutral' });
    return F({ label: ctx.activeTab === 'queued' ? 'Ready' : 'Queued', tone: 'neutral' });
  }
  if (phase === 'in_flight') {
    return F({ label: isInReviewItem(it) ? 'In Review' : 'Working', tone: 'accent' });
  }
  if (phase === 'approved') {
    if (ctx.inBatch) return F({ label: 'In batch', tone: 'accent' });
    return F({ label: ctx.activeTab === 'approved' ? 'Waiting' : 'Approved', tone: 'neutral' });
  }
  if (phase === 'promoting') return F({ label: 'Promoting', tone: 'accent' });
  return F({ label: 'Landed', tone: 'ok' });
}

/** Canonical human-facing item status label for omnibox search and lane drawers (never `Submitted`). */
export function formatPipelineItemSearchLabel(it: PipelineItemRow, inBatch = false): string {
  return describePipelineItemBadge(it, { activeTab: 'all', inBatch }).label;
}

/** Projects Pipeline Items tabs, reconciled chevron counts, sub-state breakdown/truncation note, and sorted rows. */
export function projectPipelineItems(
  d: TasksPipelineData,
  input: {
    readonly stage: TasksPipelineStageId | '';
    readonly q: string;
    readonly scope?: string;
    readonly status?: string;
    readonly filter?: string;
    readonly stages?: readonly PipelineStageCardModel[];
    readonly needsYou?: NeedsYouBuckets | null;
    readonly viewer?: string;
  },
): PipelineItemsProjection {
  const stages = input.stages ?? buildPipelineStages(d);
  const inBatchIds = extractSubmitPrepTaskIds(d.lane_health.submit_lane);
  const normStage = normalizePipelineStageParam(input.stage);
  const activeTab: PipelineItemsTabId = normStage || 'all';
  const qTokens = tokenize(input.q);
  const wantStatus = (input.status ?? '').trim().toLowerCase();
  const hasStatus = Boolean(wantStatus && wantStatus !== 'all');
  const rawScope = (input.scope ?? '').trim().toLowerCase();
  const hasClientScope = isClientOnlyPipelineScope(rawScope);
  const ft = parseTaskFilterTokens(input.filter);
  const hasFilterTok = Boolean(
    ft.needsYou || ft.reasons.length > 0 || ft.owner || ft.role || ft.batch || ft.stage,
  );
  const hasClientFilter = qTokens.length > 0 || hasStatus || hasClientScope || hasFilterTok;
  const nyMap = collectNeedsYouTaskMap(input.needsYou);
  const hasNyBuckets = input.needsYou !== undefined && input.needsYou !== null;
  let batchTaskIds: ReadonlySet<string> | null = null;
  if (ft.batch) {
    const wantB = ft.batch.toLowerCase();
    const s = new Set<string>();
    for (const b of d.lane_health.submit_lane?.batches ?? []) {
      if (b.batch_id.toLowerCase() === wantB) {
        for (const tid of b.task_ids) s.add(tid);
      }
    }
    batchTaskIds = s;
  }

  const byPhase: Record<TasksPipelineStageId, PipelineItemRow[]> = {
    queued: [],
    in_flight: [],
    approved: [],
    promoting: [],
    landed: [],
  };
  const qMatched: PipelineItemRow[] = [];
  for (const it of d.items) {
    const phase = resolvePipelineItemPhase(it.stage);
    if (hasClientFilter) {
      const nyEntry = nyMap.get(it.id);
      if (hasStatus && !matchesPipelineStatus(it, wantStatus)) continue;
      if (ft.needsYou) {
        const isNy = hasNyBuckets
          ? nyMap.has(it.id)
          : (it.status === 'needs_decision' || it.status === 'blocked' || it.dispatch_parked);
        if (!isNy) continue;
      }
      if (ft.reasons.length > 0) {
        const reasonMatch = hasNyBuckets
          ? Boolean(nyEntry && ft.reasons.includes(nyEntry.reason as typeof ft.reasons[number]))
          : ft.reasons.some((r) =>
              (r === 'decision' && it.status === 'needs_decision') ||
              (r === 'review' && isInReviewItem(it)) ||
              (r === 'stalled' && (it.status === 'blocked' || it.dispatch_parked)),
            );
        if (!reasonMatch) continue;
      }
      if (ft.owner && !matchesPipelineOwner(it, ft.owner, input.viewer)) continue;
      if (ft.batch && !(batchTaskIds?.has(it.id) ?? false)) continue;
      if (ft.stage) {
        const okStage =
          ft.stage === 'queued'
            ? phase === 'queued'
            : ft.stage === 'in_progress'
              ? matchesPipelineStatus(it, 'in_progress')
              : ft.stage === 'in_review'
                ? isInReviewItem(it)
                : ft.stage === 'merge_train'
                  ? phase === 'approved' || phase === 'promoting'
                  : ft.stage === 'done'
                    ? phase === 'landed'
                    : matchesPipelineStatus(it, 'blocked');
        if (!okStage) continue;
      }
      let itemTags: readonly string[] | null = null;
      const tagsOf = (): readonly string[] =>
        (itemTags ??= collectPipelineItemSearchTags(it, nyEntry, input.viewer));
      if (ft.role) {
        const r = ft.role.toLowerCase();
        const roleHit =
          tagsOf().some((t) => t === `role:${r}` || t === `waiting:role:${r}`) ||
          (it.owner ?? '').toLowerCase().includes(r);
        if (!roleHit) continue;
      }
      if (hasClientScope) {
        if (rawScope === 'waiting:me') {
          if (!tagsOf().includes('waiting:me')) continue;
        } else if (rawScope.startsWith('area:')) {
          const areaVal = rawScope.slice(5).trim();
          if (!tagsOf().includes(`area:${areaVal}`) && it.source.toLowerCase() !== areaVal) continue;
        } else if (rawScope.startsWith('tag:')) {
          if (!tagsOf().includes(rawScope.slice(4).trim())) continue;
        } else if (rawScope.startsWith('channel:')) {
          const ch = rawScope.slice(8).trim();
          if (it.source.toLowerCase() !== ch && it.source_label.toLowerCase() !== ch) continue;
        }
      }
      if (qTokens.length > 0) {
        const inBatch = inBatchIds.has(it.id);
        const allLbl = describePipelineItemBadge(it, { activeTab: 'all', inBatch }).label;
        const phaseLbl = describePipelineItemBadge(it, { activeTab: phase, inBatch }).label;
        const tList = tagsOf();
        const hay =
          `${it.id} ${it.title} ${it.owner ?? ''} ${phase} ${it.stage} ${it.stage_label} ${allLbl} ${phaseLbl} ${it.status} ${it.source_label} ${it.change_ref ?? ''} ${it.blocker_summary ?? ''} ${tList.join(' ')}`.toLowerCase();
        let qOk = true;
        for (const tok of qTokens) {
          if (tok === '#') continue;
          if (tok.startsWith('#') && isSearchTagBody(tok.slice(1))) {
            if (!tList.includes(tok.slice(1))) {
              qOk = false;
              break;
            }
            continue;
          }
          if (tok.startsWith('status:')) {
            if (!matchesPipelineStatus(it, tok.slice(7))) {
              qOk = false;
              break;
            }
            continue;
          }
          if (tok.startsWith('area:') || tok.startsWith('reason:') || tok.startsWith('waiting:')) {
            if (!tList.includes(tok)) {
              qOk = false;
              break;
            }
            continue;
          }
          if (tok.startsWith('owner:')) {
            if (!matchesPipelineOwner(it, tok.slice(6), input.viewer)) {
              qOk = false;
              break;
            }
            continue;
          }
          if (!hay.includes(tok)) {
            qOk = false;
            break;
          }
        }
        if (!qOk) continue;
      }
    }
    qMatched.push(it);
    byPhase[phase].push(it);
  }

  const stageCounts = new Map(stages.map((st) => [st.id, st.count]));
  const tabs: PipelineItemsTabProjection[] = PIPELINE_ITEM_TABS.map(([id, label, shortLabel]) => {
    const loaded = id === 'all' ? qMatched.length : byPhase[id].length;
    let count = loaded;
    if (!hasClientFilter && d.items_truncated) {
      count =
        id === 'all'
          ? Math.max(d.items_total, loaded)
          : Math.max(stageCounts.get(id) ?? 0, loaded);
    }
    return F({ id, label, shortLabel, count });
  });

  let rows: PipelineItemRow[];
  if (activeTab === 'all') {
    rows = qMatched;
  } else if (activeTab === 'queued') {
    const rank = (it: PipelineItemRow): number => {
      const k = classifyQueuedSubKind(it);
      return k === 'ready' ? 0 : k === 'deps' ? 2 : 1;
    };
    rows = [...byPhase.queued].sort((a, b) => rank(a) - rank(b));
  } else if (activeTab === 'approved') {
    rows = [...byPhase.approved].sort(
      (a, b) => (inBatchIds.has(a.id) ? 0 : 1) - (inBatchIds.has(b.id) ? 0 : 1),
    );
  } else {
    rows = byPhase[activeTab];
  }

  const activeInfo = tabs.find((t) => t.id === activeTab)!;
  const heading = activeTab === 'all' ? 'Pipeline Items' : activeInfo.label;
  const displayCount = activeInfo.count;
  const loadedCount = rows.length;

  const noteParts: string[] = [];
  if (!hasClientFilter && loadedCount === displayCount && displayCount > 0) {
    if (activeTab === 'queued') {
      let ready = 0;
      let parked = 0;
      let held = 0;
      let decision = 0;
      let blocked = 0;
      let stopped = 0;
      let deps = 0;
      for (const it of rows) {
        const k = classifyQueuedSubKind(it);
        if (k === 'ready') ready += 1;
        else if (k === 'parked') parked += 1;
        else if (k === 'held') held += 1;
        else if (k === 'decision') decision += 1;
        else if (k === 'blocked') blocked += 1;
        else if (k === 'stopped') stopped += 1;
        else deps += 1;
      }
      if (ready > 0) noteParts.push(`${ready} ready`);
      if (parked > 0) noteParts.push(`${parked} parked`);
      if (decision > 0) noteParts.push(`${decision} decision`);
      if (held > 0) noteParts.push(`${held} held`);
      if (blocked > 0) noteParts.push(`${blocked} blocked`);
      if (stopped > 0) noteParts.push(`${stopped} stopped`);
      if (deps > 0) noteParts.push(`${deps} deps`);
    } else if (activeTab === 'in_flight') {
      let work = 0;
      let rev = 0;
      for (const it of rows) {
        if (isInReviewItem(it)) rev += 1;
        else work += 1;
      }
      if (work > 0) noteParts.push(`${work} working`);
      if (rev > 0) noteParts.push(`${rev} in review`);
    } else if (activeTab === 'approved' && d.lane_health.submit_lane?.configured) {
      let inB = 0;
      let wait = 0;
      for (const it of rows) {
        if (inBatchIds.has(it.id)) inB += 1;
        else wait += 1;
      }
      if (
        inB === 0 &&
        d.summary.approved_in_batch > 0 &&
        d.summary.approved_in_batch + d.summary.approved_waiting_batch === displayCount
      ) {
        inB = d.summary.approved_in_batch;
        wait = d.summary.approved_waiting_batch;
      }
      if (inB > 0) noteParts.push(`${inB} in batch`);
      if (wait > 0) noteParts.push(`${wait} waiting`);
    }
  }
  if (hasClientFilter && d.items_truncated) {
    noteParts.push(`in latest ${d.items.length}`);
  } else if (!hasClientFilter && d.items_truncated && loadedCount < displayCount) {
    noteParts.push(`latest ${loadedCount} loaded`);
  }

  return F({
    activeTab,
    heading,
    displayCount,
    note: noteParts.join(' \u00b7 '),
    rows: F(rows),
    tabs: F(tabs),
    inBatchIds,
  });
}

function applyOptimisticOverlay(
  base: TasksPipelineData,
  patch: Partial<{
    readonly dispatchPaused: boolean;
    readonly breakerReset: boolean;
    readonly unparkedIds: ReadonlySet<string>;
    readonly submitPaused: boolean;
    readonly promotePaused: boolean;
    readonly culpritCleared: boolean;
  }> | null,
): TasksPipelineData {
  if (!patch) return base;
  let cb = base.lane_health.circuit_breaker;
  if (cb && (patch.dispatchPaused !== undefined || patch.breakerReset || patch.unparkedIds)) {
    const parkedItems = patch.unparkedIds
      ? cb.parked_items.filter((p) => !patch.unparkedIds!.has(p.task_id))
      : cb.parked_items;
    const removed = cb.parked_items.length - parkedItems.length;
    const parkedCount = Math.max(0, cb.parked_count - removed);
    const prevOpen = readBreakerFlags(cb).open;
    const paused = patch.dispatchPaused ?? (patch.breakerReset ? false : cb.external_pause_active);
    const breakerOpen = patch.breakerReset ? false : prevOpen;
    const open = breakerOpen || paused;
    const state = patch.breakerReset
      ? 'closed'
      : paused && breakerOpen
        ? 'paused_breaker_open'
        : paused
          ? 'paused'
          : breakerOpen
            ? 'open'
            : 'closed';
    cb = {
      ...cb,
      state,
      label: paused ? 'Paused' : open ? 'Open' : 'OK',
      circuit_open: open,
      external_pause_active: paused,
      parked_count: parkedCount,
      parked_items: parkedItems,
    };
  }
  const sl =
    base.lane_health.submit_lane && patch.submitPaused !== undefined
      ? {
          ...base.lane_health.submit_lane,
          paused: patch.submitPaused,
          state: patch.submitPaused ? 'paused' : 'idle',
        }
      : base.lane_health.submit_lane;
  const pl =
    base.lane_health.promote_lane && (patch.promotePaused !== undefined || patch.culpritCleared)
      ? {
          ...base.lane_health.promote_lane,
          ...(patch.promotePaused !== undefined
            ? { paused: patch.promotePaused, state: patch.promotePaused ? 'paused' : 'idle' }
            : {}),
          ...(patch.culpritCleared ? { blocked_culprit_rev: null, state: 'promoting' } : {}),
        }
      : base.lane_health.promote_lane;
  let summary = base.summary;
  const items = patch.unparkedIds
    ? base.items.map((it) => {
        if (!patch.unparkedIds!.has(it.id)) return it;
        return {
          ...it,
          status: it.status === 'blocked' ? 'todo' : it.status,
          dispatch_parked: false,
          queued_bucket: 'ready',
          blocker_category: null,
          blocker_summary: null,
        };
      })
    : base.items;
  if (patch.unparkedIds) {
    let moved = 0;
    for (const it of base.items) {
      if (
        patch.unparkedIds.has(it.id) &&
        it.dispatch_parked &&
        resolvePipelineItemPhase(it.stage) === 'queued'
      ) {
        moved += 1;
      }
    }
    if (moved > 0) {
      summary = {
        ...summary,
        ready: summary.ready + moved,
        attention_blocked: Math.max(0, summary.attention_blocked - moved),
      };
    }
  }
  return {
    ...base,
    summary,
    items,
    lane_health: { ...base.lane_health, circuit_breaker: cb, submit_lane: sl, promote_lane: pl },
  };
}

let controlOpSeq = 0;
function nextControlOpId(): string {
  controlOpSeq += 1;
  return `tp-${Date.now().toString(36)}-${controlOpSeq.toString(36)}`;
}

interface StageDomRef {
  readonly tile: HTMLElement;
  readonly btn: HTMLButtonElement;
  readonly fullLbl: HTMLElement;
  readonly shortLbl: HTMLElement;
  readonly count: HTMLElement;
  readonly flag: HTMLElement;
  readonly dot: HTMLElement;
  readonly reason: HTMLElement;
  readonly sub: HTMLElement;
  readonly infoBtn: HTMLButtonElement;
}

interface LaneDomRef {
  readonly cell: HTMLElement;
  readonly btn: HTMLButtonElement;
  readonly dot: HTMLElement;
  readonly name: HTMLElement;
  readonly val: HTMLElement;
  readonly actions: HTMLElement;
  readonly actionBtns: Map<string, HTMLButtonElement>;
}

interface ItemDomRef {
  readonly row: HTMLButtonElement;
  readonly pri: HTMLElement;
  readonly title: HTMLElement;
  readonly titleText: HTMLElement;
  readonly stage: HTMLElement;
  readonly meta: HTMLElement;
  outboxBadge: ImpBadge | null;
  readonly taskId: string;
  readonly storeId?: string;
}

interface DwellDomRef {
  readonly row: HTMLElement;
  readonly name: HTMLElement;
  readonly fill: HTMLElement;
  readonly stat: HTMLElement;
}

/** Mounts the Tasks-owned Pipeline tab inside `opts.container` with persistent keyed DOM. */
export function mountTasksPipeline(opts: TasksPipelineMountOptions): TasksPipelineController {
  ensurePipelineComponents();
  const { doc, client, signal: outerSig } = opts;
  const ac = new AbortController();
  const sig = ac.signal;
  const lo = { signal: sig };
  outerSig.addEventListener('abort', () => ac.abort(), { once: true });

  let route: PipelineRouteInput = {
    window: '24h',
    stage: '',
    scope: '',
    status: '',
    filter: '',
    focus: '',
    q: '',
    task: '',
    section: '',
    store: '',
  };
  let baseData: TasksPipelineData | null = null;
  let optimistic: Parameters<typeof applyOptimisticOverlay>[1] = null;
  let multiSpaceMod: typeof import('./tasks_multi_space.js') | null = null;
  const multiSpaceCache = new Map<string, TasksPipelineData>();
  let multiSpaceActive = false;
  let lastPrimarySpaceId = '';
  let loading = false;
  const skel = createSkeletonGate(sig, () => loading && !getViewData(), () => render());
  let warmTimer: ReturnType<typeof setTimeout> | null = null;
  let armTimer: ReturnType<typeof setTimeout> | null = null;
  let errorMsg: string | null = null;
  let activeEtag: string | null = null;
  let activeRaw: JsonValue | undefined;
  let loadedFetchKey = '';
  let reqAc: AbortController | null = null;
  let reqSeq = 0;
  let inFlightKey = '';
  let inFlightPromise: Promise<void> | null = null;
  let nyAc: AbortController | null = null;
  let nyInFlight: Promise<void> | null = null;
  let nyLoaded = false;
  let sumEtag: string | null = null;
  let sumRaw: JsonValue | undefined;
  let peerTriageExpanded: boolean | null = null;
  let lastForcePeerTriage = false;
  let visibleNyTaskIds = new Set<string>();
  let nySecEl: HTMLElement | null = null;
  const nyBucketEls = new Map<string, HTMLElement>();
  const nyHeadEls = new Map<string, HTMLElement>();
  let nyTriageHintEl: HTMLElement | null = null;
  let nyPeerToggleEl: HTMLButtonElement | null = null;
  let nyPeerAnchorCb: ((el: HTMLElement) => void) | null = null;
  let nyPeerToggleCb: (() => void) | null = null;
  let nyPeerCurOpen = false;
  let busyKey: string | null = null;
  let armedKey: string | null = null;
  let itemsLimit = ITEMS_PAGE_SIZE;
  let lastActiveItemsTab: PipelineItemsTabId = 'all';
  let drawerTarget: PipelineDrawerTarget | null = null;
  let drawerOpener: HTMLElement | null = null;
  let focusOverrideNext = false;
  let overrideDraft = '';
  let loadState = 'quiet';
  let active = opts.isActive();
  let mobile = opts.isMobile();
  let lastScrolledSection = '';
  let lastPlotKey = '';
  let suppressedUntilReload = false;
  const workingToasts = createWorkingToasts(doc, sig);

  const root = mkEl(doc, 'div', 'tp-root');
  root.dataset['pipelineView'] = 'tasks';
  setData(root, 'mobile', mobile ? 'true' : null);

  const mkGroup = (cls: string, role: string, label: string): HTMLDivElement => {
    const el = mkEl(doc, 'div', cls);
    el.setAttribute('role', role);
    el.setAttribute('aria-label', label);
    return el;
  };

  // Header toolbar (window selector, source filter, active filter clear)
  const toolbar = mkEl(doc, 'div', 'tp-toolbar');
  const winGroup = mkGroup('tp-seg tp-win-seg', 'group', 'Pipeline time window');
  const winBtns = new Map<TasksPipelineWindow, HTMLButtonElement>();
  for (const w of PIPELINE_WINDOWS) {
    const b = mkEl(doc, 'button', 'tp-seg-btn', w);
    b.dataset['window'] = w;
    b.setAttribute('aria-pressed', 'false');
    b.addEventListener('click', () => {
      if (route.window === w) return;
      route = { ...route, window: w };
      itemsLimit = ITEMS_PAGE_SIZE;
      opts.onNavigatePatch({ window: w }, true);
      void loadPipeline({ force: true });
    }, lo);
    winBtns.set(w, b);
    winGroup.append(b);
  }

  const toolbarEnd = mkEl(doc, 'div', 'tp-toolbar-end');
  const sourceSelect = doc.createElement('imp-select') as ImpSelect;
  sourceSelect.className = 'tp-source-select';
  sourceSelect.size = 'sm';
  sourceSelect.setAttribute('aria-label', 'Filter pipeline by source');
  sourceSelect.hidden = true;
  sourceSelect.addEventListener('imp-change', () => {
    const val = typeof sourceSelect.value === 'string' ? sourceSelect.value.trim() : '';
    const nextScope = !val || val === 'all' ? '' : val;
    if (nextScope === route.scope) return;
    route = { ...route, scope: nextScope };
    itemsLimit = ITEMS_PAGE_SIZE;
    opts.onNavigatePatch({ scope: nextScope }, true);
    void loadPipeline({ force: true });
  }, lo);

  const clearFilterBtn = mkEl(doc, 'button', 'tp-btn tp-clear-btn', 'Clear');
  clearFilterBtn.dataset['action'] = 'clear-pipeline-filters';
  clearFilterBtn.setAttribute('aria-label', 'Clear filters');
  clearFilterBtn.title = 'Clear filters';
  clearFilterBtn.hidden = true;
  clearFilterBtn.addEventListener('click', () => clearFilters(), lo);
  toolbarEnd.append(sourceSelect, clearFilterBtn);
  toolbar.append(winGroup, toolbarEnd);

  // Loading / offline / error slot
  const stateSlot = mkEl(doc, 'div', 'tp-state-slot');
  stateSlot.hidden = true;

  // Main 3-band stack: Pipeline & 1:1 Lanes | Pipeline Items | Trends & Dwell
  const mainStack = mkEl(doc, 'div', 'tp-main');
  mainStack.hidden = true;

  // Band 1: Pipeline Chevrons + 1:1 Lanes
  const stageCard = mkEl(doc, 'section', 'tp-card tp-pipeline-card');
  stageCard.dataset['section'] = 'pipeline';
  stageCard.setAttribute('aria-label', 'Task pipeline stages and engine lanes');
  const stageGrid = mkGroup('tp-stage-grid', 'group', 'Pipeline stages');
  const stageRefs = new Map<TasksPipelineStageId, StageDomRef>();
  for (const id of PIPELINE_STAGE_IDS) {
    const tile = mkEl(doc, 'div', 'tp-stage-tile');
    tile.dataset['stage'] = id;
    tile.dataset['tone'] = 'neutral';
    tile.dataset['state'] = 'idle';
    const btn = mkEl(doc, 'button', 'tp-stage-btn');
    btn.dataset['stageFilter'] = id;
    btn.setAttribute('aria-pressed', 'false');
    const lblWrap = mkEl(doc, 'span', 'tp-stage-label');
    const fullLbl = mkEl(doc, 'span', 'tp-stage-full', id);
    const shortLbl = mkEl(doc, 'span', 'tp-stage-short', id);
    lblWrap.append(fullLbl, shortLbl);
    const metric = mkEl(doc, 'span', 'tp-stage-metric');
    const count = mkEl(doc, 'span', 'tp-stage-count', '0');
    const flag = mkEl(doc, 'span', 'tp-stage-flag');
    flag.hidden = true;
    const dot = mkDot(doc);
    const reason = mkEl(doc, 'span', 'tp-stage-reason');
    flag.append(dot, reason);
    metric.append(count, flag);
    const sub = mkEl(doc, 'span', 'tp-stage-sub', '');
    btn.append(lblWrap, metric, sub);
    btn.addEventListener('click', () => {
      selectStage(route.stage === id ? '' : id);
    }, lo);
    const infoBtn = mkEl(doc, 'button', 'tp-stage-info', '?');
    infoBtn.dataset['kpiExplain'] = id;
    infoBtn.setAttribute('aria-label', `Explain ${id} stage`);
    infoBtn.addEventListener('click', () => toggleDrawer({ kind: 'kpi', id }, infoBtn), lo);
    tile.append(btn, infoBtn);
    stageRefs.set(id, { tile, btn, fullLbl, shortLbl, count, flag, dot, reason, sub, infoBtn });
    stageGrid.append(tile);
  }

  const laneBar = mkGroup('tp-lane-bar', 'list', 'Pipeline lanes');
  const laneRefs = new Map<PipelineActiveLaneId, LaneDomRef>();
  for (const [id, label, stage] of PIPELINE_LANE_SPECS) {
    const cell = mkEl(doc, 'div', 'tp-lane-cell');
    cell.setAttribute('role', 'listitem');
    cell.dataset['laneCell'] = id;
    cell.dataset['laneStage'] = stage;
    const btn = mkEl(doc, 'button', 'tp-lane-pill');
    btn.dataset['lane'] = id;
    btn.setAttribute('aria-expanded', 'false');
    const head = mkEl(doc, 'span', 'tp-lane-head');
    const dot = mkDot(doc);
    const name = mkEl(doc, 'span', 'tp-lane-name', label);
    head.append(dot, name);
    const val = mkEl(doc, 'span', 'tp-lane-val', DASH);
    btn.append(head, val);
    btn.addEventListener('click', () => {
      if (drawerTarget?.kind === 'lane' && drawerTarget.id === id && !drawerTarget.batchId) {
        closeDrawer(true, true);
      } else {
        openDrawer({ kind: 'lane', id }, btn, true, true);
      }
    }, lo);
    const actions = mkGroup('tp-lane-actions', 'group', `${label} actions`);
    cell.append(btn, actions);
    laneRefs.set(id, { cell, btn, dot, name, val, actions, actionBtns: new Map() });
    laneBar.append(cell);
  }

  const cycleCell = mkEl(doc, 'div', 'tp-lane-cell tp-cycle-cell');
  cycleCell.setAttribute('role', 'listitem');
  cycleCell.dataset['laneCell'] = 'cycle';
  cycleCell.dataset['laneStage'] = 'landed';
  const cycleBtn = mkEl(doc, 'button', 'tp-lane-pill tp-cycle-pill');
  cycleBtn.dataset['kpiExplain'] = 'cycle';
  cycleBtn.setAttribute('aria-expanded', 'false');
  const cycleName = mkEl(doc, 'span', 'tp-lane-name', 'Cycle (24h)');
  const cycleVal = mkEl(doc, 'span', 'tp-lane-val', DASH);
  const cycleSub = mkEl(doc, 'span', 'tp-cycle-sub', '');
  cycleBtn.append(cycleName, cycleVal, cycleSub);
  cycleBtn.addEventListener('click', () => toggleDrawer({ kind: 'kpi', id: 'cycle' }, cycleBtn), lo);
  cycleCell.append(cycleBtn);
  laneBar.append(cycleCell);
  const leafStrip = mkEl(doc, 'div', 'imp-tasks-leaf-counts tp-leaf-counts');
  leafStrip.dataset['part'] = 'pipeline-leaf-counts';
  leafStrip.title = 'Canonical leaf-task counts (containers excluded)';
  leafStrip.hidden = true;
  stageCard.append(stageGrid, laneBar, leafStrip);

  // Band 2: Pipeline Items
  const itemsCard = mkEl(doc, 'section', 'tp-card tp-items-card');
  itemsCard.dataset['section'] = 'items';
  itemsCard.dataset['impStickySection'] = '1';
  itemsCard.setAttribute('aria-label', 'Pipeline Items');
  const itemsHead = mkEl(doc, 'div', 'tp-card-head imp-section-sticky-head');
  itemsHead.dataset['impStickyHead'] = '1';
  const itemsTitleWrap = mkEl(doc, 'div', 'tp-head-title');
  const itemsHeading = mkEl(doc, 'h2', 'tp-h2', 'Pipeline Items');
  const itemsCount = mkEl(doc, 'span', 'tp-count', '0');
  const itemsNote = mkEl(doc, 'span', 'tp-trend-stat', '');
  itemsNote.dataset['part'] = 'items-note';
  itemsNote.style.minInlineSize = '0';
  itemsNote.style.overflow = 'hidden';
  itemsNote.style.textOverflow = 'ellipsis';
  itemsNote.hidden = true;
  itemsTitleWrap.append(itemsHeading, itemsCount, itemsNote);
  const itemsTabs = mkGroup('tp-seg tp-items-tabs', 'tablist', 'Pipeline phases');
  const itemTabBtns = new Map<PipelineItemsTabId, HTMLButtonElement>();
  for (const [tid, lbl] of PIPELINE_ITEM_TABS) {
    const b = mkEl(doc, 'button', 'tp-seg-btn', lbl);
    b.setAttribute('role', 'tab');
    b.dataset['itemsTab'] = tid;
    b.setAttribute('aria-selected', String(tid === 'all'));
    b.tabIndex = tid === 'all' ? 0 : -1;
    b.addEventListener('click', () => {
      selectStage(tid === 'all' ? '' : tid);
    }, lo);
    itemTabBtns.set(tid, b);
    itemsTabs.append(b);
  }
  itemsTabs.addEventListener('focusin', () => {
    attachRovingFocus(itemsTabs, { selector: '[role="tab"]', orientation: 'horizontal', typeahead: false, signal: sig });
    itemsTabs.addEventListener('keydown', (e) => {
      const ae = doc.activeElement as HTMLElement | null;
      if (e.defaultPrevented && ae && ae !== e.target && itemsTabs.contains(ae)) ae.click();
    }, lo);
  }, { capture: true, once: true, signal: sig });
  itemsHead.append(itemsTitleWrap, itemsTabs);
  const itemsList = mkGroup('tp-items-list', 'group', 'Pipeline items');
  const itemsEmpty = mkEl(doc, 'div', 'tp-items-empty');
  itemsEmpty.hidden = true;
  let itemsEmptyCard: ImpStateCard | null = null;
  let itemsEmptyClear: HTMLButtonElement | null = null;
  const itemsMoreBtn = mkEl(doc, 'button', 'tp-btn tp-more-btn', 'Show more');
  itemsMoreBtn.dataset['action'] = 'show-more-items';
  itemsMoreBtn.hidden = true;
  itemsMoreBtn.addEventListener('click', () => {
    itemsLimit += ITEMS_PAGE_SIZE;
    render();
  }, lo);
  const itemDomCache = new Map<string, ItemDomRef>();
  itemsCard.append(itemsHead, itemsList, itemsEmpty, itemsMoreBtn);

  // Band 3: Trends & Dwell (collapsed by default; auto-expanded on section=trends)
  const trendsCard = doc.createElement('imp-section') as ImpSection;
  trendsCard.className = 'tp-card tp-trends-card';
  trendsCard.dataset['section'] = 'trends';
  trendsCard.sticky = true;
  trendsCard.title = 'Trends & Dwell';
  const trendsSub = mkEl(doc, 'span', 'tp-muted tp-trends-sub', '');
  trendsSub.dataset['slot'] = 'actions';
  const trendsGrid = mkEl(doc, 'div', 'tp-trends-grid');

  const mkTrendPanel = (key: string, title: string, initStat = DASH) => {
    const panel = mkEl(doc, 'div', 'tp-trend-panel');
    panel.dataset['trend'] = key;
    const head = mkEl(doc, 'div', 'tp-trend-head');
    const stat = mkEl(doc, 'span', 'tp-trend-stat', initStat);
    head.append(mkEl(doc, 'h3', 'tp-h3', title), stat);
    panel.append(head);
    return { panel, stat };
  };
  const mkPlotPanel = (key: string, title: string, aria: string, emptyMsg: string) => {
    const { panel, stat } = mkTrendPanel(key, title);
    const plot = doc.createElement('imp-plot') as ImpPlot;
    plot.className = 'tp-plot';
    plot.dataset['embedded'] = '';
    plot.setAttribute('aria-label', aria);
    const empty = mkEl(doc, 'p', 'tp-trend-empty', emptyMsg);
    empty.hidden = true;
    panel.append(plot, empty);
    return { panel, stat, plot, empty };
  };
  const prP = mkPlotPanel('pressure', 'WIP Pressure', 'Active work-in-progress pressure over time', `${DASH} No active WIP samples in window.`);
  const tpP = mkPlotPanel('throughput', 'Throughput', 'Landed task throughput per hour', `${DASH} No landed tasks in window.`);
  const dwP = mkTrendPanel('dwell', 'Stage Dwell', 'p50 / p90');
  const dwellList = mkEl(doc, 'div', 'tp-dwell-list');
  const dwellRefs = new Map<string, DwellDomRef>();
  for (const [sid, slbl] of STAGE_SERIES) {
    const row = mkEl(doc, 'div', 'tp-dwell-row');
    row.dataset['dwellStage'] = sid;
    const name = mkEl(doc, 'span', 'tp-dwell-name', slbl);
    const bar = mkEl(doc, 'span', 'tp-dwell-track');
    bar.setAttribute('aria-hidden', 'true');
    const fill = mkEl(doc, 'span', 'tp-dwell-fill');
    bar.append(fill);
    const stat = mkEl(doc, 'span', 'tp-dwell-val', DASH);
    row.append(name, bar, stat);
    dwellRefs.set(sid, { row, name, fill, stat });
    dwellList.append(row);
  }
  dwP.panel.append(dwellList);
  trendsGrid.append(prP.panel, tpP.panel, dwP.panel);
  trendsCard.append(trendsSub, trendsGrid);

  mainStack.append(stageCard, itemsCard, trendsCard);

  // Lane & KPI detail overlay (<imp-drawer> on desktop, <imp-sheet> on mobile)
  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.className = 'tp-lane-drawer';
  drawer.side = 'end';
  drawer.width = '420';
  drawer.dismissible = true;
  drawer.hidden = true;
  const drawerBody = mkEl(doc, 'div', 'tp-drawer-body');
  drawer.append(drawerBody);
  drawer.addEventListener('imp-close', () => {
    if (!mobile && drawerTarget) closeDrawer(true, true);
  }, lo);

  const sheet = doc.createElement('imp-sheet') as ImpSheet;
  sheet.className = 'tp-lane-sheet';
  sheet.side = 'bottom';
  sheet.detents = [0.6, 0.92];
  sheet.modal = true;
  sheet.dismissible = true;
  sheet.hidden = true;
  const sheetBody = mkEl(doc, 'div', 'tp-drawer-body');
  sheet.append(sheetBody);
  sheet.addEventListener('imp-close', () => {
    if (mobile && drawerTarget) closeDrawer(true, true);
  }, lo);

  root.append(toolbar, stateSlot, mainStack, drawer, sheet);
  doc.defaultView?.addEventListener('resize', () => {
    if (!active) return;
    const next = opts.isMobile();
    if (next === mobile) return;
    mobile = next;
    render();
  }, lo);

  const getActiveStoreId = (): string =>
    (route.store ?? '').trim() || lastPrimarySpaceId || opts.getScope().storeId.trim() || 'default';
  const resolveViewState = (): {
    readonly data: TasksPipelineData | null;
    readonly outboxProj: PipelineOutboxProjection | null;
  } => {
    const withLanes = baseData ? applyOptimisticOverlay(baseData, optimistic) : null;
    const activeStoreId = getActiveStoreId();
    if (opts.getOptimisticTasks) {
      return {
        data: applyTaskOverlayToPipeline(withLanes, opts.getOptimisticTasks(), route.window, activeStoreId),
        outboxProj: null,
      };
    }
    const outboxProj = projectPipelineOutboxOverlay({
      input: opts.getOptimisticInput?.(),
      baseItems: withLanes?.items ?? [],
      nowMs: withLanes?.now_ms ?? Date.now(),
      activeStoreId,
      offline: opts.isOffline(),
      authRequired: Boolean(opts.isAuthRequired?.()),
    });
    return {
      data: applyTaskOverlayToPipeline(withLanes, outboxProj.overlay, route.window, activeStoreId),
      outboxProj,
    };
  };
  const getViewData = (): TasksPipelineData | null => resolveViewState().data;
  const shouldFetchNeedsYou = (s: TasksSummarySnapshot | null): boolean => {
    const ft = parseTaskFilterTokens(route.filter);
    if (ft.needsYou || ft.reasons.length > 0) return true;
    if (route.scope.trim().toLowerCase() === 'waiting:me') return true;
    if (/(?:^|\s)#?(?:waiting(?::|$|\s)|needs_you\b|attention\b|reason:)/i.test(route.q)) return true;
    const ny = opts.getNeedsYou?.();
    if (ny && ny.total > 0) return true;
    if (s) {
      if ((s.needsYouCounts?.total ?? 0) > 0) return true;
      if ((s.pendingToolAccessCount ?? 0) > 0 || (s.proposalCount ?? 0) > 0 || (s.attentionCount ?? 0) > 0 || (s.needsDecisionCount ?? 0) > 0) return true;
      if (s.needsYouCounts === null && (s.preset === 'needs_decision' || s.preset === 'attention' || s.preset === 'needs_you') && (s.count ?? 0) > 0) return true;
    }
    return false;
  };
  const fetchNeedsYou = (scope: TasksCacheScope, cache: TasksOfflineCacheLike | null, bypassEtag = false): Promise<void> => {
    if (!opts.onNeedsYouData || sig.aborted || !active || opts.isOffline() || opts.isAuthRequired?.()) {
      return Promise.resolve();
    }
    if (nyInFlight && !bypassEtag) return nyInFlight;
    nyAc?.abort();
    const myAc = new AbortController();
    nyAc = myAc;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const startedEpoch = getTasksCacheEpoch(client);
    const effStore = (route.store ?? '').trim() || scope.storeId;
    const run = (async (): Promise<void> => {
      try {
        const url = buildTasksListUrl({
          view: 'needs_you',
          includeProposals: true,
          limit: 100,
          ...(effStore && effStore !== 'default' ? { storeId: effStore } : {}),
        });
        const res = await singleFlightTasksGet(client, url, {
          scope,
          cache,
          signal: callSig,
          ...(bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
          ...(opts.directStore !== undefined ? { directStore: opts.directStore } : {}),
        });
        if (callSig.aborted || !active || getTasksCacheEpoch(client) !== startedEpoch) return;
        const parsed = parseTasksListResponse(res.raw);
        if (!parsed) return;
        nyLoaded = true;
        opts.onNeedsYouData?.(parsed);
      } catch {
        // Non-fatal: Pipeline stages/items stay usable even if Needs You fetch fails.
      } finally {
        if (nyAc === myAc) {
          nyAc = null;
          nyInFlight = null;
        }
      }
    })();
    nyInFlight = run;
    return run;
  };
  const fetchSummaryIfNeeded = (
    scope: TasksCacheScope,
    cache: TasksOfflineCacheLike | null,
    bypassEtag: boolean,
  ): Promise<TasksSummarySnapshot | null> => {
    if (!opts.onSummary) return Promise.resolve(opts.getSummary?.() ?? null);
    if (opts.hasHostSummary?.()) return Promise.resolve(opts.getSummary?.() ?? null);
    const summaryKey = tasksSummaryCacheKey(scope.storeId);
    if (!opts.getSummary?.()) {
      const peekSum = peekTasksPage(client, cache, summaryKey, scope);
      const parsedSum = peekSum ? parseTasksSummaryPayload(peekSum.raw) : null;
      if (parsedSum && peekSum) {
        sumRaw = peekSum.raw;
        sumEtag = peekSum.etag;
        opts.onSummary(parsedSum);
      }
    }
    if (opts.isOffline()) return Promise.resolve(opts.getSummary?.() ?? null);
    const delegated = opts.ensureHostSummary?.() ?? null;
    if (delegated) {
      return delegated.catch(() => null);
    }
    const startedEpoch = getTasksCacheEpoch(client);
    const useSumEtag = !bypassEtag && sumRaw !== undefined ? sumEtag : null;
    const sentSumRaw = useSumEtag ? sumRaw : undefined;
    const storeId = scope.storeId && scope.storeId !== 'default' ? scope.storeId : undefined;
    return singleFlightTasksGet(client, buildTasksSummaryUrl(storeId), {
      scope,
      cache,
      signal: sig,
      ...(useSumEtag && sentSumRaw !== undefined ? { etag: useSumEtag, cachedRaw: sentSumRaw } : {}),
      ...(bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
      ...(opts.directStore !== undefined ? { directStore: opts.directStore } : {}),
    })
      .then((sr) => {
        if (sig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return null;
        if (sr.notModified && sentSumRaw !== undefined && sr.raw === sentSumRaw) {
          sumEtag = sr.etag;
          return opts.getSummary?.() ?? null;
        }
        const parsedSum = parseTasksSummaryPayload(sr.raw);
        if (parsedSum) {
          sumRaw = sr.raw;
          sumEtag = sr.etag;
          void putTasksPage(client, cache, scope, {
            key: summaryKey,
            scopeKey: 'snap',
            kind: 'snap',
            raw: sr.raw,
            etag: sr.etag,
            expectedEpoch: startedEpoch,
          });
        }
        return parsedSum;
      })
      .catch(() => null);
  };
  const stopWarm = (): void => {
    if (warmTimer) clearTimeout(warmTimer);
    warmTimer = null;
  };
  const clearTimers = (): void => {
    skel.clear();
    stopWarm();
    if (armTimer) clearTimeout(armTimer);
    armTimer = null;
  };
  const cancelReq = (): void => {
    reqAc?.abort();
    reqAc = null;
    inFlightKey = '';
    inFlightPromise = null;
  };
  const setOverlayOpen = (el: ImpDrawer | ImpSheet, open: boolean): void => {
    if (el.open === open) return;
    el.open = open;
    el.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open }, bubbles: true, composed: true }));
  };
  const closeOverlays = (): void => {
    setOverlayOpen(drawer, false);
    setOverlayOpen(sheet, false);
  };

  function setLoadState(next: string): void {
    if (loadState === next && root.dataset['loadState'] === next) return;
    loadState = next;
    root.dataset['loadState'] = next;
    opts.onStateChange?.(next);
  }

  function hasFilters(): boolean {
    const st = (route.status ?? '').trim().toLowerCase();
    const hasSt = Boolean(st && st !== 'all');
    return Boolean(route.stage || route.scope || hasSt || (route.filter ?? '').trim() || route.q.trim());
  }

  function selectStage(nextStage: TasksPipelineStageId | ''): void {
    const clean = normalizePipelineStageParam(nextStage);
    if (route.stage === clean) return;
    route = { ...route, stage: clean };
    itemsLimit = ITEMS_PAGE_SIZE;
    opts.onNavigatePatch({ stage: clean }, true);
    render();
  }

  function clearFilters(): void {
    const patch: Record<string, string> = {};
    const hadServerSource = Boolean(serverSourceOfScope(route.scope));
    if (route.stage) patch['stage'] = '';
    if (route.scope) patch['scope'] = '';
    if (route.status && route.status !== 'all') patch['status'] = 'all';
    if (route.filter) patch['filter'] = '';
    if (route.q) patch['q'] = '';
    route = { ...route, stage: '', scope: '', status: '', filter: '', q: '' };
    itemsLimit = ITEMS_PAGE_SIZE;
    opts.onClearFilters?.();
    if (Object.keys(patch).length > 0) opts.onNavigatePatch(patch, true);
    if (hadServerSource) void loadPipeline({ force: true });
    else render();
  }

  function resolveOpener(target: PipelineDrawerTarget | null): HTMLElement | null {
    if (!target) return null;
    if (target.kind === 'lane') return laneRefs.get(target.id)?.btn ?? null;
    if (target.id === 'cycle') return cycleBtn;
    const sr = stageRefs.get(target.id);
    return sr ? (mobile ? sr.btn : sr.infoBtn) : null;
  }

  function toggleDrawer(target: PipelineDrawerTarget, opener: HTMLElement): void {
    if (serializePipelineDrawerTarget(drawerTarget) === serializePipelineDrawerTarget(target)) {
      closeDrawer(true, true);
    } else {
      openDrawer(target, opener, true, true);
    }
  }

  function openDrawer(
    target: PipelineDrawerTarget,
    opener: HTMLElement | null,
    emit: boolean,
    focusInside: boolean,
  ): void {
    drawerTarget = target;
    drawerOpener = opener ?? resolveOpener(target);
    const ser = serializePipelineDrawerTarget(target);
    if (emit && route.focus !== ser) {
      route = { ...route, focus: ser };
      opts.onNavigatePatch({ focus: ser }, true);
    }
    render();
    if (focusInside) {
      const body = mobile ? sheetBody : drawerBody;
      if (focusOverrideNext) {
        const inp = body.querySelector<HTMLInputElement>('input[data-lane-input="override-reason"]');
        if (inp) {
          focusOverrideNext = false;
          inp.focus({ preventScroll: true });
          return;
        }
      }
      const first = body.querySelector<HTMLElement>('button:not(:disabled), input:not(:disabled)');
      const fallbackClose = (mobile ? sheet : drawer).querySelector<HTMLElement>(
        mobile ? '.imp-sheet-close' : '.imp-drawer-close',
      );
      (first ?? fallbackClose)?.focus({ preventScroll: true });
    }
  }

  function closeDrawer(emit: boolean, restoreFocus: boolean): void {
    const prev = drawerTarget;
    const opener = drawerOpener ?? resolveOpener(prev);
    drawerTarget = null;
    drawerOpener = null;
    focusOverrideNext = false;
    overrideDraft = '';
    closeOverlays();
    if (emit && isPipelineDrawerFocus(route.focus)) {
      route = { ...route, focus: '' };
      opts.onNavigatePatch({ focus: '' }, true);
    }
    render();
    if (restoreFocus && opener?.isConnected) {
      opener.focus({ preventScroll: true });
    }
  }

  function armUnparkAll(): void {
    armedKey = 'unpark_all';
    if (armTimer) clearTimeout(armTimer);
    armTimer = setTimeout(() => {
      armTimer = null;
      if (armedKey === 'unpark_all') {
        armedKey = null;
        render();
      }
    }, 4_000);
    render();
  }

  async function sendControl(
    key: string,
    payload: Record<string, unknown>,
    labels: { readonly working: string; readonly done: string },
    optPatch: Parameters<typeof applyOptimisticOverlay>[1],
  ): Promise<boolean> {
    if (busyKey || opts.isOffline()) return false;
    const scope = opts.getScope();
    const controlStoreId = route.store?.trim() || lastPrimarySpaceId || scope.storeId;
    const rawEndpoint = baseData?.control_endpoint;
    const endpoint =
      rawEndpoint && rawEndpoint.startsWith('/') && !rawEndpoint.startsWith('//')
        ? rawEndpoint
        : TASKS_PIPELINE_CONTROL_PATH;
    const url = buildTasksMutationUrl(endpoint, controlStoreId);
    const opId = nextControlOpId();
    busyKey = key;
    armedKey = null;
    optimistic = optPatch;
    render();
    const wt = workingToasts.open(labels.working);
    const settleToast = (
      title: string,
      tone: 'ok' | 'danger',
      action?: { readonly label: string; readonly onAction: () => void },
    ): void => {
      workingToasts.settle(wt, {
        title,
        tone,
        durationMs: tone === 'danger' ? 5_000 : 4_000,
        ...(action ? { action } : {}),
      });
    };
    const fail = (msg: string): false => {
      optimistic = null;
      busyKey = null;
      render();
      settleToast(msg, 'danger');
      return false;
    };
    const epochAtStart = getTasksCacheEpoch(client);
    try {
      let rec: Record<string, unknown> | null = null;
      if (await resolveTasksDirectStoreActive(client, opts.directStore, controlStoreId, sig)) {
        rec = await requestTaskJson(
          client,
          'POST',
          endpoint,
          { ...payload, client_op_id: opId },
          controlStoreId,
          sig,
          opts.directStore,
        );
        if (sig.aborted || getTasksCacheEpoch(client) !== epochAtStart) {
          workingToasts.dismiss(wt);
          return false;
        }
      } else {
        const res = await client.fetch(url, {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            accept: 'application/json',
            'x-client-op-id': opId,
          },
          body: JSON.stringify({ ...payload, client_op_id: opId }),
          signal: sig,
        });
        const raw: unknown = await res.json().catch(() => null);
        if (sig.aborted || getTasksCacheEpoch(client) !== epochAtStart) {
          workingToasts.dismiss(wt);
          return false;
        }
        rec = optRec(raw);
        if (!res.ok || rec?.['ok'] === false) {
          fail(optStr(rec?.['error']) || `Control failed (HTTP ${res.status})`);
          if (res.status === 409) void loadPipeline({ force: true, bypassEtag: true });
          return false;
        }
      }
      const undo = optRec(optRec(rec?.['receipt'])?.['undo']);
      const undoPayload = optRec(undo?.['payload']);
      const undoLabel = undo ? optStr(undo['label']) ?? 'Undo' : null;
      busyKey = null;
      await loadPipeline({ force: true, bypassEtag: true });
      optimistic = null;
      render();
      if (undoPayload && undoLabel) {
        settleToast(labels.done, 'ok', {
          label: undoLabel,
          onAction: () => {
            const act = optStr(undoPayload['action']) ?? 'undo';
            void sendControl(
              act,
              { ...undoPayload },
              { working: `${undoLabel}\u2026`, done: `${undoLabel} complete` },
              null,
            );
          },
        });
      } else {
        settleToast(labels.done, 'ok');
      }
      return true;
    } catch (err) {
      if (sig.aborted) {
        workingToasts.dismiss(wt);
        return false;
      }
      if (err instanceof TaskApiError && err.status === 409) {
        void loadPipeline({ force: true, bypassEtag: true });
      }
      return fail(err instanceof Error && err.message ? err.message : 'Control request failed');
    }
  }

  async function askConfirm(
    opener: HTMLElement,
    title: string,
    description: string,
    confirmLabel: string,
    tone: 'warn' | 'danger',
  ): Promise<boolean> {
    const ok = await confirmGate({
      title,
      description,
      confirmLabel,
      cancelLabel: 'Cancel',
      tone,
      reversibility: 'one-way',
      signal: sig,
      host: doc.body ?? root,
    });
    if (!ok || sig.aborted) {
      if (!sig.aborted && opener.isConnected) opener.focus({ preventScroll: true });
      return false;
    }
    return true;
  }

  const unparkOne = (tid: string) =>
    sendControl(
      `unpark_task:${tid}`,
      { action: 'unpark_task', task_id: tid },
      { working: `Unparking ${tid}\u2026`, done: `Unparked ${tid}` },
      { unparkedIds: new Set([tid]) },
    );

  async function confirmAndResetBreaker(opener: HTMLElement): Promise<void> {
    const d = getViewData();
    if (!d || busyKey) return;
    const parked = readBreakerFlags(d.lane_health.circuit_breaker).parked;
    const ok = await askConfirm(
      opener,
      'Reset circuit breaker?',
      parked > 0
        ? `Clears the open circuit breaker, resumes dispatch, and unparks eligible canary-parked tasks (${plural(parked, 'parked task')} currently held).`
        : 'Clears the open circuit breaker and resumes automated task dispatch.',
      'Reset breaker',
      'danger',
    );
    if (!ok) return;
    await sendControl(
      'reset_breaker',
      { action: 'reset_breaker', unpark_canary_tasks: true, confirmed: true },
      { working: 'Resetting circuit breaker\u2026', done: 'Circuit breaker reset' },
      { breakerReset: true, dispatchPaused: false },
    );
  }

  async function triggerUnparkAll(opener: HTMLElement): Promise<void> {
    const ids = parkedTaskIds(getViewData()?.lane_health.circuit_breaker);
    if (ids.length === 0) return;
    if (ids.length === 1) {
      await unparkOne(ids[0]!);
      return;
    }
    if (ids.length > PIPELINE_UNPARK_ALL_CONFIRM_THRESHOLD) {
      const ok = await askConfirm(
        opener,
        `Unpark ${ids.length} parked tasks?`,
        `Clears retry parks and requeues ${ids.length} tasks for dispatch.`,
        `Unpark ${ids.length} tasks`,
        'warn',
      );
      if (!ok) return;
    } else if (armedKey !== 'unpark_all') {
      armUnparkAll();
      return;
    }
    await sendControl(
      'unpark_all',
      { action: 'unpark_all', task_ids: ids, confirmed: true },
      { working: `Unparking ${ids.length} tasks\u2026`, done: `Unparked ${ids.length} tasks` },
      { unparkedIds: new Set(ids) },
    );
  }

  function runLaneCmd(cmd: PipelineLaneCmd, btn: HTMLButtonElement): void {
    if (cmd === 'open_agents') { opts.onNavigateUrl('/?view=agents'); return; }
    if (cmd === 'reset_breaker') { void confirmAndResetBreaker(btn); return; }
    if (cmd === 'unpark_parked') { void triggerUnparkAll(btn); return; }
    if (cmd === 'override_promote') {
      focusOverrideNext = true;
      openDrawer({ kind: 'lane', id: 'promote' }, btn, true, true);
      return;
    }
    const map: Record<
      Exclude<PipelineLaneCmd, 'open_agents' | 'reset_breaker' | 'unpark_parked' | 'override_promote'>,
      readonly [Record<string, unknown>, string, string, Parameters<typeof applyOptimisticOverlay>[1]]
    > = {
      pause_dispatch: [{ action: 'pause_dispatch' }, 'Pausing dispatch\u2026', 'Dispatch paused', { dispatchPaused: true }],
      resume_dispatch: [{ action: 'resume_dispatch' }, 'Resuming dispatch\u2026', 'Dispatch resumed', { dispatchPaused: false }],
      kick_submit: [{ action: 'kick_train', lane: 'submit' }, 'Starting Submit lane\u2026', 'Submit lane triggered', null],
      pause_submit: [{ action: 'pause_train', lane: 'submit' }, 'Pausing Submit lane\u2026', 'Submit lane paused', { submitPaused: true }],
      resume_submit: [{ action: 'resume_train', lane: 'submit' }, 'Resuming Submit lane\u2026', 'Submit lane resumed', { submitPaused: false }],
      kick_promote: [{ action: 'kick_train', lane: 'promote' }, 'Starting Promote lane\u2026', 'Promote lane triggered', null],
      pause_promote: [{ action: 'pause_train', lane: 'promote' }, 'Pausing Promote lane\u2026', 'Promote lane paused', { promotePaused: true }],
      resume_promote: [{ action: 'resume_train', lane: 'promote' }, 'Resuming Promote lane\u2026', 'Promote lane resumed', { promotePaused: false }],
    };
    const [payload, working, done, patch] = map[cmd];
    void sendControl(cmd, payload, { working, done }, patch);
  }

  let pendingLaneFocus: { lane: PipelineActiveLaneId; slot: string } | null = null;

  function syncLaneActions(
    lane: PipelineActiveLaneId,
    ref: LaneDomRef,
    specs: readonly PipelineLaneActionSpec[],
  ): void {
    const focused = doc.activeElement;
    const focusedSlot =
      focused instanceof HTMLElement && ref.actions.contains(focused) ? (focused.dataset['laneSlot'] ?? null) : null;
    const pendingSlot =
      pendingLaneFocus?.lane === lane &&
      (!focused || focused === doc.body || focused === doc.documentElement || focused === root)
        ? pendingLaneFocus.slot
        : null;
    if (pendingLaneFocus?.lane === lane) pendingLaneFocus = null;
    const wantSlot = focusedSlot ?? pendingSlot;

    const nodes: HTMLButtonElement[] = [];
    const seen = new Set<string>();
    for (const sp of specs) {
      seen.add(sp.slot);
      let b = ref.actionBtns.get(sp.slot);
      if (!b) {
        b = mkEl(doc, 'button', 'tp-btn tp-lane-btn');
        b.dataset['laneSlot'] = sp.slot;
        b.append(mkIcon(doc, sp.icon), mkEl(doc, 'span', 'tp-lane-btn-label', sp.label));
        const btnRef = b;
        btnRef.addEventListener('click', () => {
          const cmd = btnRef.dataset['laneCmd'] as PipelineLaneCmd | undefined;
          if (cmd) runLaneCmd(cmd, btnRef);
        }, lo);
        ref.actionBtns.set(sp.slot, btnRef);
      }
      const cls =
        sp.variant === 'default' ? 'tp-btn tp-lane-btn' : `tp-btn tp-lane-btn tp-btn-${sp.variant}`;
      if (b.className !== cls) b.className = cls;
      setData(b, 'laneCmd', sp.cmd);
      setData(b, 'armed', sp.armed ? 'true' : null);
      if (b.disabled !== sp.disabled) b.disabled = sp.disabled;
      if (b.title !== sp.title) b.title = sp.title;
      setAttr(b, 'aria-label', sp.ariaLabel);
      setAttr(b, 'aria-busy', sp.busy ? 'true' : null);
      setAttr(b, 'aria-haspopup', sp.opensDialog ? 'dialog' : null);
      const ic = b.firstElementChild;
      if (ic) setAttr(ic, 'name', sp.icon);
      const lbl = b.lastElementChild;
      if (lbl && lbl !== ic) setTxt(lbl, sp.label);
      nodes.push(b);
    }
    for (const slot of [...ref.actionBtns.keys()]) {
      if (!seen.has(slot)) ref.actionBtns.delete(slot);
    }
    setData(ref.cell, 'actionCount', String(nodes.length));
    syncKids(ref.actions, nodes);

    if (!wantSlot) return;
    const match = ref.actionBtns.get(wantSlot);
    if (match?.disabled) {
      pendingLaneFocus = { lane, slot: wantSlot };
    } else if (match) {
      if (doc.activeElement !== match) match.focus({ preventScroll: true });
    } else {
      ref.btn.focus({ preventScroll: true });
    }
  }

  function kvList(rows: ReadonlyArray<readonly [string, string] | null>): HTMLElement {
    const dl = mkEl(doc, 'dl', 'tp-kv');
    for (const r of rows) {
      if (!r) continue;
      dl.append(mkEl(doc, 'dt', 'tp-kv-k', r[0]), mkEl(doc, 'dd', 'tp-kv-v', r[1]));
    }
    return dl;
  }

  function renderDrawerContent(
    d: TasksPipelineData,
    target: PipelineDrawerTarget,
    stages: readonly PipelineStageCardModel[],
    actsMap: Readonly<Record<PipelineActiveLaneId, readonly PipelineLaneActionSpec[]>>,
  ): void {
    const body = mobile ? sheetBody : drawerBody;
    const overlay = mobile ? sheet : drawer;
    const setOverlayTitle = (next: string): void => {
      if (overlay.title !== next) overlay.title = next;
    };
    const activeEl = doc.activeElement;
    if (
      target.kind === 'lane' &&
      target.id === 'promote' &&
      typeof HTMLInputElement !== 'undefined' &&
      activeEl instanceof HTMLInputElement &&
      activeEl.dataset['laneInput'] === 'override-reason' &&
      body.contains(activeEl)
    ) {
      return;
    }
    const mkActionRow = (specs: readonly PipelineLaneActionSpec[]): HTMLElement => {
      const row = mkEl(doc, 'div', 'tp-drawer-actions');
      for (const sp of specs) {
        if (sp.cmd === 'override_promote') continue;
        const b = mkEl(doc, 'button', sp.variant === 'default' ? 'tp-btn' : `tp-btn tp-btn-${sp.variant}`, sp.label);
        b.dataset['laneAction'] = sp.cmd;
        b.disabled = sp.disabled;
        b.title = sp.title;
        b.setAttribute('aria-label', sp.ariaLabel);
        b.addEventListener('click', () => runLaneCmd(sp.cmd, b), lo);
        row.append(b);
      }
      return row;
    };
    const drawerInBatchIds = extractSubmitPrepTaskIds(d.lane_health.submit_lane);
    const mkTaskLinks = (heading: string, rows: readonly PipelineItemRow[]): HTMLElement => {
      const sec = mkEl(doc, 'div', 'tp-drawer-sec');
      sec.append(mkEl(doc, 'h3', 'tp-h3', heading));
      for (const it of rows.slice(0, 8)) {
        const b = mkEl(doc, 'button', 'tp-drawer-task');
        b.dataset['taskId'] = it.id;
        const t = mkEl(doc, 'span', 'tp-drawer-task-title');
        setTaskInlineMarkdown(t, it.title, { allowLinks: false });
        b.append(t, mkEl(doc, 'span', 'tp-muted', it.change_ref ?? formatPipelineItemSearchLabel(it, drawerInBatchIds.has(it.id))));
        b.addEventListener('click', () => {
          closeDrawer(true, false);
          opts.onOpenTask(it.id);
        }, lo);
        sec.append(b);
      }
      return sec;
    };
    const s = d.summary;
    const workerRows: ReadonlyArray<readonly [string, string]> = [
      ['Workers active', fmtCnt(s.workers_active)],
      ['Worker capacity', fmtCnt(s.workers_max)],
      ['Live reviewer actors', fmtCnt(s.reviewers_active)],
    ];

    if (target.kind === 'kpi') {
      if (target.id === 'cycle') {
        setOverlayTitle(`Cycle Time (${d.window})`);
        body.replaceChildren(
          mkEl(
            doc,
            'p',
            'tp-drawer-desc',
            'Elapsed time from task creation to landed completion for tasks finished in this window.',
          ),
          kvList([
            ['Median (p50)', s.cycle_sample_count > 0 ? fmtDur(s.median_cycle_ms) : DASH],
            ['p90', s.cycle_sample_count > 0 ? fmtDur(s.p90_cycle_ms) : DASH],
            ['Samples', String(s.cycle_sample_count)],
            ['Landed in window', String(s.landed_in_window)],
            [
              'Throughput',
              s.landed_in_window > 0 && s.changes_per_hr !== null
                ? `${formatNumber(s.changes_per_hr, { maxDecimals: 2 })}/hr`
                : DASH,
            ],
            s.bottleneck_reason ? ['Bottleneck', s.bottleneck_reason] : null,
          ]),
        );
        return;
      }
      const stModel = stages.find((x) => x.id === target.id)!;
      setOverlayTitle(stModel.label);
      const parts: HTMLElement[] =
        stModel.tone !== 'neutral' && stModel.healthDetail
          ? [mkToneChip(doc, 'tp-notice', stModel.tone, stModel.healthDetail)]
          : [];
      const kvRows: Array<readonly [string, string] | null> = [['Count', String(stModel.count)]];
      if (target.id === 'queued') {
        kvRows.push(...buildQueuedStageDrawerRows(d));
      } else if (target.id === 'in_flight') {
        kvRows.push(['Working tasks', String(s.working)], ['Tasks in review', String(s.in_review)], ...workerRows);
      } else if (target.id === 'approved') {
        const slCfg = Boolean(d.lane_health.submit_lane?.configured);
        kvRows.push(
          ['In batch', slCfg ? String(s.approved_in_batch) : DASH],
          ['Waiting batch', slCfg ? String(s.approved_waiting_batch) : DASH],
          ['Submit lane', slCfg ? d.lane_health.submit_lane!.state : NOT_CFG],
        );
      } else if (target.id === 'promoting') {
        kvRows.push(
          ['Target revision', fmtRev(s.promoting_target_tip)],
          ['Live revision', fmtRev(s.live_promoted_rev)],
          ['Promote lane', d.lane_health.promote_lane?.configured ? d.lane_health.promote_lane.state : NOT_CFG],
        );
      } else {
        kvRows.push(
          ['Landed today', String(s.landed_today)],
          ['Landed last 1h', String(s.landed_last_1h)],
          ['Closed without code', String(s.closed_no_change_in_window)],
          ['Median cycle', s.cycle_sample_count > 0 ? fmtDur(s.median_cycle_ms) : DASH],
        );
      }
      parts.push(kvList(kvRows));
      body.replaceChildren(...parts);
      return;
    }

    const info = describePipelineLane(d, target.id);
    const stageId = PIPELINE_LANE_SPECS.find((sp) => sp[0] === target.id)![2];
    const paired = stages.find((x) => x.id === stageId)!;
    const head: HTMLElement[] = [
      mkToneChip(doc, 'tp-status-chip', info.tone, info.statusLabel),
      mkEl(doc, 'p', 'tp-drawer-desc', info.detail),
      ...(paired.tone !== 'neutral' && paired.healthDetail
        ? [mkToneChip(doc, 'tp-notice', paired.tone, paired.healthDetail)]
        : []),
      mkActionRow(actsMap[target.id]),
    ];

    if (target.id === 'breaker') {
      setOverlayTitle('Dispatch & Circuit Breaker');
      const cb = d.lane_health.circuit_breaker;
      const bf = readBreakerFlags(cb);
      const parts: HTMLElement[] = [
        ...head,
        kvList([
          ['State', info.statusLabel],
          ['Parked tasks', String(bf.parked)],
          ['Stopped tasks', String(bf.stopped)],
          ['Ready queue', String(s.ready)],
        ]),
      ];
      if (cb && cb.parked_items.length > 0) {
        const sec = mkEl(doc, 'div', 'tp-drawer-sec');
        sec.append(mkEl(doc, 'h3', 'tp-h3', `Parked Tasks (${cb.parked_items.length})`));
        const canUnpark = d.capabilities.dispatch_control && !opts.isOffline() && !busyKey;
        for (const pk of cb.parked_items.slice(0, 12)) {
          const row = mkEl(doc, 'div', 'tp-parked-row');
          const openBtn = mkEl(doc, 'button', 'tp-drawer-task', pk.title || pk.task_id);
          openBtn.addEventListener('click', () => {
            closeDrawer(true, false);
            opts.onOpenTask(pk.task_id);
          }, lo);
          const uBtn = mkEl(doc, 'button', 'tp-btn', 'Unpark');
          uBtn.dataset['unparkTask'] = pk.task_id;
          uBtn.disabled = !canUnpark;
          uBtn.addEventListener('click', () => void unparkOne(pk.task_id), lo);
          row.append(openBtn, uBtn);
          sec.append(row);
        }
        parts.push(sec);
      }
      body.replaceChildren(...parts);
      return;
    }

    if (target.id === 'workers') {
      setOverlayTitle('Workers & Reviewers');
      const parts: HTMLElement[] = [
        ...head,
        kvList([...workerRows, ['Working tasks', String(s.working)], ['Tasks in review', String(s.in_review)]]),
      ];
      const inFlight = d.items.filter((i) => resolvePipelineItemPhase(i.stage) === 'in_flight');
      if (inFlight.length > 0) parts.push(mkTaskLinks('In Flight', inFlight));
      body.replaceChildren(...parts);
      return;
    }

    if (target.id === 'submit') {
      const sl = d.lane_health.submit_lane;
      const tr = readTrainSummary(d);
      const mt = tr?.mt ?? null;
      const win = tr?.win ?? d.window;
      const batchesFirst = target.section === 'batches' || Boolean(target.batchId);
      setOverlayTitle(target.batchId ? `Submit Lane \u00b7 Batch #${target.batchId}` : 'Submit Lane');
      const stateKv = kvList([
        ['State', sl?.configured ? sl.state : NOT_CFG],
        ['Approved queued', String(sl?.queued ?? s.approved)],
        ['In batch', sl?.configured ? String(sl.in_batch) : DASH],
        ['Waiting batch', sl?.configured ? String(sl.waiting_batch) : DASH],
        sl?.pause_reason ? ['Pause reason', sl.pause_reason] : null,
        sl?.configured && sl.consecutive_errors > 0
          ? ['Consecutive errors', String(sl.consecutive_errors)]
          : null,
      ]);
      const stateParts: HTMLElement[] = [stateKv];
      if (sl?.last_error) stateParts.push(mkEl(doc, 'pre', 'tp-error-pre', sl.last_error));
      const approvedItems = d.items.filter((i) => resolvePipelineItemPhase(i.stage) === 'approved');
      if (approvedItems.length > 0) stateParts.push(mkTaskLinks('Queued for Submit', approvedItems));

      const batchSec = mkEl(doc, 'div', 'tp-drawer-sec');
      batchSec.dataset['laneSection'] = 'batch-history';
      const passText = !tr
        ? DASH
        : tr.asm === 0
          ? `${DASH} (0 batches assembled)`
          : mt?.pass_pct != null
            ? `${formatNumber(mt.pass_pct, { maxDecimals: 1 })}% (${tr.sub} / ${tr.asm})`
            : DASH;
      batchSec.append(
        mkEl(doc, 'h3', 'tp-h3', `Batch History (${win})`),
        kvList([
          ['Batch pass rate', passText],
          ['Batches assembled', fmtCnt(tr?.asm ?? null)],
          ['Batches submitted', fmtCnt(tr?.sub ?? null)],
          ['Batches promoted', fmtCnt(tr?.prom ?? null)],
          ['Conflict peels', tr ? plural(mt!.tasks_peeled, 'task') : DASH],
          mt?.last_batch_id ? ['Last batch', `#${mt.last_batch_id}`] : null,
          mt && (mt.last_verify_ms !== null || mt.last_promote_ms !== null)
            ? [
                'Stage timings',
                `prep ${fmtDur(mt.last_prep_ms)} \u00b7 verify ${fmtDur(mt.last_verify_ms)} \u00b7 submit ${fmtDur(mt.last_submit_ms)} \u00b7 promote ${fmtDur(mt.last_promote_ms)}`,
              ]
            : null,
        ]),
      );
      if (sl && sl.batches.length > 0) {
        for (const b of sl.batches.slice(0, 6)) {
          const line = mkEl(
            doc,
            'div',
            'tp-batch-row',
            `#${b.batch_id} \u00b7 ${b.phase} \u00b7 ${plural(b.count || b.task_ids.length, 'task')}`,
          );
          if (target.batchId === b.batch_id) line.dataset['selected'] = 'true';
          batchSec.append(line);
        }
      }
      const batchParts: HTMLElement[] = [batchSec];
      const recent = d.items.filter((i) => {
        const ph = resolvePipelineItemPhase(i.stage);
        return ph === 'promoting' || ph === 'landed';
      });
      if (recent.length > 0) batchParts.push(mkTaskLinks('Recent Changes', recent));

      body.replaceChildren(...head, ...(batchesFirst ? [...batchParts, ...stateParts] : [...stateParts, ...batchParts]));
      return;
    }

    // Promote lane
    setOverlayTitle('Promote Lane');
    const pl = d.lane_health.promote_lane;
    const parts: HTMLElement[] = [
      ...head,
      kvList([
        ['State', pl?.configured ? pl.state : NOT_CFG],
        ['Promoting', String(pl?.promoting ?? s.submitted)],
        ['Target revision', fmtRev(pl?.target_tip)],
        ['Live revision', fmtRev(pl?.live_promoted_rev)],
        pl?.blocked_culprit_rev ? ['Blocked culprit', `@${pl.blocked_culprit_rev}`] : null,
        pl?.pause_reason ? ['Pause reason', pl.pause_reason] : null,
      ]),
    ];
    if (pl?.last_error) parts.push(mkEl(doc, 'pre', 'tp-error-pre', pl.last_error));
    if (pl?.configured && pl.blocked_culprit_rev !== null) {
      const culprit = pl.blocked_culprit_rev;
      const ovSec = mkEl(doc, 'div', 'tp-drawer-sec tp-override-box');
      ovSec.dataset['laneSection'] = 'override-culprit';
      ovSec.append(
        mkEl(doc, 'h3', 'tp-h3', `Override Culprit @${culprit}`),
        mkEl(
          doc,
          'p',
          'tp-muted',
          'Provide an explicit audit reason to bypass the blocked culprit and retry promotion.',
        ),
      );
      const inp = mkEl(doc, 'input', 'tp-input');
      inp.type = 'text';
      inp.dataset['laneInput'] = 'override-reason';
      inp.placeholder = `Reason to override @${culprit}\u2026`;
      inp.setAttribute('aria-label', `Reason to override blocked culprit @${culprit}`);
      inp.value = overrideDraft;
      const ovBtn = mkEl(doc, 'button', 'tp-btn tp-btn-danger', 'Override & Promote');
      ovBtn.dataset['laneAction'] = 'confirm_override_promote';
      const canOv = () =>
        pl.controls_enabled &&
        d.capabilities.train_control &&
        !pl.paused &&
        !opts.isOffline() &&
        !busyKey &&
        overrideDraft.trim().length > 0;
      ovBtn.disabled = !canOv();
      inp.addEventListener('input', () => {
        overrideDraft = inp.value;
        ovBtn.disabled = !canOv();
      }, lo);
      ovBtn.addEventListener('click', () => {
        const reason = overrideDraft.trim();
        if (!reason) {
          workingToasts.emit({ title: 'Enter a reason to override the blocked culprit.', tone: 'warn' });
          return;
        }
        void (async () => {
          const confirmed = await askConfirm(
            ovBtn,
            `Override promote block at @${culprit}?`,
            `Forces a promote attempt past quarantined culprit @${culprit} (reason: \u201c${reason}\u201d). Canary verification still runs before cutover.`,
            `Override @${culprit}`,
            'danger',
          );
          if (!confirmed) return;
          const ok = await sendControl(
            'kick_promote',
            { action: 'kick_train', lane: 'promote', override_culprit_rev: culprit, reason, confirmed: true },
            { working: `Overriding @${culprit}\u2026`, done: `Overrode @${culprit} and started Promote` },
            { culpritCleared: true },
          );
          if (ok) overrideDraft = '';
        })();
      }, lo);
      ovSec.append(inp, ovBtn);
      parts.push(ovSec);
    }
    const promotingItems = d.items.filter((i) => resolvePipelineItemPhase(i.stage) === 'promoting');
    if (promotingItems.length > 0) parts.push(mkTaskLinks('Promoting Now', promotingItems));
    body.replaceChildren(...parts);
  }

  function renderTrends(d: TasksPipelineData): void {
    const s = d.summary;
    const subTxt = s.bottleneck_reason ? `${d.window} \u00b7 ${s.bottleneck_reason}` : `Window: ${d.window}`;
    setTxt(trendsSub, subTxt);
    if (trendsSub.title !== subTxt) trendsSub.title = subTxt;
    setTxt(prP.stat, `${s.active_wip} active`);
    setTxt(
      tpP.stat,
      s.landed_in_window > 0 && s.changes_per_hr !== null
        ? `${formatNumber(s.changes_per_hr, { maxDecimals: 1 })}/hr \u00b7 ${s.landed_in_window} landed`
        : s.landed_in_window > 0
          ? `${s.landed_in_window} landed`
          : DASH,
    );
    const stageMap = new Map(d.stages.map((st) => [st.id, st]));
    let maxDwell = 0;
    for (const [sid] of STAGE_SERIES) {
      const st = stageMap.get(sid);
      const v = st && st.sample_count > 0 ? (st.p90_dwell_ms ?? st.median_dwell_ms ?? 0) : 0;
      if (v > maxDwell) maxDwell = v;
    }
    for (const [sid] of STAGE_SERIES) {
      const ref = dwellRefs.get(sid)!;
      const st = stageMap.get(sid);
      const hasSamples = Boolean(st && st.sample_count > 0 && st.median_dwell_ms !== null);
      const v = hasSamples ? (st!.p90_dwell_ms ?? st!.median_dwell_ms ?? 0) : 0;
      const pct = maxDwell > 0 && v > 0 ? Math.max(4, Math.round((v / maxDwell) * 100)) : 0;
      ref.fill.style.inlineSize = `${pct}%`;
      setData(ref.row, 'bottleneck', s.bottleneck_stage === sid ? 'true' : null);
      setTxt(
        ref.stat,
        hasSamples ? `${fmtDur(st!.median_dwell_ms, true)} / ${fmtDur(st!.p90_dwell_ms, true)}` : DASH,
      );
    }

    const pb = d.pressure_buckets;
    const tb = d.throughput_buckets;
    const plotKey = `${d.window}:${pb.length}:${pb.map((b) => b.total).join(',')}:${tb.length}:${tb.map((b) => `${b.total}@${b.rate_per_hr}`).join(',')}`;
    if (plotKey === lastPlotKey) return;
    lastPlotKey = plotKey;

    const hasPressure = pb.length >= 2 && pb.some((b) => b.total > 0);
    prP.plot.hidden = !hasPressure;
    prP.empty.hidden = hasPressure;
    if (hasPressure) {
      const xs = pb.map((_, i) => i);
      const pMarks: PlotMark[] = [];
      for (const [sid, slbl, tone] of STAGE_SERIES) {
        const ys = pb.map((b) => b.by_stage[sid] ?? 0);
        if (ys.some((y) => y > 0)) {
          pMarks.push({ type: 'line', data: { x: xs, y: ys }, x: 'x', y: 'y', label: slbl, tone });
        }
      }
      prP.plot.x = { tickFormat: (v: number) => pb[Math.round(v)]?.label ?? '' };
      prP.plot.y = { domain: [0, Math.max(1, ...pb.map((b) => b.total))], grid: true };
      prP.plot.marks = pMarks;
    }

    const hasTp = tb.length >= 2 && tb.some((b) => b.total > 0);
    tpP.plot.hidden = !hasTp;
    tpP.empty.hidden = hasTp;
    if (hasTp) {
      const xs = tb.map((_, i) => i);
      const rates = tb.map((b) => b.rate_per_hr);
      const rolling = tb.map((b) => b.rolling_avg_per_hr);
      tpP.plot.x = { tickFormat: (v: number) => tb[Math.round(v)]?.label ?? '' };
      tpP.plot.y = { domain: [0, Math.max(1, ...rates, ...rolling)], grid: true };
      tpP.plot.marks = [
        { type: 'bar', data: { x: xs, y: rates }, x: 'x', y: 'y', label: 'Landed/hr', tone: 'accent' },
        { type: 'line', data: { x: xs, y: rolling }, x: 'x', y: 'y', label: 'Rolling avg', tone: 'ok' },
      ];
    }
  }

  function showStateCard(variant: 'empty' | 'error' | 'offline', heading: string, desc: string, extra?: HTMLElement): void {
    setLoadState(variant);
    stateSlot.hidden = false;
    const card = doc.createElement('imp-state-card') as ImpStateCard;
    card.kind = variant;
    card.title = heading;
    card.description = desc;
    stateSlot.replaceChildren(...(extra ? [card, extra] : [card]));
  }

  function render(): void {
    if (!active) return;
    setData(root, 'mobile', mobile ? 'true' : null);
    for (const [w, b] of winBtns) setAttr(b, 'aria-pressed', String(route.window === w));
    const filtered = hasFilters();
    clearFilterBtn.hidden = !filtered;

    const { data: d, outboxProj } = resolveViewState();
    if (!d) {
      mainStack.hidden = true;
      closeOverlays();
      if (opts.isOffline() && !loading) {
        showStateCard('offline', 'Pipeline not cached yet', 'Reconnect to load task pipeline stages, lanes, and trends.');
        return;
      }
      if (errorMsg && !loading) {
        const retry = mkEl(doc, 'button', 'tp-btn tp-btn-primary', 'Retry');
        retry.addEventListener('click', () => void loadPipeline({ force: true, bypassEtag: true }), lo);
        showStateCard('error', 'Could not load pipeline', errorMsg, retry);
        return;
      }
      if (loading && skel.ready()) {
        setLoadState('skeleton');
        stateSlot.hidden = false;
        if (!stateSlot.querySelector('[data-part="pipeline-skeleton"]')) {
          const skWrap = mkEl(doc, 'div', 'tp-skel-wrap', undefined, 'pipeline-skeleton');
          skWrap.setAttribute('aria-hidden', 'true');
          fillSkeletonSlot(doc, skWrap, true, ['band', 'list', 'trends']);
          stateSlot.replaceChildren(skWrap);
        }
      } else {
        setLoadState('quiet');
        stateSlot.hidden = true;
        stateSlot.replaceChildren();
      }
      return;
    }

    if (!stateSlot.hidden) stateSlot.hidden = true;
    if (stateSlot.firstChild) stateSlot.replaceChildren();
    mainStack.hidden = false;
    setLoadState('content');
    setData(root, 'flywheelEnabled', d.capabilities.flywheel_enabled ? 'true' : 'false');

    // Source selector (shown only when >1 source or active server source scope filter)
    const serverSrc = serverSourceOfScope(route.scope);
    if (d.sources.length > 1 || serverSrc) {
      sourceSelect.hidden = false;
      sourceSelect.options = [
        { value: 'all', label: 'All sources' },
        ...d.sources.map((sr) => ({ value: sr.id, label: sr.label })),
      ];
      const wantVal = serverSrc || 'all';
      if (sourceSelect.value !== wantVal) sourceSelect.value = wantVal;
    } else {
      sourceSelect.hidden = true;
    }

    // Band 1: 5 Stage Chevrons
    const stages = buildPipelineStages(d);
    for (const st of stages) {
      const ref = stageRefs.get(st.id)!;
      const selected = route.stage === st.id;
      setData(ref.tile, 'state', st.state);
      setData(ref.tile, 'tone', st.tone);
      setData(ref.tile, 'selected', selected ? 'true' : null);
      setAttr(ref.btn, 'aria-pressed', String(selected));
      setAttr(ref.btn, 'aria-label', st.ariaLabel);
      const btnTitle = st.healthDetail ? `${st.ariaLabel} ${DASH} ${st.healthDetail}` : st.ariaLabel;
      if (ref.btn.title !== btnTitle) ref.btn.title = btnTitle;
      setTxt(ref.fullLbl, mobile && st.id === 'landed' ? st.shortLabel : st.label);
      setTxt(ref.shortLbl, st.shortLabel);
      setTxt(ref.count, String(st.count));
      const hasFlag = st.tone !== 'neutral' && Boolean(st.flagLabel);
      ref.flag.hidden = !hasFlag;
      setData(ref.dot, 'tone', hasFlag ? st.tone : null);
      setTxt(ref.reason, hasFlag ? st.flagLabel! : '');
      setTxt(ref.sub, st.sub);
      const infoLbl = `Explain ${st.label}`;
      setAttr(ref.infoBtn, 'aria-label', infoLbl);
      if (ref.infoBtn.title !== infoLbl) ref.infoBtn.title = infoLbl;
      setAttr(ref.infoBtn, 'aria-expanded', String(drawerTarget?.kind === 'kpi' && drawerTarget.id === st.id));
    }

    // Band 1 bottom: 1:1 Engine Lanes + Cycle under Landed
    const laneActions = buildPipelineLaneActions({
      data: d,
      offline: opts.isOffline(),
      busyKey,
      armedKey,
      hasNavigate: true,
      agentsAvailable: isAgentsViewAvailable(doc),
    });
    for (const [id, label] of PIPELINE_LANE_SPECS) {
      const info = describePipelineLane(d, id);
      const ref = laneRefs.get(id)!;
      const isOpen = drawerTarget?.kind === 'lane' && drawerTarget.id === id;
      setData(ref.dot, 'tone', info.tone);
      setData(ref.btn, 'tone', info.tone);
      setData(ref.cell, 'tone', info.tone);
      setData(ref.cell, 'configured', info.configured ? 'true' : 'false');
      setData(ref.btn, 'drawerOpen', isOpen ? 'true' : null);
      setData(ref.cell, 'drawerOpen', isOpen ? 'true' : null);
      setAttr(ref.btn, 'aria-expanded', String(isOpen));
      setAttr(ref.btn, 'aria-label', `${label}: ${info.fullVal}`);
      if (ref.btn.title !== info.detail) ref.btn.title = info.detail;
      setTxt(ref.name, label);
      setTxt(ref.val, mobile ? info.shortVal : info.fullVal);
      syncLaneActions(id, ref, laneActions[id]);
    }
    const cycHead = `Cycle (${d.window})`;
    const hasCyc = d.summary.cycle_sample_count > 0;
    const cycP50 = hasCyc ? fmtDur(d.summary.median_cycle_ms) : DASH;
    const cycP90 = hasCyc ? fmtDur(d.summary.p90_cycle_ms) : DASH;
    const cycFull = hasCyc ? `${cycP50} \u00b7 p90 ${cycP90}` : DASH;
    setTxt(cycleName, mobile ? 'Cycle' : cycHead);
    setTxt(cycleVal, mobile ? (hasCyc ? fmtDur(d.summary.median_cycle_ms, true) : DASH) : cycFull);
    setTxt(cycleSub, hasCyc ? `p90\n${fmtDur(d.summary.p90_cycle_ms, true)}` : '');
    const cycAria = `${cycHead}: ${cycFull}`;
    setAttr(cycleBtn, 'aria-label', cycAria);
    if (cycleBtn.title !== cycAria) cycleBtn.title = cycAria;
    const cycOpen = drawerTarget?.kind === 'kpi' && drawerTarget.id === 'cycle';
    setAttr(cycleBtn, 'aria-expanded', String(cycOpen));
    setData(cycleCell, 'drawerOpen', cycOpen ? 'true' : null);

    const showLeaf = Boolean(d.stage_counts && d.source === 'all' && d.executor === 'all');
    leafStrip.hidden = !showLeaf;
    if (showLeaf && d.stage_counts) renderLeafCountsSummary(leafStrip, formatLeafCountsSummary(d.stage_counts, d.hold_counts));

    // Band 2: Pipeline Items (1:1 phase tabs driven solely by route.stage)
    const activeNy = opts.getNeedsYou?.() ?? null;
    const viewer = opts.getViewer?.();
    const itemsProj = projectPipelineItems(d, {
      stage: route.stage,
      q: route.q,
      scope: route.scope,
      ...(route.status ? { status: route.status } : {}),
      ...(route.filter ? { filter: route.filter } : {}),
      stages,
      needsYou: activeNy,
      ...(viewer ? { viewer } : {}),
    });
    setTxt(itemsHeading, itemsProj.heading);
    setTxt(itemsCount, String(itemsProj.displayCount));
    itemsNote.style.marginInlineStart = mobile ? 'auto' : '';
    itemsNote.hidden = itemsProj.note.length === 0;
    setTxt(itemsNote, itemsProj.note);
    if (itemsNote.title !== itemsProj.note) itemsNote.title = itemsProj.note;

    for (const tab of itemsProj.tabs) {
      const b = itemTabBtns.get(tab.id)!;
      const sel = tab.id === itemsProj.activeTab;
      setTxt(b, `${tab.label} ${tab.count}`);
      setAttr(b, 'aria-selected', String(sel));
      b.tabIndex = sel ? 0 : -1;
    }
    if (itemsProj.activeTab !== lastActiveItemsTab) {
      lastActiveItemsTab = itemsProj.activeTab;
      const activeTabEl = itemTabBtns.get(itemsProj.activeTab);
      if (activeTabEl && itemsTabs.scrollWidth > itemsTabs.clientWidth + 1) {
        activeTabEl.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
      }
    }

    const visibleNyIds = visibleNyTaskIds;
    const bucketRows = itemsProj.rows;
    const shown = bucketRows.slice(0, itemsLimit);
    const rowEls: HTMLButtonElement[] = [];
    for (const it of shown) {
      const cacheKey = it.storeId ? `${it.storeId}\0${it.id}` : it.id;
      let ref = itemDomCache.get(cacheKey);
      if (!ref) {
        const row = mkEl(doc, 'button', 'tp-item-row');
        row.dataset['pipelineItem'] = it.id;
        row.dataset['taskId'] = it.id;
        if (it.storeId) row.dataset['storeId'] = it.storeId;
        const pri = mkEl(doc, 'span', 'tp-item-pri');
        const title = mkEl(doc, 'span', 'tp-item-title');
        title.style.display = 'inline-flex';
        title.style.alignItems = 'center';
        title.style.gap = '6px';
        const titleText = mkEl(doc, 'span', 'tp-item-title-text');
        titleText.style.minInlineSize = '0';
        titleText.style.overflow = 'hidden';
        titleText.style.textOverflow = 'ellipsis';
        titleText.style.whiteSpace = 'nowrap';
        title.append(titleText);
        const meta = mkEl(doc, 'span', 'tp-item-meta');
        const stage = mkEl(doc, 'span', 'tp-item-stage');
        row.append(pri, title, meta, stage);
        const createdRef: ItemDomRef = {
          row,
          pri,
          title,
          titleText,
          stage,
          meta,
          outboxBadge: null,
          taskId: it.id,
          ...(it.storeId ? { storeId: it.storeId } : {}),
        };
        row.addEventListener('click', () => {
          opts.onOpenTask(createdRef.taskId, createdRef.row.dataset['navKey'], createdRef.storeId);
        }, lo);
        ref = createdRef;
        itemDomCache.set(cacheKey, ref);
      }
      const needPipeKey = Boolean(multiSpaceActive || it.storeId || visibleNyIds?.has(it.id));
      const navKey = needPipeKey
        ? (it.storeId ? `pipe:${it.storeId}:${it.id}` : `pipe:${it.id}`)
        : `task:${it.id}`;
      setData(ref.row, 'navKey', navKey);
      setData(ref.row, 'taskId', it.id);
      setData(ref.row, 'storeId', it.storeId ?? null);
      const isSel = route.task === it.id && (!route.store || !it.storeId || route.store === it.storeId);
      setData(ref.row, 'selected', isSel ? 'true' : null);
      ref.row.classList.toggle('is-selected', isSel);
      setData(ref.row, 'stage', resolvePipelineItemPhase(it.stage));
      setAttr(ref.row, 'aria-current', isSel ? 'true' : null);
      const pri = Math.max(0, Math.min(4, it.priority));
      setData(ref.pri, 'tone', priorityTone(pri));
      setTxt(ref.pri, `P${pri}`);
      setTaskInlineMarkdown(ref.titleText, it.title, { allowLinks: false });
      if (multiSpaceMod && it.isShared && it.storeId) {
        multiSpaceMod.attachTaskSpaceBadge(doc, ref.title, it, route.store);
        const sb = ref.title.querySelector<HTMLElement>(':scope > [data-space-badge="true"]');
        if (sb) sb.style.flexShrink = '0';
      } else {
        ref.title.querySelector<HTMLElement>(':scope > [data-space-badge="true"]')?.remove();
      }
      const obBadge = resolvePipelineOutboxBadge(it, outboxProj);
      if (obBadge) {
        let el = ref.outboxBadge;
        if (!el) {
          el = createCommitBadgeEl(doc, obBadge);
          el.style.flexShrink = '0';
          ref.outboxBadge = el;
        } else {
          if (el.tone !== obBadge.tone) el.tone = obBadge.tone;
          setData(el, 'commitState', obBadge.state);
          setTxt(el, obBadge.label);
        }
        if (el.parentNode !== ref.title) ref.title.append(el);
      } else if (ref.outboxBadge) {
        ref.outboxBadge.remove();
        ref.outboxBadge = null;
      }
      const badge = describePipelineItemBadge(it, {
        activeTab: itemsProj.activeTab,
        inBatch: itemsProj.inBatchIds.has(it.id),
      });
      setData(ref.stage, 'tone', badge.tone);
      setData(ref.stage, 'holdState', it.block_category ?? (it.external_hold ? 'held_external' : null));
      setTxt(ref.stage, badge.label);
      const metaParts: string[] = [it.id];
      if (it.external_hold) metaParts.push(it.external_hold.target);
      if (it.change_ref) metaParts.push(it.change_ref);
      if (it.blocks_count > 0) metaParts.push(`blocks ${it.blocks_count}`);
      if (it.age_ms > 0) metaParts.push(fmtDur(it.age_ms));
      setTxt(ref.meta, metaParts.join(' \u00b7 '));
      rowEls.push(ref.row);
    }
    syncKids(itemsList, rowEls);
    itemsList.hidden = rowEls.length === 0;
    itemsEmpty.hidden = rowEls.length > 0;
    if (rowEls.length === 0) {
      if (!itemsEmptyCard) {
        itemsEmptyCard = doc.createElement('imp-state-card') as ImpStateCard;
        itemsEmptyCard.kind = 'empty';
        itemsEmptyCard.className = 'imp-tasks-empty-state';
        itemsEmptyCard.style.inlineSize = '100%';
        itemsEmptyClear = mkEl(doc, 'button', 'tp-btn', 'Clear filters');
        itemsEmptyClear.dataset['action'] = 'clear-pipeline-empty-filters';
        itemsEmptyClear.addEventListener('click', () => clearFilters(), lo);
        itemsEmpty.replaceChildren(itemsEmptyCard);
      }
      const stFilter = (route.status ?? '').trim().toLowerCase();
      const hasNonStageFilter = Boolean(
        route.scope || (stFilter && stFilter !== 'all') || (route.filter ?? '').trim() || route.q.trim(),
      );
      const emptyTitle = hasNonStageFilter
        ? 'No pipeline items match the active filters.'
        : route.stage
          ? `No tasks in ${itemsProj.heading}.`
          : 'No tasks in the pipeline yet.';
      const emptyDesc = filtered
        ? 'Try adjusting or clearing the active filters.'
        : 'New tasks will appear here as they enter the pipeline.';
      if (itemsEmptyCard.title !== emptyTitle) itemsEmptyCard.title = emptyTitle;
      if (itemsEmptyCard.description !== emptyDesc) itemsEmptyCard.description = emptyDesc;
      if (itemsEmptyClear) {
        if (filtered) {
          if (itemsEmptyClear.parentNode !== itemsEmptyCard) itemsEmptyCard.append(itemsEmptyClear);
          itemsEmptyClear.hidden = false;
        } else {
          itemsEmptyClear.remove();
        }
      }
    }
    const rem = bucketRows.length - shown.length;
    itemsMoreBtn.hidden = rem <= 0;
    if (rem > 0) setTxt(itemsMoreBtn, `Show more (${rem})`);

    // Band 3: Trends & Dwell
    renderTrends(d);

    // Drawer / Sheet sync
    if (drawerTarget) {
      renderDrawerContent(d, drawerTarget, stages, laneActions);
      const want = mobile ? sheet : drawer;
      const other = mobile ? drawer : sheet;
      setOverlayOpen(other, false);
      setOverlayOpen(want, true);
    } else {
      closeOverlays();
    }

    // Optional section deep-link scroll (and one-shot expand for section=trends)
    if (route.section && route.section !== lastScrolledSection) {
      lastScrolledSection = route.section;
      if (route.section === 'trends' && !trendsCard.open) trendsCard.open = true;
      const secEl = route.section === 'items' ? itemsCard : route.section === 'trends' ? trendsCard : null;
      secEl?.scrollIntoView?.({ block: 'nearest' });
    } else if (!route.section) {
      lastScrolledSection = '';
    }
  }

  function applyRaw(raw: JsonValue, etag: string | null): boolean {
    const parsed = parseTasksPipelineResponse(raw);
    if (!parsed) return false;
    baseData = parsed;
    activeEtag = etag;
    activeRaw = raw;
    errorMsg = null;
    return true;
  }

  async function loadPipeline(
    loadOpts: { readonly force?: boolean; readonly bypassEtag?: boolean } = {},
  ): Promise<void> {
    if (sig.aborted || !active || opts.isAuthRequired?.()) return;
    suppressedUntilReload = false;
    const scope = opts.getScope();
    const cache = opts.getOfflineCache();
    const win = route.window;
    const src = serverSourceOfScope(route.scope);
    const routeStore = (route.store ?? '').trim();
    const effStoreId = routeStore || (scope.storeId && scope.storeId !== 'default' ? scope.storeId : undefined);
    const fetchKey = `${scope.key}|${win}|${src}|${routeStore}`;
    if (inFlightPromise && inFlightKey === fetchKey && !loadOpts.bypassEtag) {
      return inFlightPromise;
    }
    if (!loadOpts.force && fetchKey === loadedFetchKey && baseData) {
      render();
      return;
    }
    const cacheKey = tasksPipelineCacheKey(win, src, effStoreId ?? scope.storeId);
    const keyChanged = fetchKey !== loadedFetchKey;
    if (keyChanged) {
      activeEtag = null;
      activeRaw = undefined;
    }
    // Synchronous frame-0 SWR lookup (zero skeleton flash on warm tab switch or window toggle).
    const syncHit = peekTasksPage(client, cache, cacheKey, scope);
    const hadSyncHit = Boolean(syncHit && applyRaw(syncHit.raw, syncHit.etag));
    if (keyChanged && !hadSyncHit) {
      baseData = null;
    }
    loadedFetchKey = fetchKey;

    reqAc?.abort();
    const myAc = new AbortController();
    reqAc = myAc;
    const mySeq = ++reqSeq;
    const epochAtStart = getTasksCacheEpoch(client);
    loading = true;
    errorMsg = null;
    skel.clear();
    skel.sync(!getViewData());
    render();

    const stale = () => sig.aborted || myAc.signal.aborted || mySeq !== reqSeq || getTasksCacheEpoch(client) !== epochAtStart;
    const summaryPromise = fetchSummaryIfNeeded(scope, cache, Boolean(loadOpts.bypassEtag));
    const eagerNy = shouldFetchNeedsYou(opts.getSummary?.() ?? null);
    const eagerNyPromise = eagerNy ? fetchNeedsYou(scope, cache, Boolean(loadOpts.bypassEtag)) : Promise.resolve();
    const reconcileSummaryAndNy = async (): Promise<void> => {
      const [sumSnap] = await Promise.all([summaryPromise, eagerNyPromise]);
      if (stale()) return;
      if (sumSnap !== null && opts.onSummary?.(sumSnap)) return;
      const effSum = opts.getSummary?.() ?? sumSnap;
      const wantNy = shouldFetchNeedsYou(effSum);
      if (wantNy && !eagerNy) {
        await fetchNeedsYou(scope, cache, Boolean(loadOpts.bypassEtag));
      } else if (!wantNy && nyLoaded && effSum !== null) {
        nyLoaded = false;
        opts.onNeedsYouData?.(null);
      }
    };
    const run = (async (): Promise<void> => {
    try {
      // Async L2 IDB fallback if L1/peekPage missed.
      if (!hadSyncHit && cache) {
        const asyncHit = await getTasksPage(cache, cacheKey, scope);
        if (stale()) return;
        if (asyncHit && !baseData && applyRaw(asyncHit.raw, asyncHit.etag)) render();
      }
      if (opts.isOffline()) {
        loading = false;
        render();
        return;
      }
      const tzOffsetMin = -new Date().getTimezoneOffset();

      // Lazy multi-space federation: 0 import of tasks_multi_space.js when single-space and !route.store.
      const stSpaces = opts.getStateSpaces?.();
      const gCfg = (globalThis as { readonly __impDirectStoreConfig?: { readonly stores?: readonly unknown[] } }).__impDirectStoreConfig;
      const maybeMulti =
        (Array.isArray(stSpaces) && stSpaces.length >= 2) ||
        (Array.isArray(gCfg?.stores) && gCfg.stores.length >= 2) ||
        Boolean(routeStore);
      if (maybeMulti) {
        const ms = multiSpaceMod ?? (multiSpaceMod = await import('./tasks_multi_space.js'));
        if (stale()) return;
        const spaces = await ms.discoverTaskSpaces({ client, stateSpaces: stSpaces ?? null, signal: myAc.signal });
        if (stale()) return;
        if (spaces.length >= 2) {
          const primarySpace = spaces.find((s) => s.isPrimary) ?? spaces[0]!;
          const primaryId = routeStore || primarySpace.id;
          const multiRes = await ms.fetchMultiSpacePipeline<TasksPipelineData>({
            spaces,
            ...(routeStore ? { activeSpaceId: routeStore } : {}),
            cachedByStore: multiSpaceCache,
            onRevokeStore: (sid: string) => { multiSpaceCache.delete(sid); },
            signal: myAc.signal,
            fetchSpace: async (sp, spSig) => {
              const spUrl = buildTasksPipelineUrl({
                window: win,
                ...(src ? { source: src } : {}),
                tzOffsetMin,
                storeId: sp.id,
              });
              const spScope: TasksCacheScope = { ...scope, storeId: sp.id, key: `${scope.key}:${sp.id}` };
              const spRes = await singleFlightTasksGet(client, spUrl, {
                scope: spScope,
                cache,
                signal: spSig,
                directStore: { autoDetect: true, storeId: sp.id, ...(sp.url ? { storeBaseUrl: sp.url } : {}) },
                ...(loadOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
              });
              const parsed = parseTasksPipelineResponse(spRes.raw);
              if (parsed) multiSpaceCache.set(sp.id, parsed);
              return parsed;
            },
          });
          if (stale()) return;
          multiSpaceActive = true;
          lastPrimarySpaceId = primaryId;
          opts.onDegradedStores?.(multiRes.degraded_stores, ms);
          loading = false;
          skel.clear();
          const merged = mergeMultiSpacePipelines(multiRes.entries, primaryId);
          if (merged) {
            baseData = merged;
            activeEtag = null;
            activeRaw = undefined;
            errorMsg = null;
          } else if (!baseData) {
            errorMsg = 'All spaces are currently unavailable.';
          }
          render();
          opts.onSearchInvalidate?.();
          await reconcileSummaryAndNy();
          return;
        }
        multiSpaceActive = false;
        lastPrimarySpaceId = '';
        opts.onDegradedStores?.([]);
      } else if (multiSpaceActive) {
        multiSpaceActive = false;
        lastPrimarySpaceId = '';
        opts.onDegradedStores?.([]);
      }

      const url = buildTasksPipelineUrl({
        window: win,
        ...(src ? { source: src } : {}),
        tzOffsetMin,
        ...(effStoreId ? { storeId: effStoreId } : {}),
      });
      const res = await singleFlightTasksGet(client, url, {
        scope,
        cache,
        signal: myAc.signal,
        etag: loadOpts.bypassEtag ? null : activeEtag,
        ...(activeRaw !== undefined ? { cachedRaw: activeRaw } : {}),
        ...(loadOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
        ...(opts.directStore !== undefined ? { directStore: opts.directStore } : {}),
      });
      if (stale()) return;
      loading = false;
      skel.clear();
      if (!res.notModified) {
        if (!applyRaw(res.raw, res.etag)) {
          throw new TaskApiError('Invalid pipeline response payload.', { status: 500 });
        }
        void putTasksPage(client, cache, scope, {
          key: cacheKey,
          scopeKey: tasksPipelineScopeKey(effStoreId ?? scope.storeId),
          kind: 'snap',
          raw: res.raw,
          etag: res.etag,
          expectedEpoch: epochAtStart,
          ...(res.serverSeq !== null ? { asOfSeq: res.serverSeq } : {}),
        });
      } else if (res.etag) {
        activeEtag = res.etag;
      }
      errorMsg = null;
      render();
      opts.onSearchInvalidate?.();
      await reconcileSummaryAndNy();
      stopWarm();
      if (baseData?.warming && active) {
        warmTimer = setTimeout(() => {
          warmTimer = null;
          if (!sig.aborted && active) void loadPipeline({ force: true });
        }, 600);
      }
    } catch (err) {
      if (stale()) return;
      loading = false;
      skel.clear();
      if (err instanceof TaskApiError && err.aborted) return;
      if (!baseData) {
        errorMsg = isTaskNetworkError(err)
          ? 'Network unavailable.'
          : err instanceof Error && err.message
            ? err.message
            : 'Failed to load pipeline.';
      }
      render();
    } finally {
      if (reqAc === myAc) {
        reqAc = null;
        inFlightKey = '';
        inFlightPromise = null;
      }
    }
    })();
    if (reqAc === myAc) {
      inFlightKey = fetchKey;
      inFlightPromise = run;
    }
    return run;
  }

  function revealTaskRowLocal(taskId: string): HTMLElement | null {
    const esc = (v: string): string =>
      typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
    const findExisting = (): HTMLElement | null =>
      itemsList.querySelector<HTMLElement>(`[data-task-id="${esc(taskId)}"]`);
    let hit = findExisting();
    if (hit) return hit;
    const d = getViewData();
    if (!d) return null;
    const activeNy = opts.getNeedsYou?.() ?? null;
    const viewer = opts.getViewer?.();
    const stages = buildPipelineStages(d);
    let proj = projectPipelineItems(d, {
      stage: route.stage,
      q: route.q,
      scope: route.scope,
      ...(route.status ? { status: route.status } : {}),
      ...(route.filter ? { filter: route.filter } : {}),
      stages,
      needsYou: activeNy,
      ...(viewer ? { viewer } : {}),
    });
    let idx = proj.rows.findIndex((r) => r.id === taskId);
    if (idx < 0 && route.stage) {
      const allProj = projectPipelineItems(d, {
        stage: '',
        q: route.q,
        scope: route.scope,
        ...(route.status ? { status: route.status } : {}),
        ...(route.filter ? { filter: route.filter } : {}),
        stages,
        needsYou: activeNy,
        ...(viewer ? { viewer } : {}),
      });
      const allIdx = allProj.rows.findIndex((r) => r.id === taskId);
      if (allIdx >= 0) {
        route = { ...route, stage: '' };
        opts.onNavigatePatch({ stage: '' }, true);
        proj = allProj;
        idx = allIdx;
      }
    }
    if (idx >= 0) {
      if (idx >= itemsLimit) itemsLimit = idx + 1;
      render();
      hit = findExisting();
      if (hit) return hit;
    }
    return null;
  }

  return {
    root,
    syncRoute(next, syncOpts) {
      const prevWin = route.window;
      const prevServerSrc = serverSourceOfScope(route.scope);
      const prevStore = (route.store ?? '').trim();
      const prevFocus = route.focus;
      const prevStage = route.stage;
      const normStage = normalizePipelineStageParam(next.stage);
      route = normStage === next.stage ? next : { ...next, stage: normStage };
      if (route.stage !== prevStage) itemsLimit = ITEMS_PAGE_SIZE;
      if (next.focus !== prevFocus) {
        drawerTarget = parsePipelineDrawerTarget(next.focus);
        if (!drawerTarget) {
          drawerOpener = null;
          overrideDraft = '';
        }
      }
      const nextServerSrc = serverSourceOfScope(route.scope);
      const nextStore = (route.store ?? '').trim();
      const needFetch =
        syncOpts?.reload !== false &&
        (Boolean(syncOpts?.reload) ||
          prevWin !== next.window ||
          prevServerSrc !== nextServerSrc ||
          prevStore !== nextStore ||
          (!baseData && !reqAc && !suppressedUntilReload && !errorMsg && !opts.isAuthRequired?.()));
      if (active && needFetch) {
        void loadPipeline({ force: true });
      } else if (active) {
        render();
      }
    },
    renderNeedsYou(input) {
      visibleNyTaskIds = new Set();
      if (input.ny.total === 0) return null;
      const nyFilter = {
        scope: isClientOnlyPipelineScope(route.scope) ? route.scope : '',
        status: route.status ?? '',
        filter: route.filter ?? '',
        q: route.q,
      };
      const filtered = filterNeedsYou(input.ny, nyFilter, input.viewer);
      if (filtered.total === 0) return null;
      const ft = parseTaskFilterTokens(route.filter);
      const forcePeer = ft.needsYou || ft.reasons.includes('triage') || /(?:^|\s)#?reason:triage(?:\s|$)/i.test(route.q);
      if (forcePeer !== lastForcePeerTriage) {
        lastForcePeerTriage = forcePeer;
        peerTriageExpanded = null;
      }
      const peerOpen = peerTriageExpanded ?? forcePeer;
      nyPeerCurOpen = peerOpen;
      nyPeerAnchorCb = input.anchorCollapse;
      nyPeerToggleCb = input.onToggle;
      const getTriageHint = (): HTMLElement => {
        if (!nyTriageHintEl) {
          nyTriageHintEl = mkEl(doc, 'p', 'imp-tasks-bucket-hint', undefined, 'triage-hint');
        }
        setTxt(nyTriageHintEl, `Proposed items awaiting your call. Accept creates a task \u00b7 Reject closes \u00b7 Defer snoozes ${formatTaskCompactDuration(input.deferMs)}.`);
        return nyTriageHintEl;
      };
      if (!nySecEl) {
        nySecEl = mkEl(doc, 'section', 'imp-tasks-section imp-tasks-needs-you', undefined, 'needs-you');
        nySecEl.setAttribute('aria-label', 'Needs You');
      }
      const nyKids: HTMLElement[] = [];
      for (const r of ATTENTION_REASONS) {
        const items = filtered[r];
        if (items.length === 0) continue;
        const bm = ATTENTION_BUCKET_META[r];
        let bucket = nyBucketEls.get(r);
        if (!bucket) {
          bucket = mkEl(doc, 'div', 'imp-tasks-bucket');
          bucket.dataset['bucket'] = r;
          bucket.dataset['impStickySection'] = '1';
          nyBucketEls.set(r, bucket);
        }
        const peerItems = r === 'triage' ? items.filter((e) => e.kind === 'triage') : [];
        const mainItems = peerItems.length > 0 ? items.filter((e) => e.kind !== 'triage') : items;
        const bKids: HTMLElement[] = [];
        if (mainItems.length > 0) {
          let head = nyHeadEls.get(r);
          if (!head) {
            head = mkEl(doc, 'div', 'imp-tasks-bucket-head imp-section-sticky-head');
            head.dataset['impStickyHead'] = '1';
            head.append(mkEl(doc, 'h3', 'imp-tasks-section-label', bm.label), createBadgeEl(doc, String(mainItems.length), bm.tone));
            if (r === 'stalled') head.append(mkEl(doc, 'span', 'imp-tasks-stage-note', '\u00b7 Action needed'));
            nyHeadEls.set(r, head);
          }
          if (head.children[1]) setTxt(head.children[1], String(mainItems.length));
          bKids.push(head);
          for (const entry of mainItems) {
            if (entry.kind === 'task') visibleNyTaskIds.add(entry.task.id);
            bKids.push(input.renderEntry(entry, input.viewer));
          }
        }
        if (peerItems.length > 0) {
          if (!nyPeerToggleEl) {
            const b = mkEl(doc, 'button', 'imp-tasks-stage-toggle imp-section-sticky-head', undefined, 'peer-triage-toggle');
            b.dataset['navKey'] = 'pill:peer-triage';
            b.dataset['impStickyHead'] = '1';
            b.tabIndex = 0;
            const chev = mkEl(doc, 'span', 'imp-tasks-chev', '\u25b8');
            chev.setAttribute('aria-hidden', 'true');
            b.append(
              chev,
              mkEl(doc, 'span', 'imp-tasks-section-label', 'Triage'),
              createBadgeEl(doc, String(peerItems.length), 'warn', 'soft'),
              mkEl(doc, 'span', 'imp-tasks-stage-note', '\u00b7 Proposed items'),
            );
            b.addEventListener('click', () => {
              if (nyPeerCurOpen) nyPeerAnchorCb?.(b);
              peerTriageExpanded = !nyPeerCurOpen;
              nyPeerToggleCb?.();
            }, lo);
            nyPeerToggleEl = b;
          }
          setAttr(nyPeerToggleEl, 'aria-expanded', String(peerOpen));
          if (nyPeerToggleEl.children[0]) setTxt(nyPeerToggleEl.children[0], peerOpen ? '\u25be' : '\u25b8');
          if (nyPeerToggleEl.children[2]) setTxt(nyPeerToggleEl.children[2], String(peerItems.length));
          bKids.push(nyPeerToggleEl);
          if (peerOpen) {
            bKids.push(getTriageHint());
            for (const entry of peerItems) {
              bKids.push(input.renderEntry(entry, input.viewer));
            }
          }
        }
        syncKids(bucket, bKids);
        nyKids.push(bucket);
      }
      if (nyKids.length === 0) return null;
      syncKids(nySecEl, nyKids);
      return nySecEl;
    },
    syncOverlay() {
      if (!active) return;
      render();
      opts.onSearchInvalidate?.();
    },
    syncNeedsYou(force) {
      if (!active) return;
      const s = opts.getSummary?.() ?? null;
      const want = shouldFetchNeedsYou(s);
      if (want && (force || !nyLoaded)) {
        void fetchNeedsYou(opts.getScope(), opts.getOfflineCache());
      } else if (!want && force && nyLoaded && s !== null) {
        nyLoaded = false;
        opts.onNeedsYouData?.(null);
      }
    },
    async refresh(refOpts) {
      await loadPipeline({ force: refOpts?.force ?? true, ...(refOpts?.bypassEtag ? { bypassEtag: true } : {}) });
    },
    resetForScopeChange() {
      cancelReq();
      nyAc?.abort();
      nyAc = null;
      nyInFlight = null;
      nyLoaded = false;
      peerTriageExpanded = null;
      lastForcePeerTriage = false;
      visibleNyTaskIds = new Set();
      sumEtag = null;
      sumRaw = undefined;
      reqSeq += 1;
      clearTimers();
      workingToasts.clear();
      suppressedUntilReload = true;
      baseData = null;
      optimistic = null;
      multiSpaceCache.clear();
      multiSpaceActive = false;
      lastPrimarySpaceId = '';
      opts.onDegradedStores?.([]);
      activeEtag = null;
      activeRaw = undefined;
      loadedFetchKey = '';
      errorMsg = null;
      loading = false;
      busyKey = null;
      armedKey = null;
      itemsLimit = ITEMS_PAGE_SIZE;
      lastActiveItemsTab = 'all';
      drawerTarget = null;
      drawerOpener = null;
      overrideDraft = '';
      lastPlotKey = '';
      for (const ref of stageRefs.values()) {
        setTxt(ref.count, '0');
        setTxt(ref.sub, '');
        setTxt(ref.reason, '');
        ref.flag.hidden = true;
        setData(ref.tile, 'tone', 'neutral');
      }
      for (const ref of laneRefs.values()) {
        setTxt(ref.val, DASH);
        ref.btn.title = '';
      }
      setTxt(cycleVal, DASH);
      setTxt(cycleSub, '');
      setTxt(trendsSub, '');
      setTxt(itemsHeading, 'Pipeline Items');
      setTxt(itemsCount, '0');
      setTxt(itemsNote, '');
      itemsNote.title = '';
      itemsNote.hidden = true;
      for (const [tid, lbl] of PIPELINE_ITEM_TABS) {
        const b = itemTabBtns.get(tid)!;
        const isAll = tid === 'all';
        setTxt(b, `${lbl} 0`);
        setAttr(b, 'aria-selected', String(isAll));
        b.tabIndex = isAll ? 0 : -1;
      }
      itemDomCache.clear();
      itemsList.replaceChildren();
      itemsEmpty.hidden = true;
      itemsEmpty.replaceChildren();
      itemsEmptyCard = null;
      itemsEmptyClear = null;
      drawer.title = '';
      sheet.title = '';
      drawerBody.replaceChildren();
      sheetBody.replaceChildren();
      closeOverlays();
      setLoadState('quiet');
      if (active) render();
    },
    stepEscape() {
      if (armedKey) {
        armedKey = null;
        render();
        return true;
      }
      if (drawerTarget) {
        closeDrawer(true, true);
        return true;
      }
      if (hasFilters()) {
        clearFilters();
        return true;
      }
      return false;
    },
    revealTask: revealTaskRowLocal,
    getLoadState: () => loadState,
    getData: () => getViewData(),
    getSearchTags: () => PIPELINE_SEARCH_TAGS,
    getSearchItems(query) {
      const d = getViewData();
      const activeNy = opts.getNeedsYou?.() ?? null;
      const viewer = opts.getViewer?.();
      if (!d && (!activeNy || activeNy.total === 0)) return [];
      const toks = tokenize(query);
      const matches = (hay: string, tags: readonly string[]): boolean => {
        if (toks.length === 0) return true;
        const lc = hay.toLowerCase();
        for (const t of toks) {
          if (t === '#') continue;
          if (t.startsWith('#') && isSearchTagBody(t.slice(1))) {
            if (!tags.includes(t.slice(1))) return false;
            continue;
          }
          if (!lc.includes(t)) return false;
        }
        return true;
      };
      const out: PageSearchItem[] = [];
      if (d) {
        for (const st of buildPipelineStages(d)) {
          const stTags = ['stage'];
          if (!matches(`${st.id} ${st.label} ${st.sub} ${st.flagLabel ?? ''}`, stTags)) continue;
          out.push({
            id: `pipeline:stage:${st.id}`,
            label: `${st.label} (${st.count})`,
            description: st.healthDetail ?? st.sub,
            category: 'Pipeline Stages',
            icon: 'filter',
            badge: 'Stage',
            keywords: [st.id, `stage:${st.id}`],
            tags: stTags,
            onSelect: () => selectStage(st.id),
          });
        }
        const laneSearch: ReadonlyArray<{
          readonly id: PipelineLaneId;
          readonly label: string;
          readonly target: PipelineDrawerTarget;
          readonly extra: readonly string[];
        }> = [
          { id: 'breaker', label: 'Dispatch & Circuit Breaker', target: { kind: 'lane', id: 'breaker' }, extra: ['dispatch'] },
          { id: 'workers', label: 'Workers & Reviewers', target: { kind: 'lane', id: 'workers' }, extra: ['agents', 'reviewers'] },
          { id: 'submit', label: 'Submit Lane', target: { kind: 'lane', id: 'submit' }, extra: ['merge'] },
          { id: 'train', label: `Submit Batch History (${d.window})`, target: { kind: 'lane', id: 'submit', section: 'batches' }, extra: ['merge-train', 'batch'] },
          { id: 'promote', label: 'Promote Lane', target: { kind: 'lane', id: 'promote' }, extra: ['canary', 'rollout'] },
        ];
        for (const le of laneSearch) {
          const info = describePipelineLane(d, le.id);
          const lTags = ['lane'];
          if (!matches(`${le.id} ${le.label} ${info.fullVal} ${le.extra.join(' ')}`, lTags)) continue;
          const laneId = resolvePipelineLaneId(le.id);
          out.push({
            id: `pipeline:lane:${le.id}`,
            label: le.label,
            description: info.fullVal,
            category: 'Pipeline Lanes',
            icon: 'sliders',
            badge: 'Lane',
            keywords: [le.id, `lane:${le.id}`, ...le.extra],
            tags: lTags,
            onSelect: () => openDrawer(le.target, laneRefs.get(laneId)?.btn ?? null, true, true),
          });
        }
      }

      const nyMap = collectNeedsYouTaskMap(activeNy);
      const seenTaskIds = new Set<string>();
      const resolveTaskTarget = (tid: string): HTMLElement | null =>
        opts.onRevealTask ? opts.onRevealTask(tid) : revealTaskRowLocal(tid);

      if (d) {
        const inBatchIds = extractSubmitPrepTaskIds(d.lane_health.submit_lane);
        let taskCount = 0;
        for (const it of d.items) {
          if (taskCount >= MAX_PIPELINE_SEARCH_ITEMS) break;
          if (seenTaskIds.has(it.id)) continue;
          const phase = resolvePipelineItemPhase(it.stage);
          const inBatch = inBatchIds.has(it.id);
          const badgeLbl = formatPipelineItemSearchLabel(it, inBatch);
          const phaseLbl = describePipelineItemBadge(it, { activeTab: phase, inBatch }).label;
          const itemTags = ['item', ...collectPipelineItemSearchTags(it, nyMap.get(it.id), viewer)];
          const hay = `${it.id} ${it.title} ${phase} ${it.stage} ${it.stage_label} ${badgeLbl} ${phaseLbl} ${it.status} ${it.owner ?? ''} ${it.change_ref ?? ''} ${itemTags.join(' ')}`;
          if (!matches(hay, itemTags)) continue;
          seenTaskIds.add(it.id);
          taskCount += 1;
          out.push({
            id: `item:${it.id}`,
            label: it.title,
            description: `${it.id} \u00b7 ${badgeLbl}`,
            category: 'Pipeline Items',
            icon: 'check-square',
            badge: badgeLbl,
            keywords: [it.id, phase, it.stage, it.status, badgeLbl.toLowerCase(), ...itemTags],
            tags: itemTags,
            resolveTarget: () => resolveTaskTarget(it.id),
          });
        }
      }

      if (activeNy && activeNy.total > 0) {
        const extraTasks: Array<{ readonly task: TaskRow; readonly category: string }> = [];
        const visProposals: Array<import('./tasks_model.js').TaskProposal> = [];
        const visTriage: Array<import('./tasks_model.js').TaskTriageItem> = [];
        const visInbox: Array<import('./tasks_model.js').TaskInboxItem> = [];
        const bucketLists: ReadonlyArray<readonly [string, readonly import('./tasks_model.js').NeedsYouEntry[]]> = [
          ['Decision', activeNy.decision],
          ['Review', activeNy.review],
          ['Triage', activeNy.triage],
          ['Stalled', activeNy.stalled],
        ];
        for (const [cat, list] of bucketLists) {
          for (const e of list) {
            if (e.kind === 'task') {
              if (!seenTaskIds.has(e.task.id)) {
                seenTaskIds.add(e.task.id);
                extraTasks.push({ task: e.task, category: cat });
              }
            } else if (e.kind === 'proposal') {
              visProposals.push(e.proposal);
            } else if (e.kind === 'triage') {
              visTriage.push(e.item);
            } else {
              visInbox.push(e.item);
            }
          }
        }
        if (extraTasks.length > 0 || visProposals.length > 0 || visTriage.length > 0 || visInbox.length > 0) {
          const built = buildTaskSearchItems(extraTasks, {
            ...(viewer ? { viewerHandle: viewer } : {}),
            ...(visProposals.length > 0 ? { proposals: visProposals } : {}),
            ...(visTriage.length > 0 ? { triageItems: visTriage } : {}),
            ...(visInbox.length > 0 ? { inboxItems: visInbox } : {}),
            formatStatus: (st) => st,
            resolveTaskTarget,
            ...(opts.onRevealProposal ? { resolveProposalTarget: opts.onRevealProposal } : {}),
            ...(opts.onRevealPeer ? { resolvePeerTarget: opts.onRevealPeer } : {}),
          });
          for (const item of built) {
            const cleanTags = (item.tags ?? []).filter((t) => !t.startsWith('channel:'));
            const hay = `${item.id} ${item.label} ${item.description ?? ''} ${(item.keywords ?? []).join(' ')} ${cleanTags.join(' ')}`;
            if (!matches(hay, cleanTags)) continue;
            out.push({ ...item, tags: cleanTags });
          }
        }
      }
      return out;
    },
    setActive(nextActive) {
      if (active === nextActive) return;
      active = nextActive;
      if (!active) {
        cancelReq();
        nyAc?.abort();
        nyAc = null;
        nyInFlight = null;
        stopWarm();
        closeOverlays();
      } else if (!baseData && !suppressedUntilReload && !errorMsg && !opts.isAuthRequired?.()) {
        void loadPipeline({ force: true });
      } else {
        render();
      }
    },
    syncMobile(nextMobile) {
      if (mobile === nextMobile) return;
      mobile = nextMobile;
      if (active) render();
    },
    dispose() {
      cancelReq();
      nyAc?.abort();
      nyAc = null;
      clearTimers();
      workingToasts.clear();
      ac.abort();
      root.remove();
    },
  };
}
