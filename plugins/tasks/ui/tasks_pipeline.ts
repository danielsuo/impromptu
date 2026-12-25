// Lazy-loaded Tasks-owned Pipeline tab (`/?view=tasks&tab=pipeline`, `specs/tasks.md`).
// Renders 5 interlocking RTL-aware stage chevrons with problem-only semantic health,
// 1:1 aligned engine lanes (Breaker, Workers, Submit + folded batch history & lane:train alias,
// Promote + reason-confirmed culprit override, Cycle) with always-visible inline action buttons,
// Pipeline Items (opening tasks.detail at ?task=<id>), and 6h|24h|4d|7d Trends & Dwell.
// Zero cross-plugin imports: depends only on @imp/core/*, @imp/components/*, and plugins/tasks/ui/*.

import { formatDuration, formatNumber } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonValue } from '@imp/core/state';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/drawer';
import type { ImpDrawer } from '@imp/components/drawer';
import { type IconName, defineIcon } from '@imp/components/icon';
import type { PageSearchItem, PageSearchTag } from '@imp/components/omnibox_helpers';
import { type ImpPlot, type PlotMark, type PlotTone, definePlot } from '@imp/components/plot';
import { type ImpSelect, defineSelect } from '@imp/components/select';
import '@imp/components/sheet';
import type { ImpSheet } from '@imp/components/sheet';
import { defineSkeleton } from '@imp/components/skeleton';
import { defineStateCard } from '@imp/components/state_card';
import { createWorkingToasts } from '@imp/components/toast';

import {
  PIPELINE_STAGE_IDS,
  PIPELINE_WINDOWS,
  TASKS_PIPELINE_CONTROL_PATH,
  type TasksPipelineStageId,
  type TasksPipelineWindow,
  isPipelineDrawerFocus,
  normalizePipelineWindow,
} from './tasks_model.js';
import {
  TASKS_LOADING_DELAY_MS,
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

export const PIPELINE_LANE_SPECS: ReadonlyArray<
  readonly [PipelineActiveLaneId, string, TasksPipelineStageId]
> = Object.freeze([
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
const LANE_ROLES: Readonly<Record<PipelineLaneId, string>> = Object.freeze({
  breaker: 'Gates worker dispatch and halts after repeated failures.',
  workers: 'Runs active workers and reviewers on in-flight tasks.',
  submit: 'Batches, verifies, and lands approved changes.',
  promote: 'Canary-checks landed changes and rolls them out live.',
  train: 'Tracks batch assembly, checks, conflict peels, and promotions.',
});
const VALID_LANES = new Set<string>(['breaker', 'workers', 'submit', 'promote', 'train']);
const VALID_KPIS = new Set<string>([...PIPELINE_STAGE_IDS, 'cycle']);
const PIPELINE_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  Object.freeze({ tag: 'stage', label: 'Pipeline stages' }),
  Object.freeze({ tag: 'lane', label: 'Engine lanes' }),
  Object.freeze({ tag: 'item', label: 'Pipeline items' }),
]);
const DWELL_ORDER: ReadonlyArray<readonly [string, string]> = Object.freeze([
  ['queued', 'Queued'],
  ['working', 'Working'],
  ['in_review', 'In Review'],
  ['approved', 'Approved'],
  ['submitted', 'Promoting'],
]);
const STAGE_SERIES: ReadonlyArray<readonly [string, string, PlotTone]> = Object.freeze([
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
  defineIcon();
  definePlot();
  defineSelect();
  defineSkeleton();
  defineStateCard();
}

const isRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const intVal = (v: unknown): number => (isNum(v) && v > 0 ? Math.floor(v) : 0);
const optCount = (v: unknown): number | null => (isNum(v) && v >= 0 ? Math.floor(v) : null);
const optPosInt = (v: unknown): number | null => (isNum(v) && v > 0 ? Math.floor(v) : null);
const optMs = (v: unknown): number | null => (isNum(v) && v >= 0 ? v : null);
const optStr = (v: unknown): string | null =>
  typeof v === 'string' && v.trim().length > 0 ? v.trim() : null;
const plural = (n: number, word: string): string => `${n} ${n === 1 ? word : `${word}s`}`;

function fmtDur(ms: number | null | undefined): string {
  if (!isNum(ms) || ms < 0) return '\u2014';
  if (ms < 1_000) return '<1s';
  return formatDuration(ms);
}

function mkEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

function mkIcon(doc: Document, name: IconName): HTMLElement {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function setTxt(node: Element, next: string): void {
  if (node.textContent !== next) node.textContent = next;
}

function setData(node: HTMLElement, key: string, val: string | null | undefined): void {
  const cur = node.dataset[key];
  if (val == null || val === '') {
    if (cur !== undefined) delete node.dataset[key];
  } else if (cur !== val) {
    node.dataset[key] = val;
  }
}

function syncKids(parent: HTMLElement, next: readonly HTMLElement[]): void {
  let cur = parent.firstChild;
  for (const want of next) {
    if (cur === want) {
      cur = cur.nextSibling;
    } else {
      parent.insertBefore(want, cur);
    }
  }
  while (cur) {
    const rm = cur;
    cur = cur.nextSibling;
    parent.removeChild(rm);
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
  const sumRaw = isRec(raw['summary']) ? raw['summary'] : {};
  const capsRaw = isRec(raw['capabilities']) ? raw['capabilities'] : null;
  const lhRaw = isRec(raw['lane_health']) ? raw['lane_health'] : {};
  const slRaw = isRec(lhRaw['submit_lane']) ? lhRaw['submit_lane'] : null;
  const plRaw = isRec(lhRaw['promote_lane']) ? lhRaw['promote_lane'] : null;
  const mtRaw = isRec(lhRaw['merge_train']) ? lhRaw['merge_train'] : null;
  const cbRaw = isRec(lhRaw['circuit_breaker']) ? lhRaw['circuit_breaker'] : null;

  const fwEnabled = capsRaw ? capsRaw['flywheel_enabled'] !== false : slRaw?.['configured'] !== false;
  const fwRunning = capsRaw ? capsRaw['flywheel_running'] === true : fwEnabled;
  const swEnabled = capsRaw ? capsRaw['swarm_enabled'] !== false : true;
  const capabilities: PipelineCapabilities = Object.freeze({
    dispatch_control: capsRaw ? capsRaw['dispatch_control'] === true : swEnabled,
    train_control: capsRaw ? capsRaw['train_control'] === true : fwEnabled && fwRunning,
    swarm_enabled: swEnabled,
    flywheel_enabled: fwEnabled,
    flywheel_running: fwRunning,
  });

  const rawMax = optCount(sumRaw['workers_max']);
  const summary: PipelineSummary = Object.freeze({
    active_wip: intVal(sumRaw['active_wip']),
    queued: intVal(sumRaw['queued']),
    ready: intVal(sumRaw['ready']),
    dag_waiting: intVal(sumRaw['dag_waiting']),
    attention_blocked: intVal(sumRaw['attention_blocked']),
    stopped: intVal(sumRaw['stopped']),
    oldest_ready_age_ms: optMs(sumRaw['oldest_ready_age_ms']),
    working: intVal(sumRaw['working']),
    in_review: intVal(sumRaw['in_review']),
    in_flight: isNum(sumRaw['in_flight'])
      ? intVal(sumRaw['in_flight'])
      : intVal(sumRaw['working']) + intVal(sumRaw['in_review']),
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
    changes_per_hr: isNum(sumRaw['changes_per_hr']) ? sumRaw['changes_per_hr'] : null,
    rolling_changes_per_hr: isNum(sumRaw['rolling_changes_per_hr'])
      ? sumRaw['rolling_changes_per_hr']
      : null,
    bottleneck_stage: optStr(sumRaw['bottleneck_stage']),
    bottleneck_reason: optStr(sumRaw['bottleneck_reason']),
    cycle_sample_count: intVal(sumRaw['cycle_sample_count']),
    median_cycle_ms: optMs(sumRaw['median_cycle_ms']),
    p90_cycle_ms: optMs(sumRaw['p90_cycle_ms']),
  });

  const stages: PipelineStageEntry[] = [];
  if (Array.isArray(raw['stages'])) {
    for (const s of raw['stages']) {
      if (!isRec(s)) continue;
      const id = optStr(s['id']);
      if (!id) continue;
      const med = optMs(s['median_dwell_ms']);
      const p90 = optMs(s['p90_dwell_ms']);
      const count = intVal(s['count']);
      stages.push(
        Object.freeze({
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
        }),
      );
    }
  }

  const submit_lane: PipelineSubmitLane | null = slRaw
    ? Object.freeze({
        configured: slRaw['configured'] !== false && slRaw['state'] !== 'unconfigured',
        controls_enabled:
          typeof slRaw['controls_enabled'] === 'boolean'
            ? slRaw['controls_enabled']
            : capabilities.train_control,
        state: optStr(slRaw['state']) ?? 'idle',
        paused: slRaw['paused'] === true,
        pause_reason: optStr(slRaw['pause_reason']),
        paused_by: optStr(slRaw['paused_by']),
        queued: intVal(slRaw['queued'] ?? summary.approved),
        in_batch: intVal(slRaw['in_batch']),
        waiting_batch: intVal(slRaw['waiting_batch']),
        active: intVal(slRaw['active']),
        active_prep: isRec(slRaw['active_prep']) ? slRaw['active_prep'] : null,
        baseline_red: slRaw['baseline_red'] ?? null,
        backoff_until_ms: optPosInt(slRaw['backoff_until_ms']),
        consecutive_errors: intVal(slRaw['consecutive_errors']),
        last_error: optStr(slRaw['last_error']),
        batches: Array.isArray(slRaw['batches'])
          ? slRaw['batches']
              .filter(isRec)
              .map((b) =>
                Object.freeze({
                  batch_id: optStr(b['batch_id']) ?? '',
                  phase: optStr(b['phase']) ?? 'queued',
                  tier: optStr(b['tier']),
                  task_ids: Array.isArray(b['task_ids'])
                    ? b['task_ids'].filter((x): x is string => typeof x === 'string')
                    : [],
                  count: intVal(b['count']),
                }),
              )
              .filter((b) => b.batch_id.length > 0)
          : [],
      })
    : null;

  const promote_lane: PipelinePromoteLane | null = plRaw
    ? Object.freeze({
        configured: plRaw['configured'] !== false && plRaw['state'] !== 'unconfigured',
        controls_enabled:
          typeof plRaw['controls_enabled'] === 'boolean'
            ? plRaw['controls_enabled']
            : capabilities.train_control,
        state: optStr(plRaw['state']) ?? 'idle',
        paused: plRaw['paused'] === true,
        pause_reason: optStr(plRaw['pause_reason']),
        paused_by: optStr(plRaw['paused_by']),
        promoting: intVal(plRaw['promoting'] ?? summary.submitted),
        promoting_targets: Array.isArray(plRaw['promoting_targets']) ? plRaw['promoting_targets'] : [],
        target_tip: optPosInt(plRaw['target_tip']),
        live_promoted_rev: optPosInt(plRaw['live_promoted_rev'] ?? plRaw['last_promoted_rev']),
        last_promoted_binary_rev: optPosInt(plRaw['last_promoted_binary_rev']),
        blocked_culprit_rev: optPosInt(plRaw['blocked_culprit_rev']),
        last_error: optStr(plRaw['last_error']),
      })
    : null;

  const merge_train: PipelineMergeTrainMetrics | null = mtRaw
    ? Object.freeze({
        window: optStr(mtRaw['window']) ?? normalizePipelineWindow(raw['window']),
        batches_assembled: intVal(mtRaw['batches_assembled']),
        batches_submitted: intVal(mtRaw['batches_submitted']),
        batches_promoted: intVal(mtRaw['batches_promoted']),
        pass_pct: isNum(mtRaw['pass_pct']) ? mtRaw['pass_pct'] : null,
        tasks_peeled: intVal(mtRaw['tasks_peeled'] ?? mtRaw['peeled_conflicts']),
        last_batch_id: optStr(mtRaw['last_batch_id']),
        last_prep_ms: optMs(mtRaw['last_prep_ms']),
        last_verify_ms: optMs(mtRaw['last_verify_ms']),
        last_submit_ms: optMs(mtRaw['last_submit_ms']),
        last_promote_ms: optMs(mtRaw['last_promote_ms']),
      })
    : null;

  const circuit_breaker: PipelineBreakerState | null = cbRaw
    ? Object.freeze({
        configured: cbRaw['configured'] !== false,
        state: optStr(cbRaw['state']) ?? 'closed',
        label: optStr(cbRaw['label']) ?? 'OK',
        parked_count: intVal(cbRaw['parked_count']),
        parked_items: Array.isArray(cbRaw['parked_items'])
          ? cbRaw['parked_items']
              .filter(isRec)
              .map((p) =>
                Object.freeze({
                  task_id: optStr(p['task_id']) ?? '',
                  title: optStr(p['title']) ?? optStr(p['task_id']) ?? '',
                  priority: isNum(p['priority']) ? Math.floor(p['priority']) : 2,
                  parked_stage: optStr(p['parked_stage']),
                  reason: optStr(p['reason']),
                  parked_at_ms: optMs(p['parked_at_ms']),
                  blocks_count: intVal(p['blocks_count']),
                }),
              )
              .filter((p) => p.task_id.length > 0)
          : [],
        stopped_count: intVal(cbRaw['stopped_count']),
        circuit_open: cbRaw['circuit_open'] === true,
        external_pause_active: cbRaw['external_pause_active'] === true,
      })
    : null;

  const items: PipelineItemRow[] = [];
  if (Array.isArray(raw['items'])) {
    for (const r of raw['items']) {
      if (!isRec(r)) continue;
      const id = optStr(r['id']);
      if (!id) continue;
      const bl = isRec(r['blocker']) ? r['blocker'] : null;
      items.push(
        Object.freeze({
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
          blocker_category: bl ? optStr(bl['category']) : null,
          blocker_summary: bl ? optStr(bl['summary']) : null,
        }),
      );
    }
  }

  const parseFacets = (arr: unknown): readonly PipelineFacetEntry[] =>
    Array.isArray(arr)
      ? arr
          .filter(isRec)
          .map((f) =>
            Object.freeze({
              id: optStr(f['id']) ?? '',
              label: optStr(f['label']) ?? optStr(f['id']) ?? '',
              active_count: intVal(f['active_count']),
              landed_count: intVal(f['landed_count']),
              stale: f['stale'] === true,
            }),
          )
          .filter((f) => f.id.length > 0)
      : [];

  const psRaw = isRec(raw['pressure_series']) ? raw['pressure_series'] : {};
  const pressure_buckets: PipelinePressureBucket[] = Array.isArray(psRaw['buckets'])
    ? psRaw['buckets'].filter(isRec).map((b) => {
        const bs = isRec(b['by_stage']) ? b['by_stage'] : {};
        const by_stage: Record<string, number> = {};
        for (const [k] of STAGE_SERIES) by_stage[k] = intVal(bs[k]);
        return Object.freeze({
          ts_ms: isNum(b['ts_ms']) ? b['ts_ms'] : 0,
          label: optStr(b['label']) ?? '',
          total: intVal(b['total']),
          by_stage: Object.freeze(by_stage),
        });
      })
    : [];

  const tpRaw = isRec(raw['throughput_series']) ? raw['throughput_series'] : {};
  const throughput_buckets: PipelineThroughputBucket[] = Array.isArray(tpRaw['buckets'])
    ? tpRaw['buckets'].filter(isRec).map((b) =>
        Object.freeze({
          ts_ms: isNum(b['ts_ms']) ? b['ts_ms'] : 0,
          label: optStr(b['label']) ?? '',
          partial: b['partial'] === true,
          total: intVal(b['total']),
          rate_per_hr: isNum(b['rate_per_hr']) ? b['rate_per_hr'] : 0,
          rolling_avg_per_hr: isNum(b['rolling_avg_per_hr']) ? b['rolling_avg_per_hr'] : 0,
        }),
      )
    : [];

  return Object.freeze({
    window: normalizePipelineWindow(raw['window']),
    source: optStr(raw['source']) ?? 'all',
    executor: optStr(raw['executor']) ?? 'all',
    now_ms: isNum(raw['now_ms']) ? raw['now_ms'] : Date.now(),
    warming: raw['warming'] === true,
    truncated: raw['truncated'] === true,
    control_endpoint: optStr(raw['control_endpoint']) ?? TASKS_PIPELINE_CONTROL_PATH,
    capabilities,
    summary,
    stages: Object.freeze(stages),
    lane_health: Object.freeze({ circuit_breaker, submit_lane, promote_lane, merge_train }),
    items: Object.freeze(items),
    items_total: isNum(raw['items_total']) ? intVal(raw['items_total']) : items.length,
    items_truncated: raw['items_truncated'] === true,
    sources: Object.freeze(parseFacets(raw['sources'])),
    executors: Object.freeze(parseFacets(raw['executors'])),
    pressure_buckets: Object.freeze(pressure_buckets),
    throughput_buckets: Object.freeze(throughput_buckets),
  });
}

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
  const fSub =
    s.in_flight > 0 ? `${s.working} work \u00b7 ${s.in_review} review` : '0 working \u00b7 0 review';

  // 3. Approved
  let aTone: PipelineStageTone = 'neutral';
  let aFlag: string | null = null;
  let aDetail: string | null = null;
  if (sl?.configured) {
    const bo =
      sl.backoff_until_ms !== null && sl.backoff_until_ms > d.now_ms
        ? sl.backoff_until_ms - d.now_ms
        : null;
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
    return Object.freeze({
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

  return Object.freeze([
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
    Object.freeze({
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
      return mk('neutral', 'Not set', 'Task dispatcher is not configured (\u2014).', 'Not configured', 'Not configured', false);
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
      return mk('warn', `${parked} parked`, `Closed; ${plural(parked, 'task')} parked.`, `${parked} parked`, `${parked} parked`);
    }
    return mk('ok', 'OK', 'Closed (OK); ready tasks dispatch normally.', 'Closed (OK)', 'Closed (OK)');
  }

  if (id === 'workers') {
    const s = d.summary;
    if (s.workers_active === null && s.workers_max === null && s.reviewers_active === null) {
      return mk('neutral', '\u2014', 'Worker and reviewer telemetry unavailable (\u2014).', '\u2014', '\u2014', false);
    }
    const wTxt = `${s.workers_active ?? '\u2014'}/${s.workers_max ?? '\u2014'}`;
    const rTxt = `${s.reviewers_active ?? '\u2014'} rev`;
    const val = `${wTxt} \u00b7 ${rTxt}`;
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
    return mk(tone, val, `${wDesc}, ${rDesc}.`, val, status);
  }

  if (id === 'submit') {
    const sl = d.lane_health.submit_lane;
    if (!sl || !sl.configured) {
      const q = d.summary.approved;
      return mk(
        'neutral',
        'Not set',
        `Automated submit train not configured${q > 0 ? `; ${plural(q, 'approved task')} waiting` : ''}. Batch history \u2014.`,
        'Not configured',
        'Not configured',
        false,
      );
    }
    const tr = readTrainSummary(d);
    const q = sl.queued;
    const bo =
      sl.backoff_until_ms !== null && sl.backoff_until_ms > d.now_ms
        ? sl.backoff_until_ms - d.now_ms
        : null;
    const pt = tr && tr.asm > 0 ? (tr.pct !== null ? `${tr.pct}%` : '\u2014') : '';
    const pctShort = pt ? ` \u00b7 ${pt}` : '';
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
      'Not configured',
      'Not configured',
      false,
    );
  }
  const culprit = pl.blocked_culprit_rev;
  const live = pl.live_promoted_rev ?? d.summary.live_promoted_rev;
  const tip = pl.target_tip ?? d.summary.promoting_target_tip;
  if (culprit !== null) {
    return mk('danger', `Blocked @${culprit}`, `Blocked on culprit @${culprit}; override with a reason or land a fix.`, `Blocked @${culprit}`, `Blocked @${culprit}`);
  }
  if (pl.paused) {
    return mk('warn', 'Paused', `Holding promotions${pl.promoting > 0 ? ` (${pl.promoting} waiting)` : ''}.`, 'Paused', 'Paused');
  }
  if (pl.last_error) {
    return mk('warn', 'Warning', `Promote reported: ${pl.last_error}`, 'Warning', 'Warning');
  }
  if (pl.promoting > 0) {
    const t = tip ? `@${tip}` : `${pl.promoting} active`;
    return mk('accent', t, `Canary-checking ${plural(pl.promoting, 'change')}${tip ? ` toward @${tip}` : ''}.`, `Promoting ${t}`, 'Promoting');
  }
  if (live) {
    return mk('ok', `@${live}`, `Idle at live revision @${live}.`, `Live @${live}`, `Live @${live}`);
  }
  return mk('ok', 'Idle', 'Idle; no pending promotions.', 'Idle', 'Idle');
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
  const parkedIds = (cb?.parked_items ?? []).map((p) => p.task_id).filter(Boolean).slice(0, 100);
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

  const sl = d.lane_health.submit_lane;
  const subConfigured = Boolean(sl?.configured);
  const subGate = offline
    ? 'Needs connection'
    : !subConfigured
      ? 'Submit train not configured'
      : !sl!.controls_enabled || !caps.train_control
        ? !caps.flywheel_running
          ? 'Submit train not running'
          : 'Owner/admin permission required'
        : null;
  const subPaused = Boolean(sl?.paused);
  const subRetry = Boolean(sl?.baseline_red) || sl?.state === 'backoff';
  const subKickBusy = busyKey === 'kick_submit';
  const subTogBusy = busyKey === 'pause_submit' || busyKey === 'resume_submit';
  const subBusyText = subKickBusy
    ? 'Starting Submit\u2026'
    : busyKey === 'pause_submit'
      ? 'Pausing Submit\u2026'
      : busyKey === 'resume_submit'
        ? 'Resuming Submit\u2026'
        : null;
  const submit: readonly PipelineLaneActionSpec[] = [
    {
      cmd: 'kick_submit',
      slot: 'submit-kick',
      icon: subRetry ? 'refresh-cw' : 'play',
      label: subKickBusy ? 'Starting\u2026' : subRetry ? 'Retry' : 'Run',
      ariaLabel: subKickBusy ? 'Starting Submit\u2026' : subRetry ? 'Retry Submit lane now' : 'Run Submit lane now',
      title:
        subGate ??
        subBusyText ??
        (subPaused
          ? 'Resume Submit lane before running'
          : subRetry
            ? 'Retry Submit lane immediately'
            : 'Wake Submit lane to verify and land approved changes'),
      disabled: subGate !== null || subPaused || subKickBusy || subTogBusy,
      busy: subKickBusy,
      variant: 'default',
    },
    {
      cmd: subPaused ? 'resume_submit' : 'pause_submit',
      slot: 'submit-toggle',
      icon: subPaused ? 'play' : 'pause',
      label:
        busyKey === 'pause_submit'
          ? 'Pausing\u2026'
          : busyKey === 'resume_submit'
            ? 'Resuming\u2026'
            : subPaused
              ? 'Resume'
              : 'Pause',
      ariaLabel: subTogBusy && subBusyText ? subBusyText : subPaused ? 'Resume Submit lane' : 'Pause Submit lane',
      title: subGate ?? subBusyText ?? (subPaused ? 'Resume automated Submit lane' : 'Pause automated Submit lane'),
      disabled: subGate !== null || subKickBusy || subTogBusy,
      busy: subTogBusy,
      variant: subPaused ? 'primary' : 'default',
    },
  ];

  const pl = d.lane_health.promote_lane;
  const promConfigured = Boolean(pl?.configured);
  const promGate = offline
    ? 'Needs connection'
    : !promConfigured
      ? 'Promote train not configured'
      : !pl!.controls_enabled || !caps.train_control
        ? !caps.flywheel_running
          ? 'Promote train not running'
          : 'Owner/admin permission required'
        : null;
  const promPaused = Boolean(pl?.paused);
  const promKickBusy = busyKey === 'kick_promote';
  const promTogBusy = busyKey === 'pause_promote' || busyKey === 'resume_promote';
  const promBusyText = promKickBusy
    ? 'Starting Promote\u2026'
    : busyKey === 'pause_promote'
      ? 'Pausing Promote\u2026'
      : busyKey === 'resume_promote'
        ? 'Resuming Promote\u2026'
        : null;
  const promote: PipelineLaneActionSpec[] = [
    {
      cmd: 'kick_promote',
      slot: 'promote-kick',
      icon: 'play',
      label: promKickBusy ? 'Starting\u2026' : 'Run',
      ariaLabel: promKickBusy ? 'Starting Promote\u2026' : 'Run Promote lane now',
      title:
        promGate ??
        promBusyText ??
        (promPaused ? 'Resume Promote lane before running' : 'Wake Promote lane to roll out submitted changes'),
      disabled: promGate !== null || promPaused || promKickBusy || promTogBusy,
      busy: promKickBusy,
      variant: 'default',
    },
    {
      cmd: promPaused ? 'resume_promote' : 'pause_promote',
      slot: 'promote-toggle',
      icon: promPaused ? 'play' : 'pause',
      label:
        busyKey === 'pause_promote'
          ? 'Pausing\u2026'
          : busyKey === 'resume_promote'
            ? 'Resuming\u2026'
            : promPaused
              ? 'Resume'
              : 'Pause',
      ariaLabel: promTogBusy && promBusyText ? promBusyText : promPaused ? 'Resume Promote lane' : 'Pause Promote lane',
      title: promGate ?? promBusyText ?? (promPaused ? 'Resume automated Promote lane' : 'Pause automated Promote lane'),
      disabled: promGate !== null || promKickBusy || promTogBusy,
      busy: promTogBusy,
      variant: promPaused ? 'primary' : 'default',
    },
  ];
  if (promConfigured && pl?.blocked_culprit_rev !== null) {
    const c = pl!.blocked_culprit_rev;
    promote.push({
      cmd: 'override_promote',
      slot: 'promote-override',
      icon: 'shield-alert',
      label: 'Override\u2026',
      ariaLabel: `Override blocked promote culprit @${c}`,
      title:
        promGate ??
        promBusyText ??
        (promPaused
          ? `Resume Promote before overriding @${c}`
          : `Open Promote lane to override @${c} with a reason`),
      disabled: promGate !== null || promPaused || promKickBusy || promTogBusy,
      busy: false,
      variant: 'danger',
      opensDialog: true,
    });
  }

  return Object.freeze({ breaker, workers, submit, promote });
}

function itemMatchesStage(it: PipelineItemRow, stage: TasksPipelineStageId): boolean {
  switch (stage) {
    case 'queued':
      return it.stage === 'queued';
    case 'in_flight':
      return it.stage === 'working' || it.stage === 'in_review';
    case 'approved':
      return it.stage === 'approved';
    case 'promoting':
      return it.stage === 'submitted';
    case 'landed':
      return it.stage === 'landed';
  }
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
  let skelReady = false;
  let skelTimer: ReturnType<typeof setTimeout> | null = null;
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

  // Header toolbar (window selector, source filter, active filter clear)
  const toolbar = mkEl(doc, 'div', 'tp-toolbar');
  const winGroup = mkEl(doc, 'div', 'tp-seg');
  winGroup.setAttribute('role', 'group');
  winGroup.setAttribute('aria-label', 'Pipeline time window');
  const winBtns = new Map<TasksPipelineWindow, HTMLButtonElement>();
  for (const w of PIPELINE_WINDOWS) {
    const b = mkEl(doc, 'button', 'tp-seg-btn', w);
    b.type = 'button';
    b.dataset['window'] = w;
    b.setAttribute('aria-pressed', 'false');
    b.addEventListener(
      'click',
      () => {
        if (route.window === w) return;
        route = { ...route, window: w };
        itemsLimit = ITEMS_PAGE_SIZE;
        opts.onNavigatePatch({ window: w }, true);
        void loadPipeline({ force: true });
      },
      { signal: sig },
    );
    winBtns.set(w, b);
    winGroup.append(b);
  }

  const toolbarEnd = mkEl(doc, 'div', 'tp-toolbar-end');
  const sourceSelect = doc.createElement('imp-select') as ImpSelect;
  sourceSelect.className = 'tp-source-select';
  sourceSelect.size = 'sm';
  sourceSelect.setAttribute('aria-label', 'Filter pipeline by source');
  sourceSelect.hidden = true;
  sourceSelect.addEventListener(
    'imp-change',
    () => {
      const val = typeof sourceSelect.value === 'string' ? sourceSelect.value.trim() : '';
      const nextScope = !val || val === 'all' ? '' : val;
      if (nextScope === route.scope) return;
      route = { ...route, scope: nextScope };
      itemsLimit = ITEMS_PAGE_SIZE;
      opts.onNavigatePatch({ scope: nextScope }, true);
      void loadPipeline({ force: true });
    },
    { signal: sig },
  );

  const clearFilterBtn = mkEl(doc, 'button', 'tp-btn tp-clear-btn', 'Clear filters');
  clearFilterBtn.type = 'button';
  clearFilterBtn.dataset['action'] = 'clear-pipeline-filters';
  clearFilterBtn.hidden = true;
  clearFilterBtn.addEventListener('click', () => clearFilters(), { signal: sig });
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
  const stageGrid = mkEl(doc, 'div', 'tp-stage-grid');
  stageGrid.setAttribute('role', 'group');
  stageGrid.setAttribute('aria-label', 'Pipeline stages');
  const stageRefs = new Map<TasksPipelineStageId, StageDomRef>();
  for (const id of PIPELINE_STAGE_IDS) {
    const tile = mkEl(doc, 'div', 'tp-stage-tile');
    tile.dataset['stage'] = id;
    tile.dataset['tone'] = 'neutral';
    tile.dataset['state'] = 'idle';
    const btn = mkEl(doc, 'button', 'tp-stage-btn');
    btn.type = 'button';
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
    const dot = mkEl(doc, 'span', 'tp-dot');
    dot.setAttribute('aria-hidden', 'true');
    const reason = mkEl(doc, 'span', 'tp-stage-reason');
    flag.append(dot, reason);
    metric.append(count, flag);
    const sub = mkEl(doc, 'span', 'tp-stage-sub', '');
    btn.append(lblWrap, metric, sub);
    btn.addEventListener(
      'click',
      () => {
        const nextStage: TasksPipelineStageId | '' = route.stage === id ? '' : id;
        route = { ...route, stage: nextStage };
        itemsLimit = ITEMS_PAGE_SIZE;
        if (nextStage === 'landed') itemsTab = 'landed';
        else if (itemsTab === 'landed' && nextStage) itemsTab = null;
        opts.onNavigatePatch({ stage: nextStage }, true);
        render();
      },
      { signal: sig },
    );
    const infoBtn = mkEl(doc, 'button', 'tp-stage-info', '?');
    infoBtn.type = 'button';
    infoBtn.dataset['kpiExplain'] = id;
    infoBtn.setAttribute('aria-label', `Explain ${id} stage`);
    infoBtn.addEventListener(
      'click',
      () => toggleDrawer({ kind: 'kpi', id }, infoBtn),
      { signal: sig },
    );
    tile.append(btn, infoBtn);
    stageRefs.set(id, { tile, btn, fullLbl, shortLbl, count, flag, dot, reason, sub, infoBtn });
    stageGrid.append(tile);
  }

  const laneBar = mkEl(doc, 'div', 'tp-lane-bar');
  laneBar.setAttribute('role', 'list');
  laneBar.setAttribute('aria-label', 'Pipeline lanes');
  const laneRefs = new Map<PipelineActiveLaneId, LaneDomRef>();
  for (const [id, label, stage] of PIPELINE_LANE_SPECS) {
    const cell = mkEl(doc, 'div', 'tp-lane-cell');
    cell.setAttribute('role', 'listitem');
    cell.dataset['laneCell'] = id;
    cell.dataset['laneStage'] = stage;
    const btn = mkEl(doc, 'button', 'tp-lane-pill');
    btn.type = 'button';
    btn.dataset['lane'] = id;
    btn.setAttribute('aria-expanded', 'false');
    const dot = mkEl(doc, 'span', 'tp-dot');
    dot.setAttribute('aria-hidden', 'true');
    const name = mkEl(doc, 'span', 'tp-lane-name', label);
    const val = mkEl(doc, 'span', 'tp-lane-val', '\u2014');
    btn.append(dot, name, val);
    btn.addEventListener(
      'click',
      () => {
        if (drawerTarget?.kind === 'lane' && drawerTarget.id === id && !drawerTarget.batchId) {
          closeDrawer(true, true);
        } else {
          openDrawer({ kind: 'lane', id }, btn, true, true);
        }
      },
      { signal: sig },
    );
    const actions = mkEl(doc, 'div', 'tp-lane-actions');
    actions.setAttribute('role', 'group');
    actions.setAttribute('aria-label', `${label} actions`);
    cell.append(btn, actions);
    laneRefs.set(id, { cell, btn, dot, name, val, actions, actionBtns: new Map() });
    laneBar.append(cell);
  }

  const cycleCell = mkEl(doc, 'div', 'tp-lane-cell tp-cycle-cell');
  cycleCell.setAttribute('role', 'listitem');
  cycleCell.dataset['laneCell'] = 'cycle';
  cycleCell.dataset['laneStage'] = 'landed';
  const cycleBtn = mkEl(doc, 'button', 'tp-lane-pill tp-cycle-pill');
  cycleBtn.type = 'button';
  cycleBtn.dataset['kpiExplain'] = 'cycle';
  cycleBtn.setAttribute('aria-expanded', 'false');
  const cycleName = mkEl(doc, 'span', 'tp-lane-name', 'Cycle (24h)');
  const cycleVal = mkEl(doc, 'span', 'tp-lane-val', '\u2014');
  cycleBtn.append(cycleName, cycleVal);
  cycleBtn.addEventListener(
    'click',
    () => toggleDrawer({ kind: 'kpi', id: 'cycle' }, cycleBtn),
    { signal: sig },
  );
  cycleCell.append(cycleBtn);
  laneBar.append(cycleCell);
  stageCard.append(stageGrid, laneBar);

  // Band 2: Pipeline Items
  const itemsCard = mkEl(doc, 'section', 'tp-card tp-items-card');
  itemsCard.dataset['section'] = 'items';
  itemsCard.setAttribute('aria-label', 'Pipeline Items');
  const itemsHead = mkEl(doc, 'div', 'tp-card-head');
  const itemsTitleWrap = mkEl(doc, 'div', 'tp-head-title');
  const itemsHeading = mkEl(doc, 'h2', 'tp-h2', 'Pipeline Items');
  const itemsCount = mkEl(doc, 'span', 'tp-count', '0');
  itemsTitleWrap.append(itemsHeading, itemsCount);
  const itemsTabs = mkEl(doc, 'div', 'tp-seg tp-items-tabs');
  itemsTabs.setAttribute('role', 'tablist');
  itemsTabs.setAttribute('aria-label', 'Pipeline item buckets');
  const itemTabBtns = new Map<PipelineItemsSubTab, HTMLButtonElement>();
  const ITEM_TABS: ReadonlyArray<readonly [PipelineItemsSubTab, string]> = [
    ['action', 'Action'],
    ['active', 'Active'],
    ['deps', 'Deps'],
    ['landed', 'Landed'],
  ];
  for (const [tid, lbl] of ITEM_TABS) {
    const b = mkEl(doc, 'button', 'tp-seg-btn', lbl);
    b.type = 'button';
    b.setAttribute('role', 'tab');
    b.dataset['itemsTab'] = tid;
    b.setAttribute('aria-selected', 'false');
    b.addEventListener(
      'click',
      () => {
        itemsTab = tid;
        itemsLimit = ITEMS_PAGE_SIZE;
        render();
      },
      { signal: sig },
    );
    itemTabBtns.set(tid, b);
    itemsTabs.append(b);
  }
  itemsHead.append(itemsTitleWrap, itemsTabs);
  const itemsList = mkEl(doc, 'div', 'tp-items-list');
  itemsList.setAttribute('role', 'group');
  itemsList.setAttribute('aria-label', 'Pipeline items');
  const itemsEmpty = mkEl(doc, 'div', 'tp-items-empty');
  itemsEmpty.hidden = true;
  const itemsEmptyText = mkEl(doc, 'span', 'tp-muted', 'No tasks in this bucket.');
  const itemsEmptyClear = mkEl(doc, 'button', 'tp-btn', 'Clear filters');
  itemsEmptyClear.type = 'button';
  itemsEmptyClear.hidden = true;
  itemsEmptyClear.addEventListener('click', () => clearFilters(), { signal: sig });
  itemsEmpty.append(itemsEmptyText, itemsEmptyClear);
  const itemsMoreBtn = mkEl(doc, 'button', 'tp-btn tp-more-btn', 'Show more');
  itemsMoreBtn.type = 'button';
  itemsMoreBtn.dataset['action'] = 'show-more-items';
  itemsMoreBtn.hidden = true;
  itemsMoreBtn.addEventListener(
    'click',
    () => {
      itemsLimit += ITEMS_PAGE_SIZE;
      render();
    },
    { signal: sig },
  );
  const itemDomCache = new Map<string, ItemDomRef>();
  itemsCard.append(itemsHead, itemsList, itemsEmpty, itemsMoreBtn);

  // Band 3: Trends & Dwell
  const trendsCard = mkEl(doc, 'section', 'tp-card tp-trends-card');
  trendsCard.dataset['section'] = 'trends';
  trendsCard.setAttribute('aria-label', 'Trends and Dwell');
  const trendsHead = mkEl(doc, 'div', 'tp-card-head');
  const trendsTitle = mkEl(doc, 'h2', 'tp-h2', 'Trends & Dwell');
  const trendsSub = mkEl(doc, 'span', 'tp-muted', '');
  trendsHead.append(trendsTitle, trendsSub);
  const trendsGrid = mkEl(doc, 'div', 'tp-trends-grid');

  const pressurePanel = mkEl(doc, 'div', 'tp-trend-panel');
  pressurePanel.dataset['trend'] = 'pressure';
  const pressureHead = mkEl(doc, 'div', 'tp-trend-head');
  const pressureLbl = mkEl(doc, 'h3', 'tp-h3', 'WIP Pressure');
  const pressureStat = mkEl(doc, 'span', 'tp-trend-stat', '\u2014');
  pressureHead.append(pressureLbl, pressureStat);
  const pressurePlot = doc.createElement('imp-plot') as ImpPlot;
  pressurePlot.className = 'tp-plot';
  pressurePlot.setAttribute('aria-label', 'Active work-in-progress pressure over time');
  const pressureEmpty = mkEl(doc, 'p', 'tp-trend-empty', '\u2014 No active WIP samples in window.');
  pressureEmpty.hidden = true;
  pressurePanel.append(pressureHead, pressurePlot, pressureEmpty);

  const tpPanel = mkEl(doc, 'div', 'tp-trend-panel');
  tpPanel.dataset['trend'] = 'throughput';
  const tpHead = mkEl(doc, 'div', 'tp-trend-head');
  const tpLbl = mkEl(doc, 'h3', 'tp-h3', 'Throughput');
  const tpStat = mkEl(doc, 'span', 'tp-trend-stat', '\u2014');
  tpHead.append(tpLbl, tpStat);
  const tpPlot = doc.createElement('imp-plot') as ImpPlot;
  tpPlot.className = 'tp-plot';
  tpPlot.setAttribute('aria-label', 'Landed task throughput per hour');
  const tpEmpty = mkEl(doc, 'p', 'tp-trend-empty', '\u2014 No landed tasks in window.');
  tpEmpty.hidden = true;
  tpPanel.append(tpHead, tpPlot, tpEmpty);

  const dwellPanel = mkEl(doc, 'div', 'tp-trend-panel');
  dwellPanel.dataset['trend'] = 'dwell';
  const dwellHead = mkEl(doc, 'div', 'tp-trend-head');
  const dwellLbl = mkEl(doc, 'h3', 'tp-h3', 'Stage Dwell (p50 / p90)');
  const dwellStat = mkEl(doc, 'span', 'tp-trend-stat', '\u2014');
  dwellHead.append(dwellLbl, dwellStat);
  const dwellList = mkEl(doc, 'div', 'tp-dwell-list');
  const dwellRefs = new Map<string, DwellDomRef>();
  for (const [sid, slbl] of DWELL_ORDER) {
    const row = mkEl(doc, 'div', 'tp-dwell-row');
    row.dataset['dwellStage'] = sid;
    const name = mkEl(doc, 'span', 'tp-dwell-name', slbl);
    const bar = mkEl(doc, 'span', 'tp-dwell-track');
    bar.setAttribute('aria-hidden', 'true');
    const fill = mkEl(doc, 'span', 'tp-dwell-fill');
    bar.append(fill);
    const stat = mkEl(doc, 'span', 'tp-dwell-val', '\u2014');
    row.append(name, bar, stat);
    dwellRefs.set(sid, { row, name, fill, stat });
    dwellList.append(row);
  }
  dwellPanel.append(dwellHead, dwellList);

  trendsGrid.append(pressurePanel, tpPanel, dwellPanel);
  trendsCard.append(trendsHead, trendsGrid);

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
  drawer.addEventListener(
    'imp-close',
    () => {
      if (!mobile && drawerTarget) closeDrawer(true, true);
    },
    { signal: sig },
  );

  const sheet = doc.createElement('imp-sheet') as ImpSheet;
  sheet.className = 'tp-lane-sheet';
  sheet.side = 'bottom';
  sheet.detents = [0.6, 0.92];
  sheet.modal = true;
  sheet.dismissible = true;
  sheet.hidden = true;
  const sheetBody = mkEl(doc, 'div', 'tp-drawer-body');
  sheet.append(sheetBody);
  sheet.addEventListener(
    'imp-close',
    () => {
      if (mobile && drawerTarget) closeDrawer(true, true);
    },
    { signal: sig },
  );

  root.append(toolbar, stateSlot, mainStack, drawer, sheet);
  doc.defaultView?.addEventListener(
    'resize',
    () => {
      if (!active) return;
      const next = opts.isMobile();
      if (next === mobile) return;
      mobile = next;
      render();
    },
    { signal: sig },
  );

  function getViewData(): TasksPipelineData | null {
    return baseData ? applyOptimisticOverlay(baseData, optimistic) : null;
  }

  function clearTimers(): void {
    if (skelTimer) {
      clearTimeout(skelTimer);
      skelTimer = null;
    }
    if (warmTimer) {
      clearTimeout(warmTimer);
      warmTimer = null;
    }
    if (armTimer) {
      clearTimeout(armTimer);
      armTimer = null;
    }
  }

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
    return stageRefs.get(target.id)?.infoBtn ?? null;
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
    if (drawer.open) drawer.open = false;
    if (sheet.open) sheet.open = false;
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
    const url =
      scope.storeId && scope.storeId !== 'default'
        ? `${endpoint}?store_id=${encodeURIComponent(scope.storeId)}`
        : endpoint;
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
      if (!res.ok || (isRec(raw) && raw['ok'] === false)) {
        const msg =
          (isRec(raw) && optStr(raw['error'])) || `Control failed (HTTP ${res.status})`;
        optimistic = null;
        busyKey = null;
        render();
        settleToast(msg, 'danger');
        if (res.status === 409) void loadPipeline({ force: true, bypassEtag: true });
        return false;
      }
      const receipt = isRec(raw) && isRec(raw['receipt']) ? raw['receipt'] : null;
      const undo = receipt && isRec(receipt['undo']) ? receipt['undo'] : null;
      const undoPayload = undo && isRec(undo['payload']) ? undo['payload'] : null;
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
      optimistic = null;
      busyKey = null;
      render();
      settleToast(
        err instanceof Error && err.message ? err.message : 'Control request failed',
        'danger',
      );
      return false;
    }
  }

  async function confirmAndResetBreaker(opener: HTMLElement): Promise<void> {
    const d = getViewData();
    if (!d || busyKey) return;
    const parked = readBreakerFlags(d.lane_health.circuit_breaker).parked;
    const ok = await confirmGate({
      title: 'Reset circuit breaker?',
      description:
        parked > 0
          ? `Clears the open circuit breaker, resumes dispatch, and unparks eligible canary-parked tasks (${plural(parked, 'parked task')} currently held).`
          : 'Clears the open circuit breaker and resumes automated task dispatch.',
      confirmLabel: 'Reset breaker',
      cancelLabel: 'Cancel',
      tone: 'danger',
      reversibility: 'one-way',
      signal: sig,
      host: doc.body ?? root,
    });
    if (!ok || sig.aborted) {
      if (!sig.aborted && opener.isConnected) opener.focus({ preventScroll: true });
      return;
    }
    await sendControl(
      'reset_breaker',
      { action: 'reset_breaker', unpark_canary_tasks: true, confirmed: true },
      { working: 'Resetting circuit breaker\u2026', done: 'Circuit breaker reset' },
      { breakerReset: true, dispatchPaused: false },
    );
  }

  async function triggerUnparkAll(opener: HTMLElement): Promise<void> {
    const d = getViewData();
    const ids = (d?.lane_health.circuit_breaker?.parked_items ?? [])
      .map((p) => p.task_id)
      .filter(Boolean)
      .slice(0, 100);
    if (ids.length === 0) return;
    if (ids.length === 1) {
      const tid = ids[0]!;
      await sendControl(
        `unpark_task:${tid}`,
        { action: 'unpark_task', task_id: tid },
        { working: `Unparking ${tid}\u2026`, done: `Unparked ${tid}` },
        { unparkedIds: new Set([tid]) },
      );
      return;
    }
    if (ids.length > PIPELINE_UNPARK_ALL_CONFIRM_THRESHOLD) {
      const ok = await confirmGate({
        title: `Unpark ${ids.length} parked tasks?`,
        description: `Clears retry parks and requeues ${ids.length} tasks for dispatch.`,
        confirmLabel: `Unpark ${ids.length} tasks`,
        cancelLabel: 'Cancel',
        tone: 'warn',
        reversibility: 'one-way',
        signal: sig,
        host: doc.body ?? root,
      });
      if (!ok || sig.aborted) {
        if (!sig.aborted && opener.isConnected) opener.focus({ preventScroll: true });
        return;
      }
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
    switch (cmd) {
      case 'open_agents':
        opts.onNavigateUrl('/?view=agents');
        return;
      case 'pause_dispatch':
        void sendControl(
          'pause_dispatch',
          { action: 'pause_dispatch' },
          { working: 'Pausing dispatch\u2026', done: 'Dispatch paused' },
          { dispatchPaused: true },
        );
        return;
      case 'resume_dispatch':
        void sendControl(
          'resume_dispatch',
          { action: 'resume_dispatch' },
          { working: 'Resuming dispatch\u2026', done: 'Dispatch resumed' },
          { dispatchPaused: false },
        );
        return;
      case 'reset_breaker':
        void confirmAndResetBreaker(btn);
        return;
      case 'unpark_parked':
        void triggerUnparkAll(btn);
        return;
      case 'kick_submit':
        void sendControl(
          'kick_submit',
          { action: 'kick_train', lane: 'submit' },
          { working: 'Starting Submit lane\u2026', done: 'Submit lane triggered' },
          null,
        );
        return;
      case 'pause_submit':
        void sendControl(
          'pause_submit',
          { action: 'pause_train', lane: 'submit' },
          { working: 'Pausing Submit lane\u2026', done: 'Submit lane paused' },
          { submitPaused: true },
        );
        return;
      case 'resume_submit':
        void sendControl(
          'resume_submit',
          { action: 'resume_train', lane: 'submit' },
          { working: 'Resuming Submit lane\u2026', done: 'Submit lane resumed' },
          { submitPaused: false },
        );
        return;
      case 'kick_promote':
        void sendControl(
          'kick_promote',
          { action: 'kick_train', lane: 'promote' },
          { working: 'Starting Promote lane\u2026', done: 'Promote lane triggered' },
          null,
        );
        return;
      case 'pause_promote':
        void sendControl(
          'pause_promote',
          { action: 'pause_train', lane: 'promote' },
          { working: 'Pausing Promote lane\u2026', done: 'Promote lane paused' },
          { promotePaused: true },
        );
        return;
      case 'resume_promote':
        void sendControl(
          'resume_promote',
          { action: 'resume_train', lane: 'promote' },
          { working: 'Resuming Promote lane\u2026', done: 'Promote lane resumed' },
          { promotePaused: false },
        );
        return;
      case 'override_promote':
        focusOverrideNext = true;
        openDrawer({ kind: 'lane', id: 'promote' }, btn, true, true);
        return;
    }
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
        b.type = 'button';
        b.dataset['laneSlot'] = sp.slot;
        b.append(mkIcon(doc, sp.icon));
        const btnRef = b;
        btnRef.addEventListener(
          'click',
          () => {
            const cmd = btnRef.dataset['laneCmd'] as PipelineLaneCmd | undefined;
            if (cmd) runLaneCmd(cmd, btnRef);
          },
          { signal: sig },
        );
        ref.actionBtns.set(sp.slot, btnRef);
      }
      const cls =
        sp.variant === 'default' ? 'tp-btn tp-lane-btn' : `tp-btn tp-lane-btn tp-btn-${sp.variant}`;
      if (b.className !== cls) b.className = cls;
      setData(b, 'laneCmd', sp.cmd);
      setData(b, 'armed', sp.armed ? 'true' : null);
      if (b.disabled !== sp.disabled) b.disabled = sp.disabled;
      if (b.title !== sp.title) b.title = sp.title;
      if (b.getAttribute('aria-label') !== sp.ariaLabel) b.setAttribute('aria-label', sp.ariaLabel);
      if (sp.busy) b.setAttribute('aria-busy', 'true');
      else if (b.hasAttribute('aria-busy')) b.removeAttribute('aria-busy');
      if (sp.opensDialog) b.setAttribute('aria-haspopup', 'dialog');
      else if (b.hasAttribute('aria-haspopup')) b.removeAttribute('aria-haspopup');
      const ic = b.firstElementChild;
      if (ic && ic.getAttribute('name') !== sp.icon) ic.setAttribute('name', sp.icon);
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

  function renderDrawerContent(d: TasksPipelineData, target: PipelineDrawerTarget): void {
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
    const actsMap = buildPipelineLaneActions({
      data: d,
      offline: opts.isOffline(),
      busyKey,
      armedKey,
      hasNavigate: true,
      agentsAvailable: isAgentsViewAvailable(doc),
    });
    const mkActionRow = (specs: readonly PipelineLaneActionSpec[]): HTMLElement => {
      const row = mkEl(doc, 'div', 'tp-drawer-actions');
      for (const sp of specs) {
        if (sp.cmd === 'override_promote') continue;
        const cls = sp.variant === 'default' ? 'tp-btn' : `tp-btn tp-btn-${sp.variant}`;
        const b = mkEl(doc, 'button', cls, sp.label);
        b.type = 'button';
        b.dataset['laneAction'] = sp.cmd;
        b.disabled = sp.disabled;
        b.title = sp.title;
        b.setAttribute('aria-label', sp.ariaLabel);
        b.addEventListener('click', () => runLaneCmd(sp.cmd, b), { signal: sig });
        row.append(b);
      }
      return row;
    };
    const mkTaskLinks = (heading: string, rows: readonly PipelineItemRow[]): HTMLElement => {
      const sec = mkEl(doc, 'div', 'tp-drawer-sec');
      sec.append(mkEl(doc, 'h3', 'tp-h3', heading));
      for (const it of rows.slice(0, 8)) {
        const b = mkEl(doc, 'button', 'tp-drawer-task');
        b.type = 'button';
        b.dataset['taskId'] = it.id;
        b.append(
          mkEl(doc, 'span', 'tp-drawer-task-title', it.title),
          mkEl(doc, 'span', 'tp-muted', it.change_ref ?? it.stage_label),
        );
        b.addEventListener(
          'click',
          () => {
            closeDrawer(true, false);
            opts.onOpenTask(it.id);
          },
          { signal: sig },
        );
        sec.append(b);
      }
      return sec;
    };

    if (target.kind === 'kpi') {
      const s = d.summary;
      if (target.id === 'cycle') {
        setOverlayTitle(`Cycle Time (${d.window})`);
        const parts: HTMLElement[] = [
          mkEl(
            doc,
            'p',
            'tp-drawer-desc',
            'Elapsed time from task creation to landed completion for tasks finished in this window.',
          ),
          kvList([
            ['Median (p50)', s.cycle_sample_count > 0 ? fmtDur(s.median_cycle_ms) : '\u2014'],
            ['p90', s.cycle_sample_count > 0 ? fmtDur(s.p90_cycle_ms) : '\u2014'],
            ['Samples', String(s.cycle_sample_count)],
            ['Landed in window', String(s.landed_in_window)],
            [
              'Throughput',
              s.landed_in_window > 0 && s.changes_per_hr !== null
                ? `${formatNumber(s.changes_per_hr, { maxDecimals: 2 })}/hr`
                : '\u2014',
            ],
            s.bottleneck_reason ? ['Bottleneck', s.bottleneck_reason] : null,
          ]),
        ];
        body.replaceChildren(...parts);
        return;
      }
      const stModel = buildPipelineStages(d).find((x) => x.id === target.id)!;
      setOverlayTitle(stModel.label);
      const parts: HTMLElement[] = [];
      if (stModel.tone !== 'neutral' && stModel.healthDetail) {
        const notice = mkEl(doc, 'div', 'tp-notice');
        notice.dataset['tone'] = stModel.tone;
        const dot = mkEl(doc, 'span', 'tp-dot');
        dot.dataset['tone'] = stModel.tone;
        dot.setAttribute('aria-hidden', 'true');
        notice.append(dot, mkEl(doc, 'span', '', stModel.healthDetail));
        parts.push(notice);
      }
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
        kvRows.push(
          ['Working', String(s.working)],
          ['In review', String(s.in_review)],
          ['Workers active', s.workers_active !== null ? String(s.workers_active) : '\u2014'],
          ['Worker capacity', s.workers_max !== null ? String(s.workers_max) : '\u2014'],
          ['Reviewers active', s.reviewers_active !== null ? String(s.reviewers_active) : '\u2014'],
        );
      } else if (target.id === 'approved') {
        const slCfg = Boolean(d.lane_health.submit_lane?.configured);
        kvRows.push(
          ['In batch', slCfg ? String(s.approved_in_batch) : '\u2014'],
          ['Waiting batch', slCfg ? String(s.approved_waiting_batch) : '\u2014'],
          [
            'Submit lane',
            slCfg ? d.lane_health.submit_lane!.state : 'Not configured',
          ],
        );
      } else if (target.id === 'promoting') {
        kvRows.push(
          ['Target revision', s.promoting_target_tip ? `@${s.promoting_target_tip}` : '\u2014'],
          ['Live revision', s.live_promoted_rev ? `@${s.live_promoted_rev}` : '\u2014'],
          [
            'Promote lane',
            d.lane_health.promote_lane?.configured ? d.lane_health.promote_lane.state : 'Not configured',
          ],
        );
      } else {
        kvRows.push(
          ['Landed today', String(s.landed_today)],
          ['Landed last 1h', String(s.landed_last_1h)],
          ['Closed without code', String(s.closed_no_change_in_window)],
          ['Median cycle', s.cycle_sample_count > 0 ? fmtDur(s.median_cycle_ms) : '\u2014'],
        );
      }
      parts.push(kvList(kvRows));
      body.replaceChildren(...parts);
      return;
    }

    const info = describePipelineLane(d, target.id);
    const chip = mkEl(doc, 'div', 'tp-status-chip');
    chip.dataset['tone'] = info.tone;
    const cDot = mkEl(doc, 'span', 'tp-dot');
    cDot.dataset['tone'] = info.tone;
    cDot.setAttribute('aria-hidden', 'true');
    chip.append(cDot, mkEl(doc, 'span', '', info.statusLabel));
    const desc = mkEl(doc, 'p', 'tp-drawer-desc', info.detail);

    if (target.id === 'breaker') {
      setOverlayTitle('Dispatch & Circuit Breaker');
      const cb = d.lane_health.circuit_breaker;
      const bf = readBreakerFlags(cb);
      const parts: HTMLElement[] = [
        chip,
        desc,
        mkActionRow(actsMap.breaker),
        kvList([
          ['State', info.statusLabel],
          ['Parked tasks', String(bf.parked)],
          ['Stopped tasks', String(bf.stopped)],
          ['Ready queue', String(d.summary.ready)],
        ]),
      ];
      if (cb && cb.parked_items.length > 0) {
        const sec = mkEl(doc, 'div', 'tp-drawer-sec');
        sec.append(mkEl(doc, 'h3', 'tp-h3', `Parked Tasks (${cb.parked_items.length})`));
        const canUnpark = d.capabilities.dispatch_control && !opts.isOffline() && !busyKey;
        for (const pk of cb.parked_items.slice(0, 12)) {
          const row = mkEl(doc, 'div', 'tp-parked-row');
          const openBtn = mkEl(doc, 'button', 'tp-drawer-task', pk.title || pk.task_id);
          openBtn.type = 'button';
          openBtn.addEventListener(
            'click',
            () => {
              closeDrawer(true, false);
              opts.onOpenTask(pk.task_id);
            },
            { signal: sig },
          );
          const uBtn = mkEl(doc, 'button', 'tp-btn', 'Unpark');
          uBtn.type = 'button';
          uBtn.dataset['unparkTask'] = pk.task_id;
          uBtn.disabled = !canUnpark;
          uBtn.addEventListener(
            'click',
            () => {
              void sendControl(
                `unpark_task:${pk.task_id}`,
                { action: 'unpark_task', task_id: pk.task_id },
                { working: `Unparking ${pk.task_id}\u2026`, done: `Unparked ${pk.task_id}` },
                { unparkedIds: new Set([pk.task_id]) },
              );
            },
            { signal: sig },
          );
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
      const s = d.summary;
      const parts: HTMLElement[] = [
        chip,
        desc,
        mkActionRow(actsMap.workers),
        kvList([
          ['Workers active', s.workers_active !== null ? String(s.workers_active) : '\u2014'],
          ['Worker capacity', s.workers_max !== null ? String(s.workers_max) : '\u2014'],
          ['Reviewers active', s.reviewers_active !== null ? String(s.reviewers_active) : '\u2014'],
          ['Working tasks', String(s.working)],
          ['In review tasks', String(s.in_review)],
        ]),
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
        ['State', sl?.configured ? sl.state : 'Not configured'],
        ['Approved queued', String(sl?.queued ?? d.summary.approved)],
        ['In batch', sl?.configured ? String(sl.in_batch) : '\u2014'],
        ['Waiting batch', sl?.configured ? String(sl.waiting_batch) : '\u2014'],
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
        ? '\u2014'
        : tr.asm === 0
          ? '\u2014 (0 batches assembled)'
          : mt?.pass_pct !== null && mt?.pass_pct !== undefined
            ? `${formatNumber(mt.pass_pct, { maxDecimals: 1 })}% (${tr.sub} / ${tr.asm})`
            : '\u2014';
      batchSec.append(
        mkEl(doc, 'h3', 'tp-h3', `Batch History (${win})`),
        kvList([
          ['Batch pass rate', passText],
          ['Batches assembled', tr ? String(tr.asm) : '\u2014'],
          ['Batches submitted', tr ? String(tr.sub) : '\u2014'],
          ['Batches promoted', tr ? String(tr.prom) : '\u2014'],
          ['Conflict peels', tr ? plural(mt!.tasks_peeled, 'task') : '\u2014'],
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

      body.replaceChildren(
        chip,
        desc,
        mkActionRow(actsMap.submit),
        ...(batchesFirst ? [...batchParts, ...stateParts] : [...stateParts, ...batchParts]),
      );
      return;
    }

    // Promote lane
    setOverlayTitle('Promote Lane');
    const pl = d.lane_health.promote_lane;
    const parts: HTMLElement[] = [
      chip,
      desc,
      mkActionRow(actsMap.promote),
      kvList([
        ['State', pl?.configured ? pl.state : 'Not configured'],
        ['Promoting', String(pl?.promoting ?? d.summary.submitted)],
        ['Target revision', pl?.target_tip ? `@${pl.target_tip}` : '\u2014'],
        ['Live revision', pl?.live_promoted_rev ? `@${pl.live_promoted_rev}` : '\u2014'],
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
      ovBtn.type = 'button';
      ovBtn.dataset['laneAction'] = 'confirm_override_promote';
      const canOv = () =>
        pl.controls_enabled &&
        d.capabilities.train_control &&
        !pl.paused &&
        !opts.isOffline() &&
        !busyKey &&
        overrideDraft.trim().length > 0;
      ovBtn.disabled = !canOv();
      inp.addEventListener(
        'input',
        () => {
          overrideDraft = inp.value;
          ovBtn.disabled = !canOv();
        },
        { signal: sig },
      );
      ovBtn.addEventListener(
        'click',
        () => {
          const reason = overrideDraft.trim();
          if (!reason) {
            workingToasts.emit({ title: 'Enter a reason to override the blocked culprit.', tone: 'warn' });
            return;
          }
          void (async () => {
            const confirmed = await confirmGate({
              title: `Override promote block at @${culprit}?`,
              description: `Forces a promote attempt past quarantined culprit @${culprit} (reason: \u201c${reason}\u201d). Canary verification still runs before cutover.`,
              confirmLabel: `Override @${culprit}`,
              cancelLabel: 'Cancel',
              tone: 'danger',
              reversibility: 'one-way',
              signal: sig,
              host: doc.body ?? root,
            });
            if (!confirmed || sig.aborted) {
              if (!sig.aborted && ovBtn.isConnected) ovBtn.focus({ preventScroll: true });
              return;
            }
            const ok = await sendControl(
              'kick_promote',
              {
                action: 'kick_train',
                lane: 'promote',
                override_culprit_rev: culprit,
                reason,
                confirmed: true,
              },
              {
                working: `Overriding @${culprit}\u2026`,
                done: `Overrode @${culprit} and started Promote`,
              },
              { culpritCleared: true },
            );
            if (ok) overrideDraft = '';
          })();
        },
        { signal: sig },
      );
      ovSec.append(inp, ovBtn);
      parts.push(ovSec);
    }
    const promotingItems = d.items.filter((i) => i.stage === 'submitted');
    if (promotingItems.length > 0) parts.push(mkTaskLinks('Promoting Now', promotingItems));
    body.replaceChildren(...parts);
  }

  function renderTrends(d: TasksPipelineData): void {
    const s = d.summary;
    setTxt(
      trendsSub,
      s.bottleneck_reason ? `${d.window} \u00b7 ${s.bottleneck_reason}` : `Window: ${d.window}`,
    );
    setTxt(pressureStat, `${s.active_wip} active`);
    setTxt(
      tpStat,
      s.landed_in_window > 0 && s.changes_per_hr !== null
        ? `${formatNumber(s.changes_per_hr, { maxDecimals: 1 })}/hr \u00b7 ${s.landed_in_window} landed`
        : s.landed_in_window > 0
          ? `${s.landed_in_window} landed`
          : '\u2014',
    );
    setTxt(
      dwellStat,
      s.cycle_sample_count > 0
        ? `Cycle ${fmtDur(s.median_cycle_ms)} / ${fmtDur(s.p90_cycle_ms)}`
        : 'Cycle \u2014',
    );

    const stageMap = new Map(d.stages.map((st) => [st.id, st]));
    let maxDwell = 0;
    for (const [sid] of DWELL_ORDER) {
      const st = stageMap.get(sid);
      const v = st && st.sample_count > 0 ? (st.p90_dwell_ms ?? st.median_dwell_ms ?? 0) : 0;
      if (v > maxDwell) maxDwell = v;
    }
    for (const [sid] of DWELL_ORDER) {
      const ref = dwellRefs.get(sid)!;
      const st = stageMap.get(sid);
      const hasSamples = Boolean(st && st.sample_count > 0 && st.median_dwell_ms !== null);
      const v = hasSamples ? (st!.p90_dwell_ms ?? st!.median_dwell_ms ?? 0) : 0;
      const pct = maxDwell > 0 && v > 0 ? Math.max(4, Math.round((v / maxDwell) * 100)) : 0;
      ref.fill.style.inlineSize = `${pct}%`;
      setData(ref.row, 'bottleneck', s.bottleneck_stage === sid ? 'true' : null);
      setTxt(
        ref.stat,
        hasSamples ? `${fmtDur(st!.median_dwell_ms)} / ${fmtDur(st!.p90_dwell_ms)}` : '\u2014',
      );
    }

    const pb = d.pressure_buckets;
    const tb = d.throughput_buckets;
    const plotKey = `${d.window}:${pb.length}:${pb.map((b) => b.total).join(',')}:${tb.length}:${tb.map((b) => `${b.total}@${b.rate_per_hr}`).join(',')}`;
    if (plotKey === lastPlotKey) return;
    lastPlotKey = plotKey;

    const hasPressure = pb.length >= 2 && pb.some((b) => b.total > 0);
    pressurePlot.hidden = !hasPressure;
    pressureEmpty.hidden = !pressurePlot.hidden;
    if (hasPressure) {
      const xs = pb.map((_, i) => i);
      const pMarks: PlotMark[] = [];
      for (const [sid, slbl, tone] of STAGE_SERIES) {
        const ys = pb.map((b) => b.by_stage[sid] ?? 0);
        if (ys.some((y) => y > 0)) {
          pMarks.push({ type: 'line', data: { x: xs, y: ys }, x: 'x', y: 'y', label: slbl, tone });
        }
      }
      pressurePlot.x = { tickFormat: (v: number) => pb[Math.round(v)]?.label ?? '' };
      pressurePlot.y = { domain: [0, Math.max(1, ...pb.map((b) => b.total))], grid: true };
      pressurePlot.marks = pMarks;
    }

    const hasTp = tb.length >= 2 && tb.some((b) => b.total > 0);
    tpPlot.hidden = !hasTp;
    tpEmpty.hidden = !tpPlot.hidden;
    if (hasTp) {
      const xs = tb.map((_, i) => i);
      const rates = tb.map((b) => b.rate_per_hr);
      const rolling = tb.map((b) => b.rolling_avg_per_hr);
      const maxY = Math.max(1, ...rates, ...rolling);
      tpPlot.x = { tickFormat: (v: number) => tb[Math.round(v)]?.label ?? '' };
      tpPlot.y = { domain: [0, maxY], grid: true };
      tpPlot.marks = [
        { type: 'bar', data: { x: xs, y: rates }, x: 'x', y: 'y', label: 'Landed/hr', tone: 'accent' },
        { type: 'line', data: { x: xs, y: rolling }, x: 'x', y: 'y', label: 'Rolling avg', tone: 'ok' },
      ];
    }
  }

  function render(): void {
    setData(root, 'mobile', mobile ? 'true' : null);
    for (const [w, b] of winBtns) {
      const sel = route.window === w ? 'true' : 'false';
      if (b.getAttribute('aria-pressed') !== sel) b.setAttribute('aria-pressed', sel);
    }
    const filtered = hasFilters();
    clearFilterBtn.hidden = !filtered;

    const d = getViewData();
    if (!d) {
      mainStack.hidden = true;
      if (drawer.open) drawer.open = false;
      if (sheet.open) sheet.open = false;
      if (opts.isOffline() && !loading) {
        setLoadState('offline');
        stateSlot.hidden = false;
        const card = doc.createElement('imp-state-card');
        card.setAttribute('variant', 'offline');
        card.setAttribute('heading', 'Pipeline not cached yet');
        card.setAttribute('description', 'Reconnect to load task pipeline stages, lanes, and trends.');
        stateSlot.replaceChildren(card);
        return;
      }
      if (errorMsg && !loading) {
        setLoadState('error');
        stateSlot.hidden = false;
        const card = doc.createElement('imp-state-card');
        card.setAttribute('variant', 'error');
        card.setAttribute('heading', 'Could not load pipeline');
        card.setAttribute('description', errorMsg);
        const retry = mkEl(doc, 'button', 'tp-btn tp-btn-primary', 'Retry');
        retry.type = 'button';
        retry.addEventListener('click', () => void loadPipeline({ force: true, bypassEtag: true }), {
          signal: sig,
        });
        stateSlot.replaceChildren(card, retry);
        return;
      }
      if (loading && skelReady) {
        setLoadState('skeleton');
        stateSlot.hidden = false;
        if (!stateSlot.querySelector('[data-part="pipeline-skeleton"]')) {
          const skWrap = mkEl(doc, 'div', 'tp-skel-wrap');
          skWrap.dataset['part'] = 'pipeline-skeleton';
          skWrap.setAttribute('aria-hidden', 'true');
          for (const cls of ['tp-skel-band', 'tp-skel-list', 'tp-skel-trends']) {
            const sk = doc.createElement('imp-skeleton');
            sk.className = cls;
            sk.setAttribute('variant', 'rect');
            sk.setAttribute('delay', '0');
            skWrap.append(sk);
          }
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
      ref.btn.setAttribute('aria-pressed', String(selected));
      if (ref.btn.getAttribute('aria-label') !== st.ariaLabel) {
        ref.btn.setAttribute('aria-label', st.ariaLabel);
        ref.btn.title = st.healthDetail ? `${st.ariaLabel} \u2014 ${st.healthDetail}` : st.ariaLabel;
      }
      setTxt(ref.fullLbl, st.label);
      setTxt(ref.shortLbl, st.shortLabel);
      setTxt(ref.count, String(st.count));
      if (st.tone !== 'neutral' && st.flagLabel) {
        ref.flag.hidden = false;
        setData(ref.dot, 'tone', st.tone);
        setTxt(ref.reason, st.flagLabel);
      } else {
        ref.flag.hidden = true;
        setData(ref.dot, 'tone', null);
        setTxt(ref.reason, '');
      }
      setTxt(ref.sub, st.sub);
      const infoLbl = `Explain ${st.label}`;
      if (ref.infoBtn.getAttribute('aria-label') !== infoLbl) {
        ref.infoBtn.setAttribute('aria-label', infoLbl);
        ref.infoBtn.title = infoLbl;
      }
      const kpiOpen = drawerTarget?.kind === 'kpi' && drawerTarget.id === st.id;
      ref.infoBtn.setAttribute('aria-expanded', String(kpiOpen));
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
      ref.btn.setAttribute('aria-expanded', String(isOpen));
      const aria = `${label}: ${info.fullVal}`;
      if (ref.btn.getAttribute('aria-label') !== aria) ref.btn.setAttribute('aria-label', aria);
      if (ref.btn.title !== info.detail) ref.btn.title = info.detail;
      setTxt(ref.name, label);
      setTxt(ref.val, mobile ? info.shortVal : info.fullVal);
      syncLaneActions(id, ref, laneActions[id]);
    }
    const cycHead = `Cycle (${d.window})`;
    const cycFull =
      d.summary.cycle_sample_count > 0
        ? `${fmtDur(d.summary.median_cycle_ms)} \u00b7 p90 ${fmtDur(d.summary.p90_cycle_ms)}`
        : '\u2014';
    const cycText =
      mobile && d.summary.cycle_sample_count > 0 ? fmtDur(d.summary.median_cycle_ms) : cycFull;
    setTxt(cycleName, mobile ? 'Cycle' : cycHead);
    setTxt(cycleVal, cycText);
    const cycAria = `${cycHead}: ${cycFull}`;
    if (cycleBtn.getAttribute('aria-label') !== cycAria) {
      cycleBtn.setAttribute('aria-label', cycAria);
      cycleBtn.title = cycAria;
    }
    const cycOpen = drawerTarget?.kind === 'kpi' && drawerTarget.id === 'cycle';
    cycleBtn.setAttribute('aria-expanded', String(cycOpen));
    setData(cycleCell, 'drawerOpen', cycOpen ? 'true' : null);

    // Band 2: Pipeline Items
    const qTokens = route.q.trim().toLowerCase().split(/\s+/).filter(Boolean);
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
          : buckets.action.length > 0
            ? 'action'
            : buckets.active.length > 0
              ? 'active'
              : buckets.deps.length > 0
                ? 'deps'
                : buckets.landed.length > 0
                  ? 'landed'
                  : itemsTab ?? 'active';
    for (const [tid, lbl] of ITEM_TABS) {
      const b = itemTabBtns.get(tid)!;
      const cnt = buckets[tid].length;
      setTxt(b, `${lbl} (${cnt})`);
      b.setAttribute('aria-selected', String(tid === chosenTab));
    }
    setTxt(itemsCount, String(matched.length));
    const bucketRows = buckets[chosenTab];
    const shown = bucketRows.slice(0, itemsLimit);
    const rowEls: HTMLButtonElement[] = [];
    for (const it of shown) {
      let ref = itemDomCache.get(it.id);
      if (!ref) {
        const row = mkEl(doc, 'button', 'tp-item-row');
        row.type = 'button';
        row.dataset['pipelineItem'] = it.id;
        const pri = mkEl(doc, 'span', 'tp-item-pri');
        const title = mkEl(doc, 'span', 'tp-item-title');
        const stage = mkEl(doc, 'span', 'tp-item-stage');
        const meta = mkEl(doc, 'span', 'tp-item-meta');
        row.append(pri, title, stage, meta);
        const taskId = it.id;
        row.addEventListener('click', () => opts.onOpenTask(taskId), { signal: sig });
        ref = { row, pri, title, stage, meta };
        itemDomCache.set(it.id, ref);
      }
      const isSel = route.task === it.id;
      setData(ref.row, 'selected', isSel ? 'true' : null);
      setData(ref.row, 'stage', it.stage);
      if (isSel) ref.row.setAttribute('aria-current', 'true');
      else if (ref.row.hasAttribute('aria-current')) ref.row.removeAttribute('aria-current');
      const priTone = it.priority <= 0 ? 'danger' : it.priority === 1 ? 'warn' : 'neutral';
      setData(ref.pri, 'tone', priTone);
      setTxt(ref.pri, `P${Math.max(0, Math.min(4, it.priority))}`);
      setTxt(ref.title, it.title);
      const badgeTone: PipelineTone =
        it.dispatch_parked || it.conflict_peeled
          ? 'warn'
          : it.stage === 'landed'
            ? 'ok'
            : it.stage === 'working' || it.stage === 'in_review' || it.stage === 'submitted'
              ? 'accent'
              : 'neutral';
      setData(ref.stage, 'tone', badgeTone);
      setTxt(
        ref.stage,
        it.dispatch_parked ? 'Parked' : it.conflict_peeled ? 'Peeled' : it.stage_label,
      );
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
        filtered
          ? 'No pipeline items match the active filters.'
          : 'No tasks in this pipeline bucket yet.',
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
      renderDrawerContent(d, drawerTarget);
      if (mobile) {
        if (drawer.open) drawer.open = false;
        if (!sheet.open) sheet.open = true;
      } else {
        if (sheet.open) sheet.open = false;
        if (!drawer.open) drawer.open = true;
      }
    } else {
      if (drawer.open) drawer.open = false;
      if (sheet.open) sheet.open = false;
    }

    // Optional section deep-link scroll
    if (route.section && route.section !== lastScrolledSection) {
      lastScrolledSection = route.section;
      const secEl =
        route.section === 'items'
          ? itemsCard
          : route.section === 'trends'
            ? trendsCard
            : null;
      secEl?.scrollIntoView?.({ block: 'nearest' });
    } else if (!route.section) {
      lastScrolledSection = '';
    }
  }

  function applyCachedSync(scope: TasksCacheScope, cache: TasksOfflineCacheLike | null, key: string): boolean {
    const hit = peekTasksPage(client, cache, key, scope);
    if (!hit) return false;
    const parsed = parseTasksPipelineResponse(hit.raw);
    if (!parsed) return false;
    baseData = parsed;
    activeEtag = hit.etag;
    activeRaw = hit.raw;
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
    const hadSyncHit = applyCachedSync(scope, cache, cacheKey);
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
    if (skelTimer) {
      clearTimeout(skelTimer);
      skelTimer = null;
    }
    if (!baseData) {
      skelReady = false;
      skelTimer = setTimeout(() => {
        skelTimer = null;
        if (!sig.aborted && reqSeq === mySeq && loading && !baseData) {
          skelReady = true;
          render();
        }
      }, TASKS_LOADING_DELAY_MS);
    }
    render();

    const run = (async (): Promise<void> => {
    try {
      // Async L2 IDB fallback if L1/peekPage missed.
      if (!hadSyncHit && cache) {
        const asyncHit = await getTasksPage(cache, cacheKey, scope);
        if (sig.aborted || myAc.signal.aborted || mySeq !== reqSeq || getTasksCacheEpoch(client) !== epochAtStart) {
          return;
        }
        if (asyncHit && !baseData) {
          const parsed = parseTasksPipelineResponse(asyncHit.raw);
          if (parsed) {
            baseData = parsed;
            activeEtag = asyncHit.etag;
            activeRaw = asyncHit.raw;
            render();
          }
        }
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
      if (sig.aborted || myAc.signal.aborted || mySeq !== reqSeq || getTasksCacheEpoch(client) !== epochAtStart) {
        return;
      }
      loading = false;
      if (skelTimer) {
        clearTimeout(skelTimer);
        skelTimer = null;
      }
      skelReady = false;
      if (!res.notModified) {
        const parsed = parseTasksPipelineResponse(res.raw);
        if (!parsed) {
          throw new TaskApiError('Invalid pipeline response payload.', { status: 500 });
        }
        baseData = parsed;
        activeEtag = res.etag;
        activeRaw = res.raw;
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
      if (warmTimer) {
        clearTimeout(warmTimer);
        warmTimer = null;
      }
      if (baseData?.warming && active) {
        warmTimer = setTimeout(() => {
          warmTimer = null;
          if (!sig.aborted && active) void loadPipeline({ force: true });
        }, 600);
      }
    } catch (err) {
      if (sig.aborted || myAc.signal.aborted || mySeq !== reqSeq || getTasksCacheEpoch(client) !== epochAtStart) {
        return;
      }
      loading = false;
      if (skelTimer) {
        clearTimeout(skelTimer);
        skelTimer = null;
      }
      skelReady = false;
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
      reqAc?.abort();
      reqAc = null;
      inFlightKey = '';
      inFlightPromise = null;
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
      skelReady = false;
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
        setTxt(ref.val, '\u2014');
        ref.btn.title = '';
      }
      setTxt(cycleVal, '\u2014');
      setTxt(itemsCount, '0');
      itemDomCache.clear();
      itemsList.replaceChildren();
      drawer.title = '';
      sheet.title = '';
      drawerBody.replaceChildren();
      sheetBody.replaceChildren();
      if (drawer.open) drawer.open = false;
      if (sheet.open) sheet.open = false;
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
      const toks = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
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
        reqAc?.abort();
        reqAc = null;
        inFlightKey = '';
        inFlightPromise = null;
        if (warmTimer) {
          clearTimeout(warmTimer);
          warmTimer = null;
        }
        if (drawer.open) drawer.open = false;
        if (sheet.open) sheet.open = false;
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
      reqAc?.abort();
      reqAc = null;
      clearTimers();
      workingToasts.clear();
      ac.abort();
      root.remove();
    },
  };
}
