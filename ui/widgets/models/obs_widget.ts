import {createSkeleton, createStateCard} from '@imp/components';
import {initObsAdvisor} from './obs_advisor';
import {initObsData} from './obs_data';
import {initObsDetail} from './obs_detail';
import {initObsExplorer} from './obs_explorer';
import {initObsQuery} from './obs_query';
import {initObsSparkline} from './obs_sparkline';
import {initObsStyles} from './obs_styles';
import type {
  ModelsImpApi,
  ObsModelsAdvisorApi,
  ObsModelsDataApi,
  ObsModelsExplorerApi,
  ObsStoreState,
} from './obs_types';

/**
 * Returns the global Impromptu UI host API.
 * @return {!Object} Global host API object.
 */
function I(): ModelsImpApi {
  return window.IMP! as ModelsImpApi;
}
/**
 * Returns the Observatory data & normalization controller.
 * @return {!Object} Observatory data API.
 */
function D(): ObsModelsDataApi {
  return (window as unknown as { __IMP_MODELS_DATA: ObsModelsDataApi }).__IMP_MODELS_DATA;
}
/**
 * Returns the Observatory Switch Advisor & view-tab builder.
 * @return {!Object} Observatory advisor API.
 */
function A(): ObsModelsAdvisorApi {
  return (window as unknown as { __IMP_MODELS_ADVISOR: ObsModelsAdvisorApi }).__IMP_MODELS_ADVISOR;
}
/**
 * Returns the Observatory Explorer section/toolbar builder.
 * @return {!Object} Observatory explorer API.
 */
function E(): ObsModelsExplorerApi {
  return (window as unknown as { __IMP_MODELS_EXPLORER: ObsModelsExplorerApi }).__IMP_MODELS_EXPLORER;
}
/**
 * Returns the Observatory stylesheet injector.
 * @return {!Function} Style injection callback.
 */
function S(): () => void {
  return (window as unknown as { __IMP_MODELS_STYLES: () => void }).__IMP_MODELS_STYLES;
}

let initialized = false;
let inspectListenerBound = false;
let inspectRev = 0;
let renderModelAgentsFn: ((body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void) | null = null;
let narrowMq: MediaQueryList | null = null;
let cachedIsNarrow = 0;

function getCachedIsNarrow(): number {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return 0;
  if (!narrowMq) {
    narrowMq = window.matchMedia('(max-width: 768px)');
    cachedIsNarrow = narrowMq.matches ? 1 : 0;
    const onChange = (ev: MediaQueryListEvent) => {
      cachedIsNarrow = ev.matches ? 1 : 0;
    };
    if (typeof narrowMq.addEventListener === 'function') {
      narrowMq.addEventListener('change', onChange);
    }
  }
  return cachedIsNarrow;
}

interface ObsRenderMemo {
  rawRef: ObsStoreState;
  models: unknown;
  quotaBuckets: unknown;
  slotRollups: unknown;
  endpointRollups: unknown;
  switchPlan: unknown;
  agents: unknown;
  usageSummary: unknown;
  mineUsageSummary: unknown;
  mountedStores: unknown;
  dataJsonSig?: string;
  uiSig: string;
}

const lastRenderByBody = new WeakMap<HTMLElement, ObsRenderMemo>();
const quotaHistoryDeferredUntil = new WeakMap<HTMLElement, number>();

function buildObsDataSig(raw: ObsStoreState): string {
  try {
    return JSON.stringify([
      raw.models ?? null,
      raw.quota_buckets ?? null,
      raw.slot_rollups ?? null,
      raw.endpoint_rollups ?? null,
      raw.switch_plan ?? null,
      raw.agents ?? null,
      raw.usage_summary ?? null,
      raw.mine_usage_summary ?? null,
      raw.mounted_stores ?? null,
      raw.default_model ?? '',
      (raw as unknown as Record<string, unknown>).config_source ?? '',
    ]);
  } catch {
    return '';
  }
}

/**
 * Returns true when all structural-shared Observatory data slices are unchanged.
 * @param {!ObsRenderMemo|undefined} prev Previous render memo.
 * @param {!ObsStoreState} raw Current store state.
 * @return {boolean}
 */
function sameObsDataSlices(
  prev: ObsRenderMemo | undefined,
  raw: ObsStoreState,
): boolean {
  if (!prev) return false;
  return (
    prev.models === raw.models &&
    prev.quotaBuckets === raw.quota_buckets &&
    prev.slotRollups === raw.slot_rollups &&
    prev.endpointRollups === raw.endpoint_rollups &&
    prev.switchPlan === raw.switch_plan &&
    prev.agents === raw.agents &&
    prev.usageSummary === raw.usage_summary &&
    prev.mineUsageSummary === raw.mine_usage_summary &&
    prev.mountedStores === raw.mounted_stores
  );
}

/**
 * Builds a deterministic signature covering Observatory UI interaction state.
 * @param {!ObsStoreState} raw Current store state.
 * @param {string} liveStoreKey Active store identity key.
 * @param {!TmuxPane|undefined} pane Optional tmux pane metadata.
 * @param {string=} filterInPlaceRev In-place filter mutation counter.
 * @return {string}
 */
function buildObsUiSig(
  raw: ObsStoreState,
  liveStoreKey: string,
  pane?: TmuxPane,
  filterInPlaceRev = '',
): string {
  const { uiState, asStr } = D();
  const isNarrow = getCachedIsNarrow();
  const sortKey = uiState.sortBy.map((s) => `${s.key}:${s.dir}`).join(',');
  const overrides = Array.from(uiState.advisorOverrides.entries())
    .map(([k, v]) => `${k}=${v}`)
    .sort()
    .join(',');
  return [
    liveStoreKey,
    asStr(raw.default_model),
    asStr((raw as unknown as Record<string, unknown>).config_source),
    pane?.id || '',
    pane?.spec ? JSON.stringify(pane.spec) : '',
    isNarrow,
    inspectRev,
    filterInPlaceRev,
    uiState.activeView,
    uiState.selectedChips.join(','),
    uiState.query,
    uiState.groupBy.join(','),
    sortKey,
    uiState.paused ? 1 : 0,
    uiState.backendsOpen ? 1 : 0,
    uiState.bucketOpenRev,
    Array.from(uiState.starredModels).sort().join(','),
    Array.from(uiState.rowOpen).sort().join(','),
    Array.from(uiState.statusDetailOpen).sort().join(','),
    Array.from(uiState.slotOpenKeys).sort().join(','),
    uiState.refreshing ? 1 : 0,
    Array.from(uiState.switchingKeys).sort().join(','),
    overrides,
    uiState.historyRev,
    uiState.historyByBucket.size,
    uiState.mobileAdvisorExpanded ? 1 : 0,
    uiState.mobileFiltersOpen ? 1 : 0,
    (window as unknown as { __IMP_MODELS_COLD?: { ver?: number } }).__IMP_MODELS_COLD?.ver || 0,
  ].join('\u001f');
}

/** Resets store-scoped observatory caches when switching active Store instances. */
function resetStoreScopedState(nextStoreKey: string): void {
  const { uiState, hydrateBucketOpen, hydrateStarredModels } = D();
  if (uiState.lastStoreKey && nextStoreKey !== uiState.lastStoreKey) {
    uiState.cachedRaw = null;
    uiState.bucketOpen.clear();
    uiState.bucketOpenHydratedFor = '';
    uiState.rowOpen.clear();
    uiState.visibleRowKeys = [];
    uiState.starredModels.clear();
    uiState.starredHydratedFor = '';
    uiState.statusDetailOpen.clear();
    uiState.advisorOverrides.clear();
    uiState.historyByBucket.clear();
    uiState.historyStoreKey = '';
    uiState.historyFetchedAtMs = 0;
    uiState.historyRev = 0;
  }
  uiState.lastStoreKey = nextStoreKey;
  hydrateBucketOpen(nextStoreKey);
  hydrateStarredModels(nextStoreKey);
}

/** Renders the Models & Quota Observatory into a workspace pane body. */
function renderModels(body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext): void {
  S()();
  const {
    uiState,
    asStr,
    readModelsUrlParams,
    resetModelFilters,
    normalizeSnapshot,
    groupAndFilterSections,
    rerenderCurrent,
  } = D();
  const { fetchQuotaHistory, buildHeader, buildSwitchAdvisor, buildSlotsView, buildSurfacesView } = A();
  const { buildToolbar, buildSectionCard, patchRootInPlace } = E();

  readModelsUrlParams();
  uiState.lastMount = { body, pane, ctx };
  if (body.dataset.preserveDom !== 'models') body.dataset.preserveDom = 'models';
  if (!inspectListenerBound) {
    inspectListenerBound = true;
    window.addEventListener('imp:inspect-model', () => {
      inspectRev += 1;
      rerenderCurrent();
    });
  }

  const liveRaw = I().state() as unknown as ObsStoreState;
  const liveStoreKey = `${asStr(liveRaw.active_store_id)}|${asStr(liveRaw.store_path)}`;
  resetStoreScopedState(liveStoreKey);

  const prevMemo = lastRenderByBody.get(body);
  const existingRoot = body.firstElementChild;
  const hasMountedRoot =
    existingRoot instanceof HTMLElement &&
    existingRoot.classList.contains('mobs-root') &&
    existingRoot.dataset.mobsRoot === '1';

  const rawState = uiState.paused && uiState.cachedRaw ? uiState.cachedRaw : liveRaw;
  const filterInPlaceRev = hasMountedRoot ? existingRoot.dataset.mobsFilterInPlaceRev || '' : '';
  const uiSig = buildObsUiSig(rawState, liveStoreKey, pane, filterInPlaceRev);
  const pointerSame = sameObsDataSlices(prevMemo, rawState);
  let dataJsonSig: string | undefined = pointerSame ? prevMemo?.dataJsonSig : undefined;
  let dataUnchanged = pointerSame;
  if (!pointerSame && prevMemo) {
    const prevSig = prevMemo.dataJsonSig ?? (prevMemo.dataJsonSig = buildObsDataSig(prevMemo.rawRef));
    dataJsonSig = buildObsDataSig(rawState);
    dataUnchanged = Boolean(dataJsonSig) && prevSig === dataJsonSig;
  }

  if (!uiState.paused || !uiState.cachedRaw) {
    const liveDataChanged = !uiState.cachedRaw || !dataUnchanged || !uiState.lastLiveAtMs;
    uiState.cachedRaw = liveRaw;
    if (liveDataChanged) {
      uiState.lastLiveAtMs = Date.now();
    }
  }

  const nowMs = Date.now();
  const rowExpanded = uiState.rowOpen.size > 0;
  if (rowExpanded) {
    quotaHistoryDeferredUntil.delete(body);
  }
  const canFetchHistoryNow = rowExpanded || nowMs >= (quotaHistoryDeferredUntil.get(body) ?? 0);
  if (hasMountedRoot && dataUnchanged && prevMemo?.uiSig === uiSig) {
    if (!uiState.paused && canFetchHistoryNow) {
      void fetchQuotaHistory(false);
    }
    return;
  }

  const snap = normalizeSnapshot(rawState);
  uiState.totalModels = snap.models.length;

  if (!uiState.paused) {
    if (!hasMountedRoot && !rowExpanded && typeof setTimeout === 'function') {
      quotaHistoryDeferredUntil.set(body, nowMs + 500);
      setTimeout(() => {
        if (!uiState.paused && body.isConnected) void fetchQuotaHistory(false);
      }, 500);
    } else if (canFetchHistoryNow) {
      void fetchQuotaHistory(false);
    }
  }

  const hdrEl = buildHeader(snap);
  const advisorEl = buildSwitchAdvisor(snap, ctx);

  const nextSections: HTMLElement[] = [hdrEl, advisorEl];
  let toolbarEl: HTMLElement = document.createElement('div');
  toolbarEl.setAttribute('data-rkey', 'toolbar');

  if (uiState.activeView === 'slots') {
    nextSections.push(buildSlotsView(snap, ctx));
  } else if (uiState.activeView === 'surfaces') {
    nextSections.push(buildSurfacesView(snap));
  } else {
    const groups = groupAndFilterSections(snap);
    uiState.visibleBucketKeys = groups.map((grp) => grp.key);
    uiState.visibleRowKeys = [];

    const bucketsWrap = I().el('div', { class: 'mobs-buckets', 'data-rkey': 'buckets' });
    if (groups.length === 0) {
      if (uiState.refreshing && snap.models.length === 0) {
        bucketsWrap.appendChild(createSkeleton({ variant: 'list', lines: 4 }));
      } else {
        bucketsWrap.appendChild(
          createStateCard({
            state: 'empty',
            title: snap.models.length === 0 ? 'No models in Store' : 'No matching models',
            message:
              snap.models.length === 0
                ? 'No models loaded in Store yet. Click Refresh to discover models.'
                : 'No models match the active filters or search query.',
            actionLabel: snap.models.length === 0 ? 'Refresh' : 'Reset Filters',
            onAction: () => {
              if (snap.models.length === 0) {
                const btn = hdrEl.querySelector<HTMLButtonElement>('[data-mobs-refresh="1"]');
                btn?.click();
              } else {
                resetModelFilters();
                rerenderCurrent();
              }
            },
          }),
        );
      }
    } else {
      for (const grp of groups) {
        bucketsWrap.appendChild(buildSectionCard(grp, snap));
      }
    }

    toolbarEl = buildToolbar(snap);
    nextSections.push(toolbarEl, bucketsWrap);
  }

  const nextMemo: ObsRenderMemo = {
    rawRef: rawState,
    models: rawState.models,
    quotaBuckets: rawState.quota_buckets,
    slotRollups: rawState.slot_rollups,
    endpointRollups: rawState.endpoint_rollups,
    switchPlan: rawState.switch_plan,
    agents: rawState.agents,
    usageSummary: rawState.usage_summary,
    mineUsageSummary: rawState.mine_usage_summary,
    mountedStores: rawState.mounted_stores,
    dataJsonSig,
    uiSig,
  };
  lastRenderByBody.set(body, nextMemo);

  if (hasMountedRoot) {
    patchRootInPlace(existingRoot, nextSections, toolbarEl);
    return;
  }

  const root = I().el('div', { class: 'mobs-root', 'data-mobs-root': '1' });
  root.append(...nextSections);
  body.replaceChildren(root);
}

/** Lazy-loaded Models & Quota Observatory feature callbacks. */
export interface ObsModelsFeatureHandle {
  renderModels: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void;
  renderModelAgents: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void;
  openModelAgents: (modelId?: string, ctx?: TmuxWidgetContext) => Promise<void>;
  rerenderCurrent: () => void;
}

/**
 * Initializes the Models & Quota Observatory submodules once and returns render handles.
 * @return {!Object} Feature render and action callbacks.
 */
export function registerObsModelsFeature(): ObsModelsFeatureHandle {
  if (!initialized) {
    initialized = true;
    initObsStyles();
    initObsData();
    initObsQuery();
    initObsSparkline();
    initObsAdvisor();
    initObsExplorer();
    renderModelAgentsFn = initObsDetail();
    D().setRenderFn(renderModels);
    S()();
    const curState = I()?.state?.() as unknown as ObsStoreState | undefined;
    if (curState && Array.isArray(curState.models) && curState.models.length > 0) {
      D().normalizeSnapshot(curState);
    }
  }
  return {
    renderModels,
    renderModelAgents: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => {
      renderModelAgentsFn?.(body, pane, ctx);
    },
    openModelAgents: (modelId?: string, ctx?: TmuxWidgetContext) =>
      D().openModelAgents(modelId, ctx),
    rerenderCurrent: () => D().rerenderCurrent(),
  };
}
