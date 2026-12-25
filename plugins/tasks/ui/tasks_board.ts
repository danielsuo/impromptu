// `tasks.board` widget: 2-tab `Global | Explore` navigation, typed `Needs You`, split stages,
// expandable merge-train batch pills, collapsed `Done` rollup, workstream Typed-Edge mini-DAG,
// list-detail drawer handoff, and guarded keyboard shortcuts (`specs/tasks.md`).
// Zero cross-plugin imports.

import { isEditableElement, isRovingTypeaheadActive } from '@imp/core/focus';
import { createKeyEngine } from '@imp/core/key';
import type { JsonObject, JsonValue, Signal } from '@imp/core/mount';
import { type ReadonlySignal, batch, effect, signal, untrack } from '@imp/core/reactive';
import type { PendingStatus } from '@imp/core/state';
import type { ScrollAlign } from '@imp/core/virtual';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ImpButton } from '@imp/components/button';
import { confirmGate } from '@imp/components/confirm_gate';
import '@imp/components/dialog';
import { type ImpDialog } from '@imp/components/dialog';
import {
  type FilterBoxDisclosureTarget,
  type FilterBoxQueryDetail,
  type FilterBoxToggleDetail,
  type ImpFilterBox,
  createFilterBoxDisclosure,
  defineFilterBox,
} from '@imp/components/filter_box';
import { isImeComposing, recoverFilterFocus, registerPageSearch, requestPageSearch } from '@imp/components/omnibox_helpers';
import { type ImpSelect, type SelectOption } from '@imp/components/select';
import type { ImpStateCard } from '@imp/components/state_card';
import type { ToastOptions } from '@imp/components/toast';

import {
  type TasksSummarySnapshot,
  buildTasksSummaryUrl,
  parseTasksSummaryPayload,
} from './index.js';
import {
  TASKS_DETAIL_MANIFEST,
  TASK_PRIORITY_OPTIONS,
  type TaskMarkdownOptions,
  type TaskMutMeta,
  type TasksDetailHandle,
  type TasksUiHost,
  NUDGE_ACTION,
  appendTaskStallActions,
  blockerTone,
  bumpTasksMutationEpoch,
  canClearTaskStall,
  collectTaskProbeHandles,
  createAutoHandlingBadge,
  createBadgeEl,
  createBtnEl,
  createNudgeBtn,
  createReloadQueue,
  createReloadTimer,
  createRouteLink,
  createSkeletonGate,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskResolutionBadge,
  createTaskStoreOverlayReader,
  createTaskWaitingBadge,
  createTasksWidgetEnv,
  decisionOptionVariant,
  deferOnOpenSelect,
  deferTask,
  ensureTasksComponents,
  fillSkeletonSlot,
  flushTaskMarkdown,
  formatRelativeAge,
  hasMountedDetailWidget,
  hasTasksBlockingOverlay,
  isQueuedTaskRes,
  mountTasksDetail,
  mountedDetailCount,
  navigateTaskProfile,
  nudgeTask,
  postTaskJson,
  priorityTone,
  readNudgeRes,
  renderTaskDecisionPacket,
  renderTaskStallBox,
  resolveTaskProposal,
  resolveTasksClient,
  setTaskInlineMarkdown,
  setTaskRichMarkdown,
  isTasksRelevantDelta,
  statusLabel,
  statusTone,
  submitTaskDecisionOrUnblock,
  syncNudgeBtn,
  taskProfileContextSig,
  taskRmWait,
  tasksMutationEpoch,
} from './tasks_detail.js';
import {
  ATTENTION_REASONS,
  DEFAULT_TASK_DEFER_MS,
  TASKS_INBOX_PREFIX,
  TASKS_SHELL_NET_SCOPE_NOTE,
  TASKS_TOOL_ACCESS_KIND,
  TASKS_TOOL_ACCESS_SYNC_EVENT,
  TASKS_TRIAGE_SYNC_EVENT,
  TASK_SEARCH_TAGS,
  type MergeTrainSummary,
  type ResolvedTaskPrincipals,
  type TaskApprovalDecision,
  type TaskFilterState,
  type TaskInboxItem,
  type TaskPendingApproval,
  type TaskPrereqEntry,
  type TaskProfileContext,
  type TaskProposal,
  type TaskRow,
  type TaskTab,
  type TaskTriageItem,
  type TasksBoardRevision,
  type TasksBoardRouteParams,
  type WorkstreamView,
  buildTaskIndex,
  buildTaskSearchItems,
  buildTasksListUrl,
  collectTaskProfileContext,
  diffTasksBoardRevision,
  formatBlockedByTasks,
  formatTaskCompactDuration,
  formatTasksBlocked,
  formatUnblocksTasks,
  hasActiveBoardFilter,
  hasActiveTaskViewFilter,
  hasNarrowingTaskFilter,
  hasTaskBlockMarkdown,
  isBatchFocus,
  isPipelineDrawerFocus,
  needsTerminalTaskFetch,
  normalizeAttentionReason,
  normalizeDefaultTabSetting,
  normalizePipelineStageParam,
  normalizePipelineWindow,
  normalizeTaskInlineMarkdown,
  normalizeTaskMarkdown,
  escapeTaskApprovalText,
  formatTaskApprovalTtl,
  isApprovalOnlyAttention,
  isNetTaskApproval,
  isSafeTriageHttpsUrl,
  parseBatchFocusId,
  parseTaskPendingApproval,
  stripAgentPrincipal,
  taskApprovalSubject,
  parseTaskFilterTokens,
  parseTasksBoardParams,
  parseTasksListResponse,
  resolveInitialTasksTab,
  resolveTaskAutoHandlingDiagnosis,
  resolveTaskBlocker,
  resolveTaskDecisionCard,
  resolveTaskPrincipals,
  resolveTaskStallDiagnosis,
  resolveTaskSubtitle,
  sameTaskPrincipalsMap,
  sameTaskValue,
  serializeTaskFilterTokens,
  splitTaskMentionSpans,
  startOfLocalDayMs,
  taskNudgeCooldownUntil,
  unresolvedPrereqsOf,
  viewerWaitTargetsOf,
} from './tasks_model.js';
import {
  ATTENTION_BUCKET_META,
  TASKS_VIRTUAL_THRESHOLD,
  type ApprovedBatchGroup,
  type AutoHandlingEntry,
  type DagComponent,
  type DagNode,
  type ExploreViewProjection,
  type GlobalStageId,
  type GlobalViewProjection,
  type NeedsYouBuckets,
  type NeedsYouEntry,
  type NeedsYouTaskEntry,
  type StageRowItem,
  type StageSection,
  type TaskFilterShortcut,
  type TasksVirtualGap,
  type WorkstreamDag,
  applyTaskFilterShortcutToggle,
  buildNeedsYou,
  buildTaskFilterShortcuts,
  completedMs,
  createTasksVirtualHost,
  formatBlockedReasonChip,
  formatCriticalBlockerLabel,
  formatDoneRollupLabel,
  formatTodoCollapsedLabel,
  isTaskNodeHidden,
  projectExploreView,
  projectGlobalView,
  projectWorkstreamDag,
  reconcileTaskElements,
  shouldExpandTodoByDefault,
} from './tasks_views.js';
import {
  TASKS_PREFETCH_IDLE_TOP_N,
  TaskApiError,
  acquireTasksCacheLease,
  applyTasksOutboxOverlay,
  buildTaskRetryUpdate,
  buildTaskUnblockUpdate,
  clearTasksMemoryCache,
  createOfflineStateCard,
  createTasksDetailPrefetcher,
  createTasksSyncTracker,
  getTasksCacheEpoch,
  getTasksMutationGen,
  getTasksPage,
  hasUnackedTaskCreate,
  invalidateTasksClientEtags,
  invalidateTasksDetailFreshness,
  isRetryableTaskStatus,
  isTaskNetworkError,
  isTasksOutboxState,
  isTasksSyncAuthRequired,
  subscribeTasksScoped,
  outboxStatusBadge,
  peekTasksOutbox,
  peekTasksPage,
  putTasksPage,
  recordTasksLocalRowPatch,
  registerTaskOutboxExecutors,
  registerTasksBoardSeedProvider,
  resolveTasksLoadState,
  seedTaskDetailFromRow,
  singleFlightTasksGet,
  submitTaskCreate,
  syncTasksCacheScope,
  tasksListFilterKey,
  tasksListPageKey,
  tasksListScopeKey,
  tasksSummaryCacheKey,
} from './tasks_offline.js';

export const TASKS_BOARD_WIDGET = 'tasks.board' as const;
const MOBILE_TASK_BP_PX = 768;
const DONE_PAGE_LIMIT = 50;
const EST_STAGE_ROW_PX = 56;
const EST_NEEDS_YOU_ROW_PX = 112;
const EST_BATCH_GROUP_PX = 48;
const EST_WORKSTREAM_ROW_PX = 84;
const EST_DAG_NODE_PX = 48;
const EST_DAG_COMP_PX = 64;
const TAB_FILTERS_STORAGE_KEY = 'tasks.tab_filters.v1';
const SEG_STATUS_ORDER = ['done', 'approved', 'in_review', 'in_progress', 'todo', 'blocked'] as const;
const TASKS_TAB_ITEMS = Object.freeze([
  Object.freeze({ id: 'global', label: 'Global' }),
  Object.freeze({ id: 'explore', label: 'Explore' }),
  Object.freeze({ id: 'pipeline', label: 'Pipeline' }),
]);

export const TASKS_BOARD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: TASKS_BOARD_WIDGET,
  title: 'Tasks',
  description: 'Global typed Needs You and split lifecycle stages, Explore workstream DAG, and list-detail drawer.',
  icon: 'check-square',
  mode: 'module',
  slot: 'view:tasks',
  order: 30,
  capabilities: TASKS_DETAIL_MANIFEST.capabilities,
});

export interface TasksBoardHost extends TasksUiHost {
  readonly getSummary?: () => TasksSummarySnapshot | null;
  readonly ensureSummary?: () => Promise<TasksSummarySnapshot | null> | null;
  readonly summarySignal?: ReadonlySignal<TasksSummarySnapshot | null>;
  readonly getBadgeCount?: () => number;
  readonly forceInlineDetail?: boolean;
}

export interface TasksBoardHandle {
  readonly refresh: () => Promise<void>;
  readonly getActiveTab: () => TaskTab;
  readonly setTab: (tab: TaskTab) => void;
  readonly dispose: () => void;
}

interface SavedTabFilter {
  readonly scope: string;
  readonly status: string;
  readonly filter: string;
  readonly q: string;
}

const EMPTY_SAVED_FILTER: SavedTabFilter = Object.freeze({ scope: '', status: '', filter: '', q: '' });

let tasksFilterSeq = 0;

export interface TasksTopbarSyncOptions {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly addBtn: HTMLElement;
  readonly soloTabs?: HTMLElement;
  readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
  readonly signal: AbortSignal;
  readonly isActive: () => boolean;
  readonly onAdd: () => void;
  readonly onTabChange?: (tab: TaskTab) => void;
}

/** Syncs `tasks.board`'s `new-task` topbar action and `Global | Explore` tabs into `workbench.shell`. */
export function createTasksTopbarSync(opts: TasksTopbarSyncOptions): {
  readonly sync: (state: {
    readonly inTasks: boolean;
    readonly hideTrigger: boolean;
    readonly activeTab?: TaskTab;
  }) => boolean;
  readonly reset: () => void;
  readonly dismiss: (expectActive?: boolean) => void;
} {
  const { wrap, bar, addBtn, soloTabs, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = createFilterBoxDisclosure(filterBox, {
    signal: sig,
    isActive: opts.isActive,
    isAlwaysOpen: () => wrap.dataset['inShell'] !== 'true',
    isVisible: () => !bar.hidden,
  });
  const handleTabChange = (id: string): void => {
    if (id === 'global' || id === 'explore' || id === 'pipeline') opts.onTabChange?.(id);
  };
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sig.aborted || sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inTasks, hideTrigger, activeTab }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      addBtn.hidden = inShell;
      if (soloTabs) soloTabs.hidden = inShell;
      if (inShell) delete addBtn.dataset['action'];
      else addBtn.dataset['action'] = 'new-task';
      if (!inTasks) {
        disclosure.reset();
        untrack(() => {
          if (filterBox.open) filterBox.open = false;
          if (!filterBox.hidden) filterBox.hidden = true;
        });
        bar.hidden = true;
        if (inShell) dispatch('O', { view: 'tasks', signal: sig, actions: [], tabs: null });
        else lastSig = '';
        return false;
      }
      // In shell, omnibox `?` page search owns search/filter UI; keep the docked box collapsed.
      const showFilter = disclosure.sync(false, !inShell);
      bar.hidden = !showFilter;
      if (!inShell) {
        lastSig = '';
        return showFilter;
      }
      if (hideTrigger) {
        dispatch('D', { view: 'tasks', signal: sig, actions: [], tabs: null });
        return showFilter;
      }
      const tabVal = opts.onTabChange ? (activeTab ?? 'global') : '';
      const sigKey = `T:${tabVal}`;
      dispatch(sigKey, {
        view: 'tasks',
        signal: sig,
        actions: [
          {
            id: 'new-task',
            role: 'create',
            icon: 'plus',
            action: 'new-task',
            ariaLabel: 'New task',
            title: 'New task',
            hasPopup: 'dialog',
            onActivate: opts.onAdd,
          },
        ],
        tabs: opts.onTabChange
          ? { ariaLabel: 'Tasks views', value: tabVal, items: TASKS_TAB_ITEMS, onChange: handleTabChange }
          : null,
      });
      return showFilter;
    },
    reset: () => disclosure.reset(),
    dismiss: (expectActive) => disclosure.dismiss(expectActive),
  };
}

function isTasksViewParam(raw: Readonly<Record<string, unknown>>): boolean {
  return typeof raw['view'] !== 'string' || raw['view'] === '' || raw['view'] === 'tasks';
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

interface OptimisticHideEntry {
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
}

const OPTIMISTIC_HIDE_CAP = 128;

function setBoundedHide(map: Map<string, OptimisticHideEntry>, id: string, entry: OptimisticHideEntry): void {
  map.delete(id);
  map.set(id, entry);
  if (map.size <= OPTIMISTIC_HIDE_CAP) return;
  for (const [k, v] of map.entries()) {
    if (!v.pending) {
      map.delete(k);
      return;
    }
  }
  const oldest = map.keys().next().value;
  if (oldest !== undefined) map.delete(oldest);
}

function pruneSettledHides(map: Map<string, OptimisticHideEntry>, startedGen: number): void {
  for (const [id, entry] of [...map.entries()]) {
    if (!entry.pending && entry.gen <= startedGen) map.delete(id);
  }
}

function shortToastLabel(raw: string, max = 64): string {
  const clean = escapeTaskApprovalText(raw).replace(/\s+/g, ' ').trim();
  return clean.length > max ? `${clean.slice(0, max - 1)}\u2026` : clean;
}

function sameApiActionPath(endpoint: string, actionPath: string): boolean {
  if (endpoint === actionPath) return true;
  if (!endpoint.startsWith('/api/') || /[?#]/.test(endpoint)) return false;
  const a = endpoint.split('/');
  const b = actionPath.split('/');
  if (a.length !== b.length) return false;
  try {
    return a.every((seg, i) => decodeURIComponent(seg) === decodeURIComponent(b[i]!));
  } catch {
    return false;
  }
}

function extractTriageReopenRevision(res: unknown, actionPath: string): string | null {
  if (!isRecord(res) || !isRecord(res['receipt']) || !isRecord(res['receipt']['undo'])) return null;
  const undo = res['receipt']['undo'];
  if (typeof undo['endpoint'] !== 'string' || !sameApiActionPath(undo['endpoint'], actionPath)) return null;
  const payload = isRecord(undo['payload']) ? undo['payload'] : null;
  if (!payload || payload['action'] !== 'reopen') return null;
  const rev = typeof payload['expected_revision'] === 'string' ? payload['expected_revision'].trim() : '';
  return rev || null;
}

function readSavedFilter(raw: unknown): SavedTabFilter {
  if (!isRecord(raw)) return EMPTY_SAVED_FILTER;
  const s = (k: string): string => (typeof raw[k] === 'string' ? raw[k] : '');
  const parsed = parseTasksBoardParams({ scope: s('scope'), status: s('status'), filter: s('filter'), q: s('q') });
  if (!hasActiveBoardFilter(parsed)) return EMPTY_SAVED_FILTER;
  return Object.freeze({ scope: parsed.scope, status: parsed.status, filter: parsed.filter, q: parsed.q });
}

function isSameFilter(a: SavedTabFilter, b: SavedTabFilter): boolean {
  return a.scope === b.scope && a.status === b.status && a.filter === b.filter && a.q === b.q;
}

function wantsArchived(status: string, q: string): boolean {
  return status.trim().toLowerCase() === 'archived'
    || /(?:^|\s)(?:#?status:archived|#archived)(?:\s|$)/i.test(q);
}

const INTERACTIVE_TAGS = new Set(['A', 'BUTTON', 'IMP-BUTTON', 'IMP-SELECT', 'INPUT', 'TEXTAREA', 'SELECT', 'SUMMARY']);
const isActionContainer = (el: Element): boolean =>
  el.classList.contains('imp-tasks-card-actions')
  || el.classList.contains('imp-tasks-options-row')
  || el.classList.contains('imp-tasks-approval-actions');

function isInteractiveDescendant(target: Element | null, boundary: Element): boolean {
  for (let cur = target; cur && cur !== boundary; cur = cur.parentElement) {
    const tag = cur.tagName.toUpperCase(), role = cur.getAttribute('role');
    if (INTERACTIVE_TAGS.has(tag) || tag === 'FORM' || role === 'button' || role === 'link' || isActionContainer(cur)) return true;
  }
  return false;
}

function isInteractiveElement(el: Element | null): boolean {
  if (!el) return false;
  if (INTERACTIVE_TAGS.has(el.tagName.toUpperCase())) return true;
  const role = el.getAttribute('role');
  return role === 'button' || role === 'link' || role === 'tab' || role === 'option' || role === 'menuitem';
}

function isPrefetchExcluded(el: Element): boolean {
  if (isInteractiveElement(el) || isActionContainer(el) || el.hasAttribute('aria-haspopup') || el.classList.contains('imp-tasks-triage-actions')) return true;
  const tag = el.tagName.toUpperCase(), role = el.getAttribute('role');
  return tag === 'FORM' || tag === 'IMP-MENU' || tag === 'IMP-POPOVER' || tag === 'IMP-CHIP'
    || role === 'menu' || role === 'menubar' || role === 'menuitemcheckbox' || role === 'menuitemradio';
}

const isTaskNavKey = (k: string): boolean => k.startsWith('task:') || k.startsWith('auto:');
const setTxt = (el: Element | undefined, v: string): void => {
  if (el && el.textContent !== v) el.textContent = v;
};
const setExp = (el: Element | null, open: boolean): void => {
  const w = open ? 'true' : 'false';
  if (el && el.getAttribute('aria-expanded') !== w) el.setAttribute('aria-expanded', w);
};

function resolveTaskPrefetchTarget(raw: EventTarget | null, root: HTMLElement): string {
  const parent = raw && typeof raw === 'object' && 'parentElement' in raw ? (raw as Node).parentElement : null;
  let cur: Element | null = raw instanceof Element ? raw : (parent instanceof Element ? parent : null);
  if (!cur || !root.contains(cur)) return '';
  for (; cur && cur !== root; cur = cur.parentElement) {
    const nk = cur.getAttribute('data-nav-key');
    if (nk) return isTaskNavKey(nk) ? (cur.getAttribute('data-task-id') ?? nk.slice(5)).trim() : '';
    if (!cur.classList.contains('imp-tasks-card-title-btn') && isPrefetchExcluded(cur)) return '';
  }
  return '';
}

function escAttr(v: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
}

function sortedSetKey(s: ReadonlySet<string> | ReadonlyMap<string, unknown>): string {
  if (s.size === 0) return '';
  if (s.size === 1) return s.keys().next().value ?? '';
  return [...s.keys()].sort().join('\x01');
}

function ensureBoardComponents(): void {
  ensureTasksComponents();
  defineFilterBox();
}

export function mountTasksBoard(
  root: HTMLElement,
  ctx: WidgetContext,
  host?: TasksBoardHost,
): TasksBoardHandle {
  ensureBoardComponents();
  const doc = root.ownerDocument;
  const ac = new AbortController();
  const sig = AbortSignal.any([ctx.signal, ac.signal]);
  const { client, outboxState, hasOb, hasDeltaFilter, minIntervalMs: boardMinIntervalMs, syncSig, getCache, getStoreId, getSourceView, isOffline, getViewer, getScope, updateTask, patchTaskApi: patchTask, toasts: boardToasts, warnOffline, readMutErr, settleMutErr, mkEl, act } = createTasksWidgetEnv(ctx, host, sig, doc);

  // Per-tab filter persistence backed strictly by `ctx.state.local('persisted', ...)` (zero raw Web Storage).
  const persistedFilters: Signal<JsonValue> = typeof ctx.state.local === 'function'
    ? ctx.state.local<JsonValue>('persisted', TAB_FILTERS_STORAGE_KEY, null)
    : signal<JsonValue>(null);
  const filterScopeKey = (): string => `${(getStoreId() || 'default').trim()}:${(getViewer() || 'anon').toLowerCase()}`;
  const loadTabFilter = (tab: TaskTab): SavedTabFilter => {
    const all = persistedFilters.peek();
    if (!isRecord(all)) return EMPTY_SAVED_FILTER;
    const bucket = all[filterScopeKey()];
    if (!isRecord(bucket)) return EMPTY_SAVED_FILTER;
    return readSavedFilter(bucket[tab]);
  };
  const saveTabFilter = (tab: TaskTab, next: SavedTabFilter): void => {
    const clean = hasActiveBoardFilter(next) ? next : EMPTY_SAVED_FILTER;
    if (isSameFilter(loadTabFilter(tab), clean)) return;
    const rawAll = persistedFilters.peek();
    const all: Record<string, JsonValue> = isRecord(rawAll) ? { ...(rawAll as Record<string, JsonValue>) } : {};
    const sk = filterScopeKey();
    const rawBucket = all[sk];
    const bucket: Record<string, JsonValue> = isRecord(rawBucket) ? { ...(rawBucket as Record<string, JsonValue>) } : {};
    if (clean === EMPTY_SAVED_FILTER) {
      delete bucket[tab];
    } else {
      bucket[tab] = { scope: clean.scope, status: clean.status, filter: clean.filter, q: clean.q } as JsonObject;
    }
    if (Object.keys(bucket).length === 0) delete all[sk];
    else all[sk] = bucket;
    persistedFilters.value = Object.keys(all).length === 0 ? null : all;
  };
  const filterOfRoute = (r: TasksBoardRouteParams): SavedTabFilter => ({
    scope: r.scope,
    status: r.status,
    filter: r.filter,
    q: r.q,
  });

  const initRawParams = ctx.params.peek();
  let route = parseTasksBoardParams(initRawParams);
  let fetchedSummary: TasksSummarySnapshot | null = null;
  let fetchedSummaryRaw: JsonValue | undefined;
  let fetchedSummaryEtag: string | null = null;
  let userPickedTab = false;
  const getEffectiveSummary = (): TasksSummarySnapshot | null =>
    host?.getSummary?.() ?? host?.summarySignal?.peek() ?? fetchedSummary;
  const getExplicitDefaultTabSetting = (): string | null => {
    const raw = host?.getSetting?.('plugins.tasks.default_tab');
    if (raw === undefined || raw === null) return null;
    const s = String(raw).trim();
    return s.length > 0 ? s : null;
  };
  const getEffectiveDefaultTab = (s: TasksSummarySnapshot | null): string | null => {
    const explicit = getExplicitDefaultTabSetting();
    if (explicit !== null) return normalizeDefaultTabSetting(explicit);
    return s?.defaultTab ?? null;
  };

  const initSyncSnap = syncSig?.peek() ?? null;
  const initCache = getCache();
  const initScope = getScope(initSyncSnap?.storeId, initCache);
  if (getEffectiveSummary() === null && !isTasksSyncAuthRequired(initSyncSnap)) {
    const peekSum = peekTasksPage(client, initCache, tasksSummaryCacheKey(initScope.storeId), initScope);
    const parsedSum = peekSum ? parseTasksSummaryPayload(peekSum.raw) : null;
    if (parsedSum && peekSum) {
      fetchedSummary = parsedSum;
      fetchedSummaryRaw = peekSum.raw;
      fetchedSummaryEtag = peekSum.etag;
    }
  }
  const initSummary = getEffectiveSummary();
  const initExplicitSetting = getExplicitDefaultTabSetting();
  const initHasBoardFilter = hasActiveBoardFilter(route);
  let tabLatched = Boolean(route.tab || route.focus || initHasBoardFilter || initExplicitSetting !== null || initSummary !== null);
  let latchedTab: TaskTab = resolveInitialTasksTab(route.tab, getEffectiveDefaultTab(initSummary), initSummary, route.focus);
  let lastExplicitParamTab: TaskTab | '' = route.tab;

  // Restore saved per-tab filter on bare initial entry (explicit deep-link params always win).
  let pendingInitPatch: Partial<Record<keyof TasksBoardRouteParams, string>> | null = null;
  if (route.needsTabRedirect) {
    pendingInitPatch = { tab: route.tab || 'global' };
  }
  if (!initHasBoardFilter && !route.tab && !route.focus && !route.task) {
    const saved = loadTabFilter(latchedTab);
    if (hasActiveBoardFilter(saved)) {
      route = { ...route, ...saved };
      pendingInitPatch = {
        ...(pendingInitPatch ?? {}),
        ...(saved.scope ? { scope: saved.scope } : {}),
        ...(saved.status ? { status: saved.status } : {}),
        ...(saved.filter ? { filter: saved.filter } : {}),
        ...(saved.q ? { q: saved.q } : {}),
      };
    }
  } else if (initHasBoardFilter) {
    saveTabFilter(latchedTab, filterOfRoute(route));
  }

  let baseTasks: readonly TaskRow[] = [];
  let baseProposals: readonly TaskProposal[] = [];
  let baseTriageItems: readonly TaskTriageItem[] = [];
  let baseInboxItems: readonly TaskInboxItem[] = [];
  let basePendingApprovals: readonly TaskPendingApproval[] = [];
  let tasks: readonly TaskRow[] = [];
  let proposals: readonly TaskProposal[] = [];
  let pendingById: ReadonlyMap<string, PendingStatus> = new Map();
  let triageItems: readonly TaskTriageItem[] = [];
  let inboxItems: readonly TaskInboxItem[] = [];
  let pendingApprovals: readonly TaskPendingApproval[] = [];
  const inFlightApprovalIds = new Map<string, number>();
  const resolvedApprovalGen = new Map<string, number>();
  let approvalMutationGen = 0;
  interface CachedApprovalCard {
    readonly key: readonly unknown[];
    readonly el: HTMLElement;
    readonly ageEl: HTMLElement | null;
  }
  let approvalCardCache = new Map<string, CachedApprovalCard>();
  let nextApprovalCardCache = new Map<string, CachedApprovalCard>();
  let listMergeTrain: MergeTrainSummary | null = null;
  let listDefaultDeferMs: number | null = null;
  let listNudgeEnabled = true;
  const nudgeAtById = new Map<string, number>();
  let nudgeTimer: ReturnType<typeof setTimeout> | null = null;
  let serverWorkstreams: readonly WorkstreamView[] | undefined;
  let serverCompletedWsCount: number | undefined;
  let totalTasks: number | null = null;
  let nextCursorTs: number | null = null;
  let nextCursorId: string | null = null;
  let loading = true;
  let hasLoadedData = false;
  let loadedModeKey = '';
  let loadedPageKey = '';
  let loadedPageRaw: JsonValue | undefined;
  let loadedPageEtag: string | null = null;
  let loadedTerminal = false;
  let offlineUncached = false;
  let olderOfflineUncached = false;

  let doneTasks: readonly TaskRow[] = [];
  let doneNextCursorTs: number | null = null;
  let doneNextCursorId: string | null = null;
  let doneLoading = false;
  let doneLoaded = false;
  let doneReqAc: AbortController | null = null;

  interface InFlightBoardAction {
    readonly action: string;
    readonly token: number;
  }
  const inFlightBoardActions = new Map<string, InFlightBoardAction>();
  let boardActionSeq = 0;
  let storeGen = 0;
  let taskMutationGen = 0;
  const localTaskPatches = new Map<string, { readonly gen: number; readonly clientGen: number; readonly row: TaskRow }>();
  const pendingTaskPatches = new Map<string, { readonly token: number; readonly patch: (cur: TaskRow) => TaskRow }>();
  const hiddenTriage = new Map<string, OptimisticHideEntry>();
  const hiddenProposals = new Map<string, OptimisticHideEntry>();
  const hiddenInbox = new Map<string, OptimisticHideEntry>();
  const decidePanelBuilders = new WeakMap<HTMLElement, () => HTMLElement>();
  let lastEpoch = tasksMutationEpoch.peek();
  let errorMsg: string | null = null;
  let dataRev: TasksBoardRevision | null = null;
  let dataSig = '';
  let lastBodyKey = '';
  let lastViewKey = '';
  let lastBannerKey = '';
  let lastShortcuts: readonly TaskFilterShortcut[] | null = null;
  let lastBodySummaryTuple: readonly unknown[] | null = null;
  let bodySummaryRev = 0;
  let lastSyncedQ = '';
  let deferredRender = false;
  let achievedOpen = false;
  let lastDone30m = 0;
  let lastDone24h = 0;
  const collapsedStages = new Set<GlobalStageId>();
  let todoExpandedOverride: boolean | null = null;
  let autoHandlingExpanded = false;
  const expandedBatches = new Set<string>();
  const expandedWorkstreams = new Set<string>();
  const expandedTriageIds = new Set<string>();
  const inFlightTriageTokens = new Map<string, number>();
  const openDecideKeys = new Set<string>();
  const replyDrafts = new Map<string, string>();

  let cursorKey: string | null = null;
  let pendingDeepLinkTask: string | null = route.task || null;
  let pendingDeepLinkFocus: string | null = route.focus || null;
  let lastLocalOpenedTask: string | null = null;
  let flushingDeepLink = false;
  let preserveScrollOnNextRender = false;
  let lastKnownScrollTop = 0;
  let drawerReturnScrollTop: number | null = null;
  let drawerReturnKey: string | null = null;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;
  let reqAc: AbortController | null = null;
  let reqPromise: Promise<void> | null = null;
  let reqScopeKey: string | null = null;
  let reqSeq = -1;
  let boardDeltaGen = 0;
  let reqMutGen = -1;
  const reloadQ = createReloadQueue();
  const cancelActiveLoad = (): void => {
    reloadQ.clear();
    const prev = reqAc;
    if (prev) { reqAc = null; reqPromise = null; reqScopeKey = null; prev.abort(); }
  };
  const syncTracker = createTasksSyncTracker(initSyncSnap);
  let lastScopeKey = initScope.key;
  const reloadT = createReloadTimer(doc, sig, 160, boardMinIntervalMs, true, () => true, () => { void load(false, { trailing: true }); });
  const notifyOwnMutation = (): void => {
    lastEpoch = tasksMutationEpoch.peek() + 1;
    bumpTasksMutationEpoch(host);
  };
  let inlineDrawerHandle: TasksDetailHandle | null = null;
  let inlineDrawerTaskId = '';
  let currentProfileCtx: TaskProfileContext = {};
  let currentProfileSig = '';
  let currentPrincipals = new Map<string, ResolvedTaskPrincipals>();
  let principalsRev = 0;
  let currentOverlayBlockerSig = '';
  let currentTaskIndex: ReadonlyMap<string, TaskRow> = new Map();
  let lastProfileCacheKey = '';
  let overlayGen = 0;
  let cachedNeedsYou: NeedsYouBuckets | null = null;
  let cachedNeedsYouKey = '';
  let visibleNeedsYouTaskIds: string[] = [];
  let boardInitialized = false;
  const ageMap = new Map<HTMLElement, number>();
  const syncAge = (el: HTMLElement | null, ts: number): void => {
    if (!el || ts <= 0) return;
    const next = formatRelativeAge(ts);
    if (el.textContent !== next) el.textContent = next;
    ageMap.set(el, ts);
  };
  const mkAge = (parent: HTMLElement, ts: number, cls = 'imp-tasks-age'): HTMLElement | null => {
    if (ts <= 0) return null;
    const e = mkEl('span', cls, formatRelativeAge(ts));
    ageMap.set(e, ts);
    parent.append(e);
    return e;
  };
  interface CachedBoardCard {
    readonly key: readonly unknown[];
    readonly el: HTMLElement;
    readonly subEl: HTMLElement | null;
    readonly blockerEl: HTMLElement | null;
    readonly ageEl: HTMLElement | null;
  }
  let cardCache = new Map<string, CachedBoardCard>();
  let nextCardCache = new Map<string, CachedBoardCard>();
  const elCardCacheId = new WeakMap<HTMLElement, string>();
  const elApprovalCacheId = new WeakMap<HTMLElement, string>();
  const saveCardCache = (id: string, entry: CachedBoardCard): void => {
    elCardCacheId.set(entry.el, id);
    nextCardCache.set(id, entry);
  };
  const saveApprovalCache = (id: string, entry: CachedApprovalCard): void => {
    elApprovalCacheId.set(entry.el, id);
    nextApprovalCardCache.set(id, entry);
  };
  let shellCache = new Map<string, HTMLElement>();
  let nextShellCache = new Map<string, HTMLElement>();
  const elShellCacheId = new WeakMap<HTMLElement, string>();
  const reuseShell = <K extends keyof HTMLElementTagNameMap>(
    key: string,
    tag: K,
    init: (el: HTMLElementTagNameMap[K]) => void,
  ): HTMLElementTagNameMap[K] => {
    const prev = shellCache.get(key) as HTMLElementTagNameMap[K] | undefined;
    if (prev) {
      nextShellCache.set(key, prev);
      return prev;
    }
    const el = doc.createElement(tag);
    init(el);
    elShellCacheId.set(el, key);
    nextShellCache.set(key, el);
    return el;
  };
  type NavVirtPath = readonly (readonly [string, string])[];
  interface BoardNavEntry {
    readonly key: string;
    readonly path?: NavVirtPath;
    readonly inDone?: boolean;
  }
  let navEntries: BoardNavEntry[] = [];
  let navByKey = new Map<string, BoardNavEntry>();
  const pushNav = (key: string, path?: NavVirtPath, inDone?: boolean): void => {
    const entry: BoardNavEntry = {
      key,
      ...(path && path.length > 0 ? { path } : {}),
      ...(inDone ? { inDone: true } : {}),
    };
    navEntries.push(entry);
    if (!navByKey.has(key)) navByKey.set(key, entry);
  };
  let inBodyRender = false;

  const getMergeTrain = (): MergeTrainSummary | null => listMergeTrain ?? getEffectiveSummary()?.mergeTrain ?? null;
  const getDeferMs = (): number => {
    const v = listDefaultDeferMs ?? getEffectiveSummary()?.defaultDeferMs ?? DEFAULT_TASK_DEFER_MS;
    return Number.isFinite(v) && v >= 60_000 ? v : DEFAULT_TASK_DEFER_MS;
  };
  const fetchModeKey = (tab: TaskTab, r: TasksBoardRouteParams): string => {
    if (tab === 'pipeline') {
      return `pipeline:${normalizePipelineWindow(r.window)}:${r.scope}`;
    }
    if (tab === 'explore') {
      const comp = parseTaskFilterTokens(r.filter).completed ? '1' : '0';
      const arch = wantsArchived(r.status, r.q) ? '1' : '0';
      const foc = r.focus && !isBatchFocus(r.focus) ? r.focus : '';
      return `explore:${comp}:${arch}:${foc}`;
    }
    return `global:${needsTerminalTaskFetch(r.status, r.q, r.filter) ? '1' : '0'}`;
  };

  const mdOpts: TaskMarkdownOptions = {
    onOpenProfile: (target) => navigateTaskProfile(ctx, host, target),
    getProfileContext: () => currentProfileCtx,
    getViewerHandle: getViewer,
    signal: sig,
  };

  const rawOverlayState = (host?.state && (host.state.node || host.state.edges || host.state.query))
    ? host.state
    : (ctx.state as unknown as { readonly node?: unknown; readonly edges?: unknown; readonly query?: unknown } | undefined);
  const hasStoreOverlay = Boolean(rawOverlayState?.node || rawOverlayState?.edges);
  const hasPassiveStoreOverlay = hasStoreOverlay && !rawOverlayState?.query;
  const storeReader = createTaskStoreOverlayReader(ctx, host, sig, () => {
    overlayGen += 1;
    if (tasks.length === 0 && doneTasks.length === 0) return;
    renderAll();
  });

  const principalsOf = (t: TaskRow): ResolvedTaskPrincipals =>
    currentPrincipals.get(t.id) ?? resolveTaskPrincipals(t, storeReader.readOverlay(t.id));

  const currentFilterState = (): TaskFilterState => ({
    tab: latchedTab,
    scope: route.scope,
    status: route.status,
    filter: route.filter,
    q: route.q,
  });

  const win = doc.defaultView;
  const inTasksSig = signal(isTasksViewParam(initRawParams));
  const hasFilterSig = signal(hasActiveTaskViewFilter(currentFilterState()));
  const hasTaskSig = signal(Boolean(route.task));
  const activeTabSig = signal<TaskTab>(latchedTab);
  const searchVersion = signal(0);
  const isMobileSig = signal(Boolean(win && win.innerWidth < MOBILE_TASK_BP_PX));
  const syncMobileFlag = (): void => {
    if (!win) return;
    const m = win.innerWidth < MOBILE_TASK_BP_PX;
    if (isMobileSig.peek() !== m) isMobileSig.value = m;
  };
  if (win) {
    win.addEventListener('resize', () => {
      if (!inTasksSig.peek()) return;
      syncMobileFlag();
    }, { signal: sig });
  }

  const shell = mkEl('div', 'imp-tasks-shell');
  shell.setAttribute('data-view', 'tasks');
  if (!inTasksSig.peek()) shell.dataset['paneHidden'] = 'true';
  root.replaceChildren(shell);

  const mainCol = mkEl('div', 'imp-tasks-main');

  // Filter bar: hidden backing state in workbench.shell (page-scoped omnibox owns the UI); inline when standalone.
  const filterBar = mkEl('div', 'imp-tasks-filter-bar');
  filterBar.hidden = true;

  const soloTabs = mkEl('div', 'imp-tasks-solo-tabs');
  soloTabs.setAttribute('role', 'tablist');
  soloTabs.setAttribute('aria-label', 'Tasks views');
  const soloTabBtns: Record<TaskTab, HTMLButtonElement> = {
    global: doc.createElement('button'),
    explore: doc.createElement('button'),
    pipeline: doc.createElement('button'),
  };
  for (const [id, label, keyHint] of [['global', 'Global', '1'], ['explore', 'Explore', '2'], ['pipeline', 'Pipeline', '3']] as const) {
    const btn = soloTabBtns[id];
    btn.type = 'button';
    btn.className = 'imp-tasks-solo-tab';
    btn.setAttribute('role', 'tab');
    btn.dataset['tabId'] = id;
    const lbl = mkEl('span', '', label);
    const kbd = mkEl('kbd', 'imp-tasks-kbd', keyHint);
    btn.append(lbl, kbd);
    btn.addEventListener('click', () => setTab(id), { signal: sig });
    soloTabs.append(btn);
  }

  const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
  filterBox.id = `imp-tasks-filter-${++tasksFilterSeq}`;
  filterBox.className = 'imp-tasks-filter';
  filterBox.size = 'sm';
  filterBox.placeholder = 'Filter tasks, reason:, area:, owner:';
  filterBox.setAttribute('aria-label', 'Filter tasks');

  const newBtn = createBtnEl(doc, '+ New Task', {
    variant: 'primary',
    className: 'imp-tasks-new-btn',
    onClick: () => openCreateDialog(),
  });
  filterBar.append(soloTabs, filterBox, newBtn);

  const topbar = createTasksTopbarSync({
    wrap: shell,
    bar: filterBar,
    addBtn: newBtn,
    soloTabs,
    filterBox,
    signal: sig,
    isActive: () => hasFilterSig.peek() || filterBox.value.trim().length > 0,
    onAdd: () => openCreateDialog(),
    onTabChange: (tab) => setTab(tab),
  });

  const cancelSearchDebounce = (): void => {
    if (searchDebounce) {
      clearTimeout(searchDebounce);
      searchDebounce = null;
    }
  };
  const scheduleSearchUpdate = (nextQ: string): void => {
    cancelSearchDebounce();
    if (nextQ === '') {
      if (route.q !== '') applyFilterState({ ...currentFilterState(), q: '' }, { replace: true });
      return;
    }
    searchDebounce = setTimeout(() => {
      searchDebounce = null;
      if (route.q !== nextQ) applyFilterState({ ...currentFilterState(), q: nextQ }, { replace: true });
    }, 150);
  };
  filterBox.addEventListener('imp-input', (ev) => {
    const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
    scheduleSearchUpdate(typeof d?.value === 'string' ? d.value : filterBox.value);
  }, { signal: sig });
  filterBox.addEventListener('imp-toggle', (ev) => {
    const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
    if (!d?.id) return;
    const pendingQ = searchDebounce !== null ? filterBox.value : route.q;
    cancelSearchDebounce();
    applyFilterState(applyTaskFilterShortcutToggle({ ...currentFilterState(), q: pendingQ }, d.id, Boolean(d.active)), { replace: true });
  }, { signal: sig });
  filterBox.addEventListener('imp-clear', () => clearAllFilters(false), { signal: sig });

  // Persistent Explore facet <imp-select> controls (zero native select elements, survive SSE updates).
  const makeFacetSelect = (label: string, facet: string, placeholder: string, onChange: (val: string) => void): ImpSelect => {
    const sel = doc.createElement('imp-select') as ImpSelect;
    sel.className = 'imp-tasks-select';
    sel.size = 'sm';
    sel.placeholder = placeholder;
    sel.dataset['facet'] = facet;
    sel.setAttribute('aria-label', label);
    sel.addEventListener('imp-change', () => onChange(String(sel.value ?? '').trim()), { signal: sig });
    return sel;
  };
  const areaSel = makeFacetSelect('Area / Plugin', 'area', 'All areas', (val) => {
    if (val === route.scope) return;
    applyFilterState({ ...currentFilterState(), scope: val }, { replace: true });
  });
  const reasonSel = makeFacetSelect('Attention Reason', 'reason', 'All reasons', (val) => {
    const ft = parseTaskFilterTokens(route.filter);
    const r = val.startsWith('reason:') ? normalizeAttentionReason(val.slice(7)) : null;
    const nextFilter = serializeTaskFilterTokens({ ...ft, needsYou: val === 'needs_you', reasons: r ? [r] : [] });
    if (nextFilter === route.filter) return;
    applyFilterState({ ...currentFilterState(), filter: nextFilter }, { replace: true });
  });
  const ownerSel = makeFacetSelect('Owner / Role', 'owner', 'All owners / roles', (val) => {
    const ft = parseTaskFilterTokens(route.filter);
    const owner = val.startsWith('owner:') ? val.slice(6) : '';
    const role = val.startsWith('role:') ? val.slice(5) : '';
    const nextFilter = serializeTaskFilterTokens({ ...ft, owner, role });
    if (nextFilter === route.filter) return;
    applyFilterState({ ...currentFilterState(), filter: nextFilter }, { replace: true });
  });
  const completedToggleBtn = mkEl('button', 'imp-tasks-toggle-btn');
  completedToggleBtn.dataset['action'] = 'toggle-completed';
  completedToggleBtn.addEventListener('click', () => {
    const ft = parseTaskFilterTokens(route.filter);
    applyFilterState(
      { ...currentFilterState(), filter: serializeTaskFilterTokens({ ...ft, completed: !ft.completed }) },
      { replace: true },
    );
  }, { signal: sig });

  const scrollEl = mkEl('div', 'imp-tasks-scroll', undefined, 'scroll');
  scrollEl.addEventListener('scroll', () => {
    const ch = scrollEl.clientHeight;
    if ((inTasksSig.peek() && (typeof ch !== 'number' || ch > 0)) || (!route.task && typeof ch !== 'number')) {
      lastKnownScrollTop = scrollEl.scrollTop ?? 0;
    }
    prefetcher.cancelDwell('pointer');
    prefetcher.deferIdle();
  }, { passive: true, signal: sig });
  const bannerBox = mkEl('div', 'imp-tasks-banner');
  const contentEl = mkEl('div', 'imp-tasks-content');
  scrollEl.append(bannerBox, contentEl);
  mainCol.append(filterBar, scrollEl);

  const headerHandlers = new WeakMap<HTMLElement, () => void>();
  const virtHost = createTasksVirtualHost({
    scroller: scrollEl,
    signal: sig,
    isActive: () => inTasksSig.peek(),
    onMount: (el) => {
      flushTaskMarkdown(el);
      if (inBodyRender) return;
      syncSelectionIn(el);
    },
    onUnmount: (el) => {
      if (inBodyRender) {
        if (!el.parentElement) {
          for (const age of el.querySelectorAll<HTMLElement>('.imp-tasks-age')) ageMap.delete(age);
        }
        return;
      }
      const evictEl = (node: HTMLElement): void => {
        const tid = node.dataset['taskId'];
        if (tid) {
          prefetcher.cancelDwell('pointer', tid);
          if (cursorKey !== `task:${tid}`) prefetcher.cancelDwell('focus', tid);
        }
        const cid = elCardCacheId.get(node);
        if (cid && cardCache.get(cid)?.el === node) cardCache.delete(cid);
        const aid = elApprovalCacheId.get(node);
        if (aid && approvalCardCache.get(aid)?.el === node) approvalCardCache.delete(aid);
        const sid = elShellCacheId.get(node);
        if (sid && shellCache.get(sid) === node) shellCache.delete(sid);
      };
      evictEl(el);
      for (const ch of el.querySelectorAll<HTMLElement>('[data-nav-key]')) evictEl(ch);
      for (const age of el.querySelectorAll<HTMLElement>('.imp-tasks-age')) ageMap.delete(age);
    },
    onReveal: () => {
      flushPendingDeepLink();
      scheduleIdlePrefetch();
    },
  });
  const pinNavKey = (key: string | null): void => {
    const path = key ? navByKey.get(key)?.path : undefined;
    if (path && path.length > 0) {
      const last = path[path.length - 1]!;
      virtHost.setPinned(last[0], last[1]);
    } else {
      virtHost.setPinned(null, null);
    }
  };
  const isPrimaryBoardLoading = (): boolean => loading || reqAc !== null || reloadQ.isPending();
  const isPrefetchBusy = (): boolean =>
    isPrimaryBoardLoading()
    || doneLoading
    || inFlightBoardActions.size > 0
    || inFlightTriageTokens.size > 0
    || inFlightApprovalIds.size > 0;
  const prefetcher = createTasksDetailPrefetcher({
    client, signal: sig, ...(host?.signal ? { hostSignal: host.signal } : {}),
    doc, el: shell, sync: syncSig, getCache,
    getScope: (cache, storeId) => getScope(storeId, cache),
    getActiveTaskId: () => route.task,
    getRowMeta: (id) => {
      const row = currentTaskIndex.get(id);
      return row ? { version: row.version, patchedAtGen: localTaskPatches.get(id)?.clientGen ?? 0 } : null;
    },
    canFetchTask: (id) => !pendingTaskPatches.has(id) && !hasUnackedTaskCreate(peekTasksOutbox(outboxState), id),
    isPrimaryLoading: isPrimaryBoardLoading,
    isBusy: isPrefetchBusy,
    isDisabled: () => !inTasksSig.peek() || host?.getSetting?.('plugins.tasks.enabled') === false,
  });
  const yieldNav = (keep = route.task): void => prefetcher.yieldToNavigation(keep ? { keepKey: keep } : undefined);
  function scheduleIdlePrefetch(): void {
    if (sig.aborted || !boardInitialized || !hasLoadedData || !inTasksSig.peek() || latchedTab !== 'global') {
      prefetcher.scheduleIdle([]);
    } else if (isPrefetchBusy()) {
      prefetcher.deferIdle();
    } else {
      prefetcher.scheduleIdle(visibleNeedsYouTaskIds);
    }
  }
  const passiveLo = { passive: true, signal: sig };
  const pfIdOf = (t: EventTarget | null | undefined): string => resolveTaskPrefetchTarget(t ?? null, contentEl);
  const cancelLeave = (ev: Event, src: 'pointer' | 'focus'): EventTarget | null => {
    const rel = (ev as { relatedTarget?: EventTarget | null }).relatedTarget ?? null;
    const id = pfIdOf(ev.target);
    if (id && pfIdOf(rel) !== id) prefetcher.cancelDwell(src, id);
    return rel;
  };
  contentEl.addEventListener('pointerover', (ev) => {
    if ((ev as Partial<PointerEvent>).pointerType !== 'touch') prefetcher.dwell(pfIdOf(ev.target), 'pointer');
  }, passiveLo);
  contentEl.addEventListener('pointerout', (ev) => { cancelLeave(ev, 'pointer'); }, passiveLo);
  contentEl.addEventListener('pointerleave', () => prefetcher.cancelDwell('pointer'), passiveLo);
  contentEl.addEventListener('pointerdown', (ev) => {
    const pe = ev as Partial<PointerEvent>;
    if (pe.isPrimary === false || (pe.button !== undefined && pe.button !== 0) || pe.metaKey || pe.ctrlKey || pe.shiftKey || pe.altKey) return;
    const id = pfIdOf(ev.target);
    if (id) prefetcher.prefetchNow(id); else prefetcher.cancelDwell('pointer');
  }, passiveLo);
  contentEl.addEventListener('focusin', (ev) => {
    prefetcher.dwell(pfIdOf(ev.target), 'focus');
    if (!virtHost.hasSections()) return;
    const t = ev.target instanceof HTMLElement ? ev.target : null;
    const nav = t?.closest?.('[data-nav-key]') as HTMLElement | null | undefined;
    pinNavKey(nav?.dataset['navKey'] ?? null);
  }, passiveLo);
  contentEl.addEventListener('focusout', (ev) => {
    const rel = cancelLeave(ev, 'focus');
    if (!virtHost.hasSections()) return;
    if (rel instanceof HTMLElement && contentEl.contains(rel)) return;
    virtHost.setPinned(null, null);
  }, passiveLo);
  contentEl.addEventListener('toggle', (ev) => {
    if (!virtHost.hasSections()) return;
    const t = ev.target instanceof HTMLElement ? ev.target : null;
    if (t && !t.classList.contains('imp-tasks-achieved')) virtHost.remeasure();
  }, { capture: true, signal: sig });

  const inlineDrawerHost = mkEl('aside', 'imp-tasks-inline-drawer');
  inlineDrawerHost.hidden = true;

  // Create-task dialog
  const createDlg = doc.createElement('imp-dialog') as ImpDialog;
  createDlg.title = 'New Task';
  createDlg.size = 'md';
  const createForm = mkEl('form', 'imp-tasks-create-form');
  const makeField = (label: string, inputEl: HTMLElement): HTMLElement => {
    const isSelect = inputEl.tagName === 'IMP-SELECT';
    const wrap = doc.createElement(isSelect ? 'div' : 'label');
    wrap.className = 'imp-tasks-field';
    const lbl = mkEl('span', 'imp-tasks-field-label', label);
    if (isSelect) {
      inputEl.setAttribute('aria-label', label);
      lbl.addEventListener('click', () => inputEl.focus(), { signal: sig });
    }
    wrap.append(lbl, inputEl);
    return wrap;
  };
  const mkTextInput = (placeholder: string, required = false): HTMLInputElement => {
    const el = mkEl('input', 'imp-tasks-input');
    el.type = 'text';
    el.placeholder = placeholder;
    if (required) el.required = true;
    return el;
  };
  const titleInput = mkTextInput('Task title…', true);
  const summaryInput = mkEl('textarea', 'imp-tasks-textarea');
  summaryInput.rows = 3;
  summaryInput.placeholder = 'Optional summary or acceptance context…';
  const prioInput = doc.createElement('imp-select') as ImpSelect;
  prioInput.className = 'imp-tasks-select';
  prioInput.size = 'sm';
  prioInput.placeholder = 'P2';
  prioInput.options = TASK_PRIORITY_OPTIONS;
  prioInput.value = '2';
  const areaInput = mkTextInput('e.g. ui, store, tasks');
  const parentInput = mkTextInput('Optional parent task ID');
  const dependsInput = mkTextInput('Optional comma-separated prerequisite IDs');
  createForm.noValidate = true;

  const createError = mkEl('div', 'imp-tasks-inline-error');
  createError.setAttribute('role', 'alert');
  createError.hidden = true;
  let creating = false;
  const setCreateError = (msg: string): void => {
    createError.textContent = msg;
    createError.hidden = msg.length === 0;
  };
  const createActions = mkEl('div', 'imp-tasks-dialog-actions');
  const cancelCreateBtn = createBtnEl(doc, 'Cancel', {
    variant: 'ghost',
    onClick: () => { if (!creating) createDlg.close('programmatic'); },
  });
  const submitCreateBtn = createBtnEl(doc, 'Create Task', {
    variant: 'primary',
    onClick: () => createForm.requestSubmit(),
  });
  createActions.append(cancelCreateBtn, submitCreateBtn);
  const setCreateBusy = (next: boolean): void => {
    creating = next;
    createDlg.loading = next;
    createDlg.dismissible = !next;
    submitCreateBtn.loading = next;
    submitCreateBtn.disabled = next;
    cancelCreateBtn.disabled = next;
  };
  createForm.append(
    makeField('Title', titleInput),
    makeField('Summary', summaryInput),
    makeField('Priority', prioInput),
    makeField('Area tag', areaInput),
    makeField('Parent ID', parentInput),
    makeField('Depends on', dependsInput),
    createError,
    createActions,
  );
  titleInput.addEventListener('input', () => {
    if (!createError.hidden && titleInput.value.trim()) setCreateError('');
  }, { signal: sig });
  const onCreateInputKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Enter' && !isImeComposing(ev) && !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
      ev.preventDefault();
      createForm.requestSubmit();
    }
  };
  for (const inp of [titleInput, areaInput, parentInput, dependsInput]) {
    inp.addEventListener('keydown', onCreateInputKeyDown, { signal: sig });
  }
  createForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (creating || sig.aborted) return;
    const title = titleInput.value.trim();
    if (!title) {
      setCreateError('Please enter a task title.');
      titleInput.focus();
      return;
    }
    setCreateError('');
    setCreateBusy(true);
    void (async () => {
      let createdId = '';
      try {
        const summaryVal = summaryInput.value.replace(/\r\n?/g, '\n').trim();
        const areaVal = areaInput.value.trim().replace(/^area:/i, '').trim();
        const deps = dependsInput.value.split(',').map((s) => s.trim()).filter(Boolean);
        const rawPrioStr = String(prioInput.value ?? '').trim();
        const rawPrio = rawPrioStr === '' ? NaN : Number(rawPrioStr);
        const priority = Number.isInteger(rawPrio) && rawPrio >= 0 && rawPrio <= 4 ? rawPrio : 2;
        const parentVal = parentInput.value.trim();
        const storeId = getStoreId();
        const res = await submitTaskCreate({
          client,
          outbox: outboxState,
          input: {
            title,
            priority,
            ...(summaryVal ? { summary: summaryVal } : {}),
            ...(areaVal ? { tags: [`area:${areaVal}`] } : {}),
            ...(parentVal ? { parent_id: parentVal } : {}),
            ...(deps.length > 0 ? { depends_on: deps } : {}),
          },
          ...(storeId !== undefined ? { storeId } : {}),
          signal: sig,
        });
        if (sig.aborted) return;
        createdId = res.taskId ?? '';
        createDlg.close('programmatic');
      } catch (err: unknown) {
        if (err instanceof TaskApiError && err.status === 401) {
          clearTasksMemoryCache(client, 'auth', getCache());
        }
        if (!sig.aborted) setCreateError(err instanceof Error ? err.message : String(err));
        return;
      } finally {
        setCreateBusy(false);
      }
      notifyOwnMutation();
      await load(false, { trailing: true, bypassEtag: true });
      if (!sig.aborted && createdId) openTaskDrawer(createdId, `task:${createdId}`);
    })();
  }, { signal: sig });
  createDlg.append(createForm);
  shell.append(mainCol, inlineDrawerHost, createDlg);

  function openCreateDialog(prefillParentId?: string): void {
    if (creating || sig.aborted) return;
    titleInput.value = '';
    summaryInput.value = '';
    prioInput.value = '2';
    const sc = route.scope.trim();
    areaInput.value = sc.startsWith('area:') ? sc.slice(5) : (sc && !sc.includes(':') ? sc : '');
    const foc = route.focus;
    const validParentFocus = foc && !isBatchFocus(foc) && !foc.startsWith('thread:') && !foc.startsWith('chain:') && !foc.startsWith('standalone') ? foc : '';
    parentInput.value = prefillParentId ?? validParentFocus;
    dependsInput.value = '';
    setCreateError('');
    setCreateBusy(false);
    createDlg.show();
    titleInput.focus({ preventScroll: true });
  }

  function navigateRoute(args: Record<string, unknown>, replace = false): void {
    if (host?.navigate) {
      host.navigate(args, { replace });
    } else {
      void ctx.dispatch('workbench.navigate', { ...args, ...(replace ? { replace: true } : {}) });
    }
  }

  function navigatePatch(patch: Partial<Record<keyof TasksBoardRouteParams, string>>, replace = false): void {
    navigateRoute({ view: 'tasks', ...patch }, replace);
  }

  function snapshotDrawerOrigin(key: string | null): void {
    const curTop = scrollEl.scrollTop ?? 0;
    const isVisible = (scrollEl.clientHeight ?? 0) > 0;
    if (isVisible || curTop > 0) lastKnownScrollTop = curTop;
    if (!route.task || drawerReturnScrollTop === null) {
      drawerReturnScrollTop = isVisible || curTop > 0 ? curTop : lastKnownScrollTop;
    }
    if (key) {
      drawerReturnKey = key;
      cursorKey = key;
    }
  }

  function lookupBoardSeedRow(taskId: string): {
    readonly row: TaskRow;
    readonly byId: ReadonlyMap<string, TaskRow>;
    readonly patchedAtGen: number;
  } | null {
    const row = baseTasks.find((t) => t.id === taskId) ?? doneTasks.find((t) => t.id === taskId);
    if (!row) return null;
    const byId = buildTaskIndex(doneTasks.length > 0 ? [...baseTasks, ...doneTasks] : baseTasks);
    const patchedAtGen = localTaskPatches.get(taskId)?.clientGen ?? 0;
    return { row, byId, patchedAtGen };
  }

  function openTaskDrawer(taskId: string, triggerKey?: string): void {
    prefetcher.yieldToNavigation({ keepKey: taskId });
    const seed = lookupBoardSeedRow(taskId);
    if (seed) {
      seedTaskDetailFromRow(client, getScope(), seed.row, seed.byId, seed.patchedAtGen);
    }
    lastLocalOpenedTask = taskId;
    pendingDeepLinkTask = null;
    snapshotDrawerOrigin(triggerKey ?? cursorKey ?? `task:${taskId}`);
    navigatePatch({ task: taskId });
  }

  function closeTaskDrawer(): void {
    if (!route.task) return;
    navigatePatch({ task: '' });
  }

  function restoreAfterDrawerClose(): void {
    const savedTop = drawerReturnScrollTop;
    const savedKey = drawerReturnKey;
    drawerReturnScrollTop = null;
    drawerReturnKey = null;
    if (savedKey) cursorKey = savedKey;
    const apply = (): void => {
      if (sig.aborted || route.task) return;
      if (savedTop !== null && scrollEl.scrollTop !== savedTop) {
        scrollEl.scrollTop = savedTop;
      }
      if (virtHost.hasSections()) {
        if (savedTop !== null) virtHost.noteScrollTop(savedTop);
        virtHost.sync(false);
      }
      if (savedKey) {
        let el = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(savedKey)}"]`);
        if (!el && virtHost.hasSections() && !virtHost.isHidden()) {
          el = scrollToNavKey(savedKey, 'nearest');
        }
        syncSelectionAndCursor();
        if (el && !isTaskNodeHidden(el, contentEl)) {
          el.focus({ preventScroll: true });
        }
      }
    };
    apply();
    if (typeof win?.requestAnimationFrame === 'function') {
      win.requestAnimationFrame(() => apply());
    }
  }

  function applyFilterState(
    next: TaskFilterState,
    opts: { readonly replace?: boolean; readonly collapse?: boolean; readonly clearFocus?: boolean } = {},
  ): void {
    const prevMode = fetchModeKey(latchedTab, route);
    const prevTab = latchedTab;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = {};
    if (next.tab !== prevTab) {
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
      lastExplicitParamTab = next.tab;
      patch.tab = next.tab;
    }
    if (next.scope !== route.scope) patch.scope = next.scope;
    if (next.status !== route.status) patch.status = next.status || 'all';
    if (next.filter !== route.filter) patch.filter = next.filter;
    if (next.q !== route.q) patch.q = next.q;
    if (opts.clearFocus && route.focus) patch.focus = '';
    route = {
      ...route,
      ...(patch.tab !== undefined ? { tab: next.tab } : {}),
      ...(patch.focus !== undefined ? { focus: '' } : {}),
      scope: next.scope,
      status: next.status,
      filter: next.filter,
      q: next.q,
    };
    saveTabFilter(next.tab, { scope: next.scope, status: next.status, filter: next.filter, q: next.q });
    const nextMode = fetchModeKey(latchedTab, route);
    yieldNav();
    batch(() => {
      if (opts.collapse) topbar.reset();
      if (prevMode !== nextMode) void load(false);
      if (Object.keys(patch).length > 0) navigatePatch(patch, opts.replace ?? false);
      renderAll();
    });
  }

  function clearAllFilters(collapse: boolean): void {
    cancelSearchDebounce();
    lastSyncedQ = '';
    if (filterBox.value !== '') filterBox.value = '';
    saveTabFilter(latchedTab, EMPTY_SAVED_FILTER);
    applyFilterState(
      { tab: latchedTab, scope: '', status: '', filter: '', q: '' },
      { replace: true, collapse, clearFocus: isBatchFocus(route.focus) },
    );
  }

  function setTab(tab: TaskTab): void {
    if (tab === latchedTab && route.tab === tab) {
      userPickedTab = true;
      tabLatched = true;
      return;
    }
    cancelSearchDebounce();
    saveTabFilter(latchedTab, filterOfRoute(route));
    const saved = tab === latchedTab ? filterOfRoute(route) : loadTabFilter(tab);
    const prevMode = fetchModeKey(latchedTab, route);
    const dropFocus = Boolean(route.focus) && (
      (tab === 'global' && !isBatchFocus(route.focus))
      || (tab === 'explore' && isPipelineDrawerFocus(route.focus))
      || (tab === 'pipeline' && !isPipelineDrawerFocus(route.focus))
    );
    const dropPipelineParams = latchedTab === 'pipeline' && tab !== 'pipeline';
    userPickedTab = true;
    tabLatched = true;
    latchedTab = tab;
    lastExplicitParamTab = tab;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = { tab };
    if (saved.scope !== route.scope) patch.scope = saved.scope;
    if (saved.status !== route.status) patch.status = saved.status || 'all';
    if (saved.filter !== route.filter) patch.filter = saved.filter;
    if (saved.q !== route.q) patch.q = saved.q;
    if (dropFocus) patch.focus = '';
    if (dropPipelineParams) {
      if (route.stage) patch.stage = '';
      if (route.section) patch.section = '';
    }
    const { stage: _st, section: _sec, ...restRoute } = route;
    route = {
      ...(dropPipelineParams ? restRoute : route),
      tab,
      ...saved,
      ...(dropFocus ? { focus: '' } : {}),
    };
    if (filterBox.value !== route.q) {
      lastSyncedQ = route.q;
      filterBox.value = route.q;
    }
    cursorKey = null;
    virtHost.setPinned(null, null);
    if (dropFocus) pendingDeepLinkFocus = null;
    yieldNav();
    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      navigatePatch(patch);
      renderAll();
    });
  }

  function focusInExplore(focusId: string): void {
    saveTabFilter(latchedTab, filterOfRoute(route));
    const saved = latchedTab === 'explore' ? filterOfRoute(route) : loadTabFilter('explore');
    const prevMode = fetchModeKey(latchedTab, route);
    userPickedTab = true;
    tabLatched = true;
    latchedTab = 'explore';
    lastExplicitParamTab = 'explore';
    pendingDeepLinkFocus = focusId || null;
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = { tab: 'explore', focus: focusId };
    if (saved.scope !== route.scope) patch.scope = saved.scope;
    if (saved.status !== route.status) patch.status = saved.status || 'all';
    if (saved.filter !== route.filter) patch.filter = saved.filter;
    if (saved.q !== route.q) patch.q = saved.q;
    route = { ...route, tab: 'explore', focus: focusId, ...saved };
    yieldNav();
    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      navigatePatch(patch);
      renderAll();
    });
  }

  function syncInlineDrawer(): void {
    const wbShell = shell.closest('[data-widget="workbench.shell"]');
    const hasShellDetailSlot = Boolean(wbShell?.querySelector('[data-widget-slot="tasks.detail"]'));
    const useInline = Boolean(route.task)
      && (host?.forceInlineDetail === true || (!hasShellDetailSlot && !hasMountedDetailWidget()));
    if (!useInline) {
      if (inlineDrawerHandle) {
        inlineDrawerHandle.dispose();
        inlineDrawerHandle = null;
        inlineDrawerTaskId = '';
      }
      if (!inlineDrawerHost.hidden) inlineDrawerHost.hidden = true;
      return;
    }
    if (inlineDrawerHost.hidden) inlineDrawerHost.hidden = false;
    if (!inlineDrawerHandle) {
      inlineDrawerTaskId = route.task;
      inlineDrawerHandle = mountTasksDetail(inlineDrawerHost, ctx, host, {
        isStandaloneDrawer: true,
        onClose: closeTaskDrawer,
      });
    } else if (inlineDrawerTaskId !== route.task) {
      inlineDrawerTaskId = route.task;
      void inlineDrawerHandle.refresh();
    }
  }

  interface BoardOptimisticHandle {
    readonly commit: (res: unknown, queued: boolean) => void;
    readonly rollback: () => void;
  }

  interface BoardMutationOpts extends Partial<TaskMutMeta> {
    readonly closeDecide?: boolean;
    readonly clearDraft?: boolean;
    readonly desc?: string;
    readonly oneWay?: boolean;
    readonly onOptimistic?: (token: number) => BoardOptimisticHandle | null;
    readonly onSuccessLocal?: (res: unknown) => void;
  }

  function findNeedsYouCard(itemKey: string): HTMLElement | null {
    const ny = contentEl.querySelector<HTMLElement>('[data-part="needs-you"]');
    return (ny ?? contentEl).querySelector<HTMLElement>(`[data-nav-key="${escAttr(itemKey)}"]`);
  }

  const getNudgeUntil = (id: string, now = Date.now()): number | null => taskNudgeCooldownUntil(nudgeAtById.get(id), now);

  function syncCardBusy(card: HTMLElement, itemKey: string): void {
    const active = inFlightBoardActions.get(itemKey)?.action ?? null;
    const busy = active !== null;
    if (busy) {
      if (card.dataset['busy'] !== 'true') card.dataset['busy'] = 'true';
    } else if (card.dataset['busy'] !== undefined) {
      delete card.dataset['busy'];
    }
    const tid = card.dataset['taskId'];
    for (const btn of card.querySelectorAll<ImpButton>('imp-button[data-board-action]')) {
      const ba = btn.dataset['boardAction'];
      if (ba === NUDGE_ACTION) {
        if (btn.loading) btn.loading = false;
        syncNudgeBtn(btn, tid ? getNudgeUntil(tid) : null, busy);
        continue;
      }
      const isSelf = busy && ba === active;
      if (Boolean(btn.loading) !== isSelf) btn.loading = isSelf;
      const wantDisabled = busy && !isSelf;
      if (Boolean(btn.disabled) !== wantDisabled) btn.disabled = wantDisabled;
    }
    for (const inp of card.querySelectorAll<HTMLInputElement>('input[data-board-input]')) {
      if (inp.disabled !== busy) inp.disabled = busy;
    }
  }

  function syncCardBusyByKey(itemKey: string): void {
    for (const card of contentEl.querySelectorAll<HTMLElement>(`[data-nav-key="${escAttr(itemKey)}"]`)) {
      syncCardBusy(card, itemKey);
    }
  }

  function syncNudgeBtns(): void {
    const now = Date.now();
    for (const btn of contentEl.querySelectorAll<ImpButton>(`imp-button[data-action="${NUDGE_ACTION}"]`)) {
      const card = btn.closest<HTMLElement>('[data-task-id]');
      const tid = card?.dataset['taskId'];
      if (tid) syncNudgeBtn(btn, getNudgeUntil(tid, now), inFlightBoardActions.has(card.dataset['navKey'] ?? ''), now);
    }
  }

  function armNudgeTimer(): void {
    if (nudgeTimer) { clearTimeout(nudgeTimer); nudgeTimer = null; }
    if (nudgeAtById.size === 0 || sig.aborted) return;
    const now = Date.now();
    let next = Infinity;
    for (const at of nudgeAtById.values()) {
      const u = taskNudgeCooldownUntil(at, now);
      if (u !== null && u < next) next = u;
    }
    if (next < Infinity) {
      nudgeTimer = setTimeout(() => { nudgeTimer = null; if (!sig.aborted) { syncNudgeBtns(); armNudgeTimer(); } }, Math.max(50, next - now + 25));
    }
  }

  function syncCardDecidePanel(card: HTMLElement, itemKey: string): boolean {
    const actions = card.querySelector<HTMLElement>('.imp-tasks-card-actions');
    const build = actions ? decidePanelBuilders.get(actions) : undefined;
    if (!actions || !build) return false;
    const wantOpen = openDecideKeys.has(itemKey);
    const trigger = actions.querySelector<HTMLElement>('[data-action="decide"]');
    setExp(trigger, wantOpen);
    const existing = actions.querySelector<HTMLElement>('[data-part="decide-panel"]');
    if (wantOpen && !existing) {
      const panel = build();
      panel.dataset['part'] = 'decide-panel';
      actions.append(panel);
      syncCardBusy(card, itemKey);
    } else if (!wantOpen && existing) {
      const hadFocus = doc.activeElement instanceof HTMLElement && existing.contains(doc.activeElement);
      existing.remove();
      if (hadFocus && trigger) trigger.focus({ preventScroll: true });
    }
    return true;
  }

  function makeBoardActionBtn(
    itemKey: string,
    actionId: string,
    label: string,
    opts: Parameters<typeof createBtnEl>[2] = {},
  ): ImpButton {
    const active = inFlightBoardActions.get(itemKey)?.action ?? null;
    const isSelf = active !== null && active === actionId;
    const btn = createBtnEl(doc, label, {
      ...opts,
      action: opts.action ?? actionId,
      loading: isSelf,
      disabled: active !== null && !isSelf,
    });
    btn.dataset['boardAction'] = actionId;
    return btn;
  }

  function extractMutationVersion(res: unknown, fallback: number): number {
    if (!isRecord(res)) return fallback;
    const data = isRecord(res['data']) ? res['data'] : res;
    if (typeof data['node_version'] === 'number' && Number.isFinite(data['node_version'])) {
      return data['node_version'];
    }
    if (isRecord(data['task']) && typeof data['task']['version'] === 'number' && Number.isFinite(data['task']['version'])) {
      return data['task']['version'];
    }
    return fallback;
  }

  const reproject = (): void => { recomputeTasks(); renderAll(); };
  const reloadFresh = (): Promise<void> => load(false, { trailing: true, bypassEtag: true });
  const isLiveGen = (g: number): boolean => !sig.aborted && storeGen === g;
  const finishMut = (): Promise<void> => { notifyOwnMutation(); return reloadFresh(); };

  function applyLocalTaskPatch(taskId: string, patch: (cur: TaskRow) => TaskRow): void {
    const idx = baseTasks.findIndex((r) => r.id === taskId);
    if (idx < 0) return;
    const nextRow = patch(baseTasks[idx]!);
    taskMutationGen += 1;
    const clientGen = recordTasksLocalRowPatch(client, getScope(), nextRow);
    localTaskPatches.set(taskId, { gen: taskMutationGen, clientGen, row: nextRow });
    if (localTaskPatches.size > 128) {
      const oldest = localTaskPatches.keys().next().value;
      if (oldest !== undefined) localTaskPatches.delete(oldest);
    }
    baseTasks = baseTasks.map((r, i) => (i === idx ? nextRow : r));
    reproject();
  }

  function removalScopeFor(navKey: string): HTMLElement | null {
    const part = navKey.startsWith('auto:') ? 'auto-handling' : 'needs-you';
    return contentEl.querySelector<HTMLElement>(`[data-part="${part}"]`);
  }

  function captureRemovalFocus(navKey: string): string | null {
    const active = doc.activeElement;
    if (!(active instanceof HTMLElement)) return null;
    const scope = removalScopeFor(navKey);
    const card = scope?.querySelector<HTMLElement>(`[data-nav-key="${escAttr(navKey)}"]`) ?? null;
    if (!card || !card.contains(active) || isTaskNodeHidden(card, contentEl)) return null;
    const keys = getNavigableKeys();
    const idx = keys.indexOf(navKey);
    if (idx < 0) return null;
    return keys[idx + 1] ?? keys[idx - 1] ?? null;
  }

  function restoreRemovalFocus(removedKey: string, fallbackKey: string | null): void {
    if (!fallbackKey) return;
    const scope = removalScopeFor(removedKey);
    if (scope?.querySelector(`[data-nav-key="${escAttr(removedKey)}"]`)) return;
    let target = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(fallbackKey)}"]`);
    if (!target && virtHost.hasSections() && !virtHost.isHidden()) {
      target = scrollToNavKey(fallbackKey, 'nearest');
    }
    if (!target || isTaskNodeHidden(target, contentEl)) return;
    cursorKey = fallbackKey;
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    target.focus({ preventScroll: true });
  }

  function beginOptimisticTaskPatch(
    itemKey: string, taskId: string, token: number, patch: (cur: TaskRow, nextVersion: number) => TaskRow,
  ): BoardOptimisticHandle | null {
    if (!baseTasks.some((r) => r.id === taskId)) return null;
    const fb = captureRemovalFocus(itemKey);
    taskMutationGen += 1;
    // Keep baseTasks and L1 detail cache at the server version until the write commits.
    pendingTaskPatches.set(taskId, { token, patch: (cur) => patch(cur, cur.version) });
    prefetcher.cancelDwell(undefined, taskId);
    reproject();
    restoreRemovalFocus(itemKey, fb);
    const drop = (): boolean => pendingTaskPatches.get(taskId)?.token === token && pendingTaskPatches.delete(taskId);
    return {
      commit: (res, queued) => {
        if (!drop()) return;
        if (queued) reproject();
        else applyLocalTaskPatch(taskId, (cur) => patch(cur, extractMutationVersion(res, cur.version + 1)));
      },
      rollback: () => { if (drop()) reproject(); },
    };
  }

  function beginOptimisticHide(map: Map<string, OptimisticHideEntry>, itemKey: string, id: string, token: number): BoardOptimisticHandle {
    const fb = captureRemovalFocus(itemKey);
    setBoundedHide(map, id, { pending: true, gen: ++taskMutationGen, token });
    reproject();
    restoreRemovalFocus(itemKey, fb);
    const drop = (): boolean => map.get(id)?.token === token && map.delete(id);
    return {
      commit: (_res, queued) => {
        if (map.get(id)?.token !== token) return;
        if (queued) { map.delete(id); reproject(); return; }
        invalidateTasksClientEtags(client);
        setBoundedHide(map, id, { pending: false, gen: ++taskMutationGen, token });
      },
      rollback: () => { if (drop()) reproject(); },
    };
  }

  async function runBoardMutation(itemKey: string, actionId: string, fn: () => Promise<unknown>, opts: BoardMutationOpts = {}): Promise<void> {
    if (sig.aborted || inFlightBoardActions.has(itemKey)) return;
    if (opts.requireOnline && isOffline()) { warnOffline('complete this action', Boolean(opts.oneWay)); return; }
    const token = ++boardActionSeq, g = storeGen;
    inFlightBoardActions.set(itemKey, { action: actionId, token });
    prefetcher.deferIdle();
    errorMsg = null;
    const opt = opts.onOptimistic ? opts.onOptimistic(token) : null;
    if (!opt) { renderBanner(); syncCardBusyByKey(itemKey); }
    const wt = opts.pending ? boardToasts.open(opts.pending, opts.desc) : null;
    const clearOwn = (): boolean => {
      if (inFlightBoardActions.get(itemKey)?.token === token) inFlightBoardActions.delete(itemKey);
      return isLiveGen(g);
    };
    try {
      const res = await fn();
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      if (opts.clearDraft) replyDrafts.delete(itemKey);
      if (opts.closeDecide) openDecideKeys.delete(itemKey);
      const card = findNeedsYouCard(itemKey);
      if (card && opts.closeDecide) { syncCardDecidePanel(card, itemKey); virtHost.remeasure(); }
      syncCardBusyByKey(itemKey);
      const queued = isQueuedTaskRes(res);
      opt?.commit(res, queued);
      if (!queued) opts.onSuccessLocal?.(res);
      if (opts.done) {
        const cd = actionId === NUDGE_ACTION && readNudgeRes(res).cooldown;
        boardToasts.settle(wt, { title: cd ? 'Lead already nudged recently' : (queued ? `${opts.done} (queued)` : opts.done), ...(opts.desc ? { description: opts.desc } : {}), tone: cd ? 'neutral' : (opts.tone ?? 'ok'), durationMs: 3000 });
      } else boardToasts.dismiss(wt);
      await finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 404 && opt && actionId !== NUDGE_ACTION) {
        opt.commit(undefined, false);
        boardToasts.settle(wt, { title: 'Already resolved', description: info.safe, tone: 'neutral', durationMs: 3500 });
        void reloadFresh();
        return;
      }
      errorMsg = info.msg;
      if (opt) opt.rollback();
      else { syncCardBusyByKey(itemKey); renderBanner(); }
      settleMutErr(wt, info.status, info.safe, opts.errorTitle);
      if (info.status === 409) void reloadFresh();
      else scheduleIdlePrefetch();
    }
  }

  const runBoardNudge = (itemKey: string, taskId: string): void => {
    if (!listNudgeEnabled || getNudgeUntil(taskId) !== null) return;
    let at = Date.now();
    const m = act('nudge', taskId, { patch: (r, v = r.version) => ({ ...r, version: v, last_nudged_at_ms: at }) });
    void runBoardMutation(itemKey, NUDGE_ACTION, async () => {
      const res = await nudgeTask(client, taskId, getStoreId(), sig);
      at = readNudgeRes(res).at ?? at;
      return res;
    }, { ...m, onOptimistic: (tk) => beginOptimisticTaskPatch(itemKey, taskId, tk, m.patch!) });
  };
  const makeBoardNudgeBtn = (itemKey: string, taskId: string): ImpButton => {
    const b = createNudgeBtn(doc, () => runBoardNudge(itemKey, taskId));
    b.dataset['boardAction'] = NUDGE_ACTION;
    return b;
  };

  function markApprovalResolved(id: string): void {
    resolvedApprovalGen.set(id, ++approvalMutationGen);
    if (resolvedApprovalGen.size > 128) {
      const oldest = resolvedApprovalGen.keys().next().value;
      if (oldest !== undefined) resolvedApprovalGen.delete(oldest);
    }
  }

  function dismissApprovalLocal(id: string): void {
    const na = basePendingApprovals.filter((a) => a.id !== id);
    const ni = baseInboxItems.filter((ib) => ib.id !== id);
    if (na.length === basePendingApprovals.length && ni.length === baseInboxItems.length) return;
    basePendingApprovals = na; baseInboxItems = ni; reproject();
  }

  function emitSync(name: string, detail: Record<string, unknown>): void {
    if (sig.aborted || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    doc.dispatchEvent(new CustomEvent(name, { detail: { ...detail, storeId: (getStoreId() ?? 'default').trim() || 'default', source: 'tasks' } }));
  }
  const dispatchTriageSync = (kind: 'pending' | 'resolved' | 'rollback' | 'reopened', id: string, action?: 'accept' | 'reject' | 'defer'): void =>
    emitSync(TASKS_TRIAGE_SYNC_EVENT, { kind, id, ...(action ? { action } : {}) });

  async function respondToApproval(ap: TaskPendingApproval, decision: TaskApprovalDecision, cardNavKey?: string): Promise<void> {
    if (sig.aborted || inFlightApprovalIds.has(ap.id)) return;
    if (isOffline()) { warnOffline('respond to access requests', true); return; }
    const token = ++boardActionSeq, g = storeGen;
    const navKey = cardNavKey ?? (ap.task_id ? `task:${ap.task_id}` : `inbox:${ap.id}`);
    const fb = captureRemovalFocus(navKey);
    const fmtTitle = (item: TaskPendingApproval, pending: boolean): string => {
      const clean = escapeTaskApprovalText(taskApprovalSubject(item));
      const subj = clean.length > 64 ? `${clean.slice(0, 61)}\u2026` : clean;
      const ttl = formatTaskApprovalTtl(item.ttl_secs ?? ap.ttl_secs, isNetTaskApproval(item));
      const end = pending ? '\u2026' : '', allow = pending ? 'Allowing' : 'Allowed';
      return decision === 'deny' ? `${pending ? 'Denying' : 'Denied'} ${subj}${end}`
        : `${allow} ${subj} ${decision === 'allow_once' ? 'once' : `for ${ttl}`}${end}`;
    };
    inFlightApprovalIds.set(ap.id, token);
    errorMsg = null;
    reproject();
    restoreRemovalFocus(navKey, fb);
    const wt = boardToasts.open(fmtTitle(ap, true));
    const clearOwn = (): boolean => {
      if (inFlightApprovalIds.get(ap.id) === token) inFlightApprovalIds.delete(ap.id);
      return isLiveGen(g);
    };
    const settleResolved = (t: ToastOptions): void => {
      markApprovalResolved(ap.id);
      invalidateTasksClientEtags(client);
      dismissApprovalLocal(ap.id);
      boardToasts.settle(wt, t);
      emitSync(TASKS_TOOL_ACCESS_SYNC_EVENT, { kind: 'resolved', id: ap.id });
      void finishMut();
    };
    try {
      const raw = await postTaskJson(client, 'POST', `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ap.id)}/respond`, { decision }, getStoreId(), sig);
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      const resolved = parseTaskPendingApproval(isRecord(raw) ? raw['item'] : null) ?? ap;
      settleResolved({ title: fmtTitle(resolved, false), tone: decision === 'deny' ? 'neutral' : 'ok', durationMs: 3000 });
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 409 || info.status === 404) { settleResolved({ title: 'Already resolved', tone: 'neutral', durationMs: 2500 }); return; }
      if (resolvedApprovalGen.has(ap.id)) { boardToasts.dismiss(wt); reproject(); return; }
      const retryable = isRetryableTaskStatus(info.status);
      errorMsg = info.safe;
      reproject();
      boardToasts.settle(wt, {
        title: retryable ? 'Could not send approval' : 'Approval rejected',
        description: info.safe, tone: 'danger', durationMs: 5000,
        ...(retryable ? { action: { label: 'Retry', onAction: () => { if (storeGen === g) return respondToApproval(basePendingApprovals.find((a) => a.id === ap.id) ?? ap, decision, cardNavKey); return undefined; } } } : {}),
      });
    }
  }

  function makeStateCard(title: string, description: string, action?: HTMLElement): HTMLElement {
    const card = doc.createElement('imp-state-card') as ImpStateCard;
    card.className = 'imp-tasks-empty-state';
    card.kind = 'empty';
    card.title = title;
    card.description = description;
    if (action) card.append(action);
    return card;
  }

  function makeClearBtn(label = 'Clear filters'): HTMLElement {
    return createBtnEl(doc, label, { variant: 'secondary', onClick: () => clearAllFilters(true) });
  }

  function makeWorkstreamChip(rootId: string, rootTitle: string): HTMLElement {
    const btn = mkEl('button', 'imp-tasks-ws-chip');
    btn.dataset['workstreamRef'] = rootId;
    btn.textContent = normalizeTaskInlineMarkdown(rootTitle);
    btn.title = `Open ${rootTitle} in Explore`;
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      focusInExplore(rootId);
    });
    return btn;
  }

  function makePrereqChip(prereq: TaskPrereqEntry, prefix = 'depends on'): HTMLElement {
    if (!prereq.exists || prereq.deleted) {
      const stub = mkEl('span', 'imp-tasks-dep-stub', prereq.stub || (prereq.deleted ? `Deleted prereq (${prereq.id})` : `Prereq unavailable (${prereq.id})`));
      return stub;
    }
    return createBtnEl(doc, `${prefix} ${normalizeTaskInlineMarkdown(prereq.title || prereq.id)}`, {
      variant: 'outline',
      className: 'imp-tasks-dep-chip imp-tasks-md-btn',
      markdown: true,
      onClick: (ev) => {
        ev.stopPropagation();
        openTaskDrawer(prereq.id);
      },
    });
  }

  function renderBanner(): void {
    const summaryTruncated = Boolean(getEffectiveSummary()?.truncated);
    const hasCursor = nextCursorTs != null && nextCursorId != null;
    const isPartial = hasCursor || summaryTruncated || (totalTasks !== null && tasks.length < totalTasks);
    const hidePartial = !isPartial || (!hasLoadedData && loading) || (tasks.length === 0 && loading);
    const bannerKey = errorMsg
      ? `E:${errorMsg}`
      : hidePartial
        ? 'H'
        : `P:${tasks.length}:${totalTasks ?? ''}:${summaryTruncated ? 1 : 0}:${hasCursor ? 1 : 0}:${loading ? 1 : 0}:${olderOfflineUncached ? 1 : 0}`;
    if (bannerKey === lastBannerKey) return;
    lastBannerKey = bannerKey;
    bannerBox.replaceChildren();
    if (errorMsg) {
      bannerBox.className = 'imp-tasks-banner';
      bannerBox.hidden = false;
      const msg = mkEl('span', '', errorMsg);
      bannerBox.append(msg, createBtnEl(doc, 'Retry', { variant: 'ghost', onClick: () => void load(false) }));
      return;
    }
    if (hidePartial) {
      bannerBox.hidden = true;
      return;
    }
    bannerBox.className = 'imp-tasks-banner is-info';
    bannerBox.hidden = false;
    const msg = doc.createElement('span');
    const totalSuffix = totalTasks !== null ? ` of ${totalTasks}` : '';
    const truncNote = summaryTruncated ? ' (summary truncated at 500+)' : '';
    msg.textContent = `Showing ${tasks.length}${totalSuffix} tasks${truncNote}`;
    bannerBox.append(msg);
    if (hasCursor) {
      if (olderOfflineUncached) {
        const note = mkEl('span', 'imp-tasks-stub', 'Older tasks unavailable offline');
        bannerBox.append(note);
      } else {
        bannerBox.append(createBtnEl(doc, 'Load more', { variant: 'outline', disabled: loading, onClick: () => void load(true) }));
      }
    }
  }

  function toggleDecidePanel(key: string): void {
    const opening = !openDecideKeys.has(key);
    if (opening) openDecideKeys.add(key);
    else openDecideKeys.delete(key);
    const card = findNeedsYouCard(key);
    if (!card || !syncCardDecidePanel(card, key)) {
      lastBodyKey = '';
      renderAll();
    } else {
      virtHost.remeasure();
    }
    if (opening) {
      const cur = card ?? findNeedsYouCard(key);
      cur?.querySelector<HTMLInputElement>('input')?.focus({ preventScroll: true });
    }
  }

  function makeInlineReplyForm(
    draftKey: string,
    placeholder: string,
    submitLabel: string,
    onSubmit: (val: string) => void,
  ): HTMLFormElement {
    const form = mkEl('form', 'imp-tasks-reply-form');
    const inp = doc.createElement('input');
    inp.type = 'text';
    inp.className = 'imp-tasks-input';
    inp.dataset['boardInput'] = 'true';
    inp.placeholder = placeholder;
    inp.setAttribute('aria-label', placeholder);
    inp.value = replyDrafts.get(draftKey) ?? '';
    inp.disabled = inFlightBoardActions.has(draftKey);
    inp.addEventListener('input', () => replyDrafts.set(draftKey, inp.value));
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      if (inFlightBoardActions.has(draftKey)) return;
      const val = inp.value.trim();
      if (!val) return;
      replyDrafts.set(draftKey, val);
      onSubmit(val);
    });
    form.append(inp, makeBoardActionBtn(draftKey, 'reply', submitLabel, { variant: 'primary', onClick: () => form.requestSubmit() }));
    return form;
  }

  function resolveCardBlocker(
    t: TaskRow,
    fallbackPrereqs?: readonly TaskPrereqEntry[],
    viewer: string | undefined = getViewer(),
  ) {
    const allUnresolved = unresolvedPrereqsOf(t, currentTaskIndex);
    return resolveTaskBlocker(t, {
      unresolvedPrereqs: allUnresolved.length > 0 ? allUnresolved : (fallbackPrereqs ?? allUnresolved),
      byId: currentTaskIndex,
      viewerHandle: viewer,
      overlayBody: storeReader.readOverlay(t.id)?.body,
    });
  }

  function makeCardBlockerEl(blocker: NonNullable<ReturnType<typeof resolveTaskBlocker>>): HTMLElement {
    const el = mkEl('div', 'imp-tasks-card-blocker');
    el.setAttribute('data-category', blocker.category);
    el.setAttribute('data-tone', blockerTone(blocker.category));
    el.title = blocker.summary;
    setTaskInlineMarkdown(el, blocker.summary, mdOpts);
    return el;
  }

  function appendDepsRow(card: HTMLElement, prereqs: readonly TaskPrereqEntry[], prefix?: string): void {
    if (prereqs.length === 0) return;
    const depsRow = mkEl('div', 'imp-tasks-deps-row');
    depsRow.setAttribute('aria-label', formatBlockedByTasks(prereqs.length));
    for (const p of prereqs.slice(0, 3)) depsRow.append(makePrereqChip(p, prefix));
    card.append(depsRow);
  }

  function renderNeedsYouTaskCard(entry: NeedsYouTaskEntry | AutoHandlingEntry, viewer: string | undefined): HTMLElement {
    const ah = 'autoHandling' in entry ? entry.autoHandling : null;
    const ny = ah ? null : (entry as NeedsYouTaskEntry);
    const reason = ny?.reason ?? null;
    const att = ny?.attention ?? null;
    const stallKind = (ah ?? att)?.stall_kind;
    const t = entry.task;
    const pr = principalsOf(t);
    const actor = !ah && t.decision?.requested_by && !pr.worker && !pr.reviewer ? t.decision.requested_by : pr.primary;
    const deferMs = getDeferMs();
    const deferDur = formatTaskCompactDuration(deferMs);
    const deferLabel = `Defer ${deferDur}`;
    const overlayBody = storeReader.readOverlay(t.id)?.body;
    const stallDiag = ah
      ? resolveTaskAutoHandlingDiagnosis(t, ah, { deferMs, overlayBody })
      : reason === 'stalled'
        ? resolveTaskStallDiagnosis(t, att, { deferMs, overlayBody })
        : null;
    const blocker = resolveCardBlocker(t, entry.unresolvedPrereqs, viewer);
    const useBlockerPrompt = !ah && !stallDiag && t.status === 'blocked' && blocker !== null && !t.decision?.question;
    const showBlockerLine = !ah && !stallDiag && blocker !== null && !useBlockerPrompt;
    const askText = ah ? '' : useBlockerPrompt ? blocker.summary : (att?.ask ?? '');
    const askIsBlock = !useBlockerPrompt && hasTaskBlockMarkdown(askText);
    const decCard = reason === 'decision'
      ? resolveTaskDecisionCard({
        question: t.decision?.question,
        why_blocked: t.decision?.why_blocked,
        options: t.decision?.options,
        recommendation: t.decision?.recommendation,
        decider: t.decision?.decider,
        fallbackAsk: askText,
        fallbackWhyBlocked: t.blocked_reason || t.parked_reason || blocker?.summary,
      })
      : null;
    const showDecPacket = Boolean(decCard?.structured && !stallDiag);
    const cacheId = `${ah ? 'ah' : 'ny'}:${t.id}`;
    const attachedApprovals = ny?.pendingApprovals ?? [];
    const approvalOnly = attachedApprovals.length > 0
      && isApprovalOnlyAttention(att)
      && !t.decision
      && t.status !== 'needs_decision';
    const approvalBusy = attachedApprovals.map((a) => inFlightApprovalIds.has(a.id));
    const cardKey: readonly unknown[] = [
      ah?.kind ?? reason, t.version, t.title, t.status, t.priority, entry.parentTitle, entry.rootId, entry.rootTitle,
      attachedApprovals, approvalOnly, approvalBusy, approvalOnly ? askText : '',
      entry.unblocksCount, entry.primaryArea, actor, t.decision?.id, t.decision?.options, t.decision?.resume_status,
      showDecPacket ? decCard : null,
      reason === 'triage' ? t.tags : null, t.waiting_on, Boolean(entry.sinceMs > 0),
      t.review, t.change, entry.unresolvedPrereqs, askIsBlock, stallKind ?? '',
      blocker?.category ?? '', blocker?.label ?? '', useBlockerPrompt, showBlockerLine,
      stallDiag, deferLabel, listNudgeEnabled,
      viewer ?? '', currentProfileSig, pendingById.get(t.id) ?? '',
    ];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      if (cached.blockerEl && blocker) {
        if (cached.blockerEl.title !== blocker.summary) cached.blockerEl.title = blocker.summary;
        setTaskInlineMarkdown(cached.blockerEl, blocker.summary, mdOpts);
      }
      if (cached.subEl) {
        if (useBlockerPrompt && cached.subEl.title !== blocker.summary) cached.subEl.title = blocker.summary;
        setTaskRichMarkdown(cached.subEl, askText, mdOpts);
      }
      syncAge(cached.ageEl, entry.sinceMs);
      if (!ah) syncCardDecidePanel(cached.el, entry.key);
      syncCardBusy(cached.el, entry.key);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    if (approvalOnly) {
      const reused = reuseApprovalCard(cacheId, cardKey, entry.sinceMs);
      if (reused) return reused;
    }

    const card = mkEl('article', `imp-tasks-card ${ah ? 'imp-tasks-auto-card' : 'imp-tasks-attention-card'}`);
    card.dataset['taskId'] = t.id;
    if (ah) {
      card.dataset['autoHandling'] = ah.kind;
    } else {
      card.dataset['attentionReason'] = reason!;
      if (stallDiag) card.dataset['stallTone'] = stallDiag.tone;
    }
    card.dataset['navKey'] = entry.key;
    card.tabIndex = -1;
    card.addEventListener('click', (ev) => {
      if (isInteractiveDescendant(ev.target as Element | null, card)) return;
      openTaskDrawer(t.id, entry.key);
    });

    const top = mkEl('div', 'imp-tasks-card-top');
    const titleWrap = mkEl('div', 'imp-tasks-card-title-wrap');
    if (entry.parentTitle) {
      const crumb = mkEl('span', 'imp-tasks-card-parent');
      crumb.title = entry.parentTitle;
      setTaskInlineMarkdown(crumb, `${normalizeTaskInlineMarkdown(entry.parentTitle)} / `, mdOpts);
      titleWrap.append(crumb);
    }
    titleWrap.append(
      mkEl('span', 'imp-tasks-card-id', t.id),
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => openTaskDrawer(t.id, entry.key), mdOpts),
    );

    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(
      createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)),
      createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
    );
    const attOb = outboxStatusBadge(pendingById.get(t.id));
    if (attOb) meta.append(createBadgeEl(doc, attOb.label, attOb.tone, 'outline'));
    if (ah || stallDiag) {
      meta.append(ah
        ? createAutoHandlingBadge(doc, stallDiag?.badgeLabel ?? ah.label)
        : createBadgeEl(doc, stallDiag!.badgeLabel, stallDiag!.tone, 'soft'));
      if (blocker?.category === 'dependency') {
        meta.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
      }
    } else if (blocker && (t.status !== 'blocked' || blocker.label !== 'Blocked')) {
      meta.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
    }
    if (entry.unblocksCount > 0) {
      const blast = ah
        ? createBadgeEl(doc, formatUnblocksTasks(entry.unblocksCount), 'info', 'outline')
        : createBadgeEl(doc, `unblocks ${entry.unblocksCount} task${entry.unblocksCount === 1 ? '' : 's'}`, 'warn');
      blast.dataset['part'] = 'blast-radius';
      meta.append(blast);
    }
    if (reason === 'review') {
      const ref = t.change?.pending_change ?? t.change?.submitted_change;
      if (ref) {
        const ds = t.change?.diff_stat;
        meta.append(createBadgeEl(doc, ds ? `${ref} +${ds.additions}/-${ds.deletions}` : ref, 'accent', 'outline'));
      }
      if (t.review) meta.append(createBadgeEl(doc, `r${t.review.round}`, 'info', 'outline'));
    } else if (reason === 'triage') {
      const origTag = t.tags.find((tg) => tg.toLowerCase().startsWith('origin:'));
      meta.append(createBadgeEl(doc, origTag ? origTag.slice(7) : 'intake', 'info', 'outline'));
    }
    if (entry.primaryArea) meta.append(createBadgeEl(doc, entry.primaryArea, 'neutral', 'outline'));
    const actorInStallBox = Boolean(
      actor
      && stallDiag?.actor
      && stallDiag.actorStatusText
      && stripAgentPrincipal(actor).toLowerCase() === stripAgentPrincipal(stallDiag.actor).toLowerCase(),
    );
    if (actor && !actorInStallBox) meta.append(createTaskPrincipalBadge(doc, actor, mdOpts, 'info', 'outline'));
    const dupRootChip = Boolean(
      entry.parentTitle
      && entry.rootTitle
      && entry.rootTitle.trim() === entry.parentTitle.trim(),
    );
    if (entry.rootId && entry.rootTitle && !dupRootChip) {
      meta.append(makeWorkstreamChip(entry.rootId, entry.rootTitle));
    }
    const ageEl = mkAge(meta, entry.sinceMs);
    top.append(titleWrap, meta);
    card.append(top);

    let blockerEl: HTMLElement | null = null;
    if (showBlockerLine && blocker) {
      blockerEl = makeCardBlockerEl(blocker);
      card.append(blockerEl);
    }

    let subEl: HTMLElement | null = null;
    if (stallDiag) {
      card.append(renderTaskStallBox(doc, stallDiag, mdOpts));
    } else if (showDecPacket && decCard) {
      card.append(renderTaskDecisionPacket(doc, decCard, mdOpts));
    } else if (!ah) {
      subEl = mkEl('div', useBlockerPrompt
        ? 'imp-tasks-card-prompt is-clamped imp-tasks-card-blocker'
        : (askIsBlock ? 'imp-tasks-card-prompt' : 'imp-tasks-card-prompt is-clamped'));
      if (useBlockerPrompt) {
        subEl.setAttribute('data-category', blocker.category);
        subEl.setAttribute('data-tone', blockerTone(blocker.category));
        subEl.title = blocker.summary;
      }
      setTaskRichMarkdown(subEl, askText, mdOpts);
      if (!approvalOnly || askText !== att?.ask) card.append(subEl);
    }

    appendDepsRow(card, entry.unresolvedPrereqs);

    for (const ap of attachedApprovals) {
      card.append(renderApprovalBlock(ap, { attached: true, showTaskLink: false, navKey: entry.key }));
    }

    if (approvalOnly) {
      saveApprovalCache(cacheId, { key: cardKey, el: card, ageEl });
      return card;
    }

    const itemKey = entry.key;
    if (!ah || stallDiag) {
      const actions = mkEl('div', 'imp-tasks-card-actions');
      const row = mkEl('div', 'imp-tasks-options-row');
      const viewerWaits = viewerWaitTargetsOf(t, viewer);
      const rmWait = taskRmWait(viewerWaits);
      const clearStall = canClearTaskStall(t, stallKind);
      const runAct = (id: string, fn: () => Promise<unknown>, m: TaskMutMeta, extra?: BoardMutationOpts, optimistic = true): void => {
        const p = m.patch;
        void runBoardMutation(itemKey, id, fn, {
          ...m,
          ...(p ? (optimistic
            ? { onOptimistic: (tk) => beginOptimisticTaskPatch(itemKey, t.id, tk, p) }
            : { onSuccessLocal: (res) => applyLocalTaskPatch(t.id, (cur) => p(cur, extractMutationVersion(res, cur.version + 1))) }) : {}),
          ...extra,
        });
      };
      const runDefer = (): void => runAct('defer', () => deferTask(client, t, deferMs, getStoreId(), sig), act('defer', t.id, { ms: deferMs }), { closeDecide: !ah });

      if (stallDiag) {
        appendTaskStallActions(doc, row, stallDiag, {
          deferLabel, deferDuration: deferDur, disabled: false,
          onRetry: () => runAct('retry', () => updateTask(t.id, buildTaskRetryUpdate(t.version)), act('retry', t.id, { clear: clearStall }), { closeDecide: true }, clearStall),
          onUnblock: () => runAct('unblock', () => updateTask(t.id, buildTaskUnblockUpdate(t.version)), act('unblock', t.id, { clear: clearStall }), { closeDecide: true }, clearStall),
          onNudge: listNudgeEnabled ? () => runBoardNudge(itemKey, t.id) : undefined,
          onPark: () => runAct('park', () => patchTask(t, { status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] }), act('park', t.id, { clear: true }), { closeDecide: true }),
          onDefer: runDefer,
          onInspect: () => openTaskDrawer(t.id, itemKey),
        });
        for (const btn of row.querySelectorAll<ImpButton>('imp-button[data-action]')) {
          const a = btn.dataset['action'];
          if (a && a !== 'inspect') btn.dataset['boardAction'] = a;
        }
      } else {
        if (reason === 'decision') {
          const opts = decCard?.options ?? t.decision?.options ?? [];
          if (opts.length > 0) row.dataset['part'] = 'decision-options';
          for (const [optIdx, optText] of opts.entries()) {
            const isRec = decCard !== null && optIdx === decCard.recommendedIndex;
            const optBtn = makeBoardActionBtn(itemKey, `option:${optIdx}`, optText, {
              variant: decCard ? decisionOptionVariant(decCard, optIdx) : 'primary',
              className: 'imp-tasks-md-btn', markdown: true,
              ...(isRec ? { title: 'Recommended option' } : {}),
              onClick: () => { const sv = getSourceView(); runAct(`option:${optIdx}`, () => submitTaskDecisionOrUnblock(client, t, optText, getStoreId(), sig, outboxState, sv), act('decide', t.id, { waits: viewerWaits }), { closeDecide: true }); },
            });
            if (isRec) optBtn.dataset['recommended'] = 'true';
            row.append(optBtn);
          }
          row.append(makeBoardActionBtn(itemKey, 'decide', 'Reply', {
            variant: opts.length > 0 ? 'secondary' : 'primary', title: 'Write a decision reply', onClick: () => toggleDecidePanel(itemKey),
          }));
        } else if (reason === 'review') {
          row.append(
            makeBoardActionBtn(itemKey, 'approve', 'Approve', {
              variant: 'primary',
              onClick: () => runAct('approve', () => patchTask(t, { verdict: 'approve' }), act('approve', t.id, { waits: viewerWaits }), { closeDecide: true }),
            }),
            makeBoardActionBtn(itemKey, 'decide', 'Request changes', { variant: 'secondary', title: 'Request changes with a note', onClick: () => toggleDecidePanel(itemKey) }),
          );
        } else {
          row.append(
            makeBoardActionBtn(itemKey, 'accept', 'Accept', {
              variant: 'primary',
              onClick: () => runAct('accept', () => patchTask(t, { remove_tags: ['triage'], ...rmWait }), act('accept', t.id, { waits: viewerWaits })),
            }),
            makeBoardActionBtn(itemKey, 'reject', 'Reject', {
              variant: 'danger',
              onClick: () => runAct('reject', () => patchTask(t, { status: 'archived', resolution: 'wontfix', remove_tags: ['triage'], ...rmWait }), act('reject', t.id, { waits: viewerWaits })),
            }),
          );
        }
        if (t.status === 'blocked' && listNudgeEnabled) row.append(makeBoardNudgeBtn(itemKey, t.id));
        row.append(makeBoardActionBtn(itemKey, 'defer', deferLabel, { variant: 'ghost', title: `Snooze from Needs You for ${deferDur}`, onClick: runDefer }));
      }
      actions.append(row);

      const hasDecidePanel = !ah && !stallDiag && reason !== 'triage';
      if (hasDecidePanel) {
        decidePanelBuilders.set(actions, () => {
          const isRev = reason === 'review';
          return makeInlineReplyForm(
            itemKey,
            isRev ? 'Request changes note…' : 'Write decision reply…',
            isRev ? 'Request changes' : 'Send',
            (val) => {
              const sv = getSourceView();
              runAct('reply',
                () => isRev ? patchTask(t, { verdict: 'changes', reply: val, ...(sv ? { source_view: sv } : {}) }) : submitTaskDecisionOrUnblock(client, t, val, getStoreId(), sig, outboxState, sv),
                act(isRev ? 'changes' : 'reply', t.id, { waits: viewerWaits }),
                { closeDecide: true, clearDraft: true });
            },
          );
        });
      }
      card.append(actions);
      if (hasDecidePanel) syncCardDecidePanel(card, itemKey);
    }
    syncCardBusy(card, itemKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl, blockerEl, ageEl });
    return card;
  }

  function renderProposalCard(p: TaskProposal): HTMLElement {
    const propKey = `proposal:${p.id}`;
    const cacheId = `pr:${p.id}`;
    const cardKey: readonly unknown[] = [p, pendingById.get(p.id) ?? '', currentProfileSig];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, p.updated_at);
      syncCardBusy(cached.el, propKey);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    const card = mkEl('article', 'imp-tasks-card imp-tasks-proposal-card imp-tasks-attention-card');
    card.dataset['proposalId'] = p.id;
    card.dataset['attentionReason'] = 'triage';
    card.dataset['navKey'] = propKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-proposal-title');
    setTaskInlineMarkdown(title, p.title, mdOpts);
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, 'proposal', 'info'));
    if (p.area) meta.append(createBadgeEl(doc, p.area, 'neutral', 'outline'));
    if (p.rule) meta.append(createBadgeEl(doc, p.rule, 'neutral', 'outline'));
    const propOb = outboxStatusBadge(pendingById.get(p.id));
    if (propOb) meta.append(createBadgeEl(doc, propOb.label, propOb.tone, 'outline'));
    const ageEl = mkAge(meta, p.updated_at);
    top.append(title, meta);
    card.append(top);

    if (p.members.length > 0) {
      const chips = mkEl('div', 'imp-tasks-chip-row');
      for (const m of p.members) {
        if (m.exists) {
          chips.append(createBtnEl(doc, m.title || m.id, {
            variant: 'outline',
            className: 'imp-tasks-md-btn',
            markdown: true,
            onClick: () => openTaskDrawer(m.id, `proposal:${p.id}`),
          }));
        } else {
          const stub = mkEl('span', 'imp-tasks-stub', `Missing (${m.id})`);
          chips.append(stub);
        }
      }
      card.append(chips);
    }

    const propDesc = shortToastLabel(p.title);
    const row = mkEl('div', 'imp-tasks-options-row');
    for (const [a, lbl, variant, ing, ed] of [
      ['accept', 'Accept', 'primary', 'Accepting', 'accepted'],
      ['dismiss', 'Dismiss', 'secondary', 'Dismissing', 'dismissed'],
      ['defer', 'Defer', 'ghost', 'Deferring', 'deferred'],
    ] as const) {
      row.append(makeBoardActionBtn(propKey, a, lbl, {
        variant,
        onClick: () => void runBoardMutation(propKey, a,
          () => resolveTaskProposal(client, p.id, a, getStoreId(), undefined, sig, {
            expectedVersion: p.node_version, memberIds: p.member_ids, outbox: outboxState,
            ...(a === 'defer' ? { deferredUntilMs: Date.now() + getDeferMs() } : {}),
          }),
          {
            requireOnline: a === 'defer' || !hasOb,
            pending: `${ing} proposal\u2026`, done: `Proposal ${ed}`, errorTitle: `Could not ${a} proposal`,
            tone: a === 'accept' ? 'ok' : 'neutral', ...(propDesc ? { desc: propDesc } : {}),
            onOptimistic: (tk) => beginOptimisticHide(hiddenProposals, propKey, p.id, tk),
          }),
      }));
    }
    card.append(row);
    syncCardBusy(card, propKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function formatTriageLabel(raw: string): string {
    const clean = raw.trim().replace(/^health:/i, '');
    const lc = clean.toLowerCase();
    if (lc === 'health_finding') return 'Health check';
    if (lc === 'shift_left_ratchet') return 'Recurring defect';
    if (lc === 'pull_request') return 'Pull request';
    if (lc === 'change_list') return 'Inbound change';
    const words = clean.split(/[_-\s]+/).filter(Boolean);
    if (words.length === 0) return 'Intake';
    return words.map((w, i) => (i === 0 ? `${w.charAt(0).toUpperCase()}${w.slice(1)}` : w)).join(' ');
  }

  function escapeTriageMultiline(raw: string): string {
    return raw.split(/\r?\n/).map(escapeTaskApprovalText).join('\n');
  }

  function toggleTriageExpand(id: string, restoreToggleFocus = false): void {
    if (expandedTriageIds.has(id)) expandedTriageIds.delete(id);
    else expandedTriageIds.add(id);
    renderAll();
    if (restoreToggleFocus) {
      const card = contentEl.querySelector<HTMLElement>(`[data-triage-id="${escAttr(id)}"]`);
      card?.querySelector<HTMLElement>('[data-part="triage-toggle"]')?.focus({ preventScroll: true });
    }
  }

  async function undoTriage(tr: TaskTriageItem, actionPath: string, expectedRevision: string, g: number): Promise<void> {
    if (!isLiveGen(g)) return;
    if (isOffline()) { warnOffline('undo triage'); return; }
    const desc = shortToastLabel(tr.context?.headline || tr.title);
    const wt = boardToasts.open('Undoing\u2026', desc || undefined);
    try {
      await postTaskJson(client, 'POST', actionPath, { action: 'reopen', expected_revision: expectedRevision }, getStoreId(), sig);
      if (!isLiveGen(g)) { boardToasts.dismiss(wt); return; }
      if (hiddenTriage.delete(tr.id)) reproject();
      dispatchTriageSync('reopened', tr.id);
      invalidateTasksClientEtags(client);
      boardToasts.settle(wt, { title: 'Restored to triage', ...(desc ? { description: desc } : {}), tone: 'ok', durationMs: 3000 });
      void finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, () => isLiveGen(g));
      if (!info) return;
      errorMsg = info.safe;
      renderBanner();
      settleMutErr(wt, info.status, info.safe, 'Could not undo', 'Could not undo');
      if (info.status === 409) void reloadFresh();
    }
  }

  async function respondToTriage(tr: TaskTriageItem, actionPath: string, action: 'accept' | 'reject' | 'defer'): Promise<void> {
    if (sig.aborted || inFlightTriageTokens.has(tr.id)) return;
    if (isOffline()) { warnOffline('triage this item'); return; }
    const deferMs = getDeferMs(), deferLabel = formatTaskCompactDuration(deferMs);
    const token = ++boardActionSeq, g = storeGen;
    const desc = shortToastLabel(tr.context?.headline || tr.title);
    const isAcc = action === 'accept', isRej = action === 'reject';
    inFlightTriageTokens.set(tr.id, token);
    errorMsg = null;
    const hide = beginOptimisticHide(hiddenTriage, `triage:${tr.id}`, tr.id, token);
    dispatchTriageSync('pending', tr.id, action);
    const wt = boardToasts.open(isAcc ? 'Accepting \u2014 queuing task\u2026' : isRej ? 'Rejecting\u2026' : `Deferring for ${deferLabel}\u2026`, desc || undefined);
    const clearOwn = (): boolean => {
      if (inFlightTriageTokens.get(tr.id) === token) inFlightTriageTokens.delete(tr.id);
      return isLiveGen(g);
    };
    const commitHide = (): void => { expandedTriageIds.delete(tr.id); hide.commit(undefined, false); dispatchTriageSync('resolved', tr.id, action); };
    const dropHide = (): void => { if (hiddenTriage.get(tr.id)?.token === token) hiddenTriage.delete(tr.id); dispatchTriageSync('rollback', tr.id, action); };
    try {
      const res = await postTaskJson(client, 'POST', actionPath, {
        action,
        ...(tr.expected_revision ? { expected_revision: tr.expected_revision } : {}),
        ...(action === 'defer' ? { defer_until_ms: Date.now() + deferMs } : {}),
      }, getStoreId(), sig);
      if (!clearOwn()) { boardToasts.dismiss(wt); return; }
      commitHide();
      const reopenRev = extractTriageReopenRevision(res, actionPath);
      boardToasts.settle(wt, {
        title: isAcc ? 'Accepted \u2014 task queued' : isRej ? 'Rejected \u2014 closed' : `Deferred for ${deferLabel}`,
        ...(desc ? { description: desc } : {}),
        tone: isAcc ? 'ok' : 'neutral',
        durationMs: reopenRev ? 5000 : 3000,
        ...(reopenRev ? { undoLabel: 'Undo', undo: () => undoTriage(tr, actionPath, reopenRev, g) } : {}),
      });
      void finishMut();
    } catch (err: unknown) {
      const info = readMutErr(err, wt, clearOwn);
      if (!info) return;
      if (info.status === 409 || info.status === 404) {
        if (info.status === 404) {
          commitHide();
          boardToasts.settle(wt, { title: 'Already resolved', description: info.safe, tone: 'neutral', durationMs: 3500 });
        } else {
          dropHide(); recomputeTasks();
          settleMutErr(wt, 409, info.safe, undefined, 'Item changed \u2014 refreshing');
        }
        await finishMut();
        if (!isLiveGen(g)) return;
        errorMsg = info.safe;
        renderAll();
        return;
      }
      dropHide();
      errorMsg = info.safe;
      reproject();
      boardToasts.settle(wt, {
        title: `Could not ${action} item`, description: info.safe, tone: 'danger', durationMs: 5000,
        ...(isRetryableTaskStatus(info.status) ? { action: { label: 'Retry', onAction: () => { if (storeGen === g) void respondToTriage(baseTriageItems.find((it) => it.id === tr.id) ?? tr, actionPath, action); } } } : {}),
      });
    }
  }

  function makeTriageChipBtn(
    label: string,
    opts: { readonly title?: string; readonly variant?: 'task' | 'link' | 'more'; readonly onClick: () => void },
  ): HTMLButtonElement {
    const btn = mkEl('button', 'imp-tasks-triage-chip');
    if (opts.variant) btn.dataset['variant'] = opts.variant;
    if (opts.title) btn.title = opts.title;
    const pill = mkEl('span', 'imp-tasks-triage-chip-pill', label);
    btn.append(pill);
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      opts.onClick();
    });
    return btn;
  }

  function renderTriageCard(tr: TaskTriageItem): HTMLElement {
    const tc = tr.context ?? null;
    const navKey = `triage:${tr.id}`;
    const expanded = expandedTriageIds.has(tr.id);
    const busy = inFlightTriageTokens.has(tr.id);
    const deferLabel = formatTaskCompactDuration(getDeferMs());
    const cacheId = `tr:${tr.id}`;
    const cardKey: readonly unknown[] = [tr, expanded, busy, deferLabel, currentProfileSig];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, tr.updated_at);
      saveCardCache(cacheId, cached);
      return cached.el;
    }

    const setTriageText = (el: HTMLElement, text: string): void => {
      if (tr.trusted) setTaskInlineMarkdown(el, text, mdOpts);
      else el.textContent = escapeTaskApprovalText(text);
    };
    const isAutomated = tr.trusted && Boolean(tc?.automated);
    const kindLabel = escapeTaskApprovalText(tc?.kind_label || formatTriageLabel(tr.kind));
    const sourceLabel = escapeTaskApprovalText(tc?.source_label || formatTriageLabel(tr.source));
    const ruleLabel = tc?.rule_label ? escapeTaskApprovalText(tc.rule_label) : '';
    const ruleId = tc?.rule_id ? escapeTaskApprovalText(tc.rule_id) : '';
    const headline = tc?.headline || tr.title;
    const rawSummary = tc ? (tc.summary ?? '') : (tr.ask !== tr.title ? tr.ask : '');
    const summary = rawSummary && rawSummary.trim() !== headline.trim() ? rawSummary : '';
    const findings = tc?.findings ?? [];
    const findingCount = Math.max(tc?.finding_count ?? 0, findings.length);
    const relatedTasks = tr.trusted ? (tc?.related_tasks ?? []) : [];
    const relatedLinks = tc?.related_links ?? [];
    const fileScopes = tc?.file_scopes ?? [];
    const safeUrl = isSafeTriageHttpsUrl(tr.url) ? tr.url.trim() : null;
    const scopeLabel = tc?.scope_label
      ? escapeTaskApprovalText(tc.scope_label)
      : fileScopes.length > 0
        ? escapeTaskApprovalText(fileScopes.length === 1 ? fileScopes[0]! : `${fileScopes[0]!} + ${fileScopes.length - 1} more`)
        : tr.areas.length > 0
          ? escapeTaskApprovalText(tr.areas.slice(0, 2).join(', '))
          : '';
    const detailText = tc?.detail ?? (!tc && tr.ask !== tr.title ? tr.ask : null);
    const actionPath = tr.action_path && tr.action_path.startsWith('/api/') ? tr.action_path : null;
    const acceptHint = tc?.accept_hint || `Creates a P${tr.priority} task for this item.`;
    const rejectHint = tc?.reject_hint || 'Closes this item without creating a task.';
    const hasDetails = findings.length > 0
      || Boolean(detailText)
      || Boolean(tc?.recommendation)
      || Boolean(tc?.source_description)
      || relatedTasks.length > 0
      || fileScopes.length > 0
      || Boolean(ruleId)
      || Boolean(tc?.accept_hint)
      || Boolean(tc?.reject_hint);
    const detailsId = `imp-triage-det-${tr.id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;

    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card imp-tasks-triage-card');
    card.dataset['triageId'] = tr.id;
    card.dataset['attentionReason'] = 'triage';
    card.dataset['navKey'] = navKey;
    card.dataset['expanded'] = expanded ? 'true' : 'false';
    if (busy) card.dataset['busy'] = 'true';
    card.tabIndex = -1;
    if (hasDetails) {
      card.addEventListener('click', (ev) => {
        const target = ev.target as Element | null;
        if (isInteractiveDescendant(target, card)) return;
        if (target?.closest?.('[data-part="triage-details"]')) return;
        const sel = win?.getSelection?.();
        if (sel && !sel.isCollapsed && String(sel).trim().length > 0) return;
        toggleTriageExpand(tr.id, false);
      });
    }

    // 1. Badges + age row
    const metaRow = mkEl('div', 'imp-tasks-triage-meta-row');
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, kindLabel, 'info'));
    if (tc?.blocks_landing === true) {
      meta.append(createBadgeEl(doc, 'Blocks landing', 'danger', 'outline'));
    } else if (tc?.blocks_landing === false) {
      meta.append(createBadgeEl(doc, 'Non-blocking', 'neutral', 'outline'));
    }
    if (!tr.trusted) {
      meta.append(createBadgeEl(doc, 'Untrusted', 'warn', 'outline'));
    } else if (!isAutomated) {
      meta.append(createBadgeEl(doc, 'Trusted', 'ok', 'outline'));
    }
    meta.append(createBadgeEl(doc, `P${tr.priority}`, priorityTone(tr.priority), 'outline'));
    if (tc?.re_triage_reason === 'defer_expired') {
      meta.append(createBadgeEl(doc, 'Snooze ended', 'info', 'outline'));
    } else if (tc?.re_triage_reason === 'revision_changed') {
      meta.append(createBadgeEl(doc, 'Updated', 'warn', 'outline'));
    } else if (tc?.re_triage_reason) {
      meta.append(createBadgeEl(doc, escapeTaskApprovalText(formatTriageLabel(tc.re_triage_reason)), 'info', 'outline'));
    }
    const srcParts: string[] = [sourceLabel];
    if (ruleLabel && ruleLabel.toLowerCase() !== sourceLabel.toLowerCase()) srcParts.push(ruleLabel);
    if (ruleId && ruleId.length <= 14 && ruleId.toLowerCase() !== ruleLabel.toLowerCase()) srcParts.push(ruleId);
    if (!isAutomated && tr.author && tr.author.trim() !== tr.source.trim()) {
      srcParts.push(`by ${escapeTaskApprovalText(tr.author.trim())}`);
    }
    metaRow.append(meta, mkEl('span', 'imp-tasks-triage-text', srcParts.join(' \u00b7 '), 'triage-source'));
    const ageEl = mkAge(metaRow, tr.updated_at, 'imp-tasks-age imp-tasks-triage-age');
    card.append(metaRow);

    // 2. Headline + compact summary ("What is this?")
    const headWrap = mkEl('div', 'imp-tasks-triage-head');
    const title = mkEl('div', 'imp-tasks-triage-headline', undefined, 'triage-headline');
    setTriageText(title, headline);
    headWrap.append(title);
    if (summary) {
      const sumEl = mkEl('p', 'imp-tasks-triage-summary', undefined, 'triage-summary');
      setTriageText(sumEl, summary);
      headWrap.append(sumEl);
    }
    card.append(headWrap);

    // 3. Plain-English impact ("Why does this matter?") + optional caveat
    if (tc?.why_it_matters) {
      const why = mkEl('p', 'imp-tasks-triage-why', undefined, 'triage-why');
      const key = mkEl('span', 'imp-tasks-triage-key', 'Why it matters: ');
      const body = doc.createElement('span');
      setTriageText(body, tc.why_it_matters);
      why.append(key, body);
      card.append(why);
    }
    if (tc?.caveat) {
      const caveat = mkEl('p', 'imp-tasks-triage-caveat', undefined, 'triage-caveat');
      const key = mkEl('span', 'imp-tasks-triage-key', 'Note: ');
      const body = mkEl('span', '', escapeTaskApprovalText(tc.caveat));
      caveat.append(key, body);
      card.append(caveat);
    }

    // 4. Scope & clickable links ("What does this relate to?")
    const previewTasks = relatedTasks.filter((rt) => rt.exists).slice(0, 3);
    const hiddenTaskCount = relatedTasks.length - previewTasks.length;
    const hasChips = previewTasks.length > 0 || hiddenTaskCount > 0 || relatedLinks.length > 0 || Boolean(safeUrl);
    if (scopeLabel || hasChips) {
      const rel = mkEl('div', 'imp-tasks-triage-related', undefined, 'triage-related');
      const relLabel = mkEl('div', 'imp-tasks-triage-scope');
      const key = mkEl('span', 'imp-tasks-triage-key', scopeLabel ? 'Relates to: ' : 'Relates to');
      relLabel.append(key);
      if (scopeLabel) relLabel.append(doc.createTextNode(scopeLabel));
      rel.append(relLabel);

      if (hasChips) {
        const chips = mkEl('div', 'imp-tasks-triage-chips');
        for (const rt of previewTasks) {
          const safeId = escapeTaskApprovalText(rt.id);
          const safeTitle = rt.title ? `${safeId} \u00b7 ${escapeTaskApprovalText(rt.title)}` : safeId;
          const btn = makeTriageChipBtn(safeId, {
            variant: 'task',
            title: `Open ${safeTitle}`,
            onClick: () => openTaskDrawer(rt.id, navKey),
          });
          btn.dataset['taskLink'] = rt.id;
          chips.append(btn);
        }
        if (hiddenTaskCount > 0 && !expanded) {
          chips.append(makeTriageChipBtn(`+${hiddenTaskCount} more`, {
            variant: 'more',
            title: `Show all ${relatedTasks.length} related tasks`,
            onClick: () => toggleTriageExpand(tr.id, true),
          }));
        }
        for (const lk of relatedLinks) {
          const btn = makeTriageChipBtn(`${escapeTaskApprovalText(lk.label)} \u2192`, {
            variant: 'link',
            title: `Open ${escapeTaskApprovalText(lk.label)}`,
            onClick: () => navigateRoute({ ...lk.params, view: lk.view }),
          });
          btn.dataset['viewLink'] = lk.view;
          chips.append(btn);
        }
        if (safeUrl) {
          const link = mkEl('a', 'imp-tasks-ext-link imp-tasks-triage-chip');
          link.dataset['variant'] = 'link';
          link.setAttribute('href', safeUrl);
          link.setAttribute('target', '_blank');
          link.setAttribute('rel', 'noopener noreferrer');
          const pill = mkEl('span', 'imp-tasks-triage-chip-pill', 'Source \u2197');
          link.append(pill);
          chips.append(link);
        }
        rel.append(chips);
      }
      card.append(rel);
    }

    // 5. Inline expandable evidence & context drawer
    if (hasDetails) {
      const toggle = mkEl('button', 'imp-tasks-triage-toggle', undefined, 'triage-toggle');
      toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
      toggle.setAttribute('aria-controls', detailsId);
      const chev = mkEl('span', 'imp-tasks-triage-chev');
      chev.setAttribute('aria-hidden', 'true');
      chev.textContent = expanded ? '\u25be' : '\u25b8';
      const lbl = doc.createElement('span');
      lbl.textContent = expanded
        ? 'Hide details'
        : findingCount > 1
          ? `Details (${findingCount} findings)`
          : 'Details & evidence';
      toggle.append(chev, lbl);
      toggle.addEventListener('click', (ev) => {
        ev.stopPropagation();
        toggleTriageExpand(tr.id, true);
      });
      card.append(toggle);
    }

    if (hasDetails && expanded) {
      const det = doc.createElement('div');
      det.id = detailsId;
      det.className = 'imp-tasks-triage-details';
      det.dataset['part'] = 'triage-details';
      const addSection = (heading: string): HTMLElement => {
        const sec = mkEl('div', 'imp-tasks-triage-sec');
        const h = mkEl('div', 'imp-tasks-triage-sec-label', heading);
        sec.append(h);
        det.append(sec);
        return sec;
      };

      if (findings.length > 0) {
        const heading = findingCount > findings.length
          ? `Showing ${findings.length} of ${findingCount} findings`
          : `Findings (${findings.length})`;
        const sec = addSection(heading);
        const uniqueLocs = new Set(findings.map((f) => f.location ?? '').filter(Boolean));
        const showLoc = uniqueLocs.size > 1 || (uniqueLocs.size === 1 && fileScopes.length !== 1);
        const list = mkEl('ul', 'imp-tasks-triage-findings');
        for (const f of findings) {
          const li = mkEl('li', 'imp-tasks-triage-finding');
          const sEl = mkEl('div', 'imp-tasks-triage-finding-sum');
          setTriageText(sEl, f.summary);
          li.append(sEl);
          if (showLoc && f.location) {
            const loc = mkEl('div', 'imp-tasks-triage-finding-meta', escapeTaskApprovalText(f.location));
            li.append(loc);
          }
          if (f.detail) {
            const dEl = mkEl('div', 'imp-tasks-triage-finding-meta', escapeTriageMultiline(f.detail));
            li.append(dEl);
          }
          list.append(li);
        }
        sec.append(list);
      }

      if (detailText) {
        const sec = addSection(isAutomated ? 'Evidence' : 'Full description');
        if (tr.trusted && !isAutomated) {
          const prose = mkEl('div', 'imp-tasks-prose');
          setTaskRichMarkdown(prose, detailText, mdOpts);
          sec.append(prose);
        } else {
          const pre = mkEl('pre', 'imp-tasks-triage-evidence', escapeTriageMultiline(detailText));
          sec.append(pre);
        }
      }

      if (tc?.recommendation) {
        const sec = addSection('Suggested fix');
        const p = mkEl('p', 'imp-tasks-triage-text');
        setTriageText(p, tc.recommendation);
        sec.append(p);
      }

      if (relatedTasks.length > 0) {
        const sec = addSection(`Related tasks (${relatedTasks.length})`);
        const list = mkEl('div', 'imp-tasks-triage-task-list');
        for (const rt of relatedTasks) {
          const safeId = escapeTaskApprovalText(rt.id);
          if (!rt.exists) {
            const stub = mkEl('span', 'imp-tasks-stub', `Missing (${safeId})`);
            list.append(stub);
            continue;
          }
          const rowBtn = mkEl('button', 'imp-tasks-triage-task-row');
          rowBtn.dataset['taskLink'] = rt.id;
          const idEl = mkEl('span', 'imp-tasks-triage-task-id', safeId);
          const tEl = mkEl('span', 'imp-tasks-triage-task-title');
          if (rt.title) setTaskInlineMarkdown(tEl, rt.title, { allowLinks: false });
          else tEl.textContent = safeId;
          rowBtn.append(idEl, tEl);
          if (rt.status) {
            rowBtn.append(createBadgeEl(doc, statusLabel(rt.status), statusTone(rt.status), 'outline'));
          }
          rowBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            openTaskDrawer(rt.id, navKey);
          });
          list.append(rowBtn);
        }
        sec.append(list);
      }

      const facts: Array<readonly [string, string]> = [];
      if (ruleId) facts.push(['Rule', ruleId]);
      if (tc?.severity) facts.push(['Severity', escapeTaskApprovalText(tc.severity)]);
      if (tc?.occurrence) facts.push(['Occurrence', `#${tc.occurrence}`]);
      if (fileScopes.length > 0) facts.push(['Scope', fileScopes.map(escapeTaskApprovalText).join(', ')]);
      if (tr.updated_at > 0) facts.push(['First seen', formatRelativeAge(tr.updated_at)]);
      if (tc?.last_seen_at && tc.last_seen_at > tr.updated_at + 60_000) {
        facts.push(['Last checked', formatRelativeAge(tc.last_seen_at)]);
      }
      if (tc?.source_description || facts.length > 0) {
        const sec = addSection(isAutomated ? 'About this check' : 'Source & scope');
        if (tc?.source_description) {
          const p = mkEl('p', 'imp-tasks-triage-text', escapeTaskApprovalText(tc.source_description));
          sec.append(p);
        }
        if (facts.length > 0) {
          const dl = mkEl('dl', 'imp-tasks-triage-facts');
          for (const [k, v] of facts) {
            const dt = mkEl('dt', '', k);
            const dd = mkEl('dd', '', v);
            dl.append(dt, dd);
          }
          sec.append(dl);
        }
      }

      if (actionPath) {
        const sec = addSection('What each action does');
        const notes: Array<readonly [string, string]> = [
          ['Accept', escapeTaskApprovalText(acceptHint)],
          ['Reject', escapeTaskApprovalText(rejectHint)],
          [`Defer ${deferLabel}`, `Hides this card for ${deferLabel}, then brings it back if still open.`],
        ];
        for (const [k, v] of notes) {
          const p = mkEl('p', 'imp-tasks-triage-action-note');
          const ks = mkEl('span', 'imp-tasks-triage-key', `${k}: `);
          p.append(ks, doc.createTextNode(v));
          sec.append(p);
        }
      }

      card.append(det);
    }

    // 6. Per-card triage actions
    if (actionPath) {
      const row = mkEl('div', 'imp-tasks-options-row imp-tasks-triage-actions');
      for (const [a, lbl, variant, title] of [
        ['accept', 'Accept', 'primary', escapeTaskApprovalText(acceptHint)],
        ['reject', 'Reject', 'danger', escapeTaskApprovalText(rejectHint)],
        ['defer', `Defer ${deferLabel}`, 'ghost', `Snooze for ${deferLabel}`],
      ] as const) {
        row.append(createBtnEl(doc, lbl, { variant, disabled: busy, title, action: a, onClick: () => void respondToTriage(tr, actionPath, a) }));
      }
      card.append(row);
    }
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function renderApprovalBlock(
    ap: TaskPendingApproval,
    opts: { readonly attached: boolean; readonly showTaskLink: boolean; readonly navKey: string },
  ): HTMLElement {
    const isNet = isNetTaskApproval(ap);
    const busy = inFlightApprovalIds.has(ap.id);
    const box = mkEl('div', 'imp-tasks-approval');
    box.dataset['approvalId'] = ap.id;
    box.dataset['action'] = isNet ? 'net' : (ap.action ?? 'tool');
    box.dataset['attached'] = opts.attached ? 'true' : 'false';
    if (busy) box.dataset['busy'] = 'true';

    if (opts.attached) {
      const head = mkEl('div', 'imp-tasks-approval-head');
      const label = mkEl('span', 'imp-tasks-approval-label', isNet ? 'Network access' : 'Tool access');
      const agent = mkEl('span', 'imp-tasks-approval-agent', `@${escapeTaskApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`, 'agent');
      head.append(label, agent);
      box.append(head);
    }

    const safeSubj = escapeTaskApprovalText(taskApprovalSubject(ap));
    const canExpand = safeSubj.length > 48;
    const domainBtn = mkEl('button', 'imp-tasks-approval-domain', undefined, 'domain');
    domainBtn.dataset['expanded'] = 'false';
    domainBtn.setAttribute('aria-expanded', 'false');
    const domainText = mkEl('span', 'imp-tasks-approval-domain-text', safeSubj);
    domainBtn.append(domainText);
    domainBtn.title = safeSubj;
    domainBtn.disabled = !canExpand;
    if (canExpand) {
      domainBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        const next = domainBtn.dataset['expanded'] !== 'true';
        domainBtn.dataset['expanded'] = next ? 'true' : 'false';
        domainBtn.setAttribute('aria-expanded', next ? 'true' : 'false');
      });
    }
    box.append(domainBtn);

    if (opts.showTaskLink && ap.task_id) {
      const tid = ap.task_id;
      const safeId = escapeTaskApprovalText(tid);
      const label = ap.task_title ? `${safeId} \u00b7 ${escapeTaskApprovalText(ap.task_title)}` : safeId;
      const taskBtn = mkEl('button', 'imp-tasks-approval-task', undefined, 'task-link');
      taskBtn.dataset['taskId'] = tid;
      taskBtn.textContent = label;
      taskBtn.title = `Open ${label}`;
      taskBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        openTaskDrawer(tid, opts.navKey);
      });
      box.append(taskBtn);
    }

    const safeReason = escapeTaskApprovalText(ap.reason);
    if (safeReason) {
      const reasonEl = mkEl('p', 'imp-tasks-approval-reason', safeReason, 'reason');
      box.append(reasonEl);
    }

    if (ap.command) {
      const cmdEl = mkEl('pre', 'imp-tasks-approval-cmd', escapeTaskApprovalText(ap.command), 'command');
      box.append(cmdEl);
    }

    if (isNet && ap.tool?.toLowerCase() === 'run_shell_command') {
      const noteEl = mkEl('p', 'imp-tasks-approval-note', TASKS_SHELL_NET_SCOPE_NOTE, 'scope-note');
      box.append(noteEl);
    }

    const ttlLabel = formatTaskApprovalTtl(ap.ttl_secs, isNet);
    const row = mkEl('div', 'imp-tasks-approval-actions', undefined, 'actions');
    for (const [dec, lbl, variant, title, aria] of [
      ['allow_once', 'Allow once', 'primary', '', ''],
      ['allow_session', `Allow ${ttlLabel}`, 'secondary', `Allow for session (${ttlLabel})`, `Allow session (${ttlLabel})`],
      ['deny', 'Deny', 'danger', '', ''],
    ] as const) {
      const b = createBtnEl(doc, lbl, { variant, size: 'md', disabled: busy, ...(title ? { title } : {}), onClick: () => void respondToApproval(ap, dec, opts.navKey) });
      b.dataset['decision'] = dec;
      if (aria) b.setAttribute('aria-label', aria);
      row.append(b);
    }
    box.append(row);
    return box;
  }

  function reuseApprovalCard(cacheId: string, cardKey: readonly unknown[], ts: number): HTMLElement | null {
    const cached = approvalCardCache.get(cacheId);
    if (!cached || !sameTaskValue(cached.key, cardKey)) return null;
    syncAge(cached.ageEl, ts);
    saveApprovalCache(cacheId, cached);
    return cached.el;
  }

  function renderApprovalCard(ap: TaskPendingApproval): HTMLElement {
    const navKey = `inbox:${ap.id}`;
    const cacheId = `ap:${ap.id}`;
    const busy = inFlightApprovalIds.has(ap.id);
    const cardKey: readonly unknown[] = [ap, busy];
    const reused = reuseApprovalCard(cacheId, cardKey, ap.updated_ms);
    if (reused) return reused;

    const isNet = isNetTaskApproval(ap);
    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card');
    card.dataset['inboxId'] = ap.id;
    card.dataset['attentionReason'] = 'decision';
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-card-title-wrap', isNet ? 'Network access' : 'Tool access');
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, isNet ? 'network' : 'tool access', 'warn', 'outline'));
    const agent = mkEl('span', 'imp-tasks-approval-agent', `@${escapeTaskApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`, 'agent');
    meta.append(agent);
    const ageEl = mkAge(meta, ap.updated_ms);
    top.append(title, meta);
    card.append(top, renderApprovalBlock(ap, { attached: false, showTaskLink: true, navKey }));
    saveApprovalCache(cacheId, { key: cardKey, el: card, ageEl });
    return card;
  }

  function renderInboxCard(ib: TaskInboxItem): HTMLElement {
    if (ib.kind.toLowerCase() === TASKS_TOOL_ACCESS_KIND) {
      const fallback = parseTaskPendingApproval({
        id: ib.id,
        kind: TASKS_TOOL_ACCESS_KIND,
        status: 'pending',
        agent: ib.requester || 'agent',
        tool: ib.title,
        reason: ib.ask,
        updated_ms: ib.since_ms,
      });
      if (fallback) return renderApprovalCard(fallback);
    }
    const navKey = `inbox:${ib.id}`;
    const cacheId = `ib:${ib.id}`;
    const cardKey: readonly unknown[] = [ib, currentProfileSig];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      syncAge(cached.ageEl, ib.since_ms);
      if (!ib.one_way) syncCardDecidePanel(cached.el, navKey);
      syncCardBusy(cached.el, navKey);
      saveCardCache(cacheId, cached);
      return cached.el;
    }
    const card = mkEl('article', 'imp-tasks-card imp-tasks-attention-card');
    card.dataset['inboxId'] = ib.id;
    card.dataset['attentionReason'] = ib.reason;
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = mkEl('div', 'imp-tasks-card-top');
    const title = mkEl('div', 'imp-tasks-card-title-wrap', ib.title);
    const meta = mkEl('div', 'imp-tasks-badges');
    meta.append(createBadgeEl(doc, ib.kind.replace(/_/g, ' '), ib.one_way ? 'warn' : 'info', 'outline'));
    if (ib.requester) meta.append(createTaskPrincipalBadge(doc, ib.requester, mdOpts, 'info', 'outline'));
    const ageEl = mkAge(meta, ib.since_ms);
    top.append(title, meta);
    const ibDec = ib.reason === 'decision'
      ? resolveTaskDecisionCard({
        question: ib.ask,
        why_blocked: ib.why_blocked,
        options: ib.options,
        recommendation: ib.recommendation,
      })
      : null;
    if (ibDec?.structured) {
      card.append(top, renderTaskDecisionPacket(doc, ibDec, mdOpts, { plainText: true }));
    } else {
      const ask = mkEl('div', 'imp-tasks-card-prompt is-oneline', ib.ask);
      card.append(top, ask);
    }

    const ibDesc = shortToastLabel(ib.title || ib.ask);
    const respond = (actionId: string, payload: Record<string, unknown>, opts?: BoardMutationOpts): void => {
      const isDeny = actionId === 'deny';
      const isApprove = actionId === 'approve' || actionId === 'allow_once';
      const isChanges = actionId === 'reply' && ib.reason === 'review';
      void runBoardMutation(
        navKey,
        actionId,
        () => postTaskJson(client, 'POST', `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ib.id)}/respond`, payload, getStoreId(), sig),
        {
          closeDecide: true,
          requireOnline: true,
          ...(ib.one_way ? { oneWay: true } : {}),
          pending: isDeny ? 'Denying\u2026' : isApprove ? 'Approving\u2026' : isChanges ? 'Requesting changes\u2026' : 'Sending response\u2026',
          done: isDeny ? 'Denied' : isApprove ? 'Approved' : isChanges ? 'Changes requested' : 'Response sent',
          tone: isDeny || isChanges ? 'neutral' : 'ok',
          ...(ibDesc ? { desc: ibDesc } : {}),
          errorTitle: 'Could not respond',
          onOptimistic: (token) => beginOptimisticHide(hiddenInbox, navKey, ib.id, token),
          ...opts,
        },
      );
    };
    const actions = mkEl('div', 'imp-tasks-card-actions');
    const row = mkEl('div', 'imp-tasks-options-row');
    if (ib.one_way) {
      const isElevation = ib.kind.toLowerCase() === 'elevation_request';
      const approveLabel = isElevation ? 'Approve' : 'Allow once';
      const approveDecision = isElevation ? 'approve' : 'allow_once';
      row.append(
        makeBoardActionBtn(navKey, approveDecision, approveLabel, {
          variant: 'primary',
          onClick: () => {
            if (isOffline()) { warnOffline('approve this action', true); return; }
            const gateStoreGen = storeGen;
            void confirmGate({
              title: `Approve ${ib.title}?`,
              description: ib.ask,
              confirmLabel: approveLabel,
              tone: 'warn',
              reversibility: 'one-way',
              signal: sig,
            }).then((ok) => { if (ok && storeGen === gateStoreGen) respond(approveDecision, { decision: approveDecision }); });
          },
        }),
        makeBoardActionBtn(navKey, 'deny', 'Deny', { variant: 'danger', onClick: () => respond('deny', { decision: 'deny' }) }),
      );
    } else if (ib.reason === 'review') {
      row.append(
        makeBoardActionBtn(navKey, 'approve', 'Approve', { variant: 'primary', onClick: () => respond('approve', { verdict: 'approve' }) }),
        makeBoardActionBtn(navKey, 'decide', 'Decide', { variant: 'secondary', onClick: () => toggleDecidePanel(navKey) }),
      );
    } else {
      for (const [optIdx, opt] of ib.options.entries()) {
        const isRec = ibDec !== null && optIdx === ibDec.recommendedIndex;
        const optBtn = makeBoardActionBtn(navKey, `option:${optIdx}`, opt, {
          variant: ibDec ? decisionOptionVariant(ibDec, optIdx) : 'primary',
          ...(isRec ? { title: 'Recommended option' } : {}),
          onClick: () => respond(`option:${optIdx}`, { value: opt }),
        });
        if (isRec) optBtn.dataset['recommended'] = 'true';
        row.append(optBtn);
      }
      row.append(makeBoardActionBtn(navKey, 'decide', 'Decide', { variant: ib.options.length > 0 ? 'secondary' : 'primary', onClick: () => toggleDecidePanel(navKey) }));
    }
    actions.append(row);
    if (!ib.one_way) {
      decidePanelBuilders.set(actions, () => makeInlineReplyForm(
        navKey,
        ib.reason === 'review' ? 'Request changes note…' : 'Write response…',
        ib.reason === 'review' ? 'Request changes' : 'Send',
        (val) => respond('reply', ib.reason === 'review' ? { verdict: 'changes', comment: val } : { value: val }, { clearDraft: true }),
      ));
    }
    card.append(actions);
    if (!ib.one_way) syncCardDecidePanel(card, navKey);
    syncCardBusy(card, navKey);
    saveCardCache(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function renderNeedsYouEntry(entry: NeedsYouEntry, viewer: string | undefined): HTMLElement {
    if (entry.kind === 'task') return renderNeedsYouTaskCard(entry, viewer);
    if (entry.kind === 'proposal') return renderProposalCard(entry.proposal);
    if (entry.kind === 'triage') return renderTriageCard(entry.item);
    if (entry.approval) return renderApprovalCard(entry.approval);
    return renderInboxCard(entry.item);
  }

  function renderStageCard(
    item: StageRowItem,
    stage: GlobalStageId | 'done' | 'archived',
    showTrail: boolean,
  ): HTMLElement {
    const t = item.task;
    const pr = principalsOf(t);
    const primary = pr.primary;
    const reviewer = t.review?.reviewers[0] || pr.reviewer || pr.reviewers[0] || '';
    const blocker = resolveCardBlocker(t, item.unresolvedPrereqs);
    const subText = t.status === 'blocked'
      ? ''
      : stage === 'blocked'
        ? (t.blocked_reason ?? t.parked_reason ?? t.summary ?? '')
        : resolveTaskSubtitle(t);
    const ageTs = stage === 'done' ? completedMs(t) : item.stageAgeMs;
    const waits = (t.waiting_on ?? []).slice(0, 2);
    const cacheId = `s:${stage}:${t.id}`;
    const navKey = `task:${t.id}`;
    const showNudge = stage === 'blocked' && (t.status === 'blocked' || item.attention?.reason === 'stalled') && listNudgeEnabled;
    const cardKey: readonly unknown[] = [
      stage, t.id, t.title, t.status, t.resolution, t.superseded_by, t.priority, t.blocked_kind, t.tags,
      primary, reviewer, t.review, t.change, item.batchId, item.batchPhase, item.batchTier,
      item.unblocksCount, item.primaryArea, item.rootId, item.rootTitle,
      showTrail ? item.ancestorTrail : null, item.unresolvedPrereqs,
      waits, item.attention?.reason ?? null, item.autoHandling?.kind ?? null, item.autoHandling?.label ?? '',
      stage === 'blocked' ? formatBlockedReasonChip(item) : '', Boolean(subText),
      blocker?.category ?? '', blocker?.label ?? '',
      Boolean(ageTs > 0), showNudge, currentProfileSig, pendingById.get(t.id) ?? '',
    ];
    const cached = cardCache.get(cacheId);
    if (cached && sameTaskValue(cached.key, cardKey)) {
      if (cached.blockerEl && blocker) {
        if (cached.blockerEl.title !== blocker.summary) cached.blockerEl.title = blocker.summary;
        setTaskInlineMarkdown(cached.blockerEl, blocker.summary, mdOpts);
      }
      if (cached.subEl && subText) setTaskInlineMarkdown(cached.subEl, subText, mdOpts);
      syncAge(cached.ageEl, ageTs);
      if (showNudge) syncCardBusy(cached.el, navKey);
      saveCardCache(cacheId, cached);
      return cached.el;
    }

    const card = mkEl('article', 'imp-tasks-card');
    card.dataset['taskId'] = t.id;
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;
    card.addEventListener('click', (ev) => {
      if (isInteractiveDescendant(ev.target as Element | null, card)) return;
      openTaskDrawer(t.id, navKey);
    });

    const top = mkEl('div', 'imp-tasks-card-top');
    const titleWrap = mkEl('div', 'imp-tasks-card-title-wrap');
    if (showTrail && item.ancestorTrail.length > 0) {
      const crumb = mkEl('span', 'imp-tasks-card-parent');
      setTaskInlineMarkdown(crumb, `${item.ancestorTrail.map((a) => normalizeTaskInlineMarkdown(a.title)).join(' / ')} / `, mdOpts);
      titleWrap.append(crumb);
    }
    const idSpan = mkEl('span', 'imp-tasks-card-id', t.id);
    titleWrap.append(
      idSpan,
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => openTaskDrawer(t.id, navKey), mdOpts),
    );

    const badges = mkEl('div', 'imp-tasks-badges');
    badges.append(createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'));
    const stOb = outboxStatusBadge(pendingById.get(t.id));
    if (stOb) badges.append(createBadgeEl(doc, stOb.label, stOb.tone, 'outline'));

    if (stage === 'blocked') {
      const chip = formatBlockedReasonChip(item);
      if (blocker) {
        badges.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
        if (chip === 'circuit-open' || chip.startsWith('peeled ')) {
          badges.append(createBadgeEl(doc, chip, 'danger', 'outline'));
        }
      } else {
        badges.append(createBadgeEl(doc, chip, 'danger'));
      }
      if (item.unblocksCount > 0) badges.append(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'warn', 'outline'));
      if (primary) badges.append(createTaskPrincipalBadge(doc, primary, mdOpts, 'info', 'outline'));
    } else if (stage === 'in_progress') {
      if (primary) badges.append(createTaskPrincipalBadge(doc, primary, mdOpts, 'info', 'outline'));
      for (const w of waits) badges.append(createTaskWaitingBadge(doc, w, mdOpts));
      if (item.unblocksCount > 0) badges.append(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'accent', 'soft'));
      if (item.primaryArea) badges.append(createBadgeEl(doc, item.primaryArea, 'neutral', 'outline'));
    } else if (stage === 'in_review') {
      if (reviewer) badges.append(createTaskPrincipalBadge(doc, reviewer, mdOpts, 'info', 'outline'));
      const round = t.review?.round ?? 1;
      const quorum = t.review && t.review.required_approvals > 1 ? ` · ${t.review.approvals}/${t.review.required_approvals}` : '';
      const rb = createBadgeEl(doc, `r${round}${quorum}`, 'info');
      rb.dataset['part'] = 'review-round';
      badges.append(rb);
      const ref = t.change?.pending_change ?? t.change?.submitted_change;
      if (ref) badges.append(createBadgeEl(doc, ref, 'neutral', 'outline'));
    } else if (stage === 'approved') {
      const ref = t.change?.submitted_change ?? t.change?.pending_change;
      if (ref) badges.append(createBadgeEl(doc, ref, 'neutral', 'outline'));
      if (item.batchPhase) {
        badges.append(createBadgeEl(doc, item.batchTier ? `${item.batchPhase} · ${item.batchTier}` : item.batchPhase, 'ok', 'outline'));
      }
    } else if (stage === 'todo') {
      if (item.primaryArea) badges.append(createBadgeEl(doc, item.primaryArea, 'neutral', 'outline'));
      if (item.unblocksCount > 0) badges.append(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'neutral', 'outline'));
    } else if (stage === 'done') {
      const resBadge = createTaskResolutionBadge(doc, t, {
        onOpenTask: (taskId) => openTaskDrawer(taskId, navKey),
        signal: sig,
      });
      if (resBadge) badges.append(resBadge);
      const landedRef = t.change?.submitted_change ?? t.change?.promoted_rev;
      const ref = landedRef ?? t.change?.pending_change;
      if (ref) badges.append(createBadgeEl(doc, ref, resBadge && !landedRef ? 'neutral' : 'ok', 'outline'));
    } else {
      badges.append(createBadgeEl(doc, 'Archived', 'neutral', 'outline'));
    }

    if (stage !== 'blocked' && blocker) {
      badges.append(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
    }
    if (item.attention) {
      const bm = ATTENTION_BUCKET_META[item.attention.reason];
      badges.append(createBadgeEl(doc, bm.shortLabel, bm.tone));
    } else if (item.autoHandling) {
      badges.append(createAutoHandlingBadge(doc, item.autoHandling.label));
    }
    if (item.rootId && item.rootTitle && stage !== 'done') {
      badges.append(makeWorkstreamChip(item.rootId, item.rootTitle));
    }
    const ageEl = mkAge(badges, ageTs);
    top.append(titleWrap, badges);
    card.append(top);

    let blockerEl: HTMLElement | null = null;
    if (blocker) {
      blockerEl = makeCardBlockerEl(blocker);
      card.append(blockerEl);
    }

    let subEl: HTMLElement | null = null;
    if (subText) {
      subEl = mkEl('div', stage === 'in_progress' ? 'imp-tasks-card-sub is-oneline' : 'imp-tasks-card-sub');
      setTaskInlineMarkdown(subEl, subText, mdOpts);
      card.append(subEl);
    }

    if (stage === 'blocked' || stage === 'todo') {
      appendDepsRow(card, item.unresolvedPrereqs, stage === 'todo' ? 'after' : 'depends on');
    }

    if (showNudge) {
      const row = mkEl('div', 'imp-tasks-options-row');
      row.append(makeBoardNudgeBtn(navKey, t.id));
      card.append(row);
      syncCardBusy(card, navKey);
    }

    saveCardCache(cacheId, { key: cardKey, el: card, subEl, blockerEl, ageEl });
    return card;
  }

  const mkChev = (): HTMLSpanElement => {
    const c = mkEl('span', 'imp-tasks-chevron');
    c.setAttribute('aria-hidden', 'true');
    return c;
  };

  function makeToggleBtn(
    key: string,
    cls: string,
    onToggle: () => void,
    init: (b: HTMLButtonElement) => void,
  ): HTMLButtonElement {
    const btn = reuseShell(key, 'button', (b) => {
      b.type = 'button';
      b.className = cls;
      init(b);
      b.addEventListener('click', () => headerHandlers.get(b)?.());
    });
    headerHandlers.set(btn, onToggle);
    return btn;
  }

  function makeStageHeader(stage: StageSection, expanded: boolean, onToggle: () => void): HTMLButtonElement {
    const btn = makeToggleBtn(`g:hdr:${stage.id}`, 'imp-tasks-stage-toggle', onToggle, (b) => {
      b.append(mkChev(), mkEl('span', 'imp-tasks-section-label'));
    });
    setExp(btn, expanded);
    const wantDis = stage.rows.length === 0;
    if (btn.disabled !== wantDis) btn.disabled = wantDis;
    setTxt(btn.children[0], wantDis ? '·' : (expanded ? '▾' : '▸'));
    setTxt(btn.children[1], stage.id === 'blocked'
      ? (stage.blockedCount > 0 && stage.blockedCount === stage.totalCount
        ? `${stage.label} · ${formatTasksBlocked(stage.blockedCount)}`
        : stage.blockedCount > 0
          ? `${stage.label} (${stage.totalCount} tasks · ${formatTasksBlocked(stage.blockedCount)})`
          : `${stage.label} (${stage.totalCount} task${stage.totalCount === 1 ? '' : 's'})`)
      : `${stage.label} (${stage.totalCount})`);
    let note = btn.children[2] as HTMLElement | undefined;
    if (stage.inNeedsYouCount > 0) {
      if (!note) {
        note = mkEl('span', 'imp-tasks-stage-note');
        btn.append(note);
      }
      setTxt(note, `· ${stage.inNeedsYouCount} in Needs You`);
    } else if (note) {
      note.remove();
    }
    return btn;
  }

  function appendMaybeVirtual<T>(
    out: HTMLElement[],
    virtualize: boolean,
    spec: {
      readonly id: string;
      readonly items: readonly T[];
      readonly keyFor: (item: T, index: number) => string;
      readonly render: (item: T, index: number) => HTMLElement;
      readonly estimateSize: number;
      readonly gap?: TasksVirtualGap;
      readonly parentSectionId?: string;
      readonly parentItemKey?: string;
    },
  ): void {
    if (spec.items.length === 0) return;
    if (virtualize) {
      out.push(virtHost.mountSection(spec));
      return;
    }
    for (let i = 0; i < spec.items.length; i += 1) {
      out.push(spec.render(spec.items[i]!, i));
    }
  }

  function isBatchExpanded(g: ApprovedBatchGroup, proj: GlobalViewProjection): boolean {
    const ft = parseTaskFilterTokens(route.filter);
    if (route.status === 'approved' || ft.stage === 'merge_train') return true;
    if (proj.activeBatchFocus && g.batchId?.toLowerCase() === proj.activeBatchFocus.toLowerCase()) return true;
    return expandedBatches.has(g.key);
  }

  function isTodoExpanded(proj: GlobalViewProjection): boolean {
    const ft = parseTaskFilterTokens(route.filter);
    const explicitTodo = route.status === 'todo' || ft.stage === 'queued';
    if (explicitTodo) return true;
    if (todoExpandedOverride !== null) return todoExpandedOverride;
    return shouldExpandTodoByDefault(proj.todo.rows.length, proj.inProgress.totalCount, proj.inReview.totalCount, false);
  }

  function renderGlobalView(proj: GlobalViewProjection, viewer: string | undefined): 'content' | 'empty' | 'empty_filtered' {
    const ft = parseTaskFilterTokens(route.filter);
    const forceDone = route.status === 'done' || ft.stage === 'done'
      || /(?:^|\s)(?:#?status:done|#done)(?:\s|$)/i.test(route.q);
    const hasActiveFilter = proj.hasFilter && (hasNarrowingTaskFilter(route) || isBatchFocus(route.focus));

    if (hasActiveFilter && !proj.hasAnyMatch) {
      reconcileTaskElements(contentEl, [
        makeStateCard('No matching tasks', 'Try adjusting or clearing the active filter.', makeClearBtn()),
      ]);
      return 'empty_filtered';
    }
    if (!hasActiveFilter && !proj.hasAnyMatch && proj.doneTotalCount === 0) {
      reconcileTaskElements(contentEl, [
        makeStateCard(
          'No tasks yet',
          'Create a task to track outcomes, dependencies, and reviews.',
          createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => openCreateDialog() }),
        ),
      ]);
      return 'empty';
    }

    const midStages = [proj.blocked, proj.inProgress, proj.inReview] as const;
    const isMidOpen = (st: StageSection): boolean =>
      st.rows.length > 0 && (proj.explicitStageOrStatus || !collapsedStages.has(st.id));
    const todoOpen = proj.todo.rows.length > 0 && isTodoExpanded(proj);
    const autoOpen = proj.showNeedsYou && proj.autoHandling.length > 0 && autoHandlingExpanded;
    let totalRows = (proj.showNeedsYou ? proj.needsYou.total : 0)
      + (autoOpen ? proj.autoHandling.length : 0)
      + proj.archivedRows.length
      + proj.doneLoadedCount
      + (todoOpen ? proj.todo.rows.length : 0);
    for (const st of midStages) {
      if (st.totalCount > 0 && isMidOpen(st)) totalRows += st.rows.length;
    }
    if (proj.approved.totalCount > 0) {
      totalRows += proj.approvedBatches.length;
      for (const g of proj.approvedBatches) {
        if (isBatchExpanded(g, proj)) totalRows += g.rows.length;
      }
    }
    const useVirt = totalRows > TASKS_VIRTUAL_THRESHOLD;
    const rootKids: HTMLElement[] = [];

    // Top: Needs You (4 typed buckets or single calm empty strip)
    if (proj.showNeedsYou) {
      if (proj.needsYou.total > 0) {
        const nySec = reuseShell('g:ny', 'section', (el) => {
          el.className = 'imp-tasks-section imp-tasks-needs-you';
          el.dataset['part'] = 'needs-you';
          el.setAttribute('aria-label', 'Needs You');
        });
        const nyKids: HTMLElement[] = [];
        for (const r of ATTENTION_REASONS) {
          const items = proj.needsYou[r];
          if (items.length === 0) continue;
          const bm = ATTENTION_BUCKET_META[r];
          const bucket = reuseShell(`g:ny:${r}`, 'div', (el) => {
            el.className = 'imp-tasks-bucket';
            el.dataset['bucket'] = r;
          });
          const head = reuseShell(`g:nyh:${r}`, 'div', (el) => {
            el.className = 'imp-tasks-bucket-head';
            const h = mkEl('h3', 'imp-tasks-section-label', bm.label);
            el.append(h, createBadgeEl(doc, String(items.length), bm.tone));
            if (r === 'stalled') {
              el.append(mkEl('span', 'imp-tasks-stage-note', '\u00b7 Action needed'));
            }
          });
          setTxt(head.children[1], String(items.length));
          const bKids: HTMLElement[] = [head];
          if (r === 'triage' && items.some((e) => e.kind === 'triage')) {
            const hint = reuseShell('g:ny:triage-hint', 'p', (el) => {
              el.className = 'imp-tasks-bucket-hint';
              el.dataset['part'] = 'triage-hint';
            });
            setTxt(hint, `Proposed items awaiting your call. Accept creates a task \u00b7 Reject closes \u00b7 Defer snoozes ${formatTaskCompactDuration(getDeferMs())}.`);
            bKids.push(hint);
          }
          const sid = `g:ny:${r}`;
          for (const entry of items) {
            pushNav(entry.key, useVirt ? [[sid, entry.key]] : undefined);
            if (entry.kind === 'task' && visibleNeedsYouTaskIds.length < TASKS_PREFETCH_IDLE_TOP_N * 4) {
              visibleNeedsYouTaskIds.push(entry.task.id);
            }
          }
          appendMaybeVirtual(bKids, useVirt, {
            id: sid,
            items,
            keyFor: (e) => e.key,
            render: (e) => renderNeedsYouEntry(e, viewer),
            estimateSize: EST_NEEDS_YOU_ROW_PX,
          });
          reconcileTaskElements(bucket, bKids);
          nyKids.push(bucket);
        }
        reconcileTaskElements(nySec, nyKids);
        rootKids.push(nySec);
      } else if (!proj.hasFilter) {
        const strip = mkEl('div', 'imp-tasks-needs-you-empty', undefined, 'needs-you-empty');
        strip.append(doc.createTextNode('Nothing needs you \u2014 '));
        const runBtn = mkEl('button', 'imp-tasks-strip-link', proj.emptyStrip.runningLabel);
        runBtn.addEventListener('click', () => {
          if (collapsedStages.delete('in_progress')) renderAll();
          contentEl.querySelector<HTMLElement>('[data-stage="in_progress"]')?.scrollIntoView?.({ block: 'nearest' });
        });
        strip.append(runBtn);
        if (proj.emptyStrip.trainLabel) {
          strip.append(doc.createTextNode(', '));
          const trBtn = mkEl('button', 'imp-tasks-strip-link', proj.emptyStrip.trainLabel);
          trBtn.addEventListener('click', () => {
            collapsedStages.delete('approved');
            for (const g of proj.approvedBatches) expandedBatches.add(g.key);
            renderAll();
            contentEl.querySelector<HTMLElement>('[data-stage="approved"]')?.scrollIntoView?.({ block: 'nearest' });
          });
          strip.append(trBtn);
        }
        rootKids.push(strip);
      }
    }

    const stageSec = (id: string): HTMLElement => reuseShell(`g:st:${id}`, 'section', (el) => {
      el.className = 'imp-tasks-section';
      el.dataset['stage'] = id;
    });
    const appendStageRows = (
      kids: HTMLElement[],
      sid: string,
      rows: readonly StageRowItem[],
      stage: GlobalStageId | 'done' | 'archived',
      showTrail = proj.hasFilter,
      inDone?: boolean,
    ): void => {
      for (const row of rows) pushNav(`task:${row.task.id}`, useVirt ? [[sid, row.task.id]] : undefined, inDone);
      appendMaybeVirtual(kids, useVirt, {
        id: sid, items: rows, keyFor: (row) => row.task.id,
        render: (row) => renderStageCard(row, stage, showTrail),
        estimateSize: EST_STAGE_ROW_PX,
      });
    };

    // Calm, collapsed-by-default disclosure for passively monitored auto-handled tasks
    if (proj.showNeedsYou && proj.autoHandling.length > 0) {
      const ahSec = reuseShell('g:ah', 'section', (el) => {
        el.className = 'imp-tasks-section imp-tasks-auto-handling';
        el.dataset['part'] = 'auto-handling';
        el.setAttribute('aria-label', 'Auto-handling');
      });
      const ahToggle = makeToggleBtn('g:ah:toggle', 'imp-tasks-stage-toggle', () => {
        autoHandlingExpanded = !autoHandlingExpanded;
        renderAll();
      }, (b) => {
        b.dataset['part'] = 'auto-handling-toggle';
        b.dataset['navKey'] = 'pill:auto';
        b.append(
          mkChev(),
          mkEl('span', 'imp-tasks-section-label', 'Auto-handling'),
          createBadgeEl(doc, String(proj.autoHandling.length), 'info', 'soft'),
          mkEl('span', 'imp-tasks-stage-note', '\u00b7 No action needed'),
        );
      });
      setExp(ahToggle, autoOpen);
      setTxt(ahToggle.children[0], autoOpen ? '▾' : '▸');
      setTxt(ahToggle.children[2], String(proj.autoHandling.length));
      pushNav('pill:auto');
      const ahKids: HTMLElement[] = [ahToggle];
      if (autoOpen) {
        const sid = 'g:ah';
        for (const entry of proj.autoHandling) pushNav(entry.key, useVirt ? [[sid, entry.key]] : undefined);
        appendMaybeVirtual(ahKids, useVirt, {
          id: sid,
          items: proj.autoHandling,
          keyFor: (e) => e.key,
          render: (e) => renderNeedsYouTaskCard(e, viewer),
          estimateSize: EST_NEEDS_YOU_ROW_PX,
        });
      }
      reconcileTaskElements(ahSec, ahKids);
      rootKids.push(ahSec);
    }

    // Middle: Blocked / Stalled, In Progress, In Review
    for (const stage of midStages) {
      if (stage.totalCount === 0) continue;
      const expanded = isMidOpen(stage);
      const sec = stageSec(stage.id);
      const kids: HTMLElement[] = [
        makeStageHeader(stage, expanded, () => {
          if (collapsedStages.has(stage.id)) collapsedStages.delete(stage.id);
          else collapsedStages.add(stage.id);
          renderAll();
        }),
      ];
      if (expanded) appendStageRows(kids, `g:st:${stage.id}`, stage.rows, stage.id);
      reconcileTaskElements(sec, kids);
      rootKids.push(sec);
    }

    // Middle: Approved -> Merge Train (collapsed expandable batch summary pill(s))
    if (proj.approved.totalCount > 0) {
      const sec = stageSec('approved');
      const anyOpen = proj.approvedBatches.some((g) => isBatchExpanded(g, proj));
      const kids: HTMLElement[] = [
        makeStageHeader(proj.approved, anyOpen, () => {
          for (const g of proj.approvedBatches) {
            if (anyOpen) expandedBatches.delete(g.key);
            else expandedBatches.add(g.key);
          }
          renderAll();
        }),
      ];
      const virtBatches = proj.approvedBatches.length > TASKS_VIRTUAL_THRESHOLD;
      const batchesSid = 'g:batches';
      for (const g of proj.approvedBatches) {
        const open = isBatchExpanded(g, proj);
        const bPath: NavVirtPath = virtBatches ? [[batchesSid, g.key]] : [];
        pushNav(`batch:${g.key}`, bPath);
        if (open) {
          const rSid = `g:batch:${g.key}`;
          for (const row of g.rows) {
            pushNav(`task:${row.task.id}`, useVirt ? [...bPath, [rSid, row.task.id]] : bPath);
          }
        }
      }
      const renderBatchGroup = (g: ApprovedBatchGroup): HTMLElement => {
        const open = isBatchExpanded(g, proj);
        const grp = reuseShell(`g:bg:${g.key}`, 'div', (el) => {
          el.className = 'imp-tasks-batch-group';
        });
        const pill = makeToggleBtn(`g:bp:${g.key}`, 'imp-tasks-batch-pill', () => {
          if (expandedBatches.has(g.key)) expandedBatches.delete(g.key);
          else expandedBatches.add(g.key);
          renderAll();
        }, (b) => {
          b.dataset['batchKey'] = g.key;
          b.dataset['navKey'] = `batch:${g.key}`;
          b.append(mkEl('span'), mkChev());
        });
        setExp(pill, open);
        setTxt(pill.children[0], g.isFallback && open ? g.label.replace(/\u2014 expand$/, '\u2014 collapse') : g.label);
        setTxt(pill.children[1], open ? '▾' : '▸');
        const gKids: HTMLElement[] = [pill];
        if (open) {
          appendMaybeVirtual(gKids, useVirt, {
            id: `g:batch:${g.key}`,
            items: g.rows,
            keyFor: (row) => row.task.id,
            render: (row) => renderStageCard(row, 'approved', proj.hasFilter),
            estimateSize: EST_STAGE_ROW_PX,
            ...(virtBatches ? { parentSectionId: batchesSid, parentItemKey: g.key } : {}),
          });
        }
        reconcileTaskElements(grp, gKids);
        return grp;
      };
      appendMaybeVirtual(kids, virtBatches, {
        id: batchesSid,
        items: proj.approvedBatches,
        keyFor: (g) => g.key,
        render: renderBatchGroup,
        estimateSize: EST_BATCH_GROUP_PX,
      });
      reconcileTaskElements(sec, kids);
      rootKids.push(sec);
    }

    // Middle: Todo (compact queued pill when active work exists and > 5)
    if (proj.todo.totalCount > 0) {
      const sec = stageSec('todo');
      const toggleTodo = (): void => {
        todoExpandedOverride = !todoOpen;
        renderAll();
      };
      const kids: HTMLElement[] = [makeStageHeader(proj.todo, todoOpen, toggleTodo)];
      if (proj.todo.rows.length > 0 && !todoOpen) {
        const pill = makeToggleBtn('g:todo-pill', 'imp-tasks-todo-pill', toggleTodo, (b) => {
          b.dataset['navKey'] = 'pill:todo';
          b.setAttribute('aria-expanded', 'false');
        });
        setTxt(pill, formatTodoCollapsedLabel(proj.todoReadyCount, proj.todoWaitingCount, false));
        pushNav('pill:todo');
        kids.push(pill);
      } else if (todoOpen) {
        appendStageRows(kids, 'g:st:todo', proj.todo.rows, 'todo');
      }
      reconcileTaskElements(sec, kids);
      rootKids.push(sec);
    }

    // Archived (only when explicitly filtered)
    if (proj.archivedRows.length > 0) {
      const sec = stageSec('archived');
      const h = reuseShell('g:hdr:archived', 'h3', (el) => {
        el.className = 'imp-tasks-section-label';
      });
      setTxt(h, `Archived (${proj.archivedRows.length})`);
      const kids: HTMLElement[] = [h];
      appendStageRows(kids, 'g:st:archived', proj.archivedRows, 'archived', true);
      reconcileTaskElements(sec, kids);
      rootKids.push(sec);
    }

    // Bottom: Done (collapsed rolling 30m/24h counter, lazy-loaded & cursor-paginated)
    if (!proj.hasFilter || proj.doneLoadedCount > 0 || forceDone) {
      lastDone30m = proj.done30mCount;
      lastDone24h = proj.done24hCount;
      const details = reuseShell('g:done', 'details', (det) => {
        det.className = 'imp-tasks-achieved';
        det.dataset['stage'] = 'done';
        det.addEventListener('toggle', () => {
          achievedOpen = Boolean(det.open);
          const sumEl = det.children[0] as HTMLElement | undefined;
          if (sumEl) sumEl.textContent = formatDoneRollupLabel(lastDone30m, lastDone24h, achievedOpen);
          if (virtHost.hasSections()) virtHost.sync(true);
          if (achievedOpen && !doneLoaded && !doneLoading && !loadedTerminal) {
            void loadDone(false);
          }
        });
      });
      const isOpen = forceDone || achievedOpen;
      if (Boolean(details.open) !== isOpen) details.open = isOpen;
      const sum = reuseShell('g:done-sum', 'summary', (el) => {
        el.className = 'imp-tasks-done-summary';
        el.dataset['navKey'] = 'pill:done';
      });
      setTxt(sum, formatDoneRollupLabel(proj.done30mCount, proj.done24hCount, isOpen));
      pushNav('pill:done');
      const dKids: HTMLElement[] = [sum];

      if (doneLoading && proj.doneLoadedCount === 0) {
        dKids.push(mkEl('div', 'imp-tasks-age', 'Loading completed tasks…'));
      } else if (proj.doneGroups.length > 0) {
        for (const grp of proj.doneGroups) {
          const bh = reuseShell(`g:done-h:${grp.bucket}`, 'div', (el) => {
            el.className = 'imp-tasks-achieved-bucket';
          });
          setTxt(bh, `${grp.label} (${grp.items.length})`);
          dKids.push(bh);
          appendStageRows(dKids, `g:done:${grp.bucket}`, grp.items, 'done', proj.hasFilter, true);
        }
      } else if (doneLoaded) {
        const note = mkEl('div', 'imp-tasks-age', 'No completed tasks yet.');
        dKids.push(note);
      }
      if (doneNextCursorTs != null && doneNextCursorId != null) {
        dKids.push(createBtnEl(doc, doneLoading ? 'Loading…' : 'Load more', {
          variant: 'outline',
          disabled: doneLoading,
          onClick: () => void loadDone(true),
        }));
      }
      reconcileTaskElements(details, dKids);
      rootKids.push(details);
    }
    reconcileTaskElements(contentEl, rootKids);
    return 'content';
  }

  function renderDagNode(node: DagNode, focusedTaskId: string | null, showConnectors: boolean): HTMLButtonElement {
    const t = node.task;
    const btn = mkEl('button', 'imp-tasks-dag-node');
    if (node.onCriticalPath) btn.classList.add('is-critical');
    if (node.dimmed) btn.classList.add('is-dimmed');
    if (focusedTaskId === t.id) btn.classList.add('is-focused');
    btn.dataset['taskId'] = t.id;
    btn.dataset['navKey'] = `task:${t.id}`;
    btn.dataset['tone'] = node.tone;
    if (node.depth > 0) btn.style.setProperty('--_dag-depth', String(Math.min(node.depth, 6)));
    const dagBlocker = t.status === 'blocked' ? resolveCardBlocker(t) : null;
    btn.title = dagBlocker
      ? `${t.id} · ${statusLabel(t.status)} — ${t.title} (${dagBlocker.summary})`
      : `${t.id} · ${statusLabel(t.status)} — ${t.title}`;

    const head = mkEl('span', 'imp-tasks-dag-node-head', t.status === 'done' ? `${t.id} ${node.glyph}` : `${node.glyph} ${t.id}`);
    const title = mkEl('span', 'imp-tasks-dag-node-title');
    setTaskInlineMarkdown(title, t.title, { allowLinks: false });
    btn.append(head, title);
    if (dagBlocker) {
      const blk = mkEl('span', 'imp-tasks-dag-node-edges');
      blk.setAttribute('data-category', dagBlocker.category);
      setTaskInlineMarkdown(blk, dagBlocker.summary, { allowLinks: false });
      btn.append(blk);
    }

    if (showConnectors && (node.upstreamIds.length > 0 || node.downstreamIds.length > 0)) {
      const parts: string[] = [];
      if (node.upstreamIds.length > 0) parts.push(`\u2190 ${node.upstreamIds.join(', ')}`);
      if (node.downstreamIds.length > 0) parts.push(`\u2192 ${node.downstreamIds.join(', ')}`);
      const edges = mkEl('span', 'imp-tasks-dag-node-edges', parts.join(' \u00b7 '));
      btn.append(edges);
    }
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      openTaskDrawer(t.id, `task:${t.id}`);
    });
    return btn;
  }

  function syncSelectOptions(sel: ImpSelect, opts: SelectOption[], value: string): void {
    if (value && !opts.some((o) => o.value === value)) {
      opts.push({ value, label: value });
    }
    sel.options = opts;
    sel.value = value;
  }

  function renderExploreView(proj: ExploreViewProjection, waitingMode: boolean): 'content' | 'empty' | 'empty_filtered' {
    const ft = parseTaskFilterTokens(route.filter);
    const hasActiveFilter = proj.hasTaskFilter && hasNarrowingTaskFilter(route);
    const rootKids: HTMLElement[] = [];
    const facetBar = reuseShell('e:facets', 'div', (el) => {
      el.className = 'imp-tasks-explore-facets';
      el.dataset['part'] = 'explore-facets';
    });
    const areaVal = route.scope.startsWith('area:') ? route.scope.slice(5).toLowerCase() : route.scope.toLowerCase();
    syncSelectOptions(
      areaSel,
      [{ value: '', label: 'All areas' }, ...proj.facets.areas.map((a) => ({ value: a.id, label: `${a.label} (${a.count})` }))],
      areaVal,
    );
    const reasonVal = ft.needsYou ? 'needs_you' : (ft.reasons[0] ? `reason:${ft.reasons[0]}` : '');
    syncSelectOptions(
      reasonSel,
      [{ value: '', label: 'All reasons' }, ...proj.facets.reasons.map((r) => ({ value: r.id, label: `${r.label} (${r.count})` }))],
      reasonVal,
    );
    const ownerVal = ft.owner ? `owner:${ft.owner}` : (ft.role ? `role:${ft.role}` : '');
    syncSelectOptions(
      ownerSel,
      [{ value: '', label: 'All owners / roles' }, ...proj.facets.owners.map((o) => ({ value: o.id, label: `${o.label} (${o.count})` }))],
      ownerVal,
    );
    const compText = `Show completed (${proj.completedCount})`;
    if (completedToggleBtn.textContent !== compText) completedToggleBtn.textContent = compText;
    const compPressed = proj.includeCompleted ? 'true' : 'false';
    if (completedToggleBtn.getAttribute('aria-pressed') !== compPressed) {
      completedToggleBtn.setAttribute('aria-pressed', compPressed);
    }
    const facetKids: HTMLElement[] = [areaSel, reasonSel, ownerSel, completedToggleBtn];
    if (hasActiveFilter) facetKids.push(makeClearBtn());
    reconcileTaskElements(facetBar, facetKids);
    rootKids.push(facetBar);

    if (proj.missingFocus && !waitingMode) {
      const miss = mkEl('div', 'imp-tasks-banner is-info');
      const msg = mkEl('span', '', `Focused item "${proj.missingFocus}" was not found.`);
      miss.append(msg, createBtnEl(doc, 'Clear focus', { variant: 'ghost', onClick: () => navigatePatch({ focus: '' }, true) }));
      rootKids.push(miss);
    } else if (proj.focusedWorkstreamId) {
      const fws = proj.workstreams.find((w) => w.id === proj.focusedWorkstreamId);
      if (fws) {
        const crumbs = mkEl('nav', 'imp-tasks-breadcrumbs');
        crumbs.setAttribute('aria-label', 'Explore focus');
        const allBtn = mkEl('button', 'imp-tasks-crumb-btn', 'All workstreams');
        allBtn.addEventListener('click', () => navigatePatch({ focus: '' }, true));
        const cur = mkEl('span', 'imp-tasks-crumb-btn is-current');
        setTaskInlineMarkdown(cur, fws.title, { allowLinks: false });
        crumbs.append(allBtn, doc.createTextNode(' / '), cur);
        rootKids.push(crumbs);
      }
    }

    if (proj.workstreams.length === 0) {
      if (hasActiveFilter) {
        rootKids.push(makeStateCard('No matching workstreams', 'No workstreams match the active facets or search query.', makeClearBtn()));
        reconcileTaskElements(contentEl, rootKids);
        return 'empty_filtered';
      }
      if (!proj.includeCompleted && proj.completedCount > 0) {
        rootKids.push(makeStateCard(
          'No active workstreams',
          `All ${proj.completedCount} workstream${proj.completedCount === 1 ? '' : 's'} are complete.`,
          createBtnEl(doc, `Show completed (${proj.completedCount})`, {
            variant: 'secondary',
            onClick: () => completedToggleBtn.click(),
          }),
        ));
      } else {
        rootKids.push(makeStateCard(
          'No workstreams yet',
          'Create a task to organize workstreams and dependency chains.',
          createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => openCreateDialog() }),
        ));
      }
      reconcileTaskElements(contentEl, rootKids);
      return 'empty';
    }

    const openDags = new Map<string, WorkstreamDag>();
    let openNodeCount = 0;
    for (const ws of proj.workstreams) {
      if (proj.focusedWorkstreamId === ws.id || expandedWorkstreams.has(ws.id)) {
        const dag = projectWorkstreamDag(ws, proj.byId, proj.wsByTaskId, {
          attentions: proj.attentions,
          matchedTaskIds: proj.matchedTaskIds,
          hasTaskFilter: proj.hasTaskFilter,
        });
        openDags.set(ws.id, dag);
        openNodeCount += dag.totalNodes;
      }
    }
    const wsSid = 'e:ws';
    const virtWs = proj.workstreams.length > TASKS_VIRTUAL_THRESHOLD
      || (proj.workstreams.length > 1 && proj.workstreams.length + openNodeCount > TASKS_VIRTUAL_THRESHOLD);
    const virtDag = proj.workstreams.length + openNodeCount > TASKS_VIRTUAL_THRESHOLD;

    for (const ws of proj.workstreams) {
      const wsPath: NavVirtPath = virtWs ? [[wsSid, ws.id]] : [];
      pushNav(`ws:${ws.id}`, wsPath);
      const dag = openDags.get(ws.id);
      if (!dag) continue;
      const virtComps = dag.components.length > TASKS_VIRTUAL_THRESHOLD;
      const compsSid = `e:dc:${ws.id}`;
      for (const comp of dag.components) {
        const cPath: NavVirtPath = virtComps ? [...wsPath, [compsSid, comp.key]] : wsPath;
        if (comp.isLinear) {
          for (const w of comp.waves) {
            const n = w.nodes[0];
            if (n) pushNav(`task:${n.task.id}`, cPath);
          }
        } else if (comp.hasEdges) {
          for (const w of comp.waves) {
            const virtWave = w.nodes.length > TASKS_VIRTUAL_THRESHOLD;
            const wSid = `e:dw:${ws.id}:${comp.key}:${w.index}`;
            for (const n of w.nodes) {
              pushNav(`task:${n.task.id}`, virtWave ? [...cPath, [wSid, n.task.id]] : cPath);
            }
          }
        } else {
          const nodes = comp.waves[0]?.nodes ?? [];
          const virtList = virtDag && nodes.length > TASKS_VIRTUAL_THRESHOLD;
          const lSid = `e:dl:${ws.id}:${comp.key}`;
          for (const n of nodes) {
            pushNav(`task:${n.task.id}`, virtList ? [...cPath, [lSid, n.task.id]] : cPath);
          }
        }
      }
    }

    const renderWsHead = (ws: WorkstreamView, isOpen: boolean, toggleWs: () => void): HTMLElement => {
      const cbTask = ws.critical_blocker ? proj.byId.get(ws.critical_blocker.task_id) : undefined;
      const cbBlocker = cbTask?.status === 'blocked' ? resolveCardBlocker(cbTask) : null;
      const headCacheId = `wsh:${ws.id}`;
      const headKey: readonly unknown[] = [ws, isOpen, cbBlocker?.summary ?? '', currentProfileSig];
      const cachedHead = cardCache.get(headCacheId);
      if (cachedHead && sameTaskValue(cachedHead.key, headKey)) {
        headerHandlers.set(cachedHead.el, toggleWs);
        saveCardCache(headCacheId, cachedHead);
        return cachedHead.el;
      }
      const head = mkEl('div', 'imp-tasks-ws-head');
      head.setAttribute('role', 'button');
      head.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      head.dataset['navKey'] = `ws:${ws.id}`;
      head.tabIndex = 0;
      headerHandlers.set(head, toggleWs);
      head.addEventListener('click', (ev) => {
        if (isInteractiveDescendant(ev.target as Element | null, head)) return;
        headerHandlers.get(head)?.();
      });
      head.addEventListener('keydown', (ev) => {
        if (ev.target !== head) return;
        if (ev.key === ' ' || ev.key === 'Enter') {
          ev.preventDefault();
          headerHandlers.get(head)?.();
        }
      });

      const top = mkEl('div', 'imp-tasks-ws-top');
      const titleWrap = mkEl('div', 'imp-tasks-ws-title-wrap');
      const chev = mkEl('span', 'imp-tasks-chevron');
      chev.setAttribute('aria-hidden', 'true');
      chev.textContent = isOpen ? '▾' : '▸';
      const titleSpan = mkEl('span', 'imp-tasks-focus-title');
      setTaskInlineMarkdown(titleSpan, ws.title, mdOpts);
      titleWrap.append(chev, titleSpan);

      const pills = mkEl('div', 'imp-tasks-badges');
      if (ws.kind === 'thread' && ws.origin_thread) {
        const ch = ws.origin_thread.channel ?? 'main';
        pills.append(createRouteLink(doc, `#${ch}`, { view: 'chat', channel: ch, thread: ws.origin_thread.id }, (p) => navigateRoute(p), undefined, true));
      } else {
        const kindLabel = ws.kind === 'container' ? 'Goal' : ws.kind === 'chain' ? 'Chain' : 'Standalone';
        pills.append(createBadgeEl(doc, kindLabel, ws.kind === 'container' ? 'info' : 'neutral', 'outline'));
      }
      for (const area of ws.areas.slice(0, 3)) pills.append(createBadgeEl(doc, area, 'neutral', 'outline'));
      top.append(titleWrap, pills);

      const meta = mkEl('div', 'imp-tasks-ws-meta');
      const progWrap = mkEl('div', 'imp-tasks-rollup-row');
      const bar = mkEl('div', 'imp-tasks-seg-bar');
      bar.setAttribute('role', 'progressbar');
      bar.setAttribute('aria-valuemin', '0');
      bar.setAttribute('aria-valuemax', String(ws.total_count));
      bar.setAttribute('aria-valuenow', String(ws.done_count));
      if (ws.total_count > 0) {
        for (const st of SEG_STATUS_ORDER) {
          const cnt = ws.leaf_counts[st] ?? 0;
          if (cnt <= 0) continue;
          const seg = mkEl('span', 'imp-tasks-seg');
          seg.dataset['status'] = st;
          seg.style.setProperty('inline-size', `${Math.round((cnt / ws.total_count) * 1000) / 10}%`);
          bar.append(seg);
        }
      }
      const stats = mkEl('span', 'imp-tasks-rollup-stats');
      const wsBlocked = ws.leaf_counts['blocked'] ?? 0;
      stats.textContent = wsBlocked > 0
        ? `${ws.done_count}/${ws.total_count} done · ${formatTasksBlocked(wsBlocked)}`
        : `${ws.done_count}/${ws.total_count} done`;
      progWrap.append(bar, stats);

      const right = mkEl('div', 'imp-tasks-badges');
      for (const ag of ws.active_agents.slice(0, 3)) {
        right.append(createTaskPrincipalBadge(doc, ag, mdOpts, 'info', 'outline'));
      }
      if (ws.active_agents.length > 3) {
        right.append(createBadgeEl(doc, `+${ws.active_agents.length - 3}`, 'neutral', 'outline'));
      }
      if (ws.critical_blocker) {
        const cb = ws.critical_blocker;
        const tone = cb.attention_reason ? ATTENTION_BUCKET_META[cb.attention_reason].tone : 'danger';
        const badge = createBadgeEl(doc, formatCriticalBlockerLabel(cb), tone);
        badge.dataset['part'] = 'critical-blocker';
        if (cbBlocker) badge.title = cbBlocker.summary;
        right.append(badge);
      }
      meta.append(progWrap, right);
      head.append(top, meta);
      saveCardCache(headCacheId, { key: headKey, el: head, subEl: null, blockerEl: null, ageEl: null });
      return head;
    };

    const renderWorkstream = (ws: WorkstreamView): HTMLElement => {
      const isFocused = proj.focusedWorkstreamId === ws.id;
      const dag = openDags.get(ws.id);
      const isOpen = dag !== undefined;
      const sec = reuseShell(`e:ws:${ws.id}`, 'section', (el) => { el.dataset['workstreamId'] = ws.id; });
      const wantCls = isFocused ? 'imp-tasks-workstream is-focused' : 'imp-tasks-workstream';
      if (sec.className !== wantCls) sec.className = wantCls;
      if (sec.dataset['workstreamKind'] !== ws.kind) sec.dataset['workstreamKind'] = ws.kind;
      const toggleWs = (): void => {
        preserveScrollOnNextRender = true;
        pendingDeepLinkFocus = null;
        if (isOpen) {
          expandedWorkstreams.delete(ws.id);
          if (isFocused) { route = { ...route, focus: '' }; navigatePatch({ focus: '' }, true); }
        } else {
          expandedWorkstreams.add(ws.id);
          route = { ...route, focus: ws.id };
          navigatePatch({ focus: ws.id }, true);
        }
        renderAll();
      };
      const secKids: HTMLElement[] = [renderWsHead(ws, isOpen, toggleWs)];
      if (dag) {
        const body = mkEl('div', 'imp-tasks-ws-body', undefined, 'mini-dag');
        const bodyKids: HTMLElement[] = [];
        const rootTask = ws.kind === 'container' ? proj.byId.get(ws.id) : undefined;
        if (rootTask?.summary) {
          const sumEl = mkEl('div', 'imp-tasks-card-sub');
          setTaskInlineMarkdown(sumEl, rootTask.summary, mdOpts);
          bodyKids.push(sumEl);
        }
        const virtComps = dag.components.length > TASKS_VIRTUAL_THRESHOLD;
        const compsSid = `e:dc:${ws.id}`;
        const renderComp = (comp: DagComponent): HTMLElement => {
          const parentRef = virtComps
            ? { parentSectionId: compsSid, parentItemKey: comp.key }
            : (virtWs ? { parentSectionId: wsSid, parentItemKey: ws.id } : {});
          if (comp.isLinear) {
            const rail = mkEl('div', 'imp-tasks-dag-chain');
            comp.waves.forEach((w, idx) => {
              if (idx > 0) {
                const arr = mkEl('span', 'imp-tasks-dag-arrow');
                arr.setAttribute('aria-hidden', 'true');
                arr.textContent = '\u2192';
                rail.append(arr);
              }
              rail.append(renderDagNode(w.nodes[0]!, proj.focusedTaskId, false));
            });
            return rail;
          }
          if (comp.hasEdges) {
            const wavesEl = mkEl('div', 'imp-tasks-dag-waves');
            comp.waves.forEach((w, idx) => {
              if (idx > 0) {
                const arr = mkEl('span', 'imp-tasks-dag-arrow');
                arr.setAttribute('aria-hidden', 'true');
                arr.textContent = '\u2192';
                wavesEl.append(arr);
              }
              const col = mkEl('div', 'imp-tasks-dag-wave');
              col.dataset['wave'] = String(w.index);
              const wh = mkEl('div', 'imp-tasks-section-label', w.label);
              const colKids: HTMLElement[] = [wh];
              appendMaybeVirtual(colKids, w.nodes.length > TASKS_VIRTUAL_THRESHOLD, {
                id: `e:dw:${ws.id}:${comp.key}:${w.index}`,
                items: w.nodes,
                keyFor: (n) => n.task.id,
                render: (n) => renderDagNode(n, proj.focusedTaskId, true),
                estimateSize: EST_DAG_NODE_PX,
                gap: 'sm',
                ...parentRef,
              });
              col.append(...colKids);
              wavesEl.append(col);
            });
            return wavesEl;
          }
          const list = mkEl('div', 'imp-tasks-dag-list');
          const nodes = comp.waves[0]?.nodes ?? [];
          const listKids: HTMLElement[] = [];
          appendMaybeVirtual(listKids, virtDag && nodes.length > TASKS_VIRTUAL_THRESHOLD, {
            id: `e:dl:${ws.id}:${comp.key}`,
            items: nodes,
            keyFor: (n) => n.task.id,
            render: (n) => renderDagNode(n, proj.focusedTaskId, false),
            estimateSize: EST_DAG_NODE_PX,
            gap: 'sm',
            ...parentRef,
          });
          list.append(...listKids);
          return list;
        };
        appendMaybeVirtual(bodyKids, virtComps, {
          id: compsSid,
          items: dag.components,
          keyFor: (c) => c.key,
          render: renderComp,
          estimateSize: EST_DAG_COMP_PX,
          ...(virtWs ? { parentSectionId: wsSid, parentItemKey: ws.id } : {}),
        });

        if (dag.externalStubs.length > 0) {
          const extRow = mkEl('div', 'imp-tasks-chip-row');
          for (const st of dag.externalStubs) {
            if (st.missing) {
              const span = mkEl('span', 'imp-tasks-dep-stub', st.stub ?? `Missing prereq (${st.id})`);
              extRow.append(span);
            } else {
              const btn = mkEl('button', 'imp-tasks-ext-stub');
              btn.dataset['peerId'] = st.id;
              btn.textContent = `\u2197 ${st.id}${st.peerWorkstreamTitle ? ` \u00b7 ${st.peerWorkstreamTitle}` : ''}`;
              btn.addEventListener('click', () => focusInExplore(st.peerWorkstreamId ?? st.id));
              extRow.append(btn);
            }
          }
          bodyKids.push(extRow);
        }

        if (dag.relatesTo.length > 0 || dag.originLinks.length > 0 || rootTask) {
          const foot = mkEl('div', 'imp-tasks-dag-footer');
          if (rootTask) {
            foot.append(createBtnEl(doc, 'Inspect container', { variant: 'ghost', onClick: () => openTaskDrawer(rootTask.id, `ws:${ws.id}`) }));
          }
          for (const rel of dag.relatesTo.slice(0, 4)) {
            foot.append(createBtnEl(doc, `relates: ${rel.id}`, { variant: 'ghost', onClick: () => openTaskDrawer(rel.id) }));
          }
          for (const o of dag.originLinks.slice(0, 2)) {
            if (o.exists && !o.deleted && (o.thread_id || o.channel)) {
              const ch = o.channel ?? 'main';
              foot.append(createRouteLink(doc, `from #${ch}`, { view: 'chat', channel: ch, thread: o.thread_id ?? o.id }, (p) => navigateRoute(p)));
            }
          }
          if (foot.childNodes.length > 0) bodyKids.push(foot);
        }
        body.append(...bodyKids);
        secKids.push(body);
      }
      reconcileTaskElements(sec, secKids);
      return sec;
    };

    appendMaybeVirtual(rootKids, virtWs, {
      id: wsSid,
      items: proj.workstreams,
      keyFor: (ws) => ws.id,
      render: renderWorkstream,
      estimateSize: EST_WORKSTREAM_ROW_PX,
      gap: 'lg',
    });
    reconcileTaskElements(contentEl, rootKids);
    return 'content';
  }

  function syncNodeSelection(el: HTMLElement): void {
    const tid = el.dataset['taskId'];
    if (tid !== undefined) {
      const sel = Boolean(route.task) && tid === route.task;
      if (el.classList.contains('is-selected') !== sel) el.classList.toggle('is-selected', sel);
    }
    const nk = el.dataset['navKey'];
    if (nk !== undefined) {
      if (cursorKey && nk === cursorKey) {
        if (el.dataset['cursor'] !== 'true') el.dataset['cursor'] = 'true';
      } else if (el.dataset['cursor'] !== undefined) {
        delete el.dataset['cursor'];
      }
    }
  }

  function syncSelectionIn(scope: HTMLElement): void {
    syncNodeSelection(scope);
    for (const el of scope.querySelectorAll<HTMLElement>('[data-task-id]')) syncNodeSelection(el);
    for (const el of scope.querySelectorAll<HTMLElement>('[data-nav-key]')) syncNodeSelection(el);
  }

  function syncSelectionAndCursor(): void {
    syncSelectionIn(contentEl);
  }

  function computeGlobalProjection(viewer: string | undefined): GlobalViewProjection {
    const s = getEffectiveSummary();
    return projectGlobalView(tasks, {
      doneTasks,
      proposals,
      triageItems,
      inboxItems,
      pendingApprovals,
      mergeTrain: getMergeTrain(),
      summaryCounts: s ? {
        stageCounts: s.stageCounts ?? null,
        runningCount: s.runningCount ?? null,
        done30mCount: s.done30mCount ?? null,
        done24hCount: s.done24hCount ?? null,
      } : null,
      filter: route,
      focus: route.focus,
      ...(viewer ? { viewerHandle: viewer } : {}),
    });
  }

  function computeExploreProjection(viewer: string | undefined): ExploreViewProjection {
    return projectExploreView(tasks, {
      ...(serverWorkstreams !== undefined ? { workstreams: serverWorkstreams } : {}),
      ...(serverCompletedWsCount !== undefined ? { completedWorkstreamCount: serverCompletedWsCount } : {}),
      filter: route,
      focus: route.focus,
      ...(viewer ? { viewerHandle: viewer } : {}),
    });
  }

  function syncFilterUi(allNeedsYou: NeedsYouBuckets): void {
    const state = currentFilterState();
    const s = getEffectiveSummary();
    const nextShortcuts = buildTaskFilterShortcuts(tasks, allNeedsYou, state, {
      ...(serverCompletedWsCount !== undefined ? { completedWorkstreamCount: serverCompletedWsCount } : {}),
      stageCounts: s?.stageCounts ?? null,
    });
    for (const id of ['global', 'explore', 'pipeline'] as const) {
      const want = latchedTab === id ? 'true' : 'false';
      if (soloTabBtns[id].getAttribute('aria-selected') !== want) {
        soloTabBtns[id].setAttribute('aria-selected', want);
      }
    }
    untrack(() => {
      if (route.q !== lastSyncedQ) {
        lastSyncedQ = route.q;
        if (searchDebounce === null && filterBox.value !== route.q && doc.activeElement !== filterBox.inputElement) {
          filterBox.value = route.q;
        }
      }
      if (!lastShortcuts || !sameTaskValue(lastShortcuts, nextShortcuts)) {
        lastShortcuts = nextShortcuts;
        filterBox.shortcuts = nextShortcuts;
      }
    });
    const nextActive = latchedTab === 'pipeline'
      ? Boolean(route.stage || route.scope || route.q.trim())
      : hasActiveTaskViewFilter(state);
    const nextHasTask = Boolean(route.task);
    batch(() => {
      if (hasFilterSig.peek() !== nextActive) hasFilterSig.value = nextActive;
      if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
      if (activeTabSig.peek() !== latchedTab) activeTabSig.value = latchedTab;
    });
  }

  const fillBoardLoadingSlot = (slot: HTMLElement, ready: boolean): void =>
    fillSkeletonSlot(doc, slot, ready, ['head', 'row', 'row', 'row']);
  const skel = createSkeletonGate(sig, () => loading, () => {
    const slot = contentEl.querySelector<HTMLElement>('.imp-tasks-loading-slot');
    if (slot) { shell.dataset['loadState'] = 'skeleton'; fillBoardLoadingSlot(slot, true); }
  });

  function syncProfileContext(viewer: string | undefined): void {
    const seqPart = hasStoreOverlay ? (syncSig?.peek().storeEpoch ?? 0) : 0;
    const profileCacheKey = `${dataRev?.tasksRev ?? 0}:${dataRev?.doneRev ?? 0}:${dataRev?.proposalsRev ?? 0}:${overlayGen}:${seqPart}:${viewer ?? ''}`;
    if (!hasPassiveStoreOverlay && profileCacheKey === lastProfileCacheKey) return;
    lastProfileCacheKey = profileCacheKey;
    const allForProfile = doneTasks.length > 0 ? [...tasks, ...doneTasks] : tasks;
    if (allForProfile.length > 0) storeReader.ensureHydrated(allForProfile.map((t) => t.id));
    currentTaskIndex = buildTaskIndex(allForProfile);
    const nextPrincipals = new Map<string, ResolvedTaskPrincipals>();
    const overlayBlockerParts: string[] = [];
    const probes = new Set<string>();
    for (const t of allForProfile) {
      const ov = hasStoreOverlay ? storeReader.readOverlay(t.id) : undefined;
      const pr = resolveTaskPrincipals(t, ov);
      nextPrincipals.set(t.id, pr);
      if (hasStoreOverlay) collectTaskProbeHandles(t, pr, probes);
      if (t.status === 'blocked' && !t.blocker && ov?.body) {
        const b = resolveTaskBlocker(t, { byId: currentTaskIndex, viewerHandle: viewer, overlayBody: ov.body });
        if (b) overlayBlockerParts.push(`${t.id}:${b.category}:${b.summary}`);
      } else if (t.attention?.reason === 'stalled' && !t.attention.stall?.cause && ov?.body) {
        const sd = resolveTaskStallDiagnosis(t, t.attention, { overlayBody: ov.body });
        if (sd?.cause) overlayBlockerParts.push(`${t.id}:stall:${sd.cause}`);
      } else if (t.auto_handling && !t.auto_handling.stall?.cause && ov?.body) {
        const ad = resolveTaskAutoHandlingDiagnosis(t, t.auto_handling, { overlayBody: ov.body });
        if (ad?.cause) overlayBlockerParts.push(`${t.id}:auto:${ad.cause}`);
      }
    }
    if (hasStoreOverlay) {
      for (const p of proposals) {
        if (p.title.includes('@')) {
          const text = p.title.includes('\\n') ? normalizeTaskMarkdown(p.title) : p.title;
          for (const sp of splitTaskMentionSpans(text)) {
            if (sp.kind === 'mention' && !sp.target.includes(':')) probes.add(sp.target);
          }
        }
      }
    }
    if (!sameTaskPrincipalsMap(currentPrincipals, nextPrincipals)) principalsRev += 1;
    currentPrincipals = nextPrincipals;
    currentOverlayBlockerSig = overlayBlockerParts.join('\x01');
    currentProfileCtx = collectTaskProfileContext({
      viewerHandle: viewer,
      actors: storeReader.getActors(),
      tasks: allForProfile,
      lookupKind: (h) => storeReader.lookupKind(h),
    });
    currentProfileSig = taskProfileContextSig(currentProfileCtx, hasStoreOverlay ? probes : undefined);
  }

  function renderBody(viewer: string | undefined): void {
    syncProfileContext(viewer);

    const forceTerminal = latchedTab === 'global' && needsTerminalTaskFetch(route.status, route.q, route.filter);
    const waitingTerminal = forceTerminal && !loadedTerminal;
    const curModeKey = fetchModeKey(latchedTab, route);
    const waitingMode = loading && loadedModeKey !== curModeKey && !isOffline();
    const hasItems = tasks.length > 0 || proposals.length > 0 || triageItems.length > 0 || inboxItems.length > 0 || pendingApprovals.length > 0;
    const waitingExplore = latchedTab === 'explore'
      && waitingMode
      && (
        (tasks.length === 0 && serverWorkstreams === undefined)
        || computeExploreProjection(viewer).workstreams.length === 0
      );
    const showLoading = loading && ((!hasLoadedData && !hasItems) || (waitingTerminal && !isOffline()) || waitingExplore);
    const preState = resolveTasksLoadState({
      waitingUncached: showLoading,
      skeletonReady: skel.ready(),
      offlineUncached,
      hasError: errorMsg !== null,
      hasLoadedData,
      hasItems,
    });
    const showOffline = preState === 'offline';
    const showErrorOnly = preState === 'error';
    skel.sync(showLoading);
    if (showLoading) {
      if (shell.getAttribute('aria-busy') !== 'true') shell.setAttribute('aria-busy', 'true');
    } else if (shell.hasAttribute('aria-busy')) {
      shell.removeAttribute('aria-busy');
    }
    const viewKey = `${latchedTab}\0${route.focus}\0${route.scope}\0${route.status}\0${route.filter}\0${route.q}`;
    const s = getEffectiveSummary();
    const deferMs = getDeferMs();
    const summaryTuple: readonly unknown[] = [
      s?.runningCount, s?.done30mCount, s?.done24hCount, s?.stageCounts, getMergeTrain(), deferMs,
    ];
    if (!lastBodySummaryTuple || !sameTaskValue(lastBodySummaryTuple, summaryTuple)) {
      lastBodySummaryTuple = summaryTuple;
      bodySummaryRev += 1;
    }
    const uiSig = [
      sortedSetKey(collapsedStages),
      todoExpandedOverride === null ? '' : (todoExpandedOverride ? '1' : '0'),
      autoHandlingExpanded ? '1' : '0',
      sortedSetKey(expandedBatches),
      sortedSetKey(expandedWorkstreams),
      sortedSetKey(expandedTriageIds),
      sortedSetKey(inFlightTriageTokens),
      String(deferMs),
      listNudgeEnabled ? '1' : '0',
      sortedSetKey(inFlightApprovalIds),
      achievedOpen ? '1' : '0',
      doneLoading ? '1' : '0',
      doneLoaded ? '1' : '0',
      doneNextCursorTs == null ? '' : String(doneNextCursorTs),
      doneNextCursorId ?? '',
    ].join('\x02');
    const focusWait = latchedTab === 'explore' && Boolean(route.focus) && waitingMode ? 1 : 0;
    // `route.task`, `openDecideKeys`, and `inFlightBoardActions` are excluded so drawer, Decide, and busy updates stay in place.
    const bodyKey = `${showLoading ? 1 : 0}\0${showOffline ? 1 : 0}\0${showErrorOnly ? 1 : 0}\0${focusWait}\0${olderOfflineUncached ? 1 : 0}\0${viewKey}\0${viewer ?? ''}\0${startOfLocalDayMs(Date.now())}\0${currentProfileSig}\0${principalsRev}\0${currentOverlayBlockerSig}\0${bodySummaryRev}\0${uiSig}\0${dataSig}`;
    if (bodyKey === lastBodyKey) {
      preserveScrollOnNextRender = false;
      if (showLoading) {
        if (shell.dataset['loadState'] !== preState) shell.dataset['loadState'] = preState;
        const slot = contentEl.querySelector<HTMLElement>('.imp-tasks-loading-slot');
        if (slot) fillBoardLoadingSlot(slot, skel.ready());
      }
      syncSelectionAndCursor();
      for (const [el, ts] of ageMap) {
        const nextAge = formatRelativeAge(ts);
        if (el.textContent !== nextAge) el.textContent = nextAge;
      }
      syncNudgeBtns();
      return;
    }

    const sameView = viewKey === lastViewKey;
    const keepScroll = sameView || preserveScrollOnNextRender;
    if (sameView && inFlightBoardActions.size === 0 && inFlightTriageTokens.size === 0) {
      if (deferOnOpenSelect(contentEl, sig, () => deferredRender, (v) => { deferredRender = v; }, renderAll)) return;
    }
    deferredRender = false;
    preserveScrollOnNextRender = false;
    lastBodyKey = bodyKey;
    lastViewKey = viewKey;
    searchVersion.value = searchVersion.peek() + 1;
    const prevScroll = scrollEl.scrollTop ?? 0;
    const prevAnchors = keepScroll && prevScroll > 0 ? virtHost.captureAnchors() : [];
    if (sameView && !forceTerminal) {
      const prevAchieved = contentEl.querySelector('.imp-tasks-achieved') as HTMLDetailsElement | null;
      if (prevAchieved) achievedOpen = Boolean(prevAchieved.open);
    }
    const prevFocus = doc.activeElement instanceof HTMLElement && contentEl.contains(doc.activeElement)
      ? doc.activeElement
      : null;
    const prevFocusNavKey = (prevFocus?.closest?.('[data-nav-key]') as HTMLElement | null | undefined)?.dataset['navKey'] ?? null;
    ageMap.clear();
    nextCardCache = new Map();
    nextApprovalCardCache = new Map();
    nextShellCache = new Map();
    navEntries = [];
    navByKey = new Map();
    visibleNeedsYouTaskIds = [];
    inBodyRender = true;

    const finishNonContent = (state: string, kids: readonly HTMLElement[]): void => {
      if (shell.dataset['loadState'] !== state) shell.dataset['loadState'] = state;
      virtHost.clear();
      reconcileTaskElements(contentEl, kids);
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      shellCache = nextShellCache;
      inBodyRender = false;
    };

    if (showLoading) {
      const slot = mkEl('div', 'imp-tasks-loading-slot', undefined, 'board-loading');
      slot.setAttribute('aria-hidden', 'true');
      fillBoardLoadingSlot(slot, skel.ready());
      finishNonContent(preState, [slot]);
      return;
    }

    if (showOffline) {
      finishNonContent('offline', [
        createOfflineStateCard(
          doc,
          'Tasks not cached yet',
          'Tasks have not been cached on this device yet. Reconnect to load them.',
        ),
      ]);
      return;
    }

    if (showErrorOnly) {
      finishNonContent('error', []);
      return;
    }

    try {
      virtHost.beginPass();
      const nextState = latchedTab === 'explore'
        ? renderExploreView(computeExploreProjection(viewer), waitingMode)
        : renderGlobalView(computeGlobalProjection(viewer), viewer);
      if (shell.dataset['loadState'] !== nextState) shell.dataset['loadState'] = nextState;
      pinNavKey(prevFocusNavKey);
      virtHost.commit({ sameView: keepScroll, prevScroll, anchors: prevAnchors });
    } finally {
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      shellCache = nextShellCache;
      inBodyRender = false;
    }
    syncSelectionAndCursor();
    flushTaskMarkdown(contentEl);
    if (!virtHost.hasSections() && keepScroll && prevScroll > 0 && scrollEl.scrollTop !== prevScroll) {
      scrollEl.scrollTop = prevScroll;
    }
    if (prevFocus && prevFocus.isConnected && doc.activeElement !== prevFocus) {
      prevFocus.focus({ preventScroll: true });
    } else if (prevFocus && !prevFocus.isConnected && prevFocus.dataset['navKey']) {
      const repl = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(prevFocus.dataset['navKey'])}"]`);
      if (repl && !isTaskNodeHidden(repl, contentEl)) repl.focus({ preventScroll: true });
    }
  }

  type LazyPipelineCtrl = import('./tasks_pipeline.js').TasksPipelineController;
  let pipelineCtrl: LazyPipelineCtrl | null = null;
  let pipelineLoadPromise: Promise<LazyPipelineCtrl | null> | null = null;
  let pipelineLoadFailed = false;
  const currentPipelineRoute = (): import('./tasks_pipeline.js').PipelineRouteInput => ({
    window: normalizePipelineWindow(route.window),
    stage: normalizePipelineStageParam(route.stage),
    scope: route.scope,
    focus: route.focus,
    q: route.q,
    task: route.task,
    section: route.section ?? '',
  });
  function ensurePipelineCtrl(autoLoad = true): Promise<LazyPipelineCtrl | null> {
    if (pipelineCtrl) return Promise.resolve(pipelineCtrl);
    if (pipelineLoadPromise) return pipelineLoadPromise;
    pipelineLoadFailed = false;
    pipelineLoadPromise = import('./tasks_pipeline.js')
      .then((mod) => {
        pipelineLoadPromise = null;
        if (sig.aborted) return null;
        pipelineCtrl = mod.mountTasksPipeline({
          doc,
          container: contentEl,
          client,
          signal: sig,
          getScope: () => getScope(),
          getOfflineCache: () => getCache(),
          isOffline: () => isOffline(),
          isAuthRequired: () => isTasksSyncAuthRequired(syncSig?.peek()),
          isMobile: () => isMobileSig.peek(),
          isActive: () => inTasksSig.peek() && latchedTab === 'pipeline',
          onNavigatePatch: (patch, replace) => {
            navigatePatch(patch as Partial<Record<keyof TasksBoardRouteParams, string>>, replace ?? true);
          },
          onNavigateUrl: (url) => {
            if (typeof host?.navigate === 'function') {
              const u = new URL(url, 'http://imp.local');
              const p: Record<string, string> = {};
              u.searchParams.forEach((v, k) => { p[k] = v; });
              host.navigate(p);
            } else if (win) {
              win.location.assign(url);
            }
          },
          onOpenTask: (taskId) => {
            lastLocalOpenedTask = taskId;
            route = { ...route, tab: 'pipeline', task: taskId };
            navigatePatch({
              tab: 'pipeline',
              task: taskId,
              ...(route.window ? { window: route.window } : {}),
              ...(route.stage ? { stage: route.stage } : {}),
            });
            renderAll();
          },
          onStateChange: (st) => {
            if (latchedTab === 'pipeline' && shell.dataset['loadState'] !== st) {
              shell.dataset['loadState'] = st;
            }
          },
          onSearchInvalidate: () => {
            searchVersion.value += 1;
          },
        });
        if (autoLoad) {
          pipelineCtrl.syncRoute(currentPipelineRoute(), { reload: true });
          if (latchedTab === 'pipeline' && inTasksSig.peek()) renderAll();
        }
        return pipelineCtrl;
      })
      .catch((err: unknown) => {
        pipelineLoadPromise = null;
        pipelineLoadFailed = true;
        if (!sig.aborted && latchedTab === 'pipeline') {
          errorMsg = err instanceof Error && err.message ? err.message : 'Failed to load pipeline tab.';
          renderAll();
        }
        return null;
      });
    return pipelineLoadPromise;
  }

  function renderAll(): void {
    const viewer = getViewer();
    if (latchedTab === 'pipeline') {
      pipelineCtrl?.setActive(inTasksSig.peek());
      pipelineCtrl?.syncMobile(isMobileSig.peek());
      syncFilterUi(cachedNeedsYou ?? buildNeedsYou([], {}));
      renderBanner();
      virtHost.clear();
      lastBodyKey = '';
      if (pipelineCtrl) {
        pipelineCtrl.syncRoute(currentPipelineRoute());
        reconcileTaskElements(contentEl, [pipelineCtrl.root]);
        const pst = pipelineCtrl.getLoadState();
        if (shell.dataset['loadState'] !== pst) shell.dataset['loadState'] = pst;
      } else {
        if (shell.dataset['loadState'] !== 'quiet') shell.dataset['loadState'] = 'quiet';
        reconcileTaskElements(contentEl, []);
        if (inTasksSig.peek() && !pipelineLoadFailed && !isTasksSyncAuthRequired(syncSig?.peek())) {
          void ensurePipelineCtrl(true);
        }
      }
      syncInlineDrawer();
      return;
    }
    pipelineCtrl?.setActive(false);
    const nyKey = `${dataRev?.tasksRev ?? 0}:${dataRev?.proposalsRev ?? 0}:${dataRev?.triageRev ?? 0}:${dataRev?.inboxRev ?? 0}:${dataRev?.approvalsRev ?? 0}:${viewer ?? ''}:${Math.floor(Date.now() / 5_000)}`;
    if (!cachedNeedsYou || cachedNeedsYouKey !== nyKey) {
      cachedNeedsYouKey = nyKey;
      cachedNeedsYou = buildNeedsYou(tasks, {
        proposals,
        triageItems,
        inboxItems,
        pendingApprovals,
        ...(viewer ? { viewerHandle: viewer } : {}),
      });
    }
    syncFilterUi(cachedNeedsYou);
    renderBanner();
    renderBody(viewer);
    flushPendingDeepLink();
    syncInlineDrawer();
    scheduleIdlePrefetch();
  }

  function applyColdSummaryTabIfNeeded(summary: TasksSummarySnapshot | null): boolean {
    if (tabLatched || userPickedTab || summary === null) return false;
    const prev = latchedTab;
    latchedTab = resolveInitialTasksTab(route.tab, getEffectiveDefaultTab(summary), summary, route.focus);
    tabLatched = true;
    return latchedTab !== prev;
  }

  function syncDataRevision(): void {
    dataRev = diffTasksBoardRevision(dataRev, {
      tasks,
      doneTasks,
      proposals,
      triageItems,
      inboxItems,
      pendingApprovals,
      workstreams: serverWorkstreams,
      completedWorkstreamCount: serverCompletedWsCount,
      pendingById,
    });
    dataSig = dataRev.sig;
  }

  function recomputeTasks(): void {
    const patchedBase = pendingTaskPatches.size > 0
      ? baseTasks.map((r) => {
          const pp = pendingTaskPatches.get(r.id);
          return pp ? pp.patch(r) : r;
        })
      : baseTasks;
    const projected = applyTasksOutboxOverlay(patchedBase, baseProposals, peekTasksOutbox(outboxState));
    tasks = projected.tasks;
    proposals = hiddenProposals.size > 0
      ? projected.proposals.filter((p) => !hiddenProposals.has(p.id))
      : projected.proposals;
    triageItems = hiddenTriage.size > 0
      ? baseTriageItems.filter((it) => !hiddenTriage.has(it.id))
      : baseTriageItems;
    inboxItems = hiddenInbox.size > 0 || inFlightApprovalIds.size > 0
      ? baseInboxItems.filter((ib) => !hiddenInbox.has(ib.id) && !inFlightApprovalIds.has(ib.id))
      : baseInboxItems;
    pendingApprovals = inFlightApprovalIds.size > 0
      ? basePendingApprovals.filter((ap) => !inFlightApprovalIds.has(ap.id))
      : basePendingApprovals;
    pendingById = projected.pendingById;
    nudgeAtById.clear();
    for (const r of tasks) {
      if (typeof r.last_nudged_at_ms === 'number' && r.last_nudged_at_ms > 0) nudgeAtById.set(r.id, r.last_nudged_at_ms);
    }
    armNudgeTimer();
    syncDataRevision();
  }

  async function loadDone(append: boolean): Promise<void> {
    if (sig.aborted || isOffline()) return;
    doneReqAc?.abort();
    doneReqAc = new AbortController();
    const callSig = AbortSignal.any([sig, doneReqAc.signal]);
    const startedEpoch = getTasksCacheEpoch(client);
    doneLoading = true;
    renderAll();
    try {
      const storeId = getStoreId();
      const cache = getCache();
      const scope = getScope(storeId, cache);
      const url = buildTasksListUrl({
        view: 'all',
        status: 'done',
        scope: 'leaves',
        includeProposals: false,
        limit: DONE_PAGE_LIMIT,
        ...(append && doneNextCursorTs != null && doneNextCursorId
          ? { cursorTs: doneNextCursorTs, cursorId: doneNextCursorId }
          : {}),
        ...(storeId ? { storeId } : {}),
      });
      const res = await singleFlightTasksGet(client, url, { scope, cache, signal: callSig });
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      const parsed = parseTasksListResponse(res.raw);
      if (!parsed) throw new Error('Invalid completed tasks payload');
      const incoming = parsed.tasks.filter((t) => t.status === 'done');
      if (append) {
        const merged = new Map(doneTasks.map((t) => [t.id, t]));
        for (const t of incoming) merged.set(t.id, t);
        doneTasks = [...merged.values()];
      } else {
        doneTasks = incoming;
      }
      doneNextCursorTs = parsed.next_cursor_ts;
      doneNextCursorId = parsed.next_cursor_id;
      doneLoaded = true;
      doneLoading = false;
      syncDataRevision();
      renderAll();
    } catch (err: unknown) {
      if (callSig.aborted) return;
      doneLoading = false;
      if (!isOffline() && !isTaskNetworkError(err)) {
        errorMsg = err instanceof Error ? err.message : String(err);
      }
      renderAll();
    }
  }

  function resetBoardState(): void {
    baseTasks = []; baseProposals = []; baseTriageItems = []; triageItems = [];
    baseInboxItems = []; inboxItems = []; basePendingApprovals = []; pendingApprovals = [];
    expandedTriageIds.clear(); resolvedApprovalGen.clear(); inFlightApprovalIds.clear(); inFlightBoardActions.clear();
    inFlightTriageTokens.clear(); pendingTaskPatches.clear(); hiddenTriage.clear(); hiddenProposals.clear(); hiddenInbox.clear();
    boardToasts.clear();
    localTaskPatches.clear(); openDecideKeys.clear(); replyDrafts.clear();
    autoHandlingExpanded = false;
    approvalMutationGen += 1; storeGen += 1; taskMutationGen += 1;
    hasLoadedData = false; loading = false; offlineUncached = false; olderOfflineUncached = false;
    errorMsg = null; nextCursorTs = null; nextCursorId = null; totalTasks = null;
    fetchedSummary = null; fetchedSummaryRaw = undefined; fetchedSummaryEtag = null;
    loadedTerminal = false; loadedModeKey = ''; loadedPageKey = '';
    loadedPageRaw = undefined; loadedPageEtag = null;
    doneTasks = []; doneLoaded = false; doneLoading = false;
    doneNextCursorTs = null; doneNextCursorId = null;
    doneReqAc?.abort(); doneReqAc = null;
    listMergeTrain = null; listDefaultDeferMs = null; listNudgeEnabled = true;
    serverWorkstreams = undefined; serverCompletedWsCount = undefined;
    lastBodyKey = ''; lastBannerKey = '';
    dataRev = null; lastProfileCacheKey = ''; cachedNeedsYou = null; cachedNeedsYouKey = '';
    visibleNeedsYouTaskIds = [];
    prefetcher.cancelAll(true);
    lastBodySummaryTuple = null; lastShortcuts = null;
    cardCache.clear(); approvalCardCache.clear(); shellCache.clear(); ageMap.clear();
    navEntries = []; navByKey = new Map();
    virtHost.clear();
    skel.clear();
    reloadT.cancel();
    pipelineCtrl?.resetForScopeChange();
    recomputeTasks();
  }

  const raceAbortNull = <T,>(p: Promise<T | null>, s: AbortSignal): Promise<T | null> =>
    s.aborted ? Promise.resolve(null) : new Promise((resolve) => {
      const done = (v: T | null): void => { s.removeEventListener('abort', onAbort); resolve(v); };
      const onAbort = (): void => resolve(null);
      s.addEventListener('abort', onAbort, { once: true });
      p.then(done, () => done(null));
    });

  async function load(append: boolean, lOpts: { readonly trailing?: boolean; readonly bypassEtag?: boolean } = {}): Promise<void> {
    if (sig.aborted) return;
    const initSync = syncSig?.peek();
    const cache = getCache();
    if (isTasksSyncAuthRequired(initSync)) { clearTasksMemoryCache(client, 'auth', cache); return; }
    const storeId = initSync?.storeId;
    const scope = getScope(storeId, cache);
    if (scope.key !== lastScopeKey) {
      lastScopeKey = scope.key;
      syncTasksCacheScope(client, scope);
      cancelActiveLoad();
      resetBoardState();
      syncTracker.reset(initSync ?? null);
    } else {
      syncTasksCacheScope(client, scope);
    }
    if (latchedTab === 'pipeline' && !append) {
      const ctrl = await ensurePipelineCtrl(false);
      if (ctrl && !sig.aborted && latchedTab === 'pipeline' && !isTasksSyncAuthRequired(syncSig?.peek())) {
        ctrl.setActive(inTasksSig.peek());
        ctrl.syncRoute(currentPipelineRoute(), { reload: false });
        reconcileTaskElements(contentEl, [ctrl.root]);
        await ctrl.refresh({ force: true, ...(lOpts.bypassEtag ? { bypassEtag: true } : {}) });
        renderAll();
      }
      return;
    }
    const isExplore = latchedTab === 'explore';
    const includeTerminal = !isExplore && needsTerminalTaskFetch(route.status, route.q, route.filter);
    const includeCompleted = isExplore && parseTaskFilterTokens(route.filter).completed;
    const includeArchived = isExplore ? wantsArchived(route.status, route.q) : includeTerminal;
    const modeKey = fetchModeKey(latchedTab, route);
    const loadKey = `${scope.key}\0${modeKey}`;
    const offline = initSync?.phase === 'offline';
    const curSeq = boardDeltaGen;
    const curMutGen = getTasksMutationGen(client);
    if (!append && !offline && reqAc && !reqAc.signal.aborted && reqScopeKey === loadKey) {
      const wantTrailing = Boolean(lOpts.trailing || lOpts.bypassEtag || reloadQ.isPending())
        || curSeq !== reqSeq
        || curMutGen !== reqMutGen;
      if (!wantTrailing && reqPromise) return reqPromise;
      return reloadQ.enqueue(lOpts.bypassEtag);
    }
    cancelActiveLoad();
    const myAc = new AbortController();
    reqAc = myAc;
    reqScopeKey = append ? null : loadKey;
    reqSeq = curSeq;
    reqMutGen = curMutGen;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const cursor = append && nextCursorTs != null && nextCursorId
      ? { beforeTs: nextCursorTs, beforeId: nextCursorId }
      : null;
    const exploreFocus = isExplore && route.focus && !isBatchFocus(route.focus) ? route.focus : '';
    const baseFilterKey = tasksListFilterKey(includeArchived, scope.storeId);
    const filterKey = isExplore
      ? `${baseFilterKey}&mode=explore&completed=${includeCompleted ? '1' : '0'}${exploreFocus ? `&focus=${exploreFocus}` : ''}`
      : baseFilterKey;
    const scopeKey = tasksListScopeKey(filterKey);
    const pageKey = tasksListPageKey(filterKey, 500, cursor);
    const summaryKey = tasksSummaryCacheKey(scope.storeId);
    const startedEpoch = getTasksCacheEpoch(client);
    const startedMutGen = curMutGen;
    const startedApprovalGen = approvalMutationGen;
    const startedTaskGen = taskMutationGen;
    const applyParsed = (
      parsed: NonNullable<ReturnType<typeof parseTasksListResponse>>,
      fromNetwork: boolean,
    ): boolean => {
      const patchRow = (row: TaskRow): TaskRow => {
        const lp = localTaskPatches.get(row.id);
        if (!lp || (fromNetwork && lp.gen <= startedTaskGen)) return row;
        return lp.row;
      };
      if (append) {
        const merged = new Map(baseTasks.map((t) => [t.id, t]));
        for (const t of parsed.tasks) merged.set(t.id, patchRow(t));
        baseTasks = [...merged.values()];
      } else {
        baseTasks = localTaskPatches.size > 0 ? parsed.tasks.map(patchRow) : parsed.tasks;
        if (fromNetwork) {
          for (const [id, lp] of [...localTaskPatches.entries()]) {
            if (lp.gen <= startedTaskGen) localTaskPatches.delete(id);
          }
        }
        baseProposals = parsed.proposals;
        baseTriageItems = parsed.triage_items;
        if (fromNetwork) {
          pruneSettledHides(hiddenProposals, startedTaskGen);
          pruneSettledHides(hiddenTriage, startedTaskGen);
          pruneSettledHides(hiddenInbox, startedTaskGen);
        }
        const keepApproval = (id: string): boolean => {
          const rGen = resolvedApprovalGen.get(id);
          if (rGen === undefined) return true;
          return fromNetwork && rGen <= startedApprovalGen;
        };
        baseInboxItems = parsed.inbox_items.filter((ib) => keepApproval(ib.id));
        basePendingApprovals = parsed.pending_approvals.filter((ap) => keepApproval(ap.id));
        if (fromNetwork) {
          for (const [id, rGen] of [...resolvedApprovalGen.entries()]) {
            if (rGen <= startedApprovalGen) resolvedApprovalGen.delete(id);
          }
        }
        listMergeTrain = parsed.merge_train;
        listDefaultDeferMs = parsed.default_defer_ms;
        listNudgeEnabled = parsed.nudge_enabled !== false;
        serverWorkstreams = isExplore ? parsed.workstreams : undefined;
        if (parsed.completed_workstream_count !== undefined) {
          serverCompletedWsCount = parsed.completed_workstream_count;
        } else if (!isExplore) {
          serverCompletedWsCount = undefined;
        }
      }
      hasLoadedData = true;
      loadedModeKey = modeKey;
      loadedTerminal = includeTerminal;
      offlineUncached = false;
      olderOfflineUncached = false;
      totalTasks = parsed.total;
      nextCursorTs = parsed.next_cursor_ts;
      nextCursorId = parsed.next_cursor_id;
      recomputeTasks();
      return applyColdSummaryTabIfNeeded(getEffectiveSummary());
    };

    if (!append && !offline) syncTracker.markFetchStarted();
    prefetcher.deferIdle();

    let resolveReq = (): void => {};
    reqPromise = new Promise<void>((r) => { resolveReq = r; });
    try {
      loading = true;
      errorMsg = null;
      let cachedHit = false;
      let cachedStale = false;
      let peekedPage = false;
      const needCacheRead = append || !hasLoadedData || loadedModeKey !== modeKey || (includeTerminal && !loadedTerminal) || offline;
      let needColdSummary = !append && getEffectiveSummary() === null;

      if (needColdSummary) {
        const peekSum = peekTasksPage(client, cache, summaryKey, scope);
        const parsedSum = peekSum ? parseTasksSummaryPayload(peekSum.raw) : null;
        if (parsedSum && peekSum) {
          fetchedSummary = parsedSum;
          fetchedSummaryRaw = peekSum.raw;
          fetchedSummaryEtag = peekSum.etag;
          needColdSummary = false;
          if (applyColdSummaryTabIfNeeded(getEffectiveSummary()) && fetchModeKey(latchedTab, route) !== modeKey) {
            reqAc = null;
            reqPromise = null;
            reqScopeKey = null;
            await load(false, lOpts);
            return;
          }
        }
      }

      if (needCacheRead) {
        const peekHit = peekTasksPage(client, cache, pageKey, scope);
        const parsedPeek = peekHit ? parseTasksListResponse(peekHit.raw) : null;
        if (parsedPeek && peekHit) {
          peekedPage = true;
          cachedHit = true;
          cachedStale = peekHit.stale;
          if (!append) {
            loadedPageKey = pageKey;
            loadedPageRaw = peekHit.raw;
            loadedPageEtag = peekHit.etag;
          }
          applyParsed(parsedPeek, false);
        }
      } else if (!append && loadedPageKey === pageKey && cache) {
        const peekCheck = peekTasksPage(client, cache, pageKey, scope);
        if (peekCheck && peekCheck.etag === null) loadedPageEtag = null;
      }

      if (peekedPage && (offline || (append && !cachedStale))) {
        loading = false;
        errorMsg = null;
        renderAll();
        return;
      }
      if (offline && !cache) {
        loading = false;
        errorMsg = null;
        if (append) olderOfflineUncached = true;
        else if (!hasLoadedData) offlineUncached = true;
        renderAll();
        return;
      }

      const hasHostSummaryNow = (host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) !== null;
      const delegatedSummary = !append && !hasHostSummaryNow ? (host?.ensureSummary?.() ?? null) : null;
      const shouldAwaitCache = Boolean(cache && ((needCacheRead && !peekedPage) || (needColdSummary && !delegatedSummary)));
      if (peekedPage) {
        loading = false;
        renderAll();
      } else if (!append && (lastBodyKey === '' || !hasLoadedData || (includeTerminal && !loadedTerminal && !offline))) {
        renderAll();
      }

      if (shouldAwaitCache && cache) {
        const [pageHit, sumHit] = await Promise.all([
          needCacheRead && !peekedPage ? getTasksPage(cache, pageKey, scope) : Promise.resolve(null),
          needColdSummary && !delegatedSummary ? getTasksPage(cache, summaryKey, scope) : Promise.resolve(null),
        ]);
        if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
        if (sumHit && fetchedSummary === null) {
          const parsedSum = parseTasksSummaryPayload(sumHit.raw);
          if (parsedSum) {
            fetchedSummary = parsedSum;
            fetchedSummaryRaw = sumHit.raw;
            fetchedSummaryEtag = sumHit.etag;
          }
        }
        const parsedPage = pageHit ? parseTasksListResponse(pageHit.raw) : null;
        if (parsedPage && pageHit) {
          cachedHit = true;
          cachedStale = pageHit.stale;
          if (!append) {
            loadedPageKey = pageKey;
            loadedPageRaw = pageHit.raw;
            loadedPageEtag = pageHit.etag;
          }
          const flipped = applyParsed(parsedPage, false);
          if (flipped && fetchModeKey(latchedTab, route) !== modeKey) {
            reqAc = null;
            reqPromise = null;
            reqScopeKey = null;
            await load(false, lOpts);
            return;
          }
        }
      }

      if (isOffline() || (append && cachedHit && !cachedStale)) {
        loading = false;
        errorMsg = null;
        if (isOffline() && !cachedHit) {
          if (append) olderOfflineUncached = true;
          else if (!hasLoadedData) offlineUncached = true;
        }
        renderAll();
        return;
      }
      if (cachedHit && !peekedPage) {
        loading = false;
        renderAll();
      }

      const url = buildTasksListUrl({
        view: isExplore ? 'explore' : 'all',
        ...(isExplore ? { includeCompleted } : {}),
        ...(exploreFocus ? { focus: exploreFocus } : {}),
        includeArchived,
        includeProposals: true,
        limit: 500,
        ...(cursor ? { cursorTs: cursor.beforeTs, cursorId: cursor.beforeId } : {}),
        ...(storeId ? { storeId } : {}),
      });
      const hasHostSummary = (host?.getSummary?.() ?? host?.summarySignal?.peek() ?? null) !== null;
      let summaryPromise: Promise<TasksSummarySnapshot | null> = Promise.resolve(null);
      if (!append && !hasHostSummary) {
        const delegated = delegatedSummary ?? host?.ensureSummary?.() ?? null;
        if (delegated) {
          summaryPromise = raceAbortNull(delegated, callSig);
        } else {
          const useSumEtag = !lOpts.bypassEtag && fetchedSummaryRaw !== undefined ? fetchedSummaryEtag : null;
          const sentSumRaw = useSumEtag ? fetchedSummaryRaw : undefined;
          summaryPromise = singleFlightTasksGet(client, buildTasksSummaryUrl(storeId), {
            scope,
            cache,
            signal: callSig,
            ...(useSumEtag && sentSumRaw !== undefined ? { etag: useSumEtag, cachedRaw: sentSumRaw } : {}),
            ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
          })
            .then((sr) => {
              if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return null;
              if (sr.notModified && sentSumRaw !== undefined && sr.raw === sentSumRaw && fetchedSummary !== null) {
                fetchedSummaryEtag = sr.etag;
                return fetchedSummary;
              }
              const parsedSum = parseTasksSummaryPayload(sr.raw);
              if (parsedSum) {
                fetchedSummaryRaw = sr.raw;
                fetchedSummaryEtag = sr.etag;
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
        }
      }

      const canSendListEtag = !append && !lOpts.bypassEtag && hasLoadedData
        && loadedModeKey === modeKey && loadedPageKey === pageKey
        && loadedPageRaw !== undefined && loadedPageEtag !== null
        && localTaskPatches.size === 0 && pendingTaskPatches.size === 0
        && hiddenTriage.size === 0 && hiddenProposals.size === 0 && hiddenInbox.size === 0
        && inFlightApprovalIds.size === 0 && resolvedApprovalGen.size === 0
        && getTasksMutationGen(client) === startedMutGen;
      const sentListRaw = canSendListEtag ? loadedPageRaw : undefined;
      const [res, coldSummary] = await Promise.all([
        singleFlightTasksGet(client, url, {
          scope,
          cache,
          signal: callSig,
          ...(canSendListEtag && sentListRaw !== undefined ? { etag: loadedPageEtag, cachedRaw: sentListRaw } : {}),
          ...(lOpts.bypassEtag ? { bypassEtag: true, bypassInFlight: true } : {}),
        }),
        summaryPromise,
      ]);
      if (callSig.aborted || getTasksCacheEpoch(client) !== startedEpoch) return;
      if (!append) syncTracker.markFetchSucceeded(res.serverSeq);
      if (coldSummary !== null) fetchedSummary = coldSummary;
      const mutatedMidFlight = taskMutationGen > startedTaskGen
        || approvalMutationGen > startedApprovalGen
        || getTasksMutationGen(client) > startedMutGen;

      if (!append && res.notModified && sentListRaw !== undefined && res.raw === sentListRaw && hasLoadedData && loadedModeKey === modeKey) {
        if (!mutatedMidFlight) loadedPageEtag = res.etag;
        const tabFlipped = applyColdSummaryTabIfNeeded(getEffectiveSummary());
        loading = false;
        errorMsg = null;
        renderAll();
        if (tabFlipped && fetchModeKey(latchedTab, route) !== loadedModeKey) {
          void load(false);
        } else if (!isExplore && achievedOpen && !includeTerminal && doneLoaded) {
          void loadDone(false);
        }
        return;
      }

      const parsed = parseTasksListResponse(res.raw);
      if (!parsed) throw new Error('Invalid tasks list payload');
      if (!append) {
        loadedPageKey = pageKey;
        loadedPageRaw = mutatedMidFlight ? undefined : res.raw;
        loadedPageEtag = mutatedMidFlight ? null : res.etag;
      }
      if (!mutatedMidFlight) {
        const asOfSeq = res.serverSeq ?? undefined;
        void putTasksPage(client, cache, scope, {
          key: pageKey,
          scopeKey,
          kind: 'tasks',
          raw: res.raw,
          etag: res.etag,
          expectedEpoch: startedEpoch,
          ...(asOfSeq !== undefined ? { asOfSeq } : {}),
        });
      }
      const tabFlipped = applyParsed(parsed, true);
      loading = false;
      errorMsg = null;
      renderAll();
      if (tabFlipped && fetchModeKey(latchedTab, route) !== loadedModeKey) {
        void load(false);
      } else if (!isExplore && achievedOpen && !includeTerminal && doneLoaded && !append) {
        void loadDone(false);
      }
    } catch (err: unknown) {
      if (callSig.aborted) return;
      loading = false;
      if (!append) syncTracker.markFetchFailed();
      if (isOffline() || isTaskNetworkError(err)) {
        errorMsg = null;
        if (append) olderOfflineUncached = true;
        else if (!hasLoadedData) offlineUncached = true;
      } else {
        errorMsg = err instanceof Error ? err.message : String(err);
      }
      renderAll();
    } finally {
      if (reqAc === myAc) {
        reqAc = null; reqPromise = null; reqScopeKey = null;
        const alive = !sig.aborted && !myAc.signal.aborted;
        if (!reloadQ.finish(alive, (bp) => load(false, { bypassEtag: bp }))) {
          if (!sig.aborted && (pendingDeepLinkFocus || pendingDeepLinkTask)) flushPendingDeepLink();
          if (alive) { prefetcher.resume(); scheduleIdlePrefetch(); }
        }
      }
      resolveReq();
    }
  }
  function isDoneDetailsOpen(): boolean {
    const det = contentEl.querySelector<HTMLDetailsElement>('.imp-tasks-achieved');
    return Boolean(det?.open);
  }

  function scrollToNavKey(key: string, align: ScrollAlign = 'nearest'): HTMLElement | null {
    const entry = navByKey.get(key);
    if (entry?.path && entry.path.length > 0) {
      const lastIdx = entry.path.length - 1;
      for (let i = 0; i <= lastIdx; i += 1) {
        const [sid, itemKey] = entry.path[i]!;
        if (i < lastIdx) {
          const pm = virtHost.getMounted(sid, itemKey);
          if (!pm || pm.dataset['vpinned'] === 'true') {
            if (!virtHost.scrollToKey(sid, itemKey, 'start')) return null;
          }
        } else {
          const existing = virtHost.getMounted(sid, itemKey);
          if (existing && existing.dataset['vpinned'] !== 'true' && existing.dataset['navKey'] !== key) {
            const sub = existing.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
            if (sub) {
              if (!virtHost.isHidden()) {
                sub.scrollIntoView?.({ block: align });
                virtHost.sync(false);
              }
              return sub;
            }
          }
          const mounted = virtHost.scrollToKey(sid, itemKey, align);
          if (!mounted) return null;
          if (mounted.dataset['navKey'] === key) return mounted;
          const sub = mounted.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
          if (sub && !virtHost.isHidden()) {
            sub.scrollIntoView?.({ block: align });
            virtHost.sync(false);
          }
          return sub;
        }
      }
    }
    return contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`);
  }

  function revealNavKeyForSearch(key: string): HTMLElement | null {
    const el = scrollToNavKey(key, 'center');
    if (!el) return null;
    cursorKey = el.dataset['navKey'] ?? key;
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    return el;
  }

  // Reveal helper for PageSearchSource & deep links: auto-expands collapsed stage, batch, Todo, Done, or workstream.
  function revealTaskRow(taskId: string, openDrawerFallback: boolean, align: ScrollAlign = 'center'): HTMLElement | null {
    const viewer = getViewer();
    let changed = false;
    if (latchedTab === 'explore') {
      const ep = computeExploreProjection(viewer);
      const ws = ep.wsByTaskId.get(taskId);
      if (ws && !expandedWorkstreams.has(ws.id) && ep.focusedWorkstreamId !== ws.id) {
        expandedWorkstreams.add(ws.id);
        changed = true;
      }
    } else {
      const gp = computeGlobalProjection(viewer);
      for (const st of [gp.blocked, gp.inProgress, gp.inReview]) {
        if (st.rows.some((r) => r.task.id === taskId) && collapsedStages.delete(st.id)) changed = true;
      }
      for (const g of gp.approvedBatches) {
        if (g.rows.some((r) => r.task.id === taskId) && !isBatchExpanded(g, gp)) {
          expandedBatches.add(g.key);
          changed = true;
        }
      }
      if (gp.todo.rows.some((r) => r.task.id === taskId) && !isTodoExpanded(gp)) {
        todoExpandedOverride = true;
        changed = true;
      }
    }
    if (changed) renderAll();
    const navKey = `task:${taskId}`;
    const entry = navByKey.get(navKey);
    if (entry?.inDone) {
      const det = contentEl.querySelector<HTMLDetailsElement>('.imp-tasks-achieved');
      if (det && !det.open) {
        det.open = true;
        achievedOpen = true;
        const sumEl = det.children[0] as HTMLElement | undefined;
        if (sumEl) sumEl.textContent = formatDoneRollupLabel(lastDone30m, lastDone24h, true);
      }
    }
    const el = (entry?.path ? scrollToNavKey(navKey, align) : null)
      ?? contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(taskId)}"]`);
    if (el) {
      const det = el.closest('details') as HTMLDetailsElement | null;
      if (det && !det.open) {
        det.open = true;
        achievedOpen = true;
      }
      cursorKey = el.dataset['navKey'] ?? navKey;
      pinNavKey(cursorKey);
      syncSelectionAndCursor();
      return el;
    }
    if (openDrawerFallback) openTaskDrawer(taskId);
    return null;
  }

  function revealTaskForSearch(taskId: string): HTMLElement | null {
    return revealTaskRow(taskId, true, 'center');
  }

  function focusDeepLinkTarget(el: HTMLElement): void {
    const ae = doc.activeElement;
    if (ae && ae !== doc.body && ae !== doc.documentElement && !contentEl.contains(ae)) return;
    if (isEditableElement(ae)) return;
    el.focus({ preventScroll: true });
  }

  function flushPendingDeepLink(): void {
    if (sig.aborted || flushingDeepLink || !hasLoadedData || !inTasksSig.peek()) return;
    if (!pendingDeepLinkFocus && !pendingDeepLinkTask) return;
    const settled = !loading && !reqAc;
    if (shell.dataset['loadState'] !== 'content') {
      if (settled) {
        pendingDeepLinkFocus = null;
        pendingDeepLinkTask = null;
      }
      return;
    }
    const largeBoard = virtHost.hasSections()
      || tasks.length + doneTasks.length > TASKS_VIRTUAL_THRESHOLD
      || (serverWorkstreams?.length ?? 0) > TASKS_VIRTUAL_THRESHOLD;
    if (!largeBoard) {
      if (settled) {
        pendingDeepLinkFocus = null;
        pendingDeepLinkTask = null;
      }
      return;
    }
    if (virtHost.isHidden()) return;
    flushingDeepLink = true;
    try {
      if (pendingDeepLinkFocus) {
        const foc = pendingDeepLinkFocus;
        if (route.focus !== foc) {
          pendingDeepLinkFocus = null;
        } else {
          let targetKey: string | null = null;
          let align: ScrollAlign = 'center';
          if (isBatchFocus(foc)) {
            const bid = (parseBatchFocusId(foc) ?? '').toLowerCase();
            const hit = navEntries.find((e) => e.key.toLowerCase() === `batch:batch:${bid}`);
            if (hit) { targetKey = hit.key; align = 'start'; }
          } else if (navByKey.has(`task:${foc}`)) {
            targetKey = `task:${foc}`;
          } else if (navByKey.has(`ws:${foc}`)) {
            targetKey = `ws:${foc}`;
            align = 'start';
          }
          const el = targetKey ? scrollToNavKey(targetKey, align) : null;
          if (el) {
            pendingDeepLinkFocus = null;
            if (targetKey && !navByKey.get(targetKey)?.path) {
              el.scrollIntoView?.({ block: align });
              virtHost.sync(false);
            }
            cursorKey = el.dataset['navKey'] ?? targetKey;
            pinNavKey(cursorKey);
            syncSelectionAndCursor();
            focusDeepLinkTarget(el);
          } else if (settled) {
            pendingDeepLinkFocus = null;
          }
        }
      }
      if (pendingDeepLinkTask) {
        const tid = pendingDeepLinkTask;
        if (route.task !== tid) {
          pendingDeepLinkTask = null;
        } else {
          const already = contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(tid)}"]`);
          const align: ScrollAlign = already && already.dataset['vpinned'] !== 'true' ? 'nearest' : 'center';
          const el = revealTaskRow(tid, false, align);
          if (el) {
            pendingDeepLinkTask = null;
            if (!navByKey.get(`task:${tid}`)?.path) {
              el.scrollIntoView?.({ block: align });
              virtHost.sync(false);
            }
            focusDeepLinkTarget(el);
          } else if (settled) {
            pendingDeepLinkTask = null;
          }
        }
      }
    } finally {
      flushingDeepLink = false;
    }
  }

  // Keyboard navigation (`1`/`2`, `j`/`k`, `ArrowDown`/`ArrowUp`, `Enter`, `/`, `Escape`; `3` unbound).
  function getNavigableKeys(): readonly string[] {
    if (!virtHost.hasSections()) {
      return [...contentEl.querySelectorAll<HTMLElement>('[data-nav-key]')]
        .filter((el) => !isTaskNodeHidden(el, contentEl))
        .map((el) => el.dataset['navKey'] ?? '')
        .filter(Boolean);
    }
    const doneOpen = isDoneDetailsOpen();
    const out: string[] = [];
    for (const e of navEntries) {
      if (e.inDone && !doneOpen) continue;
      out.push(e.key);
    }
    return out;
  }

  function resolveActiveCursorEl(): HTMLElement | null {
    if (!cursorKey) return null;
    const entry = navByKey.get(cursorKey);
    if (entry?.inDone && !isDoneDetailsOpen()) return null;
    const mounted = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(cursorKey)}"]`);
    if (mounted) return isTaskNodeHidden(mounted, contentEl) ? null : mounted;
    if (!entry?.path) return null;
    const el = scrollToNavKey(cursorKey, 'nearest');
    return el && !isTaskNodeHidden(el, contentEl) ? el : null;
  }

  function moveCursor(delta: 1 | -1): void {
    const keys = getNavigableKeys();
    if (keys.length === 0) return;
    const curIdx = cursorKey ? keys.indexOf(cursorKey) : -1;
    const nextIdx = curIdx < 0
      ? (delta > 0 ? 0 : keys.length - 1)
      : Math.max(0, Math.min(keys.length - 1, curIdx + delta));
    const nextKey = keys[nextIdx]!;
    const entry = navByKey.get(nextKey);
    const target = scrollToNavKey(nextKey, 'nearest');
    if (!target) return;
    const prevCursor = cursorKey;
    cursorKey = target.dataset['navKey'] ?? nextKey;
    if (prevCursor && prevCursor !== cursorKey && isTaskNavKey(prevCursor)) {
      prefetcher.cancelDwell('focus', prevCursor.slice(5));
    }
    pinNavKey(cursorKey);
    syncSelectionAndCursor();
    target.focus({ preventScroll: true });
    prefetcher.dwell(isTaskNavKey(cursorKey) ? cursorKey.slice(5) : '', 'focus');
    if (!entry?.path) {
      target.scrollIntoView?.({ block: 'nearest' });
      if (virtHost.hasSections()) virtHost.sync(false);
    }
  }

  function activateNavRow(el: HTMLElement): void {
    const key = el.dataset['navKey'] ?? '';
    if (isTaskNavKey(key)) {
      openTaskDrawer(key.slice(5), key);
    } else if (key === 'pill:done') {
      const det = el.closest('details') as HTMLDetailsElement | null;
      if (det) {
        det.open = !det.open;
        achievedOpen = det.open;
        det.dispatchEvent(new Event('toggle'));
      }
    } else {
      el.click();
    }
  }

  function openPageSearch(): void {
    if (requestPageSearch({ scopeRoot: shell, actionId: 'filter' })) return;
    if (!filterBar.hidden) {
      (filterBox.inputElement ?? filterBox).focus({ preventScroll: true });
    }
  }

  function stepTransientEscape(): boolean {
    if (shell.dataset['inShell'] === 'true' && filterBox.open) {
      filterBox.close('escape');
      return true;
    }
    if (openDecideKeys.size > 0) {
      const keys = [...openDecideKeys];
      openDecideKeys.clear();
      let needsFull = false;
      for (const key of keys) {
        const card = findNeedsYouCard(key);
        if (card && !syncCardDecidePanel(card, key)) needsFull = true;
      }
      if (needsFull) {
        lastBodyKey = '';
        renderAll();
      } else {
        virtHost.remeasure();
      }
      return true;
    }
    return false;
  }

  function stepEscape(): boolean {
    if (stepTransientEscape()) return true;
    if (latchedTab === 'pipeline' && !route.task && pipelineCtrl?.stepEscape()) return true;
    if (route.task) {
      closeTaskDrawer();
      return true;
    }
    if (latchedTab === 'pipeline' && pipelineCtrl?.stepEscape()) return true;
    if (route.focus) {
      const cur = isBatchFocus(route.focus) ? undefined : tasks.find((t) => t.id === route.focus);
      const parentId = cur?.parent_id && cur.parent_id !== route.focus ? cur.parent_id : '';
      route = { ...route, focus: parentId };
      navigatePatch({ focus: parentId }, true);
      renderAll();
      return true;
    }
    if (shell.dataset['inShell'] !== 'true' && (hasFilterSig.peek() || filterBox.active || filterBox.value.length > 0)) {
      const prev = doc.activeElement;
      topbar.dismiss(false);
      clearAllFilters(false);
      recoverFilterFocus(doc, prev, shell);
      return true;
    }
    return false;
  }

  const keyEngine = createKeyEngine({
    preset: 'minimal',
    target: null,
    signal: sig,
    getDoor: () => 'read',
    onDispatch: ({ command }) => {
      if (command === 'tasks.tab.global') setTab('global');
      else if (command === 'tasks.tab.explore') setTab('explore');
      else if (command === 'tasks.tab.pipeline') setTab('pipeline');
      else if (command === 'tasks.cursor.next') moveCursor(1);
      else if (command === 'tasks.cursor.prev') moveCursor(-1);
      else if (command === 'tasks.search') openPageSearch();
    },
  });
  const baseWhen = "view.id == 'tasks' && !focus.editable && !focus.capture && !overlay.open";
  keyEngine.register([
    { chord: '1', command: 'tasks.tab.global', when: baseWhen, layer: 'plugin' },
    { chord: '2', command: 'tasks.tab.explore', when: baseWhen, layer: 'plugin' },
    { chord: '3', command: 'tasks.tab.pipeline', when: baseWhen, layer: 'plugin' },
    { chord: 'j', command: 'tasks.cursor.next', when: baseWhen, layer: 'plugin' },
    { chord: 'k', command: 'tasks.cursor.prev', when: baseWhen, layer: 'plugin' },
    { chord: '/', command: 'tasks.search', when: baseWhen, layer: 'plugin' },
  ], { signal: sig });

  if (typeof ctx.registerCommand === 'function') {
    const cmds = [
      ['tasks.tab.global', 'Tasks: Global', 'Switch to the Global Tasks tab.', () => setTab('global')],
      ['tasks.tab.explore', 'Tasks: Explore', 'Switch to the Explore Tasks tab.', () => setTab('explore')],
      ['tasks.tab.pipeline', 'Tasks: Pipeline', 'Switch to the Pipeline Tasks tab.', () => setTab('pipeline')],
      ['tasks.search', 'Tasks: Search', 'Open page-scoped Tasks search.', () => openPageSearch()],
      ['tasks.cursor.next', 'Tasks: Next row', 'Move cursor to the next visible Tasks row.', () => moveCursor(1)],
      ['tasks.cursor.prev', 'Tasks: Previous row', 'Move cursor to the previous visible Tasks row.', () => moveCursor(-1)],
      ['tasks.row.open', 'Tasks: Open row', 'Open or toggle the active Tasks row.', () => {
        const el = resolveActiveCursorEl();
        if (el) activateNavRow(el);
      }],
    ] as const;
    for (const [id, title, description, fn] of cmds) {
      ctx.registerCommand({ id, title, description, door: 'read', capabilities: ['ui.navigate'], run: () => { fn(); return { value: true }; } });
    }
  }

  const hasBlockingOverlay = (): boolean => Boolean(createDlg.open) || hasTasksBlockingOverlay(doc, shell);

  const handledKeyEvents = new WeakSet<Event>();
  const onBoardKeyDown = (ev: KeyboardEvent): void => {
    if (handledKeyEvents.has(ev)) return;
    handledKeyEvents.add(ev);
    if (sig.aborted || !inTasksSig.peek()) return;
    prefetcher.deferIdle();
    if (ev.defaultPrevented || isImeComposing(ev)) return;
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const rawTarget = (ev.target instanceof Element ? ev.target : null) ?? doc.activeElement;
    const isPlainEsc = ev.key === 'Escape' && !ev.shiftKey;
    const impSel = rawTarget?.closest?.('imp-select') as (ImpSelect | null) | undefined;
    if (
      isEditableElement(rawTarget)
      || isRovingTypeaheadActive(rawTarget)
      || rawTarget?.closest?.('imp-omnibox')
      || rawTarget?.closest?.('imp-composer')
      || rawTarget?.closest?.('imp-filter-box')
      || rawTarget?.closest?.('[data-focus-capture]')
      || (impSel && (!isPlainEsc || impSel.open || impSel.hasAttribute('open')))
    ) {
      return;
    }
    if (hasBlockingOverlay()) return;

    if (ev.key === '1' || ev.key === '2' || ev.key === '3' || ev.key === 'j' || ev.key === 'k' || ev.key === '/') {
      if (ev.shiftKey && ev.key !== '/') return;
      keyEngine.setContext('view.id', 'tasks');
      keyEngine.handleKeyDown(ev);
      return;
    }
    if ((ev.key === 'ArrowDown' || ev.key === 'ArrowUp') && rawTarget && scrollEl.contains(rawTarget)) {
      ev.preventDefault();
      moveCursor(ev.key === 'ArrowDown' ? 1 : -1);
      return;
    }
    if (ev.key === 'Enter' && !ev.shiftKey) {
      if (rawTarget instanceof HTMLElement && rawTarget.dataset['navKey'] && contentEl.contains(rawTarget)) {
        ev.preventDefault();
        activateNavRow(rawTarget);
        return;
      }
      if (isInteractiveElement(rawTarget)) return;
      const active = resolveActiveCursorEl();
      if (active) {
        ev.preventDefault();
        activateNavRow(active);
      }
      return;
    }
    if (isPlainEsc && stepEscape()) {
      ev.preventDefault();
    }
  };
  shell.addEventListener('keydown', onBoardKeyDown, { signal: sig });
  doc.addEventListener('keydown', onBoardKeyDown, { signal: sig });
  doc.addEventListener('imp-workbench-escape', (ev: Event) => {
    if (sig.aborted || !inTasksSig.peek() || ev.defaultPrevented || hasBlockingOverlay()) return;
    if (stepTransientEscape()) ev.preventDefault();
  }, { signal: sig });

  const stopTopbar = effect(() => {
    topbar.sync({
      inTasks: inTasksSig.value,
      hideTrigger: hasTaskSig.value && isMobileSig.value,
      activeTab: activeTabSig.value,
    });
  });

  const releaseLease = acquireTasksCacheLease(client, 'board', {
    scope: initScope,
    onWipe: (reason) => {
      if (reason !== 'auth' && reason !== 'purge') return;
      cancelActiveLoad();
      resetBoardState();
      if (reason === 'auth') {
        persistedFilters.value = null;
        errorMsg = 'Authentication required.';
      }
      syncTracker.markFetchFailed();
      if (!sig.aborted) renderAll();
    },
  });
  const unregisterSeedProvider = registerTasksBoardSeedProvider(client, (taskId, scope) => {
    if (sig.aborted || scope.key !== getScope().key) return null;
    return lookupBoardSeedRow(taskId);
  });

  const stopDetailCount = effect(() => {
    void mountedDetailCount.value;
    if (boardInitialized && route.task) syncInlineDrawer();
  });

  const unsubParams = ctx.params.subscribe((raw) => {
    if (!boardInitialized) return;
    const nextScope = getScope();
    const scopeChanged = nextScope.key !== lastScopeKey;
    if (scopeChanged) {
      lastScopeKey = nextScope.key;
      syncTasksCacheScope(client, nextScope);
      cancelActiveLoad();
      resetBoardState();
      syncTracker.reset(syncSig?.peek() ?? null);
    }
    const wasInTasks = inTasksSig.peek();
    const nextInTasks = isTasksViewParam(raw);
    if (!nextInTasks) {
      cancelSearchDebounce();
      prefetcher.cancelAll();
      pipelineCtrl?.setActive(false);
      virtHost.setActive(false);
      if (shell.dataset['paneHidden'] !== 'true') shell.dataset['paneHidden'] = 'true';
      if (wasInTasks) inTasksSig.value = false;
      if (scopeChanged) renderAll();
      return;
    }
    let next = parseTasksBoardParams(raw);
    const prevMode = fetchModeKey(latchedTab, route);
    const prevFocus = route.focus;
    const prevTask = route.task;
    const prevTab = latchedTab;

    if (!prevTask && next.task && drawerReturnScrollTop === null) {
      snapshotDrawerOrigin(cursorKey ?? `task:${next.task}`);
    }

    if (next.tab && next.tab !== lastExplicitParamTab) {
      lastExplicitParamTab = next.tab;
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
    } else if (!next.tab) {
      const hadExplicitTab = lastExplicitParamTab !== '';
      lastExplicitParamTab = '';
      if (next.focus && next.focus !== prevFocus) {
        const flc = next.focus.toLowerCase();
        latchedTab = (flc.startsWith('lane:') || flc.startsWith('kpi:'))
          ? 'pipeline'
          : (isBatchFocus(next.focus) ? 'global' : 'explore');
        tabLatched = true;
      } else if (hadExplicitTab) {
        const s = getEffectiveSummary();
        latchedTab = resolveInitialTasksTab('', getEffectiveDefaultTab(s), s, next.focus);
        tabLatched = true;
      }
    }

    let replacePatch: Partial<Record<keyof TasksBoardRouteParams, string>> | null = null;
    if (next.needsTabRedirect) {
      replacePatch = { tab: next.tab || 'global' };
    }
    if (!wasInTasks && !next.filter) {
      const saved = loadTabFilter(latchedTab);
      if (saved.filter && saved.scope === next.scope && saved.status === next.status && saved.q === next.q) {
        next = { ...next, filter: saved.filter };
        replacePatch = { ...(replacePatch ?? {}), filter: saved.filter };
      }
    } else if (wasInTasks && prevTab === latchedTab) {
      saveTabFilter(latchedTab, filterOfRoute(next));
    }

    const prevRoute = route;
    const externalQChanged = next.q !== prevRoute.q;
    route = next;
    if (externalQChanged) {
      cancelSearchDebounce();
      lastSyncedQ = next.q;
      if (filterBox.value !== next.q) filterBox.value = next.q;
    }

    if (next.focus !== prevFocus) {
      pendingDeepLinkFocus = next.focus || null;
    }
    if (next.task !== prevTask) {
      if (next.task) {
        if (lastLocalOpenedTask === next.task) {
          lastLocalOpenedTask = null;
          pendingDeepLinkTask = null;
        } else {
          pendingDeepLinkTask = next.task;
        }
      } else {
        lastLocalOpenedTask = null;
        pendingDeepLinkTask = null;
      }
    }

    const tabHasData = latchedTab === 'pipeline' ? Boolean(pipelineCtrl?.getData()) : hasLoadedData;
    const needLoad = scopeChanged
      || prevMode !== fetchModeKey(latchedTab, route)
      || (!tabHasData && !reqAc && !offlineUncached && !errorMsg && !(latchedTab === 'pipeline' && pipelineLoadPromise));
    const sameView = prevTab === latchedTab && next.focus === prevRoute.focus && next.scope === prevRoute.scope
      && next.status === prevRoute.status && next.filter === prevRoute.filter && next.q === prevRoute.q
      && next.window === prevRoute.window && next.stage === prevRoute.stage && next.section === prevRoute.section;
    const taskOnlyChange = !needLoad && wasInTasks && !scopeChanged && (lastBodyKey !== '' || latchedTab === 'pipeline') && sameView;

    if (!wasInTasks) {
      if (shell.dataset['paneHidden'] !== undefined) delete shell.dataset['paneHidden'];
      syncMobileFlag();
    }
    if (!wasInTasks || !sameView || next.task !== prevTask) yieldNav(next.task);
    batch(() => {
      if (!inTasksSig.peek()) inTasksSig.value = true;
      if (!wasInTasks) virtHost.setActive(true, false);
      if (needLoad) void load(false);
      if (taskOnlyChange) {
        const nextHasTask = Boolean(route.task);
        if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
        if (latchedTab === 'pipeline') pipelineCtrl?.syncRoute(currentPipelineRoute());
        syncSelectionAndCursor();
        flushPendingDeepLink();
        syncInlineDrawer();
      } else {
        renderAll();
      }
      if (replacePatch) navigatePatch(replacePatch, true);
    });
    if (!wasInTasks && virtHost.hasSections()) virtHost.sync(false);
    if (prevTask && !next.task) restoreAfterDrawerClose();
    if (taskOnlyChange && next.task !== prevTask) scheduleIdlePrefetch();
  });

  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    void load(false, { trailing: true, bypassEtag: true });
  });

  let lastSummaryTuple: readonly unknown[] = [
    initSummary?.truncated, initSummary?.runningCount, initSummary?.done30mCount,
    initSummary?.done24hCount, initSummary?.stageCounts, initSummary?.mergeTrain,
  ];
  const stopSummary = host?.summarySignal
    ? effect(() => {
        const s = host.summarySignal!.value;
        if (s === null) return;
        const flipped = applyColdSummaryTabIfNeeded(s);
        const nextTuple: readonly unknown[] = [s.truncated, s.runningCount, s.done30mCount, s.done24hCount, s.stageCounts, s.mergeTrain];
        if (flipped || !sameTaskValue(lastSummaryTuple, nextTuple)) {
          lastSummaryTuple = nextTuple;
          if (flipped && fetchModeKey(latchedTab, route) !== loadedModeKey) void load(false);
          renderAll();
        }
      })
    : null;

  let firstSyncRun = true;
  let lastSyncPhase = initSyncSnap?.phase;
  const stopDelta = typeof host?.subscribeStoreDelta === 'function'
    ? host.subscribeStoreDelta((ev) => {
        if (!sig.aborted && isTasksRelevantDelta(ev)) { boardDeltaGen += 1; reloadT.schedule(true); }
      }, sig)
    : subscribeTasksScoped(ctx.subscribeScopedDelta, ['goal:', 'goal-'], ['goal'], () => {
        if (!sig.aborted) { boardDeltaGen += 1; reloadT.schedule(true); }
      }, sig);
  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener('visibilitychange', () => {
      if (sig.aborted || reloadT.hidden()) return;
      if (virtHost.hasSections() && inTasksSig.peek()) virtHost.sync(false);
      if (reloadT.takeDirty()) reloadT.schedule(false);
      else scheduleIdlePrefetch();
    }, { signal: sig });
  }
  const stopSync = syncSig
    ? effect(() => {
        const sync = syncSig.value;
        const becameLive = lastSyncPhase !== 'live' && sync.phase === 'live';
        lastSyncPhase = sync.phase;
        if (firstSyncRun) {
          firstSyncRun = false;
          return;
        }
        const decision = syncTracker.observe(sync);
        if (decision.action === 'auth_required') {
          persistedFilters.value = null;
          clearTasksMemoryCache(client, 'auth', getCache());
          return;
        }
        const nextScope = getScope(sync.storeId);
        const scopeChanged = decision.action === 'store_changed' || nextScope.key !== lastScopeKey;
        if (scopeChanged) {
          lastScopeKey = nextScope.key;
          syncTasksCacheScope(client, nextScope);
          cancelActiveLoad();
          resetBoardState();
          syncTracker.reset(sync);
          reloadT.markLoaded();
          void load(false);
          return;
        }
        if (decision.recoveredLive) invalidateTasksDetailFreshness(client);
        if (decision.action === 'none' || (hasDeltaFilter && !decision.recoveredLive)) {
          if (becameLive && hasLoadedData && !isPrefetchBusy()) scheduleIdlePrefetch();
          return;
        }
        if (decision.recoveredLive) olderOfflineUncached = false;
        reloadT.schedule(!decision.recoveredLive);
      })
    : null;

  let firstOutbox = true;
  const stopOutbox = outboxState
    ? effect(() => {
        void outboxState.outbox.value;
        if (firstOutbox) { firstOutbox = false; return; }
        if (sig.aborted) return;
        reproject();
      })
    : null;

  if (typeof doc.addEventListener === 'function') {
    doc.addEventListener(TASKS_TOOL_ACCESS_SYNC_EVENT, (ev: Event) => {
      if (sig.aborted) return;
      const detail = (ev as CustomEvent<{
        readonly kind?: string;
        readonly id?: string;
        readonly storeId?: string;
        readonly source?: string;
      } | undefined>).detail;
      if (!detail || detail.source === 'tasks') return;
      const curStore = (getStoreId() ?? 'default').trim() || 'default';
      if (detail.storeId && detail.storeId !== curStore) return;
      if (detail.kind === 'resolved' && detail.id) {
        markApprovalResolved(detail.id);
        dismissApprovalLocal(detail.id);
      } else if (detail.kind === 'requested' && detail.id) {
        resolvedApprovalGen.delete(detail.id);
      }
      reloadT.schedule(false, 60);
    }, { signal: sig });
  }

  let disposed = false;
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    unsubParams();
    stopTopbar();
    stopDetailCount();
    stopEpoch();
    stopSummary?.();
    stopSync?.();
    stopDelta?.();
    stopOutbox?.();
    prefetcher.dispose();
    virtHost.dispose();
    cardCache.clear();
    approvalCardCache.clear();
    shellCache.clear();
    ageMap.clear();
    navEntries = [];
    navByKey.clear();
    dataRev = null;
    storeReader.dispose();
    if (searchDebounce) clearTimeout(searchDebounce);
    reloadT.cancel();
    if (nudgeTimer) clearTimeout(nudgeTimer);
    skel.clear();
    inlineDrawerHandle?.dispose();
    inlineDrawerHandle = null;
    pipelineCtrl?.dispose();
    pipelineCtrl = null;
    boardToasts.clear();
    cancelActiveLoad();
    doneReqAc?.abort();
    unregisterSeedProvider();
    releaseLease();
    ac.abort();
    shell.remove();
  };

  registerPageSearch(shell, {
    id: 'tasks.board',
    label: 'Search Tasks',
    placeholder: 'Search tasks or #tag\u2026',
    version: searchVersion,
    filterActive: hasFilterSig,
    getTags: () => (latchedTab === 'pipeline' && pipelineCtrl ? pipelineCtrl.getSearchTags() : TASK_SEARCH_TAGS),
    getFilter: () => route.q,
    applyFilter: (q) => {
      cancelSearchDebounce();
      const next: TaskFilterState = { ...currentFilterState(), q };
      topbar.dismiss(hasActiveBoardFilter(next));
      applyFilterState(next, { replace: true });
    },
    clearFilter: () => {
      topbar.dismiss(false);
      if (latchedTab === 'pipeline') {
        route = { ...route, q: '', scope: '', stage: '' };
        navigatePatch({ q: '', scope: '', stage: '' }, true);
        renderAll();
        return;
      }
      clearAllFilters(false);
    },
    getItems: (query?: string) => {
      if (latchedTab === 'pipeline') {
        return pipelineCtrl ? pipelineCtrl.getSearchItems(typeof query === 'string' ? query : '') : [];
      }
      const viewer = getViewer();
      const entries: Array<{ readonly task: TaskRow; readonly category: string; readonly workstream?: string }> = [];
      let visProposals: TaskProposal[] | undefined;
      let visTriage: TaskTriageItem[] | undefined;
      let visInbox: TaskInboxItem[] | undefined;
      if (latchedTab === 'explore') {
        const ep = computeExploreProjection(viewer);
        for (const ws of ep.workstreams) {
          for (const tid of ws.task_ids) {
            const t = ep.byId.get(tid);
            if (!t) continue;
            if (ep.hasTaskFilter && !ep.matchedTaskIds.has(tid)) continue;
            entries.push({ task: t, category: ws.title, workstream: ws.title });
          }
        }
      } else {
        const gp = computeGlobalProjection(viewer);
        if (gp.showNeedsYou) {
          visProposals = [];
          visTriage = [];
          visInbox = [];
          for (const r of ATTENTION_REASONS) {
            const cat = ATTENTION_BUCKET_META[r].label;
            for (const e of gp.needsYou[r]) {
              if (e.kind === 'task') entries.push({ task: e.task, category: cat, ...(e.rootTitle ? { workstream: e.rootTitle } : {}) });
              else if (e.kind === 'proposal') visProposals.push(e.proposal);
              else if (e.kind === 'triage') visTriage.push(e.item);
              else visInbox.push(e.item);
            }
          }
        }
        for (const st of [gp.blocked, gp.inProgress, gp.inReview, gp.approved, gp.todo]) {
          for (const row of st.rows) {
            entries.push({ task: row.task, category: st.label, ...(row.rootTitle ? { workstream: row.rootTitle } : {}) });
          }
        }
        for (const g of gp.doneGroups) {
          for (const row of g.items) entries.push({ task: row.task, category: 'Done' });
        }
        for (const row of gp.archivedRows) entries.push({ task: row.task, category: 'Archived' });
      }
      return buildTaskSearchItems(entries, {
        ...(viewer ? { viewerHandle: viewer } : {}),
        ...(visProposals ? { proposals: visProposals } : {}),
        ...(visTriage ? { triageItems: visTriage } : {}),
        ...(visInbox ? { inboxItems: visInbox } : {}),
        formatStatus: statusLabel,
        resolveTaskTarget: revealTaskForSearch,
        resolveProposalTarget: (id) =>
          revealNavKeyForSearch(`proposal:${id}`)
          ?? contentEl.querySelector<HTMLElement>(`[data-proposal-id="${escAttr(id)}"]`),
        resolvePeerTarget: (key) => revealNavKeyForSearch(key),
      });
    },
  }, sig);

  sig.addEventListener('abort', dispose, { once: true });
  recomputeTasks();
  boardInitialized = true;
  void load(false);
  if (lastBodyKey === '' && !sig.aborted) renderAll();
  if (pendingInitPatch) navigatePatch(pendingInitPatch, true);

  return {
    refresh: () => load(false),
    getActiveTab: () => latchedTab,
    setTab,
    dispose,
  };
}

export function registerWidgets(registry: WidgetRegistry, host?: TasksBoardHost): void {
  ensureBoardComponents();
  if (isTasksOutboxState(host?.state)) {
    registerTaskOutboxExecutors({
      state: host.state,
      client: resolveTasksClient(host),
      ...(host.registerActionExecutor ? { registerActionExecutor: host.registerActionExecutor } : {}),
      onCommitted: () => bumpTasksMutationEpoch(host),
      ...(host.signal ? { signal: host.signal } : {}),
    });
  }
  registry.register(TASKS_BOARD_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      mountTasksBoard(root, ctx, host);
    },
  });
  registry.register(TASKS_DETAIL_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      mountTasksDetail(root, ctx, host);
    },
  });
}
