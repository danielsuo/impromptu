// plugins/tasks/ui — Tasks bottom-nav/rail slot, live attention badge watcher, `tasks.board`, & `tasks.detail`
// (`specs/tasks.md`).
// Zero cross-plugin imports: depends only on `@imp/core/*`, `@imp/components/*`, and structural Workbench host interfaces.

import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import { MISSING_VALUE } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import type { ChromeSummarySnapshot, PluginSyncStatus, QueryResult } from '@imp/core/mount';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive';
import type { JsonValue, SyncStatus } from '@imp/core/state';
import type { WidgetRegistry } from '@imp/core/widgets';
import { toast } from '@imp/components/toast';

import {
  TASKS_BOARD_MANIFEST,
  TASKS_BOARD_WIDGET,
  type TasksBoardHandle,
  type TasksBoardHost,
  mountTasksBoard,
  registerWidgets as registerBoardAndDetailWidgets,
} from './tasks_board.js';
import {
  TASKS_TOOL_ACCESS_SYNC_EVENT,
  type MergeTrainSummary,
  type NeedsYouCounts,
  type StageCounts,
  type TaskDefaultTabSetting,
  formatTasksBlocked,
  normalizeDefaultTabSetting,
  parseMergeTrainSummary,
  parseNeedsYouCounts,
  parseStageCounts,
} from './tasks_model.js';
import {
  TaskApiError,
  type TasksCacheScope,
  type TasksCacheScopeInput,
  type TasksOfflineCacheLike,
  acquireTasksCacheLease,
  clearTasksMemoryCache,
  createTasksSyncTracker,
  getTasksCacheEpoch,
  getTasksMutationGen,
  getTasksOfflineCache,
  getTasksPage,
  isTasksOutboxState,
  isTasksSyncAuthRequired,
  peekTasksPage,
  putTasksPage,
  resolveTasksCacheScope,
  singleFlightTasksGet,
  submitTaskCreate,
  submitTaskUpdate,
  syncTasksCacheScope,
  tasksSummaryCacheKey,
} from './tasks_offline.js';
import {
  TASKS_DETAIL_MANIFEST,
  TASKS_DETAIL_WIDGET,
  type TaskMarkdownOptions,
  type TaskProfileLinkOptions,
  type TasksDetailHandle,
  type TasksReadableState,
  type TasksStoreDeltaEvent,
  type TasksStoreNodeLike,
  type TasksSubscribeStoreDelta,
  type TasksUiHost,
  appendTaskInlineMarkdown,
  bumpTasksMutationEpoch,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskProfileLink,
  createTaskResolutionBadge,
  createTaskWaitingBadge,
  decisionOptionVariant,
  flushTaskMarkdown,
  formatWaitingLabel,
  isTasksRelevantDelta,
  mountTasksDetail,
  renderTaskDecisionPacket,
  resolveTasksClient,
  setTaskBlockMarkdown,
  setTaskInlineMarkdown,
  setTaskMentionText,
  setTaskRichMarkdown,
} from './tasks_detail.js';

export {
  TASKS_BOARD_MANIFEST,
  TASKS_BOARD_WIDGET,
  TASKS_DETAIL_MANIFEST,
  TASKS_DETAIL_WIDGET,
  appendTaskInlineMarkdown,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskProfileLink,
  createTaskResolutionBadge,
  createTaskWaitingBadge,
  decisionOptionVariant,
  flushTaskMarkdown,
  formatWaitingLabel,
  isTasksRelevantDelta,
  mountTasksBoard,
  mountTasksDetail,
  renderTaskDecisionPacket,
  setTaskBlockMarkdown,
  setTaskInlineMarkdown,
  setTaskMentionText,
  setTaskRichMarkdown,
};
export type {
  TaskMarkdownOptions,
  TaskProfileLinkOptions,
  TasksBoardHandle,
  TasksBoardHost,
  TasksDetailHandle,
  TasksStoreDeltaEvent,
  TasksSubscribeStoreDelta,
  TasksUiHost,
};
export * from './tasks_model.js';
export * from './tasks_offline.js';
export * from './tasks_views.js';

export const TASKS_NAV_SLOT_ID = 'tasks' as const;
export const TASKS_NAV_ORDER = 30;
export const TASKS_SUMMARY_PATH: string = ['', 'api', 'tasks', 'summary'].join('/');
export const DEFAULT_TASKS_BADGE_CAP = 99;

export type TasksBadgePreset =
  | 'in_progress'
  | 'needs_you'
  | 'waiting_on_me'
  | 'needs_decision'
  | 'attention'
  | 'active'
  | 'open'
  | 'custom'
  | 'none';

export type TasksBadgeConcreteTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
export type TasksBadgeTone = 'auto' | TasksBadgeConcreteTone;

export interface TasksBadgeConfig {
  readonly preset: TasksBadgePreset;
  readonly tone: TasksBadgeTone;
  readonly cap: number;
  readonly hasExplicitPreset: boolean;
  readonly hasExplicitTone: boolean;
  readonly hasExplicitCap: boolean;
}

export interface TasksSummarySnapshot {
  readonly count: number | null;
  readonly hidden: boolean;
  readonly preset: TasksBadgePreset | null;
  readonly tone: TasksBadgeConcreteTone | null;
  readonly cap: number | null;
  readonly ariaLabel: string | null;
  readonly defaultTab?: TaskDefaultTabSetting | null;
  readonly inProgressCount: number | null;
  readonly blockedCount: number | null;
  readonly needsDecisionCount: number | null;
  readonly attentionCount: number | null;
  readonly proposalCount: number | null;
  readonly pendingToolAccessCount?: number | null;
  readonly activeCount: number | null;
  readonly openCount: number | null;
  readonly customCount: number | null;
  readonly total: number | null;
  readonly truncated: boolean;
  readonly needsYouCounts?: NeedsYouCounts | null;
  readonly stageCounts?: StageCounts | null;
  readonly todoReadyCount?: number | null;
  readonly runningCount?: number | null;
  readonly done30mCount?: number | null;
  readonly done24hCount?: number | null;
  readonly defaultDeferMs?: number | null;
  readonly mergeTrain?: MergeTrainSummary | null;
}

export interface TasksChromeSecondaryBadge {
  readonly tone: TasksBadgeConcreteTone;
  readonly count: number;
  readonly cap: number;
}

export interface TasksChromeIndicator {
  readonly tone: TasksBadgeConcreteTone;
  readonly count: number;
  readonly cap: number;
  readonly secondary?: TasksChromeSecondaryBadge;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface TasksPageUnwindContext {
  readonly state: {
    readonly edges?: (
      id: string,
      dir: 'out' | 'in' | 'both',
      kind?: string,
    ) => { readonly peek: () => readonly { readonly dst?: string }[] };
  };
}

export type TasksAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface TasksAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: TasksAuxTone;
  readonly params?: Readonly<Record<string, string>>;
}

export interface TasksAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: TasksAuxTone;
  readonly rows?: readonly TasksAuxViewRow[];
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface TasksPageRuntimeHook {
  readonly id: 'tasks';
  readonly indicator: ReadonlySignal<TasksChromeIndicator | null>;
  readonly auxData?: ReadonlySignal<TasksAuxViewSnapshot | null>;
  readonly renderAuxView?: (container: HTMLElement, ctx: { readonly signal: AbortSignal }) => void;
  readonly parseSlashArgs?: (raw: string) => Readonly<Record<string, string>> | null;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx: TasksPageUnwindContext,
  ) => Readonly<Record<string, string>> | null;
  readonly detailReplyCommandId?: string;
}

export interface TasksSlashAliasSpec {
  readonly slash: 'task';
  readonly title: '/task';
  readonly commandId: 'tasks.create';
  readonly description: string;
  readonly icon: 'plus';
  readonly parseArgs: (raw: string) => Readonly<Record<string, string>>;
}

export interface TasksWorkbenchPluginContribution {
  readonly plugin: 'tasks';
  readonly pageHooks: readonly [TasksPageRuntimeHook];
  readonly slashAliases: readonly [TasksSlashAliasSpec];
}

const TASK_ID_SLASH_RE = /^task-[a-z0-9][a-z0-9_-]*$/i;

/** Parses `/tasks [global|explore|pipeline|attention|<focus>]` slash command arguments. */
export function parseTasksSlashArgs(raw: string): Record<string, string> {
  const arg = raw.trim();
  if (!arg) return {};
  const lower = arg.toLowerCase();
  if (lower === 'global' || lower === 'attention') return { tab: 'global' };
  if (lower === 'explore') return { tab: 'explore' };
  if (lower === 'pipeline') return { tab: 'pipeline' };
  if (lower.startsWith('pipeline ')) {
    const sub = arg.slice('pipeline '.length).trim();
    const subLc = sub.toLowerCase();
    if (subLc === '6h' || subLc === '24h' || subLc === '4d' || subLc === '7d') {
      return { tab: 'pipeline', window: subLc };
    }
    if (subLc.startsWith('lane:') || subLc.startsWith('batch:') || subLc.startsWith('kpi:')) {
      return { tab: 'pipeline', focus: sub };
    }
    return { tab: 'pipeline', stage: subLc };
  }
  return { focus: arg };
}

/** Parses `/task [task-<id>|<title>]` slash command arguments (open existing ID or quick-create title). */
export function parseTaskSlashArgs(raw: string): Record<string, string> {
  const arg = raw.trim();
  if (!arg) return {};
  if (TASK_ID_SLASH_RE.test(arg)) return { task: arg };
  return { title: arg };
}

/** Unwinds `tasks` detail route: closes open `task` drawer first, resets `batch:<id>`, else walks `focus` up `subtask_of`. */
export function unwindTasksPageDetail(
  params: Readonly<Record<string, string>>,
  ctx: TasksPageUnwindContext,
): Readonly<Record<string, string>> | null {
  const curTask = params['task'] ?? '';
  if (curTask) return { task: '' };
  const curFocus = params['focus'] ?? '';
  if (!curFocus) return null;
  const focusLc = curFocus.toLowerCase();
  if (focusLc.startsWith('batch:') || focusLc.startsWith('lane:') || focusLc.startsWith('kpi:')) {
    return { focus: '' };
  }
  const rawDst = (ctx.state.edges?.(curFocus, 'out', 'subtask_of').peek()[0]?.dst ?? '').trim();
  const parentId = rawDst.startsWith('node:') ? rawDst.slice(5).trim() : rawDst;
  const nextFocus = parentId && parentId !== curFocus ? parentId : '';
  return { focus: nextFocus };
}

export interface TasksWorkbenchHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus | PluginSyncStatus> };
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly document?: Document | null;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getViewerUserName?: () => string;
  readonly settingsSnapshot?: ReadonlySignal<unknown>;
  readonly view?: ReadonlySignal<string>;
  readonly registerPlugin: (contribution: TasksWorkbenchPluginContribution) => () => void;
}

export interface TasksSummaryWatcherOptions {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus | PluginSyncStatus> };
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>;
  readonly subscribeStoreDelta?: TasksSubscribeStoreDelta;
  readonly document?: Document | null;
  readonly minRefreshIntervalMs?: number;
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly cacheScope?: TasksCacheScopeInput;
  readonly getViewerUserName?: () => string;
  readonly settingsSnapshot?: ReadonlySignal<unknown>;
  readonly view?: ReadonlySignal<string>;
  readonly initialSummary?: TasksSummarySnapshot | null;
  readonly initialPreset?: TasksBadgePreset;
  readonly initialTone?: TasksBadgeTone;
  readonly initialCap?: number;
  readonly pollOnSeq?: boolean;
  readonly signal?: AbortSignal;
}

export interface TasksSummaryWatcher {
  readonly summary: ReadonlySignal<TasksSummarySnapshot | null>;
  readonly preset: ReadonlySignal<TasksBadgePreset>;
  readonly config: ReadonlySignal<TasksBadgeConfig>;
  readonly indicator: ReadonlySignal<TasksChromeIndicator | null>;
  refresh: (forceProbe?: boolean) => Promise<void>;
  setSummary: (next: TasksSummarySnapshot | null) => void;
  setPreset: (next: TasksBadgePreset) => void;
  setTone: (next: TasksBadgeTone) => void;
  setCap: (next: number) => void;
  dispose: () => void;
}

const VALID_PRESETS: ReadonlySet<TasksBadgePreset> = new Set([
  'in_progress',
  'needs_you',
  'waiting_on_me',
  'needs_decision',
  'attention',
  'active',
  'open',
  'custom',
  'none',
]);

const VALID_TONES: ReadonlySet<TasksBadgeConcreteTone> = new Set([
  'neutral',
  'accent',
  'ok',
  'warn',
  'danger',
]);

const DEFAULT_PRESET_TONE: Readonly<Record<TasksBadgePreset, TasksBadgeConcreteTone>> = Object.freeze({
  in_progress: 'accent',
  needs_you: 'warn',
  waiting_on_me: 'warn',
  needs_decision: 'warn',
  attention: 'warn',
  active: 'accent',
  open: 'neutral',
  custom: 'accent',
  none: 'neutral',
});

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function readNonNegInt(v: unknown): number | null {
  if (typeof v !== 'number' || !Number.isFinite(v) || v < 0) return null;
  return Math.floor(v);
}

function clampBadgeCap(raw: unknown): number | null {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return null;
  const n = Math.floor(raw);
  if (n < 1) return 1;
  if (n > 999) return 999;
  return n;
}

function parsePresetOrNull(raw: unknown): TasksBadgePreset | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as TasksBadgePreset;
  return VALID_PRESETS.has(clean) ? clean : null;
}

function parseConcreteToneOrNull(raw: unknown): TasksBadgeConcreteTone | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim().toLowerCase() as TasksBadgeConcreteTone;
  return VALID_TONES.has(clean) ? clean : null;
}

/** Normalizes `[plugins.tasks.badge].preset` config strings (`'in_progress'` default). */
export function normalizeTasksBadgePreset(raw: unknown): TasksBadgePreset {
  return parsePresetOrNull(raw) ?? 'in_progress';
}

/** Normalizes `[plugins.tasks.badge].tone` config strings (`'auto'` default). */
export function normalizeTasksBadgeTone(raw: unknown): TasksBadgeTone {
  if (typeof raw !== 'string') return 'auto';
  const clean = raw.trim().toLowerCase();
  if (clean === 'auto') return 'auto';
  return parseConcreteToneOrNull(clean) ?? 'auto';
}

/** Normalizes `[plugins.tasks.badge].cap` (`1..=999`, default `99`). */
export function normalizeTasksBadgeCap(raw: unknown): number {
  return clampBadgeCap(raw) ?? DEFAULT_TASKS_BADGE_CAP;
}

/** Builds the tasks summary URL with optional `store_id` query param for non-default stores. */
export function buildTasksSummaryUrl(storeId: string | undefined): string {
  const clean = (storeId ?? '').trim();
  if (!clean || clean === 'default') return TASKS_SUMMARY_PATH;
  return `${TASKS_SUMMARY_PATH}?store_id=${encodeURIComponent(clean)}`;
}

/** Parses `TaskBadgeSummary` (top-level, nested `badge`, or partial count fields). */
export function parseTasksSummaryPayload(raw: unknown): TasksSummarySnapshot | null {
  if (!isRecord(raw)) return null;
  const badge = isRecord(raw['badge']) ? raw['badge'] : raw;

  const count = readNonNegInt(badge['count']);
  const hidden = typeof badge['hidden'] === 'boolean' ? badge['hidden'] : count === 0;
  const preset = parsePresetOrNull(badge['preset']);
  const tone = parseConcreteToneOrNull(badge['tone']);
  const cap = clampBadgeCap(badge['cap']);
  const rawAria = badge['aria_label'] ?? badge['ariaLabel'];
  const ariaLabel = typeof rawAria === 'string' && rawAria.trim().length > 0 ? rawAria.trim() : null;
  const rawDefaultTab = raw['default_tab'] ?? raw['defaultTab'] ?? badge['default_tab'] ?? badge['defaultTab'];
  const defaultTab = typeof rawDefaultTab === 'string' ? normalizeDefaultTabSetting(rawDefaultTab) : null;

  const inProgressCount = readNonNegInt(
    badge['in_progress_count'] ?? badge['inProgressCount'] ?? raw['in_progress_count'] ?? raw['inProgressCount'],
  );
  const blockedCount = readNonNegInt(
    badge['blocked_count'] ?? badge['blockedCount'] ?? raw['blocked_count'] ?? raw['blockedCount'],
  );
  const needsDecisionCount = readNonNegInt(
    badge['needs_decision_count']
      ?? badge['needsDecisionCount']
      ?? raw['needs_decision_count']
      ?? raw['waiting_on_you']
      ?? raw['waitingOnYou'],
  );
  const attentionCount = readNonNegInt(
    badge['attention_count'] ?? badge['attentionCount'] ?? raw['attention_count'],
  );
  const proposalCount = readNonNegInt(
    badge['proposal_count'] ?? badge['proposalCount'] ?? raw['proposal_count'],
  );
  const pendingToolAccessCount = readNonNegInt(
    raw['pending_tool_access_count']
      ?? raw['pendingToolAccessCount']
      ?? badge['pending_tool_access_count']
      ?? badge['pendingToolAccessCount'],
  );
  const activeCount = readNonNegInt(
    badge['active_count'] ?? badge['activeCount'] ?? raw['active_count'] ?? raw['active'],
  );
  const openCount = readNonNegInt(
    badge['open_count'] ?? badge['openCount'] ?? raw['open_count'],
  );
  const customCount = readNonNegInt(
    badge['custom_count'] ?? badge['customCount'] ?? raw['custom_count'],
  );
  const total = readNonNegInt(badge['total'] ?? raw['total']);
  const truncated = Boolean(badge['truncated'] ?? raw['truncated']);
  const needsYouCounts = parseNeedsYouCounts(raw['needs_you_counts'] ?? raw['needsYouCounts']);
  const stageCounts = parseStageCounts(raw['stage_counts'] ?? raw['stageCounts']);
  const todoReadyCount = readNonNegInt(raw['todo_ready_count'] ?? raw['todoReadyCount']);
  const runningCount = readNonNegInt(raw['running_count'] ?? raw['runningCount']);
  const done30mCount = readNonNegInt(raw['done_30m_count'] ?? raw['done30mCount']);
  const done24hCount = readNonNegInt(raw['done_24h_count'] ?? raw['done24hCount']);
  const defaultDeferMs = readNonNegInt(raw['default_defer_ms'] ?? raw['defaultDeferMs']);
  const mergeTrain = parseMergeTrainSummary(raw['merge_train'] ?? raw['mergeTrain']);

  if (
    count === null
    && inProgressCount === null
    && blockedCount === null
    && needsDecisionCount === null
    && attentionCount === null
    && activeCount === null
    && openCount === null
    && customCount === null
    && needsYouCounts === null
    && pendingToolAccessCount === null
  ) {
    return null;
  }

  return Object.freeze({
    count,
    hidden,
    preset,
    tone,
    cap,
    ariaLabel,
    defaultTab,
    inProgressCount,
    blockedCount,
    needsDecisionCount,
    attentionCount,
    proposalCount,
    pendingToolAccessCount,
    activeCount,
    openCount,
    customCount,
    total,
    truncated,
    needsYouCounts,
    stageCounts,
    todoReadyCount,
    runningCount,
    done30mCount,
    done24hCount,
    defaultDeferMs,
    mergeTrain,
  });
}

function collectBadgeFields(snap: unknown): readonly { readonly path: string; readonly value: unknown }[] {
  if (!isRecord(snap)) return [];
  const sections = snap['sections'];
  if (!Array.isArray(sections)) return [];
  const out: { readonly path: string; readonly value: unknown }[] = [];
  for (const sec of sections) {
    if (!isRecord(sec)) continue;
    const fields = sec['fields'];
    if (!Array.isArray(fields)) continue;
    for (const field of fields) {
      if (!isRecord(field)) continue;
      const path = typeof field['path'] === 'string' ? field['path'] : '';
      if (
        path === 'plugins.tasks.badge'
        || path.startsWith('plugins.tasks.badge.')
        || path === 'tasks.badge'
        || path.startsWith('tasks.badge.')
        || path === 'tasks.badge_preset'
        || path === 'plugins.tasks.badge_preset'
      ) {
        out.push({ path, value: field['effectiveValue'] });
      }
    }
  }
  return out;
}

/** Extracts `[plugins.tasks.badge]` preset, tone, and cap from Workbench `SettingsSnapshot`. */
export function resolveTasksBadgeConfigFromSettings(snap: unknown): TasksBadgeConfig {
  const fields = collectBadgeFields(snap);
  let preset: TasksBadgePreset = 'in_progress';
  let tone: TasksBadgeTone = 'auto';
  let cap = DEFAULT_TASKS_BADGE_CAP;
  let hasExplicitPreset = false;
  let hasExplicitTone = false;
  let hasExplicitCap = false;

  for (const { path, value } of fields) {
    if (
      path === 'plugins.tasks.badge.preset'
      || path === 'tasks.badge.preset'
      || path === 'tasks.badge_preset'
      || path === 'plugins.tasks.badge_preset'
    ) {
      preset = normalizeTasksBadgePreset(value);
      hasExplicitPreset = value !== undefined && value !== null;
    } else if (path === 'plugins.tasks.badge.tone' || path === 'tasks.badge.tone') {
      tone = normalizeTasksBadgeTone(value);
      hasExplicitTone = value !== undefined && value !== null;
    } else if (path === 'plugins.tasks.badge.cap' || path === 'tasks.badge.cap') {
      const clamped = clampBadgeCap(value);
      if (clamped !== null) {
        cap = clamped;
        hasExplicitCap = true;
      }
    }
  }

  return Object.freeze({ preset, tone, cap, hasExplicitPreset, hasExplicitTone, hasExplicitCap });
}

/** Stable signature of all `[plugins.tasks.badge]` settings fields for change-triggered re-fetch. */
export function resolveTasksBadgeSettingsSignature(snap: unknown): string {
  const fields = collectBadgeFields(snap);
  if (fields.length === 0) return '';
  return [...fields]
    .sort((a, b) => a.path.localeCompare(b.path))
    .map((f) => `${f.path}=${JSON.stringify(f.value ?? null)}`)
    .join(';');
}

/** Extracts `[plugins.tasks.badge].preset` from a rolled-up Workbench `SettingsSnapshot`. */
export function resolveTasksBadgePresetFromSettings(snap: unknown): TasksBadgePreset {
  return resolveTasksBadgeConfigFromSettings(snap).preset;
}

function formatPresetAriaLabel(preset: TasksBadgePreset, count: number): string {
  if (count < 1 || preset === 'none') return 'Tasks';
  switch (preset) {
    case 'in_progress':
      return `Tasks · ${count} in progress`;
    case 'needs_you':
      return `Tasks · ${count} need you`;
    case 'waiting_on_me':
      return `Tasks · ${count} waiting on you`;
    case 'needs_decision':
      return `Tasks · ${count} waiting on decision`;
    case 'attention':
      return `Tasks · ${count} need attention`;
    case 'active':
      return `Tasks · ${count} active`;
    case 'open':
      return `Tasks · ${count} open`;
    case 'custom':
      return `Tasks · ${count} matching`;
  }
}

function selectPresetCount(summary: TasksSummarySnapshot, preset: TasksBadgePreset): number | null {
  switch (preset) {
    case 'none':
      return 0;
    case 'in_progress':
      return summary.inProgressCount ?? (summary.preset === 'in_progress' ? summary.count : null);
    case 'needs_you':
      return summary.needsYouCounts?.total
        ?? (summary.preset === 'needs_you' ? summary.count : (summary.attentionCount ?? summary.pendingToolAccessCount ?? null));
    case 'waiting_on_me':
      return summary.needsYouCounts
        ? summary.needsYouCounts.decision + summary.needsYouCounts.review + summary.needsYouCounts.triage
        : (summary.preset === 'waiting_on_me' ? summary.count : (summary.needsDecisionCount ?? summary.pendingToolAccessCount ?? null));
    case 'needs_decision':
      return summary.needsDecisionCount
        ?? (summary.preset === 'needs_decision' ? summary.count : (summary.pendingToolAccessCount ?? null));
    case 'attention':
      return summary.attentionCount
        ?? summary.needsDecisionCount
        ?? (summary.preset === 'attention' ? summary.count : (summary.pendingToolAccessCount ?? null));
    case 'active':
      return summary.activeCount ?? (summary.preset === 'active' ? summary.count : null);
    case 'open':
      return summary.openCount
        ?? (summary.preset === 'open' ? summary.count : null)
        ?? (summary.needsDecisionCount !== null || summary.activeCount !== null
          ? (summary.needsDecisionCount ?? 0) + (summary.activeCount ?? 0)
          : null);
    case 'custom':
      return summary.customCount ?? (summary.preset === 'custom' ? summary.count : null);
  }
}

/** Pure projection from `(summary, config)` to the Workbench nav `ChromeIndicator`. */
export function buildTasksBadgeIndicator(
  summary: TasksSummarySnapshot | null,
  presetOrConfig: TasksBadgePreset | TasksBadgeConfig,
): TasksChromeIndicator | null {
  const cfg: TasksBadgeConfig = typeof presetOrConfig === 'string'
    ? {
        preset: presetOrConfig,
        tone: 'auto',
        cap: DEFAULT_TASKS_BADGE_CAP,
        hasExplicitPreset: true,
        hasExplicitTone: false,
        hasExplicitCap: false,
      }
    : presetOrConfig;

  const effectivePreset: TasksBadgePreset = cfg.hasExplicitPreset ? cfg.preset : (summary?.preset ?? cfg.preset);
  const effectiveCap = clampBadgeCap(cfg.hasExplicitCap ? cfg.cap : (summary?.cap ?? cfg.cap)) ?? DEFAULT_TASKS_BADGE_CAP;

  if (effectivePreset === 'none' || !summary) {
    return Object.freeze({
      tone: 'neutral',
      count: 0,
      cap: effectiveCap,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });
  }

  const presetMatchesServer = summary.preset === null || summary.preset === effectivePreset;
  const presetCount = selectPresetCount(summary, effectivePreset);
  const rawCount = presetMatchesServer && summary.count !== null
    ? (summary.hidden ? 0 : summary.count)
    : (presetCount ?? 0);
  const count = Math.max(0, rawCount);

  const tone: TasksBadgeConcreteTone = cfg.hasExplicitTone && cfg.tone !== 'auto'
    ? cfg.tone
    : cfg.tone !== 'auto'
      ? cfg.tone
      : (presetMatchesServer && summary.tone ? summary.tone : DEFAULT_PRESET_TONE[effectivePreset]);

  const blockedCount = Math.max(0, summary.blockedCount ?? 0);
  const pendingApprovals = Math.max(0, summary.pendingToolAccessCount ?? 0);
  const primaryIncludesApprovals =
    effectivePreset === 'needs_you'
    || effectivePreset === 'waiting_on_me'
    || effectivePreset === 'needs_decision'
    || effectivePreset === 'attention';
  const secondaryApprovals = primaryIncludesApprovals ? 0 : pendingApprovals;
  const secondaryCount = blockedCount + secondaryApprovals;
  const secondaryTone: TasksBadgeConcreteTone = blockedCount > 0 ? 'danger' : 'warn';
  const primaryLabel = presetMatchesServer && summary.ariaLabel && count > 0
    ? summary.ariaLabel
    : formatPresetAriaLabel(effectivePreset, count);
  const blockedLabel = blockedCount > 0 ? formatTasksBlocked(blockedCount) : '';
  const ariaLabel = blockedCount > 0
    ? (count > 0 ? `${primaryLabel}, ${blockedLabel}` : `Tasks · ${blockedLabel}`)
    : primaryLabel;
  const tooltip = secondaryApprovals > 0
    ? (count > 0 || blockedCount > 0
        ? `${ariaLabel}, ${secondaryApprovals} awaiting approval`
        : `Tasks · ${secondaryApprovals} awaiting approval`)
    : ariaLabel;

  return Object.freeze({
    tone,
    count,
    cap: effectiveCap,
    ...(secondaryCount > 0
      ? { secondary: Object.freeze({ tone: secondaryTone, count: secondaryCount, cap: effectiveCap }) }
      : {}),
    tooltip,
    ariaLabel: tooltip,
  });
}

const clientViewerGetters = new WeakMap<Pick<ImpClient, 'fetch'>, () => string>();
const watcherEnsureMap = new WeakMap<TasksSummaryWatcher, () => Promise<TasksSummarySnapshot | null>>();

/**
 * Watches the tasks summary push/endpoint, scoped Store deltas, and `[plugins.tasks.badge]` settings.
 * Degrades cleanly on `404` (pre-M1.4 backend) to `count = 0` with zero console errors,
 * and re-fetches automatically on settings reloads, store switches, Store commits, or opening `Tasks`.
 */
export function createTasksSummaryWatcher(opts: TasksSummaryWatcherOptions = {}): TasksSummaryWatcher {
  const ac = new AbortController();
  const onOuterAbort = (): void => ac.abort();
  opts.signal?.addEventListener('abort', onOuterAbort, { once: true });

  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(opts.offlineCache);
  const getScope = (storeId?: string, cache = getCache()): TasksCacheScope => {
    const viewer = opts.getViewerUserName?.() ?? (opts.client ? clientViewerGetters.get(opts.client)?.() : undefined);
    return resolveTasksCacheScope({
      ...(opts.client ? { client: opts.client } : {}),
      cache,
      ...(storeId !== undefined ? { storeId } : {}),
      ...(viewer ? { viewer } : {}),
      ...(opts.cacheScope ? { scope: opts.cacheScope } : {}),
    });
  };

  const summary = signal<TasksSummarySnapshot | null>(opts.initialSummary ?? null);
  const manualPreset = signal<TasksBadgePreset | null>(opts.initialPreset ?? null);
  const manualTone = signal<TasksBadgeTone | null>(opts.initialTone ?? null);
  const manualCap = signal<number | null>(
    opts.initialCap !== undefined ? normalizeTasksBadgeCap(opts.initialCap) : null,
  );

  const config = computed<TasksBadgeConfig>(() => {
    const fromSettings = resolveTasksBadgeConfigFromSettings(opts.settingsSnapshot?.value ?? null);
    return Object.freeze({
      preset: manualPreset.value ?? fromSettings.preset,
      tone: manualTone.value ?? fromSettings.tone,
      cap: manualCap.value ?? fromSettings.cap,
      hasExplicitPreset: manualPreset.value !== null || fromSettings.hasExplicitPreset,
      hasExplicitTone: (manualTone.value !== null && manualTone.value !== 'auto') || fromSettings.hasExplicitTone,
      hasExplicitCap: manualCap.value !== null || fromSettings.hasExplicitCap,
    });
  });
  const preset = computed<TasksBadgePreset>(() => config.value.preset);
  const indicator = computed<TasksChromeIndicator | null>(() =>
    buildTasksBadgeIndicator(summary.value, config.value),
  );

  const visDoc = opts.document !== undefined
    ? opts.document
    : (typeof document !== 'undefined' ? document : null);
  const hasDeltaFilter = typeof opts.subscribeStoreDelta === 'function';
  const minIntervalMs = Math.max(
    0,
    opts.minRefreshIntervalMs ?? (hasDeltaFilter ? 1_200 : 0),
  );
  let endpointMissing = false, disposed = false, lastRefreshStartedAt = 0;
  let inFlight: AbortController | null = null, inFlightPromise: Promise<void> | null = null;
  let inFlightScopeKey: string | null = null, inFlightScope: TasksCacheScope | null = null, inFlightSeq = -1, inFlightMutGen = -1;
  let pendingRefresh = false, pendingForceProbe = false, pendingBypassEtag = false, pendingWaiters: Array<() => void> = [];
  let cachedRaw: JsonValue | undefined, cachedEtag: string | null = null, cachedScopeKey: string | null = null, fetchedScopeKey: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null, timerForceProbe = false, timerBypassEtag = false;
  let hiddenDirty = false, hiddenForceProbe = false, hiddenBypassEtag = false;
  const saveSummary = (sc: TasksCacheScope, cache: TasksOfflineCacheLike | null, raw: JsonValue, etag: string | null, epoch: number, seq: number | null): void => {
    if (opts.client && cache) void putTasksPage(opts.client, cache, sc, { key: tasksSummaryCacheKey(sc.storeId), scopeKey: 'snap', kind: 'snap', raw, etag, expectedEpoch: epoch, ...(seq !== null ? { asOfSeq: seq } : {}) });
  };

  const initSyncSnap = opts.state?.sync.peek() ?? null, syncTracker = createTasksSyncTracker(initSyncSnap);
  const flushPendingWaiters = (): void => { for (const r of pendingWaiters.splice(0)) r(); };
  const clearCachedSummary = (): void => { cachedRaw = undefined; cachedEtag = cachedScopeKey = fetchedScopeKey = null; };
  const resetScheduled = (): void => {
    if (timer !== null) { clearTimeout(timer); timer = null; }
    timerForceProbe = timerBypassEtag = hiddenDirty = hiddenForceProbe = hiddenBypassEtag = false;
  };

  const seedFromPeek = (scope: TasksCacheScope, cache: TasksOfflineCacheLike | null, storeId?: string): boolean => {
    const hit = peekTasksPage(opts.client, cache, tasksSummaryCacheKey(storeId), scope);
    if (!hit) return false;
    const parsed = parseTasksSummaryPayload(hit.raw);
    if (!parsed) return false;
    cachedRaw = hit.raw;
    cachedEtag = hit.etag;
    cachedScopeKey = scope.partitionKey;
    summary.value = parsed;
    return true;
  };

  const releaseLease = opts.client
    ? acquireTasksCacheLease(opts.client, 'watcher', {
        scope: getScope(initSyncSnap?.storeId),
        onWipe: (reason) => {
          if (reason !== 'auth' && reason !== 'purge') return;
          resetScheduled();
          pendingRefresh = false; pendingForceProbe = false; pendingBypassEtag = false;
          flushPendingWaiters();
          inFlight?.abort();
          inFlight = null; inFlightPromise = null; inFlightScopeKey = null; inFlightScope = null;
          clearCachedSummary();
          summary.value = null;
          syncTracker.markFetchFailed();
        },
      })
    : null;

  if (summary.peek() === null && !isTasksSyncAuthRequired(initSyncSnap)) {
    const initCache = getCache();
    seedFromPeek(getScope(initSyncSnap?.storeId, initCache), initCache, initSyncSnap?.storeId);
  }

  const runRefresh = async (
    forceProbe = false,
    rOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean } = {},
  ): Promise<void> => {
    if (disposed || ac.signal.aborted || !opts.client) return;
    if (endpointMissing && !forceProbe) return;
    const client = opts.client;
    const initSync = opts.state?.sync.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    const scope = getScope(initSync?.storeId, cache);
    syncTasksCacheScope(client, scope, { fromWatcher: true });
    const scopeKey = scope.partitionKey;
    if (cachedScopeKey !== null && cachedScopeKey !== scopeKey) {
      clearCachedSummary();
      summary.value = null;
    }
    const offline = initSync?.phase === 'offline';
    const curSeq = watcherDeltaGen;
    const curMutGen = getTasksMutationGen(client);
    if (inFlight && !inFlight.signal.aborted && inFlightScopeKey === scopeKey && !offline) {
      const wantTrailing = Boolean(rOpts.trailing || rOpts.bypassEtag || pendingRefresh)
        || curSeq !== inFlightSeq
        || curMutGen !== inFlightMutGen;
      if (!wantTrailing && inFlightPromise) return inFlightPromise;
      pendingRefresh = true;
      if (forceProbe) pendingForceProbe = true;
      if (rOpts.bypassEtag) pendingBypassEtag = true;
      return new Promise<void>((resolve) => { pendingWaiters.push(resolve); });
    }
    if (inFlight) {
      pendingRefresh = false;
      pendingForceProbe = false;
      pendingBypassEtag = false;
      flushPendingWaiters();
      inFlight.abort();
    }
    lastRefreshStartedAt = Date.now();
    hiddenDirty = false;
    hiddenForceProbe = false;
    hiddenBypassEtag = false;
    const reqAc = new AbortController();
    inFlight = reqAc;
    inFlightScopeKey = scopeKey;
    inFlightScope = scope;
    inFlightSeq = curSeq;
    inFlightMutGen = curMutGen;
    const onAcAbort = (): void => {
      pendingRefresh = false;
      pendingForceProbe = false;
      pendingBypassEtag = false;
      flushPendingWaiters();
      reqAc.abort();
    };
    ac.signal.addEventListener('abort', onAcAbort, { once: true });
    const startedEpoch = getTasksCacheEpoch(client);
    if (!offline) syncTracker.markFetchStarted();

    let resolveReq = (): void => {};
    inFlightPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      const storeId = initSync?.storeId;
      const cacheKey = tasksSummaryCacheKey(storeId);
      let peeked = false;
      if (summary.peek() === null || cachedScopeKey !== scopeKey) {
        peeked = seedFromPeek(scope, cache, storeId);
      }
      if (!peeked && cache && (summary.peek() === null || offline)) {
        const hit = await getTasksPage(cache, cacheKey, scope);
        if (disposed || reqAc.signal.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        const cached = hit ? parseTasksSummaryPayload(hit.raw) : null;
        if (cached && hit) {
          cachedRaw = hit.raw;
          cachedEtag = hit.etag;
          cachedScopeKey = scopeKey;
          summary.value = cached;
        }
      }
      if (offline || opts.state?.sync.peek().phase === 'offline') return;
      const useEtag = !rOpts.bypassEtag && cachedScopeKey === scopeKey && cachedRaw !== undefined ? cachedEtag : null;
      const res = await singleFlightTasksGet(client, buildTasksSummaryUrl(storeId), {
        scope,
        cache,
        signal: reqAc.signal,
        ...(useEtag && cachedRaw !== undefined ? { etag: useEtag, cachedRaw } : {}),
        ...(rOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
      });
      if (disposed || reqAc.signal.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      endpointMissing = false;
      fetchedScopeKey = scopeKey;
      syncTracker.markFetchSucceeded(res.serverSeq);
      if (res.notModified && cachedRaw !== undefined && res.raw === cachedRaw && summary.peek() !== null) {
        cachedEtag = res.etag;
        return;
      }
      const parsed = parseTasksSummaryPayload(res.raw);
      if (parsed) {
        cachedRaw = res.raw; cachedEtag = res.etag; cachedScopeKey = scopeKey; summary.value = parsed;
        saveSummary(scope, cache, res.raw, res.etag, startedEpoch, res.serverSeq);
      }
    } catch (err: unknown) {
      if (disposed || reqAc.signal.aborted) return;
      if (err instanceof TaskApiError && err.status === 404) {
        endpointMissing = true;
        clearCachedSummary();
        fetchedScopeKey = scopeKey;
        summary.value = null;
        syncTracker.markFetchSucceeded(null);
        return;
      }
      syncTracker.markFetchFailed();
      // Graceful offline/abort fallback: leave last known summary intact and emit zero console errors.
    } finally {
      ac.signal.removeEventListener('abort', onAcAbort);
      if (inFlight === reqAc) {
        inFlight = null;
        inFlightPromise = null;
        inFlightScopeKey = null;
        inFlightScope = null;
        if (pendingRefresh && !disposed && !ac.signal.aborted && !reqAc.signal.aborted) {
          const nextForce = pendingForceProbe;
          const nextBypass = pendingBypassEtag;
          const waiters = pendingWaiters;
          pendingRefresh = false;
          pendingForceProbe = false;
          pendingBypassEtag = false;
          pendingWaiters = [];
          void runRefresh(nextForce, { bypassEtag: nextBypass }).finally(() => {
            for (const resolve of waiters) resolve();
          });
        } else {
          pendingRefresh = false;
          pendingForceProbe = false;
          pendingBypassEtag = false;
          flushPendingWaiters();
        }
      }
      resolveReq();
    }
  };

  const refresh = (forceProbe = false): Promise<void> =>
    runRefresh(forceProbe, forceProbe ? { trailing: true, bypassEtag: true } : {});

  let watcherDeltaGen = 0, hasChromePush = false;
  let stopSeq: (() => void) | null = null, stopChrome: (() => void) | null = null, stopDelta: (() => void) | null = null;
  let stopSettings: (() => void) | null = null, stopView: (() => void) | null = null, bootFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  const clearBootFallback = (): void => { if (bootFallbackTimer !== null) { clearTimeout(bootFallbackTimer); bootFallbackTimer = null; } };
  if (opts.chromeSummary) {
    stopChrome = effect(() => {
      const cs = opts.chromeSummary!.value, raw = cs?.tasks as JsonValue | null | undefined;
      const cur = (opts.state?.sync.peek().storeId ?? '').trim();
      const parsed = !disposed && raw && !(cur && cs!.storeId && cs!.storeId !== cur) ? parseTasksSummaryPayload(raw) : null;
      if (!parsed) return;
      hasChromePush = true; clearBootFallback(); resetScheduled(); endpointMissing = false; summary.value = parsed;
      const cache = getCache();
      if (cache && opts.client) saveSummary(getScope(cs!.storeId || cur || undefined, cache), cache, raw!, null, getTasksCacheEpoch(opts.client), cs!.seq);
    });
  }
  if (opts.client && opts.pollOnSeq !== false) {
    let firstSyncRun = true;
    const isHidden = (): boolean => visDoc?.visibilityState === 'hidden';
    const armBootOrRefresh = (fp = false): void => {
      if (!opts.chromeSummary || opts.state?.sync.peek().phase === 'offline') { if (!hasChromePush) void runRefresh(opts.chromeSummary ? false : fp); return; }
      if (hasChromePush) return;
      clearBootFallback();
      bootFallbackTimer = setTimeout(() => { bootFallbackTimer = null; if (!disposed && !hasChromePush && !isHidden()) void runRefresh(fp); }, 1_500);
    };
    const scheduleRefresh = (forceProbe = false, respectMinInterval = false, bypassEtag = false): void => {
      if (disposed) return;
      if (isHidden()) {
        hiddenDirty = true;
        if (forceProbe) hiddenForceProbe = true;
        if (bypassEtag) hiddenBypassEtag = true;
        return;
      }
      if (forceProbe) timerForceProbe = true;
      if (bypassEtag) timerBypassEtag = true;
      let delay = 60;
      if (respectMinInterval && minIntervalMs > 0 && lastRefreshStartedAt > 0) {
        const remain = minIntervalMs - (Date.now() - lastRefreshStartedAt);
        if (remain > delay) delay = remain;
      }
      if (timer !== null) {
        if (respectMinInterval && !forceProbe) return;
        clearTimeout(timer);
      }
      timer = setTimeout(() => {
        timer = null;
        const fp = timerForceProbe;
        const bp = timerBypassEtag;
        timerForceProbe = false;
        timerBypassEtag = false;
        if (isHidden()) {
          hiddenDirty = true;
          if (fp) hiddenForceProbe = true;
          if (bp) hiddenBypassEtag = true;
          return;
        }
        void runRefresh(fp, { trailing: true, bypassEtag: bp });
      }, delay);
    };
    if (opts.state?.sync) {
      stopSeq = effect(() => {
        const sync = opts.state!.sync.value;
        if (firstSyncRun) {
          firstSyncRun = false;
          if (isTasksSyncAuthRequired(sync)) {
            clearTasksMemoryCache(opts.client, 'auth', getCache());
            return;
          }
          armBootOrRefresh(false);
          return;
        }
        const decision = syncTracker.observe(sync);
        if (decision.action === 'none') return;
        if (decision.action === 'auth_required') {
          hasChromePush = false;
          clearBootFallback();
          clearTasksMemoryCache(opts.client, 'auth', getCache());
          return;
        }
        if (decision.action === 'store_changed') {
          hasChromePush = false;
          resetScheduled();
          endpointMissing = false;
          clearCachedSummary();
          summary.value = null;
          armBootOrRefresh(true);
          return;
        }
        if (hasChromePush || (hasDeltaFilter && !decision.recoveredLive)) return;
        // Reconnected to live.
        scheduleRefresh(false, !decision.recoveredLive);
      });
    } else {
      armBootOrRefresh(false);
    }
    if (hasDeltaFilter) {
      stopDelta = opts.subscribeStoreDelta!((ev) => {
        if (disposed || hasChromePush || !isTasksRelevantDelta(ev)) return;
        watcherDeltaGen += 1;
        scheduleRefresh(false, true);
      }, ac.signal);
    }
    if (opts.settingsSnapshot) {
      let lastSettingsSig: string | null = null;
      stopSettings = effect(() => {
        const snap = opts.settingsSnapshot!.value;
        // Skip unhydrated null boot snapshots so initial settings hydration does not duplicate summary GETs.
        if (snap === null || snap === undefined) return;
        const sig = resolveTasksBadgeSettingsSignature(snap);
        if (lastSettingsSig === null) {
          lastSettingsSig = sig;
          return;
        }
        if (sig === lastSettingsSig) return;
        lastSettingsSig = sig;
        scheduleRefresh(true, false, true);
      });
    }
    if (opts.view) {
      let lastView: string | null = null;
      stopView = effect(() => {
        const v = opts.view!.value;
        if (lastView === null) {
          lastView = v;
          return;
        }
        if (v === lastView) return;
        lastView = v;
        if (v === 'tasks') void runRefresh(endpointMissing, { trailing: false });
      });
    }
    if (visDoc && typeof visDoc.addEventListener === 'function') {
      visDoc.addEventListener('visibilitychange', () => {
        if (disposed || !hiddenDirty || isHidden()) return;
        const fp = hiddenForceProbe;
        const bp = hiddenBypassEtag;
        hiddenDirty = false;
        hiddenForceProbe = false;
        hiddenBypassEtag = false;
        scheduleRefresh(fp, false, bp);
      }, { signal: ac.signal });
      visDoc.addEventListener(TASKS_TOOL_ACCESS_SYNC_EVENT, (ev: Event) => {
        const detail = (ev as CustomEvent<{ readonly storeId?: string } | undefined>).detail;
        const curStore = (opts.state?.sync.peek().storeId ?? 'default').trim() || 'default';
        if (detail?.storeId && detail.storeId !== curStore) return;
        scheduleRefresh(false, false);
      }, { signal: ac.signal });
    }
    ac.signal.addEventListener('abort', () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      clearBootFallback();
      stopDelta?.();
      stopDelta = null;
    }, { once: true });
  }

  const watcher: TasksSummaryWatcher = {
    summary,
    preset,
    config,
    indicator,
    refresh,
    setSummary(next) { summary.value = next; },
    setPreset(next) { manualPreset.value = next; },
    setTone(next) { manualTone.value = next; },
    setCap(next) { manualCap.value = normalizeTasksBadgeCap(next); },
    dispose() {
      if (disposed) return;
      disposed = true;
      stopSeq?.();
      stopChrome?.();
      clearBootFallback();
      stopSettings?.();
      stopView?.();
      resetScheduled();
      pendingRefresh = false; pendingForceProbe = false; pendingBypassEtag = false;
      flushPendingWaiters();
      inFlight?.abort();
      inFlight = null; inFlightPromise = null; inFlightScopeKey = null; inFlightScope = null;
      clearCachedSummary();
      releaseLease?.();
      opts.signal?.removeEventListener('abort', onOuterAbort);
      ac.abort();
    },
  };
  watcherEnsureMap.set(watcher, async () => {
    if (disposed || ac.signal.aborted) return summary.peek();
    const cur = summary.peek();
    if (cur !== null) return cur;
    const scope = getScope(opts.state?.sync.peek().storeId);
    const scopeKey = scope.partitionKey;
    const matchesFlight = inFlightScopeKey === scopeKey || Boolean(
      inFlightScope
      && inFlightScope.viewer === ''
      && !inFlightScope.hasExplicitPrincipal
      && !scope.hasExplicitPrincipal
      && inFlightScope.instanceId === scope.instanceId
      && inFlightScope.storeId === scope.storeId,
    );
    if (inFlight && !inFlight.signal.aborted && matchesFlight && inFlightPromise) {
      await inFlightPromise;
      return summary.peek();
    }
    if (fetchedScopeKey === scopeKey || endpointMissing) return summary.peek();
    await runRefresh(false, { trailing: false });
    return summary.peek();
  });
  return watcher;
}

function readTasksSettingFromSnapshot(snap: unknown, targetPath: string): unknown {
  if (!isRecord(snap)) return undefined;
  const sections = snap['sections'];
  if (!Array.isArray(sections)) return undefined;
  const altPath = targetPath.startsWith('plugins.') ? targetPath.slice('plugins.'.length) : `plugins.${targetPath}`;
  for (const sec of sections) {
    if (!isRecord(sec)) continue;
    const fields = sec['fields'];
    if (!Array.isArray(fields)) continue;
    for (const field of fields) {
      if (!isRecord(field)) continue;
      const p = typeof field['path'] === 'string' ? field['path'] : '';
      if (p === targetPath || p === altPath) {
        return field['effectiveValue'];
      }
    }
  }
  return undefined;
}

interface ActiveSummaryWatcherRef {
  readonly watcher: TasksSummaryWatcher;
  readonly client: Pick<ImpClient, 'fetch'> | null;
}

const latestTasksSummaryWatcherSig = signal<ActiveSummaryWatcherRef | null>(null);
let latestTasksSettingsSnapshot: ReadonlySignal<unknown> | null = null;
let latestTasksSubscribeDelta: TasksSubscribeStoreDelta | undefined;

function matchSummaryWatcher(
  ref: ActiveSummaryWatcherRef | null,
  client: Pick<ImpClient, 'fetch'> | null,
): TasksSummaryWatcher | null {
  if (!ref) return null;
  if (ref.client !== null && client !== null && ref.client !== client) return null;
  return ref.watcher;
}

const safeCnt = (v: number | null | undefined): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : null;

/** Projects `TasksSummarySnapshot` into a 5-row auxiliary view (`'—'` for missing counts, never fake `0`). */
export function buildTasksAuxSnapshot(
  s: TasksSummarySnapshot | null,
  opts?: { readonly offline?: boolean },
): TasksAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Tasks', actionLabel: 'Open Tasks' };
  if (!s) return { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Tasks unavailable offline.' : 'Loading tasks…' };
  const sc = s.stageCounts, ny = safeCnt(s.needsYouCounts?.total) ?? safeCnt(s.attentionCount) ?? safeCnt(s.needsDecisionCount);
  const bl = safeCnt(sc?.blocked) ?? safeCnt(s.blockedCount), op = safeCnt(s.openCount), dn = safeCnt(s.done24hCount);
  const row = (key: string, label: string, n: number | null, tone: TasksAuxTone | null, status = key, filter = ''): TasksAuxViewRow => ({
    key, label, params: { tab: 'global', status, filter },
    ...(n === null ? { value: MISSING_VALUE } : n > 0 && tone ? { badge: String(n), tone } : { value: String(n) }),
  });
  const mp = [op !== null ? `${op} open` : '', dn !== null ? `${dn} done 24h` : ''].filter(Boolean).join(' · ');
  return {
    ...base,
    state: 'ready',
    ...(ny ? { badge: `${ny} need you`, badgeTone: 'warn' as const }
      : bl ? { badge: `${bl} blocked`, badgeTone: 'danger' as const }
      : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    rows: [
      row('needs_you', 'Needs you', ny, 'warn', 'all', 'needs_you'),
      row('in_progress', 'In progress', safeCnt(sc?.in_progress) ?? safeCnt(s.inProgressCount), 'accent'),
      row('in_review', 'In review', safeCnt(sc?.in_review), 'accent'),
      row('blocked', 'Blocked', bl, 'danger'),
      row('todo', 'To do', safeCnt(sc?.todo) ?? safeCnt(s.todoReadyCount), null),
    ],
    ...(mp ? { meta: mp } : {}),
  };
}

/** Builds and registers the eager `tasks` bottom-nav chrome slot (`order: 30`, `icon: 'check-square'`). */
export function createTasksNavPlugin(
  wb: TasksWorkbenchHost,
  opts: TasksSummaryWatcherOptions = {},
): { readonly watcher: TasksSummaryWatcher; readonly dispose: () => void } {
  const merged = { ...wb, ...Object.fromEntries(Object.entries(opts).filter(([, v]) => v !== undefined)) } as TasksSummaryWatcherOptions;
  const settingsSnap = merged.settingsSnapshot ?? null, subDelta = merged.subscribeStoreDelta, watcherClient = merged.client;
  const watcher = createTasksSummaryWatcher(merged);
  latestTasksSummaryWatcherSig.value = { watcher, client: watcherClient ?? null };
  latestTasksSettingsSnapshot = settingsSnap;
  latestTasksSubscribeDelta = subDelta;

  const auxData = computed<TasksAuxViewSnapshot>(() =>
    buildTasksAuxSnapshot(watcher.summary.value, {
      offline: merged.state?.sync.value.phase === 'offline',
    }),
  );

  const unregister = wb.registerPlugin({
    plugin: 'tasks',
    pageHooks: [
      {
        id: TASKS_NAV_SLOT_ID,
        indicator: watcher.indicator,
        auxData,
        renderAuxView: () => {
          if (watcher.summary.peek() === null && merged.state?.sync.peek().phase !== 'offline') {
            void watcher.refresh();
          }
        },
        parseSlashArgs: parseTasksSlashArgs,
        onUnwindDetail: unwindTasksPageDetail,
        detailReplyCommandId: 'tasks.reply',
      },
    ],
    slashAliases: [
      {
        slash: 'task',
        title: '/task',
        commandId: 'tasks.create',
        description: 'Open task-<id> or quick-create a task',
        icon: 'plus',
        parseArgs: parseTaskSlashArgs,
      },
    ],
  });

  return {
    watcher,
    dispose() {
      if (latestTasksSummaryWatcherSig.peek()?.watcher === watcher) {
        latestTasksSummaryWatcherSig.value = null;
        latestTasksSettingsSnapshot = null;
        latestTasksSubscribeDelta = undefined;
      }
      unregister();
      watcher.dispose();
    },
  };
}

export interface TasksGoProviderOptions {
  readonly signal: AbortSignal;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly view?: ReadonlySignal<string>;
  readonly state?: TasksReadableState;
  readonly navigate?: (next: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
}

export interface TasksRegisterWidgetsHost extends TasksBoardHost {
  readonly document?: Document;
  readonly view?: ReadonlySignal<string>;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
}

const TASK_GO_SLICES: readonly {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly icon: string;
  readonly badge: string;
  readonly tab: 'global' | 'explore' | 'pipeline';
  readonly status: string;
  readonly filter: string;
}[] = Object.freeze([
  { id: 'global', label: 'Global', description: 'Needs You and lifecycle stages', icon: 'check-square', badge: 'View', tab: 'global', status: 'all', filter: '' },
  { id: 'explore', label: 'Explore', description: 'Workstream containers and task DAG', icon: 'folder', badge: 'View', tab: 'explore', status: 'all', filter: '' },
  { id: 'pipeline', label: 'Pipeline', description: 'Pipeline stages, lanes, items, and trends & dwell', icon: 'activity', badge: 'View', tab: 'pipeline', status: 'all', filter: '' },
  { id: 'needs_you', label: 'Needs You', description: 'Decisions, reviews, triage, and halted stalls', icon: 'alert-circle', badge: 'Queue', tab: 'global', status: 'all', filter: 'needs_you' },
  { id: 'triage', label: 'Triage', description: 'Pending triage items', icon: 'inbox', badge: 'Queue', tab: 'global', status: 'all', filter: 'reason:triage' },
  { id: 'blocked', label: 'Blocked', description: 'Blocked tasks waiting to resume', icon: 'alert-triangle', badge: 'Queue', tab: 'global', status: 'blocked', filter: '' },
  { id: 'in_review', label: 'In Review', description: 'Tasks awaiting review', icon: 'eye', badge: 'Queue', tab: 'global', status: 'in_review', filter: '' },
  { id: 'in_progress', label: 'In Progress', description: 'Active tasks currently running', icon: 'play', badge: 'Queue', tab: 'global', status: 'in_progress', filter: '' },
  { id: 'todo', label: 'To Do', description: 'Queued and ready tasks', icon: 'check-square', badge: 'Queue', tab: 'global', status: 'todo', filter: '' },
  { id: 'done', label: 'Done', description: 'Completed tasks', icon: 'check-circle', badge: 'Queue', tab: 'global', status: 'done', filter: '' },
]);

const TASK_CONTAINER_TAG = 'task:container';
const MAX_TASK_GO_CONTAINERS = 32;

function trimTaskField(rec: Record<string, unknown> | null, key: string): string {
  const v = rec?.[key];
  return typeof v === 'string' ? v.trim() : '';
}

/**
 * Creates the opt-in `tasks.omnibox.go` provider (`>`) exposing Tasks sub-views,
 * status queues, and lazily queried top-level container workstreams.
 */
export function createTasksGoProvider(opts: TasksGoProviderOptions): OmniboxProvider {
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'tasks.omnibox.go', triggers: ['>'], query: () => [] };
  }
  const { signal: lifeSig, state } = opts;
  let tasksQ: ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null = null;
  let queryAttempted = false;
  const ensureTasksQuery = (): ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null => {
    if (queryAttempted || lifeSig.aborted || typeof state?.query !== 'function') return tasksQ;
    queryAttempted = true;
    try {
      tasksQ = state.query({ kind: 'nodes', tags: ['task'] }, { signal: lifeSig });
    } catch {
      tasksQ = null;
    }
    return tasksQ;
  };
  if (opts.view && !lifeSig.aborted) {
    const stopView = effect(() => {
      if (opts.view!.value === 'tasks') ensureTasksQuery();
    });
    lifeSig.addEventListener('abort', stopView, { once: true });
  }
  const edgeCount = (id: string, dir: 'in' | 'out'): number => {
    if (typeof state?.edges !== 'function') return 0;
    try {
      return state.edges(id, dir, 'subtask_of').peek().length;
    } catch {
      return 0;
    }
  };

  return {
    id: 'tasks.omnibox.go',
    triggers: ['>'],
    query: ({ query, signal: reqSig }) => {
      if (reqSig.aborted || lifeSig.aborted) return [];
      const inTasks = (opts.view?.peek() ?? '').trim().toLowerCase() === 'tasks';
      const hasQuery = query.trim().length > 0;
      if (!inTasks && !hasQuery) return [];
      const out: OmniboxItem[] = TASK_GO_SLICES.map((s, idx) => ({
        id: `tasks.go:${s.id}`,
        label: s.label,
        description: s.description,
        category: 'Tasks',
        icon: s.icon,
        badge: s.badge,
        keywords: [s.id, s.label, 'task', 'tasks', s.tab],
        scoreBoost: (inTasks ? 560 : 120) - idx,
        onSelect: () => {
          opts.navigate?.({ view: 'tasks', tab: s.tab, status: s.status, filter: s.filter, focus: '', task: '', q: '' });
        },
      }));
      const q = ensureTasksQuery();
      if (!q) return out;
      const containers: Array<{ readonly id: string; readonly title: string; readonly status: string; readonly ts: number }> = [];
      for (const n of q.peek().items) {
        if (!n || n.deleted) continue;
        const tags = Array.isArray(n.tags) ? n.tags : [];
        if (!tags.includes('task')) continue;
        const body = isRecord(n.body) ? n.body : null;
        const status = (tags.find((t) => t.startsWith('status:'))?.slice(7) || trimTaskField(body, 'status') || 'todo').trim().toLowerCase();
        if (status === 'archived' || (!hasQuery && status === 'done')) continue;
        const isContainer = tags.includes(TASK_CONTAINER_TAG)
          || (body !== null && body['rollup'] !== undefined && body['rollup'] !== null)
          || body?.['is_container'] === true
          || edgeCount(n.id, 'in') > 0;
        if (!isContainer) continue;
        if (trimTaskField(body, 'parent_id') || edgeCount(n.id, 'out') > 0) continue;
        const rawTs = (n as { readonly updated_at?: unknown }).updated_at;
        const ts = typeof rawTs === 'number' && Number.isFinite(rawTs) ? rawTs : 0;
        const title = trimTaskField(body, 'title') || trimTaskField(body, 'summary') || n.id;
        containers.push({ id: n.id, title, status, ts });
      }
      containers
        .sort((a, b) => b.ts - a.ts || a.id.localeCompare(b.id))
        .slice(0, MAX_TASK_GO_CONTAINERS)
        .forEach((c, idx) => {
          out.push({
            id: `tasks.go:container:${c.id}`,
            label: c.title.length <= 68 ? c.title : `${c.title.slice(0, 67)}\u2026`,
            description: `${c.id} \u00b7 ${c.status}`,
            category: 'Workstreams',
            icon: 'folder',
            badge: c.status,
            keywords: [c.id, c.title, c.status, 'container', 'workstream', 'task'],
            scoreBoost: (inTasks ? 490 : 110) - Math.min(25, idx),
            onSelect: () => {
              opts.navigate?.({ view: 'tasks', tab: 'explore', focus: c.id, task: '' });
            },
          });
        });
      return out;
    },
  };
}

const MAX_TASK_OMNIBOX_ITEMS = 32;

function clipOmniboxTitle(title: string): string {
  return title.length <= 68 ? title : `${title.slice(0, 67)}\u2026`;
}

const SAFE_TASK_RASTER_MIMES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
]);

function formatTaskReplyBody(rawBody: string, rawAttachments: unknown): string {
  const lines: string[] = [];
  if (rawBody.length > 0) lines.push(rawBody);
  if (Array.isArray(rawAttachments)) {
    for (const a of rawAttachments) {
      if (!isRecord(a)) continue;
      const blobId = trimTaskField(a, 'blobId');
      const name = trimTaskField(a, 'name') || blobId;
      const mime = trimTaskField(a, 'mime').split(';')[0]?.trim().toLowerCase() ?? '';
      if (!blobId) continue;
      const url = `/api/blobs/${encodeURIComponent(blobId)}`;
      if (SAFE_TASK_RASTER_MIMES.has(mime)) {
        const thumbUrl = `${url}?w=640`;
        lines.push(`[![${name}](${thumbUrl})](${url})`);
      } else {
        lines.push(`[${name}](${url})`);
      }
    }
  }
  return lines.join('\n\n');
}

/**
 * Creates the opt-in `tasks.omnibox` provider (`?`) indexing live tasks lazily and
 * deep-linking selections directly into `/?view=tasks&task=<id>`.
 */
export function createTasksOmniboxProvider(opts: TasksGoProviderOptions): OmniboxProvider {
  if (opts.omniboxConfig?.enabled !== true) {
    return { id: 'tasks.omnibox', triggers: ['?'], query: () => [] };
  }
  const { signal: lifeSig, state } = opts;
  let tasksQ: ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null = null;
  let queryAttempted = false;
  const ensureTasksQuery = (): ReadonlySignal<QueryResult<TasksStoreNodeLike>> | null => {
    if (queryAttempted || lifeSig.aborted || typeof state?.query !== 'function') return tasksQ;
    queryAttempted = true;
    try {
      tasksQ = state.query({ kind: 'nodes', tags: ['task'] }, { signal: lifeSig });
    } catch {
      tasksQ = null;
    }
    return tasksQ;
  };
  return {
    id: 'tasks.omnibox',
    triggers: ['?'],
    query: ({ query, signal: reqSig }) => {
      if (reqSig.aborted || lifeSig.aborted) return [];
      const inTasks = (opts.view?.peek() ?? '').trim().toLowerCase() === 'tasks';
      const hasQuery = query.trim().length > 0;
      if (!inTasks && !hasQuery) return [];
      const q = ensureTasksQuery();
      if (!q) return [];
      const rows: Array<{
        readonly id: string;
        readonly title: string;
        readonly status: string;
        readonly owner: string;
        readonly ts: number;
      }> = [];
      for (const n of q.peek().items) {
        if (!n || n.deleted) continue;
        const tags = Array.isArray(n.tags) ? n.tags : [];
        if (!tags.includes('task') || tags.includes('superseded')) continue;
        const body = isRecord(n.body) ? n.body : null;
        const status = (tags.find((t) => t.startsWith('status:'))?.slice(7) || trimTaskField(body, 'status') || 'todo').trim().toLowerCase();
        if (!hasQuery && (status === 'archived' || status === 'done')) continue;
        const rawOwner = trimTaskField(body, 'owner') || trimTaskField(body, 'dispatched_worker');
        const owner = rawOwner.replace(/^(?:agent|human):/i, '');
        const rawTs = (n as { readonly updated_at?: unknown }).updated_at;
        const ts = typeof rawTs === 'number' && Number.isFinite(rawTs) ? rawTs : 0;
        const title = trimTaskField(body, 'title') || trimTaskField(body, 'summary') || n.id;
        rows.push({ id: n.id, title, status, owner, ts });
      }
      const qTokens = hasQuery ? query.trim().toLowerCase().split(/\s+/).filter(Boolean) : [];
      const matchesTokens = (r: { readonly id: string; readonly title: string; readonly status: string; readonly owner: string }): number => {
        if (qTokens.length === 0) return 0;
        const hay = `${r.id} ${r.title} ${r.status} ${r.owner} task`.toLowerCase();
        return qTokens.every((tok) => hay.includes(tok)) ? 1 : 0;
      };
      return rows
        .sort((a, b) => matchesTokens(b) - matchesTokens(a) || b.ts - a.ts || a.id.localeCompare(b.id))
        .slice(0, MAX_TASK_OMNIBOX_ITEMS)
        .map((r): OmniboxItem => ({
          id: `tasks.item:${r.id}`,
          label: clipOmniboxTitle(r.title),
          description: [r.id, r.status, r.owner ? `@${r.owner}` : ''].filter(Boolean).join(' \u00b7 '),
          category: 'Tasks',
          icon: 'check-square',
          badge: r.status,
          keywords: [r.id, r.title, r.status, r.owner, 'task'],
          updatedMs: r.ts,
          scoreBoost: r.status === 'needs_decision' ? 80 : (r.status === 'in_progress' || r.status === 'in_review' ? 65 : 35),
          onSelect: () => {
            opts.navigate?.({ view: 'tasks', task: r.id });
          },
        }));
    },
  };
}

/** Registers `tasks.board` and `tasks.detail` v2 widgets, commands, and omnibox providers with Workbench. */
export function registerWidgets(registry: WidgetRegistry, host?: TasksRegisterWidgetsHost): void {
  const hostClient = host?.client ?? null;
  if (hostClient && host?.getViewerUserName) {
    const getter = host.getViewerUserName;
    clientViewerGetters.set(hostClient, getter);
    host.signal?.addEventListener('abort', () => {
      if (clientViewerGetters.get(hostClient) === getter) clientViewerGetters.delete(hostClient);
    }, { once: true });
  }
  if (hostClient && host?.signal) {
    host.signal.addEventListener('abort', () => {
      clearTasksMemoryCache(hostClient, 'unmount');
    }, { once: true });
  }
  const peekWatcher = (): TasksSummaryWatcher | null =>
    matchSummaryWatcher(latestTasksSummaryWatcherSig.peek(), hostClient);
  const summarySignal = host?.summarySignal ?? computed<TasksSummarySnapshot | null>(
    () => matchSummaryWatcher(latestTasksSummaryWatcherSig.value, hostClient)?.summary.value ?? null,
  );
  const subscribeStoreDelta = host?.subscribeStoreDelta ?? (peekWatcher() ? latestTasksSubscribeDelta : undefined);
  const mergedHost: TasksBoardHost = {
    ...host,
    summarySignal,
    ...(subscribeStoreDelta ? { subscribeStoreDelta } : {}),
    getSetting: host?.getSetting ?? ((path) => {
      const fromSnap = readTasksSettingFromSnapshot(latestTasksSettingsSnapshot?.peek(), path);
      if (fromSnap !== undefined) return fromSnap;
      if (path === 'plugins.tasks.default_tab' || path === 'tasks.default_tab') {
        return peekWatcher()?.summary.peek()?.defaultTab ?? undefined;
      }
      return undefined;
    }),
    getSummary: host?.getSummary ?? (() => peekWatcher()?.summary.peek() ?? null),
    ensureSummary: host?.ensureSummary ?? (() => {
      const w = peekWatcher();
      const fn = w ? watcherEnsureMap.get(w) : undefined;
      return fn ? fn() : null;
    }),
    getBadgeCount: host?.getBadgeCount ?? (() => peekWatcher()?.indicator.peek()?.count ?? 0),
    onRefreshSummary: () => {
      host?.onRefreshSummary?.();
      void peekWatcher()?.refresh(true);
    },
  };
  registerBoardAndDetailWidgets(registry, mergedHost);
  if (typeof host?.registerCommand === 'function') {
    const outbox = isTasksOutboxState(host.state) ? host.state : null;
    const resolveClient = (): Pick<ImpClient, 'fetch'> => resolveTasksClient(host);
    const resolveStoreId = (): string | undefined => host.state?.sync?.peek().storeId;
    host.registerCommand({
      id: 'tasks.pipeline',
      title: 'Tasks: Pipeline',
      description: 'Open Tasks directly on the Pipeline stages, lanes, items, and trends view.',
      category: 'Tasks',
      icon: 'activity',
      door: 'read',
      capabilities: ['ui.navigate'],
      run: (args: Readonly<Record<string, unknown>>) => {
        const win = typeof args['window'] === 'string' ? args['window'].trim().toLowerCase() : '';
        const stage = typeof args['stage'] === 'string' ? args['stage'].trim().toLowerCase() : '';
        const focus = typeof args['focus'] === 'string' ? args['focus'].trim() : '';
        host.navigate?.({
          view: 'tasks',
          tab: 'pipeline',
          ...(win ? { window: win } : {}),
          ...(stage ? { stage } : {}),
          ...(focus ? { focus } : {}),
        });
        return { tab: 'pipeline' };
      },
    }, host.signal);
    host.registerCommand({
      id: 'tasks.create',
      title: 'Open or create task',
      description: 'Open a task by ID (task-<id>) or quick-create a standalone task and open it in Tasks.',
      category: 'Tasks',
      icon: 'plus',
      door: 'two-way',
      capabilities: ['state.write'],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args: Readonly<Record<string, unknown>>) => {
        const task = typeof args['task'] === 'string' ? args['task'].trim() : '';
        if (task) {
          host.navigate?.({ view: 'tasks', task });
          return { taskId: task };
        }
        const title = typeof args['title'] === 'string' ? args['title'].trim() : '';
        if (!title) {
          host.navigate?.({ view: 'tasks' });
          return null;
        }
        const storeId = resolveStoreId();
        try {
          const res = await submitTaskCreate({
            client: resolveClient(),
            outbox,
            input: { title },
            ...(storeId !== undefined ? { storeId } : {}),
            ...(host.signal ? { signal: host.signal } : {}),
          });
          bumpTasksMutationEpoch(mergedHost);
          if (res.taskId) host.navigate?.({ view: 'tasks', task: res.taskId });
          return { taskId: res.taskId ?? null, queued: res.queued, clientOpId: res.clientOpId };
        } catch (err: unknown) {
          if (host.document) {
            const msg = err instanceof Error && err.message ? err.message : 'failed';
            toast({ title: `Could not create task: ${msg}`, tone: 'danger', durationMs: 4500, document: host.document });
          }
          throw err;
        }
      },
    }, host.signal);
    host.registerCommand({
      id: 'tasks.reply',
      title: 'Reply to task',
      description: 'Post a reply to a task discussion thread, creating it lazily on first send.',
      category: 'Tasks',
      icon: 'message-circle',
      door: 'two-way',
      capabilities: ['state.write'],
      expose: { omnibox: false, webmcp: 'never' },
      run: async (args: Readonly<Record<string, unknown>>) => {
        const taskId = typeof args['taskId'] === 'string' ? args['taskId'].trim() : '';
        if (!taskId) throw new Error('taskId is required');
        const sourceView = parseOptionalSourceView(args['sourceView']);
        const rawBody = typeof args['body'] === 'string' ? args['body'].trim() : '';
        const fullBody = formatTaskReplyBody(rawBody, args['attachments']);
        if (!fullBody) return null;
        const clientOpId = typeof args['clientOpId'] === 'string' && args['clientOpId'].trim()
          ? args['clientOpId'].trim()
          : undefined;
        const storeId = resolveStoreId();
        const res = await submitTaskUpdate({
          client: resolveClient(),
          outbox,
          taskId,
          input: {
            reply: fullBody,
            ...(sourceView ? { source_view: sourceView } : {}),
            ...(clientOpId ? { client_op_id: clientOpId } : {}),
          },
          ...(storeId !== undefined ? { storeId } : {}),
          ...(host.signal ? { signal: host.signal } : {}),
        });
        bumpTasksMutationEpoch(mergedHost);
        const replyId = typeof res.data?.['reply_id'] === 'string' ? res.data['reply_id'] : null;
        const discussionThreadId = typeof res.data?.['discussion_thread_id'] === 'string'
          ? res.data['discussion_thread_id']
          : null;
        return { taskId, queued: res.queued, clientOpId: res.clientOpId, replyId, discussionThreadId };
      },
    }, host.signal);
  }
  if (host?.registerOmniboxProvider && host.signal && host.omniboxConfig?.enabled === true) {
    const provOpts: TasksGoProviderOptions = {
      signal: host.signal,
      omniboxConfig: host.omniboxConfig,
      ...(host.view ? { view: host.view } : {}),
      ...(host.state ? { state: host.state } : {}),
      ...(host.navigate ? { navigate: host.navigate } : {}),
    };
    host.registerOmniboxProvider(createTasksGoProvider(provOpts), host.signal);
    host.registerOmniboxProvider(createTasksOmniboxProvider(provOpts), host.signal);
  }
}

/** Standard Workbench v2 plugin entrypoint invoked by `plugins/workbench/ui/shell.ts`. */
export function registerWorkbenchPlugin(wb: TasksWorkbenchHost): () => void {
  const { dispose } = createTasksNavPlugin(wb);
  return dispose;
}
