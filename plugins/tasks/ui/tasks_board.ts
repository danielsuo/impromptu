// `tasks.board` widget: 2-tab `Global | Explore` navigation, typed `Needs You`, split stages,
// expandable merge-train batch pills, collapsed `Done` rollup, workstream Typed-Edge mini-DAG,
// list-detail drawer handoff, and guarded keyboard shortcuts (`specs/tasks.md` §§6.3, 7).
// Zero cross-plugin imports.

import { getDefaultImpClient } from '@imp/core/client';
import { hasOpenOverlay, isEditableElement, isRovingTypeaheadActive } from '@imp/core/focus';
import { createKeyEngine } from '@imp/core/key';
import type { JsonObject, JsonValue, Signal } from '@imp/core/mount';
import { type ReadonlySignal, batch, effect, signal, untrack } from '@imp/core/reactive';
import type { PendingStatus } from '@imp/core/state';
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
import { isImeComposing, registerPageSearch, requestPageSearch } from '@imp/components/omnibox_helpers';
import { type ImpSelect, type SelectOption } from '@imp/components/select';
import type { ImpStateCard } from '@imp/components/state_card';
import { type ToastOptions, toast } from '@imp/components/toast';

import {
  type TasksSummarySnapshot,
  buildTasksSummaryUrl,
  parseTasksSummaryPayload,
} from './index.js';
import {
  TASKS_DETAIL_MANIFEST,
  TASK_PRIORITY_OPTIONS,
  type TaskMarkdownOptions,
  type TasksDetailHandle,
  type TasksUiHost,
  appendTaskStallActions,
  blockerTone,
  bumpTasksMutationEpoch,
  collectTaskProbeHandles,
  createBadgeEl,
  createBtnEl,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskResolutionBadge,
  createTaskStoreOverlayReader,
  createTaskWaitingBadge,
  deferTask,
  ensureTasksComponents,
  flushTaskMarkdown,
  formatRelativeAge,
  hasMountedDetailWidget,
  mountTasksDetail,
  mountedDetailCount,
  navigateTaskProfile,
  postTaskJson,
  priorityTone,
  renderTaskStallBox,
  resolveTaskProposal,
  setTaskInlineMarkdown,
  setTaskRichMarkdown,
  statusLabel,
  statusTone,
  submitTaskDecisionOrUnblock,
  taskProfileContextSig,
  tasksMutationEpoch,
} from './tasks_detail.js';
import {
  ATTENTION_REASONS,
  DEFAULT_TASK_DEFER_MS,
  TASKS_INBOX_PREFIX,
  TASKS_LIST_PATH,
  TASKS_SHELL_NET_SCOPE_NOTE,
  TASKS_TOOL_ACCESS_KIND,
  TASKS_TOOL_ACCESS_SYNC_EVENT,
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
  type TasksBoardRouteParams,
  type WorkstreamView,
  buildTaskIndex,
  buildTaskSearchItems,
  buildTasksListUrl,
  collectTaskProfileContext,
  formatBlockedByTasks,
  formatTaskCompactDuration,
  formatTasksBlocked,
  formatUnblocksTasks,
  hasActiveBoardFilter,
  hasActiveTaskViewFilter,
  hasTaskBlockMarkdown,
  isBatchFocus,
  needsTerminalTaskFetch,
  normalizeAttentionReason,
  normalizeDefaultTabSetting,
  normalizeTaskInlineMarkdown,
  normalizeTaskMarkdown,
  escapeTaskApprovalText,
  formatTaskApprovalTtl,
  isApprovalOnlyAttention,
  isNetTaskApproval,
  isSafeTriageHttpsUrl,
  parseTaskPendingApproval,
  stripAgentPrincipal,
  taskApprovalSubject,
  parseTaskFilterTokens,
  parseTasksBoardParams,
  parseTasksListResponse,
  resolveInitialTasksTab,
  resolveTaskBlocker,
  resolveTaskPrincipals,
  resolveTaskStallDiagnosis,
  resolveTaskSubtitle,
  serializeTaskFilterTokens,
  splitTaskMentionSpans,
  startOfLocalDayMs,
  unresolvedPrereqsOf,
  viewerWaitTargetsOf,
} from './tasks_model.js';
import {
  ATTENTION_BUCKET_META,
  type ApprovedBatchGroup,
  type DagNode,
  type ExploreViewProjection,
  type GlobalStageId,
  type GlobalViewProjection,
  type NeedsYouBuckets,
  type NeedsYouEntry,
  type NeedsYouTaskEntry,
  type StageRowItem,
  type StageSection,
  applyTaskFilterShortcutToggle,
  buildNeedsYou,
  buildTaskFilterShortcuts,
  completedMs,
  formatBlockedReasonChip,
  formatCriticalBlockerLabel,
  formatDoneRollupLabel,
  formatTodoCollapsedLabel,
  projectExploreView,
  projectGlobalView,
  projectWorkstreamDag,
  shouldExpandTodoByDefault,
} from './tasks_views.js';
import {
  TaskApiError,
  type TaskUpdateInput,
  type TasksOfflineCacheLike,
  applyTasksOutboxOverlay,
  createOfflineStateCard,
  getTasksOfflineCache,
  isRetryableTaskStatus,
  isTaskNetworkError,
  isTasksOutboxState,
  outboxStatusBadge,
  peekTasksOutbox,
  registerTaskOutboxExecutors,
  submitTaskCreate,
  submitTaskUpdate,
  tasksListFilterKey,
  tasksListPageKey,
  buildTaskRetryUpdate,
  buildTaskUnblockUpdate,
  tasksListScopeKey,
  tasksSummaryCacheKey,
} from './tasks_offline.js';

export const TASKS_BOARD_WIDGET = 'tasks.board' as const;
const MOBILE_TASK_BP_PX = 768;
const DONE_PAGE_LIMIT = 50;
const TAB_FILTERS_STORAGE_KEY = 'tasks.tab_filters.v1';
const SEG_STATUS_ORDER = ['done', 'approved', 'in_review', 'in_progress', 'todo', 'blocked'] as const;
const OVERLAY_SELECTORS = ['imp-dialog[open]', 'imp-confirm-gate[open]', 'imp-omnibox[open]', 'imp-select[open]', 'dialog[open]'] as const;
const TASKS_TAB_ITEMS = Object.freeze([
  Object.freeze({ id: 'global', label: 'Global' }),
  Object.freeze({ id: 'explore', label: 'Explore' }),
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
  capabilities: Object.freeze({
    capabilities: Object.freeze(['ui.read', 'ui.navigate', 'state.read', 'state.write'] as const),
    reads: Object.freeze(['tasks:*', 'sync:*']),
    writes: Object.freeze(['tasks:*']),
  }),
});

export interface TasksBoardHost extends TasksUiHost {
  readonly getSummary?: () => TasksSummarySnapshot | null;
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
    if (id === 'global' || id === 'explore') opts.onTabChange?.(id);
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

function isInteractiveDescendant(target: Element | null, boundary: Element): boolean {
  let cur: Element | null = target;
  while (cur && cur !== boundary) {
    const tag = cur.tagName.toUpperCase();
    if (
      tag === 'A' || tag === 'BUTTON' || tag === 'IMP-BUTTON' || tag === 'IMP-SELECT'
      || tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'SUMMARY'
      || tag === 'FORM' || cur.getAttribute('role') === 'button' || cur.getAttribute('role') === 'link'
      || cur.classList.contains('imp-tasks-card-actions')
      || cur.classList.contains('imp-tasks-options-row')
      || cur.classList.contains('imp-tasks-approval-actions')
    ) {
      return true;
    }
    cur = cur.parentElement;
  }
  return false;
}

function isInteractiveElement(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName.toUpperCase();
  if (
    tag === 'A' || tag === 'BUTTON' || tag === 'IMP-BUTTON' || tag === 'IMP-SELECT'
    || tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'SUMMARY'
  ) {
    return true;
  }
  const role = el.getAttribute('role');
  return role === 'button' || role === 'link' || role === 'tab' || role === 'option' || role === 'menuitem';
}

function isInsideClosedDetailsOrHidden(el: HTMLElement, root: HTMLElement): boolean {
  let cur: HTMLElement | null = el;
  while (cur && cur !== root) {
    if (cur.hidden || cur.hasAttribute('hidden')) return true;
    const parent: HTMLElement | null = cur.parentElement;
    if (parent && parent.tagName.toUpperCase() === 'DETAILS' && cur.tagName.toUpperCase() !== 'SUMMARY') {
      if (!(parent as HTMLDetailsElement).open) return true;
    }
    cur = parent;
  }
  return false;
}

function escAttr(v: string): string {
  return typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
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
  const client = host?.client ?? getDefaultImpClient();
  const outboxState = isTasksOutboxState(host?.state) ? host.state : null;
  const syncSig = host?.state?.sync ?? ctx.state.sync;
  const getCache = (): TasksOfflineCacheLike | null => getTasksOfflineCache(host?.offlineCache);
  const getStoreId = (): string | undefined => syncSig?.peek().storeId;
  const isOffline = (): boolean => syncSig?.peek().phase === 'offline';
  const updateTask = (taskId: string, input: TaskUpdateInput) => {
    const storeId = getStoreId();
    return submitTaskUpdate({
      client,
      outbox: outboxState,
      taskId,
      input,
      ...(storeId !== undefined ? { storeId } : {}),
      signal: sig,
    });
  };
  const getViewer = (): string | undefined => {
    const fromHost = host?.getViewerUserName?.();
    if (fromHost) return fromHost;
    const selfId = ctx.params.peek()['selfId'];
    return typeof selfId === 'string' && selfId.trim() ? selfId.trim() : undefined;
  };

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
  let tasks: readonly TaskRow[] = [];
  let proposals: readonly TaskProposal[] = [];
  let pendingById: ReadonlyMap<string, PendingStatus> = new Map();
  let triageItems: readonly TaskTriageItem[] = [];
  let inboxItems: readonly TaskInboxItem[] = [];
  let pendingApprovals: readonly TaskPendingApproval[] = [];
  const inFlightApprovalIds = new Set<string>();
  const resolvedApprovalGen = new Map<string, number>();
  let approvalMutationGen = 0;
  interface CachedApprovalCard {
    readonly key: string;
    readonly el: HTMLElement;
    readonly ageEl: HTMLElement | null;
  }
  let approvalCardCache = new Map<string, CachedApprovalCard>();
  let nextApprovalCardCache = new Map<string, CachedApprovalCard>();
  let listMergeTrain: MergeTrainSummary | null = null;
  let listDefaultDeferMs: number | null = null;
  let serverWorkstreams: readonly WorkstreamView[] | undefined;
  let serverCompletedWsCount: number | undefined;
  let totalTasks: number | null = null;
  let nextCursorTs: number | null = null;
  let nextCursorId: string | null = null;
  let loading = false;
  let hasLoadedData = false;
  let loadedModeKey = '';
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
  const localTaskPatches = new Map<string, { readonly gen: number; readonly row: TaskRow }>();
  const decidePanelBuilders = new WeakMap<HTMLElement, () => HTMLElement>();
  let lastEpoch = tasksMutationEpoch.peek();
  let errorMsg: string | null = null;
  let dataSig = '';
  let lastBodyKey = '';
  let lastViewKey = '';
  let lastBannerKey = '';
  let lastShortcutsSig = '';
  let lastSyncedQ = '';
  let deferredRender = false;
  let achievedOpen = false;
  const collapsedStages = new Set<GlobalStageId>();
  let todoExpandedOverride: boolean | null = null;
  const expandedBatches = new Set<string>();
  const expandedWorkstreams = new Set<string>();
  const expandedTriageIds = new Set<string>();
  const inFlightTriageIds = new Set<string>();
  const openDecideKeys = new Set<string>();
  const replyDrafts = new Map<string, string>();

  let cursorKey: string | null = null;
  let lastKnownScrollTop = 0;
  let drawerReturnScrollTop: number | null = null;
  let drawerReturnKey: string | null = null;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;
  let reqAc: AbortController | null = null;
  let reqScopeKey: string | null = null;
  let pendingReload = false;
  let pendingReloadWaiters: Array<() => void> = [];
  const flushPendingReloadWaiters = (): void => {
    if (pendingReloadWaiters.length === 0) return;
    const waiters = pendingReloadWaiters;
    pendingReloadWaiters = [];
    for (const resolve of waiters) resolve();
  };
  const notifyOwnMutation = (): void => {
    lastEpoch = tasksMutationEpoch.peek() + 1;
    bumpTasksMutationEpoch(host);
  };
  let inlineDrawerHandle: TasksDetailHandle | null = null;
  let inlineDrawerTaskId = '';
  let currentProfileCtx: TaskProfileContext = {};
  let currentProfileSig = '';
  let currentPrincipals = new Map<string, ResolvedTaskPrincipals>();
  let currentTaskIndex: ReadonlyMap<string, TaskRow> = new Map();
  let ageEls: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
  interface CachedBoardCard {
    readonly key: string;
    readonly el: HTMLElement;
    readonly subEl: HTMLElement | null;
    readonly blockerEl: HTMLElement | null;
    readonly ageEl: HTMLElement | null;
  }
  let cardCache = new Map<string, CachedBoardCard>();
  let nextCardCache = new Map<string, CachedBoardCard>();

  const getMergeTrain = (): MergeTrainSummary | null => listMergeTrain ?? getEffectiveSummary()?.mergeTrain ?? null;
  const getDeferMs = (): number => {
    const v = listDefaultDeferMs ?? getEffectiveSummary()?.defaultDeferMs ?? DEFAULT_TASK_DEFER_MS;
    return Number.isFinite(v) && v >= 60_000 ? v : DEFAULT_TASK_DEFER_MS;
  };
  const fetchModeKey = (tab: TaskTab, r: TasksBoardRouteParams): string => {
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

  const storeReader = createTaskStoreOverlayReader(ctx, host, sig, () => {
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
  if (win) {
    win.addEventListener('resize', () => {
      const m = win.innerWidth < MOBILE_TASK_BP_PX;
      if (isMobileSig.peek() !== m) isMobileSig.value = m;
    }, { signal: sig });
  }

  const shell = doc.createElement('div');
  shell.className = 'imp-tasks-shell';
  shell.setAttribute('data-view', 'tasks');
  root.replaceChildren(shell);

  const mainCol = doc.createElement('div');
  mainCol.className = 'imp-tasks-main';

  // Filter bar: hidden backing state in workbench.shell (page-scoped omnibox owns the UI); inline when standalone.
  const filterBar = doc.createElement('div');
  filterBar.className = 'imp-tasks-filter-bar';
  filterBar.hidden = true;

  const soloTabs = doc.createElement('div');
  soloTabs.className = 'imp-tasks-solo-tabs';
  soloTabs.setAttribute('role', 'tablist');
  soloTabs.setAttribute('aria-label', 'Tasks views');
  const soloTabBtns: Record<TaskTab, HTMLButtonElement> = {
    global: doc.createElement('button'),
    explore: doc.createElement('button'),
  };
  for (const [id, label, keyHint] of [['global', 'Global', '1'], ['explore', 'Explore', '2']] as const) {
    const btn = soloTabBtns[id];
    btn.type = 'button';
    btn.className = 'imp-tasks-solo-tab';
    btn.setAttribute('role', 'tab');
    btn.dataset['tabId'] = id;
    const lbl = doc.createElement('span');
    lbl.textContent = label;
    const kbd = doc.createElement('kbd');
    kbd.className = 'imp-tasks-kbd';
    kbd.textContent = keyHint;
    btn.append(lbl, kbd);
    btn.addEventListener('click', () => setTab(id), { signal: sig });
    soloTabs.appendChild(btn);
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
  const completedToggleBtn = doc.createElement('button');
  completedToggleBtn.type = 'button';
  completedToggleBtn.className = 'imp-tasks-toggle-btn';
  completedToggleBtn.dataset['action'] = 'toggle-completed';
  completedToggleBtn.addEventListener('click', () => {
    const ft = parseTaskFilterTokens(route.filter);
    applyFilterState(
      { ...currentFilterState(), filter: serializeTaskFilterTokens({ ...ft, completed: !ft.completed }) },
      { replace: true },
    );
  }, { signal: sig });

  const scrollEl = doc.createElement('div');
  scrollEl.className = 'imp-tasks-scroll';
  scrollEl.dataset['part'] = 'scroll';
  scrollEl.addEventListener('scroll', () => {
    if ((scrollEl.clientHeight ?? 0) > 0 || !route.task) {
      lastKnownScrollTop = scrollEl.scrollTop ?? 0;
    }
  }, { passive: true, signal: sig });
  const bannerBox = doc.createElement('div');
  bannerBox.className = 'imp-tasks-banner';
  const contentEl = doc.createElement('div');
  contentEl.className = 'imp-tasks-content';
  scrollEl.append(bannerBox, contentEl);
  mainCol.append(filterBar, scrollEl);

  const inlineDrawerHost = doc.createElement('aside');
  inlineDrawerHost.className = 'imp-tasks-inline-drawer';
  inlineDrawerHost.hidden = true;

  // Create-task dialog
  const createDlg = doc.createElement('imp-dialog') as ImpDialog;
  createDlg.title = 'New Task';
  createDlg.size = 'md';
  const createForm = doc.createElement('form');
  createForm.className = 'imp-tasks-create-form';
  const makeField = (label: string, inputEl: HTMLElement): HTMLElement => {
    const isSelect = inputEl.tagName === 'IMP-SELECT';
    const wrap = doc.createElement(isSelect ? 'div' : 'label');
    wrap.className = 'imp-tasks-field';
    const lbl = doc.createElement('span');
    lbl.className = 'imp-tasks-field-label';
    lbl.textContent = label;
    if (isSelect) {
      inputEl.setAttribute('aria-label', label);
      lbl.addEventListener('click', () => inputEl.focus(), { signal: sig });
    }
    wrap.append(lbl, inputEl);
    return wrap;
  };
  const titleInput = doc.createElement('input');
  titleInput.type = 'text';
  titleInput.required = true;
  titleInput.className = 'imp-tasks-input';
  titleInput.placeholder = 'Task title…';
  const summaryInput = doc.createElement('textarea');
  summaryInput.className = 'imp-tasks-textarea';
  summaryInput.rows = 3;
  summaryInput.placeholder = 'Optional summary or acceptance context…';
  const prioInput = doc.createElement('imp-select') as ImpSelect;
  prioInput.className = 'imp-tasks-select';
  prioInput.size = 'sm';
  prioInput.placeholder = 'P2';
  prioInput.options = TASK_PRIORITY_OPTIONS;
  prioInput.value = '2';
  const areaInput = doc.createElement('input');
  areaInput.type = 'text';
  areaInput.className = 'imp-tasks-input';
  areaInput.placeholder = 'e.g. ui, store, tasks';
  const parentInput = doc.createElement('input');
  parentInput.type = 'text';
  parentInput.className = 'imp-tasks-input';
  parentInput.placeholder = 'Optional parent task ID';
  const dependsInput = doc.createElement('input');
  dependsInput.type = 'text';
  dependsInput.className = 'imp-tasks-input';
  dependsInput.placeholder = 'Optional comma-separated prerequisite IDs';
  createForm.noValidate = true;

  const createError = doc.createElement('div');
  createError.className = 'imp-tasks-inline-error';
  createError.setAttribute('role', 'alert');
  createError.hidden = true;
  let creating = false;
  const setCreateError = (msg: string): void => {
    createError.textContent = msg;
    createError.hidden = msg.length === 0;
  };
  const createActions = doc.createElement('div');
  createActions.className = 'imp-tasks-dialog-actions';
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
        if (!sig.aborted) setCreateError(err instanceof Error ? err.message : String(err));
        return;
      } finally {
        setCreateBusy(false);
      }
      notifyOwnMutation();
      await load(false);
      if (!sig.aborted && createdId) openTaskDrawer(createdId, `task:${createdId}`);
    })();
  }, { signal: sig });
  createDlg.appendChild(createForm);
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

  function openTaskDrawer(taskId: string, triggerKey?: string): void {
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
      if (savedKey) {
        syncSelectionAndCursor();
        const el = contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(savedKey)}"]`);
        if (el && !isInsideClosedDetailsOrHidden(el, contentEl)) {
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
    const dropFocus = Boolean(route.focus) && ((tab === 'global' && !isBatchFocus(route.focus)) || (tab === 'explore' && isBatchFocus(route.focus)));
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
    route = { ...route, tab, ...saved, ...(dropFocus ? { focus: '' } : {}) };
    if (filterBox.value !== route.q) {
      lastSyncedQ = route.q;
      filterBox.value = route.q;
    }
    cursorKey = null;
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
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = { tab: 'explore', focus: focusId };
    if (saved.scope !== route.scope) patch.scope = saved.scope;
    if (saved.status !== route.status) patch.status = saved.status || 'all';
    if (saved.filter !== route.filter) patch.filter = saved.filter;
    if (saved.q !== route.q) patch.q = saved.q;
    route = { ...route, tab: 'explore', focus: focusId, ...saved };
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
      inlineDrawerHost.hidden = true;
      return;
    }
    inlineDrawerHost.hidden = false;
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

  interface BoardMutationOpts {
    readonly closeDecide?: boolean;
    readonly clearDraft?: boolean;
    readonly toastTitle?: string;
    readonly toastTone?: ToastOptions['tone'];
    readonly errorTitle?: string;
    readonly onSuccessLocal?: (res: unknown) => void;
  }

  function findNeedsYouCard(itemKey: string): HTMLElement | null {
    const ny = contentEl.querySelector<HTMLElement>('[data-part="needs-you"]');
    return (ny ?? contentEl).querySelector<HTMLElement>(`[data-nav-key="${escAttr(itemKey)}"]`);
  }

  function syncCardBusy(card: HTMLElement, itemKey: string): void {
    const active = inFlightBoardActions.get(itemKey)?.action ?? null;
    const busy = active !== null;
    if (busy) card.dataset['busy'] = 'true';
    else delete card.dataset['busy'];
    for (const btn of card.querySelectorAll<ImpButton>('imp-button[data-board-action]')) {
      const isSelf = busy && btn.dataset['boardAction'] === active;
      if (Boolean(btn.loading) !== isSelf) btn.loading = isSelf;
      const wantDisabled = busy && !isSelf;
      if (Boolean(btn.disabled) !== wantDisabled) btn.disabled = wantDisabled;
    }
    for (const inp of card.querySelectorAll<HTMLInputElement>('input[data-board-input]')) {
      if (inp.disabled !== busy) inp.disabled = busy;
    }
  }

  function syncCardBusyByKey(itemKey: string): void {
    const card = findNeedsYouCard(itemKey);
    if (card) syncCardBusy(card, itemKey);
  }

  function syncCardDecidePanel(card: HTMLElement, itemKey: string): boolean {
    const actions = card.querySelector<HTMLElement>('.imp-tasks-card-actions');
    const build = actions ? decidePanelBuilders.get(actions) : undefined;
    if (!actions || !build) return false;
    const wantOpen = openDecideKeys.has(itemKey);
    const trigger = actions.querySelector<HTMLElement>('[data-action="decide"]');
    if (trigger) trigger.setAttribute('aria-expanded', wantOpen ? 'true' : 'false');
    const existing = actions.querySelector<HTMLElement>('[data-part="decide-panel"]');
    if (wantOpen && !existing) {
      const panel = build();
      panel.dataset['part'] = 'decide-panel';
      actions.appendChild(panel);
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

  const isQueuedMutation = (res: unknown): boolean => isRecord(res) && res['queued'] === true;

  function applyLocalTaskPatch(taskId: string, patch: (cur: TaskRow) => TaskRow): void {
    const idx = baseTasks.findIndex((r) => r.id === taskId);
    if (idx < 0) return;
    const nextRow = patch(baseTasks[idx]!);
    taskMutationGen += 1;
    localTaskPatches.set(taskId, { gen: taskMutationGen, row: nextRow });
    if (localTaskPatches.size > 128) {
      const oldest = localTaskPatches.keys().next().value;
      if (oldest !== undefined) localTaskPatches.delete(oldest);
    }
    baseTasks = baseTasks.map((r, i) => (i === idx ? nextRow : r));
    recomputeTasks();
    renderAll();
  }

  async function runBoardMutation(
    itemKey: string,
    actionId: string,
    fn: () => Promise<unknown>,
    opts: BoardMutationOpts = {},
  ): Promise<void> {
    if (sig.aborted || inFlightBoardActions.has(itemKey)) return;
    const token = ++boardActionSeq;
    const startedStoreGen = storeGen;
    inFlightBoardActions.set(itemKey, { action: actionId, token });
    errorMsg = null;
    renderBanner();
    syncCardBusyByKey(itemKey);
    const clearOwn = (): boolean => {
      if (inFlightBoardActions.get(itemKey)?.token === token) {
        inFlightBoardActions.delete(itemKey);
      }
      return !sig.aborted && storeGen === startedStoreGen;
    };
    try {
      const res = await fn();
      if (!clearOwn()) return;
      if (opts.clearDraft) replyDrafts.delete(itemKey);
      if (opts.closeDecide) openDecideKeys.delete(itemKey);
      const card = findNeedsYouCard(itemKey);
      if (card) {
        if (opts.closeDecide) syncCardDecidePanel(card, itemKey);
        syncCardBusy(card, itemKey);
      }
      const queued = isQueuedMutation(res);
      if (!queued) opts.onSuccessLocal?.(res);
      if (opts.toastTitle) {
        emitBoardToast({
          title: queued ? `${opts.toastTitle} (queued)` : opts.toastTitle,
          tone: opts.toastTone ?? 'ok',
          durationMs: 3000,
        });
      }
      notifyOwnMutation();
      await load(false);
    } catch (err: unknown) {
      if (!clearOwn()) return;
      syncCardBusyByKey(itemKey);
      const status = err instanceof TaskApiError ? err.status : 0;
      const msg = err instanceof Error && err.message.trim() ? err.message.trim() : String(err);
      errorMsg = msg;
      renderBanner();
      emitBoardToast({
        title: status === 409 ? 'Task changed — refreshing' : (opts.errorTitle ?? 'Action failed'),
        description: escapeTaskApprovalText(msg),
        tone: status === 409 ? 'warn' : 'danger',
        durationMs: 5000,
      });
      if (status === 409) void load(false);
    }
  }

  function emitBoardToast(opts: ToastOptions): void {
    if (sig.aborted) return;
    try {
      toast({ ...opts, document: doc });
    } catch {
      /* ignore non-browser test documents */
    }
  }

  function markApprovalResolved(id: string): void {
    approvalMutationGen += 1;
    resolvedApprovalGen.set(id, approvalMutationGen);
    if (resolvedApprovalGen.size > 128) {
      const oldest = resolvedApprovalGen.keys().next().value;
      if (oldest !== undefined) resolvedApprovalGen.delete(oldest);
    }
  }

  function dismissApprovalLocal(id: string): void {
    const nextApprovals = pendingApprovals.filter((a) => a.id !== id);
    const nextInbox = inboxItems.filter((ib) => ib.id !== id);
    if (nextApprovals.length === pendingApprovals.length && nextInbox.length === inboxItems.length) return;
    pendingApprovals = nextApprovals;
    inboxItems = nextInbox;
    rebuildDataSig();
    renderAll();
  }

  function dispatchApprovalResolved(id: string): void {
    if (sig.aborted || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    doc.dispatchEvent(new CustomEvent(TASKS_TOOL_ACCESS_SYNC_EVENT, {
      detail: { kind: 'resolved', id, storeId: (getStoreId() ?? 'default').trim() || 'default', source: 'tasks' },
    }));
  }

  async function respondToApproval(ap: TaskPendingApproval, decision: TaskApprovalDecision): Promise<void> {
    if (sig.aborted || inFlightApprovalIds.has(ap.id)) return;
    inFlightApprovalIds.add(ap.id);
    errorMsg = null;
    renderAll();
    try {
      const raw = await postTaskJson(
        client,
        'POST',
        `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ap.id)}/respond`,
        { decision },
        getStoreId(),
        sig,
      );
      inFlightApprovalIds.delete(ap.id);
      if (sig.aborted) return;
      const itemRaw = raw && typeof raw === 'object' ? (raw as Record<string, unknown>)['item'] : null;
      const resolved = parseTaskPendingApproval(itemRaw) ?? ap;
      const cleanSubj = escapeTaskApprovalText(taskApprovalSubject(resolved));
      const shortSubj = cleanSubj.length > 64 ? `${cleanSubj.slice(0, 61)}\u2026` : cleanSubj;
      const ttlLabel = formatTaskApprovalTtl(resolved.ttl_secs ?? ap.ttl_secs, isNetTaskApproval(resolved));
      const title = decision === 'allow_once'
        ? `Allowed ${shortSubj} once`
        : decision === 'deny'
          ? `Denied ${shortSubj}`
          : `Allowed ${shortSubj} for ${ttlLabel}`;
      markApprovalResolved(ap.id);
      dismissApprovalLocal(ap.id);
      emitBoardToast({ title, tone: decision === 'deny' ? 'neutral' : 'ok', durationMs: 3000 });
      dispatchApprovalResolved(ap.id);
      notifyOwnMutation();
      void load(false);
    } catch (err: unknown) {
      inFlightApprovalIds.delete(ap.id);
      if (sig.aborted) return;
      const status = err instanceof TaskApiError ? err.status : 0;
      if (status === 409) {
        markApprovalResolved(ap.id);
        dismissApprovalLocal(ap.id);
        emitBoardToast({ title: 'Already resolved', tone: 'neutral', durationMs: 2500 });
        dispatchApprovalResolved(ap.id);
        notifyOwnMutation();
        void load(false);
        return;
      }
      if (resolvedApprovalGen.has(ap.id)) {
        renderAll();
        return;
      }
      const retryable = isRetryableTaskStatus(status);
      const msg = escapeTaskApprovalText(err instanceof Error && err.message.trim() ? err.message.trim() : String(err));
      errorMsg = msg;
      renderAll();
      emitBoardToast({
        title: retryable ? 'Could not send approval' : 'Approval rejected',
        description: msg,
        tone: 'danger',
        durationMs: 5000,
        ...(retryable ? { action: { label: 'Retry', onAction: () => respondToApproval(ap, decision) } } : {}),
      });
    }
  }

  const patchTask = (t: TaskRow, payload: Record<string, unknown>): Promise<unknown> =>
    postTaskJson(client, 'PATCH', `${TASKS_LIST_PATH}/${encodeURIComponent(t.id)}`, { expected_version: t.version, ...payload }, getStoreId(), sig);

  function makeStateCard(title: string, description: string, action?: HTMLElement): HTMLElement {
    const card = doc.createElement('imp-state-card') as ImpStateCard;
    card.className = 'imp-tasks-empty-state';
    card.kind = 'empty';
    card.title = title;
    card.description = description;
    if (action) card.appendChild(action);
    return card;
  }

  function makeClearBtn(label = 'Clear filters'): HTMLElement {
    return createBtnEl(doc, label, { variant: 'secondary', onClick: () => clearAllFilters(true) });
  }

  function makeWorkstreamChip(rootId: string, rootTitle: string): HTMLElement {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-tasks-ws-chip';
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
      const stub = doc.createElement('span');
      stub.className = 'imp-tasks-dep-stub';
      stub.textContent = prereq.stub || (prereq.deleted ? `Deleted prereq (${prereq.id})` : `Prereq unavailable (${prereq.id})`);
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
    const hidePartial = !isPartial || (tasks.length === 0 && loading);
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
      const msg = doc.createElement('span');
      msg.textContent = errorMsg;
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
    bannerBox.appendChild(msg);
    if (hasCursor) {
      if (olderOfflineUncached) {
        const note = doc.createElement('span');
        note.className = 'imp-tasks-stub';
        note.textContent = 'Older tasks unavailable offline';
        bannerBox.appendChild(note);
      } else {
        bannerBox.appendChild(createBtnEl(doc, 'Load more', { variant: 'outline', disabled: loading, onClick: () => void load(true) }));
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
    const form = doc.createElement('form');
    form.className = 'imp-tasks-reply-form';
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
    const el = doc.createElement('div');
    el.className = 'imp-tasks-card-blocker';
    el.setAttribute('data-category', blocker.category);
    el.setAttribute('data-tone', blockerTone(blocker.category));
    el.title = blocker.summary;
    setTaskInlineMarkdown(el, blocker.summary, mdOpts);
    return el;
  }

  function renderNeedsYouTaskCard(entry: NeedsYouTaskEntry, viewer: string | undefined): HTMLElement {
    const t = entry.task;
    const pr = principalsOf(t);
    const actor = t.decision?.requested_by && !pr.worker && !pr.reviewer ? t.decision.requested_by : pr.primary;
    const deferMs = getDeferMs();
    const deferDur = formatTaskCompactDuration(deferMs);
    const deferLabel = `Defer ${deferDur}`;
    const overlayBody = storeReader.readOverlay(t.id)?.body;
    const stallDiag = entry.reason === 'stalled'
      ? resolveTaskStallDiagnosis(t, entry.attention, { deferMs, overlayBody })
      : null;
    const blocker = resolveCardBlocker(t, entry.unresolvedPrereqs, viewer);
    const useBlockerPrompt = !stallDiag && t.status === 'blocked' && blocker !== null && !t.decision?.question;
    const showBlockerLine = !stallDiag && blocker !== null && !useBlockerPrompt;
    const askText = useBlockerPrompt ? blocker.summary : entry.attention.ask;
    const askIsBlock = !useBlockerPrompt && hasTaskBlockMarkdown(askText);
    const cacheId = `ny:${t.id}`;
    const attachedApprovals = entry.pendingApprovals ?? [];
    const approvalOnly = attachedApprovals.length > 0
      && isApprovalOnlyAttention(entry.attention)
      && !t.decision
      && t.status !== 'needs_decision';
    const approvalBusy = attachedApprovals.map((a) => inFlightApprovalIds.has(a.id));
    const cardKey = JSON.stringify([
      entry.reason, t.version, t.title, t.status, t.priority, entry.parentTitle, entry.rootId, entry.rootTitle,
      attachedApprovals, approvalOnly, approvalBusy, approvalOnly ? askText : '',
      entry.unblocksCount, entry.primaryArea, actor, t.decision?.id, t.decision?.options,
      t.review, t.change, entry.unresolvedPrereqs, askIsBlock, entry.attention.stall_kind ?? '',
      blocker?.category ?? '', blocker?.label ?? '', useBlockerPrompt, showBlockerLine,
      stallDiag, deferLabel,
      viewer ?? '', currentProfileSig, pendingById.get(t.id) ?? '',
    ]);
    const cached = cardCache.get(cacheId);
    if (cached && cached.key === cardKey) {
      if (cached.blockerEl && blocker) {
        cached.blockerEl.title = blocker.summary;
        setTaskInlineMarkdown(cached.blockerEl, blocker.summary, mdOpts);
      }
      if (cached.subEl) {
        if (useBlockerPrompt) cached.subEl.title = blocker.summary;
        setTaskRichMarkdown(cached.subEl, askText, mdOpts);
      }
      if (cached.ageEl && entry.sinceMs > 0) {
        const nextAge = formatRelativeAge(entry.sinceMs);
        if (cached.ageEl.textContent !== nextAge) cached.ageEl.textContent = nextAge;
        ageEls.push({ el: cached.ageEl, ts: entry.sinceMs });
      }
      syncCardDecidePanel(cached.el, entry.key);
      syncCardBusy(cached.el, entry.key);
      nextCardCache.set(cacheId, cached);
      return cached.el;
    }
    if (approvalOnly) {
      const reused = reuseApprovalCard(cacheId, cardKey, entry.sinceMs);
      if (reused) return reused;
    }

    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-attention-card';
    card.dataset['taskId'] = t.id;
    card.dataset['attentionReason'] = entry.reason;
    if (stallDiag) card.dataset['stallTone'] = stallDiag.tone;
    card.dataset['navKey'] = entry.key;
    card.tabIndex = -1;
    card.addEventListener('click', (ev) => {
      if (isInteractiveDescendant(ev.target as Element | null, card)) return;
      openTaskDrawer(t.id, entry.key);
    });

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const titleWrap = doc.createElement('div');
    titleWrap.className = 'imp-tasks-card-title-wrap';
    const eyebrow = doc.createElement('div');
    eyebrow.className = 'imp-tasks-card-eyebrow';
    if (entry.parentTitle) {
      const crumb = doc.createElement('span');
      crumb.className = 'imp-tasks-card-parent';
      crumb.title = entry.parentTitle;
      setTaskInlineMarkdown(crumb, normalizeTaskInlineMarkdown(entry.parentTitle), mdOpts);
      const sep = doc.createElement('span');
      sep.className = 'imp-tasks-card-sep';
      sep.setAttribute('aria-hidden', 'true');
      sep.textContent = '/';
      eyebrow.append(crumb, sep);
    }
    const idSpan = doc.createElement('span');
    idSpan.className = 'imp-tasks-card-id';
    idSpan.textContent = t.id;
    eyebrow.appendChild(idSpan);
    titleWrap.append(
      eyebrow,
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => openTaskDrawer(t.id, entry.key), mdOpts),
    );

    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.append(
      createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)),
      createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
    );
    const attOb = outboxStatusBadge(pendingById.get(t.id));
    if (attOb) meta.appendChild(createBadgeEl(doc, attOb.label, attOb.tone, 'outline'));
    if (stallDiag) {
      meta.appendChild(createBadgeEl(doc, stallDiag.badgeLabel, stallDiag.tone, 'soft'));
      if (blocker?.category === 'dependency') {
        meta.appendChild(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
      }
    } else if (blocker && (t.status !== 'blocked' || blocker.label !== 'Blocked')) {
      meta.appendChild(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
    }
    if (entry.unblocksCount > 0) {
      const blast = createBadgeEl(doc, `unblocks ${entry.unblocksCount} task${entry.unblocksCount === 1 ? '' : 's'}`, 'warn');
      blast.dataset['part'] = 'blast-radius';
      meta.appendChild(blast);
    }
    if (entry.reason === 'review') {
      const ref = t.change?.pending_change ?? t.change?.submitted_change;
      if (ref) {
        const ds = t.change?.diff_stat;
        meta.appendChild(createBadgeEl(doc, ds ? `${ref} +${ds.additions}/-${ds.deletions}` : ref, 'accent', 'outline'));
      }
      if (t.review) meta.appendChild(createBadgeEl(doc, `r${t.review.round}`, 'info', 'outline'));
    } else if (entry.reason === 'triage') {
      const origTag = t.tags.find((tg) => tg.toLowerCase().startsWith('origin:'));
      meta.appendChild(createBadgeEl(doc, origTag ? origTag.slice(7) : 'intake', 'info', 'outline'));
    }
    if (entry.primaryArea) meta.appendChild(createBadgeEl(doc, entry.primaryArea, 'neutral', 'outline'));
    const actorInStallBox = Boolean(
      actor
      && stallDiag?.actor
      && stallDiag.actorStatusText
      && stripAgentPrincipal(actor).toLowerCase() === stripAgentPrincipal(stallDiag.actor).toLowerCase(),
    );
    if (actor && !actorInStallBox) meta.appendChild(createTaskPrincipalBadge(doc, actor, mdOpts, 'info', 'outline'));
    const dupRootChip = Boolean(
      entry.parentTitle
      && entry.rootTitle
      && entry.rootTitle.trim() === entry.parentTitle.trim(),
    );
    if (entry.rootId && entry.rootTitle && !dupRootChip) {
      meta.appendChild(makeWorkstreamChip(entry.rootId, entry.rootTitle));
    }
    let ageEl: HTMLElement | null = null;
    if (entry.sinceMs > 0) {
      ageEl = doc.createElement('span');
      ageEl.className = 'imp-tasks-age';
      ageEl.textContent = formatRelativeAge(entry.sinceMs);
      ageEls.push({ el: ageEl, ts: entry.sinceMs });
      meta.appendChild(ageEl);
    }
    top.append(titleWrap, meta);
    card.appendChild(top);

    let blockerEl: HTMLElement | null = null;
    if (showBlockerLine && blocker) {
      blockerEl = makeCardBlockerEl(blocker);
      card.appendChild(blockerEl);
    }

    let subEl: HTMLElement | null = null;
    if (stallDiag) {
      card.appendChild(renderTaskStallBox(doc, stallDiag, mdOpts));
    } else {
      subEl = doc.createElement('div');
      subEl.className = useBlockerPrompt
        ? 'imp-tasks-card-prompt is-clamped imp-tasks-card-blocker'
        : (askIsBlock ? 'imp-tasks-card-prompt' : 'imp-tasks-card-prompt is-clamped');
      if (useBlockerPrompt) {
        subEl.setAttribute('data-category', blocker.category);
        subEl.setAttribute('data-tone', blockerTone(blocker.category));
        subEl.title = blocker.summary;
      }
      setTaskRichMarkdown(subEl, askText, mdOpts);
      if (!approvalOnly || askText !== entry.attention.ask) card.appendChild(subEl);
    }

    if (entry.unresolvedPrereqs.length > 0) {
      const depsRow = doc.createElement('div');
      depsRow.className = 'imp-tasks-deps-row';
      depsRow.setAttribute('aria-label', formatBlockedByTasks(entry.unresolvedPrereqs.length));
      for (const p of entry.unresolvedPrereqs.slice(0, 3)) depsRow.appendChild(makePrereqChip(p));
      card.appendChild(depsRow);
    }

    for (const ap of attachedApprovals) {
      card.appendChild(renderApprovalBlock(ap, { attached: true, showTaskLink: false, navKey: entry.key }));
    }

    if (approvalOnly) {
      nextApprovalCardCache.set(cacheId, { key: cardKey, el: card, ageEl });
      return card;
    }

    const actions = doc.createElement('div');
    actions.className = 'imp-tasks-card-actions';
    const row = doc.createElement('div');
    row.className = 'imp-tasks-options-row';
    const viewerWaits = viewerWaitTargetsOf(t, viewer);
    const rmWait = viewerWaits.length > 0 ? { waiting_on: { remove: viewerWaits, reason: 'cleared' } } : {};

    const itemKey = entry.key;
    const canClearStallLocally = entry.attention.stall_kind !== 'conflict_peeled'
      && !(t.waiting_on ?? []).some((w) => w.kind === 'external');
    const makeResumePatch = (nextStatus: 'todo' | 'in_progress', res: unknown) => (cur: TaskRow): TaskRow => ({
      ...cur,
      status: nextStatus,
      version: extractMutationVersion(res, cur.version + 1),
      updated_at: Date.now(),
      tags: [...cur.tags.filter((tg) => !tg.startsWith('status:') && tg !== 'circuit-open' && tg !== 'parked'), `status:${nextStatus}`],
      blocked_kind: null,
      blocked_reason: null,
      parked_reason: null,
      parked_stage: null,
      circuit_open: false,
      ...(cur.blocker && cur.blocker.category !== 'dependency' ? { blocker: null } : {}),
      ...(canClearStallLocally ? { attention: null, attention_reason: null } : {}),
    });
    const runDefer = (): void => {
      void runBoardMutation(
        itemKey,
        'defer',
        () => deferTask(client, t, deferMs, getStoreId(), sig),
        {
          closeDecide: true,
          toastTitle: `Deferred ${t.id}`,
          toastTone: 'neutral',
          onSuccessLocal: (res) => applyLocalTaskPatch(t.id, (cur) => ({
            ...cur,
            version: extractMutationVersion(res, cur.version + 1),
            updated_at: Date.now(),
            deferred_until_ms: Date.now() + deferMs,
            attention: null,
            attention_reason: null,
          })),
        },
      );
    };

    if (stallDiag) {
      appendTaskStallActions(doc, row, stallDiag, {
        deferLabel,
        deferDuration: deferDur,
        disabled: false,
        onRetry: () => void runBoardMutation(
          itemKey,
          'retry',
          () => updateTask(t.id, buildTaskRetryUpdate(t.version)),
          {
            closeDecide: true,
            toastTitle: `Retry requested for ${t.id}`,
            errorTitle: `Could not retry ${t.id}`,
            onSuccessLocal: (res) => applyLocalTaskPatch(t.id, makeResumePatch('todo', res)),
          },
        ),
        onUnblock: () => void runBoardMutation(
          itemKey,
          'unblock',
          () => updateTask(t.id, buildTaskUnblockUpdate(t.version)),
          {
            closeDecide: true,
            toastTitle: `Unblocked ${t.id}`,
            errorTitle: `Could not unblock ${t.id}`,
            onSuccessLocal: (res) => applyLocalTaskPatch(t.id, makeResumePatch('in_progress', res)),
          },
        ),
        onPark: () => void runBoardMutation(
          itemKey,
          'park',
          () => patchTask(t, { status: 'blocked', blocked_kind: 'parked', add_tags: ['parked'] }),
          {
            closeDecide: true,
            toastTitle: `Parked ${t.id}`,
            toastTone: 'neutral',
            errorTitle: `Could not park ${t.id}`,
            onSuccessLocal: (res) => applyLocalTaskPatch(t.id, (cur) => ({
              ...cur,
              status: 'blocked',
              blocked_kind: 'parked',
              version: extractMutationVersion(res, cur.version + 1),
              updated_at: Date.now(),
              tags: [...new Set([...cur.tags.filter((tg) => !tg.startsWith('status:')), 'status:blocked', 'parked'])],
              blocker: null,
              attention: null,
              attention_reason: null,
            })),
          },
        ),
        onDefer: runDefer,
        onInspect: () => openTaskDrawer(t.id, itemKey),
      });
      for (const btn of row.querySelectorAll<ImpButton>('imp-button[data-action]')) {
        const act = btn.dataset['action'];
        if (act && act !== 'inspect') btn.dataset['boardAction'] = act;
      }
    } else {
      if (entry.reason === 'decision') {
        for (const [optIdx, optText] of (t.decision?.options ?? []).entries()) {
          row.appendChild(makeBoardActionBtn(itemKey, `option:${optIdx}`, optText, {
            variant: 'primary',
            className: 'imp-tasks-md-btn',
            markdown: true,
            onClick: () => void runBoardMutation(
              itemKey,
              `option:${optIdx}`,
              () => submitTaskDecisionOrUnblock(client, t, optText, getStoreId(), sig, outboxState),
              { closeDecide: true, toastTitle: `Decision sent for ${t.id}` },
            ),
          }));
        }
        row.appendChild(makeBoardActionBtn(itemKey, 'decide', 'Reply', {
          variant: (t.decision?.options.length ?? 0) > 0 ? 'secondary' : 'primary',
          title: 'Write a decision reply',
          onClick: () => toggleDecidePanel(itemKey),
        }));
      } else if (entry.reason === 'review') {
        row.append(
          makeBoardActionBtn(itemKey, 'approve', 'Approve', {
            variant: 'primary',
            onClick: () => void runBoardMutation(
              itemKey,
              'approve',
              () => patchTask(t, { verdict: 'approve' }),
              { closeDecide: true, toastTitle: `Approved ${t.id}` },
            ),
          }),
          makeBoardActionBtn(itemKey, 'decide', 'Request changes', {
            variant: 'secondary',
            title: 'Request changes with a note',
            onClick: () => toggleDecidePanel(itemKey),
          }),
        );
      } else {
        row.append(
          makeBoardActionBtn(itemKey, 'accept', 'Accept', {
            variant: 'primary',
            onClick: () => void runBoardMutation(
              itemKey,
              'accept',
              () => patchTask(t, { remove_tags: ['triage'], ...rmWait }),
              { toastTitle: `Accepted ${t.id}` },
            ),
          }),
          makeBoardActionBtn(itemKey, 'reject', 'Reject', {
            variant: 'danger',
            onClick: () => void runBoardMutation(
              itemKey,
              'reject',
              () => patchTask(t, { status: 'archived', resolution: 'wontfix', remove_tags: ['triage'], ...rmWait }),
              { toastTitle: `Rejected ${t.id}`, toastTone: 'neutral' },
            ),
          }),
        );
      }
      row.appendChild(makeBoardActionBtn(itemKey, 'defer', deferLabel, {
        variant: 'ghost',
        title: `Snooze from Needs You for ${deferDur}`,
        onClick: runDefer,
      }));
    }
    actions.appendChild(row);

    const hasDecidePanel = !stallDiag && entry.reason !== 'triage';
    if (hasDecidePanel) {
      decidePanelBuilders.set(actions, () => {
        if (entry.reason === 'review') {
          return makeInlineReplyForm(
            itemKey,
            'Request changes note…',
            'Request changes',
            (val) => void runBoardMutation(
              itemKey,
              'reply',
              () => patchTask(t, { verdict: 'changes', reply: val }),
              { closeDecide: true, clearDraft: true, toastTitle: `Requested changes on ${t.id}`, toastTone: 'neutral' },
            ),
          );
        }
        return makeInlineReplyForm(
          itemKey,
          'Write decision reply…',
          'Send',
          (val) => void runBoardMutation(
            itemKey,
            'reply',
            () => submitTaskDecisionOrUnblock(client, t, val, getStoreId(), sig, outboxState),
            { closeDecide: true, clearDraft: true, toastTitle: `Reply sent for ${t.id}` },
          ),
        );
      });
    }
    card.appendChild(actions);
    if (hasDecidePanel) syncCardDecidePanel(card, itemKey);
    syncCardBusy(card, itemKey);
    nextCardCache.set(cacheId, { key: cardKey, el: card, subEl, blockerEl, ageEl });
    return card;
  }

  function renderProposalCard(p: TaskProposal): HTMLElement {
    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-proposal-card imp-tasks-attention-card';
    card.dataset['proposalId'] = p.id;
    card.dataset['attentionReason'] = 'triage';
    card.dataset['navKey'] = `proposal:${p.id}`;
    card.tabIndex = -1;

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const title = doc.createElement('div');
    title.className = 'imp-tasks-proposal-title';
    setTaskInlineMarkdown(title, p.title, mdOpts);
    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.appendChild(createBadgeEl(doc, 'proposal', 'info'));
    if (p.area) meta.appendChild(createBadgeEl(doc, p.area, 'neutral', 'outline'));
    if (p.rule) meta.appendChild(createBadgeEl(doc, p.rule, 'neutral', 'outline'));
    const propOb = outboxStatusBadge(pendingById.get(p.id));
    if (propOb) meta.appendChild(createBadgeEl(doc, propOb.label, propOb.tone, 'outline'));
    if (p.updated_at > 0) {
      const age = doc.createElement('span');
      age.className = 'imp-tasks-age';
      age.textContent = formatRelativeAge(p.updated_at);
      ageEls.push({ el: age, ts: p.updated_at });
      meta.appendChild(age);
    }
    top.append(title, meta);
    card.appendChild(top);

    if (p.members.length > 0) {
      const chips = doc.createElement('div');
      chips.className = 'imp-tasks-chip-row';
      for (const m of p.members) {
        if (m.exists) {
          chips.appendChild(createBtnEl(doc, m.title || m.id, {
            variant: 'outline',
            className: 'imp-tasks-md-btn',
            markdown: true,
            onClick: () => openTaskDrawer(m.id, `proposal:${p.id}`),
          }));
        } else {
          const stub = doc.createElement('span');
          stub.className = 'imp-tasks-stub';
          stub.textContent = `Missing (${m.id})`;
          chips.appendChild(stub);
        }
      }
      card.appendChild(chips);
    }

    const propKey = `proposal:${p.id}`;
    const row = doc.createElement('div');
    row.className = 'imp-tasks-options-row';
    row.append(
      makeBoardActionBtn(propKey, 'accept', 'Accept', { variant: 'primary', onClick: () => void runBoardMutation(propKey, 'accept', () => resolveTaskProposal(client, p.id, 'accept', getStoreId(), undefined, sig, { expectedVersion: p.node_version, memberIds: p.member_ids, outbox: outboxState }), { toastTitle: 'Proposal accepted' }) }),
      makeBoardActionBtn(propKey, 'dismiss', 'Dismiss', { variant: 'secondary', onClick: () => void runBoardMutation(propKey, 'dismiss', () => resolveTaskProposal(client, p.id, 'dismiss', getStoreId(), undefined, sig, { expectedVersion: p.node_version, memberIds: p.member_ids, outbox: outboxState }), { toastTitle: 'Proposal dismissed', toastTone: 'neutral' }) }),
      makeBoardActionBtn(propKey, 'defer', 'Defer', { variant: 'ghost', onClick: () => void runBoardMutation(propKey, 'defer', () => resolveTaskProposal(client, p.id, 'defer', getStoreId(), undefined, sig, { expectedVersion: p.node_version, memberIds: p.member_ids, outbox: outboxState, deferredUntilMs: Date.now() + getDeferMs() }), { toastTitle: 'Proposal deferred', toastTone: 'neutral' }) }),
    );
    card.appendChild(row);
    syncCardBusy(card, propKey);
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

  async function respondToTriage(
    tr: TaskTriageItem,
    actionPath: string,
    action: 'accept' | 'reject' | 'defer',
  ): Promise<void> {
    if (sig.aborted || inFlightTriageIds.has(tr.id)) return;
    const deferMs = getDeferMs();
    const deferLabel = formatTaskCompactDuration(deferMs);
    inFlightTriageIds.add(tr.id);
    errorMsg = null;
    renderAll();
    try {
      await postTaskJson(client, 'POST', actionPath, {
        action,
        ...(tr.expected_revision ? { expected_revision: tr.expected_revision } : {}),
        ...(action === 'defer' ? { defer_until_ms: Date.now() + deferMs } : {}),
      }, getStoreId(), sig);
      inFlightTriageIds.delete(tr.id);
      if (sig.aborted) return;
      expandedTriageIds.delete(tr.id);
      triageItems = triageItems.filter((it) => it.id !== tr.id);
      rebuildDataSig();
      renderAll();
      const toastTitle = action === 'accept'
        ? 'Accepted \u2014 task queued'
        : action === 'reject'
          ? 'Rejected \u2014 closed'
          : `Deferred for ${deferLabel}`;
      emitBoardToast({ title: toastTitle, tone: action === 'accept' ? 'ok' : 'neutral', durationMs: 3000 });
      notifyOwnMutation();
      void load(false);
    } catch (err: unknown) {
      inFlightTriageIds.delete(tr.id);
      if (sig.aborted) return;
      const status = err instanceof TaskApiError ? err.status : 0;
      const msg = escapeTaskApprovalText(err instanceof Error && err.message.trim() ? err.message.trim() : String(err));
      if (status === 409 || status === 404) {
        notifyOwnMutation();
        await load(false);
        if (sig.aborted) return;
      }
      errorMsg = msg;
      renderAll();
    }
  }

  function makeTriageChipBtn(
    label: string,
    opts: { readonly title?: string; readonly variant?: 'task' | 'link' | 'more'; readonly onClick: () => void },
  ): HTMLButtonElement {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-tasks-triage-chip';
    if (opts.variant) btn.dataset['variant'] = opts.variant;
    if (opts.title) btn.title = opts.title;
    const pill = doc.createElement('span');
    pill.className = 'imp-tasks-triage-chip-pill';
    pill.textContent = label;
    btn.appendChild(pill);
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
    const busy = inFlightTriageIds.has(tr.id);
    const deferLabel = formatTaskCompactDuration(getDeferMs());
    const cacheId = `tr:${tr.id}`;
    const cardKey = JSON.stringify([tr, expanded, busy, deferLabel, currentProfileSig]);
    const cached = cardCache.get(cacheId);
    if (cached && cached.key === cardKey) {
      if (cached.ageEl && tr.updated_at > 0) {
        const nextAge = formatRelativeAge(tr.updated_at);
        if (cached.ageEl.textContent !== nextAge) cached.ageEl.textContent = nextAge;
        ageEls.push({ el: cached.ageEl, ts: tr.updated_at });
      }
      nextCardCache.set(cacheId, cached);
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

    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-attention-card imp-tasks-triage-card';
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
    const metaRow = doc.createElement('div');
    metaRow.className = 'imp-tasks-triage-meta-row';
    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.appendChild(createBadgeEl(doc, kindLabel, 'info'));
    if (tc?.blocks_landing === true) {
      meta.appendChild(createBadgeEl(doc, 'Blocks landing', 'danger', 'outline'));
    } else if (tc?.blocks_landing === false) {
      meta.appendChild(createBadgeEl(doc, 'Non-blocking', 'neutral', 'outline'));
    }
    if (!tr.trusted) {
      meta.appendChild(createBadgeEl(doc, 'Untrusted', 'warn', 'outline'));
    } else if (!isAutomated) {
      meta.appendChild(createBadgeEl(doc, 'Trusted', 'ok', 'outline'));
    }
    meta.appendChild(createBadgeEl(doc, `P${tr.priority}`, priorityTone(tr.priority), 'outline'));
    if (tc?.re_triage_reason === 'defer_expired') {
      meta.appendChild(createBadgeEl(doc, 'Snooze ended', 'info', 'outline'));
    } else if (tc?.re_triage_reason === 'revision_changed') {
      meta.appendChild(createBadgeEl(doc, 'Updated', 'warn', 'outline'));
    } else if (tc?.re_triage_reason) {
      meta.appendChild(createBadgeEl(doc, escapeTaskApprovalText(formatTriageLabel(tc.re_triage_reason)), 'info', 'outline'));
    }
    metaRow.appendChild(meta);
    let ageEl: HTMLElement | null = null;
    if (tr.updated_at > 0) {
      ageEl = doc.createElement('span');
      ageEl.className = 'imp-tasks-age imp-tasks-triage-age';
      ageEl.textContent = formatRelativeAge(tr.updated_at);
      ageEls.push({ el: ageEl, ts: tr.updated_at });
      metaRow.appendChild(ageEl);
    }
    card.appendChild(metaRow);

    // 2. Eyebrow + headline + compact summary ("What is this?")
    const eyebrowParts: string[] = [sourceLabel];
    if (ruleLabel && ruleLabel.toLowerCase() !== sourceLabel.toLowerCase()) eyebrowParts.push(ruleLabel);
    if (ruleId && ruleId.length <= 14 && ruleId.toLowerCase() !== ruleLabel.toLowerCase()) eyebrowParts.push(ruleId);
    if (!isAutomated && tr.author && tr.author.trim() !== tr.source.trim()) {
      eyebrowParts.push(`by ${escapeTaskApprovalText(tr.author.trim())}`);
    }
    const headWrap = doc.createElement('div');
    headWrap.className = 'imp-tasks-triage-head';
    const eyebrow = doc.createElement('div');
    eyebrow.className = 'imp-tasks-triage-eyebrow';
    eyebrow.dataset['part'] = 'triage-eyebrow';
    eyebrow.textContent = eyebrowParts.join(' \u00b7 ');
    const title = doc.createElement('div');
    title.className = 'imp-tasks-triage-headline';
    title.dataset['part'] = 'triage-headline';
    setTriageText(title, headline);
    headWrap.append(eyebrow, title);
    if (summary) {
      const sumEl = doc.createElement('p');
      sumEl.className = 'imp-tasks-triage-summary';
      sumEl.dataset['part'] = 'triage-summary';
      setTriageText(sumEl, summary);
      headWrap.appendChild(sumEl);
    }
    card.appendChild(headWrap);

    // 3. Plain-English impact ("Why does this matter?") + optional caveat
    if (tc?.why_it_matters) {
      const why = doc.createElement('p');
      why.className = 'imp-tasks-triage-why';
      why.dataset['part'] = 'triage-why';
      const key = doc.createElement('span');
      key.className = 'imp-tasks-triage-key';
      key.textContent = 'Why it matters: ';
      const body = doc.createElement('span');
      setTriageText(body, tc.why_it_matters);
      why.append(key, body);
      card.appendChild(why);
    }
    if (tc?.caveat) {
      const caveat = doc.createElement('p');
      caveat.className = 'imp-tasks-triage-caveat';
      caveat.dataset['part'] = 'triage-caveat';
      const key = doc.createElement('span');
      key.className = 'imp-tasks-triage-key';
      key.textContent = 'Note: ';
      const body = doc.createElement('span');
      body.textContent = escapeTaskApprovalText(tc.caveat);
      caveat.append(key, body);
      card.appendChild(caveat);
    }

    // 4. Scope & clickable links ("What does this relate to?")
    const previewTasks = relatedTasks.filter((rt) => rt.exists).slice(0, 3);
    const hiddenTaskCount = relatedTasks.length - previewTasks.length;
    const hasChips = previewTasks.length > 0 || hiddenTaskCount > 0 || relatedLinks.length > 0 || Boolean(safeUrl);
    if (scopeLabel || hasChips) {
      const rel = doc.createElement('div');
      rel.className = 'imp-tasks-triage-related';
      rel.dataset['part'] = 'triage-related';
      const relLabel = doc.createElement('div');
      relLabel.className = 'imp-tasks-triage-scope';
      const key = doc.createElement('span');
      key.className = 'imp-tasks-triage-key';
      key.textContent = scopeLabel ? 'Relates to: ' : 'Relates to';
      relLabel.appendChild(key);
      if (scopeLabel) relLabel.appendChild(doc.createTextNode(scopeLabel));
      rel.appendChild(relLabel);

      if (hasChips) {
        const chips = doc.createElement('div');
        chips.className = 'imp-tasks-triage-chips';
        for (const rt of previewTasks) {
          const safeId = escapeTaskApprovalText(rt.id);
          const safeTitle = rt.title ? `${safeId} \u00b7 ${escapeTaskApprovalText(rt.title)}` : safeId;
          const btn = makeTriageChipBtn(safeId, {
            variant: 'task',
            title: `Open ${safeTitle}`,
            onClick: () => openTaskDrawer(rt.id, navKey),
          });
          btn.dataset['taskLink'] = rt.id;
          chips.appendChild(btn);
        }
        if (hiddenTaskCount > 0 && !expanded) {
          chips.appendChild(makeTriageChipBtn(`+${hiddenTaskCount} more`, {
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
          chips.appendChild(btn);
        }
        if (safeUrl) {
          const link = doc.createElement('a');
          link.className = 'imp-tasks-ext-link imp-tasks-triage-chip';
          link.dataset['variant'] = 'link';
          link.setAttribute('href', safeUrl);
          link.setAttribute('target', '_blank');
          link.setAttribute('rel', 'noopener noreferrer');
          const pill = doc.createElement('span');
          pill.className = 'imp-tasks-triage-chip-pill';
          pill.textContent = 'Source \u2197';
          link.appendChild(pill);
          chips.appendChild(link);
        }
        rel.appendChild(chips);
      }
      card.appendChild(rel);
    }

    // 5. Inline expandable evidence & context drawer
    if (hasDetails) {
      const toggle = doc.createElement('button');
      toggle.type = 'button';
      toggle.className = 'imp-tasks-triage-toggle';
      toggle.dataset['part'] = 'triage-toggle';
      toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
      toggle.setAttribute('aria-controls', detailsId);
      const chev = doc.createElement('span');
      chev.className = 'imp-tasks-triage-chev';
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
      card.appendChild(toggle);
    }

    if (hasDetails && expanded) {
      const det = doc.createElement('div');
      det.id = detailsId;
      det.className = 'imp-tasks-triage-details';
      det.dataset['part'] = 'triage-details';
      const addSection = (heading: string): HTMLElement => {
        const sec = doc.createElement('div');
        sec.className = 'imp-tasks-triage-sec';
        const h = doc.createElement('div');
        h.className = 'imp-tasks-triage-sec-label';
        h.textContent = heading;
        sec.appendChild(h);
        det.appendChild(sec);
        return sec;
      };

      if (findings.length > 0) {
        const heading = findingCount > findings.length
          ? `Showing ${findings.length} of ${findingCount} findings`
          : `Findings (${findings.length})`;
        const sec = addSection(heading);
        const uniqueLocs = new Set(findings.map((f) => f.location ?? '').filter(Boolean));
        const showLoc = uniqueLocs.size > 1 || (uniqueLocs.size === 1 && fileScopes.length !== 1);
        const list = doc.createElement('ul');
        list.className = 'imp-tasks-triage-findings';
        for (const f of findings) {
          const li = doc.createElement('li');
          li.className = 'imp-tasks-triage-finding';
          const sEl = doc.createElement('div');
          sEl.className = 'imp-tasks-triage-finding-sum';
          setTriageText(sEl, f.summary);
          li.appendChild(sEl);
          if (showLoc && f.location) {
            const loc = doc.createElement('div');
            loc.className = 'imp-tasks-triage-finding-meta';
            loc.textContent = escapeTaskApprovalText(f.location);
            li.appendChild(loc);
          }
          if (f.detail) {
            const dEl = doc.createElement('div');
            dEl.className = 'imp-tasks-triage-finding-meta';
            dEl.textContent = escapeTriageMultiline(f.detail);
            li.appendChild(dEl);
          }
          list.appendChild(li);
        }
        sec.appendChild(list);
      }

      if (detailText) {
        const sec = addSection(isAutomated ? 'Evidence' : 'Full description');
        if (tr.trusted && !isAutomated) {
          const prose = doc.createElement('div');
          prose.className = 'imp-tasks-prose';
          setTaskRichMarkdown(prose, detailText, mdOpts);
          sec.appendChild(prose);
        } else {
          const pre = doc.createElement('pre');
          pre.className = 'imp-tasks-triage-evidence';
          pre.textContent = escapeTriageMultiline(detailText);
          sec.appendChild(pre);
        }
      }

      if (tc?.recommendation) {
        const sec = addSection('Suggested fix');
        const p = doc.createElement('p');
        p.className = 'imp-tasks-triage-text';
        setTriageText(p, tc.recommendation);
        sec.appendChild(p);
      }

      if (relatedTasks.length > 0) {
        const sec = addSection(`Related tasks (${relatedTasks.length})`);
        const list = doc.createElement('div');
        list.className = 'imp-tasks-triage-task-list';
        for (const rt of relatedTasks) {
          const safeId = escapeTaskApprovalText(rt.id);
          if (!rt.exists) {
            const stub = doc.createElement('span');
            stub.className = 'imp-tasks-stub';
            stub.textContent = `Missing (${safeId})`;
            list.appendChild(stub);
            continue;
          }
          const rowBtn = doc.createElement('button');
          rowBtn.type = 'button';
          rowBtn.className = 'imp-tasks-triage-task-row';
          rowBtn.dataset['taskLink'] = rt.id;
          const idEl = doc.createElement('span');
          idEl.className = 'imp-tasks-triage-task-id';
          idEl.textContent = safeId;
          const tEl = doc.createElement('span');
          tEl.className = 'imp-tasks-triage-task-title';
          if (rt.title) setTaskInlineMarkdown(tEl, rt.title, { allowLinks: false });
          else tEl.textContent = safeId;
          rowBtn.append(idEl, tEl);
          if (rt.status) {
            rowBtn.appendChild(createBadgeEl(doc, statusLabel(rt.status), statusTone(rt.status), 'outline'));
          }
          rowBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            openTaskDrawer(rt.id, navKey);
          });
          list.appendChild(rowBtn);
        }
        sec.appendChild(list);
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
          const p = doc.createElement('p');
          p.className = 'imp-tasks-triage-text';
          p.textContent = escapeTaskApprovalText(tc.source_description);
          sec.appendChild(p);
        }
        if (facts.length > 0) {
          const dl = doc.createElement('dl');
          dl.className = 'imp-tasks-triage-facts';
          for (const [k, v] of facts) {
            const dt = doc.createElement('dt');
            dt.textContent = k;
            const dd = doc.createElement('dd');
            dd.textContent = v;
            dl.append(dt, dd);
          }
          sec.appendChild(dl);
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
          const p = doc.createElement('p');
          p.className = 'imp-tasks-triage-action-note';
          const ks = doc.createElement('span');
          ks.className = 'imp-tasks-triage-key';
          ks.textContent = `${k}: `;
          p.append(ks, doc.createTextNode(v));
          sec.appendChild(p);
        }
      }

      card.appendChild(det);
    }

    // 6. Per-card triage actions
    if (actionPath) {
      const row = doc.createElement('div');
      row.className = 'imp-tasks-options-row imp-tasks-triage-actions';
      const acceptBtn = createBtnEl(doc, 'Accept', {
        variant: 'primary',
        disabled: busy,
        title: escapeTaskApprovalText(acceptHint),
        onClick: () => void respondToTriage(tr, actionPath, 'accept'),
      });
      acceptBtn.dataset['action'] = 'accept';
      const rejectBtn = createBtnEl(doc, 'Reject', {
        variant: 'danger',
        disabled: busy,
        title: escapeTaskApprovalText(rejectHint),
        onClick: () => void respondToTriage(tr, actionPath, 'reject'),
      });
      rejectBtn.dataset['action'] = 'reject';
      const deferBtn = createBtnEl(doc, `Defer ${deferLabel}`, {
        variant: 'ghost',
        disabled: busy,
        title: `Snooze for ${deferLabel}`,
        onClick: () => void respondToTriage(tr, actionPath, 'defer'),
      });
      deferBtn.dataset['action'] = 'defer';
      row.append(acceptBtn, rejectBtn, deferBtn);
      card.appendChild(row);
    }
    nextCardCache.set(cacheId, { key: cardKey, el: card, subEl: null, blockerEl: null, ageEl });
    return card;
  }

  function renderApprovalBlock(
    ap: TaskPendingApproval,
    opts: { readonly attached: boolean; readonly showTaskLink: boolean; readonly navKey: string },
  ): HTMLElement {
    const isNet = isNetTaskApproval(ap);
    const busy = inFlightApprovalIds.has(ap.id);
    const box = doc.createElement('div');
    box.className = 'imp-tasks-approval';
    box.dataset['approvalId'] = ap.id;
    box.dataset['action'] = isNet ? 'net' : (ap.action ?? 'tool');
    box.dataset['attached'] = opts.attached ? 'true' : 'false';
    if (busy) box.dataset['busy'] = 'true';

    if (opts.attached) {
      const head = doc.createElement('div');
      head.className = 'imp-tasks-approval-head';
      const label = doc.createElement('span');
      label.className = 'imp-tasks-approval-label';
      label.textContent = isNet ? 'Network access' : 'Tool access';
      const agent = doc.createElement('span');
      agent.className = 'imp-tasks-approval-agent';
      agent.dataset['part'] = 'agent';
      agent.textContent = `@${escapeTaskApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`;
      head.append(label, agent);
      box.appendChild(head);
    }

    const safeSubj = escapeTaskApprovalText(taskApprovalSubject(ap));
    const canExpand = safeSubj.length > 48;
    const domainBtn = doc.createElement('button');
    domainBtn.type = 'button';
    domainBtn.className = 'imp-tasks-approval-domain';
    domainBtn.dataset['part'] = 'domain';
    domainBtn.dataset['expanded'] = 'false';
    domainBtn.setAttribute('aria-expanded', 'false');
    const domainText = doc.createElement('span');
    domainText.className = 'imp-tasks-approval-domain-text';
    domainText.textContent = safeSubj;
    domainBtn.appendChild(domainText);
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
    box.appendChild(domainBtn);

    if (opts.showTaskLink && ap.task_id) {
      const tid = ap.task_id;
      const safeId = escapeTaskApprovalText(tid);
      const label = ap.task_title ? `${safeId} \u00b7 ${escapeTaskApprovalText(ap.task_title)}` : safeId;
      const taskBtn = doc.createElement('button');
      taskBtn.type = 'button';
      taskBtn.className = 'imp-tasks-approval-task';
      taskBtn.dataset['part'] = 'task-link';
      taskBtn.dataset['taskId'] = tid;
      taskBtn.textContent = label;
      taskBtn.title = `Open ${label}`;
      taskBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        openTaskDrawer(tid, opts.navKey);
      });
      box.appendChild(taskBtn);
    }

    const safeReason = escapeTaskApprovalText(ap.reason);
    if (safeReason) {
      const reasonEl = doc.createElement('p');
      reasonEl.className = 'imp-tasks-approval-reason';
      reasonEl.dataset['part'] = 'reason';
      reasonEl.textContent = safeReason;
      box.appendChild(reasonEl);
    }

    if (ap.command) {
      const cmdEl = doc.createElement('pre');
      cmdEl.className = 'imp-tasks-approval-cmd';
      cmdEl.dataset['part'] = 'command';
      cmdEl.textContent = escapeTaskApprovalText(ap.command);
      box.appendChild(cmdEl);
    }

    if (isNet && ap.tool?.toLowerCase() === 'run_shell_command') {
      const noteEl = doc.createElement('p');
      noteEl.className = 'imp-tasks-approval-note';
      noteEl.dataset['part'] = 'scope-note';
      noteEl.textContent = TASKS_SHELL_NET_SCOPE_NOTE;
      box.appendChild(noteEl);
    }

    const ttlLabel = formatTaskApprovalTtl(ap.ttl_secs, isNet);
    const row = doc.createElement('div');
    row.className = 'imp-tasks-approval-actions';
    row.dataset['part'] = 'actions';
    const onceBtn = createBtnEl(doc, 'Allow once', {
      variant: 'primary',
      size: 'md',
      disabled: busy,
      onClick: () => void respondToApproval(ap, 'allow_once'),
    });
    onceBtn.dataset['decision'] = 'allow_once';
    const sessionBtn = createBtnEl(doc, `Allow ${ttlLabel}`, {
      variant: 'secondary',
      size: 'md',
      disabled: busy,
      title: `Allow for session (${ttlLabel})`,
      onClick: () => void respondToApproval(ap, 'allow_session'),
    });
    sessionBtn.dataset['decision'] = 'allow_session';
    sessionBtn.setAttribute('aria-label', `Allow session (${ttlLabel})`);
    const denyBtn = createBtnEl(doc, 'Deny', {
      variant: 'danger',
      size: 'md',
      disabled: busy,
      onClick: () => void respondToApproval(ap, 'deny'),
    });
    denyBtn.dataset['decision'] = 'deny';
    row.append(onceBtn, sessionBtn, denyBtn);
    box.appendChild(row);
    return box;
  }

  function reuseApprovalCard(cacheId: string, cardKey: string, ts: number): HTMLElement | null {
    const cached = approvalCardCache.get(cacheId);
    if (!cached || cached.key !== cardKey) return null;
    if (cached.ageEl && ts > 0) {
      const nextAge = formatRelativeAge(ts);
      if (cached.ageEl.textContent !== nextAge) cached.ageEl.textContent = nextAge;
      ageEls.push({ el: cached.ageEl, ts });
    }
    nextApprovalCardCache.set(cacheId, cached);
    return cached.el;
  }

  function renderApprovalCard(ap: TaskPendingApproval): HTMLElement {
    const navKey = `inbox:${ap.id}`;
    const cacheId = `ap:${ap.id}`;
    const busy = inFlightApprovalIds.has(ap.id);
    const cardKey = JSON.stringify([ap, busy]);
    const reused = reuseApprovalCard(cacheId, cardKey, ap.updated_ms);
    if (reused) return reused;

    const isNet = isNetTaskApproval(ap);
    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-attention-card';
    card.dataset['inboxId'] = ap.id;
    card.dataset['attentionReason'] = 'decision';
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const title = doc.createElement('div');
    title.className = 'imp-tasks-card-title-wrap';
    title.textContent = isNet ? 'Network access' : 'Tool access';
    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.appendChild(createBadgeEl(doc, isNet ? 'network' : 'tool access', 'warn', 'outline'));
    const agent = doc.createElement('span');
    agent.className = 'imp-tasks-approval-agent';
    agent.dataset['part'] = 'agent';
    agent.textContent = `@${escapeTaskApprovalText(stripAgentPrincipal(ap.agent) || 'agent')}`;
    meta.appendChild(agent);
    let ageEl: HTMLElement | null = null;
    if (ap.updated_ms > 0) {
      ageEl = doc.createElement('span');
      ageEl.className = 'imp-tasks-age';
      ageEl.textContent = formatRelativeAge(ap.updated_ms);
      ageEls.push({ el: ageEl, ts: ap.updated_ms });
      meta.appendChild(ageEl);
    }
    top.append(title, meta);
    card.append(top, renderApprovalBlock(ap, { attached: false, showTaskLink: true, navKey }));
    nextApprovalCardCache.set(cacheId, { key: cardKey, el: card, ageEl });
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
    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-attention-card';
    card.dataset['inboxId'] = ib.id;
    card.dataset['attentionReason'] = ib.reason;
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const title = doc.createElement('div');
    title.className = 'imp-tasks-card-title-wrap';
    title.textContent = ib.title;
    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.appendChild(createBadgeEl(doc, ib.kind.replace(/_/g, ' '), ib.one_way ? 'warn' : 'info', 'outline'));
    if (ib.requester) meta.appendChild(createTaskPrincipalBadge(doc, ib.requester, mdOpts, 'info', 'outline'));
    if (ib.since_ms > 0) {
      const age = doc.createElement('span');
      age.className = 'imp-tasks-age';
      age.textContent = formatRelativeAge(ib.since_ms);
      ageEls.push({ el: age, ts: ib.since_ms });
      meta.appendChild(age);
    }
    top.append(title, meta);
    const ask = doc.createElement('div');
    ask.className = 'imp-tasks-card-prompt is-oneline';
    ask.textContent = ib.ask;
    card.append(top, ask);

    const respond = (actionId: string, payload: Record<string, unknown>, opts?: BoardMutationOpts): void => {
      void runBoardMutation(
        navKey,
        actionId,
        () => postTaskJson(client, 'POST', `${TASKS_INBOX_PREFIX}/${encodeURIComponent(ib.id)}/respond`, payload, getStoreId(), sig),
        { closeDecide: true, ...opts },
      );
    };
    const actions = doc.createElement('div');
    actions.className = 'imp-tasks-card-actions';
    const row = doc.createElement('div');
    row.className = 'imp-tasks-options-row';
    if (ib.one_way) {
      const isElevation = ib.kind.toLowerCase() === 'elevation_request';
      const approveLabel = isElevation ? 'Approve' : 'Allow once';
      const approveDecision = isElevation ? 'approve' : 'allow_once';
      row.append(
        makeBoardActionBtn(navKey, approveDecision, approveLabel, {
          variant: 'primary',
          onClick: () => {
            void confirmGate({
              title: `Approve ${ib.title}?`,
              description: ib.ask,
              confirmLabel: approveLabel,
              tone: 'warn',
              reversibility: 'one-way',
              signal: sig,
            }).then((ok) => { if (ok) respond(approveDecision, { decision: approveDecision }); });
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
        row.appendChild(makeBoardActionBtn(navKey, `option:${optIdx}`, opt, { variant: 'primary', onClick: () => respond(`option:${optIdx}`, { value: opt }) }));
      }
      row.appendChild(makeBoardActionBtn(navKey, 'decide', 'Decide', { variant: ib.options.length > 0 ? 'secondary' : 'primary', onClick: () => toggleDecidePanel(navKey) }));
    }
    actions.appendChild(row);
    if (!ib.one_way) {
      decidePanelBuilders.set(actions, () => makeInlineReplyForm(
        navKey,
        ib.reason === 'review' ? 'Request changes note…' : 'Write response…',
        ib.reason === 'review' ? 'Request changes' : 'Send',
        (val) => respond('reply', ib.reason === 'review' ? { verdict: 'changes', comment: val } : { value: val }, { clearDraft: true }),
      ));
    }
    card.appendChild(actions);
    if (!ib.one_way) syncCardDecidePanel(card, navKey);
    syncCardBusy(card, navKey);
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
    const cardKey = JSON.stringify([
      stage, t.id, t.title, t.status, t.resolution, t.superseded_by, t.priority, t.blocked_kind, t.tags,
      primary, reviewer, t.review, t.change, item.batchId, item.batchPhase, item.batchTier,
      item.unblocksCount, item.primaryArea, item.rootId, item.rootTitle,
      showTrail ? item.ancestorTrail : null, item.unresolvedPrereqs,
      waits, item.attention?.reason ?? null, Boolean(subText),
      blocker?.category ?? '', blocker?.label ?? '',
      Boolean(ageTs > 0), currentProfileSig, pendingById.get(t.id) ?? '',
    ]);
    const cached = cardCache.get(cacheId);
    if (cached && cached.key === cardKey) {
      if (cached.blockerEl && blocker) {
        cached.blockerEl.title = blocker.summary;
        setTaskInlineMarkdown(cached.blockerEl, blocker.summary, mdOpts);
      }
      if (cached.subEl && subText) setTaskInlineMarkdown(cached.subEl, subText, mdOpts);
      if (cached.ageEl && ageTs > 0) {
        const nextAge = formatRelativeAge(ageTs);
        if (cached.ageEl.textContent !== nextAge) cached.ageEl.textContent = nextAge;
        ageEls.push({ el: cached.ageEl, ts: ageTs });
      }
      nextCardCache.set(cacheId, cached);
      return cached.el;
    }

    const navKey = `task:${t.id}`;
    const card = doc.createElement('article');
    card.className = 'imp-tasks-card';
    card.dataset['taskId'] = t.id;
    card.dataset['navKey'] = navKey;
    card.tabIndex = -1;
    card.addEventListener('click', (ev) => {
      if (isInteractiveDescendant(ev.target as Element | null, card)) return;
      openTaskDrawer(t.id, navKey);
    });

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const titleWrap = doc.createElement('div');
    titleWrap.className = 'imp-tasks-card-title-wrap';
    if (showTrail && item.ancestorTrail.length > 0) {
      const crumb = doc.createElement('span');
      crumb.className = 'imp-tasks-card-parent';
      setTaskInlineMarkdown(crumb, `${item.ancestorTrail.map((a) => normalizeTaskInlineMarkdown(a.title)).join(' / ')} / `, mdOpts);
      titleWrap.appendChild(crumb);
    }
    const idSpan = doc.createElement('span');
    idSpan.className = 'imp-tasks-card-id';
    idSpan.textContent = t.id;
    titleWrap.append(
      idSpan,
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => openTaskDrawer(t.id, navKey), mdOpts),
    );

    const badges = doc.createElement('div');
    badges.className = 'imp-tasks-badges';
    badges.appendChild(createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'));
    const stOb = outboxStatusBadge(pendingById.get(t.id));
    if (stOb) badges.appendChild(createBadgeEl(doc, stOb.label, stOb.tone, 'outline'));

    if (stage === 'blocked') {
      const chip = formatBlockedReasonChip(item);
      if (blocker) {
        badges.appendChild(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
        if (chip === 'circuit-open' || chip.startsWith('peeled ')) {
          badges.appendChild(createBadgeEl(doc, chip, 'danger', 'outline'));
        }
      } else {
        badges.appendChild(createBadgeEl(doc, chip, 'danger'));
      }
      if (item.unblocksCount > 0) badges.appendChild(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'warn', 'outline'));
      if (primary) badges.appendChild(createTaskPrincipalBadge(doc, primary, mdOpts, 'info', 'outline'));
    } else if (stage === 'in_progress') {
      if (primary) badges.appendChild(createTaskPrincipalBadge(doc, primary, mdOpts, 'info', 'outline'));
      for (const w of waits) badges.appendChild(createTaskWaitingBadge(doc, w, mdOpts));
      if (item.unblocksCount > 0) badges.appendChild(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'accent', 'soft'));
      if (item.primaryArea) badges.appendChild(createBadgeEl(doc, item.primaryArea, 'neutral', 'outline'));
    } else if (stage === 'in_review') {
      if (reviewer) badges.appendChild(createTaskPrincipalBadge(doc, reviewer, mdOpts, 'info', 'outline'));
      const round = t.review?.round ?? 1;
      const quorum = t.review && t.review.required_approvals > 1 ? ` · ${t.review.approvals}/${t.review.required_approvals}` : '';
      const rb = createBadgeEl(doc, `r${round}${quorum}`, 'info');
      rb.dataset['part'] = 'review-round';
      badges.appendChild(rb);
      const ref = t.change?.pending_change ?? t.change?.submitted_change;
      if (ref) badges.appendChild(createBadgeEl(doc, ref, 'neutral', 'outline'));
    } else if (stage === 'approved') {
      const ref = t.change?.submitted_change ?? t.change?.pending_change;
      if (ref) badges.appendChild(createBadgeEl(doc, ref, 'neutral', 'outline'));
      if (item.batchPhase) {
        badges.appendChild(createBadgeEl(doc, item.batchTier ? `${item.batchPhase} · ${item.batchTier}` : item.batchPhase, 'ok', 'outline'));
      }
    } else if (stage === 'todo') {
      if (item.primaryArea) badges.appendChild(createBadgeEl(doc, item.primaryArea, 'neutral', 'outline'));
      if (item.unblocksCount > 0) badges.appendChild(createBadgeEl(doc, formatUnblocksTasks(item.unblocksCount), 'neutral', 'outline'));
    } else if (stage === 'done') {
      const resBadge = createTaskResolutionBadge(doc, t, {
        onOpenTask: (taskId) => openTaskDrawer(taskId, navKey),
        signal: sig,
      });
      if (resBadge) badges.appendChild(resBadge);
      const landedRef = t.change?.submitted_change ?? t.change?.promoted_rev;
      const ref = landedRef ?? t.change?.pending_change;
      if (ref) badges.appendChild(createBadgeEl(doc, ref, resBadge && !landedRef ? 'neutral' : 'ok', 'outline'));
    } else {
      badges.appendChild(createBadgeEl(doc, 'Archived', 'neutral', 'outline'));
    }

    if (stage !== 'blocked' && blocker) {
      badges.appendChild(createBadgeEl(doc, blocker.label, blockerTone(blocker.category), 'soft'));
    }
    if (item.attention) {
      const bm = ATTENTION_BUCKET_META[item.attention.reason];
      badges.appendChild(createBadgeEl(doc, bm.shortLabel, bm.tone));
    }
    if (item.rootId && item.rootTitle && stage !== 'done') {
      badges.appendChild(makeWorkstreamChip(item.rootId, item.rootTitle));
    }
    let ageEl: HTMLElement | null = null;
    if (ageTs > 0) {
      ageEl = doc.createElement('span');
      ageEl.className = 'imp-tasks-age';
      ageEl.textContent = formatRelativeAge(ageTs);
      ageEls.push({ el: ageEl, ts: ageTs });
      badges.appendChild(ageEl);
    }
    top.append(titleWrap, badges);
    card.appendChild(top);

    let blockerEl: HTMLElement | null = null;
    if (blocker) {
      blockerEl = makeCardBlockerEl(blocker);
      card.appendChild(blockerEl);
    }

    let subEl: HTMLElement | null = null;
    if (subText) {
      subEl = doc.createElement('div');
      subEl.className = stage === 'in_progress' ? 'imp-tasks-card-sub is-oneline' : 'imp-tasks-card-sub';
      setTaskInlineMarkdown(subEl, subText, mdOpts);
      card.appendChild(subEl);
    }

    if ((stage === 'blocked' || stage === 'todo') && item.unresolvedPrereqs.length > 0) {
      const depsRow = doc.createElement('div');
      depsRow.className = 'imp-tasks-deps-row';
      depsRow.setAttribute('aria-label', formatBlockedByTasks(item.unresolvedPrereqs.length));
      for (const p of item.unresolvedPrereqs.slice(0, 3)) {
        depsRow.appendChild(makePrereqChip(p, stage === 'todo' ? 'after' : 'depends on'));
      }
      card.appendChild(depsRow);
    }

    nextCardCache.set(cacheId, { key: cardKey, el: card, subEl, blockerEl, ageEl });
    return card;
  }

  function makeStageHeader(stage: StageSection, expanded: boolean, onToggle: () => void): HTMLButtonElement {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-tasks-stage-toggle';
    btn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    btn.disabled = stage.rows.length === 0;
    const chev = doc.createElement('span');
    chev.className = 'imp-tasks-chevron';
    chev.setAttribute('aria-hidden', 'true');
    chev.textContent = stage.rows.length === 0 ? '·' : (expanded ? '▾' : '▸');
    const lbl = doc.createElement('span');
    lbl.className = 'imp-tasks-section-label';
    if (stage.id === 'blocked') {
      lbl.textContent = stage.blockedCount > 0 && stage.blockedCount === stage.totalCount
        ? `${stage.label} · ${formatTasksBlocked(stage.blockedCount)}`
        : stage.blockedCount > 0
          ? `${stage.label} (${stage.totalCount} tasks · ${formatTasksBlocked(stage.blockedCount)})`
          : `${stage.label} (${stage.totalCount} task${stage.totalCount === 1 ? '' : 's'})`;
    } else {
      lbl.textContent = `${stage.label} (${stage.totalCount})`;
    }
    btn.append(chev, lbl);
    if (stage.inNeedsYouCount > 0) {
      const note = doc.createElement('span');
      note.className = 'imp-tasks-stage-note';
      note.textContent = `· ${stage.inNeedsYouCount} in Needs You`;
      btn.appendChild(note);
    }
    btn.addEventListener('click', onToggle);
    return btn;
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

  function renderGlobalView(proj: GlobalViewProjection, viewer: string | undefined): void {
    const ft = parseTaskFilterTokens(route.filter);
    const forceDone = route.status === 'done' || ft.stage === 'done'
      || /(?:^|\s)(?:#?status:done|#done)(?:\s|$)/i.test(route.q);

    if (proj.hasFilter && !proj.hasAnyMatch) {
      contentEl.appendChild(makeStateCard('No matching tasks', 'Try adjusting or clearing the active filter.', makeClearBtn()));
      return;
    }
    if (!proj.hasFilter && !proj.hasAnyMatch && proj.doneTotalCount === 0) {
      contentEl.appendChild(makeStateCard(
        'No tasks yet',
        'Create a task to track outcomes, dependencies, and reviews.',
        createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => openCreateDialog() }),
      ));
      return;
    }

    // Top: Needs You (4 typed buckets or single calm empty strip)
    if (proj.showNeedsYou) {
      if (proj.needsYou.total > 0) {
        const nySec = doc.createElement('section');
        nySec.className = 'imp-tasks-section imp-tasks-needs-you';
        nySec.dataset['part'] = 'needs-you';
        nySec.setAttribute('aria-label', 'Needs You');
        for (const r of ATTENTION_REASONS) {
          const items = proj.needsYou[r];
          if (items.length === 0) continue;
          const bm = ATTENTION_BUCKET_META[r];
          const bucket = doc.createElement('div');
          bucket.className = 'imp-tasks-bucket';
          bucket.dataset['bucket'] = r;
          const head = doc.createElement('div');
          head.className = 'imp-tasks-bucket-head';
          const h = doc.createElement('h3');
          h.className = 'imp-tasks-section-label';
          h.textContent = bm.label;
          head.append(h, createBadgeEl(doc, String(items.length), bm.tone));
          bucket.appendChild(head);
          if (r === 'triage' && items.some((e) => e.kind === 'triage')) {
            const hint = doc.createElement('p');
            hint.className = 'imp-tasks-bucket-hint';
            hint.dataset['part'] = 'triage-hint';
            hint.textContent = `Proposed items awaiting your call. Accept creates a task \u00b7 Reject closes \u00b7 Defer snoozes ${formatTaskCompactDuration(getDeferMs())}.`;
            bucket.appendChild(hint);
          }
          for (const entry of items) bucket.appendChild(renderNeedsYouEntry(entry, viewer));
          nySec.appendChild(bucket);
        }
        contentEl.appendChild(nySec);
      } else if (!proj.hasFilter) {
        const strip = doc.createElement('div');
        strip.className = 'imp-tasks-needs-you-empty';
        strip.dataset['part'] = 'needs-you-empty';
        strip.appendChild(doc.createTextNode('Nothing needs you \u2014 '));
        const runBtn = doc.createElement('button');
        runBtn.type = 'button';
        runBtn.className = 'imp-tasks-strip-link';
        runBtn.textContent = proj.emptyStrip.runningLabel;
        runBtn.addEventListener('click', () => {
          if (collapsedStages.delete('in_progress')) renderAll();
          contentEl.querySelector<HTMLElement>('[data-stage="in_progress"]')?.scrollIntoView?.({ block: 'nearest' });
        });
        strip.appendChild(runBtn);
        if (proj.emptyStrip.trainLabel) {
          strip.appendChild(doc.createTextNode(', '));
          const trBtn = doc.createElement('button');
          trBtn.type = 'button';
          trBtn.className = 'imp-tasks-strip-link';
          trBtn.textContent = proj.emptyStrip.trainLabel;
          trBtn.addEventListener('click', () => {
            collapsedStages.delete('approved');
            for (const g of proj.approvedBatches) expandedBatches.add(g.key);
            renderAll();
            contentEl.querySelector<HTMLElement>('[data-stage="approved"]')?.scrollIntoView?.({ block: 'nearest' });
          });
          strip.appendChild(trBtn);
        }
        contentEl.appendChild(strip);
      }
    }

    // Middle: Blocked / Stalled, In Progress, In Review
    for (const stage of [proj.blocked, proj.inProgress, proj.inReview]) {
      if (stage.totalCount === 0) continue;
      const expanded = stage.rows.length > 0 && (proj.explicitStageOrStatus || !collapsedStages.has(stage.id));
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      sec.dataset['stage'] = stage.id;
      sec.appendChild(makeStageHeader(stage, expanded, () => {
        if (collapsedStages.has(stage.id)) collapsedStages.delete(stage.id);
        else collapsedStages.add(stage.id);
        renderAll();
      }));
      if (expanded) {
        for (const row of stage.rows) sec.appendChild(renderStageCard(row, stage.id, proj.hasFilter));
      }
      contentEl.appendChild(sec);
    }

    // Middle: Approved -> Merge Train (collapsed expandable batch summary pill(s))
    if (proj.approved.totalCount > 0) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      sec.dataset['stage'] = 'approved';
      const anyOpen = proj.approvedBatches.some((g) => isBatchExpanded(g, proj));
      sec.appendChild(makeStageHeader(proj.approved, anyOpen, () => {
        if (anyOpen) {
          for (const g of proj.approvedBatches) expandedBatches.delete(g.key);
        } else {
          for (const g of proj.approvedBatches) expandedBatches.add(g.key);
        }
        renderAll();
      }));
      for (const g of proj.approvedBatches) {
        const open = isBatchExpanded(g, proj);
        const grp = doc.createElement('div');
        grp.className = 'imp-tasks-batch-group';
        const pill = doc.createElement('button');
        pill.type = 'button';
        pill.className = 'imp-tasks-batch-pill';
        pill.dataset['batchKey'] = g.key;
        pill.dataset['navKey'] = `batch:${g.key}`;
        pill.setAttribute('aria-expanded', open ? 'true' : 'false');
        const txt = doc.createElement('span');
        txt.textContent = g.isFallback && open ? g.label.replace(/\u2014 expand$/, '\u2014 collapse') : g.label;
        const chev = doc.createElement('span');
        chev.className = 'imp-tasks-chevron';
        chev.setAttribute('aria-hidden', 'true');
        chev.textContent = open ? '▾' : '▸';
        pill.append(txt, chev);
        pill.addEventListener('click', () => {
          if (expandedBatches.has(g.key)) expandedBatches.delete(g.key);
          else expandedBatches.add(g.key);
          renderAll();
        });
        grp.appendChild(pill);
        if (open) {
          for (const row of g.rows) grp.appendChild(renderStageCard(row, 'approved', proj.hasFilter));
        }
        sec.appendChild(grp);
      }
      contentEl.appendChild(sec);
    }

    // Middle: Todo (compact queued pill when active work exists and > 5)
    if (proj.todo.totalCount > 0) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      sec.dataset['stage'] = 'todo';
      const open = proj.todo.rows.length > 0 && isTodoExpanded(proj);
      const toggleTodo = (): void => {
        todoExpandedOverride = !open;
        renderAll();
      };
      sec.appendChild(makeStageHeader(proj.todo, open, toggleTodo));
      if (proj.todo.rows.length > 0 && !open) {
        const pill = doc.createElement('button');
        pill.type = 'button';
        pill.className = 'imp-tasks-todo-pill';
        pill.dataset['navKey'] = 'pill:todo';
        pill.setAttribute('aria-expanded', 'false');
        pill.textContent = formatTodoCollapsedLabel(proj.todoReadyCount, proj.todoWaitingCount, false);
        pill.addEventListener('click', toggleTodo);
        sec.appendChild(pill);
      } else if (open) {
        for (const row of proj.todo.rows) sec.appendChild(renderStageCard(row, 'todo', proj.hasFilter));
      }
      contentEl.appendChild(sec);
    }

    // Archived (only when explicitly filtered)
    if (proj.archivedRows.length > 0) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      sec.dataset['stage'] = 'archived';
      const h = doc.createElement('h3');
      h.className = 'imp-tasks-section-label';
      h.textContent = `Archived (${proj.archivedRows.length})`;
      sec.appendChild(h);
      for (const row of proj.archivedRows) sec.appendChild(renderStageCard(row, 'archived', true));
      contentEl.appendChild(sec);
    }

    // Bottom: Done (collapsed rolling 30m/24h counter, lazy-loaded & cursor-paginated)
    if (!proj.hasFilter || proj.doneLoadedCount > 0 || forceDone) {
      const details = doc.createElement('details');
      details.className = 'imp-tasks-achieved';
      details.dataset['stage'] = 'done';
      const isOpen = forceDone || achievedOpen;
      if (isOpen) details.open = true;
      const sum = doc.createElement('summary');
      sum.className = 'imp-tasks-done-summary';
      sum.dataset['navKey'] = 'pill:done';
      sum.textContent = formatDoneRollupLabel(proj.done30mCount, proj.done24hCount, isOpen);
      details.appendChild(sum);
      details.addEventListener('toggle', () => {
        achievedOpen = Boolean(details.open);
        sum.textContent = formatDoneRollupLabel(proj.done30mCount, proj.done24hCount, achievedOpen);
        if (achievedOpen && !doneLoaded && !doneLoading && !loadedTerminal) {
          void loadDone(false);
        }
      });

      if (doneLoading && proj.doneLoadedCount === 0) {
        const note = doc.createElement('div');
        note.className = 'imp-tasks-age';
        note.textContent = 'Loading completed tasks…';
        details.appendChild(note);
      } else if (proj.doneGroups.length > 0) {
        for (const grp of proj.doneGroups) {
          const bh = doc.createElement('div');
          bh.className = 'imp-tasks-achieved-bucket';
          bh.textContent = `${grp.label} (${grp.items.length})`;
          details.appendChild(bh);
          for (const row of grp.items) details.appendChild(renderStageCard(row, 'done', proj.hasFilter));
        }
      } else if (doneLoaded) {
        const note = doc.createElement('div');
        note.className = 'imp-tasks-age';
        note.textContent = 'No completed tasks yet.';
        details.appendChild(note);
      }
      if (doneNextCursorTs != null && doneNextCursorId != null) {
        details.appendChild(createBtnEl(doc, doneLoading ? 'Loading…' : 'Load more', {
          variant: 'outline',
          disabled: doneLoading,
          onClick: () => void loadDone(true),
        }));
      }
      contentEl.appendChild(details);
    }
  }

  function renderDagNode(node: DagNode, focusedTaskId: string | null, showConnectors: boolean): HTMLButtonElement {
    const t = node.task;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-tasks-dag-node';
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

    const head = doc.createElement('span');
    head.className = 'imp-tasks-dag-node-head';
    head.textContent = t.status === 'done' ? `${t.id} ${node.glyph}` : `${node.glyph} ${t.id}`;
    const title = doc.createElement('span');
    title.className = 'imp-tasks-dag-node-title';
    setTaskInlineMarkdown(title, t.title, { allowLinks: false });
    btn.append(head, title);
    if (dagBlocker) {
      const blk = doc.createElement('span');
      blk.className = 'imp-tasks-dag-node-edges';
      blk.setAttribute('data-category', dagBlocker.category);
      setTaskInlineMarkdown(blk, dagBlocker.summary, { allowLinks: false });
      btn.appendChild(blk);
    }

    if (showConnectors && (node.upstreamIds.length > 0 || node.downstreamIds.length > 0)) {
      const parts: string[] = [];
      if (node.upstreamIds.length > 0) parts.push(`\u2190 ${node.upstreamIds.join(', ')}`);
      if (node.downstreamIds.length > 0) parts.push(`\u2192 ${node.downstreamIds.join(', ')}`);
      const edges = doc.createElement('span');
      edges.className = 'imp-tasks-dag-node-edges';
      edges.textContent = parts.join(' \u00b7 ');
      btn.appendChild(edges);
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

  function renderExploreView(proj: ExploreViewProjection): void {
    const ft = parseTaskFilterTokens(route.filter);
    const facetBar = doc.createElement('div');
    facetBar.className = 'imp-tasks-explore-facets';
    facetBar.dataset['part'] = 'explore-facets';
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
    completedToggleBtn.textContent = `Show completed (${proj.completedCount})`;
    completedToggleBtn.setAttribute('aria-pressed', proj.includeCompleted ? 'true' : 'false');
    facetBar.append(areaSel, reasonSel, ownerSel, completedToggleBtn);
    if (proj.hasTaskFilter) facetBar.appendChild(makeClearBtn());
    contentEl.appendChild(facetBar);

    if (proj.missingFocus) {
      const miss = doc.createElement('div');
      miss.className = 'imp-tasks-banner is-info';
      const msg = doc.createElement('span');
      msg.textContent = `Focused item "${proj.missingFocus}" was not found.`;
      miss.append(msg, createBtnEl(doc, 'Clear focus', { variant: 'ghost', onClick: () => navigatePatch({ focus: '' }, true) }));
      contentEl.appendChild(miss);
    } else if (proj.focusedWorkstreamId) {
      const fws = proj.workstreams.find((w) => w.id === proj.focusedWorkstreamId);
      if (fws) {
        const crumbs = doc.createElement('nav');
        crumbs.className = 'imp-tasks-breadcrumbs';
        crumbs.setAttribute('aria-label', 'Explore focus');
        const allBtn = doc.createElement('button');
        allBtn.type = 'button';
        allBtn.className = 'imp-tasks-crumb-btn';
        allBtn.textContent = 'All workstreams';
        allBtn.addEventListener('click', () => navigatePatch({ focus: '' }, true));
        const cur = doc.createElement('span');
        cur.className = 'imp-tasks-crumb-btn is-current';
        setTaskInlineMarkdown(cur, fws.title, { allowLinks: false });
        crumbs.append(allBtn, doc.createTextNode(' / '), cur);
        contentEl.appendChild(crumbs);
      }
    }

    if (proj.workstreams.length === 0) {
      if (proj.hasTaskFilter) {
        contentEl.appendChild(makeStateCard('No matching workstreams', 'No workstreams match the active facets or search query.', makeClearBtn()));
      } else if (!proj.includeCompleted && proj.completedCount > 0) {
        contentEl.appendChild(makeStateCard(
          'No active workstreams',
          `All ${proj.completedCount} workstream${proj.completedCount === 1 ? '' : 's'} are complete.`,
          createBtnEl(doc, `Show completed (${proj.completedCount})`, {
            variant: 'secondary',
            onClick: () => completedToggleBtn.click(),
          }),
        ));
      } else {
        contentEl.appendChild(makeStateCard(
          'No workstreams yet',
          'Create a task to organize workstreams and dependency chains.',
          createBtnEl(doc, '+ New Task', { variant: 'primary', onClick: () => openCreateDialog() }),
        ));
      }
      return;
    }

    for (const ws of proj.workstreams) {
      const isFocused = proj.focusedWorkstreamId === ws.id;
      const isOpen = isFocused || expandedWorkstreams.has(ws.id);
      const sec = doc.createElement('section');
      sec.className = isFocused ? 'imp-tasks-workstream is-focused' : 'imp-tasks-workstream';
      sec.dataset['workstreamId'] = ws.id;
      sec.dataset['workstreamKind'] = ws.kind;

      const toggleWs = (): void => {
        if (isOpen) {
          expandedWorkstreams.delete(ws.id);
          if (isFocused) {
            route = { ...route, focus: '' };
            navigatePatch({ focus: '' }, true);
          }
        } else {
          expandedWorkstreams.add(ws.id);
          route = { ...route, focus: ws.id };
          navigatePatch({ focus: ws.id }, true);
        }
        renderAll();
      };

      const head = doc.createElement('div');
      head.className = 'imp-tasks-ws-head';
      head.setAttribute('role', 'button');
      head.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      head.dataset['navKey'] = `ws:${ws.id}`;
      head.tabIndex = 0;
      head.addEventListener('click', (ev) => {
        if (isInteractiveDescendant(ev.target as Element | null, head)) return;
        toggleWs();
      });
      head.addEventListener('keydown', (ev) => {
        if (ev.target !== head) return;
        if (ev.key === ' ' || ev.key === 'Enter') {
          ev.preventDefault();
          toggleWs();
        }
      });

      const top = doc.createElement('div');
      top.className = 'imp-tasks-ws-top';
      const titleWrap = doc.createElement('div');
      titleWrap.className = 'imp-tasks-ws-title-wrap';
      const chev = doc.createElement('span');
      chev.className = 'imp-tasks-chevron';
      chev.setAttribute('aria-hidden', 'true');
      chev.textContent = isOpen ? '▾' : '▸';
      const titleSpan = doc.createElement('span');
      titleSpan.className = 'imp-tasks-focus-title';
      setTaskInlineMarkdown(titleSpan, ws.title, mdOpts);
      titleWrap.append(chev, titleSpan);

      const pills = doc.createElement('div');
      pills.className = 'imp-tasks-badges';
      if (ws.kind === 'thread' && ws.origin_thread) {
        const ch = ws.origin_thread.channel ?? 'main';
        const thLink = doc.createElement('a');
        thLink.className = 'imp-tasks-ext-link';
        thLink.setAttribute('href', `/?view=chat&channel=${encodeURIComponent(ch)}&thread=${encodeURIComponent(ws.origin_thread.id)}`);
        thLink.textContent = `#${ch}`;
        thLink.addEventListener('click', (ev) => {
          ev.stopPropagation();
          if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
          ev.preventDefault();
          navigateRoute({ view: 'chat', channel: ch, thread: ws.origin_thread!.id });
        });
        pills.appendChild(thLink);
      } else {
        const kindLabel = ws.kind === 'container' ? 'Goal' : ws.kind === 'chain' ? 'Chain' : 'Standalone';
        pills.appendChild(createBadgeEl(doc, kindLabel, ws.kind === 'container' ? 'info' : 'neutral', 'outline'));
      }
      for (const area of ws.areas.slice(0, 3)) pills.appendChild(createBadgeEl(doc, area, 'neutral', 'outline'));
      top.append(titleWrap, pills);

      const meta = doc.createElement('div');
      meta.className = 'imp-tasks-ws-meta';
      const progWrap = doc.createElement('div');
      progWrap.className = 'imp-tasks-rollup-row';
      const bar = doc.createElement('div');
      bar.className = 'imp-tasks-seg-bar';
      bar.setAttribute('role', 'progressbar');
      bar.setAttribute('aria-valuemin', '0');
      bar.setAttribute('aria-valuemax', String(ws.total_count));
      bar.setAttribute('aria-valuenow', String(ws.done_count));
      if (ws.total_count > 0) {
        for (const st of SEG_STATUS_ORDER) {
          const cnt = ws.leaf_counts[st] ?? 0;
          if (cnt <= 0) continue;
          const seg = doc.createElement('span');
          seg.className = 'imp-tasks-seg';
          seg.dataset['status'] = st;
          seg.style.setProperty('inline-size', `${Math.round((cnt / ws.total_count) * 1000) / 10}%`);
          bar.appendChild(seg);
        }
      }
      const stats = doc.createElement('span');
      stats.className = 'imp-tasks-rollup-stats';
      const wsBlocked = ws.leaf_counts['blocked'] ?? 0;
      stats.textContent = wsBlocked > 0
        ? `${ws.done_count}/${ws.total_count} done · ${formatTasksBlocked(wsBlocked)}`
        : `${ws.done_count}/${ws.total_count} done`;
      progWrap.append(bar, stats);

      const right = doc.createElement('div');
      right.className = 'imp-tasks-badges';
      for (const ag of ws.active_agents.slice(0, 3)) {
        right.appendChild(createTaskPrincipalBadge(doc, ag, mdOpts, 'info', 'outline'));
      }
      if (ws.active_agents.length > 3) {
        right.appendChild(createBadgeEl(doc, `+${ws.active_agents.length - 3}`, 'neutral', 'outline'));
      }
      if (ws.critical_blocker) {
        const cb = ws.critical_blocker;
        const tone = cb.attention_reason ? ATTENTION_BUCKET_META[cb.attention_reason].tone : 'danger';
        const badge = createBadgeEl(doc, formatCriticalBlockerLabel(cb), tone);
        badge.dataset['part'] = 'critical-blocker';
        const cbTask = proj.byId.get(cb.task_id);
        const cbBlocker = cbTask?.status === 'blocked' ? resolveCardBlocker(cbTask) : null;
        if (cbBlocker) badge.title = cbBlocker.summary;
        right.appendChild(badge);
      }
      meta.append(progWrap, right);
      head.append(top, meta);
      sec.appendChild(head);

      if (isOpen) {
        const body = doc.createElement('div');
        body.className = 'imp-tasks-ws-body';
        body.dataset['part'] = 'mini-dag';
        const rootTask = ws.kind === 'container' ? proj.byId.get(ws.id) : undefined;
        if (rootTask?.summary) {
          const sumEl = doc.createElement('div');
          sumEl.className = 'imp-tasks-card-sub';
          setTaskInlineMarkdown(sumEl, rootTask.summary, mdOpts);
          body.appendChild(sumEl);
        }
        const dag = projectWorkstreamDag(ws, proj.byId, proj.wsByTaskId, {
          attentions: proj.attentions,
          matchedTaskIds: proj.matchedTaskIds,
          hasTaskFilter: proj.hasTaskFilter,
        });
        for (const comp of dag.components) {
          if (comp.isLinear) {
            const rail = doc.createElement('div');
            rail.className = 'imp-tasks-dag-chain';
            comp.waves.forEach((w, idx) => {
              if (idx > 0) {
                const arr = doc.createElement('span');
                arr.className = 'imp-tasks-dag-arrow';
                arr.setAttribute('aria-hidden', 'true');
                arr.textContent = '\u2192';
                rail.appendChild(arr);
              }
              rail.appendChild(renderDagNode(w.nodes[0]!, proj.focusedTaskId, false));
            });
            body.appendChild(rail);
          } else if (comp.hasEdges) {
            const wavesEl = doc.createElement('div');
            wavesEl.className = 'imp-tasks-dag-waves';
            comp.waves.forEach((w, idx) => {
              if (idx > 0) {
                const arr = doc.createElement('span');
                arr.className = 'imp-tasks-dag-arrow';
                arr.setAttribute('aria-hidden', 'true');
                arr.textContent = '\u2192';
                wavesEl.appendChild(arr);
              }
              const col = doc.createElement('div');
              col.className = 'imp-tasks-dag-wave';
              col.dataset['wave'] = String(w.index);
              const wh = doc.createElement('div');
              wh.className = 'imp-tasks-section-label';
              wh.textContent = w.label;
              col.appendChild(wh);
              for (const n of w.nodes) col.appendChild(renderDagNode(n, proj.focusedTaskId, true));
              wavesEl.appendChild(col);
            });
            body.appendChild(wavesEl);
          } else {
            const list = doc.createElement('div');
            list.className = 'imp-tasks-dag-list';
            for (const n of comp.waves[0]?.nodes ?? []) {
              list.appendChild(renderDagNode(n, proj.focusedTaskId, false));
            }
            body.appendChild(list);
          }
        }

        if (dag.externalStubs.length > 0) {
          const extRow = doc.createElement('div');
          extRow.className = 'imp-tasks-chip-row';
          for (const st of dag.externalStubs) {
            if (st.missing) {
              const span = doc.createElement('span');
              span.className = 'imp-tasks-dep-stub';
              span.textContent = st.stub ?? `Missing prereq (${st.id})`;
              extRow.appendChild(span);
            } else {
              const btn = doc.createElement('button');
              btn.type = 'button';
              btn.className = 'imp-tasks-ext-stub';
              btn.dataset['peerId'] = st.id;
              btn.textContent = `\u2197 ${st.id}${st.peerWorkstreamTitle ? ` \u00b7 ${st.peerWorkstreamTitle}` : ''}`;
              btn.addEventListener('click', () => focusInExplore(st.peerWorkstreamId ?? st.id));
              extRow.appendChild(btn);
            }
          }
          body.appendChild(extRow);
        }

        if (dag.relatesTo.length > 0 || dag.originLinks.length > 0 || rootTask) {
          const foot = doc.createElement('div');
          foot.className = 'imp-tasks-dag-footer';
          if (rootTask) {
            foot.appendChild(createBtnEl(doc, 'Inspect container', { variant: 'ghost', onClick: () => openTaskDrawer(rootTask.id, `ws:${ws.id}`) }));
          }
          for (const rel of dag.relatesTo.slice(0, 4)) {
            foot.appendChild(createBtnEl(doc, `relates: ${rel.id}`, { variant: 'ghost', onClick: () => openTaskDrawer(rel.id) }));
          }
          for (const o of dag.originLinks.slice(0, 2)) {
            if (o.exists && !o.deleted && (o.thread_id || o.channel)) {
              const ch = o.channel ?? 'main';
              const th = o.thread_id ?? o.id;
              const a = doc.createElement('a');
              a.className = 'imp-tasks-ext-link';
              a.setAttribute('href', `/?view=chat&channel=${encodeURIComponent(ch)}&thread=${encodeURIComponent(th)}`);
              a.textContent = `from #${ch}`;
              a.addEventListener('click', (ev) => {
                if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
                ev.preventDefault();
                navigateRoute({ view: 'chat', channel: ch, thread: th });
              });
              foot.appendChild(a);
            }
          }
          if (foot.childNodes.length > 0) body.appendChild(foot);
        }
        sec.appendChild(body);
      }
      contentEl.appendChild(sec);
    }
  }

  function syncSelectionAndCursor(): void {
    for (const el of contentEl.querySelectorAll<HTMLElement>('[data-task-id]')) {
      const sel = Boolean(route.task) && el.dataset['taskId'] === route.task;
      el.classList.toggle('is-selected', sel);
    }
    for (const el of contentEl.querySelectorAll<HTMLElement>('[data-nav-key]')) {
      if (cursorKey && el.dataset['navKey'] === cursorKey) el.dataset['cursor'] = 'true';
      else delete el.dataset['cursor'];
    }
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
    for (const id of ['global', 'explore'] as const) {
      soloTabBtns[id].setAttribute('aria-selected', latchedTab === id ? 'true' : 'false');
    }
    untrack(() => {
      if (route.q !== lastSyncedQ) {
        lastSyncedQ = route.q;
        if (searchDebounce === null && filterBox.value !== route.q && doc.activeElement !== filterBox.inputElement) {
          filterBox.value = route.q;
        }
      }
      const nextShortcutsSig = JSON.stringify(nextShortcuts);
      if (nextShortcutsSig !== lastShortcutsSig) {
        lastShortcutsSig = nextShortcutsSig;
        filterBox.shortcuts = nextShortcuts;
      }
    });
    const nextActive = hasActiveTaskViewFilter(state);
    const nextHasTask = Boolean(route.task);
    batch(() => {
      if (hasFilterSig.peek() !== nextActive) hasFilterSig.value = nextActive;
      if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
      if (activeTabSig.peek() !== latchedTab) activeTabSig.value = latchedTab;
    });
  }

  function renderBody(viewer: string | undefined): void {
    const allForProfile = doneTasks.length > 0 ? [...tasks, ...doneTasks] : tasks;
    if (allForProfile.length > 0) storeReader.ensureHydrated(allForProfile.map((t) => t.id));
    currentTaskIndex = buildTaskIndex(allForProfile);
    const nextPrincipals = new Map<string, ResolvedTaskPrincipals>();
    const overlayBlockerParts: string[] = [];
    const probes = new Set<string>();
    for (const t of allForProfile) {
      const ov = storeReader.readOverlay(t.id);
      const pr = resolveTaskPrincipals(t, ov);
      nextPrincipals.set(t.id, pr);
      collectTaskProbeHandles(t, pr, probes);
      if (t.status === 'blocked' && !t.blocker && ov?.body) {
        const b = resolveTaskBlocker(t, { byId: currentTaskIndex, viewerHandle: viewer, overlayBody: ov.body });
        if (b) overlayBlockerParts.push(`${t.id}:${b.category}:${b.summary}`);
      } else if (t.attention?.reason === 'stalled' && !t.attention.stall?.cause && ov?.body) {
        const sd = resolveTaskStallDiagnosis(t, t.attention, { overlayBody: ov.body });
        if (sd?.cause) overlayBlockerParts.push(`${t.id}:stall:${sd.cause}`);
      }
    }
    for (const p of proposals) {
      if (p.title.includes('@')) {
        const text = p.title.includes('\\n') ? normalizeTaskMarkdown(p.title) : p.title;
        for (const sp of splitTaskMentionSpans(text)) {
          if (sp.kind === 'mention' && !sp.target.includes(':')) probes.add(sp.target);
        }
      }
    }
    currentPrincipals = nextPrincipals;
    currentProfileCtx = collectTaskProfileContext({
      viewerHandle: viewer,
      actors: storeReader.getActors(),
      tasks: allForProfile,
      lookupKind: (h) => storeReader.lookupKind(h),
    });
    currentProfileSig = taskProfileContextSig(currentProfileCtx, probes);

    const forceTerminal = latchedTab === 'global' && needsTerminalTaskFetch(route.status, route.q, route.filter);
    const waitingTerminal = forceTerminal && !loadedTerminal;
    const showLoading = loading && ((tasks.length === 0 && proposals.length === 0 && triageItems.length === 0 && inboxItems.length === 0 && pendingApprovals.length === 0) || (waitingTerminal && !isOffline()));
    const showOffline = !showLoading && offlineUncached && !hasLoadedData && tasks.length === 0 && proposals.length === 0;
    const viewKey = `${latchedTab}\0${route.focus}\0${route.scope}\0${route.status}\0${route.filter}\0${route.q}`;
    const s = getEffectiveSummary();
    const summarySig = JSON.stringify([s?.runningCount, s?.done30mCount, s?.done24hCount, s?.stageCounts, getMergeTrain(), getDeferMs()]);
    const uiSig = JSON.stringify([
      [...collapsedStages].sort(),
      todoExpandedOverride,
      [...expandedBatches].sort(),
      [...expandedWorkstreams].sort(),
      [...expandedTriageIds].sort(),
      [...inFlightTriageIds].sort(),
      getDeferMs(),
      [...inFlightApprovalIds].sort(),
      achievedOpen,
      doneLoading,
      doneLoaded,
      doneNextCursorTs,
      doneNextCursorId,
    ]);
    const principalsSig = JSON.stringify([...nextPrincipals.entries()]);
    // `route.task`, `openDecideKeys`, and `inFlightBoardActions` are excluded so drawer, Decide, and busy updates stay in place.
    const bodyKey = `${showLoading ? 1 : 0}\0${showOffline ? 1 : 0}\0${olderOfflineUncached ? 1 : 0}\0${viewKey}\0${viewer ?? ''}\0${startOfLocalDayMs(Date.now())}\0${currentProfileSig}\0${principalsSig}\0${overlayBlockerParts.join('\x01')}\0${summarySig}\0${uiSig}\0${dataSig}`;
    if (bodyKey === lastBodyKey) {
      syncSelectionAndCursor();
      for (const { el, ts } of ageEls) {
        const nextAge = formatRelativeAge(ts);
        if (el.textContent !== nextAge) el.textContent = nextAge;
      }
      return;
    }

    const sameView = viewKey === lastViewKey;
    if (sameView && inFlightBoardActions.size === 0) {
      const openSel = contentEl.querySelector<ImpSelect>('imp-select[open]');
      if (openSel) {
        if (!deferredRender) {
          deferredRender = true;
          openSel.addEventListener('imp-open-change', () => {
            if (!openSel.open && deferredRender && !sig.aborted) {
              deferredRender = false;
              queueMicrotask(() => { if (!sig.aborted) renderAll(); });
            }
          }, { once: true, signal: sig });
        }
        return;
      }
    }
    deferredRender = false;
    lastBodyKey = bodyKey;
    lastViewKey = viewKey;
    searchVersion.value = searchVersion.peek() + 1;
    const prevScroll = scrollEl.scrollTop ?? 0;
    if (sameView && !forceTerminal) {
      const prevAchieved = contentEl.querySelector('.imp-tasks-achieved') as HTMLDetailsElement | null;
      if (prevAchieved) achievedOpen = Boolean(prevAchieved.open);
    }
    const prevFocus = doc.activeElement instanceof HTMLElement && contentEl.contains(doc.activeElement)
      ? doc.activeElement
      : null;
    ageEls = [];
    nextCardCache = new Map();
    nextApprovalCardCache = new Map();

    contentEl.replaceChildren();
    if (showLoading) {
      const card = doc.createElement('imp-state-card') as ImpStateCard;
      card.kind = 'empty';
      card.title = 'Loading tasks';
      card.description = 'Fetching tasks, dependencies, and proposals…';
      contentEl.appendChild(card);
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      return;
    }

    if (showOffline) {
      contentEl.appendChild(createOfflineStateCard(
        doc,
        'Tasks not cached yet',
        'Tasks have not been cached on this device yet. Reconnect to load them.',
      ));
      cardCache = nextCardCache;
      approvalCardCache = nextApprovalCardCache;
      return;
    }

    if (latchedTab === 'explore') {
      renderExploreView(computeExploreProjection(viewer));
    } else {
      renderGlobalView(computeGlobalProjection(viewer), viewer);
    }
    cardCache = nextCardCache;
    approvalCardCache = nextApprovalCardCache;
    syncSelectionAndCursor();
    flushTaskMarkdown(contentEl);
    if (sameView && prevScroll > 0 && scrollEl.scrollTop !== prevScroll) {
      scrollEl.scrollTop = prevScroll;
    }
    if (prevFocus && prevFocus.isConnected && doc.activeElement !== prevFocus) {
      prevFocus.focus({ preventScroll: true });
    }
  }

  function renderAll(): void {
    const viewer = getViewer();
    const allNeedsYou = buildNeedsYou(tasks, {
      proposals,
      triageItems,
      inboxItems,
      pendingApprovals,
      ...(viewer ? { viewerHandle: viewer } : {}),
    });
    syncFilterUi(allNeedsYou);
    renderBanner();
    renderBody(viewer);
    syncInlineDrawer();
  }

  function applyColdSummaryTabIfNeeded(summary: TasksSummarySnapshot | null): boolean {
    if (tabLatched || userPickedTab || summary === null) return false;
    const prev = latchedTab;
    latchedTab = resolveInitialTasksTab(route.tab, getEffectiveDefaultTab(summary), summary, route.focus);
    tabLatched = true;
    return latchedTab !== prev;
  }

  function rebuildDataSig(): void {
    dataSig = JSON.stringify([tasks, doneTasks, proposals, triageItems, inboxItems, pendingApprovals, serverWorkstreams, serverCompletedWsCount, [...pendingById.entries()]]);
  }

  function recomputeTasks(): void {
    const projected = applyTasksOutboxOverlay(baseTasks, baseProposals, peekTasksOutbox(outboxState));
    tasks = projected.tasks;
    proposals = projected.proposals;
    pendingById = projected.pendingById;
    rebuildDataSig();
  }

  async function loadDone(append: boolean): Promise<void> {
    if (sig.aborted || isOffline()) return;
    doneReqAc?.abort();
    doneReqAc = new AbortController();
    const callSig = AbortSignal.any([sig, doneReqAc.signal]);
    doneLoading = true;
    renderAll();
    try {
      const storeId = getStoreId();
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
      const res = await client.fetch(url, { headers: { accept: 'application/json' }, signal: callSig });
      if (!res.ok) throw new Error(`Completed tasks load failed (HTTP ${res.status})`);
      const parsed = parseTasksListResponse(await res.json());
      if (callSig.aborted) return;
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
      rebuildDataSig();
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

  async function load(append: boolean): Promise<void> {
    if (sig.aborted) return;
    const isExplore = latchedTab === 'explore';
    const includeTerminal = !isExplore && needsTerminalTaskFetch(route.status, route.q, route.filter);
    const includeCompleted = isExplore && parseTaskFilterTokens(route.filter).completed;
    const includeArchived = isExplore ? wantsArchived(route.status, route.q) : includeTerminal;
    const modeKey = fetchModeKey(latchedTab, route);
    const storeId = getStoreId();
    const loadKey = `${(storeId ?? '').trim()}\0${modeKey}`;
    if (!append && !isOffline() && reqAc && !reqAc.signal.aborted && reqScopeKey === loadKey) {
      pendingReload = true;
      return new Promise<void>((resolve) => { pendingReloadWaiters.push(resolve); });
    }
    if (reqAc) {
      pendingReload = false;
      flushPendingReloadWaiters();
      reqAc.abort();
    }
    const myAc = new AbortController();
    reqAc = myAc;
    reqScopeKey = append ? null : loadKey;
    const callSig = AbortSignal.any([sig, myAc.signal]);
    const cache = getCache();
    const cursor = append && nextCursorTs != null && nextCursorId
      ? { beforeTs: nextCursorTs, beforeId: nextCursorId }
      : null;
    const exploreFocus = isExplore && route.focus && !isBatchFocus(route.focus) ? route.focus : '';
    const baseFilterKey = tasksListFilterKey(includeArchived, storeId);
    const filterKey = isExplore
      ? `${baseFilterKey}&mode=explore&completed=${includeCompleted ? '1' : '0'}${exploreFocus ? `&focus=${exploreFocus}` : ''}`
      : baseFilterKey;
    const scopeKey = tasksListScopeKey(filterKey);
    const pageKey = tasksListPageKey(filterKey, 500, cursor);
    const summaryKey = tasksSummaryCacheKey(storeId);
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
        triageItems = parsed.triage_items;
        const keepApproval = (id: string): boolean => {
          const rGen = resolvedApprovalGen.get(id);
          if (rGen === undefined) return true;
          return fromNetwork && rGen <= startedApprovalGen;
        };
        inboxItems = parsed.inbox_items.filter((ib) => keepApproval(ib.id));
        pendingApprovals = parsed.pending_approvals.filter((ap) => keepApproval(ap.id));
        if (fromNetwork) {
          for (const [id, rGen] of [...resolvedApprovalGen.entries()]) {
            if (rGen <= startedApprovalGen) resolvedApprovalGen.delete(id);
          }
        }
        listMergeTrain = parsed.merge_train;
        listDefaultDeferMs = parsed.default_defer_ms;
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

    try {
      loading = true;
      errorMsg = null;
      if (!append && (tasks.length === 0 || (includeTerminal && !loadedTerminal && !isOffline()))) renderAll();

      let cachedHit = false;
      let cachedStale = false;
      const needColdSummary = !append && getEffectiveSummary() === null;
      if (cache && (append || !hasLoadedData || loadedModeKey !== modeKey || (includeTerminal && !loadedTerminal) || isOffline())) {
        const [pageHit, sumHit] = await Promise.all([
          cache.getPage(pageKey).catch(() => null),
          needColdSummary ? cache.getPage(summaryKey).catch(() => null) : Promise.resolve(null),
        ]);
        if (callSig.aborted) return;
        if (sumHit && fetchedSummary === null) {
          const parsedSum = parseTasksSummaryPayload(sumHit.payload);
          if (parsedSum) fetchedSummary = parsedSum;
        }
        const parsedPage = pageHit ? parseTasksListResponse(pageHit.payload) : null;
        if (parsedPage) {
          cachedHit = true;
          cachedStale = pageHit?.stale === true;
          applyParsed(parsedPage, false);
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
      if (cachedHit) {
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
      const summaryPromise = !append && !hasHostSummary
        ? client
            .fetch(buildTasksSummaryUrl(storeId), { headers: { accept: 'application/json' }, signal: callSig })
            .then(async (r) => {
              if (!r.ok) return null;
              const rawSum = (await r.json()) as JsonValue;
              const parsedSum = parseTasksSummaryPayload(rawSum);
              if (parsedSum && cache) {
                void cache.putPage({
                  key: summaryKey,
                  scopeKey: 'snap',
                  kind: 'snap',
                  payload: rawSum,
                }).catch(() => undefined);
              }
              return parsedSum;
            })
            .catch(() => null)
        : Promise.resolve(null);

      const [res, coldSummary] = await Promise.all([
        client.fetch(url, { headers: { accept: 'application/json' }, signal: callSig }),
        summaryPromise,
      ]);
      if (!res.ok) throw new Error(`Tasks load failed (HTTP ${res.status})`);
      const raw = (await res.json()) as JsonValue;
      const parsed = parseTasksListResponse(raw);
      if (callSig.aborted) return;
      if (!parsed) throw new Error('Invalid tasks list payload');
      if (coldSummary !== null) fetchedSummary = coldSummary;
      if (cache) {
        const asOfSeq = syncSig?.peek().lastSeq;
        void cache.putPage({
          key: pageKey,
          scopeKey,
          kind: 'tasks',
          payload: raw,
          ...(asOfSeq !== undefined ? { asOfSeq } : {}),
        }).catch(() => undefined);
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
        reqAc = null;
        reqScopeKey = null;
        if (pendingReload && !sig.aborted && !myAc.signal.aborted) {
          const waiters = pendingReloadWaiters;
          pendingReload = false;
          pendingReloadWaiters = [];
          void load(false).finally(() => {
            for (const resolve of waiters) resolve();
          });
        } else {
          pendingReload = false;
          flushPendingReloadWaiters();
        }
      }
    }
  }
  // Reveal helper for PageSearchSource: auto-expands collapsed stage, batch, Todo, Done, or workstream.
  function revealTaskForSearch(taskId: string): HTMLElement | null {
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
    const el = contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(taskId)}"]`);
    if (el) {
      const det = el.closest('details') as HTMLDetailsElement | null;
      if (det && !det.open) {
        det.open = true;
        achievedOpen = true;
      }
      cursorKey = el.dataset['navKey'] ?? `task:${taskId}`;
      syncSelectionAndCursor();
      return el;
    }
    openTaskDrawer(taskId);
    return null;
  }

  // Keyboard navigation (`1`/`2`, `j`/`k`, `ArrowDown`/`ArrowUp`, `Enter`, `/`, `Escape`; `3` unbound).
  function getNavigableRows(): HTMLElement[] {
    return [...contentEl.querySelectorAll<HTMLElement>('[data-nav-key]')]
      .filter((el) => !isInsideClosedDetailsOrHidden(el, contentEl));
  }

  function moveCursor(delta: 1 | -1): void {
    const rows = getNavigableRows();
    if (rows.length === 0) return;
    const curIdx = cursorKey ? rows.findIndex((r) => r.dataset['navKey'] === cursorKey) : -1;
    const nextIdx = curIdx < 0
      ? (delta > 0 ? 0 : rows.length - 1)
      : Math.max(0, Math.min(rows.length - 1, curIdx + delta));
    const target = rows[nextIdx]!;
    cursorKey = target.dataset['navKey'] ?? null;
    syncSelectionAndCursor();
    target.focus({ preventScroll: true });
    target.scrollIntoView?.({ block: 'nearest' });
  }

  function activateNavRow(el: HTMLElement): void {
    const key = el.dataset['navKey'] ?? '';
    if (key.startsWith('task:')) {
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

  function stepEscape(): boolean {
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
      }
      return true;
    }
    if (route.task) {
      closeTaskDrawer();
      return true;
    }
    if (route.focus) {
      const cur = isBatchFocus(route.focus) ? undefined : tasks.find((t) => t.id === route.focus);
      const parentId = cur?.parent_id && cur.parent_id !== route.focus ? cur.parent_id : '';
      route = { ...route, focus: parentId };
      navigatePatch({ focus: parentId }, true);
      renderAll();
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
      else if (command === 'tasks.cursor.next') moveCursor(1);
      else if (command === 'tasks.cursor.prev') moveCursor(-1);
      else if (command === 'tasks.search') openPageSearch();
    },
  });
  const baseWhen = "view.id == 'tasks' && !focus.editable && !focus.capture && !overlay.open";
  keyEngine.register([
    { chord: '1', command: 'tasks.tab.global', when: baseWhen, layer: 'plugin' },
    { chord: '2', command: 'tasks.tab.explore', when: baseWhen, layer: 'plugin' },
    { chord: 'j', command: 'tasks.cursor.next', when: baseWhen, layer: 'plugin' },
    { chord: 'k', command: 'tasks.cursor.prev', when: baseWhen, layer: 'plugin' },
    { chord: '/', command: 'tasks.search', when: baseWhen, layer: 'plugin' },
  ], { signal: sig });

  if (typeof ctx.registerCommand === 'function') {
    const cmds = [
      ['tasks.tab.global', 'Tasks: Global', 'Switch to the Global Tasks tab.', () => setTab('global')],
      ['tasks.tab.explore', 'Tasks: Explore', 'Switch to the Explore Tasks tab.', () => setTab('explore')],
      ['tasks.search', 'Tasks: Search', 'Open page-scoped Tasks search.', () => openPageSearch()],
      ['tasks.cursor.next', 'Tasks: Next row', 'Move cursor to the next visible Tasks row.', () => moveCursor(1)],
      ['tasks.cursor.prev', 'Tasks: Previous row', 'Move cursor to the previous visible Tasks row.', () => moveCursor(-1)],
      ['tasks.row.open', 'Tasks: Open row', 'Open or toggle the active Tasks row.', () => {
        const el = cursorKey ? contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(cursorKey)}"]`) : null;
        if (el && !isInsideClosedDetailsOrHidden(el, contentEl)) activateNavRow(el);
      }],
    ] as const;
    for (const [id, title, description, fn] of cmds) {
      ctx.registerCommand({ id, title, description, door: 'read', capabilities: ['ui.navigate'], run: () => { fn(); return { value: true }; } });
    }
  }

  function hasBlockingOverlay(): boolean {
    if (createDlg.open || hasOpenOverlay(doc)) return true;
    for (const sel of OVERLAY_SELECTORS) {
      if (doc.querySelector(sel) || shell.querySelector(sel)) return true;
    }
    return false;
  }

  const handledKeyEvents = new WeakSet<Event>();
  const onBoardKeyDown = (ev: KeyboardEvent): void => {
    if (handledKeyEvents.has(ev)) return;
    handledKeyEvents.add(ev);
    if (sig.aborted || !inTasksSig.peek() || ev.defaultPrevented || isImeComposing(ev)) return;
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const rawTarget = (ev.target instanceof Element ? ev.target : null) ?? doc.activeElement;
    if (
      isEditableElement(rawTarget)
      || isRovingTypeaheadActive(rawTarget)
      || rawTarget?.closest?.('imp-omnibox')
      || rawTarget?.closest?.('imp-composer')
      || rawTarget?.closest?.('imp-filter-box')
      || rawTarget?.closest?.('[data-focus-capture]')
      || rawTarget?.closest?.('imp-select')
    ) {
      return;
    }
    if (hasBlockingOverlay()) return;

    if (ev.key === '1' || ev.key === '2' || ev.key === 'j' || ev.key === 'k' || ev.key === '/') {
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
      const active = cursorKey ? contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(cursorKey)}"]`) : null;
      if (active && !isInsideClosedDetailsOrHidden(active, contentEl)) {
        ev.preventDefault();
        activateNavRow(active);
      }
      return;
    }
    if (ev.key === 'Escape' && stepEscape()) {
      ev.preventDefault();
    }
  };
  shell.addEventListener('keydown', onBoardKeyDown, { signal: sig });
  doc.addEventListener('keydown', onBoardKeyDown, { signal: sig });

  const stopTopbar = effect(() => {
    topbar.sync({
      inTasks: inTasksSig.value,
      hideTrigger: hasTaskSig.value && isMobileSig.value,
      activeTab: activeTabSig.value,
    });
  });

  const stopDetailCount = effect(() => {
    void mountedDetailCount.value;
    if (route.task) syncInlineDrawer();
  });

  const unsubParams = ctx.params.subscribe((raw) => {
    const wasInTasks = inTasksSig.peek();
    const nextInTasks = isTasksViewParam(raw);
    if (!nextInTasks) {
      cancelSearchDebounce();
      if (wasInTasks) inTasksSig.value = false;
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
        latchedTab = isBatchFocus(next.focus) ? 'global' : 'explore';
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

    const externalQChanged = next.q !== route.q;
    route = next;
    if (externalQChanged) {
      cancelSearchDebounce();
      lastSyncedQ = next.q;
      if (filterBox.value !== next.q) filterBox.value = next.q;
    }

    batch(() => {
      if (prevMode !== fetchModeKey(latchedTab, route)) void load(false);
      renderAll();
      if (!inTasksSig.peek()) inTasksSig.value = true;
      if (replacePatch) navigatePatch(replacePatch, true);
    });
    if (prevTask && !next.task) restoreAfterDrawerClose();
  });

  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    void load(false);
  });

  let lastSummarySig = JSON.stringify([
    initSummary?.truncated, initSummary?.runningCount, initSummary?.done30mCount,
    initSummary?.done24hCount, initSummary?.stageCounts, initSummary?.mergeTrain,
  ]);
  const stopSummary = host?.summarySignal
    ? effect(() => {
        const s = host.summarySignal!.value;
        if (s === null) return;
        const flipped = applyColdSummaryTabIfNeeded(s);
        const nextSig = JSON.stringify([s.truncated, s.runningCount, s.done30mCount, s.done24hCount, s.stageCounts, s.mergeTrain]);
        if (flipped || nextSig !== lastSummarySig) {
          lastSummarySig = nextSig;
          renderAll();
          if (flipped && fetchModeKey(latchedTab, route) !== loadedModeKey) void load(false);
        }
      })
    : null;

  let lastStoreId = syncSig?.peek().storeId ?? '';
  let lastSeq = syncSig?.peek().lastSeq ?? -1;
  let lastPhase = syncSig?.peek().phase ?? '';
  let seqTimer: ReturnType<typeof setTimeout> | null = null;
  const stopSync = syncSig
    ? effect(() => {
        const sync = syncSig.value;
        if (sync.authRequired) {
          persistedFilters.value = null;
        }
        const storeChanged = sync.storeId !== lastStoreId;
        const becameLive = sync.phase === 'live' && lastPhase !== 'live' && lastPhase !== '';
        lastPhase = sync.phase;
        if (!storeChanged && !becameLive && (sync.lastSeq === lastSeq || sync.lastSeq <= 0)) return;
        lastStoreId = sync.storeId;
        lastSeq = sync.lastSeq;
        if (storeChanged) {
          baseTasks = [];
          baseProposals = [];
          triageItems = [];
          expandedTriageIds.clear();
          inboxItems = [];
          pendingApprovals = [];
          resolvedApprovalGen.clear();
          approvalMutationGen += 1;
          storeGen += 1;
          inFlightBoardActions.clear();
          localTaskPatches.clear();
          taskMutationGen += 1;
          openDecideKeys.clear();
          replyDrafts.clear();
          hasLoadedData = false;
          offlineUncached = false;
          olderOfflineUncached = false;
          nextCursorTs = null;
          nextCursorId = null;
          totalTasks = null;
          fetchedSummary = null;
          loadedTerminal = false;
          loadedModeKey = '';
          doneTasks = [];
          doneLoaded = false;
          doneNextCursorTs = null;
          doneNextCursorId = null;
          serverWorkstreams = undefined;
          serverCompletedWsCount = undefined;
          recomputeTasks();
          if (seqTimer) { clearTimeout(seqTimer); seqTimer = null; }
          void load(false);
          return;
        }
        if (becameLive) olderOfflineUncached = false;
        if (seqTimer) clearTimeout(seqTimer);
        seqTimer = setTimeout(() => {
          seqTimer = null;
          void load(false);
        }, 160);
      })
    : null;

  let firstOutbox = true;
  const stopOutbox = outboxState
    ? effect(() => {
        void outboxState.outbox.value;
        if (firstOutbox) { firstOutbox = false; return; }
        if (sig.aborted) return;
        recomputeTasks();
        renderAll();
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
      if (seqTimer) clearTimeout(seqTimer);
      seqTimer = setTimeout(() => {
        seqTimer = null;
        void load(false);
      }, 60);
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
    stopOutbox?.();
    storeReader.dispose();
    if (searchDebounce) clearTimeout(searchDebounce);
    if (seqTimer) clearTimeout(seqTimer);
    inlineDrawerHandle?.dispose();
    inlineDrawerHandle = null;
    pendingReload = false;
    flushPendingReloadWaiters();
    reqAc?.abort();
    reqAc = null;
    reqScopeKey = null;
    doneReqAc?.abort();
    ac.abort();
    shell.remove();
  };

  registerPageSearch(shell, {
    id: 'tasks.board',
    label: 'Search Tasks',
    placeholder: 'Search tasks or #tag\u2026',
    version: searchVersion,
    filterActive: hasFilterSig,
    getTags: () => TASK_SEARCH_TAGS,
    getFilter: () => route.q,
    applyFilter: (q) => {
      cancelSearchDebounce();
      const next: TaskFilterState = { ...currentFilterState(), q };
      topbar.dismiss(hasActiveBoardFilter(next));
      applyFilterState(next, { replace: true });
    },
    clearFilter: () => {
      topbar.dismiss(false);
      clearAllFilters(false);
    },
    getItems: () => {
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
        resolveProposalTarget: (id) => contentEl.querySelector<HTMLElement>(`[data-proposal-id="${escAttr(id)}"]`),
        resolvePeerTarget: (key) => contentEl.querySelector<HTMLElement>(`[data-nav-key="${escAttr(key)}"]`),
      });
    },
  }, sig);

  sig.addEventListener('abort', dispose, { once: true });
  recomputeTasks();
  renderAll();
  if (pendingInitPatch) navigatePatch(pendingInitPatch, true);
  void load(false);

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
      client: host.client ?? getDefaultImpClient(),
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
