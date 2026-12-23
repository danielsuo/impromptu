// `tasks.board` widget: Attention queue + Global Semantic Zoom + Kahn waves + Create modal
// (`specs/tasks.md` §§7, 7.1, 7.2, 7.4, 10.1 M2.2, 11.3). Zero cross-plugin imports.

import { getDefaultImpClient } from '@imp/core/client';
import { type ReadonlySignal, batch, effect, signal, untrack } from '@imp/core/reactive';
import type { JsonValue, PendingStatus } from '@imp/core/state';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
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
import { registerPageSearch } from '@imp/components/omnibox_helpers';
import { type ImpSelect } from '@imp/components/select';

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
  appendTaskInlineMarkdown,
  bumpTasksMutationEpoch,
  collectTaskProbeHandles,
  createBadgeEl,
  createBtnEl,
  createTaskMarkdownTitleEl,
  createTaskPrincipalBadge,
  createTaskStoreOverlayReader,
  createTaskWaitingBadge,
  ensureTasksComponents,
  flushTaskMarkdown,
  formatRelativeAge,
  hasMountedDetailWidget,
  mountTasksDetail,
  navigateTaskProfile,
  priorityTone,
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
  type AchievedGroup,
  type AttentionItem,
  type AttentionQueue,
  type DrilledContainerView,
  type GlobalRootLanes,
  type ProjectedGlobalItem,
  type ResolvedTaskPrincipals,
  type TaskFilterState,
  type TaskPrereqEntry,
  type TaskProfileContext,
  type TaskProposal,
  type TaskRow,
  type TaskTab,
  type TasksBoardRouteParams,
  type WaveItem,
  TASK_SEARCH_TAGS,
  applyTaskFilterShortcutToggle,
  buildAttentionQueue,
  buildTaskFilterShortcuts,
  buildTaskSearchItems,
  buildTasksListUrl,
  collectTaskProfileContext,
  filterAttentionQueue,
  hasActiveBoardFilter,
  hasActiveTaskViewFilter,
  isContainerTask,
  needsTerminalTaskFetch,
  normalizeDefaultTabSetting,
  normalizeTaskInlineMarkdown,
  normalizeTaskMarkdown,
  parseTasksBoardParams,
  parseTasksListResponse,
  projectDrilledContainer,
  projectGlobalRootLanes,
  resolveInitialTasksTab,
  resolveTaskPrincipals,
  splitTaskMentionSpans,
  startOfLocalDayMs,
} from './tasks_model.js';
import {
  type TaskUpdateInput,
  type TasksOfflineCacheLike,
  applyTasksOutboxOverlay,
  createOfflineStateCard,
  getTasksOfflineCache,
  isTaskNetworkError,
  isTasksOutboxState,
  outboxStatusBadge,
  peekTasksOutbox,
  registerTaskOutboxExecutors,
  submitTaskCreate,
  submitTaskUpdate,
  tasksListFilterKey,
  tasksListPageKey,
  tasksListScopeKey,
  tasksSummaryCacheKey,
} from './tasks_offline.js';

export const TASKS_BOARD_WIDGET = 'tasks.board' as const;
const MOBILE_TASK_BP_PX = 768;

export const TASKS_BOARD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: TASKS_BOARD_WIDGET,
  title: 'Tasks',
  description: 'Attention queue, semantic-zoom task DAG overview, Kahn waves, and decision actions.',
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

let tasksFilterSeq = 0;

export interface TasksTopbarSyncOptions {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly addBtn: HTMLElement;
  readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
  readonly signal: AbortSignal;
  readonly isActive: () => boolean;
  readonly onAdd: () => void;
}

/** Syncs `tasks.board`'s `[filter, new-task]` topbar actions into `workbench.shell` (standalone keeps inline controls). */
export function createTasksTopbarSync(opts: TasksTopbarSyncOptions): {
  readonly sync: (state: {
    readonly inTasks: boolean;
    readonly hasFilter: boolean;
    readonly hideTrigger: boolean;
  }) => boolean;
  readonly reset: () => void;
  readonly dismiss: (expectActive?: boolean) => void;
} {
  const { wrap, bar, addBtn, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = createFilterBoxDisclosure(filterBox, {
    signal: sig,
    isActive: opts.isActive,
    isAlwaysOpen: () => wrap.dataset['inShell'] !== 'true',
    isVisible: () => !bar.hidden,
  });
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sig.aborted || sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inTasks, hasFilter, hideTrigger }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      addBtn.hidden = inShell;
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
      // In shell, page-scoped <imp-omnibox mode="search"> owns search/filter UI; keep the docked box collapsed.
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
      const sigKey = `T:${showFilter ? 1 : 0}:${hasFilter ? 1 : 0}`;
      dispatch(sigKey, {
        view: 'tasks',
        signal: sig,
        actions: [
          {
            id: 'filter',
            icon: 'search',
            action: 'toggle-task-filter',
            ariaLabel: 'Filter tasks',
            title: 'Filter tasks',
            pressed: showFilter,
            active: showFilter,
            expanded: showFilter,
            ...(filterBox.id ? { controls: filterBox.id } : {}),
            indicator: hasFilter,
            onActivate: disclosure.toggle,
            onTriggerChange: disclosure.setTrigger,
          },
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
        tabs: null,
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

  const initRawParams = ctx.params.peek();
  let route = parseTasksBoardParams(initRawParams);
  let fetchedSummary: TasksSummarySnapshot | null = null;
  let userPickedTab = false;
  const getEffectiveSummary = (): TasksSummarySnapshot | null =>
    host?.getSummary?.() ?? host?.summarySignal?.peek() ?? fetchedSummary;
  const getEffectiveDefaultTab = (s: TasksSummarySnapshot | null) => {
    const raw = host?.getSetting?.('plugins.tasks.default_tab');
    if (raw !== undefined && raw !== null && String(raw).trim() !== '') {
      const norm = normalizeDefaultTabSetting(raw);
      if (norm !== 'auto') return norm;
      if (s?.defaultTab && s.defaultTab !== 'auto') return s.defaultTab;
      return norm;
    }
    return s?.defaultTab ?? 'auto';
  };
  const getEffectiveBadgeCount = (s: TasksSummarySnapshot | null): number => {
    if (s !== null && s === fetchedSummary && (host?.getSummary?.() ?? null) === null) {
      return s.hidden ? 0 : (s.count ?? 0);
    }
    return host?.getBadgeCount ? host.getBadgeCount() : (s?.count ?? 0);
  };

  const initSummary = getEffectiveSummary();
  const initDefaultTab = getEffectiveDefaultTab(initSummary);
  const initHasBoardFilter = hasActiveBoardFilter(route);
  let tabLatched = Boolean(route.tab || route.focus || initHasBoardFilter || initDefaultTab !== 'auto' || initSummary !== null);
  let latchedTab: TaskTab = !route.tab && initHasBoardFilter
    ? 'global'
    : resolveInitialTasksTab(
        route.tab,
        initDefaultTab,
        initSummary,
        getEffectiveBadgeCount(initSummary),
        initSummary?.preset,
        route.focus,
      );
  let lastExplicitParamTab: TaskTab | '' = route.tab;

  let baseTasks: readonly TaskRow[] = [];
  let baseProposals: readonly TaskProposal[] = [];
  let tasks: readonly TaskRow[] = [];
  let proposals: readonly TaskProposal[] = [];
  let pendingById: ReadonlyMap<string, PendingStatus> = new Map();
  let totalTasks: number | null = null;
  let nextCursorTs: number | null = null;
  let nextCursorId: string | null = null;
  let loading = false;
  let hasLoadedData = false;
  let loadedTerminal = false;
  let offlineUncached = false;
  let olderOfflineUncached = false;
  let mutating = false;
  let errorMsg: string | null = null;
  let dataSig = '[]|[]|[]';
  const recomputeTasks = (): void => {
    const projected = applyTasksOutboxOverlay(baseTasks, baseProposals, peekTasksOutbox(outboxState));
    tasks = projected.tasks;
    proposals = projected.proposals;
    pendingById = projected.pendingById;
    dataSig = `${JSON.stringify(tasks)}|${JSON.stringify(proposals)}|${JSON.stringify([...pendingById.entries()])}`;
  };
  let lastBodyKey = '';
  let lastViewKey = '';
  let lastBannerKey = '';
  let lastSyncedQ = '';
  let achievedOpen = false;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;
  let reqAc: AbortController | null = null;
  let inlineDrawerHandle: TasksDetailHandle | null = null;
  let inlineDrawerTaskId = '';
  let currentProfileCtx: TaskProfileContext = {};
  let currentProfileSig = '';
  let currentPrincipals = new Map<string, ResolvedTaskPrincipals>();
  let ageEls: Array<{ readonly el: HTMLElement; readonly ts: number }> = [];
  interface CachedBoardCard {
    readonly key: string;
    readonly el: HTMLElement;
    readonly subEl: HTMLElement | null;
    readonly ageEl: HTMLElement | null;
    readonly ageTs: number;
  }
  let cardCache = new Map<string, CachedBoardCard>();
  let nextCardCache = new Map<string, CachedBoardCard>();

  const mdOpts: TaskMarkdownOptions = {
    onOpenProfile: (target) => navigateTaskProfile(ctx, host, target),
    getProfileContext: () => currentProfileCtx,
    getViewerHandle: getViewer,
    signal: sig,
  };

  const storeReader = createTaskStoreOverlayReader(ctx, host, sig, () => {
    if (tasks.length === 0) return;
    const viewer = getViewer();
    const queue = buildAttentionQueue(tasks, proposals, viewer ? { viewerHandle: viewer } : {});
    renderBody(queue, viewer);
  });

  const principalsOf = (t: TaskRow): ResolvedTaskPrincipals =>
    currentPrincipals.get(t.id) ?? resolveTaskPrincipals(t, storeReader.readOverlay(t.id));

  const currentFilterState = (): TaskFilterState => ({
    tab: latchedTab,
    scope: route.scope,
    status: route.status,
    q: route.q,
  });

  const win = doc.defaultView;
  const inTasksSig = signal(isTasksViewParam(initRawParams));
  const hasFilterSig = signal(hasActiveTaskViewFilter(currentFilterState()));
  const hasTaskSig = signal(Boolean(route.task));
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

  const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
  filterBox.id = `imp-tasks-filter-${++tasksFilterSeq}`;
  filterBox.className = 'imp-tasks-filter';
  filterBox.size = 'sm';
  filterBox.placeholder = 'Filter tasks, waiting:@agent, area:';
  filterBox.setAttribute('aria-label', 'Filter tasks');

  const newBtn = createBtnEl(doc, '+ New Task', {
    variant: 'primary',
    className: 'imp-tasks-new-btn',
    onClick: () => openCreateDialog(),
  });
  filterBar.append(filterBox, newBtn);

  const topbar = createTasksTopbarSync({
    wrap: shell,
    bar: filterBar,
    addBtn: newBtn,
    filterBox,
    signal: sig,
    isActive: () => hasFilterSig.peek() || filterBox.value.trim().length > 0,
    onAdd: () => openCreateDialog(),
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
      if (route.q !== nextQ) {
        applyFilterState({ ...currentFilterState(), q: nextQ }, { replace: true });
      }
    }, 150);
  };
  filterBox.addEventListener(
    'imp-input',
    (ev) => {
      const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
      scheduleSearchUpdate(typeof d?.value === 'string' ? d.value : filterBox.value);
    },
    { signal: sig },
  );
  filterBox.addEventListener(
    'imp-toggle',
    (ev) => {
      const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
      if (!d?.id) return;
      const pendingQ = searchDebounce !== null ? filterBox.value : route.q;
      cancelSearchDebounce();
      const base: TaskFilterState = { ...currentFilterState(), q: pendingQ };
      applyFilterState(applyTaskFilterShortcutToggle(base, d.id, Boolean(d.active)), { replace: true });
    },
    { signal: sig },
  );
  filterBox.addEventListener(
    'imp-clear',
    () => clearAllFilters(false),
    { signal: sig },
  );

  const scrollEl = doc.createElement('div');
  scrollEl.className = 'imp-tasks-scroll';
  scrollEl.dataset['part'] = 'scroll';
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
  areaInput.placeholder = 'e.g. ui, store, flywheel';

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
    onClick: () => {
      if (!creating) createDlg.close('programmatic');
    },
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

  titleInput.addEventListener(
    'input',
    () => {
      if (!createError.hidden && titleInput.value.trim()) setCreateError('');
    },
    { signal: sig },
  );
  // `<imp-button>` is not a native submit control, so multi-input forms need explicit Enter submit.
  const onCreateInputKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !ev.shiftKey && !ev.metaKey && !ev.ctrlKey && !ev.altKey) {
      ev.preventDefault();
      createForm.requestSubmit();
    }
  };
  for (const inp of [titleInput, areaInput, parentInput, dependsInput]) {
    inp.addEventListener('keydown', onCreateInputKeyDown, { signal: sig });
  }

  createForm.addEventListener(
    'submit',
    (ev) => {
      ev.preventDefault();
      if (creating || mutating || sig.aborted) return;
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
          const deps = dependsInput.value
            .split(',')
            .map((s) => s.trim())
            .filter(Boolean);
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
          if (!sig.aborted) {
            setCreateError(err instanceof Error ? err.message : String(err));
          }
          return;
        } finally {
          setCreateBusy(false);
        }
        bumpTasksMutationEpoch(host);
        await load(false);
        if (!sig.aborted && createdId) navigatePatch({ task: createdId });
      })();
    },
    { signal: sig },
  );
  createDlg.appendChild(createForm);

  shell.append(mainCol, inlineDrawerHost, createDlg);

  function openCreateDialog(prefillParentId?: string): void {
    if (creating || sig.aborted) return;
    titleInput.value = '';
    summaryInput.value = '';
    prioInput.value = '2';
    areaInput.value = route.scope.startsWith('area:') ? route.scope.slice(5) : '';
    parentInput.value = prefillParentId ?? route.focus ?? '';
    dependsInput.value = '';
    setCreateError('');
    setCreateBusy(false);
    createDlg.show();
    titleInput.focus({ preventScroll: true });
  }

  function navigatePatch(patch: Partial<Record<keyof TasksBoardRouteParams, string>>, replace = false): void {
    const nextArgs: Record<string, unknown> = { view: 'tasks', ...patch };
    if (host?.navigate) {
      host.navigate(nextArgs, { replace });
    } else {
      void ctx.dispatch('workbench.navigate', { ...nextArgs, ...(replace ? { replace: true } : {}) });
    }
  }

  function applyFilterState(
    next: TaskFilterState,
    opts: { readonly replace?: boolean; readonly collapse?: boolean } = {},
  ): void {
    const prev = currentFilterState();
    const prevTerminal = needsTerminalTaskFetch(prev.status, prev.q);
    const nextTerminal = needsTerminalTaskFetch(next.status, next.q);
    const patch: Partial<Record<keyof TasksBoardRouteParams, string>> = {};
    if (next.tab !== prev.tab || (next.tab === 'global' && route.tab === 'attention')) {
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
      lastExplicitParamTab = next.tab;
      patch.tab = next.tab;
    }
    if (next.scope !== route.scope) patch.scope = next.scope;
    if (next.status !== route.status) patch.status = next.status || 'all';
    if (next.q !== route.q) patch.q = next.q;
    route = {
      ...route,
      ...(patch.tab !== undefined ? { tab: next.tab } : {}),
      scope: next.scope,
      status: next.status,
      q: next.q,
    };
    batch(() => {
      if (opts.collapse) topbar.reset();
      if (prevTerminal !== nextTerminal) void load(false);
      if (Object.keys(patch).length > 0) navigatePatch(patch, opts.replace ?? false);
      renderAll();
    });
  }

  function clearAllFilters(collapse: boolean): void {
    cancelSearchDebounce();
    lastSyncedQ = '';
    if (filterBox.value !== '') filterBox.value = '';
    applyFilterState({ tab: 'global', scope: '', status: '', q: '' }, { replace: true, collapse });
  }

  function makeClearBtn(label = 'Clear filters'): HTMLElement {
    return createBtnEl(doc, label, { variant: 'secondary', onClick: () => clearAllFilters(true) });
  }

  function setTab(tab: TaskTab): void {
    userPickedTab = true;
    tabLatched = true;
    latchedTab = tab;
    lastExplicitParamTab = tab;
    route = { ...route, tab };
    navigatePatch({ tab });
    renderAll();
  }

  function syncInlineDrawer(): void {
    const useInline = Boolean(route.task) && (host?.forceInlineDetail === true || !hasMountedDetailWidget());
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
        onClose: () => navigatePatch({ task: '' }),
      });
    } else if (inlineDrawerTaskId !== route.task) {
      inlineDrawerTaskId = route.task;
      void inlineDrawerHandle.refresh();
    }
  }

  async function runBoardMutation(fn: () => Promise<unknown>): Promise<void> {
    if (mutating || sig.aborted) return;
    mutating = true;
    errorMsg = null;
    renderBanner();
    try {
      await fn();
      if (sig.aborted) return;
      mutating = false;
      bumpTasksMutationEpoch(host);
      await load(false);
    } catch (err: unknown) {
      if (sig.aborted) return;
      mutating = false;
      errorMsg = err instanceof Error ? err.message : String(err);
      renderBanner();
    }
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
        : `P:${tasks.length}:${totalTasks ?? ''}:${summaryTruncated ? 1 : 0}:${hasCursor ? 1 : 0}:${loading ? 1 : 0}`;
    if (bannerKey === lastBannerKey) return;
    lastBannerKey = bannerKey;
    bannerBox.replaceChildren();
    if (errorMsg) {
      bannerBox.className = 'imp-tasks-banner';
      bannerBox.hidden = false;
      const msg = doc.createElement('span');
      msg.textContent = errorMsg;
      const retry = createBtnEl(doc, 'Retry', { variant: 'ghost', onClick: () => void load(false) });
      bannerBox.append(msg, retry);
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
      bannerBox.appendChild(
        createBtnEl(doc, 'Load more', {
          variant: 'outline',
          disabled: loading,
          onClick: () => void load(true),
        }),
      );
    }
  }

  function makePrereqChip(prereq: TaskPrereqEntry): HTMLElement {
    if (!prereq.exists || prereq.deleted) {
      const stub = doc.createElement('span');
      stub.className = 'imp-tasks-dep-stub';
      stub.textContent = prereq.stub || (prereq.deleted ? `Deleted prereq (${prereq.id})` : `Prereq unavailable (${prereq.id})`);
      return stub;
    }
    return createBtnEl(doc, `depends on ${normalizeTaskInlineMarkdown(prereq.title || prereq.id)}`, {
      variant: 'outline',
      className: 'imp-tasks-dep-chip imp-tasks-md-btn',
      markdown: true,
      onClick: (ev) => {
        ev.stopPropagation();
        navigatePatch({ task: prereq.id });
      },
    });
  }

  function renderAttentionCard(item: AttentionItem): HTMLElement {
    const t = item.task;
    const pr = principalsOf(t);
    const actor = t.decision?.requested_by && !pr.worker && !pr.reviewer ? t.decision.requested_by : pr.primary;
    const cacheId = `a:${t.id}`;
    const cardKey = JSON.stringify([
      item.kind,
      item.parentTitle,
      item.unblocksCount,
      item.oldestMs,
      Boolean(item.promptSnippet),
      actor,
      mutating,
      currentProfileSig,
      t.title,
      t.status,
      t.priority,
      t.version,
      t.decision,
      pendingById.get(t.id) ?? '',
    ]);
    const cardCls = `imp-tasks-card imp-tasks-attention-card ${route.task === t.id ? 'is-selected' : ''}`;
    const cached = cardCache.get(cacheId);
    if (cached && cached.key === cardKey) {
      cached.el.className = cardCls;
      if (cached.subEl) setTaskRichMarkdown(cached.subEl, item.promptSnippet, mdOpts);
      if (cached.ageEl && cached.ageTs > 0) {
        const nextAge = formatRelativeAge(cached.ageTs);
        if (cached.ageEl.textContent !== nextAge) cached.ageEl.textContent = nextAge;
        ageEls.push({ el: cached.ageEl, ts: cached.ageTs });
      }
      nextCardCache.set(cacheId, cached);
      return cached.el;
    }
    const card = doc.createElement('article');
    card.className = cardCls;
    card.setAttribute('data-task-id', t.id);

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';

    const titleWrap = doc.createElement('div');
    titleWrap.className = 'imp-tasks-card-title-wrap';
    if (item.parentTitle) {
      const crumb = doc.createElement('span');
      crumb.className = 'imp-tasks-card-parent';
      setTaskInlineMarkdown(crumb, `${normalizeTaskInlineMarkdown(item.parentTitle)} / `, mdOpts);
      titleWrap.appendChild(crumb);
    }
    titleWrap.appendChild(
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => navigatePatch({ task: t.id }), mdOpts),
    );

    const meta = doc.createElement('div');
    meta.className = 'imp-tasks-badges';
    meta.append(
      createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)),
      createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
    );
    const attOb = outboxStatusBadge(pendingById.get(t.id));
    if (attOb) meta.append(createBadgeEl(doc, attOb.label, attOb.tone, 'outline'));
    if (actor) {
      meta.append(createTaskPrincipalBadge(doc, actor, mdOpts, 'info', 'outline'));
    }
    if (item.unblocksCount > 0) {
      meta.append(createBadgeEl(doc, `Unblocks ${item.unblocksCount}`, 'accent'));
    }
    let ageEl: HTMLElement | null = null;
    if (item.oldestMs > 0) {
      ageEl = doc.createElement('span');
      ageEl.className = 'imp-tasks-age';
      ageEl.textContent = formatRelativeAge(item.oldestMs);
      ageEls.push({ el: ageEl, ts: item.oldestMs });
      meta.append(ageEl);
    }
    top.append(titleWrap, meta);
    card.appendChild(top);

    let subEl: HTMLElement | null = null;
    if (item.promptSnippet) {
      subEl = doc.createElement('div');
      subEl.className = 'imp-tasks-card-prompt';
      setTaskRichMarkdown(subEl, item.promptSnippet, mdOpts);
      card.appendChild(subEl);
    }

    const actions = doc.createElement('div');
    actions.className = 'imp-tasks-card-actions';

    if (item.kind === 'waiting') {
      if (t.decision && t.decision.options.length > 0) {
        const opts = doc.createElement('div');
        opts.className = 'imp-tasks-options-row';
        for (const optText of t.decision.options) {
          opts.appendChild(
            createBtnEl(doc, optText, {
              variant: 'primary',
              className: 'imp-tasks-md-btn',
              markdown: true,
              disabled: mutating,
              onClick: () => {
                void runBoardMutation(() => submitTaskDecisionOrUnblock(client, t, optText, getStoreId(), sig, outboxState));
              },
            }),
          );
        }
        actions.appendChild(opts);
      }

      const form = doc.createElement('form');
      form.className = 'imp-tasks-reply-form';
      const inp = doc.createElement('input');
      inp.type = 'text';
      inp.className = 'imp-tasks-input';
      inp.placeholder = t.decision ? 'Custom answer…' : 'Reply to unblock…';
      inp.disabled = mutating;
      const replyBtn = createBtnEl(doc, t.decision ? 'Reply' : 'Resume', {
        variant: t.decision && t.decision.options.length === 0 ? 'primary' : 'secondary',
        disabled: mutating,
        onClick: () => form.requestSubmit(),
      });
      form.addEventListener('submit', (ev) => {
        ev.preventDefault();
        const ans = inp.value.trim();
        if (!ans) return;
        void runBoardMutation(() => submitTaskDecisionOrUnblock(client, t, ans, getStoreId(), sig, outboxState));
      });
      form.append(inp, replyBtn);
      actions.appendChild(form);
    } else {
      const btnRow = doc.createElement('div');
      btnRow.className = 'imp-tasks-options-row';
      btnRow.append(
        createBtnEl(doc, 'Unblock', {
          variant: 'primary',
          disabled: mutating,
          onClick: () => {
            void runBoardMutation(() => updateTask(t.id, { expected_version: t.version, status: 'todo' }));
          },
        }),
        createBtnEl(doc, 'Park', {
          variant: 'outline',
          disabled: mutating,
          onClick: () => {
            void runBoardMutation(() => updateTask(t.id, { expected_version: t.version, add_tags: ['parked'] }));
          },
        }),
        createBtnEl(doc, 'Inspect', {
          variant: 'ghost',
          onClick: () => navigatePatch({ task: t.id }),
        }),
      );
      actions.appendChild(btnRow);
    }

    card.appendChild(actions);
    nextCardCache.set(cacheId, { key: cardKey, el: card, subEl, ageEl, ageTs: item.oldestMs });
    return card;
  }

  function renderProposalCard(p: TaskProposal): HTMLElement {
    const card = doc.createElement('article');
    card.className = 'imp-tasks-card imp-tasks-proposal-card';
    card.setAttribute('data-proposal-id', p.id);

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';
    const title = doc.createElement('strong');
    title.className = 'imp-tasks-proposal-title';
    setTaskInlineMarkdown(title, p.title, mdOpts);

    const badges = doc.createElement('div');
    badges.className = 'imp-tasks-badges';
    badges.append(createBadgeEl(doc, p.rule, 'info', 'outline'));
    if (p.area) badges.append(createBadgeEl(doc, p.area, 'neutral', 'soft'));
    if (p.score !== null) {
      badges.append(createBadgeEl(doc, `${Math.round(p.score * 100)}%`, 'accent', 'soft'));
    }
    const propOb = outboxStatusBadge(pendingById.get(p.id));
    if (propOb) badges.append(createBadgeEl(doc, propOb.label, propOb.tone, 'outline'));
    top.append(title, badges);
    card.appendChild(top);

    const membersRow = doc.createElement('div');
    membersRow.className = 'imp-tasks-chip-row';
    for (const m of p.members) {
      if (!m.exists) {
        const stub = doc.createElement('span');
        stub.className = 'imp-tasks-stub';
        stub.textContent = `Deleted task (${m.id})`;
        membersRow.appendChild(stub);
      } else {
        membersRow.appendChild(
          createBtnEl(doc, m.title || m.id, {
            variant: 'outline',
            className: 'imp-tasks-md-btn',
            markdown: true,
            onClick: () => navigatePatch({ task: m.id }),
          }),
        );
      }
    }
    card.appendChild(membersRow);

    const actions = doc.createElement('div');
    actions.className = 'imp-tasks-card-actions';
    actions.append(
      createBtnEl(doc, 'Accept grouping', {
        variant: 'primary',
        disabled: mutating,
        onClick: () => {
          void runBoardMutation(() => resolveTaskProposal(client, p.id, 'accept', getStoreId(), undefined, sig, {
            expectedVersion: p.node_version,
            memberIds: p.member_ids,
            outbox: outboxState,
          }));
        },
      }),
      createBtnEl(doc, 'Dismiss', {
        variant: 'ghost',
        disabled: mutating,
        onClick: () => {
          void runBoardMutation(() => resolveTaskProposal(client, p.id, 'dismiss', getStoreId(), undefined, sig, {
            expectedVersion: p.node_version,
            memberIds: p.member_ids,
            outbox: outboxState,
          }));
        },
      }),
    );
    card.appendChild(actions);
    return card;
  }

  function renderAttentionView(queue: AttentionQueue): void {
    const hasAny =
      queue.waitingOnYou.length > 0 ||
      queue.blockedEscalations.length > 0 ||
      queue.proposals.length > 0;

    if (!hasAny) {
      const hasQuery = route.q.trim().length > 0;
      const empty = doc.createElement('div');
      empty.className = 'imp-tasks-empty-state';
      const h = doc.createElement('h2');
      h.textContent = hasQuery ? 'No tasks match current filters' : 'Nothing waiting on you';
      const p = doc.createElement('p');
      p.textContent = hasQuery
        ? 'Clear your search query or filters to see all tasks.'
        : 'No pending decisions, owner blocks, or grouping proposals right now.';
      const btn = makeClearBtn(hasQuery ? 'Clear filters' : 'Show all tasks');
      empty.append(h, p, btn);
      contentEl.appendChild(empty);
      return;
    }

    const addSection = (title: string, count: number, items: readonly HTMLElement[]): void => {
      if (items.length === 0) return;
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      const head = doc.createElement('div');
      head.className = 'imp-tasks-section-head';
      const h = doc.createElement('h2');
      h.className = 'imp-tasks-section-label';
      h.textContent = `${title} (${count})`;
      head.appendChild(h);
      sec.append(head, ...items);
      contentEl.appendChild(sec);
    };

    addSection('Waiting on you', queue.waitingOnYou.length, queue.waitingOnYou.map(renderAttentionCard));
    addSection(
      'Blocked escalations',
      queue.blockedEscalations.length,
      queue.blockedEscalations.map(renderAttentionCard),
    );
    addSection('Proposed groupings', queue.proposals.length, queue.proposals.map(renderProposalCard));
  }

  function renderGlobalItemCard(item: ProjectedGlobalItem, showAncestorTrail: boolean): HTMLElement {
    const t = item.task;
    const isContainer = isContainerTask(t);
    const primary = principalsOf(t).primary;
    const subText = t.active_form || t.summary || '';
    const cacheId = `g:${t.id}`;
    const cardKey = JSON.stringify([
      isContainer,
      showAncestorTrail ? item.ancestorTrail : [],
      item.primaryArea,
      item.unresolvedPrereqs,
      primary,
      Boolean(subText),
      currentProfileSig,
      t.title,
      t.status,
      t.priority,
      t.waiting_on,
      t.rollup,
      pendingById.get(t.id) ?? '',
    ]);
    const cardCls = `imp-tasks-card ${isContainer ? 'imp-tasks-container-card' : 'imp-tasks-leaf-card'} ${route.task === t.id ? 'is-selected' : ''}`;
    const cached = cardCache.get(cacheId);
    if (cached && cached.key === cardKey) {
      cached.el.className = cardCls;
      if (cached.subEl) setTaskInlineMarkdown(cached.subEl, subText, mdOpts);
      nextCardCache.set(cacheId, cached);
      return cached.el;
    }
    const card = doc.createElement('article');
    card.className = cardCls;
    card.setAttribute('data-task-id', t.id);

    const top = doc.createElement('div');
    top.className = 'imp-tasks-card-top';

    const titleWrap = doc.createElement('div');
    titleWrap.className = 'imp-tasks-card-title-wrap';
    if (showAncestorTrail && item.ancestorTrail.length > 0) {
      const trail = doc.createElement('span');
      trail.className = 'imp-tasks-card-parent imp-tasks-md-inline';
      for (const a of item.ancestorTrail) {
        appendTaskInlineMarkdown(trail, a.title, mdOpts);
        appendTaskInlineMarkdown(trail, ' / ', { allowLinks: false });
      }
      titleWrap.appendChild(trail);
    }
    titleWrap.appendChild(
      createTaskMarkdownTitleEl(doc, t.title, 'imp-tasks-card-title-btn', () => navigatePatch({ task: t.id }), mdOpts),
    );

    const badges = doc.createElement('div');
    badges.className = 'imp-tasks-badges';
    badges.append(
      createBadgeEl(doc, statusLabel(t.status), statusTone(t.status)),
      createBadgeEl(doc, `P${t.priority}`, priorityTone(t.priority), 'outline'),
    );
    const glOb = outboxStatusBadge(pendingById.get(t.id));
    if (glOb) badges.append(createBadgeEl(doc, glOb.label, glOb.tone, 'outline'));
    if (item.primaryArea) {
      badges.append(createBadgeEl(doc, item.primaryArea, 'neutral', 'soft'));
    }
    if (primary) {
      badges.append(createTaskPrincipalBadge(doc, primary, mdOpts, 'info', 'outline'));
    }
    for (const w of t.waiting_on ?? []) {
      badges.append(createTaskWaitingBadge(doc, w, mdOpts));
    }
    if (isContainer) {
      const drillBtn = createBtnEl(doc, 'Drill in →', {
        variant: 'outline',
        onClick: (ev) => {
          ev.stopPropagation();
          navigatePatch({ tab: 'global', focus: t.id });
        },
      });
      badges.append(drillBtn);
    }
    top.append(titleWrap, badges);
    card.appendChild(top);

    let subEl: HTMLElement | null = null;
    if (subText) {
      subEl = doc.createElement('div');
      subEl.className = 'imp-tasks-card-sub';
      setTaskInlineMarkdown(subEl, subText, mdOpts);
      card.appendChild(subEl);
    }

    if (isContainer && t.rollup) {
      const r = t.rollup;
      const rollRow = doc.createElement('div');
      rollRow.className = 'imp-tasks-rollup-row';
      const pct = r.leaf_total > 0 ? Math.round((r.leaf_done / r.leaf_total) * 100) : 0;
      const bar = doc.createElement('div');
      bar.className = 'imp-tasks-progress';
      const fill = doc.createElement('div');
      fill.className = 'imp-tasks-progress-fill';
      fill.style.width = `${pct}%`;
      bar.appendChild(fill);

      const stats = doc.createElement('span');
      stats.className = 'imp-tasks-rollup-stats';
      const parts = [`${r.leaf_done}/${r.leaf_total} done`];
      if (r.active_leaves > 0) parts.push(`${r.active_leaves} active`);
      const decCount = (r.own_decision ? 1 : 0) + r.descendant_decisions;
      if (decCount > 0) parts.push(`${decCount} waiting`);
      stats.textContent = parts.join(' · ');
      rollRow.append(bar, stats);
      card.appendChild(rollRow);

      if (r.frontier.length > 0) {
        const frontierList = doc.createElement('ul');
        frontierList.className = 'imp-tasks-frontier';
        for (const f of r.frontier.slice(0, 3)) {
          const li = doc.createElement('li');
          li.className = 'imp-tasks-frontier-item';
          const fBtn = createTaskMarkdownTitleEl(
            doc,
            f.title,
            'imp-tasks-link-btn',
            () => navigatePatch({ task: f.id }),
            mdOpts,
          );
          li.append(fBtn, createBadgeEl(doc, statusLabel(f.status), statusTone(f.status)));
          if (f.active_form) {
            const af = doc.createElement('span');
            af.className = 'imp-tasks-frontier-active';
            setTaskInlineMarkdown(af, f.active_form, mdOpts);
            li.append(af);
          }
          frontierList.appendChild(li);
        }
        card.appendChild(frontierList);
      }
    }

    if (item.unresolvedPrereqs.length > 0) {
      const depsRow = doc.createElement('div');
      depsRow.className = 'imp-tasks-deps-row';
      for (const p of item.unresolvedPrereqs) {
        depsRow.appendChild(makePrereqChip(p));
      }
      card.appendChild(depsRow);
    }

    nextCardCache.set(cacheId, { key: cardKey, el: card, subEl, ageEl: null, ageTs: 0 });
    return card;
  }

  function renderWaveCard(item: WaveItem): HTMLElement {
    const base = renderGlobalItemCard(
      {
        task: item.task,
        ancestorTrail: [],
        unresolvedPrereqs: item.crossBranchDeps,
        primaryArea: item.primaryArea,
      },
      false,
    );
    return base;
  }

  function renderAchievedCollapsible(groups: readonly AchievedGroup[], total: number): void {
    if (total === 0) return;
    const details = doc.createElement('details');
    details.className = 'imp-tasks-achieved';
    const forceOpen = needsTerminalTaskFetch(route.status, route.q);
    details.open = forceOpen || achievedOpen;
    details.addEventListener('toggle', () => {
      if (!forceOpen) achievedOpen = details.open;
    });
    const summary = doc.createElement('summary');
    summary.className = 'imp-tasks-section-label';
    summary.textContent = `Achieved (${total})`;
    details.appendChild(summary);

    for (const g of groups) {
      const subHead = doc.createElement('div');
      subHead.className = 'imp-tasks-achieved-bucket';
      subHead.textContent = `${g.label} (${g.items.length})`;
      details.appendChild(subHead);
      for (const item of g.items) {
        details.appendChild(renderGlobalItemCard(item, false));
      }
    }
    contentEl.appendChild(details);
  }

  function renderDrilledView(view: DrilledContainerView): void {
    // Breadcrumbs
    const nav = doc.createElement('nav');
    nav.className = 'imp-tasks-breadcrumbs';
    nav.setAttribute('aria-label', 'Container breadcrumbs');

    const rootBtn = doc.createElement('button');
    rootBtn.type = 'button';
    rootBtn.className = 'imp-tasks-crumb-btn';
    rootBtn.textContent = 'All Tasks';
    rootBtn.addEventListener('click', () => navigatePatch({ tab: 'global', focus: '' }));
    nav.appendChild(rootBtn);

    view.ancestors.forEach((anc, idx) => {
      const sep = doc.createElement('span');
      sep.className = 'imp-tasks-crumb-sep';
      sep.textContent = '/';
      nav.appendChild(sep);

      const isLast = idx === view.ancestors.length - 1;
      const btn = createTaskMarkdownTitleEl(
        doc,
        anc.title,
        `imp-tasks-crumb-btn ${isLast ? 'is-current' : ''}`,
        () => navigatePatch(isLast ? { task: anc.id } : { tab: 'global', focus: anc.id }),
        mdOpts,
      );
      nav.appendChild(btn);
    });
    contentEl.appendChild(nav);

    if (view.focusTask) {
      const focusHead = doc.createElement('div');
      focusHead.className = 'imp-tasks-focus-banner';
      const left = doc.createElement('div');
      left.className = 'imp-tasks-focus-banner-meta';
      const h = doc.createElement('h2');
      h.className = 'imp-tasks-focus-title';
      setTaskInlineMarkdown(h, view.focusTask.title, mdOpts);
      left.appendChild(h);
      if (view.focusTask.rollup) {
        const s = doc.createElement('span');
        s.className = 'imp-tasks-rollup-stats';
        s.textContent = `${view.focusTask.rollup.leaf_done}/${view.focusTask.rollup.leaf_total} done · ${view.focusTask.rollup.active_leaves} active`;
        left.appendChild(s);
      }
      const right = doc.createElement('div');
      right.className = 'imp-tasks-badges';
      right.append(
        createBtnEl(doc, 'Open detail', {
          variant: 'outline',
          onClick: () => navigatePatch({ task: view.focusId }),
        }),
        createBtnEl(doc, '+ Add child', {
          variant: 'secondary',
          onClick: () => openCreateDialog(view.focusId),
        }),
      );
      focusHead.append(left, right);
      contentEl.appendChild(focusHead);
    }

    if (view.waves.length === 0 && view.achievedTotal === 0) {
      const empty = doc.createElement('div');
      empty.className = 'imp-tasks-empty-state';
      const p = doc.createElement('p');
      p.textContent = 'No matching subtasks inside this container.';
      const actions = doc.createElement('div');
      actions.className = 'imp-tasks-options-row';
      if (hasActiveBoardFilter(route)) actions.appendChild(makeClearBtn());
      actions.appendChild(createBtnEl(doc, 'Back to All Tasks', {
        variant: 'secondary',
        onClick: () => navigatePatch({ tab: 'global', focus: '' }),
      }));
      empty.append(p, actions);
      contentEl.appendChild(empty);
      return;
    }

    for (const wave of view.waves) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section imp-tasks-wave';
      sec.setAttribute('data-wave', String(wave.index));
      const h = doc.createElement('h2');
      h.className = 'imp-tasks-section-label';
      h.textContent = `${wave.label} (${wave.items.length})`;
      sec.append(h, ...wave.items.map(renderWaveCard));
      contentEl.appendChild(sec);
    }

    renderAchievedCollapsible(view.achieved, view.achievedTotal);
  }

  function renderGlobalOverview(lanes: GlobalRootLanes): void {
    const showTrail = Boolean(route.scope || route.status || route.q.trim());
    if (lanes.live.length === 0 && lanes.upNext.length === 0 && lanes.achievedTotal === 0) {
      const empty = doc.createElement('div');
      empty.className = 'imp-tasks-empty-state';
      const h = doc.createElement('h2');
      h.textContent = showTrail ? 'No tasks match current filters' : 'No tasks yet';
      const p = doc.createElement('p');
      p.textContent = showTrail
        ? 'Clear your search query or filters to see all tasks.'
        : 'Create a task to start tracking work, dependencies, and decisions.';
      const btn = showTrail
        ? makeClearBtn()
        : createBtnEl(doc, '+ New Task', {
            variant: 'primary',
            onClick: () => openCreateDialog(),
          });
      empty.append(h, p, btn);
      contentEl.appendChild(empty);
      return;
    }

    if (lanes.live.length > 0) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      const h = doc.createElement('h2');
      h.className = 'imp-tasks-section-label';
      h.textContent = `Live (${lanes.live.length})`;
      sec.append(h, ...lanes.live.map((it) => renderGlobalItemCard(it, showTrail)));
      contentEl.appendChild(sec);
    }

    if (lanes.upNext.length > 0) {
      const sec = doc.createElement('section');
      sec.className = 'imp-tasks-section';
      const h = doc.createElement('h2');
      h.className = 'imp-tasks-section-label';
      h.textContent = `Up Next (${lanes.upNext.length})`;
      sec.append(h, ...lanes.upNext.map((it) => renderGlobalItemCard(it, showTrail)));
      contentEl.appendChild(sec);
    }

    renderAchievedCollapsible(lanes.achieved, lanes.achievedTotal);

    if (nextCursorTs != null && nextCursorId) {
      const moreRow = doc.createElement('div');
      moreRow.className = 'imp-tasks-more-row';
      if (olderOfflineUncached) {
        const note = doc.createElement('span');
        note.className = 'imp-tasks-stub';
        note.textContent = 'Older tasks unavailable offline';
        moreRow.appendChild(note);
      } else {
        moreRow.appendChild(
          createBtnEl(doc, 'Load more', {
            variant: 'outline',
            disabled: loading,
            onClick: () => void load(true),
          }),
        );
      }
      contentEl.appendChild(moreRow);
    }
  }

  function syncFilterUi(queue: AttentionQueue): void {
    const state = currentFilterState();
    const nextShortcuts = buildTaskFilterShortcuts(tasks, queue, state);
    untrack(() => {
      if (route.q !== lastSyncedQ) {
        lastSyncedQ = route.q;
        if (searchDebounce === null && filterBox.value !== route.q && doc.activeElement !== filterBox.inputElement) {
          filterBox.value = route.q;
        }
      }
      filterBox.shortcuts = nextShortcuts;
    });
    const nextActive = hasActiveTaskViewFilter(state);
    const nextHasTask = Boolean(route.task);
    batch(() => {
      if (hasFilterSig.peek() !== nextActive) hasFilterSig.value = nextActive;
      if (hasTaskSig.peek() !== nextHasTask) hasTaskSig.value = nextHasTask;
    });
  }

  function renderBody(queue: AttentionQueue, viewer: string | undefined): void {
    if (tasks.length > 0) {
      storeReader.ensureHydrated(tasks.map((t) => t.id));
    }
    const nextPrincipals = new Map<string, ResolvedTaskPrincipals>();
    const probes = new Set<string>();
    for (const t of tasks) {
      const pr = resolveTaskPrincipals(t, storeReader.readOverlay(t.id));
      nextPrincipals.set(t.id, pr);
      collectTaskProbeHandles(t, pr, probes);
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
      tasks,
      lookupKind: (h) => storeReader.lookupKind(h),
    });
    currentProfileSig = taskProfileContextSig(currentProfileCtx, probes);
    const forceTerminal = needsTerminalTaskFetch(route.status, route.q);
    const waitingTerminal = forceTerminal && !loadedTerminal;
    const showLoading = loading && (tasks.length === 0 || (waitingTerminal && !isOffline()));
    const showOffline = !showLoading && offlineUncached && !hasLoadedData && tasks.length === 0 && proposals.length === 0;
    const viewKey = `${latchedTab}\0${route.focus}\0${route.scope}\0${route.status}\0${route.q}`;
    const principalsSig = JSON.stringify([...nextPrincipals.entries()]);
    const bodyKey = `${showLoading ? 1 : 0}\0${showOffline ? 1 : 0}\0${olderOfflineUncached ? 1 : 0}\0${mutating ? 1 : 0}\0${loading && nextCursorTs != null && nextCursorId ? 1 : 0}\0${viewKey}\0${route.task}\0${viewer ?? ''}\0${nextCursorTs ?? ''}\0${nextCursorId ?? ''}\0${startOfLocalDayMs(Date.now())}\0${currentProfileSig}\0${principalsSig}\0${dataSig}`;
    if (bodyKey === lastBodyKey) {
      for (const { el, ts } of ageEls) {
        const nextAge = formatRelativeAge(ts);
        if (el.textContent !== nextAge) el.textContent = nextAge;
      }
      return;
    }
    lastBodyKey = bodyKey;
    searchVersion.value = searchVersion.peek() + 1;
    const sameView = viewKey === lastViewKey;
    lastViewKey = viewKey;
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

    contentEl.replaceChildren();
    if (showLoading) {
      const card = doc.createElement('imp-state-card') as HTMLElement & { kind: string; heading: string; description: string };
      card.kind = 'loading';
      card.heading = 'Loading tasks';
      card.description = 'Fetching tasks, dependencies, and proposals…';
      contentEl.appendChild(card);
      cardCache = nextCardCache;
      return;
    }

    if (showOffline) {
      contentEl.appendChild(createOfflineStateCard(
        doc,
        'Tasks not cached yet',
        'Tasks have not been cached on this device yet. Reconnect to load them.',
      ));
      cardCache = nextCardCache;
      return;
    }

    if (latchedTab === 'attention') {
      renderAttentionView(filterAttentionQueue(queue, route.q, viewer));
    } else if (route.focus) {
      const drilled = projectDrilledContainer(route.focus, tasks, {
        filter: route,
        ...(viewer ? { viewerHandle: viewer } : {}),
      });
      renderDrilledView(drilled);
    } else {
      const lanes = projectGlobalRootLanes(tasks, {
        filter: route,
        ...(viewer ? { viewerHandle: viewer } : {}),
      });
      renderGlobalOverview(lanes);
    }
    cardCache = nextCardCache;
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
    const queue = buildAttentionQueue(tasks, proposals, viewer ? { viewerHandle: viewer } : {});
    syncFilterUi(queue);
    renderBanner();
    renderBody(queue, viewer);
    syncInlineDrawer();
  }

  function applyColdSummaryTabIfNeeded(summary: TasksSummarySnapshot | null): void {
    if (tabLatched || userPickedTab || summary === null) return;
    latchedTab = resolveInitialTasksTab(
      route.tab,
      getEffectiveDefaultTab(summary),
      summary,
      getEffectiveBadgeCount(summary),
      summary.preset,
      route.focus,
    );
    tabLatched = true;
  }

  async function load(append: boolean): Promise<void> {
    if (sig.aborted) return;
    reqAc?.abort();
    reqAc = new AbortController();
    const callSig = AbortSignal.any([sig, reqAc.signal]);
    const includeTerminal = needsTerminalTaskFetch(route.status, route.q);
    const storeId = getStoreId();
    const cache = getCache();
    const cursor = append && nextCursorTs != null && nextCursorId
      ? { beforeTs: nextCursorTs, beforeId: nextCursorId }
      : null;
    const filterKey = tasksListFilterKey(includeTerminal, storeId);
    const scopeKey = tasksListScopeKey(filterKey);
    const pageKey = tasksListPageKey(filterKey, 500, cursor);
    const summaryKey = tasksSummaryCacheKey(storeId);
    const applyParsed = (parsed: NonNullable<ReturnType<typeof parseTasksListResponse>>): void => {
      if (append) {
        const merged = new Map<string, TaskRow>();
        for (const t of baseTasks) merged.set(t.id, t);
        for (const t of parsed.tasks) merged.set(t.id, t);
        baseTasks = [...merged.values()];
      } else {
        baseTasks = parsed.tasks;
        baseProposals = parsed.proposals;
      }
      hasLoadedData = true;
      loadedTerminal = includeTerminal;
      offlineUncached = false;
      olderOfflineUncached = false;
      totalTasks = parsed.total;
      nextCursorTs = parsed.next_cursor_ts;
      nextCursorId = parsed.next_cursor_id;
      recomputeTasks();
      applyColdSummaryTabIfNeeded(getEffectiveSummary());
    };

    loading = true;
    errorMsg = null;
    if (!append && (tasks.length === 0 || (includeTerminal && !loadedTerminal && !isOffline()))) renderAll();

    let cachedHit = false;
    let cachedStale = false;
    const needColdSummary = !append && getEffectiveSummary() === null;
    if (cache && (append || !hasLoadedData || (includeTerminal && !loadedTerminal) || isOffline())) {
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
        applyParsed(parsedPage);
      }
    }

    if (isOffline() || (append && cachedHit && !cachedStale)) {
      loading = false;
      errorMsg = null;
      if (isOffline() && !cachedHit) {
        if (append) olderOfflineUncached = true;
        else if (!hasLoadedData) offlineUncached = true;
      }
      recomputeTasks();
      renderAll();
      return;
    }
    if (cachedHit) {
      loading = false;
      renderAll();
    }

    try {
      const url = buildTasksListUrl({
        view: 'all',
        includeArchived: includeTerminal,
        includeProposals: true,
        limit: 500,
        ...(cursor ? { cursorTs: cursor.beforeTs, cursorId: cursor.beforeId } : {}),
        ...(storeId ? { storeId } : {}),
      });
      const summaryPromise = needColdSummary
        ? client
            .fetch(buildTasksSummaryUrl(storeId), {
              headers: { accept: 'application/json' },
              signal: callSig,
            })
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
        client.fetch(url, {
          headers: { accept: 'application/json' },
          signal: callSig,
        }),
        summaryPromise,
      ]);
      if (!res.ok) {
        throw new Error(`Tasks load failed (HTTP ${res.status})`);
      }
      const raw = (await res.json()) as JsonValue;
      const parsed = parseTasksListResponse(raw);
      if (callSig.aborted) return;
      if (!parsed) throw new Error('Invalid tasks list payload');
      if (coldSummary !== null) {
        fetchedSummary = coldSummary;
      }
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
      applyParsed(parsed);
      loading = false;
      errorMsg = null;
      renderAll();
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
    }
  }

  const stopTopbar = effect(() => {
    topbar.sync({
      inTasks: inTasksSig.value,
      hasFilter: hasFilterSig.value,
      hideTrigger: hasTaskSig.value && isMobileSig.value,
    });
  });

  const unsubParams = ctx.params.subscribe((raw) => {
    const nextInTasks = isTasksViewParam(raw);
    if (!nextInTasks) {
      cancelSearchDebounce();
      if (inTasksSig.peek()) inTasksSig.value = false;
      return;
    }
    const next = parseTasksBoardParams(raw);
    const prevTerminal = needsTerminalTaskFetch(route.status, route.q);
    const prevHadBoardFilter = hasActiveBoardFilter(route);
    const prevFocus = route.focus;
    const externalQChanged = next.q !== route.q;
    route = next;
    if (externalQChanged) {
      cancelSearchDebounce();
      lastSyncedQ = next.q;
      if (filterBox.value !== next.q) filterBox.value = next.q;
    }
    // Explicit `param.tab`, new `focus`, or external filter/back-nav updates the latched tab; live badge flips never yank tabs.
    if (next.tab && next.tab !== lastExplicitParamTab) {
      lastExplicitParamTab = next.tab;
      userPickedTab = true;
      tabLatched = true;
      latchedTab = next.tab;
    } else if (!next.tab) {
      const hadExplicitTab = lastExplicitParamTab !== '';
      lastExplicitParamTab = '';
      if ((next.focus && next.focus !== prevFocus) || (hasActiveBoardFilter(next) && !prevHadBoardFilter)) {
        latchedTab = 'global';
        tabLatched = true;
      } else if (hadExplicitTab) {
        const s = getEffectiveSummary();
        latchedTab = hasActiveBoardFilter(next)
          ? 'global'
          : resolveInitialTasksTab('', getEffectiveDefaultTab(s), s, getEffectiveBadgeCount(s), s?.preset, next.focus);
        tabLatched = true;
      }
    }
    batch(() => {
      if (prevTerminal !== needsTerminalTaskFetch(next.status, next.q)) {
        void load(false);
      }
      renderAll();
      if (!inTasksSig.peek()) inTasksSig.value = true;
    });
  });

  let lastEpoch = tasksMutationEpoch.peek();
  const stopEpoch = effect(() => {
    const ep = tasksMutationEpoch.value;
    if (ep === lastEpoch) return;
    lastEpoch = ep;
    void load(false);
  });

  let lastSummaryTruncated = Boolean(getEffectiveSummary()?.truncated);
  const stopSummary = host?.summarySignal
    ? effect(() => {
        const s = host.summarySignal!.value;
        if (s === null) return;
        const wasLatched = tabLatched;
        applyColdSummaryTabIfNeeded(s);
        const nowTruncated = Boolean(s.truncated);
        if (!wasLatched && tabLatched) {
          renderAll();
        } else if (nowTruncated !== lastSummaryTruncated) {
          lastSummaryTruncated = nowTruncated;
          renderBanner();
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
        const storeChanged = sync.storeId !== lastStoreId;
        const becameLive = sync.phase === 'live' && lastPhase !== 'live' && lastPhase !== '';
        lastPhase = sync.phase;
        if (!storeChanged && !becameLive && (sync.lastSeq === lastSeq || sync.lastSeq <= 0)) return;
        lastStoreId = sync.storeId;
        lastSeq = sync.lastSeq;
        if (storeChanged) {
          baseTasks = [];
          baseProposals = [];
          hasLoadedData = false;
          offlineUncached = false;
          olderOfflineUncached = false;
          nextCursorTs = null;
          nextCursorId = null;
          totalTasks = null;
          fetchedSummary = null;
          loadedTerminal = false;
          recomputeTasks();
          if (seqTimer) {
            clearTimeout(seqTimer);
            seqTimer = null;
          }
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

  const dispose = (): void => {
    unsubParams();
    stopTopbar();
    stopEpoch();
    stopSummary?.();
    stopSync?.();
    stopOutbox?.();
    storeReader.dispose();
    if (searchDebounce) clearTimeout(searchDebounce);
    if (seqTimer) clearTimeout(seqTimer);
    inlineDrawerHandle?.dispose();
    inlineDrawerHandle = null;
    reqAc?.abort();
    ac.abort();
    shell.remove();
  };

  const escAttr = (v: string): string =>
    typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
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
      topbar.dismiss(hasActiveBoardFilter(next) || route.tab === 'attention');
      applyFilterState(next, { replace: true });
    },
    clearFilter: () => {
      topbar.dismiss(false);
      clearAllFilters(false);
    },
    getItems: () => {
      const viewer = getViewer();
      const entries: Array<{ readonly task: TaskRow; readonly category: string }> = [];
      let visProposals: readonly TaskProposal[] | undefined;
      if (latchedTab === 'attention') {
        const q = filterAttentionQueue(
          buildAttentionQueue(tasks, proposals, viewer ? { viewerHandle: viewer } : {}),
          route.q,
          viewer,
        );
        for (const it of q.waitingOnYou) entries.push({ task: it.task, category: 'Waiting on you' });
        for (const it of q.blockedEscalations) entries.push({ task: it.task, category: 'Blocked escalations' });
        visProposals = q.proposals;
      } else if (route.focus) {
        const drilled = projectDrilledContainer(route.focus, tasks, {
          filter: route,
          ...(viewer ? { viewerHandle: viewer } : {}),
        });
        for (const w of drilled.waves) {
          for (const it of w.items) entries.push({ task: it.task, category: w.label });
        }
        for (const g of drilled.achieved) {
          for (const it of g.items) entries.push({ task: it.task, category: 'Achieved' });
        }
      } else {
        const lanes = projectGlobalRootLanes(tasks, {
          filter: route,
          ...(viewer ? { viewerHandle: viewer } : {}),
        });
        for (const it of lanes.live) entries.push({ task: it.task, category: 'Live' });
        for (const it of lanes.upNext) entries.push({ task: it.task, category: 'Up Next' });
        for (const g of lanes.achieved) {
          for (const it of g.items) entries.push({ task: it.task, category: 'Achieved' });
        }
      }
      return buildTaskSearchItems(entries, {
        ...(viewer ? { viewerHandle: viewer } : {}),
        ...(visProposals ? { proposals: visProposals } : {}),
        formatStatus: statusLabel,
        resolveTaskTarget: (id) => contentEl.querySelector<HTMLElement>(`[data-task-id="${escAttr(id)}"]`),
        resolveProposalTarget: (id) => contentEl.querySelector<HTMLElement>(`[data-proposal-id="${escAttr(id)}"]`),
      });
    },
  }, sig);

  sig.addEventListener('abort', dispose, { once: true });
  recomputeTasks();
  renderAll();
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
