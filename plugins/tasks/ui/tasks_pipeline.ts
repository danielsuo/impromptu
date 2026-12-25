// Lazy-loaded Tasks-owned Pipeline tab (`/?view=tasks&tab=pipeline`, `specs/tasks.md`).
// Renders 5 interlocking RTL-aware stage chevrons with problem-only semantic health,
// 1:1 aligned engine lanes (Breaker, Workers, Submit + folded batch history & lane:train alias,
// Promote + reason-confirmed culprit override, Cycle) with always-visible inline action buttons,
// Pipeline Items (opening tasks.detail at ?task=<id>), and 6h|24h|4d|7d Trends & Dwell.
// Zero cross-plugin imports: depends only on @imp/core/*, @imp/components/*, and plugins/tasks/ui/*.

import { attachRovingFocus } from '@imp/core/focus';
import { formatDuration, formatNumber } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonValue } from '@imp/core/state';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import type { IconName } from '@imp/components/icon';
import type { PageSearchItem, PageSearchTag } from '@imp/components/omnibox_helpers';
import { type ImpPlot, type PlotMark, type PlotTone, definePlot } from '@imp/components/plot';
import { type ImpSection, defineSection } from '@imp/components/section';
import type { ImpSelect } from '@imp/components/select';
import '@imp/components/sheet';
import type { ImpSheet } from '@imp/components/sheet';
import { createWorkingToasts } from '@imp/components/toast';

import {
  createSkeletonGate,
  ensureTasksComponents,
  fillSkeletonSlot,
  mkTaskEl as mkEl,
  priorityTone,
  setTaskInlineMarkdown,
} from './tasks_detail.js';
import {
  PIPELINE_STAGE_IDS,
  PIPELINE_WINDOWS,
  TASKS_PIPELINE_CONTROL_PATH,
  type TasksPipelineStageId,
  type TasksPipelineWindow,
  buildTasksMutationUrl,
  isPipelineDrawerFocus,
  normalizePipelineWindow,
} from './tasks_model.js';
import {
  TaskApiError,
  type TasksCacheScope,
  type TasksOfflineCacheLike,
  buildTasksPipelineUrl,
  getTasksCacheEpoch,
  getTasksPage,
  isTaskNetworkError,
  peekTasksPage,
  putTasksPage,
  singleFlightTasksGet,
  tasksPipelineCacheKey,
  tasksPipelineScopeKey,
} from './tasks_offline.js';
import { reconcileTaskElements as syncKids } from './tasks_views.js';

export type PipelineActiveLaneId = 'breaker' | 'workers' | 'submit' | 'promote';
export type PipelineLaneId = PipelineActiveLaneId | 'train';
export type PipelineKpiId = TasksPipelineStageId | 'cycle';
export type PipelineTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
export type PipelineStageTone = 'neutral' | 'warn' | 'danger';
export type PipelineItemsSubTab = 'action' | 'active' | 'deps' | 'landed';
export type PipelineSectionId = '' | 'items' | 'trends';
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
  readonly focus: string;
  readonly q: string;
  readonly task: string;
  readonly section: string;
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
  readonly onNavigatePatch: (patch: Record<string, string>, replace?: boolean) => void;
  readonly onNavigateUrl: (url: string) => void;
  readonly onOpenTask: (taskId: string) => void;
  readonly onStateChange?: (loadState: string) => void;
  readonly onSearchInvalidate?: () => void;
}

export interface TasksPipelineController {
  readonly root: HTMLElement;
  syncRoute(next: PipelineRouteInput, opts?: { readonly reload?: boolean }): void;
  refresh(opts?: { readonly force?: boolean; readonly bypassEtag?: boolean }): Promise<void>;
  resetForScopeChange(): void;
  stepEscape(): boolean;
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

export const PIPELINE_LANE_SPECS: ReadonlyArray<
  readonly [PipelineActiveLaneId, string, TasksPipelineStageId]
> = F([
  ['breaker', 'Breaker', 'queued'],
  ['workers', 'Workers', 'in_flight'],
  ['submit', 'Submit', 'approved'],
  ['promote', 'Promote', 'promoting'],
]);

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
const PIPELINE_SEARCH_TAGS: readonly PageSearchTag[] = F([
  F({ tag: 'stage', label: 'Pipeline stages' }),
  F({ tag: 'lane', label: 'Engine lanes' }),
  F({ tag: 'item', label: 'Pipeline items' }),
]);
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
    const id = optStr(r['id']);
    if (!id) continue;
    const bl = recOf(r['blocker']);
    items.push(F({
      id,
      title: optStr(r['title']) ?? id,
      owner: optStr(r['owner']),
      executor: optStr(r['executor_id'] ?? r['executor']) ?? 'default',
      executor_label: optStr(r['executor_label']) ?? 'Default',
      source: optStr(r['source_id'] ?? r['source']) ?? 'tasks',
      source_label: optStr(r['source_label']) ?? 'Tasks',
      stage: optStr(r['stage']) ?? 'queued',
      stage_label: optStr(r['stage_label']) ?? 'Queued',
      status: optStr(r['raw_status'] ?? r['status']) ?? 'todo',
      priority: isNum(r['priority']) ? Math.floor(r['priority']) : 2,
      age_ms: intVal(r['stage_age_ms'] ?? r['age_ms']),
      landed_ms: optMs(r['landed_ms']),
      queued_bucket: optStr(r['queued_bucket']),
      dispatch_parked: r['dispatch_parked'] === true,
      conflict_peeled: r['conflict_peeled'] === true,
      blocks_count: intVal(r['blocks_count']),
      change_ref: optStr(r['change_ref']),
      blocker_category: optStr(bl['category']),
      blocker_summary: optStr(bl['summary']),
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
    stages: F(stages),
    lane_health: F({ circuit_breaker, submit_lane, promote_lane, merge_train }),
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
  if (s.ready > 0 || s.queued === 0) qParts.push(`${s.ready} ready`);
  if (s.dag_waiting > 0) qParts.push(`${s.dag_waiting} deps`);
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
  const fSub = `${s.in_flight > 0 ? s.working : 0} work \u00b7 ${s.in_flight > 0 ? s.in_review : 0} rev`;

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

  return F([
    mkStage('queued', 'Queued', 'Queue', s.queued, qTone, qFlag, qDetail, qParts.join(' \u00b7 ')),
    mkStage('in_flight', 'In Flight', 'Active', s.in_flight, fTone, fFlag, fDetail, fSub),
    mkStage('approved', 'Approved', 'Appr', s.approved, aTone, aFlag, aDetail, aSub),
    mkStage('promoting', 'Promoting', 'Prom', s.submitted, pTone, pFlag, pDetail, pSub),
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
    const val = `${wTxt} \u00b7 ${rCnt} rev`;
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
        ? 'reviewers unavailable (\u2014)'
        : `${plural(s.reviewers_active, 'reviewer')} active`;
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

function itemMatchesStage(it: PipelineItemRow, stage: TasksPipelineStageId): boolean {
  return stage === 'in_flight'
    ? it.stage === 'working' || it.stage === 'in_review'
    : it.stage === (stage === 'promoting' ? 'submitted' : stage);
}

function classifyItemBucket(it: PipelineItemRow): PipelineItemsSubTab {
  if (it.stage === 'landed') return 'landed';
  if (it.queued_bucket === 'dag_waiting' || it.blocker_category === 'dependency') return 'deps';
  if (
    it.dispatch_parked ||
    it.conflict_peeled ||
    it.queued_bucket === 'attention_blocked' ||
    it.queued_bucket === 'stopped' ||
    (it.blocker_category !== null && it.blocker_category !== 'dependency')
  ) {
    return 'action';
  }
  return 'active';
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
  const items = patch.unparkedIds
    ? base.items.map((it) =>
        patch.unparkedIds!.has(it.id)
          ? { ...it, dispatch_parked: false, queued_bucket: 'ready', blocker_category: null, blocker_summary: null }
          : it,
      )
    : base.items;
  return { ...base, items, lane_health: { ...base.lane_health, circuit_breaker: cb, submit_lane: sl, promote_lane: pl } };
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
  readonly stage: HTMLElement;
  readonly meta: HTMLElement;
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
    focus: '',
    q: '',
    task: '',
    section: '',
  };
  let baseData: TasksPipelineData | null = null;
  let optimistic: Parameters<typeof applyOptimisticOverlay>[1] = null;
  let loading = false;
  const skel = createSkeletonGate(sig, () => loading && !baseData, () => render());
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
  let busyKey: string | null = null;
  let armedKey: string | null = null;
  let itemsTab: PipelineItemsSubTab | null = null;
  let itemsLimit = ITEMS_PAGE_SIZE;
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
      const nextStage: TasksPipelineStageId | '' = route.stage === id ? '' : id;
      route = { ...route, stage: nextStage };
      itemsLimit = ITEMS_PAGE_SIZE;
      if (nextStage === 'landed') itemsTab = 'landed';
      else if (itemsTab === 'landed' && nextStage) itemsTab = null;
      opts.onNavigatePatch({ stage: nextStage }, true);
      render();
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
  stageCard.append(stageGrid, laneBar);

  // Band 2: Pipeline Items
  const itemsCard = mkEl(doc, 'section', 'tp-card tp-items-card');
  itemsCard.dataset['section'] = 'items';
  itemsCard.setAttribute('aria-label', 'Pipeline Items');
  const itemsHead = mkEl(doc, 'div', 'tp-card-head');
  const itemsTitleWrap = mkEl(doc, 'div', 'tp-head-title');
  const itemsCount = mkEl(doc, 'span', 'tp-count', '0');
  itemsTitleWrap.append(mkEl(doc, 'h2', 'tp-h2', 'Pipeline Items'), itemsCount);
  const itemsTabs = mkGroup('tp-seg tp-items-tabs', 'tablist', 'Pipeline item buckets');
  const itemTabBtns = new Map<PipelineItemsSubTab, HTMLButtonElement>();
  const ITEM_TABS: ReadonlyArray<readonly [PipelineItemsSubTab, string]> = [
    ['action', 'Action'],
    ['active', 'Active'],
    ['deps', 'Deps'],
    ['landed', 'Landed'],
  ];
  for (const [tid, lbl] of ITEM_TABS) {
    const b = mkEl(doc, 'button', 'tp-seg-btn', lbl);
    b.setAttribute('role', 'tab');
    b.dataset['itemsTab'] = tid;
    b.setAttribute('aria-selected', 'false');
    b.addEventListener('click', () => {
      itemsTab = tid;
      itemsLimit = ITEMS_PAGE_SIZE;
      render();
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
  const itemsEmptyText = mkEl(doc, 'span', 'tp-muted', 'No tasks in this bucket.');
  const itemsEmptyClear = mkEl(doc, 'button', 'tp-btn', 'Clear filters');
  itemsEmptyClear.hidden = true;
  itemsEmptyClear.addEventListener('click', () => clearFilters(), lo);
  itemsEmpty.append(itemsEmptyText, itemsEmptyClear);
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

  const getViewData = (): TasksPipelineData | null =>
    baseData ? applyOptimisticOverlay(baseData, optimistic) : null;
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
  const closeOverlays = (): void => {
    if (drawer.open) drawer.open = false;
    if (sheet.open) sheet.open = false;
  };

  function setLoadState(next: string): void {
    if (loadState === next && root.dataset['loadState'] === next) return;
    loadState = next;
    root.dataset['loadState'] = next;
    opts.onStateChange?.(next);
  }

  function hasFilters(): boolean {
    return Boolean(route.stage || route.scope || route.q.trim());
  }

  function clearFilters(): void {
    const patch: Record<string, string> = {};
    const hadScope = Boolean(route.scope);
    if (route.stage) patch['stage'] = '';
    if (route.scope) patch['scope'] = '';
    if (route.q) patch['q'] = '';
    route = { ...route, stage: '', scope: '', q: '' };
    itemsLimit = ITEMS_PAGE_SIZE;
    if (Object.keys(patch).length > 0) opts.onNavigatePatch(patch, true);
    if (hadScope) void loadPipeline({ force: true });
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
    const rawEndpoint = baseData?.control_endpoint;
    const endpoint =
      rawEndpoint && rawEndpoint.startsWith('/') && !rawEndpoint.startsWith('//')
        ? rawEndpoint
        : TASKS_PIPELINE_CONTROL_PATH;
    const url = buildTasksMutationUrl(endpoint, scope.storeId);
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
      const rec = optRec(raw);
      if (!res.ok || rec?.['ok'] === false) {
        fail(optStr(rec?.['error']) || `Control failed (HTTP ${res.status})`);
        if (res.status === 409) void loadPipeline({ force: true, bypassEtag: true });
        return false;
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
        b.append(mkIcon(doc, sp.icon));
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
    const mkTaskLinks = (heading: string, rows: readonly PipelineItemRow[]): HTMLElement => {
      const sec = mkEl(doc, 'div', 'tp-drawer-sec');
      sec.append(mkEl(doc, 'h3', 'tp-h3', heading));
      for (const it of rows.slice(0, 8)) {
        const b = mkEl(doc, 'button', 'tp-drawer-task');
        b.dataset['taskId'] = it.id;
        const t = mkEl(doc, 'span', 'tp-drawer-task-title');
        setTaskInlineMarkdown(t, it.title, { allowLinks: false });
        b.append(t, mkEl(doc, 'span', 'tp-muted', it.change_ref ?? it.stage_label));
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
      ['Reviewers active', fmtCnt(s.reviewers_active)],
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
        kvRows.push(
          ['Ready to start', String(s.ready)],
          ['Waiting on deps', String(s.dag_waiting)],
          ['Attention / blocked', String(s.attention_blocked)],
          ['Stopped', String(s.stopped)],
          ['Oldest ready wait', fmtDur(s.oldest_ready_age_ms)],
        );
      } else if (target.id === 'in_flight') {
        kvRows.push(['Working', String(s.working)], ['In review', String(s.in_review)], ...workerRows);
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
        kvList([...workerRows, ['Working tasks', String(s.working)], ['In review tasks', String(s.in_review)]]),
      ];
      const inFlight = d.items.filter((i) => i.stage === 'working' || i.stage === 'in_review');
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
      const approvedItems = d.items.filter((i) => i.stage === 'approved');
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
      const recent = d.items.filter((i) => i.stage === 'submitted' || i.stage === 'landed');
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
    const promotingItems = d.items.filter((i) => i.stage === 'submitted');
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

  function showStateCard(variant: string, heading: string, desc: string, extra?: HTMLElement): void {
    setLoadState(variant);
    stateSlot.hidden = false;
    const card = doc.createElement('imp-state-card');
    card.setAttribute('variant', variant);
    card.setAttribute('heading', heading);
    card.setAttribute('description', desc);
    stateSlot.replaceChildren(...(extra ? [card, extra] : [card]));
  }

  function render(): void {
    setData(root, 'mobile', mobile ? 'true' : null);
    for (const [w, b] of winBtns) setAttr(b, 'aria-pressed', String(route.window === w));
    const filtered = hasFilters();
    clearFilterBtn.hidden = !filtered;

    const d = getViewData();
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

    // Source selector (shown only when >1 source or active scope filter)
    if (d.sources.length > 1 || route.scope) {
      sourceSelect.hidden = false;
      sourceSelect.options = [
        { value: 'all', label: 'All sources' },
        ...d.sources.map((sr) => ({ value: sr.id, label: sr.label })),
      ];
      const wantVal = route.scope || 'all';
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

    // Band 2: Pipeline Items
    const qTokens = tokenize(route.q);
    const matched = d.items.filter((it) => {
      if (route.stage && !itemMatchesStage(it, route.stage)) return false;
      if (qTokens.length > 0) {
        const hay =
          `${it.id} ${it.title} ${it.owner ?? ''} ${it.stage_label} ${it.status} ${it.source_label} ${it.change_ref ?? ''} ${it.blocker_summary ?? ''}`.toLowerCase();
        if (!qTokens.every((tok) => hay.includes(tok))) return false;
      }
      return true;
    });
    const buckets: Record<PipelineItemsSubTab, PipelineItemRow[]> = {
      action: [],
      active: [],
      deps: [],
      landed: [],
    };
    for (const it of matched) buckets[classifyItemBucket(it)].push(it);
    const chosenTab: PipelineItemsSubTab =
      itemsTab && (buckets[itemsTab].length > 0 || matched.length === 0)
        ? itemsTab
        : route.stage === 'landed'
          ? 'landed'
          : ITEM_TABS.find(([id]) => buckets[id].length > 0)?.[0] ?? itemsTab ?? 'active';
    for (const [tid, lbl] of ITEM_TABS) {
      const b = itemTabBtns.get(tid)!;
      const sel = tid === chosenTab;
      setTxt(b, `${lbl} ${buckets[tid].length}`);
      setAttr(b, 'aria-selected', String(sel));
      b.tabIndex = sel ? 0 : -1;
    }
    setTxt(itemsCount, String(matched.length));
    const bucketRows = buckets[chosenTab];
    const shown = bucketRows.slice(0, itemsLimit);
    const rowEls: HTMLButtonElement[] = [];
    for (const it of shown) {
      let ref = itemDomCache.get(it.id);
      if (!ref) {
        const row = mkEl(doc, 'button', 'tp-item-row');
        row.dataset['pipelineItem'] = it.id;
        const pri = mkEl(doc, 'span', 'tp-item-pri');
        const title = mkEl(doc, 'span', 'tp-item-title');
        const meta = mkEl(doc, 'span', 'tp-item-meta');
        const stage = mkEl(doc, 'span', 'tp-item-stage');
        row.append(pri, title, meta, stage);
        const taskId = it.id;
        row.addEventListener('click', () => opts.onOpenTask(taskId), lo);
        ref = { row, pri, title, stage, meta };
        itemDomCache.set(it.id, ref);
      }
      const isSel = route.task === it.id;
      setData(ref.row, 'selected', isSel ? 'true' : null);
      setData(ref.row, 'stage', it.stage);
      setAttr(ref.row, 'aria-current', isSel ? 'true' : null);
      const pri = Math.max(0, Math.min(4, it.priority));
      setData(ref.pri, 'tone', priorityTone(pri));
      setTxt(ref.pri, `P${pri}`);
      setTaskInlineMarkdown(ref.title, it.title, { allowLinks: false });
      const badgeTone: PipelineTone =
        it.dispatch_parked || it.conflict_peeled
          ? 'warn'
          : it.stage === 'landed'
            ? 'ok'
            : it.stage === 'working' || it.stage === 'in_review' || it.stage === 'submitted'
              ? 'accent'
              : 'neutral';
      setData(ref.stage, 'tone', badgeTone);
      setTxt(ref.stage, it.dispatch_parked ? 'Parked' : it.conflict_peeled ? 'Peeled' : it.stage_label);
      const metaParts: string[] = [it.id];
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
      setTxt(
        itemsEmptyText,
        filtered ? 'No pipeline items match the active filters.' : 'No tasks in this pipeline bucket yet.',
      );
      itemsEmptyClear.hidden = !filtered;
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
      if (other.open) other.open = false;
      if (!want.open) want.open = true;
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
    const src = route.scope;
    const fetchKey = `${scope.key}|${win}|${src}`;
    if (inFlightPromise && inFlightKey === fetchKey && !loadOpts.bypassEtag) {
      return inFlightPromise;
    }
    if (!loadOpts.force && fetchKey === loadedFetchKey && baseData) {
      render();
      return;
    }
    const cacheKey = tasksPipelineCacheKey(win, src, scope.storeId);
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
    skel.sync(!baseData);
    render();

    const stale = () => sig.aborted || myAc.signal.aborted || mySeq !== reqSeq || getTasksCacheEpoch(client) !== epochAtStart;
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
      const url = buildTasksPipelineUrl({
        window: win,
        ...(src ? { source: src } : {}),
        tzOffsetMin,
        ...(scope.storeId && scope.storeId !== 'default' ? { storeId: scope.storeId } : {}),
      });
      const res = await singleFlightTasksGet(client, url, {
        scope,
        cache,
        signal: myAc.signal,
        etag: loadOpts.bypassEtag ? null : activeEtag,
        ...(activeRaw !== undefined ? { cachedRaw: activeRaw } : {}),
        ...(loadOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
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
          scopeKey: tasksPipelineScopeKey(scope.storeId),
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

  return {
    root,
    syncRoute(next, syncOpts) {
      const prevWin = route.window;
      const prevScope = route.scope;
      const prevFocus = route.focus;
      route = next;
      if (next.focus !== prevFocus) {
        drawerTarget = parsePipelineDrawerTarget(next.focus);
        if (!drawerTarget) {
          drawerOpener = null;
          overrideDraft = '';
        }
      }
      const needFetch =
        syncOpts?.reload !== false &&
        (Boolean(syncOpts?.reload) ||
          prevWin !== next.window ||
          prevScope !== next.scope ||
          (!baseData && !reqAc && !suppressedUntilReload && !errorMsg && !opts.isAuthRequired?.()));
      if (active && needFetch) {
        void loadPipeline({ force: true });
      } else if (active) {
        render();
      }
    },
    async refresh(refOpts) {
      await loadPipeline({ force: refOpts?.force ?? true, ...(refOpts?.bypassEtag ? { bypassEtag: true } : {}) });
    },
    resetForScopeChange() {
      cancelReq();
      reqSeq += 1;
      clearTimers();
      workingToasts.clear();
      suppressedUntilReload = true;
      baseData = null;
      optimistic = null;
      activeEtag = null;
      activeRaw = undefined;
      loadedFetchKey = '';
      errorMsg = null;
      loading = false;
      busyKey = null;
      armedKey = null;
      itemsTab = null;
      itemsLimit = ITEMS_PAGE_SIZE;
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
      setTxt(itemsCount, '0');
      itemDomCache.clear();
      itemsList.replaceChildren();
      drawer.title = '';
      sheet.title = '';
      drawerBody.replaceChildren();
      sheetBody.replaceChildren();
      closeOverlays();
      setLoadState('quiet');
      render();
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
    getLoadState: () => loadState,
    getData: () => getViewData(),
    getSearchTags: () => PIPELINE_SEARCH_TAGS,
    getSearchItems(query) {
      const d = getViewData();
      if (!d) return [];
      const toks = tokenize(query);
      const matches = (hay: string): boolean => {
        const lc = hay.toLowerCase();
        return toks.every((t) => lc.includes(t));
      };
      const out: PageSearchItem[] = [];
      for (const st of buildPipelineStages(d)) {
        if (!matches(`${st.id} ${st.label} ${st.sub} ${st.flagLabel ?? ''}`)) continue;
        out.push({
          id: `pipeline:stage:${st.id}`,
          label: `${st.label} (${st.count})`,
          description: st.healthDetail ?? st.sub,
          category: 'Pipeline Stages',
          icon: 'filter',
          badge: 'Stage',
          keywords: [st.id, `stage:${st.id}`],
          tags: ['stage'],
          onSelect: () => {
            route = { ...route, stage: st.id };
            opts.onNavigatePatch({ stage: st.id }, true);
            render();
          },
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
        if (!matches(`${le.id} ${le.label} ${info.fullVal} ${le.extra.join(' ')}`)) continue;
        const laneId = resolvePipelineLaneId(le.id);
        out.push({
          id: `pipeline:lane:${le.id}`,
          label: le.label,
          description: info.fullVal,
          category: 'Pipeline Lanes',
          icon: 'sliders',
          badge: 'Lane',
          keywords: [le.id, `lane:${le.id}`, ...le.extra],
          tags: ['lane'],
          onSelect: () => openDrawer(le.target, laneRefs.get(laneId)?.btn ?? null, true, true),
        });
      }
      for (const it of d.items.slice(0, 80)) {
        if (!matches(`${it.id} ${it.title} ${it.stage_label} ${it.owner ?? ''} ${it.change_ref ?? ''}`)) continue;
        out.push({
          id: `pipeline:item:${it.id}`,
          label: it.title,
          description: `${it.id} \u00b7 ${it.stage_label}`,
          category: 'Pipeline Items',
          icon: 'check-square',
          badge: it.stage_label,
          keywords: [it.id, it.stage],
          tags: ['item'],
          onSelect: () => opts.onOpenTask(it.id),
        });
      }
      return out;
    },
    setActive(nextActive) {
      if (active === nextActive) return;
      active = nextActive;
      if (!active) {
        cancelReq();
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
      clearTimers();
      workingToasts.clear();
      ac.abort();
      root.remove();
    },
  };
}
