// plugins/tasks/ui — Tasks bottom-nav/rail slot, live attention badge watcher, `tasks.board`, & `tasks.detail`
// (`specs/tasks.md` §§5, 7, 10.1 M2.1 + M2.2).
// Zero cross-plugin imports: depends only on `@imp/core/*`, `@imp/components/*`, and structural Workbench host interfaces.

import type { OmniboxItem, OmniboxProvider } from '@imp/components/omnibox';
import type { ImpClient } from '@imp/core/client';
import type { QueryResult } from '@imp/core/mount';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive';
import type { JsonValue, SyncStatus } from '@imp/core/state';
import type { WidgetRegistry } from '@imp/core/widgets';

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
  type TasksOfflineCacheLike,
  getTasksOfflineCache,
  tasksSummaryCacheKey,
} from './tasks_offline.js';
import {
  TASKS_DETAIL_MANIFEST,
  TASKS_DETAIL_WIDGET,
  type TaskMarkdownOptions,
  type TaskProfileLinkOptions,
  type TasksDetailHandle,
  type TasksReadableState,
  type TasksStoreNodeLike,
  type TasksUiHost,
  appendTaskInlineMarkdown,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskProfileLink,
  createTaskResolutionBadge,
  createTaskWaitingBadge,
  flushTaskMarkdown,
  formatWaitingLabel,
  mountTasksDetail,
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
  flushTaskMarkdown,
  formatWaitingLabel,
  mountTasksBoard,
  mountTasksDetail,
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

export interface TasksChromeSlotContribution {
  readonly id: 'tasks';
  readonly plugin: 'tasks';
  readonly region: 'bottom-nav';
  readonly order: number;
  readonly icon: 'check-square';
  readonly ariaLabel: string;
  readonly action: { readonly kind: 'view'; readonly viewId: 'tasks' };
  readonly indicator: ReadonlySignal<TasksChromeIndicator | null>;
}

export interface TasksWorkbenchPluginContribution {
  readonly plugin: 'tasks';
  readonly chrome: readonly [TasksChromeSlotContribution];
}

export interface TasksWorkbenchHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus> };
  readonly offlineCache?: TasksOfflineCacheLike | null;
  readonly settingsSnapshot?: ReadonlySignal<unknown>;
  readonly view?: ReadonlySignal<string>;
  readonly registerPlugin: (contribution: TasksWorkbenchPluginContribution) => () => void;
}

export interface TasksSummaryWatcherOptions {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus> };
  readonly offlineCache?: TasksOfflineCacheLike | null;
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

/**
 * Watches the tasks summary endpoint, Store `sync.{lastSeq, storeId}`, and `[plugins.tasks.badge]` settings.
 * Degrades cleanly on `404` (pre-M1.4 backend) to `count = 0` with zero console errors,
 * and re-fetches automatically on settings reloads, store switches, Store commits, or opening `Tasks`.
 */
export function createTasksSummaryWatcher(opts: TasksSummaryWatcherOptions = {}): TasksSummaryWatcher {
  const ac = new AbortController();
  const onOuterAbort = (): void => ac.abort();
  opts.signal?.addEventListener('abort', onOuterAbort, { once: true });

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

  let endpointMissing = false;
  let inFlight: AbortController | null = null;
  let inFlightStoreKey: string | null = null;
  let pendingRefresh = false;
  let pendingForceProbe = false;
  let pendingWaiters: Array<() => void> = [];
  let disposed = false;

  const flushPendingWaiters = (): void => {
    if (pendingWaiters.length === 0) return;
    const waiters = pendingWaiters;
    pendingWaiters = [];
    for (const resolve of waiters) resolve();
  };

  const refresh = async (forceProbe = false): Promise<void> => {
    if (disposed || ac.signal.aborted || !opts.client) return;
    if (endpointMissing && !forceProbe) return;
    const initSync = opts.state?.sync.peek();
    const storeKey = (initSync?.storeId ?? '').trim();
    const offline = initSync?.phase === 'offline';
    if (inFlight && !inFlight.signal.aborted && inFlightStoreKey === storeKey && !offline) {
      pendingRefresh = true;
      if (forceProbe) pendingForceProbe = true;
      return new Promise<void>((resolve) => { pendingWaiters.push(resolve); });
    }
    if (inFlight) {
      pendingRefresh = false;
      pendingForceProbe = false;
      flushPendingWaiters();
      inFlight.abort();
    }
    const reqAc = new AbortController();
    inFlight = reqAc;
    inFlightStoreKey = storeKey;
    const onAcAbort = (): void => {
      pendingRefresh = false;
      pendingForceProbe = false;
      flushPendingWaiters();
      reqAc.abort();
    };
    ac.signal.addEventListener('abort', onAcAbort, { once: true });
    try {
      const sync = opts.state?.sync.peek();
      const storeId = sync?.storeId;
      const cache = getTasksOfflineCache(opts.offlineCache);
      const cacheKey = tasksSummaryCacheKey(storeId);
      if (cache && (summary.peek() === null || sync?.phase === 'offline')) {
        const hit = await cache.getPage(cacheKey).catch(() => null);
        if (disposed || reqAc.signal.aborted) return;
        const cached = hit ? parseTasksSummaryPayload(hit.payload) : null;
        if (cached) summary.value = cached;
      }
      if (sync?.phase === 'offline') return;
      const res = await opts.client.fetch(buildTasksSummaryUrl(storeId), {
        headers: { accept: 'application/json' },
        signal: reqAc.signal,
      });
      if (disposed || reqAc.signal.aborted) return;
      if (res.status === 404) {
        endpointMissing = true;
        summary.value = null;
        return;
      }
      if (!res.ok) return;
      endpointMissing = false;
      const raw = (await res.json()) as JsonValue;
      const parsed = parseTasksSummaryPayload(raw);
      if (disposed || reqAc.signal.aborted) return;
      if (parsed) {
        summary.value = parsed;
        if (cache) {
          void cache.putPage({
            key: cacheKey,
            scopeKey: 'snap',
            kind: 'snap',
            payload: raw,
            ...(sync ? { asOfSeq: sync.lastSeq } : {}),
          }).catch(() => undefined);
        }
      }
    } catch {
      // Graceful offline/abort fallback: leave last known summary intact and emit zero console errors.
    } finally {
      ac.signal.removeEventListener('abort', onAcAbort);
      if (inFlight === reqAc) {
        inFlight = null;
        inFlightStoreKey = null;
        if (pendingRefresh && !disposed && !ac.signal.aborted && !reqAc.signal.aborted) {
          const nextForce = pendingForceProbe;
          const waiters = pendingWaiters;
          pendingRefresh = false;
          pendingForceProbe = false;
          pendingWaiters = [];
          void refresh(nextForce).finally(() => {
            for (const resolve of waiters) resolve();
          });
        } else {
          pendingRefresh = false;
          pendingForceProbe = false;
          flushPendingWaiters();
        }
      }
    }
  };

  let stopSeq: (() => void) | null = null;
  let stopSettings: (() => void) | null = null;
  let stopView: (() => void) | null = null;
  if (opts.client && opts.pollOnSeq !== false) {
    let lastObservedSeq = -1;
    let lastObservedStoreId: string | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const scheduleRefresh = (forceProbe = false): void => {
      if (disposed) return;
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = null;
        void refresh(forceProbe);
      }, 60);
    };
    if (opts.state?.sync) {
      let lastObservedPhase = '';
      stopSeq = effect(() => {
        const sync = opts.state!.sync.value;
        const storeChanged = lastObservedStoreId !== null && sync.storeId !== lastObservedStoreId;
        const becameLive = sync.phase === 'live' && lastObservedPhase !== 'live' && lastObservedPhase !== '';
        const firstRun = lastObservedSeq < 0;
        lastObservedPhase = sync.phase;
        if (!firstRun && !storeChanged && !becameLive && sync.lastSeq === lastObservedSeq) return;
        lastObservedSeq = sync.lastSeq;
        lastObservedStoreId = sync.storeId;
        if (firstRun) void refresh(false);
        else if (storeChanged) {
          endpointMissing = false;
          void refresh(true);
        } else scheduleRefresh(false);
      });
    } else {
      void refresh(false);
    }
    if (opts.settingsSnapshot) {
      let lastSettingsSig: string | null = null;
      stopSettings = effect(() => {
        const sig = resolveTasksBadgeSettingsSignature(opts.settingsSnapshot!.value);
        if (lastSettingsSig === null) {
          lastSettingsSig = sig;
          return;
        }
        if (sig === lastSettingsSig) return;
        lastSettingsSig = sig;
        scheduleRefresh(true);
      });
    }
    if (opts.view) {
      let lastView = '';
      stopView = effect(() => {
        const v = opts.view!.value;
        if (v === lastView) return;
        lastView = v;
        if (v === 'tasks') void refresh(true);
      });
    }
    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      document.addEventListener(TASKS_TOOL_ACCESS_SYNC_EVENT, (ev: Event) => {
        const detail = (ev as CustomEvent<{ readonly storeId?: string } | undefined>).detail;
        const curStore = (opts.state?.sync.peek().storeId ?? 'default').trim() || 'default';
        if (detail?.storeId && detail.storeId !== curStore) return;
        scheduleRefresh(false);
      }, { signal: ac.signal });
    }
    ac.signal.addEventListener('abort', () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    }, { once: true });
  }

  return {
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
      stopSettings?.();
      stopView?.();
      pendingRefresh = false;
      pendingForceProbe = false;
      flushPendingWaiters();
      inFlight?.abort();
      opts.signal?.removeEventListener('abort', onOuterAbort);
      ac.abort();
    },
  };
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

let latestTasksSummaryWatcher: TasksSummaryWatcher | null = null;
let latestTasksSettingsSnapshot: ReadonlySignal<unknown> | null = null;

/** Builds and registers the eager `tasks` bottom-nav chrome slot (`order: 30`, `icon: 'check-square'`). */
export function createTasksNavPlugin(
  wb: TasksWorkbenchHost,
  opts: TasksSummaryWatcherOptions = {},
): { readonly watcher: TasksSummaryWatcher; readonly dispose: () => void } {
  const settingsSnap = opts.settingsSnapshot ?? wb.settingsSnapshot ?? null;
  const watcher = createTasksSummaryWatcher({
    ...(opts.client ?? wb.client ? { client: opts.client ?? wb.client } : {}),
    ...(opts.state ?? wb.state ? { state: opts.state ?? wb.state } : {}),
    ...(opts.offlineCache !== undefined || wb.offlineCache !== undefined
      ? { offlineCache: opts.offlineCache !== undefined ? opts.offlineCache : wb.offlineCache }
      : {}),
    ...(settingsSnap ? { settingsSnapshot: settingsSnap } : {}),
    ...(opts.view ?? wb.view ? { view: opts.view ?? wb.view } : {}),
    ...(opts.initialSummary !== undefined ? { initialSummary: opts.initialSummary } : {}),
    ...(opts.initialPreset !== undefined ? { initialPreset: opts.initialPreset } : {}),
    ...(opts.initialTone !== undefined ? { initialTone: opts.initialTone } : {}),
    ...(opts.initialCap !== undefined ? { initialCap: opts.initialCap } : {}),
    ...(opts.pollOnSeq !== undefined ? { pollOnSeq: opts.pollOnSeq } : {}),
    ...(opts.signal !== undefined ? { signal: opts.signal } : {}),
  });
  latestTasksSummaryWatcher = watcher;
  latestTasksSettingsSnapshot = settingsSnap;

  const unregister = wb.registerPlugin({
    plugin: 'tasks',
    chrome: [
      {
        id: TASKS_NAV_SLOT_ID,
        plugin: 'tasks',
        region: 'bottom-nav',
        order: TASKS_NAV_ORDER,
        icon: 'check-square',
        ariaLabel: 'Tasks',
        action: { kind: 'view', viewId: 'tasks' },
        indicator: watcher.indicator,
      },
    ],
  });

  return {
    watcher,
    dispose() {
      if (latestTasksSummaryWatcher === watcher) {
        latestTasksSummaryWatcher = null;
        latestTasksSettingsSnapshot = null;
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
  readonly tab: 'global' | 'explore';
  readonly status: string;
  readonly filter: string;
}[] = Object.freeze([
  { id: 'global', label: 'Global', description: 'Needs You and lifecycle stages', icon: 'check-square', badge: 'View', tab: 'global', status: 'all', filter: '' },
  { id: 'explore', label: 'Explore', description: 'Workstream containers and task DAG', icon: 'folder', badge: 'View', tab: 'explore', status: 'all', filter: '' },
  { id: 'needs_you', label: 'Needs You', description: 'Decisions, reviews, triage, and stalled', icon: 'alert-circle', badge: 'Queue', tab: 'global', status: 'all', filter: 'needs_you' },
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

/** Registers `tasks.board` and `tasks.detail` v2 widgets with Workbench. */
export function registerWidgets(registry: WidgetRegistry, host?: TasksRegisterWidgetsHost): void {
  const summarySignal = host?.summarySignal ?? latestTasksSummaryWatcher?.summary;
  registerBoardAndDetailWidgets(registry, {
    ...host,
    ...(summarySignal ? { summarySignal } : {}),
    getSetting: host?.getSetting ?? ((path) => {
      const fromSnap = readTasksSettingFromSnapshot(latestTasksSettingsSnapshot?.peek(), path);
      if (fromSnap !== undefined) return fromSnap;
      if (path === 'plugins.tasks.default_tab' || path === 'tasks.default_tab') {
        return latestTasksSummaryWatcher?.summary.peek()?.defaultTab ?? undefined;
      }
      return undefined;
    }),
    getSummary: host?.getSummary ?? (() => latestTasksSummaryWatcher?.summary.peek() ?? null),
    getBadgeCount: host?.getBadgeCount ?? (() => latestTasksSummaryWatcher?.indicator.peek()?.count ?? 0),
    onRefreshSummary: () => {
      host?.onRefreshSummary?.();
      void latestTasksSummaryWatcher?.refresh(true);
    },
  });
  if (host?.registerOmniboxProvider && host.signal && host.omniboxConfig?.enabled === true) {
    host.registerOmniboxProvider(createTasksGoProvider({
      signal: host.signal,
      omniboxConfig: host.omniboxConfig,
      ...(host.view ? { view: host.view } : {}),
      ...(host.state ? { state: host.state } : {}),
      ...(host.navigate ? { navigate: host.navigate } : {}),
    }), host.signal);
  }
}

/** Standard Workbench v2 plugin entrypoint invoked by `plugins/workbench/ui/shell.ts`. */
export function registerWorkbenchPlugin(wb: TasksWorkbenchHost): () => void {
  const { dispose } = createTasksNavPlugin(wb);
  return dispose;
}
